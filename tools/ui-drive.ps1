# Drives an isolated Tessel window for manual UI checks.
# Keys are posted to that window only, so the desktop stays usable meanwhile.
#
#   ui-drive.ps1 start -Exe <tessel.exe> -State <dir>
#   ui-drive.ps1 type  -Text "dir" -Enter
#   ui-drive.ps1 key   -Vk 0x70        (bind F-keys to actions in the test config)
#   ui-drive.ps1 click -X 400 -Y 60    (client pixels)
#   ui-drive.ps1 size  -Width 1000 -Height 600
#   ui-drive.ps1 shot  -Out <file.png>
#   ui-drive.ps1 stop
param(
    [Parameter(Mandatory)][ValidateSet('start', 'type', 'key', 'click', 'size', 'shot', 'stop', 'info')][string]$Command,
    [string]$Exe,
    [string]$State = "$env:TEMP\tessel-ui",
    [string]$Text = '',
    [switch]$Enter,
    [int]$Vk,
    [int]$X,
    [int]$Y,
    [int]$Width = 1100,
    [int]$Height = 700,
    [string]$Out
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
    public static IntPtr Find(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var s = new StringBuilder(64); GetWindowTextW(h, s, 64);
            if (p == pid && s.ToString() == "Tessel") { found = h; return false; }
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

$id = [uint32](Get-Content $pidFile)
if ($Command -eq 'stop') {
    Stop-Process -Id $id -ErrorAction SilentlyContinue
    return
}
$window = [UiDrive]::Find($id)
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
    'key' { [UiDrive]::Key($window, [uint32]$Vk) }
    'click' {
        $at = [IntPtr]($X -bor ($Y -shl 16))
        foreach ($m in 0x200, 0x201, 0x202) {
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
