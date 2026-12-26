# Milne Architecture

Milne is a single-binary native Windows 11 desktop instrument (`~710 KB` compiled Rust) built directly on Win32, Direct3D 11, Direct2D 1.1, DirectWrite, DXGI, and optional dynamic NVML (`nvml.dll`).

## Module Map

| Module | Responsibility |
|---|---|
| `src/model.rs` | Frozen shared domain types (`ProcKey`, `TickFrame`, `MarkStrip`, `SuspectSeries`, `ChannelHealth`, `HardwareSnapshot`, `VerdictKind`, `ViewState`). |
| `src/telemetry.rs` | Fixed-capacity in-RAM `RingSampler` (`30` ticks @ `1 Hz`), fast Windows process enumeration with periodic Toolhelp basename refresh, per-`(pid, creation_time)` CPU/handle/RAM delta tracking, and bounded memory footprint (`0 B` growth after ring fill). |
| `src/events.rs` | Read-only on-mark forensic correlator (runs off the UI thread at `t = 0` and again after the `+10s` post-mark tail finishes): Windows Event Log (`WerKernel/Operational`, `System`, `Application`), `HKLM\...\WER\Disabled`, `QueryDisplayConfig` exact rational refresh rates, and dynamic `LoadLibraryW("nvml.dll")` GPU VRAM queries. |
| `src/analysis.rs` | Hypothesis-elimination classifier (`SingleCoreSpike`, `SustainedHandleClimb`, `PrivateMemClimb`, `KernelOrDisplayEvent`, `InconclusiveSubSample`, `CalmBaseline`) + 4 deterministic 40-tick reference specimens. |
| `src/theme.rs` | Calibrated `Night Lab Oscillograph` (Dark) and `Archival Thermal Paper Drum` (Light) palettes with matching Win32 `COLORREF` menu chrome values. |
| `src/render.rs` | Direct3D 11 + Direct2D 1.1 + DirectWrite seismograph drum renderer with WARP fallback, synchronized single-core CPU & orthogonal staircase handle tracks, baseline ghost overlay, and pre-`Present()` `DXGI_SWAP_EFFECT_FLIP_DISCARD` staging PNG readback. |
| `src/main.rs` | Win32 window shell, System Tray (`Shell_NotifyIconW`), `Local\MilneSeismographSingleton` guard, global hotkeys (`Ctrl+Alt+Shift+L` / `K`), lock-free UAH dark menu bar, zero-reentrancy outer-loop effect drain, and `HKCU\...\Run` startup helper. |
| `src/bin/milne_spike.rs` | Unelevated 5-case live blind verification harness verifying classification accuracy, C1 blind-pulse honesty, `< 1%` 1-core sampling cost, and `0 B` ring RAM drift. |

## Core Engineering Invariants

### 1. Sub-1% Single-Core Sampling Overhead
Calling `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` on every 1-second tick costs `~14–23 ms` on a busy Windows 11 host (`> 2%` of 1 core). Milne combines fast process enumeration with periodic Toolhelp basename refreshes and caches `(pid, creation_time_100ns)` baselines so steady-state sampling stays around **`~6.6 ms / tick` (`0.66%` of 1 logical core)** while tracking newly spiking idle processes that were previously outside the top-24 movers.

### 2. Epistemic Honesty (Zero Fabricated Zeros, Zero False Attribution)
- **Access-denied processes stay unobservable:** Non-admin `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` fails with `ERROR_ACCESS_DENIED (5)` on protected services (`services.exe`, `csrss.exe`, Defender). Milne counts and names them as unobservable rather than reporting `0`.
- **Sub-tick quantum protection:** Sampling faster than `250 ms` divides Windows' `15.625 ms` scheduler tick into inflated CPU percentages. Milne refuses to compute CPU deltas on sub-250 ms intervals and reuses recent ticks on rapid marks.
- **1 Hz C1 blind-pulse guard:** A flat 1 Hz strip on a live mark reports `INCONCLUSIVE (1 HZ)` — explicitly acknowledging that sub-second pulses or protected-process spikes cannot be ruled out.
- **Separated diagnostic channels:** User-mode `WER\Disabled = 1` is tracked independently from `Microsoft-Windows-WerKernel/Operational`, and routine monitor sleep/wake watchdog pairs (`WATCHDOG4400–4403`) are tagged `SleepWake` rather than crashes.

### 3. Win32 `wnd_proc` + Rust `RefCell` Zero-Reentrancy Architecture
Synchronous Win32 calls (`ShowWindow`, `SetForegroundWindow`, `Shell_NotifyIconW`, `DrawMenuBar`, `IFileSaveDialog::Show`, `TrackPopupMenu`) can synchronously re-enter `wnd_proc` on the same thread. Milne enforces three strict rules:
1. Non-client UAH dark menu rendering (`WM_UAHDRAWMENU`, `WM_UAHDRAWMENUITEM`, `WM_NCPAINT`) reads only a lock-free `AtomicBool` and never touches `APP_CELL`.
2. State transitions inside `wnd_proc` queue `PendingUiEffect` / `PendingDialog` values that execute strictly **after** `DispatchMessageW` returns in the outer message loop, outside any `RefCell` borrow.
3. If `WM_CLOSE` ever arrives re-entrantly while `APP_CELL` is borrowed, it re-posts `WM_CLOSE` rather than falling through to `DestroyWindow`.

### 4. `FLIP_DISCARD` Staging Readback Ordering
Under `DXGI_SWAP_EFFECT_FLIP_DISCARD`, backbuffer 0 contents are undefined after `Present()`. PNG export copies backbuffer 0 into a CPU-readable `D3D11_USAGE_STAGING` texture strictly between `ID2D1DeviceContext::EndDraw()` and `IDXGISwapChain1::Present(1, 0)`, guarded by an RAII `Unmap` wrapper.
