# Milne

**A 30-second pre-stutter black-box seismograph for Windows 11. Press one global hotkey the instant your PC hitches to unroll the 30 seconds *before* the lag, separate single-core CPU pegs from non-returning handle staircases, and correlate Windows Event Logs, exact display refresh rates, and GPU VRAM — without Admin rights.**

[![Windows 11 Native](https://img.shields.io/badge/platform-Windows%2011%20x64-0078D6?style=flat-square)](https://github.com/tuanpham21/milne)
[![Rust + Direct2D 1.1](https://img.shields.io/badge/stack-Rust%20%C2%B7%20Win32%20%C2%B7%20Direct2D%201.1-E09F3E?style=flat-square)](ARCHITECTURE.md)
[![Binary Size](https://img.shields.io/badge/binary-~710%20KB%20single%20.exe-2EA043?style=flat-square)](https://github.com/tuanpham21/milne/releases)
[![CI](https://github.com/tuanpham21/milne/actions/workflows/ci.yml/badge.svg)](https://github.com/tuanpham21/milne/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg?style=flat-square)](LICENSE)

Named after [John Milne](https://en.wikipedia.org/wiki/John_Milne), inventor of the modern horizontal-pendulum seismograph. Built as a single pure-native Rust executable (`~710 KB`, zero Electron, zero WebView, zero background disk writes, zero telemetry).

![Milne Live Showcase](docs/media/milne-demo.gif)
*Interactive drum seismograph scrubbing across a single-core CPU peg, switching to the Light Archival Thermal Paper drum to inspect a non-returning handle staircase, and demonstrating honest 1 Hz blind-pulse reporting.*

---

## Why Milne?

Every time a Windows PC micro-stutters or drops frames, the most valuable evidence — the **5 to 30 seconds right before you noticed** — is already gone by the time Task Manager opens:

- **Total CPU hides single-core pegs:** A background helper pegging one core at `98%` shows up as `2%` total CPU on a 48-thread processor. Milne normalizes every process delta to **single-core percent (`100%` = 1 full logical core)** and keys every process by `(pid, creation_time)` to stay immune to PID reuse.
- **Transient spikes look identical to leaks in a snapshot:** Milne plots handle deltas as **orthogonal step-function staircases** so you immediately see whether handles returned to `0` or climbed across steps without releasing.
- **Silent diagnostics lie by omission:** When Windows Error Reporting is disabled (`Disabled = 1`), or `OpenProcess` hits `ERROR_ACCESS_DENIED` on protected services like `services.exe`, Milne never fabricates `0` or claims "system clean" — it explicitly surfaces `Disabled`, `Access Denied`, and 1 Hz sub-second blind spots.

---

## Real Screenshots

| Dark — Night Lab Oscillograph (`1-Core CPU Peg`) | Light — Archival Thermal Paper Drum (`Handle Staircase`) |
|---|---|
| ![Milne Dark Single-Core Peg](docs/screenshots/01-dark-1core-peg.png) | ![Milne Light Handle Staircase](docs/screenshots/02-light-handle-staircase.png) |

| Honest C1 Blind-Pulse Guard (`100 ms pulse -> Inconclusive`) | Protected Blind Spot & Routine `Sleep/Wake` Separation |
|---|---|
| ![Milne C1 Blind Pulse](docs/screenshots/03-dark-c1-blind-pulse.png) | ![Milne Protected Blind Spot](docs/screenshots/04-dark-protected-sleepwake.png) |

| Responsive Compact Bench (`760×480`, zero overlap) |
|---|
| ![Milne Compact 760x480](docs/screenshots/05-compact-760x480.png) |

---

## How to Use It

1. **Launch `milne.exe`** (or start silently in the System Tray with `--tray` / **View → Start with Windows (in Tray)**).
   - **Global Hotkeys (work from any full-screen game or app without stealing focus):**
     - **`Ctrl + Alt + Shift + L`** — Mark a stutter at `t = 0`: freezes the previous 30 seconds from RAM, appends a `+10s` post-mark tail, and correlates Event Logs + display refresh + GPU VRAM off the UI thread.
     - **`Ctrl + Alt + Shift + K`** — Summon or hide Milne from the System Tray.
   - Closing the window (`X`) parks Milne in the System Tray (releasing cached GPU resources). Use **File → Exit Milne (`Ctrl + Q`)** or the tray menu to quit completely.
2. **Explore immediately with 4 built-in specimens:** Press **`1`–`4`** to inspect realistic 40-second recordings (`Single-Core Peg`, `Handle Staircase`, `100 ms Blind Pulse`, and `Calm Baseline + Protected Blind Spot`) and drag across the drum to scrub any second.
3. **Overlay a calm baseline:** Press **`B`** while your PC is idle to capture a reference baseline, then press **`G`** to overlay it as a dotted ghost trace over future marks.
4. **Export or share:** Press **`Ctrl + C`** to copy a clean plain-text forensic summary, or **`Ctrl + S`** to save a crisp PNG of the full seismograph strip.

### Keyboard Shortcuts

| Key | Action |
|---|---|
| `Ctrl + Alt + Shift + L` *(Global)* | Mark stutter at `t = 0` without stealing foreground focus |
| `Ctrl + Alt + Shift + K` *(Global)* | Summon / hide Milne from System Tray |
| `Space` / `L` | Trigger a live mark from inside the window |
| `A` | Arm / pause the 30s RAM ring buffer (`0%` idle CPU when paused) |
| `B` / `G` | Capture calm baseline / toggle baseline ghost overlay |
| `1` – `4` | Load built-in forensic specimens |
| `←` / `→` / `0` / Drag drum | Scrub cursor by 1s / jump to `t = 0` / drag freely |
| `T` | Toggle Dark (`Night Lab`) ↔ Light (`Archival Paper`) theme |
| `Ctrl + C` / `Ctrl + S` | Copy forensic summary / export PNG strip |
| `Ctrl + Q` | Exit Milne completely |

---

## Verified Overhead & Blind Gate (`milne_spike`)

Milne ships with a self-contained non-admin live verification binary (`milne_spike.exe`) that injects real OS stimuli (64 held `CreateEventW` handles, a `100 ms` transient handle pulse between ticks, a 1-core CPU spin, calm baseline, and protected `services.exe` probing) into the exact same classifier without labels:

| Metric | Measured on Windows 11 (Non-Admin) |
|---|---|
| Blind 5-case classification gate | **5 / 5 PASS** (zero false attribution on `100 ms` pulse & calm baseline) |
| Sampler cost at 1 Hz | **`~6.6 ms / tick` (`0.66%` of 1 logical core)** |
| Ring buffer RAM growth (tick 30 → tick 45) | **`0 bytes` delta** (flat bounded RAM, zero disk writes) |
| Release binary size | **`~710 KB`** standalone `milne.exe` |

---

## Build from Source

**Requirements:** Windows 10/11 (x64), Rust toolchain (`rustc` + `cargo` 1.80+ MSVC), Visual Studio C++ Build Tools + Windows 10/11 SDK (`build.rs` auto-locates `rc.exe` to embed `assets/milne.ico`).

```powershell
# Strict lint + unit tests
cargo clippy --all-targets -- -D warnings
cargo test --all-targets

# Build standalone native release binary (~710 KB) + live spike verifier
cargo build --release

# Run the live non-admin 5-case blind gate
.\target\release\milne_spike.exe

# Launch Milne
.\target\release\milne.exe
```

Useful CLI flags: `--tray`, `--enable-autostart`, `--disable-autostart`, `--dark`, `--light`, `--disarmed`, `--specimen <1..4>`, `--scrub <sec>`, `--vram-floor-mib <MiB>`, `--size <WxH>`.

---

## Honest Strengths & Known Limits

### Strengths
- **Zero-UAC, zero-privacy-creep design:** Never requests Administrator elevation, never installs a kernel driver or Windows service, never captures screenshots, window titles, or command lines (process basenames only).
- **Explicit honesty over fake green lights:** Separates user-mode WER (`HKLM\...\WER\Disabled`) from `Microsoft-Windows-WerKernel/Operational`, filters routine monitor sleep/wake (`WATCHDOG4400–4403`) from real crashes, preserves exact rational `QueryDisplayConfig` refresh rates (never rounding `23.976 Hz` to `24 Hz`), and dynamically loads `nvml.dll` when present.
- **Native Win32 polish:** Custom embedded multi-resolution `.ico`, lock-free UAH dark menu bar, zero-reentrancy outer-loop Win32 effect drain, hardware Direct2D 1.1 with automatic WARP fallback, and pre-`Present()` `FLIP_DISCARD` PNG capture.

### Known Limits
- **1 Hz resolution cannot prove sub-second DPC/ISR glitches:** A 100 ms spike that starts and ends between two 1-second ticks will appear flat — Milne flags this honestly as `INCONCLUSIVE (1 HZ)` instead of guessing. For microsecond kernel/DPC profiling, use elevated tools like WPR or LatencyMon.
- **Protected processes require kernel/Admin privileges:** Without Admin rights, Windows returns `ERROR_ACCESS_DENIED` for protected services (`services.exe`, `csrss.exe`, Defender). Milne counts and lists them as unobservable rather than pretending their handle count is `0`.
- **Windows-only native binary:** Built directly against Win32, Direct2D 1.1, DirectWrite, DXGI, and optional NVML.

---

## Architecture & Companion Instrument

- See [ARCHITECTURE.md](ARCHITECTURE.md) for the telemetry ring design, C1 honesty invariants, and Win32/Direct2D hardening details.
- Licensed under the [MIT License](LICENSE).
- **Companion Instrument:** [**Marey**](https://github.com/tuanpham21/marey) — a companion pure-native Windows 11 optical UI motion microscope (chronophotographs, frame-pacing jank ruler, 30 fps four-witness proof, and spring/cubic-bezier curve extraction) built in the same Braun/Swiss Win32 + Direct2D 1.1 instrument series.
