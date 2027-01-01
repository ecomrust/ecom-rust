use std::fs;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ecom-cli-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn sdk() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ecom-plugin-sdk")
}

#[test]
fn plugin_new_writes_project() {
    let dir = temp_dir("new");
    ecom_plugin_host::plugin_new("acme.hello", &dir, &sdk()).expect("plugin new");
    let cargo = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    let manifest = fs::read_to_string(dir.join("plugin.toml")).unwrap();
    let source = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(cargo.contains("crate-type = [\"cdylib\"]"));
    assert!(cargo.contains("ecom-plugin-sdk"));
    assert!(manifest.contains("id = \"acme.hello\""));
    assert!(source.contains("export_plugin!"));
    assert!(dir.join("Cargo.lock").is_file());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn plugin_build_signs_package() {
    let dir = temp_dir("build");
    ecom_plugin_host::plugin_new("acme.hello", &dir, &sdk()).expect("plugin new");
    let package = ecom_plugin_host::plugin_build(&dir, None).expect("plugin build");
    assert!(package.ends_with("acme.hello-1.0.0.ecompkg"));
    let bytes = fs::read(&package).unwrap();
    assert!(ecom_plugin_host::archive_is_signed(&bytes).unwrap());
    assert!(
        ecom_plugin_host::archive_file(&bytes, "manifest.toml")
            .unwrap()
            .is_some()
    );
    assert!(
        ecom_plugin_host::archive_file(&bytes, "component.wasm")
            .unwrap()
            .is_some()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn plugin_build_reads_cargo_target_dir() {
    if std::env::var_os("ECOM_PLUGIN_BUILD_CHILD").is_some() {
        let dir = PathBuf::from(std::env::var_os("ECOM_PLUGIN_BUILD_DIR").expect("dir"));
        let package = ecom_plugin_host::plugin_build(&dir, None).expect("plugin build");
        assert!(package.is_file());
        return;
    }
    let dir = temp_dir("target");
    let target = temp_dir("cargo-target");
    ecom_plugin_host::plugin_new("acme.hello", &dir, &sdk()).expect("plugin new");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env("ECOM_PLUGIN_BUILD_CHILD", "1")
        .env("ECOM_PLUGIN_BUILD_DIR", &dir)
        .env("CARGO_TARGET_DIR", &target)
        .args([
            "plugin_build_reads_cargo_target_dir",
            "--exact",
            "--nocapture",
        ])
        .status()
        .expect("child build");
    assert!(status.success());
    assert!(
        target
            .join("wasm32-wasip2/release")
            .read_dir()
            .ok()
            .is_some_and(|entries| entries
                .filter_map(Result::ok)
                .any(|entry| { entry.path().extension().is_some_and(|ext| ext == "wasm") })),
        "guest wasm missing under CARGO_TARGET_DIR"
    );
    assert!(!dir.join("target/wasm32-wasip2/release").exists());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&target);
}
