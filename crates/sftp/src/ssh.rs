//! Runs the installed SSH client, which takes care of keys, agents, `known_hosts`, and jump
//! hosts as in a terminal.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use anyhow::{Context as _, Result, anyhow};
pub use tessel_app::ssh::{Target, Via};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::askpass::CANCEL_VAR;
use crate::client::Client;
use crate::names;

/// Set for the program that SSH starts to ask for a password; holds the server's name.
pub const ASKPASS_VAR: &str = "TESSEL_SFTP_ASKPASS";

/// Ends the SSH client when dropped, or earlier.
#[derive(Clone, Default)]
pub struct Process(Arc<Mutex<Running>>);

#[derive(Default)]
struct Running {
    child: Option<Child>,
    stopped: bool,
}

impl Process {
    pub fn stop(&self) {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        running.stopped = true;
        if let Some(mut child) = running.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Takes over a new process, or ends it if `stop` came first.
    fn set(&self, child: Child) {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let stopped = running.stopped;
        running.child = Some(child);
        drop(running);
        if stopped {
            self.stop();
        }
    }
}

/// Runs SSH in WSL. WSL connects the standard input of a Windows program to that of its
/// parent, so the password window would swallow what is meant for the server; the script in
/// between gives it an empty input. The arguments of SSH are passed on as they are.
const WSL_SCRIPT: &str = r#"d=$(mktemp -d) || exit 1
trap 'rm -rf "$d"' EXIT
printf '#!/bin/sh\nexec "$TESSEL_SFTP_EXE" "$@" </dev/null\n' >"$d/askpass"
chmod 700 "$d/askpass"
SSH_ASKPASS="$d/askpass" ssh "$@""#;

fn arguments(target: &Target) -> Result<Vec<String>> {
    let (host, port) = names::target(&target.host).map_err(|e| anyhow!(e))?;
    let mut args: Vec<String> = [
        "-oForwardX11=no",
        "-oForwardAgent=no",
        "-oClearAllForwardings=yes",
        "-oPermitLocalCommand=no",
        "-oRemoteCommand=none",
        "-oRequestTTY=no",
        "-oConnectTimeout=20",
        // Notices a dead line within a minute.
        "-oServerAliveInterval=15",
        "-oServerAliveCountMax=3",
    ]
    .map(String::from)
    .into();
    if let Some(port) = port {
        args.push(format!("-p{port}"));
    }
    if let Some(identity) = &target.identity {
        args.extend(["-i".into(), identity.clone()]);
    }
    if let Some(jump) = &target.jump {
        for server in jump.split(',') {
            names::target(server).map_err(|e| anyhow!("-J {jump}: {e}"))?;
        }
        args.extend(["-J".into(), jump.clone()]);
    }
    args.extend(["-s".into(), "--".into(), host, "sftp".into()]);
    Ok(args)
}

fn command(target: &Target, cancel_file: &Path) -> Result<Command> {
    let args = arguments(target)?;
    let askpass = env::current_exe()?;
    let mut command = match target.via {
        Via::Windows => {
            let system = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            let bundled = Path::new(&system).join(r"System32\OpenSSH\ssh.exe");
            Command::new(if bundled.exists() {
                bundled
            } else {
                "ssh.exe".into()
            })
        }
        Via::Wsl => {
            let mut command = Command::new("wsl.exe");
            command.args(&target.wsl);
            command.args(["--cd", "~", "-e", "sh", "-c", WSL_SCRIPT, "sh"]);
            // Named variables also go back from Linux to the Windows program that asks.
            let own = format!(
                "TESSEL_SFTP_EXE/p:SSH_ASKPASS_REQUIRE:SSH_ASKPASS_PROMPT:{ASKPASS_VAR}:{CANCEL_VAR}"
            );
            let list = match env::var("WSLENV") {
                Ok(list) if !list.is_empty() => format!("{list}:{own}"),
                _ => own,
            };
            command.env("WSLENV", list).env("TESSEL_SFTP_EXE", &askpass);
            command
        }
    };
    command
        .args(args)
        .env("SSH_ASKPASS", askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(ASKPASS_VAR, &target.host)
        .env(CANCEL_VAR, cancel_file)
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// Connects and logs in. Blocks until done, or until `process` is stopped.
pub fn connect(
    target: &Target,
    process: &Process,
    cancel_file: &Path,
    on_close: impl FnOnce() + Send + 'static,
) -> Result<Client> {
    let mut child = command(target, cancel_file)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(match target.via {
            Via::Windows => "ssh.exe를 시작하지 못했습니다. Windows 설정의 선택적 기능에서 OpenSSH 클라이언트를 설치하세요",
            Via::Wsl => "WSL을 시작하지 못했습니다",
        })?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (stdin, stdout, mut stderr) = (
        stdin.context("stdin")?,
        stdout.context("stdout")?,
        stderr.context("stderr")?,
    );
    process.set(child);
    // Must be read all the time, or SSH would stop once the pipe is full.
    let messages = thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0; 1024];
        while let Ok(len @ 1..) = stderr.read(&mut buffer) {
            kept.extend(&buffer[..len]);
            let excess = kept.len().saturating_sub(4096);
            kept.drain(..excess);
        }
        kept
    });
    match Client::connect(stdout, stdin, on_close) {
        Ok(client) => Ok(client),
        Err(error) => {
            process.stop();
            let output = messages.join().unwrap_or_default();
            let reason = explain(&String::from_utf8_lossy(&output));
            Err(match reason.is_empty() {
                true => error.context("연결하지 못했습니다"),
                false => anyhow!(reason),
            })
        }
    }
}

/// The lines of SSH's output that tell why it gave up.
fn explain(output: &str) -> String {
    let clean = output.replace('\r', "");
    let lines: Vec<&str> = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added"))
        .collect();
    let last = &lines[lines.len().saturating_sub(12)..];
    let text = last.join("\n");
    let hint = if text.contains("Permission denied") {
        "로그인하지 못했습니다. 비밀번호나 키를 확인하세요."
    } else if text.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        "서버의 호스트 키가 전과 다릅니다. 누군가 연결을 가로채고 있을 수 있습니다. \
         서버를 다시 설치한 것이 확실할 때만 known_hosts에서 옛 키를 지우세요."
    } else if text.contains("Could not resolve hostname") {
        "서버 이름을 찾지 못했습니다."
    } else if text.contains("timed out") || text.contains("Connection refused") {
        "서버에 닿지 못했습니다. 주소와 포트를 확인하세요."
    } else if text.contains("subsystem request failed") {
        "서버에서 SFTP를 지원하지 않습니다."
    } else {
        return text;
    };
    format!("{hint}\n\n{text}")
}

/// Host names from the SSH configuration, for the connection list.
pub fn configured_hosts(via: Via) -> Vec<String> {
    let mut hosts = BTreeSet::new();
    match via {
        Via::Windows => {
            if let Some(home) = env::var_os("USERPROFILE") {
                let folder = PathBuf::from(home).join(".ssh");
                read_config(&folder.join("config"), &folder, &mut hosts, 0);
            }
        }
        Via::Wsl => {
            let output = Command::new("wsl.exe")
                .args(["--cd", "~", "-e", "cat", ".ssh/config"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(output) = output {
                parse_config(&String::from_utf8_lossy(&output.stdout), &mut hosts);
            }
        }
    }
    hosts.into_iter().collect()
}

fn read_config(path: &Path, folder: &Path, hosts: &mut BTreeSet<String>, depth: u8) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for include in parse_config(&text, hosts) {
        // Patterns are not followed; such hosts can still be typed.
        if depth < 4 {
            read_config(&folder.join(include), folder, hosts, depth + 1);
        }
    }
}

/// Adds the hosts and returns the included files.
fn parse_config(text: &str, hosts: &mut BTreeSet<String>) -> Vec<String> {
    let mut includes = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((key, values)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        let values = values.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        let values = values
            .split_whitespace()
            .map(|v| v.trim_matches('"'))
            .take_while(|v| !v.starts_with('#'));
        if key.eq_ignore_ascii_case("host") {
            let named = values.filter(|v| !v.contains(['*', '?', '!']));
            hosts.extend(named.filter(|v| names::target(v).is_ok()).map(String::from));
        } else if key.eq_ignore_ascii_case("include") {
            includes.extend(values.map(String::from));
        }
    }
    includes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_comes_after_the_options() {
        let arguments = |host: &str| arguments(&Target::new(Via::Windows, host));
        let args = arguments("me@host:2222").unwrap();
        assert!(args.contains(&"-p2222".to_owned()));
        assert_eq!(args[args.len() - 4..], ["-s", "--", "me@host", "sftp"]);
        assert!(arguments("-oProxyCommand=calc").is_err());
    }

    #[test]
    fn keys_and_jumps_are_passed_on() {
        let mut target = Target::new(Via::Windows, "host");
        target.identity = Some("-oProxyCommand=calc".into());
        target.jump = Some("me@a:22,b".into());
        let args = arguments(&target).unwrap();
        assert!(args.windows(2).any(|a| a == ["-i", "-oProxyCommand=calc"]));
        assert!(args.windows(2).any(|a| a == ["-J", "me@a:22,b"]));
        target.jump = Some("a,-oProxyCommand=calc".into());
        assert!(arguments(&target).is_err());
    }

    #[test]
    fn hosts_are_read_from_the_configuration() {
        let text = "# comment\nHost web db  # both\n  HostName 10.0.0.1\nhost=\"box\"\n\
                    Host *.internal !x *\nInclude work\nHost -oBad\n";
        let mut hosts = BTreeSet::new();
        assert_eq!(parse_config(text, &mut hosts), ["work"]);
        assert_eq!(hosts.into_iter().collect::<Vec<_>>(), ["box", "db", "web"]);
    }

    #[test]
    fn failures_are_explained() {
        assert!(explain("me@h: Permission denied (publickey).\r\n").starts_with("로그인"));
        assert_eq!(explain("\r\nodd thing\r\n"), "odd thing");
        assert_eq!(explain(""), "");
    }
}
