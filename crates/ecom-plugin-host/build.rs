use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest_dir.join("../..");
    build_guest(&repo, "ecom.tax", "ecom_tax.wasm", None);
    build_guest(
        &repo,
        "ecom.payments",
        "ecom_payments.wasm",
        Some("--cfg ecom_plugin_payment"),
    );
    build_fixture_guest(&manifest_dir.join("tests/fixtures/payment-charge"));
}

fn build_fixture_guest(dir: &std::path::Path) {
    println!("cargo:rerun-if-changed={}", dir.join("Cargo.toml").display());
    println!("cargo:rerun-if-changed={}", dir.join("Cargo.lock").display());
    println!("cargo:rerun-if-changed={}", dir.join("src").display());

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args([
        "build",
        "--manifest-path",
        dir.join("Cargo.toml").to_str().unwrap(),
        "--target",
        "wasm32-wasip2",
    ]);
    command.env_remove("RUSTFLAGS");
    command.env(
        "CARGO_ENCODED_RUSTFLAGS",
        "--cfg\u{1f}ecom_plugin_payment",
    );
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("build fixture payment guest"));
    if !status.success() {
        panic!("fixture payment guest build failed");
    }
    let built = dir.join("target/wasm32-wasip2/debug/ecom_fixture_payment.wasm");
    if !built.is_file() {
        panic!("fixture guest did not emit wasm");
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("payment-charge");
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm")).expect("place fixture wasm at component.wasm");
    fs::copy(dir.join("plugin.toml"), out.join("plugin.toml")).expect("copy fixture plugin.toml");
}

fn build_guest(repo: &std::path::Path, id: &str, wasm_name: &str, rustflags: Option<&str>) {
    let guest = repo.join("plugins").join(id);
    println!(
        "cargo:rerun-if-changed={}",
        guest.join("Cargo.toml").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        guest.join("Cargo.lock").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        guest.join("plugin.toml").display()
    );
    println!("cargo:rerun-if-changed={}", guest.join("src").display());
    println!(
        "cargo:rerun-if-changed={}",
        repo.join("crates/ecom-plugin-sdk/src").display()
    );
    println!("cargo:rerun-if-changed={}", repo.join("wit/v1").display());

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args([
        "build",
        "--manifest-path",
        guest.join("Cargo.toml").to_str().unwrap(),
        "--target",
        "wasm32-wasip2",
    ]);
    command.env_remove("RUSTFLAGS");
    command.env_remove("CARGO_ENCODED_RUSTFLAGS");
    if let Some(flags) = rustflags {
        command.env("CARGO_ENCODED_RUSTFLAGS", flags.replace(' ', "\u{1f}"));
    }
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("build bundled {id} guest"));
    if !status.success() {
        panic!("bundled {id} guest build failed");
    }

    let built = guest.join("target/wasm32-wasip2/debug").join(wasm_name);
    if !built.is_file() {
        panic!("guest did not emit {}", built.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join(id);
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm")).expect("place guest wasm at component.wasm");
    fs::copy(guest.join("plugin.toml"), out.join("plugin.toml")).expect("copy plugin.toml");
}
