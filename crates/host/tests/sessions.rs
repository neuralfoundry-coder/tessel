//! Real shells in real ConPTYs, driven over the pipe.

mod common;

use common::*;
use protocol::{ClientMsg, HostMsg, SpawnSpec};
use std::time::{Duration, Instant};
use term_core::BlockStatus::Finished;

/// `Restricted` is the Windows default and forbids running any script file.
const POWERSHELL: &[&str] = &[
    "powershell.exe",
    "-NoLogo",
    "-NoProfile",
    "-ExecutionPolicy",
    "Restricted",
];

/// The numbers of all rows that read `line <n>`.
fn numbered(text: &str) -> Vec<u32> {
    text.lines()
        .filter_map(|l| l.trim_end().strip_prefix("line ")?.parse().ok())
        .collect()
}

#[test]
fn reconnecting_finds_the_same_shell_and_all_output() {
    let host = Host::start();
    let mut ui = host.connect();
    let info = ui.create(spec(POWERSHELL));
    let id = info.id;
    ui.attach(id);
    ui.wait_prompt(id);
    ui.type_line(
        id,
        "1..3000 | % { \"line $_\"; if ($_ % 100 -eq 0) { Start-Sleep -m 20 } }; \"pid=$PID.\"",
    );
    // Leave mid-stream, twice, without a word.
    for after in [200, 1200] {
        ui.wait_pane(id, "some output", |p| {
            (numbered(&text(p)).len() > after).then_some(())
        });
        drop(ui.stream.clone());
        ui.stream.shutdown();
        ui = host.connect();
        ui.attach(id);
    }
    let shell = format!("pid={}.", info.pid.unwrap());
    let all = ui.wait_pane(id, "the end", |p| {
        Some(text(p)).filter(|t| t.contains(&shell))
    });
    assert_eq!(numbered(&all), (1..=3000).collect::<Vec<_>>());

    let listed = ui.list();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].pid, listed[0].alive), (info.pid, true));
}

#[test]
fn powershell_reports_marks_and_keeps_its_variables() {
    let host = Host::start();
    let mut ui = host.connect();
    let mut spec = spec(POWERSHELL);
    spec.cwd = Some(r"C:\Windows".into());
    let id = ui.create(spec).id;
    ui.attach(id);
    ui.wait_prompt(id);

    let ok = ui.run(id, "'a;b\\c 한글'");
    assert_eq!(ok.status, Finished(Some(0)));
    assert_eq!(ok.command.as_deref(), Some("'a;b\\c 한글'"));
    assert_eq!(ok.cwd.as_deref(), Some(r"C:\Windows"));

    assert_eq!(ui.run(id, "cmd /c exit 3").status, Finished(Some(3)));
    assert_eq!(
        ui.run(id, "cmd /c exit 3").status,
        Finished(Some(3)),
        "same code again"
    );
    assert_eq!(
        ui.run(id, "\"code=$LASTEXITCODE\"").status,
        Finished(Some(0))
    );
    assert_eq!(
        ui.run(id, "Get-Item C:\\nope").status,
        Finished(Some(1)),
        "stale $LASTEXITCODE"
    );
    ui.run(id, "\"status=$?\"");
    ui.run(id, "\"code2=$LASTEXITCODE\"");
    ui.run(id, "\"var=[$env:TESSEL_SHELL_INTEGRATION] rl=$((Get-Module PSReadLine).Name) $(Get-ExecutionPolicy)\"");
    assert_eq!(ui.run(id, "cd C:\\Users").status, Finished(Some(0)));
    assert_eq!(ui.run(id, "1").cwd.as_deref(), Some(r"C:\Users"));

    let pane = ui.panes.get_mut(&id).unwrap();
    let raw = String::from_utf8_lossy(&pane.raw).into_owned();
    for mark in [
        "\x1b]133;A",
        "\x1b]133;B",
        "\x1b]133;C",
        "\x1b]133;D;3",
        "\x1b]633;E;",
        "\x1b]9;9;",
    ] {
        assert!(raw.contains(mark), "{mark:?} is missing");
    }
    let screen = text(pane);
    for want in [
        "code=3",
        "status=False",
        "code2=3",
        "var=[] rl=PSReadLine Restricted",
        r"PS C:\Users>",
    ] {
        assert!(
            screen.lines().any(|l| l.trim_end().starts_with(want)),
            "{want} not in:\n{screen}"
        );
    }
    assert_eq!(ui.list()[0].cwd.as_deref(), Some(r"C:\Users"));
}

/// A profile cannot be edited here, so this runs the script the way the host does, but
/// after a hostile stand-in for one.
#[test]
fn powershell_keeps_the_users_prompt() {
    let host = Host::start();
    let mut ui = host.connect();
    let script = include_str!("../../../shell/tessel.ps1");
    let mut spec = spec(&[
        "powershell.exe",
        "-NoLogo",
        "-NoProfile",
        "-NoExit",
        "-Command",
        "Set-StrictMode -Version Latest; \
         function prompt { $q = $?; Write-Host -NoNewline '<mine '; \"$q> \" }; \
         Invoke-Expression $env:TESSEL_SHELL_INTEGRATION",
    ]);
    spec.env
        .push(("TESSEL_SHELL_INTEGRATION".into(), script.into()));
    let id = ui.create(spec).id;
    ui.attach(id);
    assert_eq!(ui.run(id, "'fine'").status, Finished(Some(0)));
    assert_eq!(ui.run(id, "cmd /c exit 5").status, Finished(Some(5)));
    ui.run(id, "'after'");
    // The prompt text follows its mark.
    let screen = ui.wait_pane(id, "the last prompt", |p| {
        Some(text(p)).filter(|t| t.matches("<mine").count() == 4 && t.trim_end().ends_with('>'))
    });
    let prompts: Vec<_> = screen.lines().filter(|l| l.starts_with("<mine")).collect();
    assert_eq!(
        prompts,
        [
            "<mine True> 'fine'",
            "<mine True> cmd /c exit 5",
            "<mine False> 'after'",
            "<mine True>"
        ],
        "{screen}"
    );
}

#[test]
fn cmd_reports_prompts_and_its_directory() {
    let host = Host::start();
    let mut ui = host.connect();
    let mut spec = spec(&["cmd.exe"]);
    spec.cwd = Some(r"C:\Windows".into());
    let id = ui.create(spec).id;
    ui.attach(id);
    ui.wait_prompt(id);
    ui.type_line(id, "cd \\Users");
    ui.wait_pane(id, "the prompt", |p| {
        text(p).contains(r"C:\Users>").then_some(())
    });
    assert_eq!(ui.list()[0].cwd.as_deref(), Some(r"C:\Users"));
}

#[test]
fn git_bash_reports_marks() {
    const BASH: &str = r"C:\Program Files\Git\bin\bash.exe";
    if !std::path::Path::new(BASH).exists() {
        eprintln!("skipped: Git Bash is not installed");
        return;
    }
    let host = Host::start();
    let mut ui = host.connect();
    let mut spec = spec(&[BASH, "--login", "-i"]);
    spec.cwd = Some(r"C:\Windows".into());
    let id = ui.create(spec).id;
    ui.attach(id);
    let block = ui.run(id, "echo 'a;b\\c'");
    assert_eq!(block.status, Finished(Some(0)));
    assert_eq!(block.command.as_deref(), Some("echo 'a;b\\c'"));
    assert_eq!(block.cwd.as_deref(), Some(r"C:\Windows"));
    assert_eq!(ui.run(id, "(exit 7)").status, Finished(Some(7)));
    ui.run(id, "echo code=$?");
    ui.run(id, "echo \"left=[$TESSEL_SHELL_INTEGRATION]\"");
    let screen = text(ui.panes.get_mut(&id).unwrap());
    assert!(screen.lines().any(|l| l == "code=7"), "{screen}");
    assert!(screen.contains(":/c/Windows$ (exit 7)"), "{screen}");
    assert!(screen.lines().any(|l| l == "left=[]"), "{screen}");

    // The macOS commands. The UI, not the host, stores what pbcopy sends.
    assert_eq!(
        ui.run(id, "printf '한글\\n' | pbcopy").status,
        Finished(Some(0))
    );
    let raw = String::from_utf8_lossy(&ui.panes[&id].raw).into_owned();
    assert!(raw.contains("\x1b]52;c;7ZWc6riACg=="), "{raw}");
    assert_eq!(ui.run(id, "open /nope").status, Finished(Some(1)));
    assert_eq!(ui.run(id, "open").status, Finished(Some(2)));
    assert_eq!(ui.run(id, "type -t pbpaste").status, Finished(Some(0)));
}

#[test]
fn resizes_stay_in_step_with_output() {
    let host = Host::start();
    let mut ui = host.connect();
    let id = ui.create(spec(POWERSHELL)).id;
    ui.attach(id);
    ui.wait_prompt(id);
    ui.type_line(id, "1..600 | % { \"line $_ \" + 'x' * ($_ % 150); if ($_ % 20 -eq 0) { sleep -m 10 } }; 'all' + 'done'");
    let sizes: Vec<(u16, u16)> = (0..12).map(|i| (60 + 7 * i, 20 + i)).collect();
    for &(cols, rows) in &sizes {
        ui.send(ClientMsg::Resize { id, cols, rows });
        std::thread::sleep(Duration::from_millis(30));
    }
    // The current size again must not produce an event.
    let (cols, rows) = *sizes.last().unwrap();
    ui.send(ClientMsg::Resize { id, cols, rows });
    ui.wait_pane(id, "the end", |p| text(p).contains("alldone").then_some(()));
    ui.wait_prompt(id);
    ui.wait_pane(id, "all resizes", |p| (p.resizes == sizes).then_some(()));
    std::thread::sleep(Duration::from_millis(500));

    // A second UI sees the host's terminal; the first built its own from the stream.
    let mut other = host.connect();
    other.attach(id);
    let seq = other.panes[&id].seq;
    ui.wait_pane(id, "the same point", |p| (p.seq >= seq).then_some(()));
    let (a, b) = (
        ui.panes.get_mut(&id).unwrap(),
        other.panes.get_mut(&id).unwrap(),
    );
    assert_eq!(a.seq, b.seq);
    assert_eq!(text(a), text(b));
    assert_eq!(a.term.frame(), b.term.frame());
    let info = &ui.list()[0];
    assert_eq!((info.spec.cols, info.spec.rows), (cols, rows));
}

#[test]
fn close_kills_console_children_and_the_idle_host_leaves() {
    let mut host = Host::start();
    let mut ui = host.connect();
    let info = ui.create(spec(POWERSHELL));
    let id = info.id;
    ui.attach(id);
    ui.wait_prompt(id);
    ui.type_line(
        id,
        "$c = Start-Process ping '-n 300 127.0.0.1' -WindowStyle Hidden -PassThru; \"child=$($c.Id).\"",
    );
    let child = ui.wait_pane(id, "the child", |p| {
        let t = text(p);
        t.lines().find_map(|l| {
            l.strip_prefix("child=")?
                .trim_end()
                .strip_suffix('.')?
                .parse()
                .ok()
        })
    });
    let (shell, child) = (watch(info.pid.unwrap()), watch(child));
    assert!(shell.running() && child.running());
    ui.send(ClientMsg::Close { id });
    wait_for("the shell to die", || (!shell.running()).then_some(()));
    wait_for("its child to die", || (!child.running()).then_some(()));
    ui.wait_pane(id, "Exited", |p| p.exited);
    assert!(ui.list().is_empty());
    ui.send(ClientMsg::Close { id });
    ui.wait_msg("an error", |m| {
        matches!(m, HostMsg::Error { id: Some(i), .. } if *i == id).then_some(())
    });
    ui.stream.shutdown();
    drop(ui);
    host.wait_exit();
}

/// The host is itself a GUI-subsystem program with console children, so a second one
/// started from the shell stands in for an editor with its terminals and servers.
#[test]
fn close_spares_gui_programs_and_their_descendants() {
    for close_all in [false, true] {
        let host = Host::start();
        let mut ui = host.connect();
        let info = ui.create(spec(POWERSHELL));
        let id = info.id;
        ui.attach(id);
        ui.wait_prompt(id);
        let pipe = format!("{}-gui", host.pipe);
        let dir = host.dir.with_extension("gui");
        ui.run(
            id,
            &format!(
                "$env:TESSEL_PIPE = '{pipe}'; $env:TESSEL_STATE_DIR = '{}'",
                dir.display()
            ),
        );
        ui.run(
            id,
            &format!(
                "$g = Start-Process '{}' -PassThru",
                env!("CARGO_BIN_EXE_tessel-host")
            ),
        );
        ui.run(
            id,
            "$c = Start-Process ping '-n 300 127.0.0.1' -WindowStyle Hidden -PassThru",
        );
        ui.type_line(id, "\"ids=$($g.Id),$($c.Id).\"");
        let (gui_pid, console_pid) = ui.wait_pane(id, "the ids", |p| {
            let t = text(p);
            let ids = t
                .lines()
                .find_map(|l| l.strip_prefix("ids=")?.trim_end().strip_suffix('.'))?;
            let (gui, console) = ids.split_once(',')?;
            Some((gui.parse().ok()?, console.parse().ok()?))
        });
        let _cleanup = KillOnDrop(gui_pid, dir);
        let mut inner = connect(&pipe);
        let grandchild = watch(inner.create(spec(&["cmd.exe"])).pid.unwrap());
        let (shell, gui, console) = (watch(info.pid.unwrap()), watch(gui_pid), watch(console_pid));

        ui.send(if close_all {
            ClientMsg::CloseAll
        } else {
            ClientMsg::Close { id }
        });
        wait_for("the shell to die", || (!shell.running()).then_some(()));
        wait_for("the console child to die", || {
            (!console.running()).then_some(())
        });
        ui.wait_pane(id, "Exited", |p| p.exited);
        std::thread::sleep(Duration::from_millis(500));
        assert!(gui.running(), "the GUI program was killed");
        assert!(
            grandchild.running(),
            "the GUI program's console child was killed"
        );
        assert!(inner.list()[0].alive);
    }
}

/// The console and the terminal each reflow on their own, and must agree afterwards:
/// a prompt drawn in the wrong row would overwrite output or shift the marks.
#[test]
fn marks_stay_with_their_text_across_resizes() {
    if !bundled() {
        // The console in Windows 11 26100 loses track of the cursor row when wrapped lines
        // reflow, whatever flags it is given. The bundled one asks the terminal.
        eprintln!("skipped: known limitation of the inbox console");
        return;
    }
    let host = Host::start();
    let mut ui = host.connect();
    let id = ui.create(spec(POWERSHELL)).id;
    ui.attach(id);
    let mut expected = Vec::new();
    for (i, (cols, rows)) in [(100, 30), (57, 30), (131, 18), (80, 40)]
        .into_iter()
        .enumerate()
    {
        ui.send(ClientMsg::Resize { id, cols, rows });
        std::thread::sleep(Duration::from_millis(700));
        let block = ui.run(id, &format!("1..8 | % {{ \"r{i} n$_ \" + 'w' * 90 }}"));
        let output: Vec<_> = (1..=8)
            .map(|n| format!("r{i} n{n} {}", "w".repeat(90)))
            .collect();
        expected.push((block.id, output));
    }
    std::thread::sleep(Duration::from_millis(300));
    ui.list();
    let pane = ui.panes.get_mut(&id).unwrap();
    for (block, output) in &expected {
        let got = pane.term.block_output(*block).unwrap().replace('\r', "");
        assert_eq!(
            got.trim_end().lines().collect::<Vec<_>>(),
            *output,
            "block {block}"
        );
        assert!(pane.term.scroll_to_block(*block));
        let frame = pane.term.frame();
        let row = frame
            .marks
            .iter()
            .position(|m| m.is_some_and(|m| m.block == *block))
            .unwrap();
        let cols = usize::from(frame.size.cols);
        let line: String = frame.cells[row * cols..][..cols]
            .iter()
            .map(|c| c.ch)
            .collect();
        assert!(
            line.starts_with("PS "),
            "block {block} is marked at {line:?}"
        );
    }
    let all = text(pane);
    assert_eq!(all.matches(" n8 w").count(), 4, "{all}");
}

#[test]
fn the_expected_console_is_in_use() {
    let host = Host::start();
    let mut ui = host.connect();
    ui.create(spec(&["cmd.exe"]));
    let log = std::fs::read_to_string(host.dir.join("host.log")).unwrap();
    let want = if bundled() {
        "bundled ConPTY"
    } else {
        "inbox ConPTY"
    };
    assert!(log.contains(want), "{log}");
    let script = format!(
        "(Get-CimInstance Win32_Process -Filter 'ParentProcessId={}').ExecutablePath",
        host.process.id()
    );
    let children = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    let children = String::from_utf8_lossy(&children.stdout).to_lowercase();
    assert_eq!(
        children.contains(r"bundled\openconsole.exe"),
        bundled(),
        "{children}"
    );
}

/// Ends the stand-in GUI process, and with it the shell it owns.
struct KillOnDrop(u32, std::path::PathBuf);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &self.0.to_string()])
            .output();
        for _ in 0..50 {
            if std::fs::remove_dir_all(&self.1).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn exit_codes_and_bad_programs() {
    let host = Host::start();
    let mut ui = host.connect();
    let id = ui.create(spec(&["cmd.exe", "/c", "echo bye& exit 42"])).id;
    ui.attach(id);
    assert_eq!(ui.wait_pane(id, "exit", |p| p.exited), Some(42));
    // The output is still there for a late client, followed by the exit.
    let mut late = host.connect();
    late.attach(id);
    assert_eq!(late.wait_pane(id, "exit", |p| p.exited), Some(42));
    assert!(text(late.panes.get_mut(&id).unwrap()).contains("bye"));
    assert!(!late.list()[0].alive);

    ui.send(ClientMsg::Create {
        req: 5,
        spec: spec(&["no-such-program-here.exe"]),
    });
    ui.wait_msg("an error", |m| {
        matches!(m, HostMsg::Error { req: Some(5), .. }).then_some(())
    });
}

#[test]
fn a_crash_leaves_sessions_that_can_be_restored() {
    let mut host = Host::start();
    let mut ui = host.connect();
    let old = ui.create(spec(POWERSHELL)).id;
    ui.attach(old);
    ui.run(old, "1..60 | % { \"line $_\" }");
    // Leave a full-screen program with modes set, the worst state to continue from.
    ui.run(old, "[char]27 + '[?1000h' + [char]27 + '[31m'");
    ui.send(ClientMsg::SetLayout {
        json: "{\"탭\":1}".into(),
    });
    std::thread::sleep(Duration::from_millis(2500));
    drop(ui);

    host.crash_and_restart();
    let mut ui = host.connect();
    ui.send(ClientMsg::GetLayout);
    let layout = ui.wait_msg("Layout", |m| match m {
        HostMsg::Layout { json } => Some(json.clone()),
        _ => None,
    });
    assert_eq!(layout.as_deref(), Some("{\"탭\":1}"));
    let listed = ui.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].id, listed[0].alive, listed[0].pid),
        (old, false, None)
    );

    // A dead session can be viewed, and continued in a smaller window.
    ui.attach(old);
    assert_eq!(ui.wait_pane(old, "exit", |p| p.exited), None);
    let restored = SpawnSpec {
        restore_from: Some(old),
        cols: 70,
        rows: 20,
        scrollback: 10,
        ..spec(POWERSHELL)
    };
    let info = ui.create(restored);
    assert!(info.id > old);
    assert_eq!(info.spec.scrollback, SCROLLBACK);
    ui.attach(info.id);
    assert_eq!(
        ui.run(info.id, "'new ' + 'shell'").status,
        Finished(Some(0))
    );
    let pane = ui.panes.get_mut(&info.id).unwrap();
    let all = text(pane);
    assert_eq!(numbered(&all), (1..=60).collect::<Vec<_>>(), "{all}");
    let at = |s: &str| all.find(s).unwrap_or_else(|| panic!("no {s} in:\n{all}"));
    assert!(at("line 60") < at("new shell"));
    assert!(!pane.term.modes().mouse_click);

    // Opting out removes what was written.
    let files = || {
        std::fs::read_dir(host.dir.join("sessions"))
            .unwrap()
            .count()
    };
    wait_for("a save", || (files() == 2).then_some(()));
    ui.send(ClientMsg::SetPersistOutput { enabled: false });
    wait_for("the deletion", || (files() == 0).then_some(()));
    ui.run(info.id, "'more'");
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(files(), 0);
}

#[test]
fn windows_shutdown_saves_and_then_leaves_the_disk_alone() {
    let host = Host::start();
    let mut ui = host.connect();
    let id = ui.create(spec(&["cmd.exe"])).id;
    ui.attach(id);
    ui.wait_prompt(id);
    end_session_message(host.process.id());
    let file = host.dir.join("sessions").join(format!("{id}.snapshot"));
    assert!(file.exists());
    // What dies during the shutdown must still be there after it.
    ui.send(ClientMsg::CloseAll);
    ui.wait_pane(id, "Exited", |p| p.exited);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(file.exists());
    let state = std::fs::read_to_string(host.dir.join("state.json")).unwrap();
    assert!(state.contains("cmd.exe"), "{state}");
}

/// Sends the host's hidden window what Windows sends at logoff.
fn end_session_message(pid: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let class: Vec<u16> = "TesselHost\0".encode_utf16().collect();
    let window = wait_for("the hidden window", || {
        let mut window = std::ptr::null_mut();
        // SAFETY: `class` is NUL-terminated and `owner` is a valid out pointer.
        unsafe {
            loop {
                window = FindWindowExW(
                    std::ptr::null_mut(),
                    window,
                    class.as_ptr(),
                    std::ptr::null(),
                );
                if window.is_null() {
                    return None;
                }
                let mut owner = 0;
                GetWindowThreadProcessId(window, &mut owner);
                if owner == pid {
                    return Some(window as usize);
                }
            }
        }
    });
    // SAFETY: the message carries no pointers.
    unsafe { SendMessageW(window as _, WM_ENDSESSION, 1, 0) };
}

#[test]
fn a_client_that_stops_reading_does_not_stop_the_shell() {
    let host = Host::start();
    let mut ui = host.connect();
    let id = ui.create(spec(POWERSHELL)).id;
    ui.attach(id);
    ui.wait_prompt(id);

    // Says Hello and attaches, then never reads again.
    let name = format!(r"\\.\pipe\{}", host.pipe);
    let mut stuck = protocol::pipe::PipeStream::connect(&name).unwrap();
    for msg in [
        ClientMsg::Hello {
            version: protocol::PROTOCOL_VERSION,
        },
        ClientMsg::Attach { id },
    ] {
        let bytes = protocol::frame::encode(&msg).unwrap();
        std::io::Write::write_all(&mut stuck, &bytes).unwrap();
    }

    let started = Instant::now();
    ui.type_line(id, "$s = 'y' * 90; 1..60000 | % { $s }; 'all' + 'done'");
    ui.wait_pane(id, "the end", |p| {
        let tail = &p.raw[p.raw.len().saturating_sub(4096)..];
        String::from_utf8_lossy(tail)
            .contains("alldone")
            .then_some(())
    });
    eprintln!("finished after {:?}", started.elapsed());
    let memory = working_set_mb(host.process.id());
    assert!(memory < 400, "the host uses {memory} MB");
}

fn working_set_mb(pid: u32) -> u64 {
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("[int]((Get-Process -Id {pid}).WorkingSet64 / 1MB)"),
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

#[test]
fn shared_variables_reach_new_shells_but_no_file() {
    let host = Host::start();
    let secret = "s3cret value=1";
    let vars = [("TESSEL_TEST_VAR".to_string(), secret.to_string())];
    protocol::vars::save_to(&host.dir.join("environment.dat"), &vars).unwrap();
    let mut ui = host.connect();
    let id = ui.create(spec(POWERSHELL)).id;
    ui.attach(id);
    ui.wait_prompt(id);
    // Shows that the value arrived without printing it, as output is saved too.
    ui.run(id, "\"length=$($env:TESSEL_TEST_VAR.Length)\"");
    let want = format!("length={}", secret.len());
    let screen = text(ui.panes.get_mut(&id).unwrap());
    assert!(screen.lines().any(|l| l == want), "{screen}");
    // The state file is written a moment after the session starts.
    let state = host.dir.join("state.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(&state).is_ok_and(|s| s.contains("powershell")) {
        assert!(Instant::now() < deadline, "no state file");
        std::thread::sleep(Duration::from_millis(100));
    }
    for file in ["state.json", "environment.dat", "host.log"] {
        let bytes = std::fs::read(host.dir.join(file)).unwrap();
        let found = bytes.windows(6).any(|w| w == b"s3cret");
        assert!(!found, "{file} contains the value");
    }
}
