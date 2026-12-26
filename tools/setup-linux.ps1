# Gives this PC the same Linux environment everywhere: WSL, Ubuntu with an account, and
# the packages in packages.txt. Runs from the installer without questions, continues by
# itself after a restart, and is safe to run again.
#   powershell -ExecutionPolicy Bypass -File setup-linux.ps1
param(
    # Used by the script itself for the part that needs admin rights.
    [switch]$AdminPart,
    # For tests: a separate distribution and settings file.
    [string]$Distro = 'Ubuntu',
    [string]$Config = (Join-Path $env:APPDATA 'tessel\config.toml'),
    [switch]$NoPause
)
$ErrorActionPreference = 'Stop'
$env:WSL_UTF8 = '1'
$wsl = "$env:SystemRoot\System32\wsl.exe"
$lxss = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'

function Write-Step([string]$Text) { Write-Host "`n$Text" -ForegroundColor Cyan }

function Test-Wsl { Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss\MSI' }

function Test-Platform {
    $feature = Get-CimInstance Win32_OptionalFeature -Filter "Name='VirtualMachinePlatform'"
    $feature -and $feature.InstallState -eq 1
}

function Test-Git {
    (Test-Path "$env:ProgramFiles\Git\bin\bash.exe") -or
        (Test-Path "$env:LOCALAPPDATA\Programs\Git\bin\bash.exe")
}

function Get-DistroKey {
    Get-ChildItem $lxss -ErrorAction SilentlyContinue |
        Where-Object { $_.GetValue('DistributionName') -eq $Distro } | Select-Object -First 1
}

function Install-WithWinget([string]$Id) {
    if (-not (Get-Command winget -ErrorAction SilentlyContinue)) { return $false }
    & winget install --id $Id -e --source winget --silent --accept-package-agreements --accept-source-agreements --disable-interactivity | Out-Host
    $LASTEXITCODE -eq 0
}

if ($AdminPart) {
    $restart = $false
    try {
        if (-not (Test-Platform)) {
            Write-Step 'Windows의 가상 머신 기능을 켭니다.'
            $result = Enable-WindowsOptionalFeature -Online -FeatureName VirtualMachinePlatform -All -NoRestart -WarningAction SilentlyContinue
            $restart = [bool]$result.RestartNeeded
        }
        if (-not (Test-Wsl)) {
            Write-Step 'WSL을 설치합니다.'
            if (-not (Install-WithWinget 'Microsoft.WSL')) {
                & $wsl --install --no-distribution | Out-Host
                $restart = $true
            }
        }
        if (-not (Test-Git)) {
            Write-Step 'Git을 설치합니다.'
            if (-not (Install-WithWinget 'Git.Git')) { Write-Warning 'Git을 설치하지 못했습니다. Ubuntu에는 영향이 없습니다.' }
        }
    } catch {
        Write-Host $_ -ForegroundColor Red
        Start-Sleep 10
        exit 1
    }
    if ($restart) { exit 3010 }
    exit 0
}

# Continues at the next sign-in.
function Register-Continue {
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
    if (-not (Test-Path $key)) { New-Item $key | Out-Null }
    Set-ItemProperty $key 'TesselLinuxSetup' "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`""
}

function Request-Restart {
    Register-Continue
    Write-Host "`nPC를 재부팅해야 합니다. 재부팅 후 로그인하면 나머지가 자동으로 진행됩니다." -ForegroundColor Yellow
    if ($NoPause) { return }
    Add-Type -AssemblyName System.Windows.Forms
    $answer = [Windows.Forms.MessageBox]::Show("Linux 환경을 마저 설치하려면 재부팅해야 합니다.`n로그인하면 나머지가 자동으로 진행됩니다.`n`n열어 둔 작업을 저장했나요? '예'를 누르면 지금 재부팅합니다.", 'Tessel', 'YesNo', 'Question')
    if ($answer -eq 'Yes') { & "$env:SystemRoot\System32\shutdown.exe" /r /t 5 }
}

function Invoke-Root([string]$Script) { & $wsl -d $Distro -u root -e bash -c $Script }

function Install-Distro {
    Write-Step 'Ubuntu를 내려받아 설치합니다. 몇 분 걸릴 수 있습니다.'
    $options = @('--install', '-d', 'Ubuntu', '--no-launch')
    if ($Distro -ne 'Ubuntu') { $options += '--name', $Distro }
    & $wsl @options | Out-Host
    $key = Get-DistroKey
    if (-not $key) { return $false }
    # Skips the questions of the first start; the account is made below.
    Set-ItemProperty $key.PSPath 'RunOOBE' 0 -Type DWord
    $true
}

function Add-Account {
    Invoke-Root 'getent passwd 1000 >/dev/null'
    if ($LASTEXITCODE -eq 0) { return }
    $name = ($env:USERNAME.ToLowerInvariant() -replace '[^a-z0-9_-]', '') -replace '^[^a-z_]+', ''
    if (-not $name -or $name -eq 'root') { $name = 'user' }
    Write-Step "Linux 계정 '$name'을(를) 만듭니다."
    Invoke-Root "useradd -m -u 1000 -s /bin/bash -G adm,cdrom,sudo,dip,plugdev $name"
    if ($LASTEXITCODE -ne 0) { throw 'Linux 계정을 만들지 못했습니다.' }
    # Without a password. This gives nothing away: whoever is signed in to Windows can
    # become root with `wsl -u root` anyway.
    Invoke-Root "echo '$name ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/90-tessel; chmod 440 /etc/sudoers.d/90-tessel"
    & $wsl --manage $Distro --set-default-user $name | Out-Host
}

function Install-Packages {
    Write-Step '명령과 개발 도구를 설치합니다.'
    $list = "$PSScriptRoot\packages.txt", "$(Split-Path $PSScriptRoot -Parent)\installer\packages.txt" |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    $packages = @(Get-Content $list | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[a-z0-9][a-z0-9.+:-]*$' })
    & $wsl -d $Distro -u root -- apt-get update
    if ($LASTEXITCODE -ne 0) { throw '패키지 목록을 받지 못했습니다. 인터넷 연결을 확인하고 다시 실행하세요.' }
    & $wsl -d $Distro -u root -- env DEBIAN_FRONTEND=noninteractive apt-get install -y @packages
    if ($LASTEXITCODE -ne 0) {
        # One package missing from this release must not hold up the others.
        foreach ($package in $packages) {
            & $wsl -d $Distro -u root -- env DEBIAN_FRONTEND=noninteractive apt-get install -y -q $package
            if ($LASTEXITCODE -ne 0) { Write-Warning "$package 을(를) 설치하지 못했습니다." }
        }
    }
    # Minimized images leave out the manual pages.
    Invoke-Root 'if command -v unminimize >/dev/null; then yes | unminimize; fi'
    Invoke-Root 'command -v update-command-not-found >/dev/null && update-command-not-found >/dev/null 2>&1'
}

function Enable-Systemd {
    Invoke-Root 'grep -qsF [boot] /etc/wsl.conf'
    if ($LASTEXITCODE -ne 0) {
        Invoke-Root '{ echo; echo [boot]; echo systemd=true; } >> /etc/wsl.conf'
        & $wsl --terminate $Distro | Out-Null
    }
}

function Set-DefaultProfile {
    if (-not (Test-Path $Config)) { return }
    $text = [IO.File]::ReadAllText($Config)
    $line = "default_profile = `"WSL: $Distro`""
    $new = [regex]::Replace($text, '(?m)^default_profile[ \t]*=[^\r\n]*', $line)
    if ($new -ne $text) { [IO.File]::WriteAllText($Config, $new, (New-Object Text.UTF8Encoding($false))) }
}

function Show-Check {
    Write-Step '명령을 확인합니다.'
    $check = 'm=; for c in ls grep sed awk find xargs apt dpkg sudo systemctl journalctl man ssh scp rsync curl wget git vim nano tmux zsh gcc make python3 pip3 jq htop tree lsof dig nc ip ping ps top; do command -v $c >/dev/null || m=$m,$c; done; echo missing=$m; echo systemd=$(ps -p 1 -o comm=); echo user=$(whoami); . /etc/os-release; echo $PRETTY_NAME'
    & $wsl -d $Distro -e bash -c $check
}

$state = Join-Path $env:LOCALAPPDATA 'tessel'
New-Item -ItemType Directory -Force $state | Out-Null
$retry = Join-Path $state 'setup-retry'
try { Start-Transcript (Join-Path $state 'setup.log') | Out-Null } catch { }
$failed = $false
try {
    if (-not ((Test-Wsl) -and (Test-Platform) -and (Test-Git))) {
        Write-Step 'Windows 기능을 준비합니다. 관리자 승인 창이 나오면 "예"를 누르세요.'
        $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -AdminPart"
        $admin = Start-Process powershell.exe -Verb RunAs -ArgumentList $arguments -PassThru -Wait
        if ($admin.ExitCode -eq 3010) { Request-Restart; return }
        if ($admin.ExitCode -ne 0) { throw 'Windows 기능을 준비하지 못했습니다.' }
    }
    if (-not (Get-DistroKey) -and -not (Install-Distro)) {
        # Often a restart that is still due. Try once more after one.
        if (-not (Test-Path $retry)) {
            New-Item $retry -ItemType File | Out-Null
            Request-Restart
            return
        }
        throw 'Ubuntu를 설치하지 못했습니다. 인터넷 연결과 BIOS의 가상화(VT-x, SVM) 설정을 확인하세요.'
    }
    Remove-Item $retry -ErrorAction SilentlyContinue
    Add-Account
    Install-Packages
    Enable-Systemd
    Set-DefaultProfile
    Show-Check
    Write-Host "`n완료했습니다. Tessel의 새 탭은 이제 Ubuntu로 열립니다." -ForegroundColor Green
} catch {
    $failed = $true
    Write-Host "`n$_" -ForegroundColor Red
    Write-Host '시작 메뉴의 "Tessel Linux 설정"으로 다시 시도할 수 있습니다.'
} finally {
    try { Stop-Transcript | Out-Null } catch { }
    if (-not $NoPause) { $null = Read-Host "`nEnter 키를 누르면 이 창을 닫습니다" }
}
if ($failed) { exit 1 }
