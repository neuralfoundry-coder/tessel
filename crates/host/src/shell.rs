//! Shell detection and inline injection of the scripts in `shell/`.

use std::path::Path;

const POWERSHELL: &str = include_str!("../../../shell/tessel.ps1");
const BASH: &str = include_str!("../../../shell/tessel.bash");
const CMD_PROMPT: &str = include_str!("../../../shell/cmd-prompt.txt");

/// Carries the script text. The scripts remove it again.
const SCRIPT_VAR: &str = "TESSEL_SHELL_INTEGRATION";

/// What to add to a launch.
#[derive(Debug, Default, PartialEq)]
pub struct Injection {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Returns nothing for unknown shells and for launches that run a given command
/// instead of an interactive session. `env` looks up the launch environment.
pub fn integrate(argv: &[String], env: impl Fn(&str) -> Option<String>) -> Injection {
    let Some((program, args)) = argv.split_first() else {
        return Injection::default();
    };
    let stem = Path::new(program)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let set = |name: &str, value: String| (name.to_string(), value);
    match stem.as_str() {
        "powershell" | "pwsh" if powershell_is_interactive(args) => Injection {
            args: [
                "-NoExit",
                "-Command",
                "Invoke-Expression $env:TESSEL_SHELL_INTEGRATION",
            ]
            .map(String::from)
            .into(),
            env: vec![set(SCRIPT_VAR, strip_comments(POWERSHELL))],
        },
        "cmd"
            if !args
                .iter()
                .any(|a| a.to_ascii_lowercase().starts_with("/c")) =>
        {
            let prompt = env("PROMPT").unwrap_or_else(|| "$P$G".into());
            Injection {
                args: vec![],
                env: vec![set(
                    "PROMPT",
                    CMD_PROMPT.trim_end().replace("{PROMPT}", &prompt),
                )],
            }
        }
        "bash"
            if options_only(
                args,
                &["-l", "-i", "--login", "--noprofile", "--norc"],
                &["--rcfile", "--init-file"],
            ) =>
        {
            Injection {
                args: vec![],
                env: bash_env(),
            }
        }
        "wsl"
            if options_only(
                args,
                &["~"],
                &[
                    "-d",
                    "--distribution",
                    "--distribution-id",
                    "-u",
                    "--user",
                    "--cd",
                    "--shell-type",
                ],
            ) =>
        {
            let mut vars = bash_env();
            let mut names = env("WSLENV")
                .filter(|v| !v.is_empty())
                .map_or(String::new(), |v| v + ":");
            names += &format!("{SCRIPT_VAR}/u:PROMPT_COMMAND/u:TERM_PROGRAM/u:COLORTERM/u");
            vars.push(set("WSLENV", names));
            Injection {
                args: vec![],
                env: vars,
            }
        }
        _ => Injection::default(),
    }
}

fn is_wsl(argv: &[String]) -> bool {
    argv.first().is_some_and(|program| {
        let stem = Path::new(program).file_stem();
        stem.is_some_and(|s| s.eq_ignore_ascii_case("wsl"))
    })
}

/// WSL hides Windows variables from Linux unless `WSLENV` names them. Returns its new
/// value, or `None` if this is not WSL.
pub fn wsl_export<'a>(
    argv: &[String],
    names: impl Iterator<Item = &'a str>,
    current: Option<String>,
) -> Option<String> {
    if !is_wsl(argv) {
        return None;
    }
    let mut list: Vec<String> = current
        .iter()
        .flat_map(|v| v.split(':'))
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect();
    for name in names.filter(|n| *n != "WSLENV") {
        let listed = |entry: &String| entry.split('/').next() == Some(name);
        if !list.iter().any(listed) {
            list.push(format!("{name}/u"));
        }
    }
    Some(list.join(":"))
}

/// Starts WSL in the Linux home directory rather than in the Windows one, unless the
/// launch says where to start.
pub fn wsl_home(argv: &[String]) -> Vec<String> {
    // Anything beyond the choice of distribution and user may be a command line.
    let options = ["-d", "--distribution", "--distribution-id", "-u", "--user"];
    if is_wsl(argv) && options_only(&argv[1..], &[], &options) {
        vec!["--cd".into(), "~".into()]
    } else {
        Vec::new()
    }
}

fn bash_env() -> Vec<(String, String)> {
    vec![
        (SCRIPT_VAR.into(), strip_comments(BASH)),
        ("PROMPT_COMMAND".into(), format!("eval \"${SCRIPT_VAR}\"")),
    ]
}

/// True when `args` holds only known flags, and known options with a value.
fn options_only(args: &[String], flags: &[&str], with_value: &[&str]) -> bool {
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let known = flags.contains(&arg) || (with_value.contains(&arg) && args.next().is_some());
        if !known {
            return false;
        }
    }
    true
}

/// PowerShell accepts any prefix of a parameter name, and treats an unknown word as
/// a command or file to run.
fn powershell_is_interactive(args: &[String]) -> bool {
    const FLAGS: [&str; 7] = [
        "nologo",
        "noprofile",
        "noexit",
        "sta",
        "mta",
        "login",
        "interactive",
    ];
    const WITH_VALUE: [&str; 5] = [
        "executionpolicy",
        "workingdirectory",
        "windowstyle",
        "configurationname",
        "settingsfile",
    ];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(name) = arg.strip_prefix(['-', '/']) else {
            return false;
        };
        let name = name.trim_start_matches('-').to_ascii_lowercase();
        let is = |full: &&str| name.len() >= 3 && full.starts_with(&name);
        if FLAGS.iter().any(is) || name == "l" || name == "i" {
            continue;
        }
        let takes_value =
            WITH_VALUE.iter().any(is) || ["ex", "ep", "wd", "w"].contains(&name.as_str());
        if !takes_value || args.next().is_none() {
            return false;
        }
    }
    true
}

/// Environment values are limited to 32767 characters, so comments stay home.
fn strip_comments(script: &str) -> String {
    script
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
        .map(|l| format!("{l}\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inject(argv: &[&str]) -> Injection {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        integrate(&argv, |_| None)
    }

    #[test]
    fn interactive_shells_are_integrated() {
        for argv in [
            &["powershell.exe"][..],
            &[
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                "-NoLogo",
                "-ep",
                "Bypass",
            ],
            &["PWSH", "-nop", "-WorkingDirectory", r"C:\"],
            &["cmd.exe", "/k", "ver"],
            &["bash.exe", "--login", "-i"],
            &["wsl.exe", "-d", "Ubuntu", "--cd", "~"],
        ] {
            assert_ne!(inject(argv), Injection::default(), "{argv:?}");
        }
    }

    #[test]
    fn commands_and_unknown_programs_are_left_alone() {
        for argv in [
            &["powershell.exe", "-Command", "dir"][..],
            &["powershell.exe", "-c", "dir"],
            &["pwsh", "script.ps1"],
            &["pwsh", "-File", "x.ps1"],
            &["powershell", "-enc", "AAAA"],
            &["cmd.exe", "/C", "dir"],
            &["bash", "-c", "ls"],
            &["wsl.exe", "--list"],
            &["wsl.exe", "-e", "zsh"],
            &["vim.exe"],
            &[],
        ] {
            assert_eq!(inject(argv), Injection::default(), "{argv:?}");
        }
    }

    #[test]
    fn wsl_gets_the_variables() {
        let argv = ["wsl.exe".to_string()];
        let export = |current: Option<&str>| {
            wsl_export(&argv, ["A", "B"].into_iter(), current.map(String::from))
        };
        assert_eq!(export(None).unwrap(), "A/u:B/u");
        assert_eq!(export(Some("X/p:B/w")).unwrap(), "X/p:B/w:A/u");
        assert_eq!(wsl_export(&["bash".into()], ["A"].into_iter(), None), None);
    }

    #[test]
    fn wsl_starts_at_the_linux_home() {
        let home = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            wsl_home(&argv).len() == 2
        };
        assert!(home(&[r"C:\Windows\System32\wsl.exe", "-d", "Ubuntu"]));
        assert!(home(&["wsl"]));
        assert!(!home(&["wsl", "--cd", "/tmp"]));
        assert!(!home(&["wsl", "~"]));
        assert!(!home(&["wsl", "-e", "ls"]));
        assert!(!home(&["bash.exe", "-l"]));
        assert!(!home(&[]));
    }

    #[test]
    fn existing_settings_are_kept() {
        let argv = |s: &str| vec![s.to_string()];
        let cmd = integrate(&argv("cmd"), |n| (n == "PROMPT").then(|| "[$T] ".into()));
        assert!(cmd.env[0].1.contains("A$e\\[$T] $e]133;B"));
        let wsl = integrate(&argv("wsl"), |n| (n == "WSLENV").then(|| "FOO/p".into()));
        assert!(
            wsl.env
                .iter()
                .any(|(k, v)| k == "WSLENV" && v.starts_with("FOO/p:TESSEL"))
        );
    }

    #[test]
    fn scripts_fit_in_an_environment_variable() {
        for script in [POWERSHELL, BASH] {
            assert!(strip_comments(script).len() < 16_000);
        }
    }
}
