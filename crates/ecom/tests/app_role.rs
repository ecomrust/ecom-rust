use ecom_test_support::{TestDb, test_dialect};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn skip_unless_postgres() -> bool {
    test_dialect() != ecom_test_support::Dialect::Postgres
}

fn ecom_bin() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_ecom")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_ecom"))
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_ecom").into())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn_server(url: &str, port: u16, dir: &std::path::Path) -> std::process::Child {
    Command::new(ecom_bin())
        .arg("server")
        .current_dir(dir)
        .env("ECOM_MODE", "development")
        .env("ECOM_DATABASE__URL", url)
        .env("ECOM_SERVER__BIND", format!("127.0.0.1:{port}"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ecom server")
}

fn migrate(db: &TestDb, dir: &std::path::Path) {
    let output = Command::new(ecom_bin())
        .arg("migrate")
        .current_dir(dir)
        .env("ECOM_MODE", "development")
        .env("ECOM_DATABASE__MIGRATION_URL", db.owner_url())
        .output()
        .expect("run ecom migrate");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn work_dir() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ecom-app-role-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
    // The first boot compiles the bundled payments plugin.
    while start.elapsed() < Duration::from_secs(120) {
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
    let dir = work_dir();
    migrate(&db, &dir);
    let mut child = spawn_server(db.app_url(), port, &dir);
    let ok = health_ok(port);
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(dir);
    assert!(ok, "server did not start as ecom_app");
}

#[tokio::test]
async fn server_refuses_owner_superuser_or_bypassrls() {
    if skip_unless_postgres() {
        return;
    }
    let db = TestDb::new().await;
    let dir = work_dir();
    migrate(&db, &dir);
    let _ = std::fs::remove_dir_all(dir);
    for url in [
        db.owner_url().to_string(),
        db.superuser_url(),
        db.bypassrls_url(),
    ] {
        let port = free_port();
        let dir = work_dir();
        let mut child = spawn_server(&url, port, &dir);
        let status = wait_exit(&mut child, Duration::from_secs(8));
        let _ = std::fs::remove_dir_all(dir);
        let status = status.unwrap_or_else(|| panic!("server kept running for refused URL {url}"));
        assert!(
            !status.success(),
            "server started with a forbidden database role for {url}"
        );
    }
}
