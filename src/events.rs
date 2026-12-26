//! Read-only probes invoked on a mark, never by the periodic sampler.
use crate::model::*;
use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows::{
    core::{s, w, Error, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        System::{
            EventLog::*,
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            Registry::*,
        },
    },
};

pub fn query_wer_disabled() -> Option<bool> {
    let mut key = HKEY::default();
    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = [0; 4];
    let mut len = 4;
    unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows\\Windows Error Reporting"),
            None,
            KEY_READ,
            &mut key,
        )
        .ok()
        .ok()?;
        let result = RegQueryValueExW(
            key,
            w!("Disabled"),
            None,
            Some(&mut ty),
            Some(bytes.as_mut_ptr()),
            Some(&mut len),
        );
        let _ = RegCloseKey(key);
        (result == ERROR_SUCCESS && ty == REG_DWORD && len == 4)
            .then(|| u32::from_le_bytes(bytes) != 0)
    }
}

// Minimal Win32 ABI for APIs not enabled by the shared windows feature set.
// QDC_ONLY_ACTIVE_PATHS, without virtual mode flags: indices are full u32s.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Path {
    source_adapter: LUID,
    source_id: u32,
    source_idx: u32,
    source_flags: u32,
    adapter: LUID,
    id: u32,
    target_idx: u32,
    technology: u32,
    rotation: u32,
    scaling: u32,
    num: u32,
    den: u32,
    scan: u32,
    available: i32,
    target_flags: u32,
    flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Mode {
    kind: u32,
    id: u32,
    adapter: LUID, // DISPLAYCONFIG_MODE_INFO union: SOURCE_MODE starts with width and height
    data: [u32; 12],
}
#[repr(C)]
struct Color {
    kind: u32,
    size: u32,
    adapter: LUID,
    id: u32,
    flags: u32,
    encoding: u32,
    bits: u32,
}
const ACTIVE: u32 = 2;
#[link(name = "user32")]
extern "system" {
    fn GetDisplayConfigBufferSizes(flags: u32, paths: *mut u32, modes: *mut u32) -> WIN32_ERROR;
    fn QueryDisplayConfig(
        flags: u32,
        count: *mut u32,
        paths: *mut Path,
        n: *mut u32,
        modes: *mut Mode,
        topology: *mut u32,
    ) -> WIN32_ERROR;
    fn DisplayConfigGetDeviceInfo(info: *mut Color) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetSystemDirectoryW(buf: *mut u16, len: u32) -> u32;
    fn FileTimeToSystemTime(ft: *const FILETIME, st: *mut SYSTEMTIME) -> i32;
    fn SystemTimeToFileTime(st: *const SYSTEMTIME, ft: *mut FILETIME) -> i32;
}
fn display_error(e: WIN32_ERROR) -> String {
    if e == ERROR_ACCESS_DENIED {
        "Access denied".into()
    } else {
        format!("Display configuration unavailable (Win32 {})", e.0)
    }
}
pub fn query_display_paths() -> (Vec<DisplayPathSnapshot>, String) {
    for _ in 0..4 {
        let (mut count, mut n) = (0, 0);
        let rc = unsafe { GetDisplayConfigBufferSizes(ACTIVE, &mut count, &mut n) };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if rc != ERROR_SUCCESS {
            return (vec![], display_error(rc));
        }
        if n == 0 || count == 0 {
            return (vec![], "No active display".into());
        }
        let mut paths = vec![Path::default(); count as usize];
        let mut modes = vec![Mode::default(); n as usize];
        let rc = unsafe {
            QueryDisplayConfig(
                ACTIVE,
                &mut count,
                paths.as_mut_ptr(),
                &mut n,
                modes.as_mut_ptr(),
                null_mut(),
            )
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if rc != ERROR_SUCCESS {
            return (vec![], display_error(rc));
        }
        modes.truncate(n as usize);
        let mut out = Vec::new();
        for p in paths.into_iter().take(count as usize) {
            let Some(m) = modes.get(p.source_idx as usize).filter(|m| m.kind == 1) else {
                continue;
            };
            // DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO
            let mut color = Color {
                kind: 9,
                size: size_of::<Color>() as u32,
                adapter: p.adapter,
                id: p.id,
                flags: 0,
                encoding: 0,
                bits: 0,
            };
            let known = unsafe { DisplayConfigGetDeviceInfo(&mut color) } == 0;
            out.push(DisplayPathSnapshot {
                width: m.data[0],
                height: m.data[1],
                refresh_num: p.num,
                refresh_den: p.den,
                advanced_color_enabled: known.then_some(color.flags & 2 != 0),
                bits_per_channel: known.then_some(color.bits),
            });
        }
        let status = format!(
            "QueryDisplayConfig · {}/{count} active paths resolved",
            out.len()
        );
        return (out, status);
    }
    (vec![], display_error(ERROR_INSUFFICIENT_BUFFER))
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}
type Device = *mut c_void;
type Control = unsafe extern "C" fn() -> i32;
type Count = unsafe extern "C" fn(*mut u32) -> i32;
type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
type ReadMemory = unsafe extern "C" fn(Device, *mut Memory) -> i32;
type Active = unsafe extern "C" fn(Device, *mut u32) -> i32;
struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}
struct Session(Control);
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            (self.0)();
        }
    }
}
fn nvml(floor_mib: u32) -> Result<Vec<GpuVramSnapshot>, &'static str> {
    // Resolve only the driver's system copy. Never search the working directory.
    let mut path = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if n == 0 || n >= path.len() {
        return Err("NVML unavailable: system directory not found");
    }
    let mut dll = path[..n].to_vec();
    dll.extend("\\nvml.dll\0".encode_utf16());
    unsafe {
        let lib = Library(
            LoadLibraryW(PCWSTR(dll.as_ptr()))
                .map_err(|_| "NVML unavailable: could not load nvml.dll")?,
        );
        // The named exports below are paired with their NVML C ABI signatures.
        macro_rules! export {
            ($name:literal,$ty:ty) => {{
                let f = GetProcAddress(lib.0, s!($name))
                    .ok_or(concat!("NVML unavailable: missing ", $name))?;
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f)
            }};
        }
        let init = export!("nvmlInit_v2", Control);
        let shutdown = export!("nvmlShutdown", Control);
        let count = export!("nvmlDeviceGetCount_v2", Count);
        let get = export!("nvmlDeviceGetHandleByIndex_v2", ByIndex);
        let memory = export!("nvmlDeviceGetMemoryInfo", ReadMemory);
        let active = export!("nvmlDeviceGetDisplayActive", Active);
        if init() != 0 {
            return Err("NVML initialization failed");
        }
        let _session = Session(shutdown);
        let mut n = 0;
        if count(&mut n) != 0 {
            return Err("NVML could not enumerate GPUs");
        }
        let mut out = vec![];
        for index in 0..n {
            let mut device = null_mut();
            let mut m = Memory::default();
            let mut a = 0;
            let ok = get(index, &mut device) == 0 && !device.is_null();
            let has_mem = ok && memory(device, &mut m) == 0;
            out.push(GpuVramSnapshot {
                index,
                display_active: (ok && active(device, &mut a) == 0).then_some(a != 0),
                free_mib: has_mem.then_some((m.free >> 20) as u32),
                total_mib: has_mem.then_some((m.total >> 20) as u32),
                floor_mib,
            });
        }
        Ok(out)
    }
}
pub fn query_nvml_gpus(floor_mib: u32) -> (Vec<GpuVramSnapshot>, String) {
    match nvml(floor_mib) {
        Ok(g) => {
            let status = format!(
                "NVML · {} GPU{}",
                g.len(),
                if g.len() == 1 { "" } else { "s" }
            );
            (g, status)
        }
        Err(e) => (vec![], e.into()),
    }
}

const WER: &str = "Microsoft-Windows-WerKernel/Operational";
const EPOCH: i64 = 11_644_473_600_000;
fn iso(ms: i64) -> Option<String> {
    let t = u64::try_from(ms.checked_add(EPOCH)?)
        .ok()?
        .checked_mul(10_000)?;
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut st = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&ft, &mut st) } == 0 {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    ))
}
fn parse_time(value: &str) -> Option<i64> {
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.split('-');
    let (time, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut time = time.split(':');
    let st = SYSTEMTIME {
        wYear: date.next()?.parse().ok()?,
        wMonth: date.next()?.parse().ok()?,
        wDay: date.next()?.parse().ok()?,
        wHour: time.next()?.parse().ok()?,
        wMinute: time.next()?.parse().ok()?,
        wSecond: time.next()?.parse().ok()?,
        wMilliseconds: format!("{frac}000").get(..3)?.parse().ok()?,
        ..Default::default()
    };
    let mut ft = FILETIME::default();
    if unsafe { SystemTimeToFileTime(&st, &mut ft) } == 0 {
        return None;
    }
    Some((((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) / 10000) as i64 - EPOCH)
}
fn xpath(channel: &str, start: i64, end: i64) -> Option<String> {
    let filter=match channel{
 "System"=>" and ((Provider[@Name='Display'] and EventID=4101) or Provider[@Name='nvlddmkm'] or Provider[@Name='Microsoft-Windows-WHEA-Logger'] or Provider[@Name='WHEA-Logger'] or (Provider[@Name='Service Control Manager'] and EventID=7009) or (Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41))",
 "Application"=>" and ((Provider[@Name='Application Error'] and EventID=1000) or (Provider[@Name='NahimicService'] and (Level=1 or Level=2)))",
 _=>""};
    Some(format!(
        "*[System[TimeCreated[@SystemTime >= '{}' and @SystemTime <= '{}']{filter}]]",
        iso(start)?,
        iso(end)?
    ))
}
fn attr<'a>(system: &'a str, tag: &str, key: &str) -> Option<&'a str> {
    let attrs = system.split_once(tag)?.1.split_once('>')?.0;
    let rest = attrs.split_once(key)?.1;
    let quote = rest.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    rest[1..].split_once(quote).map(|p| p.0)
}
fn field(system: &str, tag: &str) -> Option<u32> {
    system
        .split_once(tag)?
        .1
        .split_once('>')?
        .1
        .split_once('<')?
        .0
        .parse()
        .ok()
}
fn sleep_wake(xml: &str, id: u32) -> bool {
    let lower = xml.to_ascii_lowercase();
    [
        "watchdog4400",
        "watchdog4401",
        "watchdog4402",
        "watchdog4403",
    ]
    .iter()
    .any(|tag| lower.contains(tag))
        || (lower.contains("display subsystem")
            && (matches!(id, 37 | 38) || lower.contains(">37<") || lower.contains(">38<")))
        || (lower.contains("dwm.exe") && (lower.contains("wake") || lower.contains("resume")))
}
// Extract only the fixed System fields from Windows-rendered XML; never forward
// EventData, computer/user identifiers, paths or arbitrary event descriptions.
fn decode(channel: &str, xml: &str, mark: i64) -> Option<CorrelatedEvent> {
    let system = xml.split_once("<System>")?.1.split_once("</System>")?.0;
    let utc_ms = parse_time(attr(system, "<TimeCreated ", "SystemTime=")?)?;
    let event_id = field(system, "<EventID")?;
    let level = field(system, "<Level")?;
    let provider = if channel == WER {
        "Microsoft-Windows-WerKernel"
    } else {
        attr(system, "<Provider ", "Name=")?
    };
    let severity = if channel == WER && sleep_wake(xml, event_id) {
        EventSeverity::SleepWake
    } else {
        match level {
            1 | 2 => EventSeverity::Error,
            3 => EventSeverity::Warning,
            _ => EventSeverity::Info,
        }
    };
    let summary = if severity == EventSeverity::SleepWake {
        "Sleep/wake event (non-crash)".into()
    } else if channel == "Application" && xml.to_ascii_lowercase().contains("nahimicservice") {
        "NahimicService fault".into()
    } else {
        format!("{provider} · Event ID {event_id}")
    };
    Some(CorrelatedEvent {
        rel_sec: utc_ms.checked_sub(mark)? as f64 / 1000.0,
        utc_ms,
        channel: channel.into(),
        provider: provider.into(),
        event_id,
        severity,
        summary,
    })
}
struct Event(EVT_HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = EvtClose(self.0);
        }
    }
}
fn render(h: EVT_HANDLE) -> windows::core::Result<String> {
    let (mut len, mut fields) = (0, 0);
    unsafe {
        let rc = EvtRender(None, h, EvtRenderEventXml.0, 0, None, &mut len, &mut fields);
        if let Err(e) = rc {
            if e.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
                return Err(e);
            }
        }
        if len == 0 || len > 1024 * 1024 {
            return Err(ERROR_INVALID_DATA.into());
        }
        let mut data = vec![0u16; (len as usize).div_ceil(2)];
        EvtRender(
            None,
            h,
            EvtRenderEventXml.0,
            len,
            Some(data.as_mut_ptr().cast()),
            &mut len,
            &mut fields,
        )?;
        Ok(String::from_utf16_lossy(&data))
    }
}
// Only the fixed Boolean form of EVT_VARIANT is needed. The full union in
// windows-rs requires Win32_Security (because it can also contain a SID).
#[repr(C)]
#[derive(Default)]
struct BooleanVariant {
    value: u64,
    count: u32,
    kind: u32,
}
#[link(name = "wevtapi")]
extern "system" {
    fn EvtGetChannelConfigProperty(
        config: EVT_HANDLE,
        property: EVT_CHANNEL_CONFIG_PROPERTY_ID,
        flags: u32,
        size: u32,
        value: *mut BooleanVariant,
        used: *mut u32,
    ) -> windows::core::BOOL;
}
fn read_channel(
    channel: &str,
    query: &str,
    mark: i64,
    out: &mut Vec<CorrelatedEvent>,
) -> windows::core::Result<ChannelState> {
    let path = HSTRING::from(channel);
    let mut found = false;
    unsafe {
        let config = Event(EvtOpenChannelConfig(None, &path, 0)?);
        let mut value = BooleanVariant::default();
        let mut len = 0;
        EvtGetChannelConfigProperty(
            config.0,
            EvtChannelConfigEnabled,
            0,
            size_of::<BooleanVariant>() as u32,
            &mut value,
            &mut len,
        )
        .ok()?;
        if len < size_of::<BooleanVariant>() as u32 || value.kind != EvtVarTypeBoolean.0 as u32 {
            return Err(ERROR_INVALID_DATA.into());
        }
        if value.value as u32 == 0 {
            return Ok(ChannelState::Disabled);
        }
        let q = Event(EvtQuery(
            None,
            &path,
            &HSTRING::from(query),
            EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        )?);
        for _ in 0..32 {
            let mut batch = [0];
            let mut n = 0;
            if let Err(e) = EvtNext(q.0, &mut batch, 500, 0, &mut n) {
                if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                    break;
                }
                return Err(e);
            }
            if n == 0 {
                break;
            }
            let h = Event(EVT_HANDLE(batch[0]));
            let xml = render(h.0)?;
            // EvtNext matched a record even if its XML is malformed. Never
            // discard other hits or call an all-malformed result clean.
            found = true;
            out.extend(decode(channel, &xml, mark));
        }
    }
    Ok(if found {
        ChannelState::EventsFound
    } else {
        ChannelState::Clean
    })
}

pub(crate) fn wer_health(disabled: Option<bool>) -> ChannelHealth {
    let (state, detail) = match disabled {
        Some(true) => (ChannelState::Disabled, "Disabled=1"),
        Some(false) => (ChannelState::Clean, "Disabled=0"),
        None => (
            ChannelState::Unavailable,
            "Could not read the WER Disabled value",
        ),
    };
    ChannelHealth {
        name: "WER".into(),
        state,
        detail: detail.into(),
    }
}

fn health(result: windows::core::Result<ChannelState>) -> ChannelState {
    match result {
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => ChannelState::AccessDenied,
        Err(_) => ChannelState::Unavailable,
        Ok(state) => state,
    }
}
pub fn collect_on_mark_forensics(
    mark_utc_ms: i64,
    pre_sec: f64,
    post_sec: f64,
) -> (Vec<CorrelatedEvent>, Vec<ChannelHealth>, HardwareSnapshot) {
    let start = mark_utc_ms.saturating_sub((pre_sec.clamp(0.0, 60.0) * 1000.0) as i64);
    let end = mark_utc_ms.saturating_add((post_sec.clamp(0.0, 15.0) * 1000.0) as i64);
    let wer_disabled = query_wer_disabled();
    let mut events = vec![];
    let mut channels = vec![wer_health(wer_disabled)];
    for name in [WER, "System", "Application"] {
        let result = xpath(name, start, end)
            .ok_or_else(|| Error::from(ERROR_INVALID_DATA))
            .and_then(|q| read_channel(name, &q, mark_utc_ms, &mut events));
        let detail = match &result {
            Err(e) => format!("Win32 {}", e.code().0 & 0xffff),
            Ok(state) => state.label().into(),
        };
        channels.push(ChannelHealth {
            name: name.into(),
            state: health(result),
            detail,
        });
    }
    events.retain(|e| (start..=end).contains(&e.utc_ms));
    events.sort_by_key(|e| e.utc_ms);
    let (displays, display_status) = query_display_paths();
    let (gpus, gpu_status) = query_nvml_gpus(6144);
    (
        events,
        channels,
        HardwareSnapshot {
            displays,
            display_status,
            gpus,
            gpu_status,
            wer_disabled,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout() {
        assert_eq!(size_of::<Path>(), 72);
        assert_eq!(size_of::<Mode>(), 64);
        assert_eq!(size_of::<Color>(), 32);
        assert_eq!(size_of::<Memory>(), 24);
    }
    #[test]
    fn denied_display() {
        assert_eq!(display_error(ERROR_ACCESS_DENIED), "Access denied");
    }
    #[test]
    fn timestamps() {
        for ms in [-1000, 0, 951782400123, 1765432109876] {
            assert_eq!(parse_time(&iso(ms).unwrap()), Some(ms));
        }
        assert_eq!(parse_time("1970-01-01T00:00:01.0129999Z"), Some(1012));
        assert!(parse_time("bad").is_none());
    }
    #[test]
    fn filters() {
        let q = xpath("System", 0, 15000).unwrap();
        assert!(q.contains("4101") && q.contains("7009") && q.contains("00:00:15.000Z"));
        assert!(!q.contains("1000"));
        assert!(xpath("Application", 0, 0)
            .unwrap()
            .contains("NahimicService"));
    }
    #[test]
    fn channel_states() {
        assert_eq!(wer_health(Some(true)).state, ChannelState::Disabled);
        assert_eq!(wer_health(Some(false)).state, ChannelState::Clean);
        assert_eq!(wer_health(None).state, ChannelState::Unavailable);
        assert_eq!(health(Ok(ChannelState::Clean)), ChannelState::Clean);
        assert_eq!(
            health(Ok(ChannelState::EventsFound)),
            ChannelState::EventsFound
        );
        assert_eq!(
            health(Err(ERROR_ACCESS_DENIED.into())),
            ChannelState::AccessDenied
        );
        assert_eq!(
            health(Err(ERROR_INVALID_DATA.into())),
            ChannelState::Unavailable
        );
    }
    #[test]
    fn routine_only() {
        for tag in [
            "WATCHDOG4400",
            "WATCHDOG4401",
            "WATCHDOG4402",
            "WATCHDOG4403",
            "Display Subsystem",
            "dwm.exe wake",
        ] {
            assert!(sleep_wake(tag, 38));
        }
        assert!(!sleep_wake("dwm.exe WATCHDOG4410", 37));
    }
    #[test]
    fn sanitized_xml() {
        let xml = r#"<Event><System><Provider Name='Display'/><EventID Qualifiers='1'>4101</EventID><Level>3</Level><TimeCreated SystemTime="1970-01-01T00:00:01.0000000Z"/></System><EventData>private WATCHDOG4401</EventData></Event>"#;
        let e = decode("System", xml, 2000).unwrap();
        assert_eq!(e.rel_sec, -1.0);
        assert_eq!(e.severity, EventSeverity::Warning);
        assert!(!e.summary.contains("private"));
        assert_eq!(
            decode(WER, xml, 2000).unwrap().severity,
            EventSeverity::SleepWake
        );
        assert!(decode(WER, "", 0).is_none());
        let mut out = vec![];
        for item in [xml, "<malformed>", xml] {
            out.extend(decode(WER, item, 0));
        }
        assert_eq!(out.len(), 2);
    }
}
