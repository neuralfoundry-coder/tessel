# Finishes the Linux environment after WSL was enabled and the PC restarted.
#   powershell -ExecutionPolicy Bypass -File tools\setup-linux.ps1
# Safe to run again.
$ErrorActionPreference = 'Stop'
$distro = 'Ubuntu'
$wsl = "$env:SystemRoot\System32\wsl.exe"

function Test-Distro {
    $keys = Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss' -ErrorAction SilentlyContinue
    @($keys | Where-Object { $_.GetValue('DistributionName') -eq $distro }).Count -gt 0
}

if (-not (Test-Distro)) {
    Write-Host "`nUbuntu를 설치합니다." -ForegroundColor Cyan
    Write-Host '곧 Linux에서 쓸 사용자 이름과 비밀번호를 직접 정합니다. 입력한 비밀번호는 화면에 보이지 않습니다.'
    Write-Host '그 뒤 Ubuntu 프롬프트($)가 나오면 exit 를 입력하세요. 나머지는 자동으로 진행됩니다.' -ForegroundColor Yellow
    & $wsl --install -d $distro
    if (-not (Test-Distro)) {
        throw 'Ubuntu를 설치하지 못했습니다. PC를 재부팅했는지, BIOS에서 가상화(VT-x)가 켜져 있는지 확인하세요.'
    }
}

Write-Host "`n기본 도구를 설치합니다." -ForegroundColor Cyan
# ubuntu-standard is what a regular Ubuntu installation has beyond the minimum.
$packages = 'ubuntu-minimal ubuntu-standard software-properties-common command-not-found manpages manpages-dev build-essential git curl wget vim nano less man-db zip unzip rsync tree jq htop tmux zsh file lsof bind9-dnsutils iputils-ping traceroute openssh-client netcat-openbsd net-tools python3 python3-pip python3-venv ripgrep fzf bash-completion language-pack-ko' -split ' '
& $wsl -d $distro -u root -- apt-get update
if ($LASTEXITCODE -ne 0) { throw 'apt-get update가 실패했습니다. 인터넷 연결을 확인하고 다시 실행하세요.' }
& $wsl -d $distro -u root -- env DEBIAN_FRONTEND=noninteractive apt-get install -y @packages
if ($LASTEXITCODE -ne 0) {
    # One package missing from this release must not hold up the others.
    foreach ($package in $packages) {
        & $wsl -d $distro -u root -- env DEBIAN_FRONTEND=noninteractive apt-get install -y -q $package
        if ($LASTEXITCODE -ne 0) { Write-Warning "$package 을(를) 설치하지 못했습니다." }
    }
}

Write-Host "`n설명서와 서비스 관리(systemd)를 켭니다." -ForegroundColor Cyan
# Minimized images leave out the manual pages.
& $wsl -d $distro -u root -e bash -c 'if command -v unminimize >/dev/null; then yes | unminimize; fi'
& $wsl -d $distro -u root -e bash -c 'grep -qsF [boot] /etc/wsl.conf'
if ($LASTEXITCODE -ne 0) {
    & $wsl -d $distro -u root -e bash -c '{ echo; echo [boot]; echo systemd=true; } >> /etc/wsl.conf'
    & $wsl --terminate $distro | Out-Null
}
& $wsl -d $distro -u root -e bash -c 'command -v update-command-not-found >/dev/null && update-command-not-found >/dev/null 2>&1'

Write-Host "`n명령을 확인합니다." -ForegroundColor Cyan
$check = 'm=; for c in ls grep sed awk find xargs apt dpkg sudo systemctl journalctl man ssh scp rsync curl wget git vim nano tmux zsh gcc make python3 pip3 jq htop tree lsof dig nc ip ping ps top crontab; do command -v $c >/dev/null || m=$m,$c; done; echo missing=$m; echo systemd=$(ps -p 1 -o comm=); . /etc/os-release; echo $PRETTY_NAME'
& $wsl -d $distro -e bash -c $check

$config = Join-Path $env:APPDATA 'tessel\config.toml'
if (Test-Path $config) {
    $text = [IO.File]::ReadAllText($config)
    $line = "default_profile = `"WSL: $distro`""
    $new = [regex]::Replace($text, '(?m)^default_profile[ \t]*=[^\r\n]*', $line)
    if ($new -ne $text) { [IO.File]::WriteAllText($config, $new, (New-Object Text.UTF8Encoding($false))) }
}
Write-Host "`n완료했습니다. Tessel의 새 탭은 이제 Ubuntu로 열립니다." -ForegroundColor Green