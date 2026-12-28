use ecom_test_support::{TestDb, test_dialect};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn skip_unless_postgres() -> bool {
    test_dialect() != ecom_test_support::Dialect::Postgres
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn_server(url: &str, port: u16) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_ecom"))
        .arg("server")
        .env("ECOM_MODE", "development")
        .env("ECOM_DATABASE__URL", url)
        .env("ECOM_SERVER__BIND", format!("127.0.0.1:{port}"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ecom server")
}

fn wait_exit(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return Some(status);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn health_ok(port: u16) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.write_all(
                b"GET /health/live HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            );
            let mut buf = String::new();
            let _ = stream.read_to_string(&mut buf);
            if buf.contains("200") {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[tokio::test]
async fn server_starts_as_ecom_app() {
    if skip_unless_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let port = free_port();
    let mut child = spawn_server(db.app_url(), port);
    let ok = health_ok(port);
    let _ = child.kill();
    let _ = child.wait();
    assert!(ok, "server did not start as ecom_app");
}

#[tokio::test]
async fn server_refuses_owner_superuser_or_bypassrls() {
    if skip_unless_postgres() {
        return;
    }
    let db = TestDb::new().await;
    for url in [
        db.owner_url().to_string(),
        db.superuser_url(),
        db.bypassrls_url(),
    ] {
        let port = free_port();
        let mut child = spawn_server(&url, port);
        let status = wait_exit(&mut child, Duration::from_secs(8))
            .unwrap_or_else(|| panic!("server kept running for refused URL {url}"));
        assert!(
            !status.success(),
            "server started with a forbidden database role for {url}"
        );
    }
}
