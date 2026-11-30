//! The HTTP readiness probe against local servers.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use timeshare_app::ports::readiness::{ProbeOnce, ReadinessProbe};
use timeshare_app::runtime::ReadyCheck;
use timeshare_app::testing::TestResult;
use timeshare_infra::HttpReadiness;

fn http(path: &str) -> ReadyCheck {
    ReadyCheck::Http {
        path: path.into(),
        insecure_tls: false,
    }
}

fn response(status_line: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .into_bytes()
}

/// Serves `reply` to every connection that sends bytes; connections that only
/// connect and close (a bare TCP probe) are ignored.
fn serve(listener: TcpListener, reply: Vec<u8>) {
    thread::spawn(move || accept_all(&listener, &reply));
}

fn accept_all(listener: &TcpListener, reply: &[u8]) {
    for conn in listener.incoming().flatten() {
        let reply = reply.to_vec();
        thread::spawn(move || answer(conn, &reply));
    }
}

fn answer(mut conn: TcpStream, reply: &[u8]) -> std::io::Result<()> {
    let mut buf = [0u8; 1024];
    if matches!(conn.read(&mut buf), Ok(n) if n > 0) {
        conn.write_all(reply)?;
    }
    Ok(())
}

#[track_caller]
fn serve_v4(reply: Vec<u8>) -> TestResult<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    serve(listener, reply);
    Ok(port)
}

/// Accepts every connection and never answers: each one stays open until the client closes it.
fn stall(listener: &TcpListener) {
    for mut conn in listener.incoming().flatten() {
        thread::spawn(move || conn.read_to_end(&mut Vec::new()));
    }
}

#[test]
fn answered_on_200_and_404() -> TestResult {
    let probe = HttpReadiness;
    for status in ["200 OK", "404 Not Found", "302 Found"] {
        let port = serve_v4(response(status))?;
        assert_eq!(
            probe.probe(port, "http", &http("/health")),
            ProbeOnce::Answered,
            "status {status}"
        );
    }
    Ok(())
}

#[test]
fn redirect_with_location_is_answered_not_followed() -> TestResult {
    let reply = b"HTTP/1.1 302 Found\r\nLocation: http://localhost:1/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let port = serve_v4(reply.to_vec())?;
    assert_eq!(
        HttpReadiness.probe(port, "http", &http("/")),
        ProbeOnce::Answered
    );
    Ok(())
}

#[test]
fn stalled_server_is_listening_within_3s() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || stall(&listener));
    let start = Instant::now();
    let outcome = HttpReadiness.probe(port, "http", &http("/"));
    assert_eq!(outcome, ProbeOnce::Listening);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    Ok(())
}

#[test]
fn status_500_is_listening() -> TestResult {
    let port = serve_v4(response("500 Internal Server Error"))?;
    assert_eq!(
        HttpReadiness.probe(port, "http", &http("/")),
        ProbeOnce::Listening
    );
    Ok(())
}

#[test]
fn listening_when_tcp_but_no_http() -> TestResult {
    let port = serve_v4(b"this is not http\r\n\r\n".to_vec())?;
    assert_eq!(
        HttpReadiness.probe(port, "http", &http("/")),
        ProbeOnce::Listening
    );
    Ok(())
}

#[test]
fn nothing_when_closed() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    assert_eq!(
        HttpReadiness.probe(port, "http", &http("/")),
        ProbeOnce::Nothing
    );
    assert_eq!(
        HttpReadiness.probe(port, "http", &ReadyCheck::Tcp),
        ProbeOnce::Nothing
    );
    Ok(())
}

#[test]
fn tcp_check_answers_on_connect() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    assert_eq!(
        HttpReadiness.probe(port, "http", &ReadyCheck::Tcp),
        ProbeOnce::Answered
    );
    Ok(())
}

#[test]
fn ipv6_only_listener_is_detected() -> TestResult {
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        eprintln!("skipped: IPv6 loopback is unavailable");
        return Ok(());
    };
    let port = listener.local_addr()?.port();
    serve(listener, response("200 OK"));
    assert_eq!(
        HttpReadiness.probe(port, "http", &http("/")),
        ProbeOnce::Answered
    );
    assert_eq!(
        HttpReadiness.probe(port, "http", &ReadyCheck::Tcp),
        ProbeOnce::Answered
    );
    Ok(())
}

#[track_caller]
fn serve_tls(reply: Vec<u8>) -> TestResult<u16> {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?;
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(vec![cert.der().clone()], key.into())?;
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let config = Arc::clone(&config);
            let reply = reply.clone();
            thread::spawn(move || answer_tls(config, conn, &reply));
        }
    });
    Ok(port)
}

fn answer_tls(config: Arc<rustls::ServerConfig>, conn: TcpStream, reply: &[u8]) -> TestResult {
    let server = rustls::ServerConnection::new(config)?;
    let mut tls = rustls::StreamOwned::new(server, conn);
    let mut buf = [0u8; 1024];
    if matches!(tls.read(&mut buf), Ok(n) if n > 0) {
        tls.write_all(reply)?;
        tls.flush()?;
    }
    Ok(())
}

#[test]
fn insecure_tls_against_self_signed() -> TestResult {
    let port = serve_tls(response("200 OK"))?;
    let strict = http("/");
    let insecure = ReadyCheck::Http {
        path: "/".into(),
        insecure_tls: true,
    };
    assert_eq!(
        HttpReadiness.probe(port, "https", &strict),
        ProbeOnce::Listening
    );
    assert_eq!(
        HttpReadiness.probe(port, "https", &insecure),
        ProbeOnce::Answered
    );
    Ok(())
}
