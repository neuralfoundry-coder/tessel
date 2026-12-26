; Built by tools\make-installer.ps1. Installs for the current user, without admin rights.
#ifndef AppVersion
  #error Run tools\make-installer.ps1
#endif
#ifndef AppName
  #define AppName "Tessel"
  #define AppGuid "7E0F6C52-6B0B-4C55-9C2B-3F1D7A5E8A41"
#endif

[Setup]
AppId={{{#AppGuid}}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\{#AppName}
DisableProgramGroupPage=yes
DisableDirPage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
LicenseFile={#LicenseText}
SetupIconFile={#Root}\assets\tessel.ico
UninstallDisplayIcon={app}\tessel.exe
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir={#OutDir}
OutputBaseFilename={#AppName}-Setup-{#AppVersion}
; Running shells must survive an update; see PrepareToInstall.
CloseApplications=no
RestartApplications=no

[Languages]
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"

[Tasks]
Name: "linux"; Description: "Ubuntu와 개발 도구 자동 설치 (관리자 승인과 재부팅이 필요할 수 있음)"
Name: "desktopicon"; Description: "바탕 화면에 바로가기 만들기"; Flags: unchecked

[InstallDelete]
Type: files; Name: "{app}\*.old-*"

[Files]
Source: "{#BinDir}\tessel.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\tessel-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\tessel-sftp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\third_party\conpty\conpty.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\third_party\conpty\OpenConsole.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\third_party\conpty\LICENSE"; DestDir: "{app}"; DestName: "ConPTY-LICENSE.txt"; Flags: ignoreversion
Source: "{#Root}\tools\setup-linux.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#LicenseText}"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#Root}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\installer\packages.txt"; DestDir: "{app}"; Flags: ignoreversion
; Existing settings are never replaced or removed.
Source: "{#Root}\installer\config.toml"; DestDir: "{userappdata}\tessel"; Flags: onlyifdoesntexist uninsneveruninstall
Source: "{#Root}\third_party\cascadia\LICENSE"; DestDir: "{app}"; DestName: "CascadiaMono-LICENSE.txt"; Flags: ignoreversion
Source: "{#Root}\third_party\cascadia\CascadiaMono.ttf"; DestDir: "{autofonts}"; FontInstall: "Cascadia Mono"; Flags: onlyifdoesntexist uninsneveruninstall; Check: FontIsMissing

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\tessel.exe"; WorkingDir: "{%USERPROFILE}"
Name: "{autoprograms}\{#AppName} SFTP"; Filename: "{app}\tessel-sftp.exe"; WorkingDir: "{%USERPROFILE}"
Name: "{autoprograms}\{#AppName} Linux 설정"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\setup-linux.ps1"""; IconFilename: "{app}\tessel.exe"; WorkingDir: "{%USERPROFILE}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\tessel.exe"; WorkingDir: "{%USERPROFILE}"; Tasks: desktopicon

[Run]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\setup-linux.ps1"""; WorkingDir: "{%USERPROFILE}"; Flags: nowait; Tasks: linux
Filename: "{app}\tessel.exe"; Description: "{#AppName} 실행"; WorkingDir: "{%USERPROFILE}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\*.old-*"
Type: dirifempty; Name: "{app}"

[Code]
function FontIsMissing(): Boolean;
begin
  Result := not FileExists(ExpandConstant('{win}\Fonts\CascadiaMono.ttf'));
end;

{ Stops programs by full path, so that other copies of Tessel are left alone. }
procedure StopPrograms(Names: String);
var
  Dir, Command: String;
  Code: Integer;
begin
  Dir := ExpandConstant('{app}');
  StringChangeEx(Dir, '''', '''''', True);
  Command := '-NoProfile -Command "Get-Process ' + Names + ' -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.Path -like ''' + Dir + '\*'' } | Stop-Process -Force"';
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'), Command, '', SW_HIDE,
    ewWaitUntilTerminated, Code);
end;

{ A running program can be renamed but not overwritten. Only the window is closed; the
  session host with its shells and the SFTP window with its transfers keep running from the
  renamed files. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Names: array of String;
  I: Integer;
  Path, Suffix: String;
begin
  Result := '';
  StopPrograms('tessel');
  Suffix := '.old-' + GetDateTimeString('yyyymmddhhnnss', #0, #0);
  Names := ['tessel.exe', 'tessel-host.exe', 'tessel-sftp.exe', 'conpty.dll', 'OpenConsole.exe'];
  for I := 0 to GetArrayLength(Names) - 1 do
  begin
    Path := ExpandConstant('{app}\') + Names[I];
    if FileExists(Path) and not RenameFile(Path, Path + Suffix) then
    begin
      Result := Path + ' 파일을 바꿀 수 없습니다. Tessel을 모두 종료한 뒤 다시 시도하세요.';
      Exit;
    end;
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := UninstallSilent or (MsgBox('실행 중인 Tessel의 셸과 그 안의 프로그램이 모두 종료됩니다.' + #13#10 +
    '계속할까요?', mbConfirmation, MB_YESNO) = IDYES);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    StopPrograms('tessel,tessel-host,tessel-sftp,OpenConsole');
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
    if MsgBox('설정과 저장된 화면 기록도 지울까요?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    begin
      DelTree(ExpandConstant('{userappdata}\tessel'), True, True, True);
      DelTree(ExpandConstant('{localappdata}\tessel'), True, True, True);
    end;
end;
