# Drives an isolated Tessel window for manual UI checks.
# Keys are posted to that window only, so the desktop stays usable meanwhile.
#
#   ui-drive.ps1 start -Exe <tessel.exe> -State <dir>
#   ui-drive.ps1 type  -Text "dir" -Enter
#   ui-drive.ps1 key   -Vk 0x0D -Mods shift,ctrl   (-Count 3 repeats it)
#   ui-drive.ps1 drag  -X 400 -Y 60 -ToX 500 -ToY 60
#   ui-drive.ps1 click -X 400 -Y 60    (client pixels; egui parts ignore it while the real
#                                       pointer is elsewhere, use Tab and Space for those)
#   ui-drive.ps1 size  -Width 1000 -Height 600
#   ui-drive.ps1 shot  -Out <file.png>
#   ui-drive.ps1 stop
param(
    [Parameter(Mandatory)][ValidateSet('start', 'type', 'key', 'click', 'drag', 'wheel', 'size', 'shot', 'stop', 'info')][string]$Command,
    [string]$Exe,
    [string]$State = "$env:TEMP\tessel-ui",
    [string]$Text = '',
    [switch]$Enter,
    [int]$Vk,
    [int]$Count = 1,
    [string]$Mods = '',
    [int]$X,
    [int]$Y,
    [int]$ToX,
    [int]$ToY,
    [int]$Delta = -120,
    [int]$Width = 1100,
    [int]$Height = 700,
    [string]$Out,
    # For the windows of other programs, such as tessel-sftp.exe.
    [string]$Title = 'Tessel',
    [int]$Id
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class UiDrive {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern short VkKeyScanW(char c);
    [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint c, uint t);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool on);
    [DllImport("user32.dll")] public static extern bool SetKeyboardState(byte[] s);
    [DllImport("user32.dll")] public static extern bool GetKeyboardState(byte[] s);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    // Holds modifiers in the key state of the window's thread only.
    public static void KeyWith(IntPtr h, uint vk, byte[] mods) {
        uint pid, target = GetWindowThreadProcessId(h, out pid), self = GetCurrentThreadId();
        if (!AttachThreadInput(self, target, true)) throw new Exception("AttachThreadInput");
        try {
            var old = new byte[256]; GetKeyboardState(old);
            var held = (byte[])old.Clone();
            foreach (var m in mods) held[m] = 0x80;
            SetKeyboardState(held);
            Key(h, vk);
            System.Threading.Thread.Sleep(60);
            SetKeyboardState(old);
        } finally { AttachThreadInput(self, target, false); }
    }
    public static IntPtr Find(uint pid, string title) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var s = new StringBuilder(64); GetWindowTextW(h, s, 64);
            if (p == pid && s.ToString() == title) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static void Key(IntPtr h, uint vk) {
        uint scan = MapVirtualKeyW(vk, 0);
        PostMessageW(h, 0x100, (IntPtr)vk, (IntPtr)(1 | (scan << 16)));
        // Let WM_CHAR for the press arrive before the release, as with real typing.
        System.Threading.Thread.Sleep(60);
        PostMessageW(h, 0x101, (IntPtr)vk, (IntPtr)(unchecked((int)(0xC0000001 | (scan << 16)))));
    }
}
'@
[void][UiDrive]::SetProcessDpiAwarenessContext([IntPtr]-4)

$pidFile = Join-Path $State 'ui.pid'
if ($Command -eq 'start') {
    New-Item -ItemType Directory -Force "$State\state" | Out-Null
    $env:TESSEL_PIPE = 'tessel-ui-drive'
    $env:TESSEL_STATE_DIR = "$State\state"
    $env:TESSEL_CONFIG = "$State\config.toml"
    if (-not (Test-Path $env:TESSEL_CONFIG)) {
        # The global hotkey would interfere with the user's own programs.
        [IO.File]::WriteAllText($env:TESSEL_CONFIG, "hotkey = `"`"`n")
    }
    $process = Start-Process $Exe -PassThru
    Set-Content $pidFile $process.Id
    "started $($process.Id)"
    return
}

$id = [uint32]$(if ($Id) { $Id } else { Get-Content $pidFile })
if ($Command -eq 'stop') {
    Stop-Process -Id $id -ErrorAction SilentlyContinue
    return
}
$window = [UiDrive]::Find($id, $Title)
if ($window -eq [IntPtr]::Zero) { throw "no Tessel window for process $id" }
$rect = New-Object UiDrive+RECT
switch ($Command) {
    'type' {
        foreach ($c in $Text.ToCharArray()) {
            $scan = [UiDrive]::VkKeyScanW($c)
            if ($scan -lt 0 -or ($scan -shr 8) -ne 0) { throw "cannot post '$c' without modifiers" }
            [UiDrive]::Key($window, [uint32]($scan -band 0xFF))
            Start-Sleep -Milliseconds 5
        }
        if ($Enter) { [UiDrive]::Key($window, 0x0D) }
    }
    'key' {
        # Both the general and the left-hand code of each modifier.
        $codes = @{ shift = 0x10, 0xA0; ctrl = 0x11, 0xA2; alt = 0x12, 0xA4 }
        $held = [byte[]]@($Mods.Split(',', [StringSplitOptions]::RemoveEmptyEntries) | ForEach-Object { $codes[$_] })
        for ($i = 0; $i -lt $Count; $i++) {
            if ($held.Count) { [UiDrive]::KeyWith($window, [uint32]$Vk, $held) }
            else { [UiDrive]::Key($window, [uint32]$Vk) }
        }
    }
    'drag' {
        $points = @(, @(0x200, $X, $Y, 0)) + , @(0x201, $X, $Y, 1)
        foreach ($i in 1..8) {
            $points += , @(0x200, [int]($X + ($ToX - $X) * $i / 8), [int]($Y + ($ToY - $Y) * $i / 8), 1)
        }
        $points += , @(0x202, $ToX, $ToY, 0)
        foreach ($p in $points) {
            [void][UiDrive]::PostMessageW($window, 0x200, [IntPtr][int]($p[0] -ne 0x201 -and $p[3]), [IntPtr]($p[1] -bor ($p[2] -shl 16)))
            [void][UiDrive]::PostMessageW($window, $p[0], [IntPtr][int]$p[3], [IntPtr]($p[1] -bor ($p[2] -shl 16)))
            Start-Sleep -Milliseconds 60
        }
    }
    'wheel' {
        [void][UiDrive]::PostMessageW($window, 0x200, [IntPtr]::Zero, [IntPtr]($X -bor ($Y -shl 16)))
        $at = New-Object UiDrive+POINT
        $at.X = $X; $at.Y = $Y
        [void][UiDrive]::ClientToScreen($window, [ref]$at)
        [void][UiDrive]::PostMessageW($window, 0x20A, [IntPtr]($Delta -shl 16), [IntPtr]($at.X -bor ($at.Y -shl 16)))
    }
    'click' {
        $at = [IntPtr]($X -bor ($Y -shl 16))
        foreach ($m in 0x201, 0x202) {
            # The real pointer is elsewhere, so the window soon hears that this one has left.
            [void][UiDrive]::PostMessageW($window, 0x200, [IntPtr][int]($m -eq 0x202), $at)
            [void][UiDrive]::PostMessageW($window, $m, [IntPtr][int]($m -eq 0x201), $at)
            Start-Sleep -Milliseconds 60
        }
    }
    'size' { [void][UiDrive]::SetWindowPos($window, [IntPtr]::Zero, 0, 0, $Width, $Height, 0x16) }
    'info' {
        [void][UiDrive]::GetWindowRect($window, [ref]$rect)
        $p = Get-Process -Id $id
        "visible=$([UiDrive]::IsWindowVisible($window)) size=$($rect.R - $rect.L)x$($rect.B - $rect.T) cpu=$($p.TotalProcessorTime.TotalMilliseconds)ms mem=$([int]($p.PrivateMemorySize64 / 1MB))MB"
    }
    'shot' {
        [void][UiDrive]::GetWindowRect($window, [ref]$rect)
        $bitmap = New-Object Drawing.Bitmap ($rect.R - $rect.L), ($rect.B - $rect.T)
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        $dc = $graphics.GetHdc()
        # 2 = PW_RENDERFULLCONTENT, needed for GPU-drawn windows.
        [void][UiDrive]::PrintWindow($window, $dc, 2)
        $graphics.ReleaseHdc($dc)
        $graphics.Dispose()
        $bitmap.Save($Out, [Drawing.Imaging.ImageFormat]::Png)
        $bitmap.Dispose()
        "saved $Out"
    }
}
