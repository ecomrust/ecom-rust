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
