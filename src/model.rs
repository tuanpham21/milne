//! Frozen shared domain types for Milne (shared across telemetry, events, analysis, render, theme, and main).

/// Unique process instance identity immune to Windows PID reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcKey {
    pub pid: u32,
    /// Creation timestamp in Windows FILETIME 100-ns ticks (0 when inaccessible).
    pub creation_time_100ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationState {
    Observed,
    AccessDenied,
    ExitedOrUnavailable,
}

/// Single sampled observation of one process at one tick.
#[derive(Clone, Debug)]
pub struct ProcSample {
    pub key: ProcKey,
    /// Basename only (e.g. `OverlayHelper.exe`), never full path or command line.
    pub name: String,
    pub state: ObservationState,
    /// Delta CPU time expressed in single-core percent (`100.0` = 1 full logical core pegged).
    pub core_pct: Option<f32>,
    /// Raw total OS handle count (never labelled as a specific handle subtype).
    pub handles: Option<u32>,
    /// Private commit/working memory in MiB.
    pub private_mib: Option<f32>,
}

/// One time-step in the fixed-capacity RAM ring buffer.
#[derive(Clone, Debug)]
pub struct TickFrame {
    /// Monotonic QPC timestamp in seconds relative to sampler start.
    pub mono_sec: f64,
    /// Wall-clock UTC epoch milliseconds paired at capture time.
    pub utc_ms: i64,
    /// Total observed processes in this tick.
    pub observed_count: u32,
    /// Processes where `OpenProcess` failed with `ERROR_ACCESS_DENIED` (never reported as 0).
    pub access_denied_count: u32,
    /// Sum of `core_pct` across observed processes (rough machine activity cue).
    pub total_core_pct: f32,
    /// Top processes kept for this tick (bounded, zero unbounded growth).
    pub procs: Vec<ProcSample>,
}

/// State of a single Windows diagnostic channel (distinguishes clean vs disabled vs blocked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelState {
    Clean,
    EventsFound,
    Disabled,
    AccessDenied,
    Unavailable,
}

impl ChannelState {
    pub fn label(self) -> &'static str {
        match self {
            ChannelState::Clean => "Clean",
            ChannelState::EventsFound => "Events",
            ChannelState::Disabled => "Disabled",
            ChannelState::AccessDenied => "Access Denied",
            ChannelState::Unavailable => "Unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSeverity {
    Info,
    SleepWake,
    Warning,
    Error,
}

/// One correlated Windows Event Log entry around `t = 0`.
#[derive(Clone, Debug)]
pub struct CorrelatedEvent {
    /// Offset in seconds relative to mark `t = 0` (negative = before mark).
    pub rel_sec: f64,
    pub utc_ms: i64,
    pub channel: String,
    pub provider: String,
    pub event_id: u32,
    pub severity: EventSeverity,
    /// Short sanitized summary (never raw command lines or PII).
    pub summary: String,
}

#[derive(Clone, Debug)]
pub struct ChannelHealth {
    pub name: String,
    pub state: ChannelState,
    pub detail: String,
}

/// Exact rational refresh rate from `QueryDisplayConfig` (never rounds 23.976 -> 24).
#[derive(Clone, Debug)]
pub struct DisplayPathSnapshot {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub advanced_color_enabled: Option<bool>,
    pub bits_per_channel: Option<u32>,
}

impl DisplayPathSnapshot {
    pub fn refresh_hz(&self) -> f64 {
        if self.refresh_den == 0 {
            0.0
        } else {
            self.refresh_num as f64 / self.refresh_den as f64
        }
    }

    pub fn format_short(&self) -> String {
        let hz = self.refresh_hz();
        let color = match (self.advanced_color_enabled, self.bits_per_channel) {
            (Some(true), Some(b)) => format!(" · HDR {b}b"),
            (Some(false), Some(b)) => format!(" · SDR {b}b"),
            (_, Some(b)) => format!(" · {b}b"),
            _ => String::new(),
        };
        format!("{}×{} @ {:.3} Hz{}", self.width, self.height, hz, color)
    }
}

#[derive(Clone, Debug)]
pub struct GpuVramSnapshot {
    pub index: u32,
    pub display_active: Option<bool>,
    pub free_mib: Option<u32>,
    pub total_mib: Option<u32>,
    pub floor_mib: u32,
}

impl GpuVramSnapshot {
    pub fn shortfall_mib(&self) -> Option<u32> {
        self.free_mib.map(|f| self.floor_mib.saturating_sub(f))
    }
}

#[derive(Clone, Debug, Default)]
pub struct HardwareSnapshot {
    pub displays: Vec<DisplayPathSnapshot>,
    pub display_status: String,
    pub gpus: Vec<GpuVramSnapshot>,
    pub gpu_status: String,
    pub wer_disabled: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictKind {
    SingleCoreSpike,
    SustainedHandleClimb,
    PrivateMemClimb,
    KernelOrDisplayEvent,
    InconclusiveSubSample,
    CalmBaseline,
}

impl VerdictKind {
    pub fn badge(self) -> &'static str {
        match self {
            VerdictKind::SingleCoreSpike => "1-CORE CPU PEG",
            VerdictKind::SustainedHandleClimb => "HANDLE STAIRCASE",
            VerdictKind::PrivateMemClimb => "PRIVATE RAM CLIMB",
            VerdictKind::KernelOrDisplayEvent => "SYSTEM EVENT",
            VerdictKind::InconclusiveSubSample => "INCONCLUSIVE (1 HZ)",
            VerdictKind::CalmBaseline => "CALM BASELINE",
        }
    }
}

/// Time-aligned series for one tracked suspect process across the captured strip.
#[derive(Clone, Debug)]
pub struct SuspectSeries {
    pub key: ProcKey,
    pub name: String,
    pub state: ObservationState,
    /// Relative seconds for each sample (`-30.0..+10.0`).
    pub rel_secs: Vec<f64>,
    /// Single-core CPU % per tick (`None` if unobserved in that tick).
    pub core_pct: Vec<Option<f32>>,
    /// Handle delta relative to the earliest observed sample in the strip.
    pub handle_delta: Vec<Option<i64>>,
    /// Private MiB delta relative to the earliest observed sample in the strip.
    pub mem_delta_mib: Vec<Option<f32>>,
    /// Peak 1-core CPU % observed in pre-mark window `[-30s, +2s]`.
    pub peak_core_pct: f32,
    /// Net handle delta from start to end of strip.
    pub net_handle_delta: i64,
    /// Sustained non-returning handle step count (consecutive ticks above threshold).
    pub sustained_handle_ticks: usize,
    /// Peak private MiB delta.
    pub peak_mem_delta_mib: f32,
    /// Short plain-English anomaly note.
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecimenKind {
    SingleCorePeg,
    StaircaseHandleClimb,
    SubSecondBlindPulse,
    CalmWithProtectedBlindSpot,
}

impl SpecimenKind {
    pub const ALL: [SpecimenKind; 4] = [
        SpecimenKind::SingleCorePeg,
        SpecimenKind::StaircaseHandleClimb,
        SpecimenKind::SubSecondBlindPulse,
        SpecimenKind::CalmWithProtectedBlindSpot,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SpecimenKind::SingleCorePeg => "Specimen 01 · Single-Core CPU Peg (97%)",
            SpecimenKind::StaircaseHandleClimb => "Specimen 02 · Non-Returning Handle Staircase (+192)",
            SpecimenKind::SubSecondBlindPulse => "Specimen 03 · 100 ms Blind Pulse (1 Hz Honesty)",
            SpecimenKind::CalmWithProtectedBlindSpot => "Specimen 04 · Calm Baseline + Protected Blind Spot",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            SpecimenKind::SingleCorePeg => "M-01 / 1-CORE PEG",
            SpecimenKind::StaircaseHandleClimb => "M-02 / HANDLE STAIRCASE",
            SpecimenKind::SubSecondBlindPulse => "M-03 / 100MS BLIND PULSE",
            SpecimenKind::CalmWithProtectedBlindSpot => "M-04 / CALM + BLIND SPOT",
        }
    }

    pub fn next(self) -> Self {
        match self {
            SpecimenKind::SingleCorePeg => SpecimenKind::StaircaseHandleClimb,
            SpecimenKind::StaircaseHandleClimb => SpecimenKind::SubSecondBlindPulse,
            SpecimenKind::SubSecondBlindPulse => SpecimenKind::CalmWithProtectedBlindSpot,
            SpecimenKind::CalmWithProtectedBlindSpot => SpecimenKind::SingleCorePeg,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StripSource {
    LiveMark { mark_index: usize, utc_label: String },
    Specimen(SpecimenKind),
    Empty,
}

impl StripSource {
    pub fn display_label(&self) -> String {
        match self {
            StripSource::LiveMark { mark_index, utc_label } => {
                format!("Live Mark #{mark_index} · {utc_label} UTC")
            }
            StripSource::Specimen(s) => s.label().to_string(),
            StripSource::Empty => "Standby — press Ctrl+Alt+Shift+L whenever a stutter hits".to_string(),
        }
    }

    pub fn plate_tag(&self) -> String {
        match self {
            StripSource::LiveMark { mark_index, .. } => format!("LIVE / MARK #{mark_index:02}"),
            StripSource::Specimen(s) => s.short_tag().to_string(),
            StripSource::Empty => "STANDBY / RING ARMED".to_string(),
        }
    }
}

/// Complete frozen forensic strip produced when the user marks `t = 0` (or loads a specimen).
#[derive(Clone, Debug)]
pub struct MarkStrip {
    pub source: StripSource,
    pub mark_utc_ms: i64,
    pub sample_interval_ms: u32,
    /// Relative seconds covered before `t = 0` (e.g. `-30.0`, or fewer if just armed).
    pub pre_window_sec: f64,
    /// Relative seconds covered after `t = 0` (0.0 immediately on press, grows up to `+10.0`).
    pub post_window_sec: f64,
    /// True while post-mark tail `+0s..+10s` is still appending live.
    pub tail_pending: bool,
    pub ticks: Vec<TickFrame>,
    /// Relative time axis matching `ticks` (`<= 0` before mark, `> 0` after mark).
    pub rel_secs: Vec<f64>,
    /// Baseline reference total 1-core % curve aligned across `rel_secs` for ghost overlay.
    pub baseline_core_pct: Vec<f32>,
    pub suspects: Vec<SuspectSeries>,
    pub protected_names: Vec<String>,
    pub max_access_denied_count: u32,
    pub events: Vec<CorrelatedEvent>,
    pub channels: Vec<ChannelHealth>,
    pub hardware: HardwareSnapshot,
    pub verdict: VerdictKind,
    pub headline: String,
    pub detail: String,
    pub honesty_note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitAction {
    ToggleArm,
    TriggerMark,
    CaptureBaseline,
    CycleSpecimen,
    PrevMark,
    NextMark,
    ToggleBaselineOverlay,
    ToggleTheme,
    ScrubDrum,
    SelectSuspect(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct HitRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub action: HitAction,
}

impl HitRect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

/// View state passed from `main.rs` into `render.rs` (pure read-only snapshot per frame).
pub struct ViewState<'a> {
    pub theme: ThemeMode,
    pub armed: bool,
    pub ring_filled_sec: f64,
    pub ring_capacity_sec: f64,
    pub live_access_denied_count: u32,
    pub strip: &'a MarkStrip,
    pub scrub_sec: f64,
    pub show_baseline_overlay: bool,
    pub baseline_shift_sec: f64,
    pub selected_suspect: Option<usize>,
    pub mark_history_pos: usize,
    pub mark_history_len: usize,
    pub notice: Option<&'a str>,
}
