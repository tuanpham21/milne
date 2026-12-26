//! Real, unelevated stimuli; all scenarios use the identical live classifier.
use milne::{
    analysis::build_mark_strip, events::collect_on_mark_forensics, model::*, telemetry::RingSampler,
};
use serde_json::{json, Value};
use std::{
    process::{self, ExitCode},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};

// Default security and unnamed events only; no Win32_Security dependency.
#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(
        attributes: *const std::ffi::c_void,
        manual: i32,
        initial: i32,
        name: *const u16,
    ) -> HANDLE;
}

struct Held(HANDLE);
impl Drop for Held {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn step() -> windows::core::Result<Vec<Held>> {
    (0..64)
        .map(|_| {
            let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            if h.is_invalid() {
                Err(windows::core::Error::from_thread())
            } else {
                Ok(Held(h))
            }
        })
        .collect()
}
fn classify(sampler: &RingSampler, start: usize) -> MarkStrip {
    // Use the same reconstructed strip as a real mark, with no earlier scenario.
    let ticks = sampler.snapshot_pre_ticks().split_off(start);
    let t = ticks.last().unwrap();
    let (utc_ms, mono_sec) = (t.utc_ms, t.mono_sec);
    build_mark_strip(
        StripSource::LiveMark {
            mark_index: 1,
            utc_label: String::new(),
        },
        utc_ms,
        1000,
        ticks,
        mono_sec,
        vec![],
        vec![],
        vec![],
        HardwareSnapshot::default(),
        false,
    )
}
fn attributed(s: &MarkStrip, kind: VerdictKind) -> bool {
    s.verdict == kind
        && s.suspects.first().is_some_and(|p| {
            p.key.pid == process::id() && p.name.eq_ignore_ascii_case("milne_spike.exe")
        })
}
fn score(case: &str, strip: &MarkStrip, pass: bool) -> Value {
    let lead = strip.suspects.first().filter(|_| {
        !matches!(
            strip.verdict,
            VerdictKind::InconclusiveSubSample | VerdictKind::CalmBaseline
        )
    });
    json!({
        "case": case,
        "pass": pass,
        "verdict": format!("{:?}",strip.verdict),
        "process": lead.map(|s|&s.name),
        "peak_core_pct": lead.map(|s|s.peak_core_pct),
        "net_handles": lead.map(|s|s.net_handle_delta),
        "sustained_ticks": lead.map(|s|s.sustained_handle_ticks)
    })
}
fn probe(mark: i64) -> Value {
    let (events, channels, hw) = collect_on_mark_forensics(mark, 60.0, 15.0);
    json!({
        "wer_disabled": hw.wer_disabled,
        "display_status": hw.display_status,
        "displays": hw.displays.iter().map(|d|json!({
        "mode": d.format_short(),
        "num": d.refresh_num,
        "den": d.refresh_den
    })).collect::<Vec<_>>(),
        "gpu_status": hw.gpu_status,
        "gpus": hw.gpus.iter().map(|g|json!({
        "index": g.index,
        "active": g.display_active,
        "free_mib": g.free_mib,
        "total_mib": g.total_mib,
        "shortfall_mib": g.shortfall_mib()
    })).collect::<Vec<_>>(),
        "event_count": events.len(),
        "channels": channels.iter().map(|c|json!({
        "name": c.name,
        "state": format!("{:?}",c.state),
        "detail": c.detail
    })).collect::<Vec<_>>()
    })
}
fn run() -> Result<(Value, bool), Box<dyn std::error::Error>> {
    use VerdictKind::*;
    let mut sampler = RingSampler::default();
    sampler.set_armed(true);
    let mut sample_time = Duration::ZERO;
    let mut held = Vec::new();
    let mut spin = None;
    let mut scores = vec![];
    let mut heap30 = 0;
    let mut seen = false;
    let mut bad = false;
    let mut denied = 0;
    let mut mark = 0;
    let mut pulse_ms = 0.0;
    let start = Instant::now();
    for i in 0..45 {
        let due = start + Duration::from_secs(i);
        thread::sleep(due.saturating_duration_since(Instant::now()));
        let begin = Instant::now();
        let t = sampler
            .sample_now()
            .ok_or("Could not capture process snapshot")?;
        sample_time += begin.elapsed();
        denied = denied.max(t.access_denied_count);
        for p in t
            .procs
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case("services.exe"))
        {
            seen |= p.state == ObservationState::AccessDenied && t.access_denied_count > 0;
            bad |= (p.state == ObservationState::Observed && p.handles == Some(0))
                || (p.state == ObservationState::AccessDenied
                    && (p.handles.is_some() || p.core_pct.is_some() || p.private_mib.is_some()));
        }
        if i == 29 {
            heap30 = sampler.ring_heap_estimate_bytes();
            mark = t.utc_ms;
        }
        match i {
            1 => held = step()?,
            5 => {
                let strip = classify(&sampler, 0);
                held.clear();
                scores.push(score(
                    "64 handles held",
                    &strip,
                    attributed(&strip, SustainedHandleClimb),
                ));
            }
            7 => {
                let begin = Instant::now();
                let pulse = step()?;
                thread::sleep(Duration::from_millis(100));
                drop(pulse);
                pulse_ms = begin.elapsed().as_secs_f64() * 1000.0;
            }
            9 => {
                let strip = classify(&sampler, 6);
                scores.push(score(
                    "100 ms handle pulse",
                    &strip,
                    strip.verdict == InconclusiveSubSample && pulse_ms < 1000.0,
                ));
            }
            11 => {
                spin = Some(thread::spawn(|| {
                    let stop = Instant::now() + Duration::from_millis(1500);
                    while Instant::now() < stop {
                        std::hint::spin_loop();
                    }
                }));
            }
            13 => {
                if let Some(worker) = spin.take() {
                    worker.join().map_err(|_| "spin thread failed")?;
                }
                let strip = classify(&sampler, 10);
                scores.push(score(
                    "Single-core CPU load",
                    &strip,
                    attributed(&strip, SingleCoreSpike),
                ));
            }
            17 => {
                let strip = classify(&sampler, 14);
                scores.push(score(
                    "Calm baseline",
                    &strip,
                    matches!(strip.verdict, InconclusiveSubSample | CalmBaseline),
                ));
            }
            _ => {}
        }
    }
    scores.push(json!({
        "case": "services.exe",
        "pass": seen&&!bad,
        "seen_denied": seen,
        "invalid_reading": bad,
        "max_denied": denied
    }));
    let avg = sample_time.as_secs_f64() * 1000.0 / 45.0;
    let pct = avg / 10.0;
    let heap45 = sampler.ring_heap_estimate_bytes();
    let passed = scores.iter().filter(|s| s["pass"] == true).count();
    let ok = passed >= 4 && scores[1]["pass"] == true && scores[3]["pass"] == true && pct < 1.0;
    let report = json!({
        "result": if ok{"PASS"}else{"FAIL"},
        "passed": passed,
        "cases": scores,
        "pulse_ms": pulse_ms,
        "avg_sample_ms": avg,
        "equivalent_core_pct_1hz": pct,
        "ring_heap_bytes": {"tick30": heap30,
        "tick45": heap45,
        "delta": heap45 as i64-heap30 as i64},
        "forensics": probe(mark)
    });
    Ok((report, ok))
}
fn main() -> ExitCode {
    let (report, ok) =
        run().unwrap_or_else(|e| (json!({"result":"FAIL","error":e.to_string()}), false));
    println!("{report:#}");
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
