use std::process::Command;

#[test]
fn production_refuses_sqlite() {
    let output = Command::new(env!("CARGO_BIN_EXE_ecom"))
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
