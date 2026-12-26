#![windows_subsystem = "windows"]

use milne::{
    analysis::{build_mark_strip, build_specimen, empty_standby_strip, format_utc_hms},
    events::{collect_on_mark_forensics, query_display_paths, query_nvml_gpus, query_wer_disabled},
    model::*,
    render::SeismographRenderer,
    telemetry::RingSampler,
    theme,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE},
            Gdi::*,
        },
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
                RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
                REG_SZ,
            },
            Threading::CreateMutexW,
        },
        UI::{
            HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
            Input::KeyboardAndMouse::*,
            Shell::{
                Common::COMDLG_FILTERSPEC, FileSaveDialog, IFileSaveDialog, Shell_NotifyIconW,
                FOS_OVERWRITEPROMPT, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NOTIFYICONDATAW, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::*,
        },
    },
};

const WM_APP_FORENSICS_DONE: u32 = WM_APP + 1;
const WM_APP_SNAPSHOT: u32 = WM_APP + 2;
const WM_APP_SET_SCRUB: u32 = WM_APP + 3;
const WM_APP_ACTIVATE: u32 = WM_APP + 4;
const WM_APP_TRAY: u32 = WM_APP + 5;

const TIMER_RING: usize = 1;
const TIMER_TOAST: usize = 2;
const TRAY_UID: u32 = 1;
const HOTKEY_SHOW_TOGGLE: i32 = 1;
const HOTKEY_MARK_LAG: i32 = 2;

const WM_UAHDRAWMENU: u32 = 0x0091;
const WM_UAHDRAWMENUITEM: u32 = 0x0092;

const CMD_FILE_EXPORT_PNG: usize = 1001;
const CMD_FILE_COPY_SUMMARY: usize = 1002;
const CMD_FILE_HIDE_TRAY: usize = 1003;
const CMD_FILE_EXIT: usize = 1004;

const CMD_MEAS_TOGGLE_ARM: usize = 2001;
const CMD_MEAS_MARK_NOW: usize = 2002;
const CMD_MEAS_SET_BASELINE: usize = 2003;
const CMD_SPEC_1: usize = 2011;
const CMD_SPEC_2: usize = 2012;
const CMD_SPEC_3: usize = 2013;
const CMD_SPEC_4: usize = 2014;

const CMD_VIEW_BASELINE: usize = 3001;
const CMD_VIEW_THEME: usize = 3002;
const CMD_VIEW_AUTOSTART: usize = 3003;
const CMD_TRAY_OPEN: usize = 3101;

const RING_CAPACITY_TICKS: usize = 30;
const SAMPLE_INTERVAL_MS: u32 = 1000;
const POST_TAIL_TICKS: usize = 10;
const DEFAULT_VRAM_FLOOR_MIB: u32 = 6144;
const MIN_MARK_RESAMPLE_MS: u128 = 400;

static DARK_CHROME: AtomicBool = AtomicBool::new(true);
static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    hdc: HDC,
    dw_flags: u32,
}

#[repr(C)]
struct RawDrawItemStruct {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    hwnd_item: HWND,
    hdc: HDC,
    rc_item: RECT,
    item_data: usize,
}

#[repr(C)]
struct UahDrawMenuItem {
    dis: RawDrawItemStruct,
    um: UahMenu,
    i_position: i32,
}

unsafe fn paint_dark_menu_bar_bg(hwnd: HWND, hdc: HDC) {
    let mut mbi = MENUBARINFO {
        cbSize: std::mem::size_of::<MENUBARINFO>() as u32,
        ..Default::default()
    };
    if GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut mbi).is_err() {
        return;
    }
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return;
    }
    let rc = RECT {
        left: mbi.rcBar.left - wr.left,
        top: mbi.rcBar.top - wr.top,
        right: mbi.rcBar.right - wr.left,
        bottom: mbi.rcBar.bottom - wr.top + 1,
    };
    let pal = theme::palette(ThemeMode::Dark);
    let brush = CreateSolidBrush(COLORREF(pal.menu_bg_colorref));
    FillRect(hdc, &rc, brush);
    let _ = DeleteObject(brush.into());
}

unsafe fn paint_dark_menu_item(hwnd: HWND, udmi: *const UahDrawMenuItem) {
    let state = std::ptr::addr_of!((*udmi).dis.item_state).read();
    let hdc = std::ptr::addr_of!((*udmi).dis.hdc).read();
    let rc_item = std::ptr::addr_of!((*udmi).dis.rc_item).read();
    let hmenu = std::ptr::addr_of!((*udmi).um.hmenu).read();
    let i_position = std::ptr::addr_of!((*udmi).i_position).read();
    if i_position < 0 {
        return;
    }

    let hot = (state & (0x0040 | 0x0001)) != 0;
    let inactive = (state & 0x0080) != 0;
    let no_accel = (state & 0x0100) != 0;

    let pal = theme::palette(ThemeMode::Dark);
    let bg = CreateSolidBrush(COLORREF(if hot {
        pal.menu_hot_colorref
    } else {
        pal.menu_bg_colorref
    }));
    FillRect(hdc, &rc_item, bg);
    let _ = DeleteObject(bg.into());

    let mut label = [0u16; 128];
    let len = GetMenuStringW(hmenu, i_position as u32, Some(&mut label), MF_BYPOSITION) as usize;
    if len == 0 {
        return;
    }

    let mut ncm = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let dpi = GetDpiForWindow(hwnd).max(96);
    let hfont = if SystemParametersInfoW(
        SPI_GETNONCLIENTMETRICS,
        ncm.cbSize,
        Some(&mut ncm as *mut _ as *mut _),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
    {
        ncm.lfMenuFont.lfHeight = -(12 * dpi as i32 / 96);
        CreateFontIndirectW(&ncm.lfMenuFont)
    } else {
        HFONT::default()
    };

    let old_font = if !hfont.is_invalid() {
        Some(SelectObject(hdc, hfont.into()))
    } else {
        None
    };
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(
        hdc,
        COLORREF(if inactive { 0x0090_9A9C } else { pal.menu_text_colorref }),
    );
    let mut rc = rc_item;
    let mut flags = DT_CENTER | DT_SINGLELINE | DT_VCENTER;
    if no_accel {
        flags |= DT_HIDEPREFIX;
    }
    let _ = DrawTextW(hdc, &mut label[..len], &mut rc, flags);
    if let Some(old) = old_font {
        SelectObject(hdc, old);
        let _ = DeleteObject(hfont.into());
    }
}

unsafe fn paint_dark_menu_bottom_seam(hwnd: HWND) {
    let mut wr = RECT::default();
    let mut cr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() || GetClientRect(hwnd, &mut cr).is_err() {
        return;
    }
    let mut tl = POINT { x: 0, y: 0 };
    if !ClientToScreen(hwnd, &mut tl).as_bool() {
        return;
    }
    let line_y = tl.y - wr.top - 1;
    if line_y <= 0 {
        return;
    }
    let hdc = GetWindowDC(Some(hwnd));
    if hdc.is_invalid() {
        return;
    }
    let pal = theme::palette(ThemeMode::Dark);
    let seam = RECT {
        left: tl.x - wr.left,
        top: line_y - 1,
        right: (tl.x - wr.left) + (cr.right - cr.left),
        bottom: line_y + 1,
    };
    let brush = CreateSolidBrush(COLORREF(pal.menu_seam_colorref));
    FillRect(hdc, &seam, brush);
    let _ = DeleteObject(brush.into());
    ReleaseDC(Some(hwnd), hdc);
}

#[derive(Clone, Debug)]
struct CliOptions {
    start_in_tray: bool,
    tray_close_hides: bool,
    theme: ThemeMode,
    specimen: Option<SpecimenKind>,
    start_disarmed: bool,
    live_mark_on_start: bool,
    scrub_sec: f64,
    vram_floor_mib: u32,
    size: (i32, i32),
    capture_dir: Option<PathBuf>,
    smoke_json: Option<PathBuf>,
    autostart_action: Option<bool>,
}

impl CliOptions {
    fn parse() -> Self {
        let mut opts = Self {
            start_in_tray: false,
            tray_close_hides: false,
            theme: ThemeMode::Dark,
            specimen: None,
            start_disarmed: false,
            live_mark_on_start: false,
            scrub_sec: 0.0,
            vram_floor_mib: DEFAULT_VRAM_FLOOR_MIB,
            size: (1160, 740),
            capture_dir: None,
            smoke_json: None,
            autostart_action: None,
        };
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--tray" => opts.start_in_tray = true,
                "--tray-close-hides" => opts.tray_close_hides = true,
                "--light" => opts.theme = ThemeMode::Light,
                "--dark" => opts.theme = ThemeMode::Dark,
                "--disarmed" => opts.start_disarmed = true,
                "--live-mark" => opts.live_mark_on_start = true,
                "--enable-autostart" => opts.autostart_action = Some(true),
                "--disable-autostart" => opts.autostart_action = Some(false),
                "--vram-floor-mib" if i + 1 < args.len() => {
                    i += 1;
                    if let Ok(v) = args[i].parse::<u32>() {
                        opts.vram_floor_mib = v.min(65536);
                    }
                }
                "--specimen" if i + 1 < args.len() => {
                    i += 1;
                    opts.specimen = match args[i].as_str() {
                        "1" => Some(SpecimenKind::SingleCorePeg),
                        "2" => Some(SpecimenKind::StaircaseHandleClimb),
                        "3" => Some(SpecimenKind::SubSecondBlindPulse),
                        "4" => Some(SpecimenKind::CalmWithProtectedBlindSpot),
                        _ => Some(SpecimenKind::SingleCorePeg),
                    };
                }
                "--scrub" if i + 1 < args.len() => {
                    i += 1;
                    if let Ok(v) = args[i].parse::<f64>() {
                        opts.scrub_sec = v.clamp(-30.0, 10.0);
                    }
                }
                "--size" if i + 1 < args.len() => {
                    i += 1;
                    if let Some((w, h)) = args[i].split_once('x') {
                        if let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>()) {
                            opts.size = (w.max(760), h.max(480));
                        }
                    }
                }
                "--capture-dir" if i + 1 < args.len() => {
                    i += 1;
                    opts.capture_dir = Some(PathBuf::from(&args[i]));
                }
                "--smoke-json" if i + 1 < args.len() => {
                    i += 1;
                    opts.smoke_json = Some(PathBuf::from(&args[i]));
                }
                _ => {}
            }
            i += 1;
        }
        opts
    }

    fn is_qa_mode(&self) -> bool {
        self.capture_dir.is_some() || self.smoke_json.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingDialog {
    ExportPng,
    TrayMenu,
}

/// Synchronous Win32 effects drained strictly outside `APP_CELL` borrow so nested messages never abort.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingUiEffect {
    HideWindow,
    ShowAndFocusWindow,
    InstallTray,
    RefreshTrayTooltip,
    RefreshChrome,
}

struct ForensicsResult {
    mark_id: usize,
    events: Vec<CorrelatedEvent>,
    channels: Vec<ChannelHealth>,
    hardware: HardwareSnapshot,
}

struct ActiveTail {
    mark_id: usize,
    mark_utc_ms: i64,
    mark_mono_sec: f64,
    ticks: Vec<TickFrame>,
    baseline: Vec<f32>,
    remaining_post_ticks: usize,
}

struct App {
    hwnd: HWND,
    menu: HMENU,
    icon: HICON,
    renderer: SeismographRenderer,
    theme: ThemeMode,
    close_to_tray: bool,
    hidden_in_tray: bool,
    tray_installed: bool,
    autostart_enabled: bool,
    vram_floor_mib: u32,
    sampler: RingSampler,
    last_sample_at: Option<Instant>,
    marks: Vec<MarkStrip>,
    current_mark_idx: usize,
    specimen_cursor: SpecimenKind,
    scrub_sec: f64,
    dragging_drum: bool,
    show_baseline_overlay: bool,
    selected_suspect: Option<usize>,
    last_hit_rects: Vec<HitRect>,
    last_drum_rect: (f32, f32, f32, f32),
    active_tail: Option<ActiveTail>,
    next_mark_id: usize,
    forensics_tx: Sender<ForensicsResult>,
    forensics_rx: Receiver<ForensicsResult>,
    notice: Option<(String, Instant)>,
    pending_dialog: Option<PendingDialog>,
    pending_effects: Vec<PendingUiEffect>,
    pending_snapshot_path: Option<PathBuf>,
    capture_dir: Option<PathBuf>,
    smoke_json_path: Option<PathBuf>,
    frames_presented: u64,
    events_log: Vec<String>,
}

thread_local! {
    static APP_CELL: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn is_windows_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .ok()
        .is_err()
        {
            return false;
        }
        let mut len = 0u32;
        let ok = RegQueryValueExW(hkey, w!("Milne"), None, None, None, Some(&mut len))
            .ok()
            .is_ok()
            && len > 0;
        let _ = RegCloseKey(hkey);
        ok
    }
}

fn set_windows_autostart(enable: bool, exe_path: &Path) -> std::result::Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let mut disp = Default::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            Some(&mut disp),
        )
        .ok()
        .map_err(|e| format!("Failed to open HKCU Run key: {e}"))?;
        let res = if enable {
            let cmd = format!("\"{}\" --tray", exe_path.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, w!("Milne"), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("Failed to write startup entry: {e}"))
        } else {
            let _ = RegDeleteValueW(hkey, w!("Milne"));
            Ok(())
        };
        let _ = RegCloseKey(hkey);
        res
    }
}

fn write_clipboard_text(hwnd: HWND, text: &str) -> bool {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, bytes);
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(13, Some(HANDLE(hmem.0))).is_ok(); // CF_UNICODETEXT
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }
        let _ = CloseClipboard();
        ok
    }
}

fn pick_export_png_dialog(hwnd: HWND, default_name: &str) -> Option<PathBuf> {
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let out = (|| -> Option<PathBuf> {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetOptions(FOS_OVERWRITEPROMPT);
            let name_h = HSTRING::from(default_name);
            let _ = dialog.SetFileName(PCWSTR(name_h.as_ptr()));
            let _ = dialog.SetDefaultExtension(w!("png"));
            let specs = [COMDLG_FILTERSPEC {
                pszName: w!("Seismograph Strip PNG"),
                pszSpec: w!("*.png"),
            }];
            let _ = dialog.SetFileTypes(&specs);
            dialog.Show(Some(hwnd)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let converted = pwstr.to_string();
            windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(PathBuf::from(converted.ok()?))
        })();
        if com_init {
            CoUninitialize();
        }
        out
    }
}

fn pending_channels(wer_disabled: Option<bool>) -> Vec<ChannelHealth> {
    let wer_state = match wer_disabled {
        Some(true) => (ChannelState::Disabled, "HKLM WER Disabled = 1".to_string()),
        Some(false) => (ChannelState::Clean, "Enabled".to_string()),
        None => (ChannelState::Unavailable, "Unreadable".to_string()),
    };
    vec![
        ChannelHealth {
            name: "WER".into(),
            state: wer_state.0,
            detail: wer_state.1,
        },
        ChannelHealth {
            name: "Microsoft-Windows-WerKernel/Operational".into(),
            state: ChannelState::Unavailable,
            detail: "Awaiting mark to correlate".into(),
        },
        ChannelHealth {
            name: "System".into(),
            state: ChannelState::Unavailable,
            detail: "Awaiting mark to correlate".into(),
        },
        ChannelHealth {
            name: "Application".into(),
            state: ChannelState::Unavailable,
            detail: "Awaiting mark to correlate".into(),
        },
    ]
}

fn initial_hardware_probe(vram_floor_mib: u32) -> (HardwareSnapshot, Vec<ChannelHealth>) {
    let wer_disabled = query_wer_disabled();
    let (displays, display_status) = query_display_paths();
    let (gpus, gpu_status) = query_nvml_gpus(vram_floor_mib);
    let hardware = HardwareSnapshot {
        displays,
        display_status,
        gpus,
        gpu_status,
        wer_disabled,
    };
    let channels = pending_channels(wer_disabled);
    (hardware, channels)
}

unsafe fn apply_dwm_chrome_to_hwnd(hwnd: HWND, theme_mode: ThemeMode) {
    let is_dark = theme_mode == ThemeMode::Dark;
    DARK_CHROME.store(is_dark, Ordering::Relaxed);
    let dark_val: i32 = if is_dark { 1 } else { 0 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark_val as *const _ as *const _,
        std::mem::size_of::<i32>() as u32,
    );
    let corner: i32 = 2; // DWMWCP_ROUND
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as *const _,
        std::mem::size_of::<i32>() as u32,
    );
}

unsafe fn build_notify_data(hwnd: HWND, icon: HICON, armed: bool, filled_sec: f64) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let state_str = if armed {
        format!("Armed {filled_sec:.0}s")
    } else {
        "Standby".to_string()
    };
    let tip = format!("Milne ({state_str}) · Ctrl+Alt+Shift+L mark stutter");
    for (slot, ch) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *slot = ch;
    }
    nid
}

unsafe fn delete_tray_icon_raw(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

impl App {
    fn new(hwnd: HWND, menu: HMENU, icon: HICON, renderer: SeismographRenderer, opts: &CliOptions) -> Self {
        let close_to_tray = !opts.is_qa_mode() || opts.tray_close_hides;
        let autostart_enabled = is_windows_autostart_enabled();
        let (forensics_tx, forensics_rx) = mpsc::channel();
        let mut sampler = RingSampler::new(RING_CAPACITY_TICKS, SAMPLE_INTERVAL_MS);
        sampler.set_armed(!opts.start_disarmed);

        let initial_strip = if let Some(spec) = opts.specimen {
            build_specimen(spec)
        } else if opts.is_qa_mode() && !opts.live_mark_on_start {
            build_specimen(SpecimenKind::SingleCorePeg)
        } else {
            let (hw, ch) = initial_hardware_probe(opts.vram_floor_mib);
            empty_standby_strip(hw, ch)
        };

        let mut app = Self {
            hwnd,
            menu,
            icon,
            renderer,
            theme: opts.theme,
            close_to_tray,
            hidden_in_tray: opts.start_in_tray,
            tray_installed: false,
            autostart_enabled,
            vram_floor_mib: opts.vram_floor_mib,
            sampler,
            last_sample_at: None,
            marks: vec![initial_strip],
            current_mark_idx: 0,
            specimen_cursor: opts.specimen.unwrap_or(SpecimenKind::SingleCorePeg),
            scrub_sec: opts.scrub_sec,
            dragging_drum: false,
            show_baseline_overlay: true,
            selected_suspect: Some(0),
            last_hit_rects: Vec::new(),
            last_drum_rect: (0.0, 0.0, 1.0, 1.0),
            active_tail: None,
            next_mark_id: 1,
            forensics_tx,
            forensics_rx,
            notice: None,
            pending_dialog: None,
            pending_effects: Vec::new(),
            pending_snapshot_path: None,
            capture_dir: opts.capture_dir.clone(),
            smoke_json_path: opts.smoke_json.clone(),
            frames_presented: 0,
            events_log: Vec::new(),
        };

        unsafe {
            apply_dwm_chrome_to_hwnd(hwnd, app.theme);
            app.sync_menu_checks();
            if !opts.is_qa_mode() || opts.start_in_tray || opts.tray_close_hides {
                let nid = build_notify_data(hwnd, icon, app.sampler.is_armed(), app.sampler.filled_seconds());
                if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                    app.tray_installed = true;
                }
            }
            if app.sampler.is_armed() {
                let _ = SetTimer(Some(hwnd), TIMER_RING, SAMPLE_INTERVAL_MS, None);
            }
        }
        if opts.live_mark_on_start {
            app.sampler.set_armed(true);
            let _ = app.sampler.sample_now();
            app.last_sample_at = Some(Instant::now());
            thread::sleep(Duration::from_millis(1050));
            let _ = app.sampler.sample_now();
            app.last_sample_at = Some(Instant::now());
            app.trigger_live_mark(false);
        }
        app
    }

    fn current_strip(&self) -> &MarkStrip {
        &self.marks[self.current_mark_idx.min(self.marks.len() - 1)]
    }

    fn queue_effect(&mut self, eff: PendingUiEffect) {
        if !self.pending_effects.contains(&eff) {
            self.pending_effects.push(eff);
        }
    }

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.notice = Some((msg.into(), Instant::now()));
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST, 3600, None);
        }
    }

    unsafe fn sync_menu_checks(&self) {
        let arm_f = if self.sampler.is_armed() { MF_CHECKED.0 } else { MF_UNCHECKED.0 };
        let base_f = if self.show_baseline_overlay { MF_CHECKED.0 } else { MF_UNCHECKED.0 };
        let auto_f = if self.autostart_enabled { MF_CHECKED.0 } else { MF_UNCHECKED.0 };
        let _ = CheckMenuItem(self.menu, CMD_MEAS_TOGGLE_ARM as u32, MF_BYCOMMAND.0 | arm_f);
        let _ = CheckMenuItem(self.menu, CMD_VIEW_BASELINE as u32, MF_BYCOMMAND.0 | base_f);
        let _ = CheckMenuItem(self.menu, CMD_VIEW_AUTOSTART as u32, MF_BYCOMMAND.0 | auto_f);
    }

    fn hide_to_tray(&mut self) {
        self.hidden_in_tray = true;
        self.dragging_drum = false;
        self.renderer.discard_cached_resources();
        self.queue_effect(PendingUiEffect::HideWindow);
        self.events_log.push("hide_to_tray".into());
    }

    fn show_from_tray(&mut self) {
        self.hidden_in_tray = false;
        self.queue_effect(PendingUiEffect::ShowAndFocusWindow);
        self.events_log.push("show_from_tray".into());
    }

    fn toggle_tray_visibility(&mut self) {
        if self.hidden_in_tray {
            self.show_from_tray();
        } else {
            self.hide_to_tray();
        }
    }

    fn toggle_arm(&mut self) {
        let next = !self.sampler.is_armed();
        self.sampler.set_armed(next);
        self.last_sample_at = None;
        unsafe {
            if next {
                let _ = SetTimer(Some(self.hwnd), TIMER_RING, SAMPLE_INTERVAL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_RING);
                self.close_open_tail();
            }
            self.sync_menu_checks();
        }
        self.queue_effect(PendingUiEffect::RefreshTrayTooltip);
        self.set_notice(if next {
            "30s RAM ring buffer armed (zero background disk writes)"
        } else {
            "Ring buffer paused (0% idle background CPU)"
        });
        self.render_now(None);
    }

    fn toggle_baseline_overlay(&mut self) {
        self.show_baseline_overlay = !self.show_baseline_overlay;
        unsafe { self.sync_menu_checks(); }
        self.render_now(None);
    }

    fn request_exit(&mut self) {
        self.close_to_tray = false;
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    fn close_open_tail(&mut self) {
        if let Some(old) = self.active_tail.take() {
            if let Some(slot) = self.marks.iter_mut().find(|m| {
                matches!(m.source, StripSource::LiveMark { mark_index, .. } if mark_index == old.mark_id)
            }) {
                slot.tail_pending = false;
            }
        }
    }

    fn spawn_forensics_job(&self, mark_id: usize, mark_utc_ms: i64) {
        let tx = self.forensics_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let floor = self.vram_floor_mib;
        thread::spawn(move || {
            let (events, channels, mut hardware) = collect_on_mark_forensics(mark_utc_ms, 60.0, 15.0);
            for gpu in &mut hardware.gpus {
                gpu.floor_mib = floor;
            }
            let _ = tx.send(ForensicsResult {
                mark_id,
                events,
                channels,
                hardware,
            });
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_FORENSICS_DONE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn capture_baseline(&mut self) {
        if self.sampler.filled_seconds() < 2.0 {
            self.set_notice("Ring needs >= 2s of calm samples before setting a baseline");
        } else {
            self.sampler.capture_baseline_from_ring();
            self.set_notice("Captured calm baseline curve from active ring buffer");
        }
        self.render_now(None);
    }

    fn trigger_live_mark(&mut self, from_hotkey: bool) {
        self.close_open_tail();
        if !self.sampler.is_armed() {
            self.sampler.set_armed(true);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_RING, SAMPLE_INTERVAL_MS, None);
                self.sync_menu_checks();
            }
        }
        let need_sample = match self.last_sample_at {
            None => true,
            Some(prev) => prev.elapsed().as_millis() >= MIN_MARK_RESAMPLE_MS,
        };
        if need_sample {
            let _ = self.sampler.sample_now();
            self.last_sample_at = Some(Instant::now());
        }
        let pre_ticks = self.sampler.snapshot_pre_ticks();
        let (mark_mono_sec, mark_utc_ms) = pre_ticks
            .last()
            .map(|t| (t.mono_sec, t.utc_ms))
            .unwrap_or((0.0, 0));

        let mark_id = self.next_mark_id;
        self.next_mark_id += 1;
        let baseline = self.sampler.baseline_curve(pre_ticks.len() + POST_TAIL_TICKS);
        let utc_label = format_utc_hms(mark_utc_ms);
        let prev_hw = self.current_strip().hardware.clone();
        let ch = pending_channels(prev_hw.wer_disabled);
        let strip = build_mark_strip(
            StripSource::LiveMark {
                mark_index: mark_id,
                utc_label,
            },
            mark_utc_ms,
            SAMPLE_INTERVAL_MS,
            pre_ticks.clone(),
            mark_mono_sec,
            baseline.clone(),
            Vec::new(),
            ch,
            prev_hw,
            true,
        );
        self.marks.push(strip);
        if self.marks.len() > 20 {
            self.marks.remove(0);
        }
        self.current_mark_idx = self.marks.len() - 1;
        self.scrub_sec = 0.0;
        self.selected_suspect = Some(0);
        self.active_tail = Some(ActiveTail {
            mark_id,
            mark_utc_ms,
            mark_mono_sec,
            ticks: pre_ticks,
            baseline,
            remaining_post_ticks: POST_TAIL_TICKS,
        });

        self.spawn_forensics_job(mark_id, mark_utc_ms);
        self.events_log.push(format!("live_mark:{mark_id}:hotkey={from_hotkey}"));
        self.set_notice(format!("Marked #{mark_id} at t=0 · tailing +10s..."));
        self.queue_effect(PendingUiEffect::RefreshTrayTooltip);
        if !self.hidden_in_tray {
            self.render_now(None);
        }
    }

    fn on_ring_tick(&mut self) {
        let Some(tick) = self.sampler.sample_now() else {
            return;
        };
        self.last_sample_at = Some(Instant::now());
        let mut completed_mark: Option<(usize, i64)> = None;
        if let Some(ref mut tail) = self.active_tail {
            tail.ticks.push(tick);
            if tail.remaining_post_ticks > 0 {
                tail.remaining_post_ticks -= 1;
            }
            let finished = tail.remaining_post_ticks == 0;
            let mark_id = tail.mark_id;
            let mark_utc_ms = tail.mark_utc_ms;
            let mark_mono_sec = tail.mark_mono_sec;
            let ticks = tail.ticks.clone();
            let baseline = tail.baseline.clone();

            if let Some(slot) = self.marks.iter_mut().find(|m| {
                matches!(m.source, StripSource::LiveMark { mark_index, .. } if mark_index == mark_id)
            }) {
                let updated = build_mark_strip(
                    slot.source.clone(),
                    mark_utc_ms,
                    SAMPLE_INTERVAL_MS,
                    ticks,
                    mark_mono_sec,
                    baseline,
                    slot.events.clone(),
                    slot.channels.clone(),
                    slot.hardware.clone(),
                    !finished,
                );
                *slot = updated;
            }
            if finished {
                completed_mark = Some((mark_id, mark_utc_ms));
            }
        }
        if let Some((mark_id, mark_utc_ms)) = completed_mark {
            self.active_tail = None;
            self.spawn_forensics_job(mark_id, mark_utc_ms);
            self.set_notice(format!("Mark #{mark_id} complete (-30s .. +10s)"));
        }
        self.queue_effect(PendingUiEffect::RefreshTrayTooltip);
        if !self.hidden_in_tray {
            self.render_now(None);
        }
    }

    fn drain_forensics(&mut self) {
        let mut changed = false;
        while let Ok(res) = self.forensics_rx.try_recv() {
            if let Some(slot) = self.marks.iter_mut().find(|m| {
                matches!(m.source, StripSource::LiveMark { mark_index, .. } if mark_index == res.mark_id)
            }) {
                let mark_mono = slot
                    .ticks
                    .first()
                    .zip(slot.rel_secs.first())
                    .map(|(t, &r)| t.mono_sec - r)
                    .unwrap_or(0.0);
                let updated = build_mark_strip(
                    slot.source.clone(),
                    slot.mark_utc_ms,
                    slot.sample_interval_ms,
                    slot.ticks.clone(),
                    mark_mono,
                    slot.baseline_core_pct.clone(),
                    res.events,
                    res.channels,
                    res.hardware,
                    slot.tail_pending,
                );
                *slot = updated;
                changed = true;
            }
        }
        if changed && !self.hidden_in_tray {
            self.render_now(None);
        }
    }

    fn load_specimen(&mut self, kind: SpecimenKind) {
        self.specimen_cursor = kind;
        let strip = build_specimen(kind);
        self.marks.push(strip);
        if self.marks.len() > 20 {
            self.marks.remove(0);
        }
        self.current_mark_idx = self.marks.len() - 1;
        self.scrub_sec = match kind {
            SpecimenKind::SingleCorePeg => -3.0,
            SpecimenKind::StaircaseHandleClimb => -4.0,
            _ => 0.0,
        };
        self.selected_suspect = Some(0);
        self.set_notice(kind.label());
        self.render_now(None);
    }

    fn toggle_theme(&mut self) {
        self.theme = self.theme.toggle();
        DARK_CHROME.store(self.theme == ThemeMode::Dark, Ordering::Relaxed);
        self.queue_effect(PendingUiEffect::RefreshChrome);
        self.set_notice(if self.theme == ThemeMode::Dark {
            "Dark Theme · Night Lab Oscillograph"
        } else {
            "Light Theme · Archival Thermal Paper Drum"
        });
        self.render_now(None);
    }

    fn toggle_autostart(&mut self) {
        let target = !self.autostart_enabled;
        match std::env::current_exe()
            .map_err(|_| "Cannot resolve executable path.".to_string())
            .and_then(|exe| set_windows_autostart(target, &exe))
        {
            Ok(()) => {
                self.autostart_enabled = target;
                unsafe { self.sync_menu_checks(); }
                self.set_notice(if target {
                    "Start with Windows (in Tray) enabled"
                } else {
                    "Start with Windows disabled"
                });
            }
            Err(e) => self.set_notice(e),
        }
        self.render_now(None);
    }

    fn copy_forensic_summary(&mut self) {
        let s = self.current_strip();
        let mut lines = vec![
            format!("Milne · {}", s.source.display_label()),
            format!("Verdict: [{}] {}", s.verdict.badge(), s.headline),
            format!("Detail: {}", s.detail),
            format!("Honesty: {}", s.honesty_note),
        ];
        for (i, sus) in s.suspects.iter().take(4).enumerate() {
            lines.push(format!(
                "  #{}: {} (PID {}) | peak 1-core {:.1}% | Δ handles {:+} | Δ RAM {:+.1} MiB",
                i + 1,
                sus.name,
                sus.key.pid,
                sus.peak_core_pct,
                sus.net_handle_delta,
                sus.peak_mem_delta_mib
            ));
        }
        for d in &s.hardware.displays {
            lines.push(format!("Display at t=0: {}", d.format_short()));
        }
        for g in &s.hardware.gpus {
            if let (Some(free), Some(tot)) = (g.free_mib, g.total_mib) {
                lines.push(format!(
                    "GPU {}: {free}/{tot} MiB free (floor {} MiB)",
                    g.index, g.floor_mib
                ));
            }
        }
        let ok = write_clipboard_text(self.hwnd, &lines.join("\r\n"));
        self.set_notice(if ok {
            "Copied forensic summary to clipboard"
        } else {
            "Failed to open clipboard"
        });
        self.render_now(None);
    }

    fn scrub_from_x(&mut self, x: f32) {
        let (l, _, r, _) = self.last_drum_rect;
        if r > l + 10.0 {
            let frac = ((x - l) / (r - l)).clamp(0.0, 1.0) as f64;
            self.scrub_sec = -30.0 + frac * 40.0;
            self.render_now(None);
        }
    }

    fn handle_hit(&mut self, action: HitAction, click_x: f32) {
        match action {
            HitAction::ToggleArm => self.toggle_arm(),
            HitAction::TriggerMark => self.trigger_live_mark(false),
            HitAction::CaptureBaseline => self.capture_baseline(),
            HitAction::CycleSpecimen => {
                let next = match self.current_strip().source {
                    StripSource::Specimen(cur) => cur.next(),
                    _ => SpecimenKind::SingleCorePeg,
                };
                self.load_specimen(next);
            }
            HitAction::PrevMark => {
                if self.current_mark_idx > 0 {
                    self.current_mark_idx -= 1;
                    self.scrub_sec = 0.0;
                    self.render_now(None);
                }
            }
            HitAction::NextMark => {
                if self.current_mark_idx + 1 < self.marks.len() {
                    self.current_mark_idx += 1;
                    self.scrub_sec = 0.0;
                    self.render_now(None);
                }
            }
            HitAction::ToggleBaselineOverlay => self.toggle_baseline_overlay(),
            HitAction::ToggleTheme => self.toggle_theme(),
            HitAction::ScrubDrum => {
                self.dragging_drum = true;
                self.scrub_from_x(click_x);
            }
            HitAction::SelectSuspect(idx) => {
                self.selected_suspect = Some(idx);
                self.render_now(None);
            }
        }
    }

    fn handle_menu(&mut self, cmd: usize) {
        match cmd {
            CMD_FILE_EXPORT_PNG => self.pending_dialog = Some(PendingDialog::ExportPng),
            CMD_FILE_COPY_SUMMARY => self.copy_forensic_summary(),
            CMD_FILE_HIDE_TRAY => self.hide_to_tray(),
            CMD_FILE_EXIT => self.request_exit(),
            CMD_MEAS_TOGGLE_ARM => self.toggle_arm(),
            CMD_MEAS_MARK_NOW => self.trigger_live_mark(false),
            CMD_MEAS_SET_BASELINE => self.capture_baseline(),
            CMD_SPEC_1 => self.load_specimen(SpecimenKind::SingleCorePeg),
            CMD_SPEC_2 => self.load_specimen(SpecimenKind::StaircaseHandleClimb),
            CMD_SPEC_3 => self.load_specimen(SpecimenKind::SubSecondBlindPulse),
            CMD_SPEC_4 => self.load_specimen(SpecimenKind::CalmWithProtectedBlindSpot),
            CMD_VIEW_BASELINE => self.toggle_baseline_overlay(),
            CMD_VIEW_THEME => self.toggle_theme(),
            CMD_VIEW_AUTOSTART => self.toggle_autostart(),
            CMD_TRAY_OPEN => self.show_from_tray(),
            _ => {}
        }
    }

    fn handle_key(&mut self, vk: u16) {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) & (0x8000u16 as i16)) != 0 };
        if ctrl {
            match vk {
                0x51 => {
                    self.request_exit();
                    return;
                }
                0x43 => {
                    self.copy_forensic_summary();
                    return;
                }
                0x53 => {
                    self.pending_dialog = Some(PendingDialog::ExportPng);
                    return;
                }
                _ => {}
            }
        }
        match vk {
            0x20 | 0x4C => self.trigger_live_mark(false),
            0x41 => self.toggle_arm(),
            0x42 => self.capture_baseline(),
            0x47 => self.toggle_baseline_overlay(),
            0x54 => self.toggle_theme(),
            0x31 => self.load_specimen(SpecimenKind::SingleCorePeg),
            0x32 => self.load_specimen(SpecimenKind::StaircaseHandleClimb),
            0x33 => self.load_specimen(SpecimenKind::SubSecondBlindPulse),
            0x34 => self.load_specimen(SpecimenKind::CalmWithProtectedBlindSpot),
            0x30 => {
                self.scrub_sec = 0.0;
                self.render_now(None);
            }
            0x25 => {
                self.scrub_sec = (self.scrub_sec - 1.0).clamp(-30.0, 10.0);
                self.render_now(None);
            }
            0x27 => {
                self.scrub_sec = (self.scrub_sec + 1.0).clamp(-30.0, 10.0);
                self.render_now(None);
            }
            _ => {}
        }
    }

    fn render_now(&mut self, explicit_capture: Option<&Path>) {
        if self.hidden_in_tray && explicit_capture.is_none() && self.pending_snapshot_path.is_none() {
            return;
        }
        let capture_owned = explicit_capture
            .map(|p| p.to_path_buf())
            .or_else(|| self.pending_snapshot_path.take());
        let notice_str = self.notice.as_ref().map(|(s, _)| s.as_str());
        let strip = &self.marks[self.current_mark_idx.min(self.marks.len() - 1)];
        let view = ViewState {
            theme: self.theme,
            armed: self.sampler.is_armed(),
            ring_filled_sec: self.sampler.filled_seconds(),
            ring_capacity_sec: self.sampler.capacity_seconds(),
            live_access_denied_count: self.sampler.live_access_denied_count(),
            strip,
            scrub_sec: self.scrub_sec,
            show_baseline_overlay: self.show_baseline_overlay,
            baseline_shift_sec: 0.0,
            selected_suspect: self.selected_suspect,
            mark_history_pos: self.current_mark_idx,
            mark_history_len: self.marks.len(),
            notice: notice_str,
        };
        if let Ok(res) = self.renderer.render(&view, capture_owned.as_deref()) {
            self.last_hit_rects = res.hit_rects;
            self.last_drum_rect = res.drum_rect;
            self.frames_presented += 1;
        }
    }

    fn write_smoke_telemetry(&self) {
        let Some(ref path) = self.smoke_json_path else { return };
        let s = self.current_strip();
        let payload = serde_json::json!({
            "frames_presented": self.frames_presented,
            "theme": if self.theme == ThemeMode::Dark { "dark" } else { "light" },
            "armed": self.sampler.is_armed(),
            "ring_filled_sec": self.sampler.filled_seconds(),
            "verdict": s.verdict.badge(),
            "headline": s.headline,
            "suspects": s.suspects.len(),
            "access_denied_count": s.max_access_denied_count,
            "displays": s.hardware.displays.len(),
            "gpus": s.hardware.gpus.len(),
            "events_log": self.events_log,
        });
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&payload).unwrap_or_default());
    }
}

unsafe fn build_menu_bar() -> Result<HMENU> {
    let bar = CreateMenu()?;

    let file = CreatePopupMenu()?;
    let _ = AppendMenuW(file, MF_STRING, CMD_FILE_EXPORT_PNG, w!("Export Strip PNG...\tCtrl+S"));
    let _ = AppendMenuW(file, MF_STRING, CMD_FILE_COPY_SUMMARY, w!("Copy Forensic Summary\tCtrl+C"));
    let _ = AppendMenuW(file, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(file, MF_STRING, CMD_FILE_HIDE_TRAY, w!("Hide to System Tray"));
    let _ = AppendMenuW(file, MF_STRING, CMD_FILE_EXIT, w!("Exit Milne\tCtrl+Q"));
    let _ = AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("&File"));

    let meas = CreatePopupMenu()?;
    let _ = AppendMenuW(meas, MF_STRING, CMD_MEAS_TOGGLE_ARM, w!("Arm 30s RAM Ring\tA"));
    let _ = AppendMenuW(meas, MF_STRING, CMD_MEAS_MARK_NOW, w!("Mark Stutter (t=0)\tCtrl+Alt+Shift+L"));
    let _ = AppendMenuW(meas, MF_STRING, CMD_MEAS_SET_BASELINE, w!("Capture Calm Baseline\tB"));
    let _ = AppendMenuW(meas, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(meas, MF_STRING, CMD_SPEC_1, w!("Specimen 01 · Single-Core CPU Peg\t1"));
    let _ = AppendMenuW(meas, MF_STRING, CMD_SPEC_2, w!("Specimen 02 · Handle Staircase\t2"));
    let _ = AppendMenuW(meas, MF_STRING, CMD_SPEC_3, w!("Specimen 03 · 100 ms Blind Pulse\t3"));
    let _ = AppendMenuW(meas, MF_STRING, CMD_SPEC_4, w!("Specimen 04 · Calm + Protected Blind Spot\t4"));
    let _ = AppendMenuW(bar, MF_POPUP, meas.0 as usize, w!("&Measure"));

    let view = CreatePopupMenu()?;
    let _ = AppendMenuW(view, MF_STRING, CMD_VIEW_BASELINE, w!("Baseline Ghost Overlay\tG"));
    let _ = AppendMenuW(view, MF_STRING, CMD_VIEW_THEME, w!("Toggle Light / Dark Theme\tT"));
    let _ = AppendMenuW(view, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(view, MF_STRING, CMD_VIEW_AUTOSTART, w!("Start with Windows (in Tray)"));
    let _ = AppendMenuW(bar, MF_POPUP, view.0 as usize, w!("&View"));

    Ok(bar)
}

unsafe fn show_tray_context_menu(hwnd: HWND) {
    let (armed, autostart) = APP_CELL.with(|c| {
        c.borrow()
            .as_ref()
            .map(|a| (a.sampler.is_armed(), a.autostart_enabled))
            .unwrap_or((true, is_windows_autostart_enabled()))
    });
    let Ok(popup) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(popup, MF_STRING, CMD_TRAY_OPEN, w!("Open Milne\tCtrl+Alt+Shift+K"));
    let _ = SetMenuDefaultItem(popup, CMD_TRAY_OPEN as u32, 0);
    let _ = AppendMenuW(popup, MF_STRING, CMD_MEAS_MARK_NOW, w!("Mark Stutter Now\tCtrl+Alt+Shift+L"));
    let _ = AppendMenuW(popup, MF_SEPARATOR, 0, PCWSTR::null());
    let arm_flags = MF_STRING | if armed { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(popup, arm_flags, CMD_MEAS_TOGGLE_ARM, w!("Arm 30s RAM Ring Buffer"));
    let _ = AppendMenuW(popup, MF_STRING, CMD_MEAS_SET_BASELINE, w!("Capture Calm Baseline"));
    let auto_flags = MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(popup, auto_flags, CMD_VIEW_AUTOSTART, w!("Start with Windows (in Tray)"));
    let _ = AppendMenuW(popup, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(popup, MF_STRING, CMD_FILE_EXIT, w!("Exit Milne"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(popup, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(popup);
}

fn drain_pending_effects_and_dialogs(hwnd: HWND) {
    let (effects, snap) = APP_CELL.with(|c| {
        let Ok(mut guard) = c.try_borrow_mut() else {
            return (Vec::new(), None);
        };
        let Some(app) = guard.as_mut() else {
            return (Vec::new(), None);
        };
        let effs = std::mem::take(&mut app.pending_effects);
        let snap = (
            app.icon,
            app.tray_installed,
            app.sampler.is_armed(),
            app.sampler.filled_seconds(),
            app.theme,
        );
        (effs, Some(snap))
    });
    if let Some((icon, tray_installed, armed, filled_sec, theme_mode)) = snap {
        for eff in effects {
            unsafe {
                match eff {
                    PendingUiEffect::HideWindow => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    PendingUiEffect::ShowAndFocusWindow => {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        let _ = SetForegroundWindow(hwnd);
                        APP_CELL.with(|c| {
                            if let Ok(mut guard) = c.try_borrow_mut() {
                                if let Some(app) = guard.as_mut() {
                                    app.render_now(None);
                                }
                            }
                        });
                    }
                    PendingUiEffect::InstallTray => {
                        let nid = build_notify_data(hwnd, icon, armed, filled_sec);
                        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                            APP_CELL.with(|c| {
                                if let Ok(mut guard) = c.try_borrow_mut() {
                                    if let Some(app) = guard.as_mut() {
                                        app.tray_installed = true;
                                    }
                                }
                            });
                        }
                    }
                    PendingUiEffect::RefreshTrayTooltip => {
                        if tray_installed {
                            let nid = build_notify_data(hwnd, icon, armed, filled_sec);
                            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                        }
                    }
                    PendingUiEffect::RefreshChrome => {
                        apply_dwm_chrome_to_hwnd(hwnd, theme_mode);
                        let _ = DrawMenuBar(hwnd);
                        let _ = RedrawWindow(Some(hwnd), None, None, RDW_FRAME | RDW_INVALIDATE);
                    }
                }
            }
        }
    }

    let dialog = APP_CELL.with(|c| {
        c.try_borrow_mut()
            .ok()
            .and_then(|mut g| g.as_mut().and_then(|a| a.pending_dialog.take()))
    });
    let Some(kind) = dialog else { return };
    match kind {
        PendingDialog::ExportPng => {
            if let Some(path) = pick_export_png_dialog(hwnd, "milne-seismograph.png") {
                APP_CELL.with(|c| {
                    if let Ok(mut guard) = c.try_borrow_mut() {
                        if let Some(app) = guard.as_mut() {
                            app.render_now(Some(&path));
                            app.set_notice(format!("Saved PNG strip: {}", path.display()));
                            app.render_now(None);
                        }
                    }
                });
            }
        }
        PendingDialog::TrayMenu => unsafe {
            show_tray_context_menu(hwnd);
        },
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_UAHDRAWMENU => {
            if DARK_CHROME.load(Ordering::Relaxed) {
                let udm = lparam.0 as *const UahMenu;
                if !udm.is_null() && udm.is_aligned() {
                    paint_dark_menu_bar_bg(hwnd, (*udm).hdc);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_UAHDRAWMENUITEM => {
            if DARK_CHROME.load(Ordering::Relaxed) {
                let udmi = lparam.0 as *const UahDrawMenuItem;
                if !udmi.is_null() && udmi.is_aligned() {
                    paint_dark_menu_item(hwnd, udmi);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCPAINT | WM_NCACTIVATE => {
            let res = DefWindowProcW(hwnd, msg, wparam, lparam);
            if DARK_CHROME.load(Ordering::Relaxed) {
                paint_dark_menu_bottom_seam(hwnd);
            }
            res
        }
        WM_GETMINMAXINFO => {
            let mmi = lparam.0 as *mut MINMAXINFO;
            if !mmi.is_null() {
                (*mmi).ptMinTrackSize.x = 760;
                (*mmi).ptMinTrackSize.y = 480;
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xffff) as u32;
            let h = ((lparam.0 >> 16) & 0xffff) as u32;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        let _ = app.renderer.resize(w, h);
                        if w >= 16 && h >= 16 {
                            app.render_now(None);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let r = *suggested;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_TIMER => {
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if wparam.0 == TIMER_RING {
                            app.on_ring_tick();
                        } else if wparam.0 == TIMER_TOAST {
                            let _ = KillTimer(Some(hwnd), TIMER_TOAST);
                            app.notice = None;
                            app.render_now(None);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_FORENSICS_DONE => {
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.drain_forensics();
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_SNAPSHOT => {
            let slot = wparam.0;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if let Some(ref dir) = app.capture_dir {
                            app.pending_snapshot_path = Some(dir.join(format!("snap_{slot:02}.png")));
                            app.render_now(None);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_SET_SCRUB => {
            // Encoded in tenths of a second (`wparam` as signed i32: e.g. -300 = -30.0s, 0 = 0.0s)
            let tenths = (wparam.0 as isize) as i32;
            let sec = (tenths as f64 / 10.0).clamp(-30.0, 10.0);
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.scrub_sec = sec;
                        app.notice = None;
                        app.render_now(None);
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_ACTIVATE => {
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.show_from_tray();
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let evt = (lparam.0 & 0xffff) as u32;
            match evt {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    APP_CELL.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut() {
                            if let Some(app) = guard.as_mut() {
                                app.show_from_tray();
                            }
                        }
                    });
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    APP_CELL.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut() {
                            if let Some(app) = guard.as_mut() {
                                app.pending_dialog = Some(PendingDialog::TrayMenu);
                            }
                        }
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        match wparam.0 as i32 {
                            HOTKEY_SHOW_TOGGLE => app.toggle_tray_visibility(),
                            HOTKEY_MARK_LAG => app.trigger_live_mark(true),
                            _ => {}
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xffff;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.handle_menu(cmd);
                    }
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.handle_key((wparam.0 & 0xffff) as u16);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xffff) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let dx = x * 96.0 / dpi;
            let dy = y * 96.0 / dpi;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if let Some(hr) = app.last_hit_rects.iter().rev().find(|r| r.contains(dx, dy)).copied() {
                            if hr.action == HitAction::ScrubDrum {
                                let _ = SetCapture(hwnd);
                            }
                            app.handle_hit(hr.action, dx);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xffff) as i16 as f32;
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let dx = x * 96.0 / dpi;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if app.dragging_drum {
                            app.scrub_from_x(dx);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let release = msg == WM_LBUTTONUP;
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        if app.dragging_drum {
                            app.dragging_drum = false;
                            if release {
                                let _ = ReleaseCapture();
                            }
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut() {
                    if let Some(app) = guard.as_mut() {
                        app.render_now(None);
                    }
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CLOSE => {
            enum CloseDecision {
                BusyRepost,
                HideToTray,
                Destroy { had_tray: bool },
            }
            let decision = APP_CELL.with(|cell| match cell.try_borrow_mut() {
                Err(_) => CloseDecision::BusyRepost,
                Ok(mut guard) => {
                    if let Some(app) = guard.as_mut() {
                        if app.close_to_tray {
                            app.hide_to_tray();
                            CloseDecision::HideToTray
                        } else {
                            app.write_smoke_telemetry();
                            let had_tray = app.tray_installed;
                            app.tray_installed = false;
                            CloseDecision::Destroy { had_tray }
                        }
                    } else {
                        CloseDecision::Destroy { had_tray: false }
                    }
                }
            });
            match decision {
                CloseDecision::BusyRepost => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                CloseDecision::HideToTray => {}
                CloseDecision::Destroy { had_tray } => {
                    if had_tray {
                        delete_tray_icon_raw(hwnd);
                    }
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_RING);
            let _ = KillTimer(Some(hwnd), TIMER_TOAST);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_SHOW_TOGGLE);
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_MARK_LAG);
            let had_tray = APP_CELL.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.take())
                    .map(|app| app.tray_installed)
                    .unwrap_or(false)
            });
            if had_tray {
                delete_tray_icon_raw(hwnd);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let tbc = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
            if tbc != 0 && msg == tbc {
                APP_CELL.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut() {
                        if let Some(app) = guard.as_mut() {
                            app.queue_effect(PendingUiEffect::InstallTray);
                        }
                    }
                });
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

struct MutexGuard(HANDLE);
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn main() -> Result<()> {
    let opts = CliOptions::parse();
    if let Some(enable) = opts.autostart_action {
        if let Ok(exe) = std::env::current_exe() {
            let _ = set_windows_autostart(enable, &exe);
        }
        return Ok(());
    }

    unsafe {
        let _instance_guard = if !opts.is_qa_mode() {
            let h = CreateMutexW(None, false, w!("Local\\MilneSeismographSingleton"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                if let Ok(existing) = FindWindowW(w!("MilneSeismographWnd"), PCWSTR::null()) {
                    if !existing.is_invalid() {
                        let _ = PostMessageW(Some(existing), WM_APP_ACTIVATE, WPARAM(0), LPARAM(0));
                    }
                }
                return Ok(());
            }
            Some(MutexGuard(h))
        } else {
            None
        };

        WM_TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let cls = w!("MilneSeismographWnd");
        let icon = LoadIconW(Some(hinst), PCWSTR(std::ptr::without_provenance::<u16>(1)))
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hIcon: icon,
            hIconSm: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let menu = build_menu_bar()?;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: opts.size.0,
            bottom: opts.size.1,
        };
        let _ = AdjustWindowRectEx(&mut wr, WS_OVERLAPPEDWINDOW, true, WINDOW_EX_STYLE(0));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            w!("Milne — Pre-Stutter Seismograph"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            wr.right - wr.left,
            wr.bottom - wr.top,
            None,
            Some(menu),
            Some(hinst),
            None,
        )?;

        let mut cr = RECT::default();
        let _ = GetClientRect(hwnd, &mut cr);
        let cw = (cr.right - cr.left).max(16) as u32;
        let ch = (cr.bottom - cr.top).max(16) as u32;
        let renderer = SeismographRenderer::new(hwnd, cw, ch)?;

        if !opts.is_qa_mode() {
            let mods = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
            let _ = RegisterHotKey(Some(hwnd), HOTKEY_SHOW_TOGGLE, mods, 0x4B); // K
            let _ = RegisterHotKey(Some(hwnd), HOTKEY_MARK_LAG, mods, 0x4C); // L
        }

        let app = App::new(hwnd, menu, icon, renderer, &opts);
        let start_hidden = app.hidden_in_tray;
        APP_CELL.with(|cell| {
            *cell.borrow_mut() = Some(app);
        });

        if !start_hidden {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            drain_pending_effects_and_dialogs(hwnd);
        }
    }
    Ok(())
}
