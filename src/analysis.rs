//! Determine evidence from sampled values, not the name of the injected workload.
use crate::model::*;
use std::collections::HashMap;

const BLIND: &str =
    "Flat 1 Hz trace — cannot distinguish a calm system from a < 1s spike or a protected process.";
fn in_window(t: f64) -> bool {
    (-30.0..=2.0).contains(&t)
}

// A release, gap or missing tail breaks the chain. A rise starting only in the
// late post-mark tail cannot explain the mark, even if it lasts until the end.
fn sustained<T: PartialOrd + Copy>(times: &[f64], deltas: &[Option<T>], threshold: T) -> usize {
    let n = deltas
        .iter()
        .rev()
        .take_while(|x| x.is_some_and(|v| v >= threshold))
        .count();
    if n > 0 && in_window(times[times.len() - n]) {
        n
    } else {
        0
    }
}
struct Ranked {
    series: SuspectSeries,
    signal: Option<VerdictKind>,
    score: f32,
}
fn describe(key: ProcKey, rows: &[Option<&ProcSample>], times: &[f64]) -> Ranked {
    let first = rows.iter().flatten().next().unwrap();
    let mut handles = None;
    let mut mem = None;
    let mut base_cpu = None;
    let mut s = SuspectSeries {
        key,
        name: first.name.clone(),
        state: ObservationState::Observed,
        rel_secs: times.to_vec(),
        core_pct: Vec::new(),
        handle_delta: Vec::new(),
        mem_delta_mib: Vec::new(),
        peak_core_pct: 0.0,
        net_handle_delta: 0,
        sustained_handle_ticks: 0,
        peak_mem_delta_mib: 0.0,
        note: String::new(),
    };
    for (&row, &time) in rows.iter().zip(times) {
        let core = row.and_then(|p| p.core_pct);
        let dh = row
            .and_then(|p| p.handles)
            .map(|h| i64::from(h) - i64::from(*handles.get_or_insert(h)));
        let dm = row
            .and_then(|p| p.private_mib)
            .map(|m| m - *mem.get_or_insert(m));
        s.core_pct.push(core);
        s.handle_delta.push(dh);
        s.mem_delta_mib.push(dm);
        if let Some(v) = core {
            base_cpu.get_or_insert(v);
            if in_window(time) {
                s.peak_core_pct = s.peak_core_pct.max(v);
            }
        }
        if let Some(v) = dm {
            s.peak_mem_delta_mib = s.peak_mem_delta_mib.max(v);
        }
    }
    s.net_handle_delta = s
        .handle_delta
        .iter()
        .rev()
        .flatten()
        .next()
        .copied()
        .unwrap_or_default();
    s.sustained_handle_ticks = sustained(times, &s.handle_delta, 32);
    let mem_ticks = sustained(times, &s.mem_delta_mib, 128.0);
    let peak = s.peak_core_pct;
    let rise = peak - base_cpu.unwrap_or(peak);
    let (signal, score, note) = if peak >= 60.0 && rise >= 35.0 {
        (
            Some(VerdictKind::SingleCoreSpike),
            rise / 35.0,
            format!("Peak {peak:.1}% of 1 core (+{rise:.1} pp over baseline)"),
        )
    } else if s.sustained_handle_ticks >= 3 && s.net_handle_delta >= 32 {
        (
            Some(VerdictKind::SustainedHandleClimb),
            s.net_handle_delta as f32 / 32.0,
            format!(
                "Sustained handle climb (total OS handles): +{} across {} ticks, unreleased",
                s.net_handle_delta, s.sustained_handle_ticks
            ),
        )
    } else if mem_ticks >= 3 {
        let delta = s.mem_delta_mib.last().copied().flatten().unwrap();
        (
            Some(VerdictKind::PrivateMemClimb),
            delta / 128.0,
            format!(
                "Private memory rose by {delta:.1} MiB and stayed elevated for {mem_ticks} ticks"
            ),
        )
    } else {
        (
            None,
            peak / 60.0 + (s.net_handle_delta.max(0) as f32 / 32.0) + s.peak_mem_delta_mib / 128.0,
            "No qualifying increase observed".into(),
        )
    };
    s.note = note;
    Ranked {
        series: s,
        signal,
        score,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_mark_strip(
    source: StripSource,
    mark_utc_ms: i64,
    sample_interval_ms: u32,
    ticks: Vec<TickFrame>,
    mark_mono_sec: f64,
    mut baseline_core_pct: Vec<f32>,
    events: Vec<CorrelatedEvent>,
    channels: Vec<ChannelHealth>,
    hardware: HardwareSnapshot,
    tail_pending: bool,
) -> MarkStrip {
    let rel_secs: Vec<_> = ticks.iter().map(|t| t.mono_sec - mark_mono_sec).collect();
    let pre_window_sec = (-rel_secs.first().copied().unwrap_or_default()).max(0.0);
    let post_window_sec = rel_secs.last().copied().unwrap_or_default().max(0.0);
    baseline_core_pct.resize(
        ticks.len(),
        baseline_core_pct.last().copied().unwrap_or_default(),
    );
    let mut protected_names = Vec::new();
    let mut max_access_denied_count = 0;
    let mut rows = HashMap::new();
    for (i, t) in ticks.iter().enumerate() {
        max_access_denied_count = max_access_denied_count.max(t.access_denied_count);
        for p in &t.procs {
            match p.state {
                ObservationState::Observed => {
                    rows.entry(p.key).or_insert_with(|| vec![None; ticks.len()])[i] = Some(p)
                }
                ObservationState::AccessDenied => {
                    if !protected_names.contains(&p.name) {
                        protected_names.push(p.name.clone());
                    }
                }
                ObservationState::ExitedOrUnavailable => {}
            }
        }
    }
    let mut ranked: Vec<_> = rows
        .into_iter()
        .map(|(key, r)| describe(key, &r, &rel_secs))
        .collect();
    ranked.sort_by(|a, b| {
        b.signal
            .is_some()
            .cmp(&a.signal.is_some())
            .then_with(|| b.score.total_cmp(&a.score))
            .then_with(|| a.series.key.pid.cmp(&b.series.key.pid))
            .then_with(|| {
                a.series
                    .key
                    .creation_time_100ns
                    .cmp(&b.series.key.creation_time_100ns)
            })
    });
    let event = events.iter().find(|e| {
        (-30.0..=10.0).contains(&e.rel_sec)
            && matches!(e.severity, EventSeverity::Warning | EventSeverity::Error)
    });
    let (verdict, headline, detail) = if let Some(Ranked {
        signal: Some(kind),
        series,
        ..
    }) = ranked.first()
    {
        (*kind, series.name.clone(), series.note.clone())
    } else if let Some(e) = event {
        (
            VerdictKind::KernelOrDisplayEvent,
            format!("{} · {}", e.provider, e.event_id),
            format!("{} · Timing alone does not establish cause.", e.summary),
        )
    } else if matches!(
        source,
        StripSource::Empty | StripSource::Specimen(SpecimenKind::CalmWithProtectedBlindSpot)
    ) {
        (
            VerdictKind::CalmBaseline,
            if ticks.is_empty() {
                "Standby"
            } else {
                "Calm baseline"
            }
            .into(),
            if ticks.is_empty() {
                "Waiting for the first mark."
            } else {
                "Reflects observable user-mode processes only."
            }
            .into(),
        )
    } else {
        let d = if ticks.is_empty() {
            "No samples available around this mark.".into()
        } else if sample_interval_ms == 1000 {
            BLIND.into()
        } else {
            format!("Cannot rule out spikes shorter than {sample_interval_ms} ms or activity in protected processes.")
        };
        (
            VerdictKind::InconclusiveSubSample,
            if sample_interval_ms == 1000 {
                "Inconclusive at 1 Hz".into()
            } else {
                format!("Inconclusive at {sample_interval_ms} ms intervals")
            },
            d,
        )
    };
    let suspects = ranked.into_iter().take(6).map(|r| r.series).collect();
    let names = protected_names
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let mut honesty_note = format!("Protected (access denied): up to {max_access_denied_count}");
    if !names.is_empty() {
        honesty_note.push_str(&format!(" ({names})"));
    }
    if hardware.wer_disabled == Some(true) {
        honesty_note.push_str(" · WER disabled (Disabled=1)");
    }
    if sample_interval_ms == 1000 {
        honesty_note.push_str(" · 1 Hz cannot rule out sub-second pulses.");
    } else {
        honesty_note.push_str(&format!(
            " · Pulses shorter than {sample_interval_ms} ms may go undetected."
        ));
    }
    MarkStrip {
        source,
        mark_utc_ms,
        sample_interval_ms,
        pre_window_sec,
        post_window_sec,
        tail_pending,
        ticks,
        rel_secs,
        baseline_core_pct,
        suspects,
        protected_names,
        max_access_denied_count,
        events,
        channels,
        hardware,
        verdict,
        headline,
        detail,
        honesty_note,
    }
}

pub fn build_specimen(kind: SpecimenKind) -> MarkStrip {
    use SpecimenKind::*;
    let mark = 1_760_000_000_000;
    let mut baseline = Vec::new();
    let mut ticks = Vec::new();
    for sec in -30..10 {
        let wave = (sec as f32 * 1.7).sin();
        let idle = 6.0 + wave * 0.6;
        let cpu = match (kind, sec) {
            (SingleCorePeg, -7) => 28.0,
            (SingleCorePeg, -6) => 56.0,
            (SingleCorePeg, -5..=1) => 97.4,
            (SingleCorePeg, 2) => 27.0,
            _ => idle,
        };
        let step = if kind == StaircaseHandleClimb {
            [-18, -10, -3].into_iter().filter(|&s| sec >= s).count() as u32 * 64
        } else {
            0
        };
        let mut procs = Vec::new();
        for (pid, name, pct, h, m) in [
            (8124, "OverlayTelemetry.exe", cpu, 612, 148.0 + wave),
            (6012, "VendorHelper.exe", 1.1 + wave * 0.3, 224 + step, 74.0),
            (2228, "dwm.exe", 3.2 - wave, 1416, 315.0 + wave * 2.0),
            (4680, "explorer.exe", 0.8 + wave * 0.6, 2258, 183.0),
        ] {
            procs.push(ProcSample {
                key: ProcKey {
                    pid,
                    creation_time_100ns: 134_000_000_000_000_000 + pid as u64,
                },
                name: name.into(),
                state: ObservationState::Observed,
                core_pct: Some(pct),
                handles: Some(h),
                private_mib: Some(m),
            });
        }
        let total_core_pct = procs.iter().filter_map(|p| p.core_pct).sum::<f32>();
        baseline.push(total_core_pct - cpu + idle);
        for (pid, name) in [
            (904, "services.exe"),
            (4144, "MsMpEng.exe"),
            (724, "csrss.exe"),
        ] {
            procs.push(ProcSample {
                key: ProcKey {
                    pid,
                    creation_time_100ns: 0,
                },
                name: name.into(),
                state: ObservationState::AccessDenied,
                core_pct: None,
                handles: None,
                private_mib: None,
            });
        }
        ticks.push(TickFrame {
            mono_sec: (sec + 30) as f64,
            utc_ms: mark + sec * 1000,
            observed_count: 241,
            access_denied_count: 14,
            total_core_pct,
            procs,
        });
    }
    let wer = "Microsoft-Windows-WerKernel/Operational";
    let mut events = Vec::new();
    if kind == CalmWithProtectedBlindSpot {
        events.push(CorrelatedEvent {
            rel_sec: -7.0,
            utc_ms: mark - 7000,
            channel: wer.into(),
            provider: "Microsoft-Windows-WerKernel".into(),
            event_id: 37,
            severity: EventSeverity::SleepWake,
            summary: "WATCHDOG4400 · Sleep/wake event (non-crash)".into(),
        });
    }
    let disabled = kind == SingleCorePeg;
    let channels = [wer, "System", "Application"]
        .into_iter()
        .map(|name| {
            let state = if name == wer && !events.is_empty() {
                ChannelState::EventsFound
            } else {
                ChannelState::Clean
            };
            ChannelHealth {
                name: name.into(),
                state,
                detail: state.label().into(),
            }
        })
        .chain(std::iter::once(crate::events::wer_health(Some(disabled))))
        .collect();
    let hardware = HardwareSnapshot {
        displays: vec![DisplayPathSnapshot {
            width: 3840,
            height: 2160,
            refresh_num: 240023,
            refresh_den: 1000,
            advanced_color_enabled: Some(true),
            bits_per_channel: Some(10),
        }],
        display_status: "Specimen · 1 active display".into(),
        gpus: vec![GpuVramSnapshot {
            index: 1,
            display_active: Some(true),
            free_mib: Some(2964),
            total_mib: Some(24576),
            floor_mib: 6144,
        }],
        gpu_status: "Specimen · NVML".into(),
        wer_disabled: Some(disabled),
    };
    build_mark_strip(
        StripSource::Specimen(kind),
        mark,
        1000,
        ticks,
        30.0,
        baseline,
        events,
        channels,
        hardware,
        false,
    )
}

pub fn empty_standby_strip(hardware: HardwareSnapshot, channels: Vec<ChannelHealth>) -> MarkStrip {
    build_mark_strip(
        StripSource::Empty,
        0,
        1000,
        vec![],
        0.0,
        vec![],
        vec![],
        channels,
        hardware,
        false,
    )
}
pub fn format_utc_hms(utc_ms: i64) -> String {
    let s = utc_ms.div_euclid(1000).rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use SpecimenKind::*;
    use VerdictKind::*;
    fn live(s: MarkStrip) -> MarkStrip {
        build_mark_strip(
            StripSource::LiveMark {
                mark_index: 1,
                utc_label: String::new(),
            },
            s.mark_utc_ms,
            1000,
            s.ticks,
            30.0,
            vec![],
            s.events,
            s.channels,
            s.hardware,
            false,
        )
    }
    #[test]
    fn clock_wraps() {
        assert_eq!(format_utc_hms(-1), "23:59:59");
        assert_eq!(format_utc_hms(90_061_999), "01:01:01");
    }
    #[test]
    fn specimens() {
        for (kind, v) in SpecimenKind::ALL.into_iter().zip([
            SingleCoreSpike,
            SustainedHandleClimb,
            InconclusiveSubSample,
            CalmBaseline,
        ]) {
            let s = build_specimen(kind);
            assert_eq!(s.verdict, v);
            assert_eq!(s.ticks.len(), 40);
            assert_eq!(s.rel_secs[30], 0.0);
            assert_eq!((s.pre_window_sec, s.post_window_sec), (30.0, 9.0));
            assert!(s.honesty_note.contains("services.exe"));
            assert_eq!(s.max_access_denied_count, 14);
            assert!(s
                .suspects
                .iter()
                .all(|p| p.state == ObservationState::Observed));
        }
    }
    #[test]
    fn peg_details() {
        let s = build_specimen(SingleCorePeg);
        assert_eq!(s.suspects[0].name, "OverlayTelemetry.exe");
        assert_eq!(s.suspects[0].peak_core_pct, 97.4);
        assert_eq!(s.hardware.gpus[0].shortfall_mib(), Some(3180));
        assert_eq!(s.honesty_note.matches("WER").count(), 1);
        assert!(s.honesty_note.contains("WER disabled (Disabled=1)"));
        assert!(s
            .channels
            .iter()
            .any(|c| c.name == "WER" && c.state == ChannelState::Disabled));
        assert!(s
            .channels
            .iter()
            .any(|c| c.name == "Microsoft-Windows-WerKernel/Operational"
                && c.state == ChannelState::Clean));
        assert_eq!(live(s).verdict, SingleCoreSpike);
    }
    #[test]
    fn c1_sleep_is_not_crash() {
        let s = live(build_specimen(CalmWithProtectedBlindSpot));
        assert_eq!(s.verdict, InconclusiveSubSample);
        assert_eq!(s.detail, BLIND);
    }
    #[test]
    fn correlation_window() {
        let mut s = build_specimen(CalmWithProtectedBlindSpot);
        s.events[0].severity = EventSeverity::Warning;
        for (at, v) in [
            (-30.001, InconclusiveSubSample),
            (-30.0, KernelOrDisplayEvent),
            (10.0, KernelOrDisplayEvent),
            (10.01, InconclusiveSubSample),
        ] {
            s.events[0].rel_sec = at;
            assert_eq!(live(s.clone()).verdict, v);
        }
    }
    #[test]
    fn needs_three_consecutive_and_no_release() {
        let mut s = build_specimen(StaircaseHandleClimb);
        assert_eq!(s.suspects[0].name, "VendorHelper.exe");
        assert_eq!(s.suspects[0].net_handle_delta, 192);
        s.ticks.truncate(15);
        assert_eq!(live(s.clone()).verdict, SustainedHandleClimb);
        s.ticks[14].procs[1].handles = Some(224);
        assert_eq!(live(s.clone()).verdict, InconclusiveSubSample);
        s.ticks.pop();
        assert_eq!(live(s).verdict, InconclusiveSubSample);
    }
    #[test]
    fn pid_reuse_is_not_growth() {
        let mut s = build_specimen(StaircaseHandleClimb);
        s.ticks.truncate(18);
        for t in &mut s.ticks[12..] {
            t.procs[1].key.creation_time_100ns += 1;
        }
        assert_eq!(live(s).verdict, InconclusiveSubSample);
    }
    #[test]
    fn memory_growth_release_and_missing() {
        let mut s = build_specimen(SubSecondBlindPulse);
        for t in &mut s.ticks[28..] {
            t.procs[1].private_mib = Some(202.0);
        }
        assert_eq!(live(s.clone()).verdict, PrivateMemClimb);
        for end in [None, Some(74.0)] {
            s.ticks[39].procs[1].private_mib = end;
            assert_eq!(live(s.clone()).verdict, InconclusiveSubSample);
        }
    }
    #[test]
    fn constant_high_and_late_spike_do_not_qualify() {
        let mut s = build_specimen(SingleCorePeg);
        for t in &mut s.ticks {
            t.procs[0].core_pct = Some(65.0);
        }
        s.ticks[33].procs[0].core_pct = Some(110.0);
        assert_eq!(live(s).verdict, InconclusiveSubSample);
    }
    #[test]
    fn thresholds() {
        let mut s = build_specimen(SubSecondBlindPulse);
        s.ticks[0].procs[0].core_pct = Some(25.0);
        s.ticks[32].procs[0].core_pct = Some(60.0);
        assert_eq!(live(s.clone()).verdict, SingleCoreSpike);
        s.ticks[0].procs[0].core_pct = Some(25.1);
        assert_eq!(live(s).verdict, InconclusiveSubSample);
    }
}
