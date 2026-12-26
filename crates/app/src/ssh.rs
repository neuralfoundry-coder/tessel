//! Finds the server that a terminal is logged in to, for the SFTP window.

use serde::{Deserialize, Serialize};

/// Which SSH client to run, and so whose keys and settings to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    #[default]
    Windows,
    Wsl,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub via: Via,
    /// `user@host:port`; only the host is needed.
    pub host: String,
    /// Options of `wsl.exe` that choose the distribution and user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wsl: Vec<String>,
    /// Key file of `ssh -i`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// Servers of `ssh -J`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump: Option<String>,
}

impl Target {
    pub fn new(via: Via, host: impl Into<String>) -> Self {
        Self {
            via,
            host: host.into(),
            ..Self::default()
        }
    }
}

/// What the terminal hands to the SFTP window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub target: Target,
    /// Connect right away. Otherwise the user looks at the form first.
    pub connect: bool,
}

struct Word {
    text: String,
    /// Holds something that the shell replaces, so the real value is not known.
    expanded: bool,
}

/// Splits a line into commands. Good enough for finding `ssh`; anything unusual gets marked
/// as `expanded`.
fn commands(line: &str, posix: bool) -> Vec<Vec<Word>> {
    let mut list = vec![Vec::new()];
    let mut word: Option<Word> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        let ends = quote.is_none() && (c.is_whitespace() || ";|&<>".contains(c));
        if ends {
            let commands = list.last_mut().expect("never empty");
            commands.extend(word.take());
            if !c.is_whitespace() || c == '\n' {
                list.push(Vec::new());
            }
            continue;
        }
        let word = word.get_or_insert(Word {
            text: String::new(),
            expanded: false,
        });
        match c {
            _ if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '\\' if posix && quote.is_none() => word.text.extend(chars.next()),
            _ => {
                let special = match quote {
                    Some('\'') => "",
                    Some(_) => "$`\\",
                    None => "$`(){}*?[]",
                };
                word.expanded |= special.contains(c) && (posix || c != '\\');
                word.text.push(c);
            }
        }
    }
    list.last_mut().expect("never empty").extend(word);
    list
}

/// The login that a command line makes, or `None` if it is not one.
///
/// The line may be forged by whatever wrote to the terminal, such as a server. So only options
/// that say where to log in are taken over, and none that could run a program.
///
/// `argv` started the shell, and `cwd` is its folder as Windows sees it.
pub fn login(line: &str, argv: &[String], cwd: Option<&str>) -> Option<Login> {
    let shell = argv.first().map(|p| stem(p)).unwrap_or_default();
    let in_wsl = shell == "wsl";
    let posix = in_wsl || shell == "bash";
    let mut found = commands(line, posix).into_iter().filter_map(|words| {
        let mut words = words.into_iter().skip_while(|w| {
            let name = w.text.split_once('=').map(|(name, _)| name);
            w.text == "exec"
                || name.is_some_and(|n| n.chars().all(|c| c == '_' || c.is_alphanumeric()))
        });
        let program = words.next()?;
        (stem(&program.text) == "ssh" && !program.expanded).then_some((program, words))
    });
    let (program, words) = found.next()?;
    // It cannot be told which one is running.
    if found.next().is_some() {
        return None;
    }
    let windows_client = program.text.to_ascii_lowercase().ends_with(".exe");
    let mut target = Target::default();
    if in_wsl && !windows_client {
        target.via = Via::Wsl;
        target.wsl = wsl_options(argv);
    }

    let mut connect = true;
    let (mut host, mut user, mut port) = (None, None, None);
    let mut words = words.peekable();
    while let Some(word) = words.next() {
        let Some(flags) = word.text.strip_prefix('-').filter(|f| !f.is_empty()) else {
            if host.is_some() {
                // The command to run on the server.
                break;
            }
            if word.expanded {
                return None;
            }
            host = Some(word.text);
            continue;
        };
        let mut flags = flags.chars();
        while let Some(flag) = flags.next() {
            match flag {
                // Questions and tunnels rather than logins.
                'G' | 'V' | 'Q' | 'O' | 'W' => return None,
                'B' | 'b' | 'c' | 'D' | 'E' | 'e' | 'F' | 'I' | 'i' | 'J' | 'L' | 'l' | 'm'
                | 'o' | 'P' | 'p' | 'R' | 'S' | 'w' => {
                    let rest: String = flags.by_ref().collect();
                    let value = match rest.is_empty() {
                        true => words.next()?,
                        false => Word {
                            text: rest,
                            expanded: word.expanded,
                        },
                    };
                    let (name, text) = match flag {
                        'i' => ("identityfile".into(), value.text),
                        'J' => ("proxyjump".into(), value.text),
                        'l' => ("user".into(), value.text),
                        'p' => ("port".into(), value.text),
                        'o' => {
                            let split = |c: char| c == '=' || c.is_whitespace();
                            let (name, text) = value.text.split_once(split)?;
                            let text = text.trim_start_matches(split).to_owned();
                            (name.to_ascii_lowercase(), text)
                        }
                        'B' | 'b' | 'F' | 'I' => (String::new(), String::new()),
                        // Forwarding, ciphers, and logs do not matter here.
                        _ => continue,
                    };
                    let slot = match name.as_str() {
                        "identityfile" => &mut target.identity,
                        "proxyjump" => &mut target.jump,
                        "user" => &mut user,
                        "port" => &mut port,
                        // Without these the connection is the same or more careful.
                        "serveraliveinterval"
                        | "serveralivecountmax"
                        | "connecttimeout"
                        | "requesttty"
                        | "loglevel"
                        | "sendenv"
                        | "setenv"
                        | "forwardagent"
                        | "forwardx11"
                        | "stricthostkeychecking"
                        | "userknownhostsfile"
                        | "tcpkeepalive"
                        | "compression" => continue,
                        _ => {
                            connect = false;
                            continue;
                        }
                    };
                    if value.expanded {
                        connect = false;
                    } else if slot.is_none() {
                        // SSH uses the first value too.
                        *slot = Some(text);
                    }
                }
                _ => {}
            }
        }
    }

    let host = host?;
    let host = host.strip_prefix("ssh://").unwrap_or(&host);
    let host = host.trim_end_matches('/');
    let (named, address) = match host.rsplit_once('@') {
        Some((user, address)) => (Some(user.to_owned()), address),
        None => (None, host),
    };
    let mut address = address.to_owned();
    if let Some(port) = port {
        if address.contains(':') && !address.starts_with('[') {
            address = format!("[{address}]");
        }
        address = format!("{address}:{port}");
    }
    target.host = match named.or(user) {
        Some(user) => format!("{user}@{address}"),
        None => address,
    };
    if let Some(identity) = target.identity.take() {
        target.identity = match target.via {
            Via::Windows => windows_file(&identity, cwd),
            Via::Wsl => linux_file(&identity, cwd),
        };
        connect &= target.identity.is_some();
    }
    Some(Login { target, connect })
}

/// `ssh` for `C:\Windows\System32\OpenSSH\ssh.exe`.
fn stem(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

fn wsl_options(argv: &[String]) -> Vec<String> {
    let chooses = |a: &str| ["-d", "--distribution", "-u", "--user"].contains(&a);
    let pairs = argv.windows(2).filter(|pair| chooses(&pair[0]));
    pairs.flatten().cloned().collect()
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// The full path of a key. Network paths are refused: opening one sends the Windows
/// account's credentials there.
fn windows_file(file: &str, cwd: Option<&str>) -> Option<String> {
    if has_drive(file) || file.starts_with("~/") || file.starts_with("~\\") {
        return Some(file.to_owned());
    }
    let cwd = cwd.filter(|cwd| has_drive(cwd))?;
    let relative = !file.starts_with(['/', '\\', '~']) && !file.contains(':');
    relative.then(|| format!("{}\\{file}", cwd.trim_end_matches(['/', '\\'])))
}

fn linux_file(file: &str, cwd: Option<&str>) -> Option<String> {
    if file.starts_with('/') || file.starts_with("~/") {
        return Some(file.to_owned());
    }
    let cwd = cwd?.replace('\\', "/");
    let folder = if has_drive(&cwd) {
        format!("/mnt/{}{}", cwd[..1].to_ascii_lowercase(), &cwd[2..])
    } else {
        let share = ["//wsl.localhost/", "//wsl$/"];
        let path = share.iter().find_map(|s| cwd.strip_prefix(s))?;
        // After the name of the distribution.
        path.find('/').map_or("", |at| &path[at..]).to_owned()
    };
    Some(format!("{}/{file}", folder.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str, argv: &[&str], cwd: &str) -> Option<Login> {
        let argv: Vec<_> = argv.iter().map(|a| a.to_string()).collect();
        login(line, &argv, Some(cwd))
    }

    fn wsl(line: &str) -> Option<Login> {
        let argv = [r"C:\Windows\System32\wsl.exe", "-d", "Ubuntu"];
        run(line, &argv, r"\\wsl.localhost\Ubuntu\home\me")
    }

    fn windows(line: &str) -> Option<Login> {
        run(line, &["powershell.exe"], r"C:\work")
    }

    #[test]
    fn logins_are_recognized() {
        for (line, host) in [
            ("ssh web", "web"),
            ("  ssh me@web  ", "me@web"),
            ("ssh -p 2222 me@web", "me@web:2222"),
            ("ssh -p2222 -l me web", "me@web:2222"),
            ("ssh me@web -p 22 -v", "me@web:22"),
            ("ssh -vvAt web tmux attach -d", "web"),
            ("ssh -L 80:localhost:80 -N web", "web"),
            ("ssh -o Port=22 -oUser=me web", "me@web:22"),
            ("ssh -p 22 fe80::1", "[fe80::1]:22"),
            ("ssh ssh://me@web:2222/", "me@web:2222"),
            ("TERM=xterm exec /usr/bin/ssh 'web'", "web"),
            ("cd x && ssh web", "web"),
            ("ssh web | tee log", "web"),
        ] {
            let login = wsl(line).expect(line);
            assert_eq!(login.target.host, host, "{line}");
            assert!(login.connect, "{line}");
        }
    }

    #[test]
    fn other_commands_are_not_logins() {
        for line in [
            "",
            "ls",
            "ssh",
            "ssh -V",
            "ssh -G web",
            "ssh -p",
            "ssh $HOST",
            "ssh-add x",
            "echo ssh web",
            "ssh a; ssh b",
            "ssh -W a:1 web",
            "scp a web:",
        ] {
            assert_eq!(wsl(line), None, "{line}");
        }
    }

    #[test]
    fn the_same_client_is_used() {
        let target = wsl("ssh web").unwrap().target;
        assert_eq!(
            (target.via, target.wsl),
            (Via::Wsl, vec!["-d".into(), "Ubuntu".into()])
        );
        let target = wsl("ssh.exe web").unwrap().target;
        assert_eq!((target.via, target.wsl), (Via::Windows, vec![]));
        assert_eq!(windows("ssh web").unwrap().target.via, Via::Windows);
    }

    #[test]
    fn keys_get_full_paths() {
        let key = |login: Option<Login>| login.unwrap().target.identity.unwrap();
        assert_eq!(key(wsl("ssh -i ~/.ssh/k web")), "~/.ssh/k");
        assert_eq!(key(wsl(r"ssh -i my\ key web")), "/home/me/my key");
        assert_eq!(
            key(run("ssh -i k web", &["wsl.exe"], r"D:\a\b")),
            "/mnt/d/a/b/k"
        );
        assert_eq!(key(windows(r"ssh -i keys\k web")), r"C:\work\keys\k");
        assert_eq!(
            key(windows(r#"ssh -i "C:\my keys\k" web"#)),
            r"C:\my keys\k"
        );
        assert_eq!(wsl("ssh -J a,b web").unwrap().target.jump.unwrap(), "a,b");
    }

    #[test]
    fn doubtful_options_wait_for_the_user() {
        for line in [
            "ssh -oProxyCommand=calc web",
            "ssh -F other web",
            "ssh -i $KEY web",
            "ssh -p $PORT web",
        ] {
            let login = wsl(line).expect(line);
            assert!(!login.connect, "{line}");
            assert_eq!(login.target.host, "web");
            assert_eq!(login.target.identity, None);
        }
        for key in [r"\\server\share\k", "//server/share/k"] {
            let login = windows(&format!("ssh -i {key} web")).unwrap();
            assert!(!login.connect && login.target.identity.is_none());
        }
    }

    #[test]
    fn older_lists_of_servers_are_read() {
        let target: Target = serde_json::from_str(r#"{"via":"wsl","host":"web"}"#).unwrap();
        assert_eq!(target, Target::new(Via::Wsl, "web"));
    }
}
