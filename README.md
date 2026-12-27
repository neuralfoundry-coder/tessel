![Tessel 실행 화면: 분할 창, 명령 타임라인, 맨 위에 고정된 명령](docs/images/tessel.png)

# Tessel

[![다운로드](https://img.shields.io/github/v/release/neuralfoundry-coder/tessel?label=%EB%8B%A4%EC%9A%B4%EB%A1%9C%EB%93%9C)](https://github.com/neuralfoundry-coder/tessel/releases/latest)
[![Sponsor](https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?logo=githubsponsors)](https://github.com/sponsors/neuralfoundry-coder)
[![라이선스: 개인 비상업용 무료](https://img.shields.io/badge/license-personal%20noncommercial-blue)](LICENSE.md)

**Windows 터미널**: 빠른 화면 출력, macOS의 한영단축키 Capslock 전환 지원, 비정상 종료에도 유지되는 세션, 명령 블록, SFTP, WSL Ubuntu 자동 설치.

**Windows terminal**: fast rendering, macOS-style Caps Lock Korean/English switching, sessions that survive crashes, command blocks, SFTP, automatic WSL Ubuntu setup.

앱이 비정상 종료돼도 셸은 계속 실행되고, 다시 열면 그대로 이어집니다.

## 설치와 업데이트

[Releases](https://github.com/neuralfoundry-coder/tessel/releases/latest)에서 `Tessel-Setup-<버전>.exe`를 받아 실행하면 됩니다. 코드 서명이 없어 Windows가 경고하면 `추가 정보` → `실행`을 누르세요. 설치 파일은 `tools\make-installer.ps1`로 만듭니다 (Inno Setup 6 필요).
제거는 Windows 설정의 설치된 앱에서 합니다. 개발 중에는 아래 스크립트로 바로 설치할 수도 있습니다.

```powershell
powershell -ExecutionPolicy Bypass -File tools\install.ps1
```

`%LOCALAPPDATA%\Programs\Tessel`에 설치되고 시작 메뉴에 등록됩니다. 관리자 권한은 필요 없습니다.
빌드하려면 Rust와 Visual Studio C++ Build Tools가 있어야 합니다.

업데이트해도 실행 중인 셸은 유지됩니다. 새 세션 호스트는 기존 세션을 모두 닫은 뒤부터 적용됩니다.

## Linux 명령 쓰기

WSL2의 Ubuntu를 기본 셸로 씁니다. 관리자 승인과 재부팅이 한 번 필요할 수 있고, 나머지는 설치 파일이 자동으로 진행합니다. 실패하면 시작 메뉴의 **Tessel Linux 설정**으로 다시 합니다.
표준 패키지, 설명서(`man`), `systemd`까지 설치하고, 새 탭은 Linux 홈(`~`)에서 열립니다.

- Windows 파일은 `/mnt/c`, `/mnt/d`에 있습니다. 프로그램은 `sudo apt install 이름`으로 설치합니다.
- 큰 프로젝트는 Linux 쪽 폴더(`~`)에 두어야 빠릅니다.
- macOS의 `open`, `pbcopy`, `pbpaste`를 WSL과 Git Bash의 bash 프롬프트에서 쓸 수 있습니다. `open`은 파일, 폴더, URL만 받습니다.

## 설정과 환경 변수

![설정 화면](docs/images/settings.png)

Ctrl+,를 누르면 설정 화면이 열리고, 바꾼 내용은 바로 적용됩니다. 설정은 `%APPDATA%\tessel\config.toml`에 저장됩니다.

- **글꼴**: 목록에서 고르는 즉시 터미널에 반영됩니다. 크기와 줄 높이도 바꿀 수 있습니다.
- **색상**: 테마를 고르거나, 글자색, 배경색, ANSI 16색을 고쳐 내 테마로 저장합니다.
- **모양**: 창 스타일, 커서 모양과 깜빡임, 안쪽 여백, 배경 투명도를 바꿉니다.
- **단축키**: 동작을 고르고 새 키를 누르면 바뀝니다. 겹치는 키는 알려 줍니다.
- **환경 변수**: 여기에 넣은 값은 새로 여는 모든 셸(Ubuntu 포함)에 전달됩니다. `이름=값`을 이름 칸에 한 번에 붙여넣어도 됩니다.
- 값은 `%APPDATA%\tessel\environment.dat`에 Windows 계정으로 암호화해 저장하며, 다른 PC로 복사해도 열리지 않습니다. 설치 파일에도 들어가지 않습니다.

## 창과 탭

- **새 창**: Ctrl+Shift+N을 누르거나 아이콘을 다시 실행합니다. 창마다 따로 닫힙니다.
- **탭 분리**: 탭을 탭 줄 밖으로 끌어 놓으면 새 창이 됩니다. 셸은 끊기지 않습니다.
- **탭 합치기**: 탭을 다른 Tessel 창의 위쪽에 끌어 놓습니다. 탭 줄 안에서 끌면 순서가 바뀝니다.
- **줄바꿈**: Shift+Enter는 줄을 바꾸고 Enter는 실행합니다. Claude Code에서도 전체 화면 모드까지 별도 설정 없이 됩니다. Shift+Enter를 구분하지 않는 전체 화면 프로그램에서는 Enter와 같고, 설정의 일반 페이지에서 바꿀 수 있습니다.
- **복사와 붙여넣기**: Ctrl+C, Ctrl+V 외에 Win+C, Win+V도 됩니다. Tessel 창에서는 Win+V가 Windows 클립보드 기록 대신 붙여넣기로 동작합니다.
- **한영 전환**: 한/영 키 외에 Caps Lock을 짧게 눌러도 바뀝니다. 길게 누르면 대문자 고정이고, 끄려면 `capslock_hangul = false`로 두세요.
- 비정상 종료나 재부팅 뒤에는 열려 있던 창이 모두 다시 열립니다.

## 명령 단위로 보기

- **타임라인**: 오른쪽 가장자리의 점이 지금까지의 명령입니다. 올리면 명령과 소요 시간이 보이고, 누르면 그 위치로 갑니다.
- **명령 고정**: 긴 출력을 거슬러 올라가면 그 출력을 만든 명령이 맨 위에 남습니다. 누르면 명령 위치로 갑니다.
- **블록 버튼**: 명령이나 출력에 마우스를 올리면 다시 입력, 출력 복사, 접기 버튼이 나옵니다.

## SFTP로 파일 주고받기

![Tessel SFTP: 왼쪽은 내 PC, 오른쪽은 서버](docs/images/sftp.png)

시작 메뉴의 **Tessel SFTP**나 명령 팔레트의 `SFTP 열기`로 실행합니다. 별도 앱이라 Tessel을 닫아도 전송이 계속됩니다.

- **자동 연결**: 터미널에서 `ssh`로 접속한 상태에서 `SFTP 열기`를 실행하면 그 서버에 바로 연결합니다. 비밀번호로 접속하는 서버는 비밀번호를 한 번 더 묻습니다. PowerShell과 bash에서 직접 입력한 `ssh` 명령을 인식합니다.
- **연결**: PC에 있는 `ssh`를 그대로 써서 `~/.ssh/config`, 키, ssh-agent가 모두 적용됩니다. 키가 Linux 쪽에 있으면 WSL을 고르세요. 비밀번호는 저장하지 않습니다.
- **전송**: 파일이나 폴더를 골라 Enter를 누르거나, 탐색기에서 끌어다 놓으면 올라갑니다. 같은 이름이 있으면 먼저 묻습니다.
- **중단**: 전송이 끊겨도 기존 파일은 그대로입니다. 받던 내용은 `.part` 파일에만 쓰고, 다 받은 뒤에 이름을 바꿉니다.
- **링크와 특수 파일**: 폴더를 전송할 때 폴더 링크, 파이프, Windows에서 쓸 수 없는 이름은 건너뛰고 목록으로 알려 줍니다.

| 기능 | 키 |
|---|---|
| 폴더 열기, 전송 / 상위 폴더 | Enter / Backspace |
| 내 PC와 서버 사이 이동 / 경로 입력 | F6 / Ctrl+L |
| 이름 변경 / 새 폴더 / 삭제 | F2 / F7 / Delete |
| 모두 선택 / 새로 고침 | Ctrl+A / F5 |

## Mac 스타일

설정의 모양과 단축키 페이지에서 고르거나 설정 파일에 적습니다. `windows`로 바꾸면 원래 모양과 단축키로 돌아갑니다.

```toml
appearance = "mac"
shortcuts = "mac"
```

Mac의 Command는 Alt, Command+Option은 Ctrl+Alt로 바꿔 누릅니다.

| 기능 | 키 |
|---|---|
| 새 탭 / 프로필 선택 | Alt+T / Alt+O |
| 분할 창 닫기 / 탭 닫기 | Alt+W / Ctrl+Alt+W |
| 이전 / 다음 탭, 번호로 이동 | Alt+← / Alt+→, Alt+1 ~ 9 |
| 오른쪽 / 아래로 분할 | Alt+D / Alt+Shift+D |
| 분할 창 이동 | Alt+[ / Alt+], Ctrl+Alt+방향키 |
| 분할 창 확대 / 크기 조절 | Alt+Shift+Enter / Ctrl+Shift+방향키 |
| 복사 / 붙여넣기 / 검색 | Alt+C / Alt+V / Alt+F |
| 화면 지우기 / 전체 화면 | Alt+K / Alt+Enter |
| 이전 / 다음 명령 | Alt+Shift+↑ / Alt+Shift+↓ |
| 명령 팔레트 / 설정 | Alt+Shift+O / Alt+, |
| 새 창 / 최소화 / 종료 | Alt+N / Alt+M / Alt+Q |

겹치지 않는 아래 기본 단축키도 함께 동작합니다. bash의 Alt+D, Alt+F, Alt+C 같은 편집 키는 Tessel이 먼저 씁니다.

## 주요 단축키

| 기능 | 키 |
|---|---|
| 새 창 / 새 탭 | Ctrl+Shift+N / Ctrl+N |
| 명령 팔레트 | Ctrl+Shift+P |
| 핫키 창 열기/숨기기 (어디서나) | Ctrl+` |
| 새 탭 / 프로필 선택 | Ctrl+Shift+T / Ctrl+Shift+Space |
| 오른쪽 / 아래로 분할 | Alt+Shift++ / Alt+Shift+- |
| 분할 창 이동 / 크기 조절 | Alt+방향키 / Alt+Shift+방향키 |
| 분할 창 확대 / 닫기 | Ctrl+Shift+Z / Ctrl+Shift+W |
| 검색 | Ctrl+Shift+F |
| 이전 / 다음 명령 블록 | Ctrl+Alt+↑ / Ctrl+Alt+↓ |
| 블록 출력 복사 / 다시 실행 / 접기 | Ctrl+Shift+O / Ctrl+Shift+R / Ctrl+Shift+B |
| 설정 | Ctrl+, |
| UI 완전히 종료 (셸은 유지) | Ctrl+Shift+Q |

- 다시 실행은 명령을 프롬프트에 입력만 합니다. Enter를 눌러야 실행됩니다.
- 왼쪽 여백의 색 막대가 명령 상태입니다. 초록은 성공, 빨강은 실패, 파랑은 실행 중이며 클릭하면 접힙니다.
- 마우스를 쓰는 프로그램 안에서는 Shift를 누른 채 드래그하면 텍스트가 선택됩니다.
- Ctrl+클릭으로 프로그램이 출력한 웹 링크를 엽니다.

## 알아 둘 점

- **창 닫기(X)**: 창과 그 안의 셸을 모두 끝냅니다. 실행 중인 명령이 있으면 먼저 묻습니다. 설정에서 `close_button = "background"`로 바꾸면 창만 숨기고 셸은 계속 실행합니다.
- **탭 닫기**: 셸과 그 안의 콘솔 프로그램을 종료합니다. 셸에서 연 GUI 프로그램은 남습니다.
- **재부팅 후**: 프로세스는 되살릴 수 없습니다. 탭 배치, 작업 폴더, 이전 출력만 복원됩니다.
- **화면 저장**: 복원을 위해 출력이 `%LOCALAPPDATA%\tessel`에 저장됩니다. 비밀 정보가 남는 것이 싫으면 `persist_output = false`로 끄세요. 끄면 저장된 출력도 지워집니다.
- **관리자 권한**: 관리자로 실행한 Tessel은 일반 Tessel과 세션을 공유하지 않습니다.
- **셸 통합**: PowerShell과 bash에서 모든 블록 기능이 동작합니다. cmd는 프롬프트와 작업 폴더만 인식합니다.

## 다른 PC에 설치

설치 파일 하나로 같은 환경이 됩니다: 설정(`installer\config.toml`), 글꼴, WSL과 Ubuntu, 패키지(`installer\packages.txt`). 두 파일을 고치고 설치 파일을 다시 만들면 내용이 바뀝니다. 이미 있는 설정은 덮어쓰지 않습니다.

자동으로 만든 Linux 계정에는 비밀번호가 없고 `sudo`가 비밀번호를 묻지 않습니다.

## 개발

아이콘 원본은 `assets\tessel.svg`이고, 16~32px는 `tessel-small.svg`를 씁니다. 고친 뒤 `tools\make-icon.ps1`을 실행하세요.

구조와 크레이트 간 계약은 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)에 있습니다.

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`tools\ui-drive.ps1`은 실제 세션과 분리된 창을 띄워 키 입력과 스크린샷으로 UI를 점검합니다.

## 후원

Tessel이 도움이 되었다면 [GitHub Sponsors](https://github.com/sponsors/neuralfoundry-coder)로 개발을 응원해 주세요.

## 라이선스

**개인의 비상업적 사용만 무료입니다.** 상업적 이용, 회사나 단체에서의 사용, 재배포는 사전 허가가 필요합니다. 전체 조건은 [LICENSE.md](LICENSE.md)에 있고, 허가는 [Issues](https://github.com/neuralfoundry-coder/tessel/issues)로 문의하세요.

함께 제공되는 다른 저작자의 구성 요소에는 각자의 라이선스가 적용됩니다. [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)를 보세요.
