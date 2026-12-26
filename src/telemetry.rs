//! The retained ring and CPU history have independent hard limits. No disk sink.
use crate::model::{ObservationState, ProcKey, ProcSample, TickFrame};
use std::collections::{HashMap, VecDeque};
use std::mem::size_of;
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, FILETIME, HANDLE},
    System::{
        Diagnostics::ToolHelp::*,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{
            GetProcessHandleCount, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

// SystemInformation isn't a feature of the shared manifest.
#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTimeAsFileTime(time: *mut FILETIME);
}

const TOP: usize = 24;
const PROTECTED: usize = 8;
const HISTORY: usize = 4096;
const SLOTS: usize = TOP + 1 + PROTECTED;
const NAME_BYTES: usize = 260 * 3; // maximum UTF-8 expansion of szExeFile

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}
fn counter() -> Option<i64> {
    let mut q = 0;
    unsafe { QueryPerformanceCounter(&mut q).ok()? };
    Some(q)
}
fn basename(raw: &[u16]) -> String {
    let s = &raw[..raw.iter().position(|&c| c == 0).unwrap_or(raw.len())];
    String::from_utf16_lossy(s.rsplit(|&c| c == 92 || c == 47).next().unwrap_or_default())
}

pub fn compute_core_pct(delta_cpu_100ns: u64, elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec <= 0.0 {
        return 0.0;
    }
    (delta_cpu_100ns as f64 / (elapsed_sec * 100_000.0)).min(f32::MAX as f64) as f32
}

#[derive(Clone, Copy, Default)]
struct Counters {
    cpu: u64,
    cpu_at: f64,
    core_pct: Option<f32>,
    handles: Option<u32>,
    mem: Option<f32>,
    score: f32,
}
fn measure(h: HANDLE, pid: u32) -> windows::core::Result<(ProcKey, Counters)> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    let mut handles = 0;
    let mut mem = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    unsafe {
        GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user)?;
        let handles = GetProcessHandleCount(h, &mut handles).ok().map(|_| handles);
        let mem = GetProcessMemoryInfo(h, (&raw mut mem).cast(), mem.cb)
            .ok()
            .map(|_| mem.PrivateUsage as f32 / 1_048_576.0);
        Ok((
            ProcKey {
                pid,
                creation_time_100ns: ticks(created),
            },
            Counters {
                cpu: ticks(kernel).saturating_add(ticks(user)),
                handles,
                mem,
                ..Default::default()
            },
        ))
    }
}
fn activity(now: &mut Counters, prev: Option<&Counters>, mono_sec: f64) -> Option<f32> {
    now.cpu_at = mono_sec;
    now.core_pct = None;
    let prev = prev?;
    let elapsed = mono_sec - prev.cpu_at;
    // GetProcessTimes is quantized. Keep the counter AND its timestamp together
    // across rapid mark polls, without suppressing fresh memory/handle readings.
    if elapsed >= 0.25 {
        now.core_pct = Some(compute_core_pct(now.cpu.saturating_sub(prev.cpu), elapsed));
    } else {
        now.cpu = prev.cpu;
        now.cpu_at = prev.cpu_at;
    }
    let dh = now
        .handles
        .zip(prev.handles)
        .map_or(0, |(a, b)| a.saturating_sub(b));
    let dm = now.mem.zip(prev.mem).map_or(0.0, |(a, b)| a - b);
    // Keep a step in view for several subsequent ticks, even after activity stops.
    now.score = (prev.score * 0.80)
        .max(now.core_pct.unwrap_or_default())
        .max(dh as f32 * 2.0)
        .max(dm * 0.5);
    now.core_pct
}
fn retain_best(list: &mut Vec<(f32, ProcSample)>, limit: usize, score: f32, p: ProcSample) {
    let idx = list.partition_point(|(s, _)| *s >= score);
    if idx < limit {
        if list.len() == limit {
            list.pop();
        }
        list.insert(idx, (score, p));
    }
}
fn priority(name: &str) -> f32 {
    if name.eq_ignore_ascii_case("services.exe") {
        3.0
    } else if name.eq_ignore_ascii_case("MsMpEng.exe") {
        2.0
    } else if name.eq_ignore_ascii_case("csrss.exe") {
        1.0
    } else {
        0.0
    }
}

// A full Toolhelp snapshot costs >14 ms on this host on its own. Refresh via
// Toolhelp at arm, every ten ticks and whenever the Win11 fast path is unavailable.
fn toolhelp(mut visit: impl FnMut(u32, &[u16])) -> Option<()> {
    let snap = Owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()? });
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe { Process32FirstW(snap.0, &mut entry).ok()? };
    // Don't let our snapshot handle create a +/-1 step when changing enumerators.
    let own = std::process::id();
    let mut own_name = None;
    loop {
        if entry.th32ProcessID == own {
            own_name = Some(entry.szExeFile);
        } else {
            visit(entry.th32ProcessID, &entry.szExeFile);
        }
        if let Err(e) = unsafe { Process32NextW(snap.0, &mut entry) } {
            if e.code() != ERROR_NO_MORE_FILES.to_hresult() {
                return None;
            }
            break;
        }
    }
    drop(snap);
    if let Some(name) = own_name {
        visit(own, &name);
    }
    Some(())
}

// SYSTEM_BASICPROCESS_INFORMATION (Windows 11 26100.4770+). Only PID and
// basename are consumed. Process identity still comes from GetProcessTimes.
#[repr(C)]
#[derive(Clone, Copy)]
struct BasicProcess {
    next: u32,
    pid: usize,
    parent: usize,
    sequence: u64,
    name_len: u16,
    max_len: u16,
    name_ptr: usize,
}
#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, buf: *mut u64, size: u32, used: *mut u32) -> i32;
}
fn basic_processes(buf: &mut [u64], mut visit: impl FnMut(u32, &[u16])) -> Option<()> {
    const SYSTEM_BASIC_PROCESS_INFORMATION: u32 = 252;
    let mut used = 0;
    let size = std::mem::size_of_val(buf);
    let result = unsafe {
        NtQuerySystemInformation(
            SYSTEM_BASIC_PROCESS_INFORMATION,
            buf.as_mut_ptr(),
            size as u32,
            &mut used,
        )
    };
    if result != 0 || used as usize > size {
        return None;
    }
    let mut pos = 0usize;
    loop {
        if pos.checked_add(size_of::<BasicProcess>())? > used as usize {
            return None;
        }
        // The header is entirely integers. Validate the returned pointer against
        // our buffer before deriving a slice, never dereference it directly.
        let base = buf.as_ptr().cast::<u8>();
        let p = unsafe { base.add(pos).cast::<BasicProcess>().read_unaligned() };
        if p.pid > 4 {
            let start = p.name_ptr.checked_sub(base as usize)?;
            let len = p.name_len as usize;
            if len == 0
                || len > 520
                || (start | len) & 1 != 0
                || start.checked_add(len)? > used as usize
            {
                return None;
            }
            let name =
                unsafe { std::slice::from_raw_parts(base.add(start).cast::<u16>(), len / 2) };
            visit(u32::try_from(p.pid).ok()?, name);
        }
        if p.next == 0 {
            return Some(());
        }
        pos = pos.checked_add(p.next as usize)?;
    }
}

// The first TOP + 1 slots are the observed movers and self. Retain just their
// real preceding measurements, not another process table or any extra names.
struct RetainedTick {
    frame: TickFrame,
    prior: [Option<Counters>; TOP + 1],
}
impl RetainedTick {
    fn new(frame: TickFrame, previous: &HashMap<ProcKey, Counters>) -> Self {
        let mut prior = [None; TOP + 1];
        for (slot, p) in prior.iter_mut().zip(&frame.procs) {
            if p.state == ObservationState::Observed {
                *slot = previous.get(&p.key).copied();
            }
        }
        Self { frame, prior }
    }
    fn restore_previous(&self, previous: &mut TickFrame) {
        for (prior, p) in self.prior.iter().zip(&self.frame.procs) {
            let Some(c) = prior else { continue };
            if previous.procs.iter().any(|old| old.key == p.key) {
                continue;
            }
            // The previous totals already included this PID; only restore the row.
            previous.procs.push(ProcSample {
                key: p.key,
                name: p.name.clone(),
                state: ObservationState::Observed,
                core_pct: c.core_pct,
                handles: c.handles,
                private_mib: c.mem,
            });
        }
    }
}

pub struct RingSampler {
    armed: bool,
    capacity: usize,
    interval_ms: u32,
    origin: i64,
    hz: i64,
    ring: VecDeque<RetainedTick>,
    baseline: Vec<f32>,
    previous: HashMap<ProcKey, Counters>,
    next: HashMap<ProcKey, Counters>,
    process_buffer: Vec<u64>,
    phase: u8,
}
impl Default for RingSampler {
    fn default() -> Self {
        Self::new(30, 1000)
    }
}
impl RingSampler {
    pub fn new(capacity_ticks: usize, interval_ms: u32) -> Self {
        let mut hz = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut hz);
        }
        Self {
            armed: false,
            capacity: capacity_ticks,
            interval_ms,
            origin: counter().unwrap_or_default(),
            hz,
            ring: VecDeque::with_capacity(capacity_ticks),
            baseline: Vec::with_capacity(capacity_ticks),
            previous: HashMap::with_capacity(HISTORY),
            next: HashMap::with_capacity(HISTORY),
            process_buffer: vec![0; 32768],
            phase: 0,
        }
    }
    pub fn is_armed(&self) -> bool {
        self.armed
    }
    pub fn set_armed(&mut self, armed: bool) {
        self.armed = armed;
        if !armed {
            self.ring.clear();
            self.previous.clear();
            self.next.clear();
            self.baseline.clear();
            self.phase = 0;
            self.process_buffer.fill(0);
        }
    }
    pub fn sample_now(&mut self) -> Option<TickFrame> {
        if !self.armed || self.hz <= 0 || self.capacity == 0 {
            return None;
        }
        let mono_sec = (counter()? - self.origin) as f64 / self.hz as f64;
        let mut wall = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut wall) };
        let utc_ms = (ticks(wall) / 10_000) as i64 - 11_644_473_600_000;
        let mut frame = TickFrame {
            mono_sec,
            utc_ms,
            observed_count: 0,
            access_denied_count: 0,
            total_core_pct: 0.0,
            procs: Vec::with_capacity(SLOTS),
        };
        let mut movers: Vec<(f32, ProcSample)> = Vec::with_capacity(TOP);
        let mut protected = Vec::with_capacity(PROTECTED);
        self.next.clear();
        let mut visit = |pid: u32, image: &[u16]| {
            if pid > 4 {
                let result = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                    .map(Owned)
                    .and_then(|h| measure(h.0, pid));
                match result {
                    Ok((key, mut now)) => {
                        let core_pct = activity(&mut now, self.previous.get(&key), mono_sec);
                        frame.total_core_pct += core_pct.unwrap_or_default();
                        frame.observed_count += 1;
                        let own = pid == std::process::id();
                        if own || self.next.len() < HISTORY - 1 {
                            self.next.insert(key, now);
                        }
                        let rank =
                            now.score + now.handles.unwrap_or_default().min(10000) as f32 / 10000.0;
                        if own || movers.len() < TOP || rank > movers[TOP - 1].0 {
                            let sample = ProcSample {
                                key,
                                name: basename(image),
                                state: ObservationState::Observed,
                                core_pct,
                                handles: now.handles,
                                private_mib: now.mem,
                            };
                            if own {
                                frame.procs.push(sample);
                            } else {
                                retain_best(&mut movers, TOP, rank, sample);
                            }
                        }
                    }
                    Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                        frame.access_denied_count += 1;
                        let name = basename(image);
                        retain_best(
                            &mut protected,
                            PROTECTED,
                            priority(&name),
                            ProcSample {
                                key: ProcKey {
                                    pid,
                                    creation_time_100ns: 0,
                                },
                                name,
                                state: ObservationState::AccessDenied,
                                core_pct: None,
                                handles: None,
                                private_mib: None,
                            },
                        );
                    }
                    // A PID may disappear between the snapshot and OpenProcess. It isn't a denial.
                    Err(_) => {}
                }
            }
        };
        if self.phase == 0 {
            toolhelp(visit)?;
        } else if basic_processes(&mut self.process_buffer, &mut visit).is_none() {
            // Restart with an empty frame: a rejected record may follow valid ones.
            self.phase = 0;
            return self.sample_now();
        }
        self.phase = (self.phase + 1) % 10;
        frame
            .procs
            .extend(movers.into_iter().chain(protected).map(|(_, p)| p));
        let output = frame.clone();
        for p in &mut frame.procs {
            p.name
                .reserve_exact(NAME_BYTES.saturating_sub(p.name.len()));
        }
        if self.ring.len() == self.capacity {
            self.ring.pop_front();
        }
        self.ring
            .push_back(RetainedTick::new(frame, &self.previous));
        std::mem::swap(&mut self.previous, &mut self.next);
        Some(output)
    }
    pub fn filled_seconds(&self) -> f64 {
        self.ring.len() as f64 * self.interval_ms as f64 / 1000.0
    }
    pub fn capacity_seconds(&self) -> f64 {
        self.capacity as f64 * self.interval_ms as f64 / 1000.0
    }
    pub fn live_access_denied_count(&self) -> u32 {
        self.ring.back().map_or(0, |t| t.frame.access_denied_count)
    }
    pub fn snapshot_pre_ticks(&self) -> Vec<TickFrame> {
        // Reconstruct only within this snapshot. No baseline before the oldest
        // retained tick and no inferred zero for new or reused process IDs.
        let mut ticks = Vec::with_capacity(self.ring.len());
        for t in &self.ring {
            if let Some(previous) = ticks.last_mut() {
                t.restore_previous(previous);
            }
            ticks.push(t.frame.clone());
        }
        ticks
    }
    pub fn capture_baseline_from_ring(&mut self) {
        self.baseline.clear();
        self.baseline
            .extend(self.ring.iter().map(|t| t.frame.total_core_pct));
    }
    pub fn baseline_curve(&self, len: usize) -> Vec<f32> {
        if self.baseline.is_empty() {
            return vec![0.0; len];
        }
        (0..len)
            .map(|i| self.baseline[i * (self.baseline.len() - 1) / len.saturating_sub(1).max(1)])
            .collect()
    }
    /// Retained ring allocations (not RSS, caller-owned clones or scratch maps).
    pub fn ring_heap_estimate_bytes(&self) -> usize {
        self.ring.capacity() * size_of::<RetainedTick>()
            + self
                .ring
                .iter()
                .map(|tick| {
                    let t = &tick.frame;
                    t.procs.capacity() * size_of::<ProcSample>()
                        + t.procs.iter().map(|p| p.name.capacity()).sum::<usize>()
                })
                .sum::<usize>()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_core_is_not_machine_percent() {
        assert_eq!(compute_core_pct(10_000_000, 1.0), 100.0);
        assert_eq!(compute_core_pct(10_000_000, 0.5), 200.0);
        for t in [0.0, -1.0, f64::NAN] {
            assert_eq!(compute_core_pct(10, t), 0.0);
        }
    }
    #[test]
    fn paths_and_trailing_buffer_are_discarded() {
        assert_eq!(
            basename(
                &"C:\\user/test.exe\0secret"
                    .encode_utf16()
                    .collect::<Vec<_>>()
            ),
            "test.exe"
        );
    }
    #[test]
    fn reused_pid_and_counter_reset() {
        let a = ProcKey {
            pid: 8,
            creation_time_100ns: 1,
        };
        let b = ProcKey {
            creation_time_100ns: 2,
            ..a
        };
        let mut now = Counters {
            cpu: 10,
            ..Default::default()
        };
        let map = HashMap::from([(a, now)]);
        now.cpu = 2;
        assert_eq!(activity(&mut now, map.get(&b), 1.0), None);
        assert_eq!(activity(&mut now, map.get(&a), 1.0), Some(0.0));
    }
    #[test]
    fn rapid_marks_preserve_cpu_anchor_and_fresh_counters() {
        let mut prev = Counters {
            cpu: 100,
            handles: Some(10),
            ..Default::default()
        };
        for t in [0.004, 0.12, 0.249] {
            let mut now = Counters {
                cpu: 156_350,
                handles: Some(74),
                mem: Some(240.0),
                ..Default::default()
            };
            assert_eq!(activity(&mut now, Some(&prev), t), None);
            assert_eq!((now.cpu, now.cpu_at), (100, 0.0));
            assert_eq!((now.handles, now.mem), (Some(74), Some(240.0)));
            prev = now;
        }
        let mut next = Counters {
            cpu: 156_350,
            ..Default::default()
        };
        assert_eq!(activity(&mut next, Some(&prev), 0.25), Some(6.25));
    }
    #[test]
    fn external_mover_enters_top_after_idle_baseline() {
        use crate::model::{HardwareSnapshot, StripSource, VerdictKind};
        let key = ProcKey {
            pid: 12345,
            creation_time_100ns: 88,
        };
        for (cpu, jump, expected) in [
            (9_000_000, 0, VerdictKind::SingleCoreSpike),
            (0, 64, VerdictKind::SustainedHandleClimb),
        ] {
            let mut sampler = RingSampler::default();
            let mut previous = HashMap::new();
            for i in 0..5 {
                let mut movers = Vec::with_capacity(TOP);
                let mut now = Counters {
                    cpu: if i >= 2 { cpu } else { 0 },
                    handles: Some(if i >= 2 { 12 + jump } else { 12 }),
                    ..Default::default()
                };
                let pct = activity(&mut now, previous.get(&key), i as f64);
                let external = ProcSample {
                    key,
                    name: "external.exe".into(),
                    state: ObservationState::Observed,
                    core_pct: pct,
                    handles: now.handles,
                    private_mib: None,
                };
                for pid in 100..100 + TOP as u32 {
                    let mut other = external.clone();
                    other.key.pid = pid;
                    other.name = "steady.exe".into();
                    other.core_pct = Some(5.0);
                    other.handles = Some(50);
                    retain_best(&mut movers, TOP, 5.0, other);
                }
                retain_best(&mut movers, TOP, now.score, external);
                let frame = TickFrame {
                    mono_sec: i as f64,
                    utc_ms: i * 1000,
                    observed_count: TOP as u32 + 1,
                    access_denied_count: 0,
                    total_core_pct: 120.0 + pct.unwrap_or_default(),
                    procs: movers.into_iter().map(|(_, p)| p).collect(),
                };
                assert_eq!(frame.procs.iter().any(|p| p.key == key), i >= 2);
                sampler.ring.push_back(RetainedTick::new(frame, &previous));
                previous.insert(key, now);
            }
            let ticks = sampler.snapshot_pre_ticks();
            assert_eq!(ticks[1].observed_count, 25);
            assert_eq!(ticks[1].total_core_pct, 120.0);
            let s = crate::analysis::build_mark_strip(
                StripSource::LiveMark {
                    mark_index: 1,
                    utc_label: String::new(),
                },
                4000,
                1000,
                ticks,
                4.0,
                vec![],
                vec![],
                vec![],
                HardwareSnapshot::default(),
                false,
            );
            assert_eq!(s.verdict, expected);
            let lead = &s.suspects[0];
            assert_eq!(lead.key, key);
            assert_eq!(lead.core_pct[1], Some(0.0));
            assert_eq!(lead.net_handle_delta, i64::from(jump));
            assert_eq!(lead.peak_core_pct, if jump == 0 { 90.0 } else { 0.0 });
        }
    }
    #[test]
    fn ring_wrap_and_disarm() {
        let mut s = RingSampler::new(2, 500);
        assert!(s.sample_now().is_none());
        s.set_armed(true);
        for _ in 0..4 {
            let t = s.sample_now().unwrap();
            assert!(t.procs.len() <= SLOTS);
            assert!(t.utc_ms > 1_600_000_000_000);
            assert!(t
                .procs
                .iter()
                .filter(|p| p.state == ObservationState::AccessDenied)
                .all(|p| p.handles.is_none() && p.core_pct.is_none() && p.private_mib.is_none()));
        }
        assert_eq!(s.filled_seconds(), 1.0);
        assert_eq!(s.snapshot_pre_ticks().len(), 2);
        s.capture_baseline_from_ring();
        assert_eq!(s.baseline_curve(3).len(), 3);
        s.set_armed(false);
        assert_eq!(s.filled_seconds(), 0.0);
        assert_eq!(s.baseline_curve(2), [0.0, 0.0]);
        s.set_armed(true);
        assert!(s
            .sample_now()
            .unwrap()
            .procs
            .iter()
            .all(|p| p.core_pct.is_none()));
    }
    #[test]
    fn fast_and_full_enumeration_agree_on_self() {
        let mut buf = vec![0; 32768];
        let mut full = None;
        let mut fast = None;
        toolhelp(|pid, raw| {
            if pid == std::process::id() {
                full = Some(basename(raw))
            }
        })
        .unwrap();
        assert!(full.is_some());
        let result = basic_processes(&mut buf, |pid, raw| {
            if pid == std::process::id() {
                fast = Some(basename(raw))
            }
        });
        if result.is_some() {
            assert_eq!(fast, full);
        } else {
            eprintln!("Toolhelp fallback on this Windows build");
        }
    }
    #[test]
    fn default_window() {
        let s = RingSampler::default();
        assert_eq!(s.capacity_seconds(), 30.0);
        assert!(!s.is_armed());
    }
}
