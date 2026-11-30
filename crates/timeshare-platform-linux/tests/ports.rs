//! The port probe against real loopback sockets.

use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use timeshare_app::ports::port_probe::PortProbe;
use timeshare_app::testing::TestResult;
use timeshare_platform_linux::ports::LinuxPortProbe;

#[track_caller]
fn listen_v4() -> TestResult<(TcpListener, u16)> {
    let l = TcpListener::bind("127.0.0.1:0")?;
    let port = l.local_addr()?.port();
    Ok((l, port))
}

#[test]
fn bindable_false_when_listening() -> TestResult {
    let (_l, port) = listen_v4()?;
    assert!(!LinuxPortProbe.bindable(port), "v4 listener on {port}");

    // A listener on [::1] alone also makes the port unbindable (skipped without IPv6).
    if let Ok(l6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
        let port6 = l6.local_addr()?.port();
        assert!(!LinuxPortProbe.bindable(port6), "v6 listener on {port6}");
    }
    Ok(())
}

#[test]
fn wildcard_listener_is_not_bindable() -> TestResult {
    let any4 = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let port = any4.local_addr()?.port();
    assert!(!LinuxPortProbe.bindable(port), "0.0.0.0:{port}");

    if let Ok(any6) = TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)) {
        let port6 = any6.local_addr()?.port();
        assert!(!LinuxPortProbe.bindable(port6), "[::]:{port6}");
    }
    Ok(())
}

/// Runs `check` on a fresh port, up to five times, until it passes.
///
/// A port number is shared with every process on the machine: another one can take a
/// port the moment a test closes it, or listen on the same number in the other address
/// family. So one port proves nothing about the probe. A defect of the probe fails on
/// every port.
///
/// The inner `Err` of `check` is a port that did not pass. The outer one fails the test
/// at once.
#[track_caller]
fn on_some_port(check: impl Fn() -> TestResult<Result<(), String>>) -> TestResult {
    let mut failures = Vec::new();
    for _ in 0..5 {
        match check()? {
            Ok(()) => return Ok(()),
            Err(why) => failures.push(why),
        }
    }
    Err(format!("failed on every port: {failures:#?}").into())
}

/// `Ok` when the closed `port` is bindable.
fn bindable(port: u16) -> Result<(), String> {
    if LinuxPortProbe.bindable(port) {
        return Ok(());
    }
    let now = LinuxPortProbe.listener(port);
    Err(format!("{port} is not bindable; listener: {now:?}"))
}

/// `Ok` when the probe names this process as the listener on `port`.
#[track_caller]
fn own_listener(port: u16) -> TestResult<Result<(), String>> {
    let info = LinuxPortProbe.listener(port).ok_or("a LISTEN row")?;
    if info.pid != Some(std::process::id()) {
        return Ok(Err(format!("{port}: {info:?}")));
    }
    let cmd = info.cmd.ok_or("own cmdline")?;
    let exe = std::env::current_exe()?;
    let name = exe
        .file_name()
        .ok_or("the test binary has a file name")?
        .to_str()
        .ok_or("the name of the test binary is UTF-8")?;
    assert!(cmd.contains(name), "{cmd:?} names {name}");
    assert!(!cmd.contains('\0'));
    assert!(cmd.chars().count() <= 200);
    Ok(Ok(()))
}

#[test]
fn time_wait_port_is_bindable() -> TestResult {
    on_some_port(|| {
        let (l, port) = listen_v4()?;
        let mut client = TcpStream::connect(("127.0.0.1", port))?;
        let (server_side, _) = l.accept()?;
        // The side that closes first holds TIME_WAIT: here the server's port.
        drop(server_side);
        let mut buf = [0u8; 1];
        assert_eq!(client.read(&mut buf)?, 0, "server closed");
        drop(client);
        drop(l);
        Ok(bindable(port))
    })
}

#[test]
fn bindable_true_after_listener_closed() -> TestResult {
    on_some_port(|| {
        let (l, port) = listen_v4()?;
        drop(l);
        if let Err(why) = bindable(port) {
            return Ok(Err(why));
        }
        Ok(match LinuxPortProbe.listener(port) {
            None => Ok(()),
            taken => Err(format!("{port} has a listener again: {taken:?}")),
        })
    })
}

#[test]
fn listener_finds_own_pid() -> TestResult {
    on_some_port(|| {
        let (_l, port) = listen_v4()?;
        own_listener(port)
    })
}

#[test]
fn listener_finds_v6_listener() -> TestResult {
    on_some_port(|| {
        let Ok(l6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return Ok(Ok(()));
        };
        own_listener(l6.local_addr()?.port())
    })
}
