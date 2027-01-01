use std::process::Command;

fn ecom_bin() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_ecom")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_ecom"))
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_ecom").into())
}

#[test]
fn production_refuses_sqlite() {
    let output = Command::new(ecom_bin())
        .arg("server")
        .env("ECOM_MODE", "production")
        .env(
            "ECOM_DATABASE__URL",
            "sqlite:///tmp/ecom-production-refuse.sqlite?mode=rwc",
        )
        .env("ECOM_SERVER__BIND", "127.0.0.1:18081")
        .output()
        .expect("start ecom server");
    assert!(
        !output.status.success(),
        "production accepted SQLite: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unknown_mode_is_rejected() {
    let output = Command::new(ecom_bin())
        .arg("server")
        .env("ECOM_MODE", "producton")
        .env(
            "ECOM_DATABASE__URL",
            "sqlite:///tmp/ecom-unknown-mode.sqlite?mode=rwc",
        )
        .env("ECOM_SERVER__BIND", "127.0.0.1:18082")
        .output()
        .expect("start ecom server");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "unknown mode started the server: {stderr}"
    );
    assert!(
        stderr.contains("mode must be development or production"),
        "unexpected error: {stderr}"
    );
}
