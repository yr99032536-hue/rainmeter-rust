[CmdletBinding()]
param(
    [string]$ProfilePath = "$env:APPDATA\Rainmeter\Rainmeter.ini",
    [string]$RustExe = (Join-Path $PSScriptRoot '../target/release/rainmeter-rust.exe'),
    [int]$OriginalPid,
    [string[]]$PluginDirectories,
    [string]$OutputPath = (Join-Path $PSScriptRoot 'profile-results.json'),
    [ValidateRange(1, 20)][int]$Repeats = 5,
    [ValidateRange(0, 60)][int]$WarmupSeconds = 3,
    [ValidateRange(6, 120)][int]$SampleSeconds = 6,
    [switch]$BaselineOnly,
    [switch]$ValidationOnly,
    [switch]$Serial,
    [switch]$ProbeAudio,
    [switch]$ProbeMedia,
    [switch]$LoadProbeOnly
)

$ErrorActionPreference = 'Stop'

if (-not ('RainmeterProfileComparison.WindowProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace RainmeterProfileComparison {
    public sealed class SkinWindow {
        public IntPtr Handle { get; set; }
        public string Title { get; set; }
        public bool Visible { get; set; }
        public int X { get; set; }
        public int Y { get; set; }
        public int Width { get; set; }
        public int Height { get; set; }
    }

    public sealed class Frame {
        public double Ink { get; set; }
        public int Colors { get; set; }
        public double[] Grid { get; set; }
        public string BgraSha256 { get; set; }
    }

    public static class WindowProbe {
        private delegate bool Visitor(IntPtr hwnd, IntPtr data);
        [StructLayout(LayoutKind.Sequential)]
        private struct Rect { public int Left, Top, Right, Bottom; }
        [StructLayout(LayoutKind.Sequential)]
        private struct BitmapInfo {
            public uint Size;
            public int Width, Height;
            public ushort Planes, BitsPerPixel;
            public uint Compression, SizeImage;
            public int XPixelsPerMeter, YPixelsPerMeter;
            public uint ColorsUsed, ColorsImportant;
        }

        [DllImport("user32.dll")] private static extern bool EnumWindows(Visitor visitor, IntPtr data);
        [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hwnd);
        [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hwnd, StringBuilder title, int count);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hwnd, StringBuilder name, int count);
        [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
        [DllImport("user32.dll")] private static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
        [DllImport("user32.dll")] private static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
        [DllImport("user32.dll", SetLastError = true)] private static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam);
        [DllImport("kernel32.dll")] private static extern bool QueryProcessCycleTime(IntPtr process, out ulong cycles);
        [DllImport("gdi32.dll")] private static extern IntPtr CreateCompatibleDC(IntPtr dc);
        [DllImport("gdi32.dll")] private static extern IntPtr CreateDIBSection(IntPtr dc, ref BitmapInfo info, uint usage, out IntPtr bits, IntPtr section, uint offset);
        [DllImport("gdi32.dll")] private static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
        [DllImport("gdi32.dll")] private static extern bool DeleteObject(IntPtr obj);
        [DllImport("gdi32.dll")] private static extern bool DeleteDC(IntPtr dc);
        [DllImport("gdi32.dll")] private static extern bool GdiFlush();

        public static SkinWindow[] Enumerate(int expectedPid, string expectedClass) {
            var windows = new List<SkinWindow>();
            EnumWindows(delegate(IntPtr hwnd, IntPtr ignored) {
                int pid;
                GetWindowThreadProcessId(hwnd, out pid);
                if (pid != expectedPid) return true;
                var className = new StringBuilder(128);
                GetClassName(hwnd, className, className.Capacity);
                if (!String.Equals(className.ToString(), expectedClass, StringComparison.OrdinalIgnoreCase)) return true;
                Rect outer, client;
                if (!GetWindowRect(hwnd, out outer) || !GetClientRect(hwnd, out client)) return true;
                var title = new StringBuilder(32768);
                GetWindowText(hwnd, title, title.Capacity);
                windows.Add(new SkinWindow {
                    Handle = hwnd, Title = title.ToString(), Visible = IsWindowVisible(hwnd),
                    X = outer.Left, Y = outer.Top, Width = client.Right, Height = client.Bottom
                });
                return true;
            }, IntPtr.Zero);
            return windows.ToArray();
        }

        public static ulong Cycles(IntPtr process) {
            ulong cycles;
            if (!QueryProcessCycleTime(process, out cycles)) throw new InvalidOperationException("QueryProcessCycleTime failed.");
            return cycles;
        }

        public static Frame Capture(SkinWindow window) {
            return Capture(window, false);
        }

        public static Frame CaptureHashed(SkinWindow window) {
            return Capture(window, true);
        }

        public static void ReleaseFixtureMouseButton(SkinWindow window) {
            const uint wmLeftButtonUp = 0x0202;
            const int point = (10 << 16) | 10;
            if (!PostMessageW(window.Handle, wmLeftButtonUp, IntPtr.Zero, (IntPtr)point))
                throw new InvalidOperationException("Could not send the fixture-only WM_LBUTTONUP.");
        }

        public static Frame CaptureRegion(SkinWindow window, int x, int y, int w, int h) {
            if (x < 0 || y < 0 || w < 1 || h < 1 || x + w > window.Width || y + h > window.Height)
                throw new ArgumentOutOfRangeException("region");
            return Capture(window, true, x, y, w, h);
        }

        private static Frame Capture(SkinWindow window, bool hashPixels, int x=0, int y=0, int w=0, int h=0) {
            int width = window.Width, height = window.Height;
            if (width < 1 || height < 1) throw new InvalidOperationException("Empty client bounds.");
            IntPtr dc = IntPtr.Zero, bitmap = IntPtr.Zero, previous = IntPtr.Zero;
            try {
                dc = CreateCompatibleDC(IntPtr.Zero);
                var info = new BitmapInfo { Size = 40, Width = width, Height = -height, Planes = 1, BitsPerPixel = 32 };
                IntPtr bits;
                bitmap = CreateDIBSection(dc, ref info, 0, out bits, IntPtr.Zero, 0);
                if (dc == IntPtr.Zero || bitmap == IntPtr.Zero || bits == IntPtr.Zero)
                    throw new InvalidOperationException("Could not allocate the capture surface.");
                previous = SelectObject(dc, bitmap);
                byte[] pixels = new byte[checked(width * height * 4)];
                if (!PrintWindow(window.Handle, dc, 3))
                    throw new InvalidOperationException("PrintWindow failed.");
                GdiFlush();
                Marshal.Copy(bits, pixels, 0, pixels.Length);
                if (w > 0) {
                    var area = new byte[checked(w * h * 4)];
                    for (int row = 0; row < h; ++row)
                        Buffer.BlockCopy(pixels, ((y + row) * width + x) * 4, area, row * w * 4, w * 4);
                    pixels = area;
                    width = w;
                    height = h;
                }
                Frame frame = DescribeFrame(pixels, width, height);
                if (hashPixels) frame.BgraSha256 = Convert.ToHexString(SHA256.HashData(pixels));
                return frame;
            } finally {
                if (previous != IntPtr.Zero) SelectObject(dc, previous);
                if (bitmap != IntPtr.Zero) DeleteObject(bitmap);
                if (dc != IntPtr.Zero) DeleteDC(dc);
            }
        }

        private static Frame DescribeFrame(byte[] pixels, int width, int height) {
            const int side = 8;
            var grid = new double[side * side * 3];
            var counts = new int[side * side];
            var colors = new HashSet<int>();
            int ink = 0;
            for (int y = 0; y < height; y++) {
                for (int x = 0; x < width; x++) {
                    int index = y * width + x;
                    int b = pixels[index * 4], g = pixels[index * 4 + 1], r = pixels[index * 4 + 2];
                    // The legacy Rust transparent-window backend uses magenta as a color key.
                    if (r == 255 && g == 0 && b == 255) r = b = 0;
                    if ((b | g | r) != 0) ink++;
                    colors.Add(((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4));
                    int cell = (y * side / height) * side + x * side / width;
                    counts[cell]++;
                    grid[cell * 3] += r;
                    grid[cell * 3 + 1] += g;
                    grid[cell * 3 + 2] += b;
                }
            }
            for (int i = 0; i < grid.Length; i++) {
                int count = counts[i / 3];
                if (count > 0) grid[i] /= 255 * count;
            }
            return new Frame { Ink = (double)ink / (width * height), Colors = colors.Count, Grid = grid };
        }

        public static double GridError(Frame original, Frame candidate) {
            double difference = 0;
            for (int i = 0; i < original.Grid.Length; i++)
                difference += Math.Abs(original.Grid[i] - candidate.Grid[i]);
            return difference / original.Grid.Length;
        }

        public static byte[] AudioSignal() {
            const int rate = 48000, frames = 72000, ramp = 960;
            const int bytes = frames * sizeof(short);
            using (var wav = new MemoryStream(44 + bytes))
            using (var writer = new BinaryWriter(wav)) {
                writer.Write(Encoding.ASCII.GetBytes("RIFF"));
                writer.Write(36 + bytes);
                writer.Write(Encoding.ASCII.GetBytes("WAVEfmt "));
                writer.Write(16);
                writer.Write((short)1);
                writer.Write((short)1);
                writer.Write(rate);
                writer.Write(rate * sizeof(short));
                writer.Write((short)sizeof(short));
                writer.Write((short)16);
                writer.Write(Encoding.ASCII.GetBytes("data"));
                writer.Write(bytes);
                for (int i = 0; i < frames; i++) {
                    double envelope = Math.Min(1, (double)Math.Min(i, frames - 1 - i) / ramp);
                    double tone = Math.Sin(i * 997 * 2 * Math.PI / rate);
                    writer.Write((short)(0.025 * short.MaxValue * envelope * tone));
                }
                return wav.ToArray();
            }
        }
    }
}
'@
}

if ($LoadProbeOnly) { return }

function Get-ProfileEntries {
    param([string]$Path)
    $sections = [ordered]@{}
    $current = $null
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ($line.Trim() -match '^\[([^\]]+)\]$') {
            $name = $Matches[1]
            if (-not $sections.Contains($name)) { $sections[$name] = @{} }
            $current = $sections[$name]
        } elseif ($null -ne $current -and $line -match '^\s*([^;=\s][^=]*)=(.*)$') {
            $name = $Matches[1].Trim()
            if (-not $current.ContainsKey($name)) { $current[$name] = $Matches[2].Trim().Trim('"') }
        }
    }
    $skinPath = $sections['Rainmeter']['SkinPath']
    if (-not $skinPath) { $skinPath = Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Rainmeter\Skins' }
    $skinPath = (Resolve-Path -LiteralPath ([Environment]::ExpandEnvironmentVariables($skinPath))).ProviderPath
    foreach ($section in $sections.GetEnumerator()) {
        $index = 0
        if (-not [int]::TryParse($section.Value['Active'], [ref]$index) -or $index -lt 1) { continue }
        $directory = Join-Path $skinPath $section.Key
        $files = [string[]]@(Get-ChildItem -LiteralPath $directory -File -Filter '*.ini' | ForEach-Object FullName)
        [Array]::Sort($files, [StringComparer]::OrdinalIgnoreCase)
        if ($index -gt $files.Length) { throw "Invalid active index $index in profile config $($section.Key)." }
        $activeFile = $files[$index - 1]
        [pscustomobject]@{
            Config = $section.Key
            Path = $activeFile
            AudioLevel = [bool](Select-String -LiteralPath $activeFile -Pattern '^\s*Plugin\s*=\s*AudioLevel\s*$' -Quiet)
            WebNowPlaying = [bool](Select-String -LiteralPath $activeFile -Pattern '^\s*Plugin\s*=\s*WebNowPlaying\s*$' -Quiet)
        }
    }
}

function Get-Median {
    param([double[]]$Values)
    $sorted = @($Values | Sort-Object)
    $middle = [int][Math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { return $sorted[$middle] }
    ($sorted[$middle - 1] + $sorted[$middle]) / 2
}

function Sample-Processes {
    param([Diagnostics.Process[]]$Processes, [int]$Duration, [int]$Trial)
    $states = foreach ($process in $Processes) {
        $process.Refresh()
        [pscustomobject]@{
            Process = $process
            Cpu = $process.TotalProcessorTime.TotalMilliseconds
            Cycles = [RainmeterProfileComparison.WindowProbe]::Cycles($process.Handle)
            Private = [Collections.Generic.List[long]]::new()
            Resident = [Collections.Generic.List[long]]::new()
        }
    }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        foreach ($state in $states) {
            $state.Process.Refresh()
            if ($state.Process.HasExited) { throw "Process exited while measuring profile." }
            $state.Private.Add($state.Process.PrivateMemorySize64)
            $state.Resident.Add($state.Process.WorkingSet64)
        }
        Start-Sleep -Milliseconds 250
    } while ($timer.Elapsed.TotalSeconds -lt $Duration)
    $elapsed = $timer.Elapsed.TotalSeconds
    foreach ($state in $states) {
        $p = $state.Process
        $p.Refresh()
        $cycles = [RainmeterProfileComparison.WindowProbe]::Cycles($p.Handle)
        [pscustomobject]@{
            Trial = $Trial
            Process = $p.ProcessName
            WallSeconds = [Math]::Round($elapsed, 3)
            Samples = $state.Private.Count
            PrivateMiB = [Math]::Round((Get-Median $state.Private) / 1MB, 3)
            WorkingSetMiB = [Math]::Round((Get-Median $state.Resident) / 1MB, 3)
            CpuMsPerSecond = [Math]::Round(($p.TotalProcessorTime.TotalMilliseconds - $state.Cpu) / $elapsed, 3)
            MillionCyclesPerSecond = [Math]::Round(($cycles - $state.Cycles) / 1000000 / $elapsed, 3)
            Threads = $p.Threads.Count
            Handles = $p.HandleCount
        }
    }
}

function Read-PluginModules {
    param([Diagnostics.Process]$Process)
    $Process.Refresh()
    foreach ($module in $Process.Modules) {
        if ($module.ModuleName -in 'AudioLevel.dll', 'EasyBlur.dll', 'WebNowPlaying.dll') {
            [pscustomobject]@{
                Name = $module.ModuleName
                Sha256 = (Get-FileHash -LiteralPath $module.FileName).Hash
            }
        }
    }
}

function Read-Windows {
    param([Diagnostics.Process]$Process, [string]$Class)
    $map = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($window in [RainmeterProfileComparison.WindowProbe]::Enumerate($Process.Id, $Class)) {
        if (-not $map.TryAdd($window.Title, $window)) {
            throw "More than one window uses title $($window.Title)."
        }
    }
    return ,$map
}

function Test-ExpectedWindows {
    param($Windows, [object[]]$Entries)
    $Windows.Count -eq $Entries.Count -and @($Entries | Where-Object {
        -not $Windows.ContainsKey($_.Path) -or -not $Windows[$_.Path].Visible
    }).Count -eq 0
}

function Start-InstalledRainmeter {
    param([string]$Path, [string[]]$Arguments)
    $start = [Diagnostics.ProcessStartInfo]::new($Path)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = Split-Path -Parent $Path
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    [Diagnostics.Process]::Start($start)
}

function Get-OriginalArguments {
    param([Diagnostics.Process]$Process, [string]$Profile)
    $information = Get-CimInstance Win32_Process -Filter ("ProcessId = " + $Process.Id)
    if (-not $information.CommandLine -or $information.ExecutablePath -ne $Process.Path) {
        throw 'Cannot identify the exact running Rainmeter command for restoration.'
    }
    $defaultProfile = Join-Path $env:APPDATA 'Rainmeter\Rainmeter.ini'
    $exeForms = @($Process.Path, ('"' + $Process.Path + '"'))
    foreach ($exe in $exeForms) {
        $command = $information.CommandLine.Trim()
        if ($command -eq $exe -and $Profile -eq $defaultProfile) { return }
        if ($command -eq ($exe + ' "' + $Profile + '"')) { return $Profile }
    }
    throw 'The running Rainmeter command does not match the selected default or explicit profile.'
}

function Test-WebNowPlayingListener {
    [bool](& "$env:SystemRoot\System32\netstat.exe" -an -p TCP | Select-String -Pattern '^\s*TCP\s+127\.0\.0\.1:8974\s+\S+\s+LISTENING\s*$' -Quiet)
}

function Test-WebNowPlayingOwner {
    param([int]$ExpectedPid)
    $state = (& "$env:SystemRoot\System32\netsh.exe" http show servicestate view=requestq verbose=yes) -join [char]10
    $owners = @(foreach ($queue in $state -split '(?m)(?=^Request queue name:)') {
        if ($queue -match '(?im)^\s+HTTP://127\.0\.0\.1:8974[:/]') {
            foreach ($match in [regex]::Matches($queue, '(?im)^\s+ID:\s+([0-9]+),\s+image:')) {
                [int]$match.Groups[1].Value
            }
        }
    })
    $owners.Count -eq 1 -and $owners[0] -eq $ExpectedPid
}

function Read-Frame {
    param($Window)
    if ($null -eq $Window -or -not $Window.Visible) { return $null }
    [RainmeterProfileComparison.WindowProbe]::Capture($Window)
}

function Measure-AudioResponse {
    param($Windows, [object[]]$Entries)
    $targets = @($Entries | Where-Object AudioLevel)
    $states = foreach ($target in $targets) {
        $window = $Windows[$target.Path]
        [pscustomobject]@{
            Target = $target
            Window = $window
            Baseline = (Read-Frame $window).Ink
            Best = 0.0
        }
    }
    if (-not $states) { throw 'The profile has no visible AudioLevel window to probe.' }
    $stream = [IO.MemoryStream]::new([RainmeterProfileComparison.WindowProbe]::AudioSignal(), $false)
    $player = [System.Media.SoundPlayer]::new($stream)
    try {
        $player.Load()
        $player.Play()
        Start-Sleep -Milliseconds 300
        foreach ($index in 1..5) {
            foreach ($state in $states) {
                $frame = Read-Frame $state.Window
                $state.Best = [Math]::Max($state.Best, $frame.Ink)
            }
            if ($index -lt 5) { Start-Sleep -Milliseconds 150 }
        }
    } finally {
        $player.Stop()
        $player.Dispose()
        $stream.Dispose()
    }
    Start-Sleep -Milliseconds 850
    foreach ($state in $states) {
        $after = (Read-Frame $state.Window).Ink
        [pscustomobject]@{
            Config = $state.Target.Config
            BaselineInk = [Math]::Round($state.Baseline, 6)
            SignalMaxInk = [Math]::Round($state.Best, 6)
            SignalDelta = [Math]::Round($state.Best - $state.Baseline, 6)
            RecoveredInk = [Math]::Round($after, 6)
            Responded = $state.Best -gt $state.Baseline + .0001
            QuietBeforeAndAfter = $state.Baseline -eq 0 -and $after -eq 0
        }
    }
}

function Measure-MediaResponse {
    param($Windows, [object[]]$Entries, [int]$ExpectedPid)
    $targets = @($Entries | Where-Object WebNowPlaying)
    if ($targets.Count -ne 1 -or -not (Test-WebNowPlayingOwner $ExpectedPid)) {
        throw 'The media probe requires one visible WebNowPlaying skin and the expected app as the sole loopback listener owner.'
    }
    $window = $Windows[$targets[0].Path]
    # Give the local adapter time to reconnect and the five-tick Spotify measures
    # a full refresh before recording the frame that disconnect must restore.
    Start-Sleep -Seconds 6
    $before = Read-Frame $window
    $socket = [Net.WebSockets.ClientWebSocket]::new()
    $deadline = [Threading.CancellationTokenSource]::new(5000)
    $greetingValid = $false
    $maxDelta = 0.0
    $titleDelta = 0.0
    try {
        $null = $socket.ConnectAsync([uri]'ws://127.0.0.1:8974/', $deadline.Token).GetAwaiter().GetResult()
        $buffer = [byte[]]::new(1024)
        $received = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $deadline.Token).GetAwaiter().GetResult()
        $greeting = [Text.Encoding]::UTF8.GetString($buffer, 0, $received.Count)
        $greetingValid = $received.MessageType -eq 'Text' -and $greeting.StartsWith('ADAPTER_VERSION ')
        if (-not $greetingValid) { throw 'The local listener did not identify itself as WebNowPlaying.' }
        $tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
        foreach ($frame in @('PLAYER_NAME CodexFixture', 'IS_NATIVE False', 'STATE 1',
            'DURATION_SECONDS 120', 'POSITION_SECONDS 30', 'VOLUME 60', "TITLE Rainmeter Fixture $tag")) {
            $payload = [Text.Encoding]::UTF8.GetBytes($frame)
            $null = $socket.SendAsync([ArraySegment[byte]]::new($payload), [Net.WebSockets.WebSocketMessageType]::Text,
                $true, $deadline.Token).GetAwaiter().GetResult()
        }
        $windowWait = [Diagnostics.Stopwatch]::StartNew()
        do {
            Start-Sleep -Milliseconds 400
            $probe = Read-Frame $window
            $maxDelta = [Math]::Max($maxDelta, [RainmeterProfileComparison.WindowProbe]::GridError($before, $probe))
        } while ($windowWait.Elapsed.TotalSeconds -lt 6)
        $playing = $probe
        $updateDeadline = [Threading.CancellationTokenSource]::new(5000)
        try {
            $payload = [Text.Encoding]::UTF8.GetBytes("TITLE ZZZ New Track $tag")
            $null = $socket.SendAsync([ArraySegment[byte]]::new($payload), [Net.WebSockets.WebSocketMessageType]::Text,
                $true, $updateDeadline.Token).GetAwaiter().GetResult()
        } finally {
            $updateDeadline.Dispose()
        }
        $windowWait.Restart()
        do {
            Start-Sleep -Milliseconds 400
            $probe = Read-Frame $window
            $titleDelta = [Math]::Max($titleDelta, [RainmeterProfileComparison.WindowProbe]::GridError($playing, $probe))
        } while ($windowWait.Elapsed.TotalSeconds -lt 6)
    } finally {
        if ($socket.State -eq 'Open') {
            $closeDeadline = [Threading.CancellationTokenSource]::new(1500)
            try {
                $null = $socket.CloseOutputAsync([Net.WebSockets.WebSocketCloseStatus]::NormalClosure,
                    '', $closeDeadline.Token).GetAwaiter().GetResult()
            } catch {
                $socket.Abort()
            } finally {
                $closeDeadline.Dispose()
            }
        }
        $socket.Dispose()
        $deadline.Dispose()
    }
    $recovery = [Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 400
        $after = [RainmeterProfileComparison.WindowProbe]::GridError($before, (Read-Frame $window))
    } while ($after -gt .0001 -and $recovery.Elapsed.TotalSeconds -lt 16)
    [pscustomobject]@{
        Config = $targets[0].Config
        AdapterGreeting = $greetingValid
        SignalMaxGridDelta = [Math]::Round($maxDelta, 6)
        TitleOnlyMaxGridDelta = [Math]::Round($titleDelta, 6)
        RecoveredGridDelta = [Math]::Round($after, 6)
        Responded = $maxDelta -gt .0001
        TitleOnlyResponded = $titleDelta -gt .0001
        Recovered = $after -le .0001
    }
}

function Compare-Visual {
    param($Entry, $OriginalWindow, $RustWindow, $OriginalFrame)
    $status = [ordered]@{
        Config = $Entry.Config
        OriginalVisible = $null -ne $OriginalWindow -and $OriginalWindow.Visible
        RustVisible = $null -ne $RustWindow -and $RustWindow.Visible
        OriginalBounds = if ($OriginalWindow) { @($OriginalWindow.X, $OriginalWindow.Y, $OriginalWindow.Width, $OriginalWindow.Height) }
        RustBounds = if ($RustWindow) { @($RustWindow.X, $RustWindow.Y, $RustWindow.Width, $RustWindow.Height) }
        OriginalInk = if ($OriginalFrame) { [Math]::Round($OriginalFrame.Ink, 4) }
        RustInk = $null
        RustFrameSha256 = $null
        GridError = $null
        MatchedSilentAudioFrame = $false
        Passed = $false
        Reason = $null
    }

    if ($null -eq $OriginalWindow -or $null -eq $RustWindow) {
        $status.Reason = 'Missing expected skin window'
    } elseif ($status.OriginalVisible -ne $status.RustVisible) {
        $status.Reason = 'Visibility differs'
    } elseif (-not $status.OriginalVisible) {
        $status.Reason = 'Hidden in both apps and no rendered frame could be checked'
    } else {
        try {
            $rustFrame = [RainmeterProfileComparison.WindowProbe]::CaptureHashed($RustWindow)
            $status.RustFrameSha256 = $rustFrame.BgraSha256
            $status.RustInk = [Math]::Round($rustFrame.Ink, 4)
            $status.GridError = [Math]::Round([RainmeterProfileComparison.WindowProbe]::GridError($OriginalFrame, $rustFrame), 4)
            $status.MatchedSilentAudioFrame = $Entry.AudioLevel -and $OriginalFrame.Ink -eq 0 -and $rustFrame.Ink -eq 0
            $positionMatches = [Math]::Abs($OriginalWindow.X - $RustWindow.X) -le 3 -and
                [Math]::Abs($OriginalWindow.Y - $RustWindow.Y) -le 3
            $sizeMatches = [Math]::Abs($OriginalWindow.Width - $RustWindow.Width) -le [Math]::Max(2, $OriginalWindow.Width * .05) -and
                [Math]::Abs($OriginalWindow.Height - $RustWindow.Height) -le [Math]::Max(2, $OriginalWindow.Height * .05)
            $inkMatches = $status.MatchedSilentAudioFrame -or ($OriginalFrame.Ink -gt 0 -and $rustFrame.Ink -gt 0 -and
                [Math]::Abs($OriginalFrame.Ink - $rustFrame.Ink) -le .20)
            if (-not $positionMatches -or -not $sizeMatches) {
                $status.Reason = 'Window position or dimensions differ'
            } elseif (-not $inkMatches -or $status.GridError -gt .12) {
                $status.Reason = 'Blank frame or coarse rendered pixels differ'
            } else {
                $status.Passed = $true
            }
        } catch {
            $status.Reason = "Private capture failed: $($_.Exception.Message)"
        }
    }
    [pscustomobject]$status
}

function Read-ProfileTrace {
    param([string]$TracePath, [object[]]$Entries)
    if (-not (Test-Path -LiteralPath $TracePath -PathType Leaf)) { return }
    $known = @{}
    foreach ($entry in $Entries) { $known[$entry.Path] = $entry.Config }
    foreach ($line in Get-Content -LiteralPath $TracePath) {
        $fields = $line.Split([char]9, 3)
        if ($fields.Count -ne 3 -or $fields[0] -notin 'parsed', 'ready', 'warning', 'error' -or -not $known.ContainsKey($fields[1])) {
            continue
        }
        $detail = $fields[2] -replace '(?i)(?:https?|file)://[^\s]+', '<uri>'
        $detail = $detail -ireplace [regex]::Escape($env:USERPROFILE), '%USERPROFILE%'
        if ($detail.Length -gt 400) { $detail = $detail.Substring(0, 400) }
        [pscustomobject]@{ Config = $known[$fields[1]]; Status = $fields[0]; Detail = $detail }
    }
}

$ProfilePath = (Resolve-Path -LiteralPath $ProfilePath).ProviderPath
$initialProfileHash = (Get-FileHash -LiteralPath $ProfilePath).Hash
$entries = @(Get-ProfileEntries $ProfilePath)
if ($entries.Count -eq 0) { throw 'The profile has no active skins.' }
$original = if ($OriginalPid) { Get-Process -Id $OriginalPid } else {
    $matches = @(Get-Process -Name Rainmeter)
    if ($matches.Count -ne 1) { throw 'Use -OriginalPid to identify the active Rainmeter instance.' }
    $matches[0]
}
if ($original.ProcessName -ne 'Rainmeter') { throw 'The baseline process must be Rainmeter.' }
$originalStart = $original.StartTime
$originalWindows = Read-Windows $original 'RainmeterMeterWindow'
$baselineComplete = $originalWindows.Count -eq $entries.Count
$originalFrames = @{}
$baselineVisual = foreach ($entry in $entries) {
    $window = if ($originalWindows.ContainsKey($entry.Path)) { $originalWindows[$entry.Path] }
    $frame = $null
    $captureError = $null
    try { $frame = Read-Frame $window } catch { $captureError = $_.Exception.Message }
    if ($frame) { $originalFrames[$entry.Config] = $frame }
    if (-not $window -or -not $frame -or ($frame.Ink -le 0 -and -not $entry.AudioLevel)) { $baselineComplete = $false }
    [pscustomobject]@{
        Config = $entry.Config
        Visible = [bool]($window -and $window.Visible)
        Bounds = if ($window) { @($window.X, $window.Y, $window.Width, $window.Height) }
        Ink = if ($frame) { [Math]::Round($frame.Ink, 4) }
        Colors = if ($frame) { $frame.Colors }
        SilentAudioFrame = [bool]($frame -and $entry.AudioLevel -and $frame.Ink -eq 0)
        CaptureError = $captureError
    }
}

$result = [ordered]@{
    OriginalVersion = (Get-Item -LiteralPath $original.Path).VersionInfo.FileVersion
    OriginalExeSha256 = (Get-FileHash -LiteralPath $original.Path).Hash
    ProfileSha256 = $initialProfileHash
    ActiveSkins = $entries.Count
    OriginalWindows = $originalWindows.Count
    OriginalProfileVisible = $baselineComplete
    OriginalPluginModules = @(Read-PluginModules $original)
    RustPluginModules = @()
    BaselineVisual = @($baselineVisual)
    RustWindows = $null
    RustCompleteVisibleMs = $null
    RustPeakWorkingSetAfterStartupMiB = $null
    RustExeSha256 = $null
    RustParsedSkins = 0
    RustReadySkins = 0
    RustTrace = @()
    Visual = @()
    VisualsEquivalent = $false
    MeasurementEligible = $false
    OriginalRestored = $null
    RestoredOriginalWindows = $null
    RestoredWebNowPlayingListener = $null
    Audio = if ($ProbeAudio) {
        [ordered]@{ Original = @(); Rust = @(); SignalPeakFraction = .025; SampledWithoutTestSignal = $true }
    }
    Media = if ($ProbeMedia) {
        [ordered]@{ Original = $null; Rust = $null; Workload = 'WebNowPlaying loopback fixture, disconnected before measurement' }
    }
    Error = $null
    Runs = @()
    Summary = @()
    Method = if ($Serial) {
        'Serial same-profile runs with exactly one app active at a time. Original is restored afterward. Startup latency is not compared.'
    } else {
        'Live original plus one Rust process, exact active INI title match, private PrintWindow captures. Samples are paired in the same session after the visual checks.'
    }
}

$candidate = $null
$scratch = $null
$tracePath = $null
$runs = [Collections.Generic.List[object]]::new()
$originalPath = $original.Path
$originalArguments = @()
$shutdownRequested = $false
$expectedWnpListener = $false
$sampleProfileHash = $initialProfileHash
try {
    if (-not $BaselineOnly) {
        if (($ProbeAudio -or $ProbeMedia) -and -not $Serial) { throw 'Use -Serial with the audio and media probes.' }
        if (-not $baselineComplete) { throw 'The live original did not expose the expected active profile and usable private frames.' }
        $RustExe = (Resolve-Path -LiteralPath $RustExe).ProviderPath
        $result.RustExeSha256 = (Get-FileHash -LiteralPath $RustExe).Hash
        if ($Serial) {
            $running = @(Get-Process -Name Rainmeter)
            if ($running.Count -ne 1 -or $running[0].Id -ne $original.Id -or $running[0].StartTime -ne $originalStart) {
                throw 'Serial comparison needs exactly the identified original Rainmeter instance.'
            }
            $originalArguments = @(Get-OriginalArguments $original $ProfilePath)
            $expectedWnpListener = Test-WebNowPlayingListener
            if ($expectedWnpListener -and -not (Test-WebNowPlayingOwner $original.Id)) {
                throw 'The WebNowPlaying listener is not specific to the identified original process.'
            }
        }
        if (-not $PluginDirectories) {
            $PluginDirectories = @(
                (Join-Path (Split-Path -Parent $ProfilePath) 'Plugins')
                (Join-Path (Split-Path -Parent $original.Path) 'Plugins')
            ) | Where-Object { Test-Path -LiteralPath $_ -PathType Container }
        }
        $start = [Diagnostics.ProcessStartInfo]::new($RustExe)
        $start.UseShellExecute = $false
        $start.RedirectStandardError = $true
        $start.WorkingDirectory = Split-Path -Parent $RustExe
        $tempRoot = [IO.Path]::GetTempPath()
        $scratch = (New-Item -ItemType Directory -Path (Join-Path $tempRoot ('rainmeter-rust-profile-' + [Guid]::NewGuid().ToString('N')))).FullName
        $start.Environment['TEMP'] = $scratch
        $start.Environment['TMP'] = $scratch
        $start.ArgumentList.Add('--profile')
        $start.ArgumentList.Add($ProfilePath)
        $tracePath = Join-Path $scratch 'profile.tsv'
        $start.ArgumentList.Add('--profile-trace')
        $start.ArgumentList.Add($tracePath)
        foreach ($directory in $PluginDirectories) {
            $start.ArgumentList.Add('--plugin-dir')
            $start.ArgumentList.Add((Resolve-Path -LiteralPath $directory).ProviderPath)
        }
        if ($Serial) {
            if ($ProbeAudio) {
                $result.Audio.Original = @(Measure-AudioResponse $originalWindows $entries)
                if (@($result.Audio.Original | Where-Object { -not $_.Responded }).Count -gt 0) {
                    throw 'The original AudioLevel window did not respond to the test signal.'
                }
            }
            if ($ProbeMedia) {
                $result.Media.Original = Measure-MediaResponse $originalWindows $entries $original.Id
                if (-not $result.Media.Original.Responded -or -not $result.Media.Original.TitleOnlyResponded -or -not $result.Media.Original.Recovered) {
                    throw 'The original media window did not respond to both updates and recover after the WebNowPlaying fixture.'
                }
            }
            if (-not $ValidationOnly) {
                for ($trial = 1; $trial -le $Repeats; $trial++) {
                    $sample = @(Sample-Processes @($original) $SampleSeconds $trial)
                    if ((Get-FileHash -LiteralPath $ProfilePath).Hash -ne $initialProfileHash -or
                        -not (Test-ExpectedWindows (Read-Windows $original 'RainmeterMeterWindow') $entries)) {
                        throw 'The original profile or active windows changed during measurement.'
                    }
                    foreach ($measurement in $sample) { $runs.Add($measurement) }
                }
            }
            $running = @(Get-Process -Name Rainmeter)
            if ($running.Count -ne 1 -or $running[0].Id -ne $original.Id -or $running[0].StartTime -ne $originalStart) {
                throw 'The original process set changed before the graceful stop.'
            }
            $shutdownRequested = $true
            $quit = Start-InstalledRainmeter $originalPath @('!Quit')
            try {
                if (-not $quit.WaitForExit(5000)) { throw 'The Rainmeter !Quit helper did not exit.' }
            } finally {
                $quit.Dispose()
            }
            if (-not $original.WaitForExit(10000)) { throw 'Original Rainmeter did not exit gracefully.' }
            $after = @(Get-ProfileEntries $ProfilePath)
            if ($after.Count -ne $entries.Count -or @($entries | Where-Object { $_.Path -notin $after.Path }).Count) {
                throw 'Graceful exit changed the active skin selection.'
            }
            $sampleProfileHash = (Get-FileHash -LiteralPath $ProfilePath).Hash
            $result.ProfileAfterGracefulQuitSha256 = $sampleProfileHash
            if ($expectedWnpListener) {
                $portWait = [Diagnostics.Stopwatch]::StartNew()
                while ((Test-WebNowPlayingListener) -and $portWait.Elapsed.TotalSeconds -lt 5) {
                    Start-Sleep -Milliseconds 200
                }
                if (Test-WebNowPlayingListener) { throw 'The WebNowPlaying loopback listener did not close with the original.' }
            }
        }
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $candidate = [Diagnostics.Process]::Start($start)
        $result.RustWindows = 0
        $null = $candidate.StandardError.ReadToEndAsync()
        do {
            if ($candidate.HasExited) { throw "Rust exited with code $($candidate.ExitCode)." }
            $rustWindows = Read-Windows $candidate 'RainmeterRustWidget'
            $complete = Test-ExpectedWindows $rustWindows $entries
            if ($complete) {
                $result.RustCompleteVisibleMs = [Math]::Round($watch.Elapsed.TotalMilliseconds, 3)
                break
            }
            Start-Sleep -Milliseconds 35
        } while ($watch.Elapsed.TotalSeconds -lt 15)

        $result.RustWindows = $rustWindows.Count
        $result.RustPluginModules = @(Read-PluginModules $candidate)
        Start-Sleep -Milliseconds 600
        $candidate.Refresh()
        $result.RustPeakWorkingSetAfterStartupMiB = [Math]::Round($candidate.PeakWorkingSet64 / 1MB, 3)
        $rustWindows = Read-Windows $candidate 'RainmeterRustWidget'
        $result.RustTrace = @(Read-ProfileTrace $tracePath $entries)
        $result.RustParsedSkins = @($result.RustTrace | Where-Object Status -eq 'parsed' | Select-Object -ExpandProperty Config -Unique).Count
        $result.RustReadySkins = @($result.RustTrace | Where-Object Status -eq 'ready' | Select-Object -ExpandProperty Config -Unique).Count
        $result.Visual = @(foreach ($entry in $entries) {
            $rustWindow = if ($rustWindows.ContainsKey($entry.Path)) { $rustWindows[$entry.Path] }
            Compare-Visual $entry $originalWindows[$entry.Path] $rustWindow $originalFrames[$entry.Config]
        })
        $result.VisualsEquivalent = $complete -and @($result.Visual | Where-Object { -not $_.Passed }).Count -eq 0
        if (-not $result.VisualsEquivalent) {
            throw "Profile parity failed for $(@($result.Visual | Where-Object { -not $_.Passed }).Count) of $($entries.Count) expected skins."
        }
        if ($result.RustReadySkins -ne $entries.Count -or @($result.RustTrace | Where-Object Status -eq 'error').Count -gt 0) {
            throw 'Rust did not report that all active skins loaded without errors.'
        }
        if ($Serial -and $expectedWnpListener -and -not (Test-WebNowPlayingOwner $candidate.Id)) {
            throw 'Rust did not reproduce the original WebNowPlaying listener.'
        }
        if ($ProbeAudio) {
            $result.Audio.Rust = @(Measure-AudioResponse $rustWindows $entries)
            if (@($result.Audio.Rust | Where-Object { -not $_.Responded }).Count -gt 0) {
                throw 'The Rust AudioLevel window did not respond to the test signal.'
            }
        }
        if ($ProbeMedia) {
            $result.Media.Rust = Measure-MediaResponse $rustWindows $entries $candidate.Id
            if (-not $result.Media.Rust.Responded -or -not $result.Media.Rust.TitleOnlyResponded -or -not $result.Media.Rust.Recovered) {
                throw 'The Rust media window did not respond to both updates and recover after the WebNowPlaying fixture.'
            }
        }
        $result.MeasurementEligible = $true
        if (-not $ValidationOnly) {
            Start-Sleep -Seconds $WarmupSeconds
            for ($trial = 1; $trial -le $Repeats; $trial++) {
                $order = if ($Serial) { @($candidate) } elseif ($trial % 2) { @($original, $candidate) } else { @($candidate, $original) }
                $sample = @(Sample-Processes $order $SampleSeconds $trial)
                $currentRust = Read-Windows $candidate 'RainmeterRustWidget'
                if ((Get-FileHash -LiteralPath $ProfilePath).Hash -ne $sampleProfileHash -or
                    -not (Test-ExpectedWindows $currentRust $entries) -or
                    (-not $Serial -and -not (Test-ExpectedWindows (Read-Windows $original 'RainmeterMeterWindow') $entries))) {
                    throw 'The profile or active windows changed during measurement.'
                }
                foreach ($measurement in $sample) { $runs.Add($measurement) }
            }
        }
    }
} catch {
    $result.Error = $_.Exception.Message
} finally {
    if ($candidate) {
        try {
            if (-not $candidate.HasExited) {
                $null = $candidate.CloseMainWindow()
                if (-not $candidate.WaitForExit(500)) { $candidate.Kill(); $candidate.WaitForExit() }
            }
        } catch {
            $result.Error = (@($result.Error, $_.Exception.Message) | Where-Object { $_ }) -join ' '
        } finally {
            $candidate.Dispose()
        }
    }
    if ($shutdownRequested) {
        $original.Refresh()
        if ($original.HasExited) {
            $replacement = $null
            try {
                $replacement = Start-InstalledRainmeter $originalPath $originalArguments
                $restoration = [Diagnostics.Stopwatch]::StartNew()
                do {
                    if ($replacement.HasExited) { throw "Restored Rainmeter exited with code $($replacement.ExitCode)." }
                    $restoredWindows = Read-Windows $replacement 'RainmeterMeterWindow'
                    $windowMatch = Test-ExpectedWindows $restoredWindows $entries
                    $listener = $false
                    if ($windowMatch -and $expectedWnpListener) { $listener = Test-WebNowPlayingOwner $replacement.Id }
                    if ($windowMatch -and (-not $expectedWnpListener -or $listener)) { break }
                    Start-Sleep -Milliseconds 150
                } while ($restoration.Elapsed.TotalSeconds -lt 20)
                $result.RestoredOriginalWindows = $restoredWindows.Count
                $result.RestoredWebNowPlayingListener = if ($expectedWnpListener) { $listener }
                $result.OriginalRestored = $windowMatch -and (-not $expectedWnpListener -or $listener)
                if (-not $result.OriginalRestored) { throw 'Restored Rainmeter did not expose all original windows and the expected WebNowPlaying listener.' }
            } catch {
                $result.OriginalRestored = $false
                $result.Error = (@($result.Error, $_.Exception.Message) | Where-Object { $_ }) -join ' '
            } finally {
                if ($replacement) { $replacement.Dispose() }
            }
        }
    }
    if ($tracePath) {
        $result.RustTrace = @(Read-ProfileTrace $tracePath $entries)
        $result.RustParsedSkins = @($result.RustTrace | Where-Object Status -eq 'parsed' | Select-Object -ExpandProperty Config -Unique).Count
        $result.RustReadySkins = @($result.RustTrace | Where-Object Status -eq 'ready' | Select-Object -ExpandProperty Config -Unique).Count
    }
    if ($scratch -and (Test-Path -LiteralPath $scratch)) {
        $absolute = (Resolve-Path -LiteralPath $scratch).ProviderPath
        $temp = [IO.Path]::GetFullPath($tempRoot).TrimEnd('\') + '\'
        if ($absolute.StartsWith($temp, [StringComparison]::OrdinalIgnoreCase) -and
            (Split-Path -Leaf $absolute) -match '^rainmeter-rust-profile-[0-9a-f]{32}$') {
            Remove-Item -LiteralPath $absolute -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    $result.Runs = @($runs.ToArray())
    if (-not $result.Error -and $runs.Count -eq $Repeats * 2) {
        $result.Summary = @(foreach ($group in $runs | Group-Object Process) {
            [pscustomobject]@{
                Process = $group.Name
                Trials = $group.Count
                Metrics = @(foreach ($metric in 'PrivateMiB', 'WorkingSetMiB', 'CpuMsPerSecond', 'MillionCyclesPerSecond', 'Threads', 'Handles') {
                    $values = @($group.Group | Select-Object -ExpandProperty $metric)
                    $bounds = $values | Measure-Object -Minimum -Maximum
                    [pscustomobject]@{ Metric = $metric; Median = (Get-Median $values); Min = $bounds.Minimum; Max = $bounds.Maximum }
                })
            }
        })
    }
    $live = Get-Process -Id $original.Id -ErrorAction SilentlyContinue
    $result.OriginalPreserved = $null -ne $live -and $live.StartTime -eq $originalStart
    [pscustomobject]$result | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $OutputPath -Encoding utf8
    Write-Host "Profile comparison $OutputPath"
}

if ($result.Error) { throw $result.Error }
