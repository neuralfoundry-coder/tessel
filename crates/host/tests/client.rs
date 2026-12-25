//! The client library against the real host. One test, because `connect_or_spawn` is
//! configured through this process's environment.

mod common;

use common::{spec, wait_for, watch};
use protocol::{Client, ClientMsg, HostMsg};
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_tessel-host");

fn connect() -> (Client, Receiver<HostMsg>) {
    let (tx, rx) = channel();
    let client = Client::connect_or_spawn(Path::new(EXE), move |msg| _ = tx.send(msg)).unwrap();
    (client, rx)
}

fn hosts() -> Vec<u32> {
    let script = format!("Get-Process tessel-host -ErrorAction Ignore | ? Path -eq '{EXE}' | % Id");
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

#[test]
fn racing_clients_share_one_host_that_outlives_them() {
    let tag = format!("tessel-client-test-{}", std::process::id());
    let dir = std::env::temp_dir().join(&tag);
    // SAFETY: no other thread is running yet that reads the environment.
    unsafe {
        std::env::set_var("TESSEL_PIPE", &tag);
        std::env::set_var("TESSEL_STATE_DIR", &dir);
    }

    for round in 0..3 {
        let threads: Vec<_> = (0..12).map(|_| std::thread::spawn(connect)).collect();
        let clients: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let pid = clients[0].0.host_pid();
        assert!(
            clients.iter().all(|(c, _)| c.host_pid() == pid),
            "round {round}"
        );
        wait_for("the losers to exit", || (hosts() == [pid]).then_some(()));
        // Connect again right as the idle host leaves; either host will do.
        let host = watch(pid);
        drop(clients);
        std::thread::sleep(Duration::from_millis(990 + 5 * round));
        drop(connect());
        wait_for("the idle host to exit", || (!host.running()).then_some(()));
        wait_for("every host to exit", || hosts().is_empty().then_some(()));
    }

    let (client, rx) = connect();
    let pid = client.host_pid();
    let host = watch(pid);
    client
        .send(ClientMsg::Create {
            req: 1,
            spec: spec(&["cmd.exe"]),
        })
        .unwrap();
    let created = rx.recv_timeout(common::LIMIT).unwrap();
    let HostMsg::Created { req: 1, info } = created else {
        panic!("{created:?}")
    };
    // The host was started detached, without a console; its shells must work anyway.
    client.send(ClientMsg::Attach { id: info.id }).unwrap();
    client
        .send(ClientMsg::Input {
            id: info.id,
            data: b"echo de^tached\r".into(),
        })
        .unwrap();
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("detached") {
        match rx.recv_timeout(common::LIMIT).unwrap() {
            HostMsg::Snapshot { data, .. } | HostMsg::Output { data, .. } => seen.extend(data),
            other => panic!("{other:?}"),
        }
    }
    // So must Ctrl+C, which a process can be born ignoring, along with its children.
    client
        .send(ClientMsg::Input {
            id: info.id,
            data: b"ping -t 127.0.0.1\r".into(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    client
        .send(ClientMsg::Input {
            id: info.id,
            data: b"\x03".into(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    client
        .send(ClientMsg::Input {
            id: info.id,
            data: b"echo inter^rupted\r".into(),
        })
        .unwrap();
    seen.clear();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !String::from_utf8_lossy(&seen).contains("interrupted") {
        assert!(Instant::now() < deadline, "Ctrl+C had no effect");
        if let Ok(HostMsg::Output { data, .. }) = rx.recv_timeout(Duration::from_secs(1)) {
            seen.extend(data);
        }
    }
    client.send(ClientMsg::Detach { id: info.id }).unwrap();
    // Dropping flushes: this must arrive although the client goes away at once.
    client
        .send(ClientMsg::SetLayout {
            json: "last".into(),
        })
        .unwrap();
    drop(client);
    let rest: Vec<_> = rx.iter().collect();
    assert!(
        !rest.contains(&HostMsg::Disconnected),
        "a local close is not a disconnect"
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(host.running(), "a live shell keeps the host");

    let (client, rx) = connect();
    assert_eq!(client.host_pid(), pid);
    client.send(ClientMsg::GetLayout).unwrap();
    let layout = rx.recv_timeout(common::LIMIT).unwrap();
    assert_eq!(
        layout,
        HostMsg::Layout {
            json: Some("last".into())
        }
    );

    // A large paste is split, not refused.
    client
        .send(ClientMsg::Input {
            id: u64::MAX,
            data: vec![b'x'; 70 << 20],
        })
        .unwrap();
    let error = rx.recv_timeout(common::LIMIT).unwrap();
    assert!(matches!(error, HostMsg::Error { .. }), "{error:?}");

    // A UI that blocks in `on_msg` pushes back on the host, but can still send.
    let (gate, blocked) = channel::<()>();
    let busy = Client::connect_or_spawn(Path::new(EXE), move |_| _ = blocked.recv()).unwrap();
    busy.send(ClientMsg::Attach { id: info.id }).unwrap();
    let flood = "for /L %i in (1,1,40000) do @echo %i 0123456789012345678901234567890123456789\r";
    busy.send(ClientMsg::Input {
        id: info.id,
        data: flood.into(),
    })
    .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let started = Instant::now();
    for _ in 0..2000 {
        busy.send(ClientMsg::Input {
            id: info.id,
            data: vec![b' '; 4096],
        })
        .unwrap();
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    drop(gate);
    drop(busy);

    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success());
    wait_for("Disconnected", || {
        matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(HostMsg::Disconnected)
        )
        .then_some(())
    });
    wait_for("sends to fail", || {
        client.send(ClientMsg::List).is_err().then_some(())
    });
    let _ = std::fs::remove_dir_all(&dir);
}
