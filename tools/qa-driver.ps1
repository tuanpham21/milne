# Unattended Private-Desktop Visual QA & Showcase Recorder for Milne (CreateDesktopW + PrintWindow)
# Runs compiled milne.exe on an isolated Win32 desktop without stealing focus or touching the live desktop.
[CmdletBinding()]
param(
  [string]$ExePath = '',
  [string]$OutDir  = '',
  [switch]$RecordShowcase
)
$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path $PSScriptRoot -Parent
if ([string]::IsNullOrWhiteSpace($ExePath)) { $ExePath = Join-Path $repoRoot 'target\release\milne.exe' }
if ([string]::IsNullOrWhiteSpace($OutDir))  { $OutDir  = Join-Path $repoRoot 'qa_out' }
if (!(Test-Path $ExePath)) { throw "Missing executable: $ExePath" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Add-Type -ReferencedAssemblies 'System.Drawing' -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

public static class MilneQaDriver {
    const uint DESKTOP_ALL = 0x000F01FF;
    const uint PW_RENDERFULLCONTENT = 0x00000002;
    const uint WM_CLOSE = 0x0010;
    const uint WM_KEYDOWN = 0x0100;
    const uint WM_KEYUP = 0x0101;
    const uint WM_APP_SNAPSHOT = 0x8002;   // WM_APP + 2
    const uint WM_APP_SET_SCRUB = 0x8003;  // WM_APP + 3
    const uint WM_APP_ACTIVATE = 0x8004;   // WM_APP + 4

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO {
        public int cb;
        public string lpReserved, lpDesktop, lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public uint dwProcessId, dwThreadId; }
    [StructLayout(LayoutKind.Sequential)]
    struct RECT { public int Left, Top, Right, Bottom; }

    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr val);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktopW(string name, IntPtr dev, IntPtr devmode, uint flags, uint access, IntPtr sa);
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint tid);
    [DllImport("user32.dll")] static extern bool SetThreadDesktop(IntPtr desk);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desk);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr h, uint code);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT rc);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);

    static bool CaptureWindowPng(IntPtr hwnd, string pngPath) {
        RECT rc;
        if (!GetWindowRect(hwnd, out rc)) return false;
        int w = rc.Right - rc.Left, h = rc.Bottom - rc.Top;
        if (w < 16 || h < 16) return false;
        using (var bmp = new Bitmap(w, h, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(bmp)) {
                IntPtr hdc = g.GetHdc();
                bool ok = PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT);
                g.ReleaseHdc(hdc);
                if (!ok) return false;
            }
            bmp.Save(pngPath, ImageFormat.Png);
            return true;
        }
    }

    static void Key(IntPtr hwnd, int vk, int waitMs) {
        PostMessageW(hwnd, WM_KEYDOWN, new IntPtr(vk), IntPtr.Zero);
        PostMessageW(hwnd, WM_KEYUP, new IntPtr(vk), IntPtr.Zero);
        Thread.Sleep(waitMs);
    }

    static void SnapRepeat(IntPtr hwnd, string dir, ref int idx, int repeat) {
        string first = Path.Combine(dir, string.Format("frame_{0:0000}.png", idx));
        if (!CaptureWindowPng(hwnd, first)) return;
        idx++;
        for (int r = 1; r < repeat; r++) {
            File.Copy(first, Path.Combine(dir, string.Format("frame_{0:0000}.png", idx)), true);
            idx++;
        }
    }

    public static string RunSuite(string exePath, string outDir) {
        SetProcessDpiAwarenessContext(new IntPtr(-4));
        string result = null;
        Exception workerErr = null;
        var worker = new Thread(() => {
            try { result = RunSuiteOnCleanThread(exePath, outDir); } catch (Exception ex) { workerErr = ex; }
        });
        worker.SetApartmentState(ApartmentState.MTA);
        worker.Start();
        worker.Join();
        if (workerErr != null) throw workerErr;
        return result;
    }

    static string RunSuiteOnCleanThread(string exePath, string outDir) {
        string deskName = "MilneQaDesk_" + Guid.NewGuid().ToString("N").Substring(0, 8);
        IntPtr orig = GetThreadDesktop(GetCurrentThreadId());
        IntPtr desk = CreateDesktopW(deskName, IntPtr.Zero, IntPtr.Zero, 0, DESKTOP_ALL, IntPtr.Zero);
        if (desk == IntPtr.Zero || !SetThreadDesktop(desk)) throw new Exception("Desktop init failed");

        var log = new System.Collections.Generic.List<string>();
        try {
            var cases = new[] {
                new { Name = "01_dark_spec1_1core", Args = "--dark --specimen 1 --scrub -3 --size 1160x740", Slot = 1 },
                new { Name = "02_light_spec2_staircase", Args = "--light --specimen 2 --scrub -4 --size 1160x740", Slot = 2 },
                new { Name = "03_dark_spec3_c1_blind", Args = "--dark --specimen 3 --scrub 0 --size 1160x740", Slot = 3 },
                new { Name = "04_dark_spec4_protected", Args = "--dark --specimen 4 --scrub 0 --size 1160x740", Slot = 4 },
                new { Name = "05_dark_minsize_760x480", Args = "--dark --specimen 1 --scrub -3 --size 760x480", Slot = 5 },
                new { Name = "06_dark_live_mark", Args = "--dark --live-mark --size 1280x800", Slot = 6 }
            };

            foreach (var c in cases) {
                string smokeJson = Path.Combine(outDir, c.Name + "_smoke.json");
                string cmd = "\"" + exePath + "\" " + c.Args + " --capture-dir \"" + outDir + "\" --smoke-json \"" + smokeJson + "\"";
                var si = new STARTUPINFO { cb = Marshal.SizeOf(typeof(STARTUPINFO)), lpDesktop = deskName };
                PROCESS_INFORMATION pi;
                if (!CreateProcessW(exePath, cmd, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, Path.GetDirectoryName(exePath), ref si, out pi))
                    throw new Exception("CreateProcessW failed for " + c.Name);
                try {
                    IntPtr hwnd = IntPtr.Zero;
                    for (int t = 0; t < 60 && hwnd == IntPtr.Zero; t++) { Thread.Sleep(100); hwnd = FindWindowW("MilneSeismographWnd", null); }
                    if (hwnd == IntPtr.Zero) throw new Exception("Window not found for " + c.Name);
                    Thread.Sleep(c.Name.Contains("live_mark") ? 1800 : 500);
                    PostMessageW(hwnd, WM_APP_SNAPSHOT, new IntPtr(c.Slot), IntPtr.Zero);
                    Thread.Sleep(400);
                    string pwPng = Path.Combine(outDir, c.Name + "_printwindow.png");
                    bool pwOk = CaptureWindowPng(hwnd, pwPng);
                    PostMessageW(hwnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
                    if (WaitForSingleObject(pi.hProcess, 4000) != 0) TerminateProcess(pi.hProcess, 1);
                    string snapPng = Path.Combine(outDir, string.Format("snap_{0:00}.png", c.Slot));
                    log.Add(c.Name + ": printWindow=" + pwOk + " backbuffer=" + File.Exists(snapPng) + " smoke=" + File.Exists(smokeJson));
                } finally {
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                }
            }

            // Case 7: Tray hide -> WM_APP_ACTIVATE restore -> true exit
            {
                string smokeJson = Path.Combine(outDir, "07_tray_lifecycle_smoke.json");
                string cmd = "\"" + exePath + "\" --dark --specimen 1 --tray-close-hides --capture-dir \"" + outDir + "\" --smoke-json \"" + smokeJson + "\"";
                var si = new STARTUPINFO { cb = Marshal.SizeOf(typeof(STARTUPINFO)), lpDesktop = deskName };
                PROCESS_INFORMATION pi;
                if (!CreateProcessW(exePath, cmd, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, Path.GetDirectoryName(exePath), ref si, out pi))
                    throw new Exception("CreateProcessW failed for tray test");
                try {
                    IntPtr hwnd = IntPtr.Zero;
                    for (int t = 0; t < 60 && hwnd == IntPtr.Zero; t++) { Thread.Sleep(100); hwnd = FindWindowW("MilneSeismographWnd", null); }
                    Thread.Sleep(350);
                    bool vis1 = IsWindowVisible(hwnd);
                    PostMessageW(hwnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
                    Thread.Sleep(350);
                    bool vis2 = IsWindowVisible(hwnd);
                    bool stillAlive = WaitForSingleObject(pi.hProcess, 50) != 0;
                    PostMessageW(hwnd, WM_APP_ACTIVATE, IntPtr.Zero, IntPtr.Zero);
                    Thread.Sleep(350);
                    bool vis3 = IsWindowVisible(hwnd);
                    PostMessageW(hwnd, 0x0111, new IntPtr(1004), IntPtr.Zero); // CMD_FILE_EXIT
                    bool exited = WaitForSingleObject(pi.hProcess, 4000) == 0;
                    if (!exited) TerminateProcess(pi.hProcess, 1);
                    log.Add("07_tray_lifecycle: vis_init=" + vis1 + " hidden_on_close=" + (!vis2 && stillAlive) + " restored_on_activate=" + vis3 + " clean_exit=" + exited);
                } finally {
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                }
            }
        } finally {
            SetThreadDesktop(orig);
            CloseDesktop(desk);
        }
        return string.Join("\n", log);
    }

    public static int RecordDemo(string exePath, string frameDir) {
        SetProcessDpiAwarenessContext(new IntPtr(-4));
        int count = 0;
        Exception err = null;
        var worker = new Thread(() => {
            try { count = RecordDemoOnCleanThread(exePath, frameDir); } catch (Exception ex) { err = ex; }
        });
        worker.SetApartmentState(ApartmentState.MTA);
        worker.Start();
        worker.Join();
        if (err != null) throw err;
        return count;
    }

    static int RecordDemoOnCleanThread(string exePath, string frameDir) {
        string deskName = "MilneDemo_" + Guid.NewGuid().ToString("N").Substring(0, 8);
        IntPtr orig = GetThreadDesktop(GetCurrentThreadId());
        IntPtr desk = CreateDesktopW(deskName, IntPtr.Zero, IntPtr.Zero, 0, DESKTOP_ALL, IntPtr.Zero);
        if (desk == IntPtr.Zero || !SetThreadDesktop(desk)) throw new Exception("Desktop init failed");

        int idx = 0;
        try {
            string cmd = "\"" + exePath + "\" --dark --specimen 1 --scrub -12 --size 1160x740 --capture-dir \"" + frameDir + "\"";
            var si = new STARTUPINFO { cb = Marshal.SizeOf(typeof(STARTUPINFO)), lpDesktop = deskName };
            PROCESS_INFORMATION pi;
            if (!CreateProcessW(exePath, cmd, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, Path.GetDirectoryName(exePath), ref si, out pi))
                throw new Exception("CreateProcessW failed for demo");
            try {
                IntPtr hwnd = IntPtr.Zero;
                for (int t = 0; t < 60 && hwnd == IntPtr.Zero; t++) { Thread.Sleep(100); hwnd = FindWindowW("MilneSeismographWnd", null); }
                if (hwnd == IntPtr.Zero) throw new Exception("Window not found");
                Thread.Sleep(500);

                // Scene 1: Dark Night Lab — Specimen 01 1-Core CPU Peg, scrubbing across the spike into t=0
                SnapRepeat(hwnd, frameDir, ref idx, 10);
                for (int tenth = -110; tenth <= 20; tenth += 10) {
                    PostMessageW(hwnd, WM_APP_SET_SCRUB, new IntPtr(tenth), IntPtr.Zero);
                    Thread.Sleep(90);
                    SnapRepeat(hwnd, frameDir, ref idx, 2);
                }
                SnapRepeat(hwnd, frameDir, ref idx, 10);

                // Scene 2: Light Archival Thermal Paper Drum — Specimen 02 Non-Returning Handle Staircase
                Key(hwnd, 0x54, 240); // T (Light)
                Key(hwnd, 0x32, 240); // 2 (Specimen 02)
                PostMessageW(hwnd, WM_APP_SET_SCRUB, new IntPtr(-200), IntPtr.Zero);
                Thread.Sleep(180);
                SnapRepeat(hwnd, frameDir, ref idx, 8);
                for (int tenth = -180; tenth <= 0; tenth += 20) {
                    PostMessageW(hwnd, WM_APP_SET_SCRUB, new IntPtr(tenth), IntPtr.Zero);
                    Thread.Sleep(90);
                    SnapRepeat(hwnd, frameDir, ref idx, 2);
                }
                SnapRepeat(hwnd, frameDir, ref idx, 12);

                // Scene 3: Back to Dark — Specimen 03 C1 Blind Pulse Honesty (flat 1 Hz -> Inconclusive)
                Key(hwnd, 0x54, 240); // T (Dark)
                Key(hwnd, 0x33, 240); // 3 (Specimen 03)
                PostMessageW(hwnd, WM_APP_SET_SCRUB, new IntPtr(0), IntPtr.Zero);
                Thread.Sleep(180);
                SnapRepeat(hwnd, frameDir, ref idx, 16);

                // Scene 4: Specimen 04 Calm Baseline + Protected Services Blind Spot + Sleep/Wake Pin
                Key(hwnd, 0x34, 240); // 4 (Specimen 04)
                PostMessageW(hwnd, WM_APP_SET_SCRUB, new IntPtr(0), IntPtr.Zero);
                Thread.Sleep(180);
                SnapRepeat(hwnd, frameDir, ref idx, 16);

                PostMessageW(hwnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
                if (WaitForSingleObject(pi.hProcess, 4000) != 0) TerminateProcess(pi.hProcess, 1);
            } finally {
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
            }
        } finally {
            SetThreadDesktop(orig);
            CloseDesktop(desk);
        }
        return idx;
    }
}
'@

[MilneQaDriver]::RunSuite($ExePath, $OutDir)

if ($RecordShowcase) {
  $repoRoot = Split-Path $PSScriptRoot -Parent
  $shotDir  = Join-Path $repoRoot 'docs\screenshots'
  $mediaDir = Join-Path $repoRoot 'docs\media'
  $frameDir = Join-Path $OutDir 'demo_frames'
  New-Item -ItemType Directory -Force -Path $shotDir, $mediaDir, $frameDir | Out-Null
  Get-ChildItem -Path $frameDir -Filter '*.png' -ErrorAction SilentlyContinue | Remove-Item -Force

  Copy-Item -Force (Join-Path $OutDir '01_dark_spec1_1core_printwindow.png')    (Join-Path $shotDir '01-dark-1core-peg.png')
  Copy-Item -Force (Join-Path $OutDir '02_light_spec2_staircase_printwindow.png') (Join-Path $shotDir '02-light-handle-staircase.png')
  Copy-Item -Force (Join-Path $OutDir '03_dark_spec3_c1_blind_printwindow.png')   (Join-Path $shotDir '03-dark-c1-blind-pulse.png')
  Copy-Item -Force (Join-Path $OutDir '04_dark_spec4_protected_printwindow.png')  (Join-Path $shotDir '04-dark-protected-sleepwake.png')
  Copy-Item -Force (Join-Path $OutDir '05_dark_minsize_760x480_printwindow.png')  (Join-Path $shotDir '05-compact-760x480.png')

  $frames = [MilneQaDriver]::RecordDemo($ExePath, $frameDir)
  Write-Output "Recorded $frames demo frames"

  $palette = Join-Path $frameDir 'palette.png'
  $gifOut  = Join-Path $mediaDir 'milne-demo.gif'
  $mp4Out  = Join-Path $mediaDir 'milne-demo.mp4'
  $pattern = Join-Path $frameDir 'frame_%04d.png'
  & ffmpeg -y -loglevel error -framerate 10 -i $pattern -vf "scale=960:-2:flags=lanczos,palettegen=max_colors=192:stats_mode=diff" $palette
  if ($LASTEXITCODE -ne 0) { throw "ffmpeg palettegen failed" }
  & ffmpeg -y -loglevel error -framerate 10 -i $pattern -i $palette -lavfi "scale=960:-2:flags=lanczos[x];[x][1:v]paletteuse=dither=sierra2_4a:diff_mode=rectangle" $gifOut
  if ($LASTEXITCODE -ne 0) { throw "ffmpeg gif failed" }
  & ffmpeg -y -loglevel error -framerate 10 -i $pattern -vf "scale=trunc(iw/2)*2:trunc(ih/2)*2" -c:v libx264 -pix_fmt yuv420p -crf 20 -movflags +faststart $mp4Out
  if ($LASTEXITCODE -ne 0) { throw "ffmpeg mp4 failed" }
  Get-Item $gifOut, $mp4Out | Select-Object Name, @{N='KB';E={[Math]::Round($_.Length/1024,1)}}
}
