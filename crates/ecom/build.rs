use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest_dir.join("../..");
    build_guest(&repo, "ecom.tax", "ecom_tax.wasm");
    build_guest(&repo, "ecom.payments", "ecom_payments.wasm");
}

fn build_guest(repo: &std::path::Path, id: &str, wasm_name: &str) {
    let guest = repo.join("plugins").join(id);
    println!(
        "cargo:rerun-if-changed={}",
        guest.join("plugin.toml").display()
    );
    println!("cargo:rerun-if-changed={}", guest.join("src").display());
    println!(
        "cargo:rerun-if-changed={}",
        repo.join("crates/ecom-plugin-sdk/Cargo.toml").display()
    );

    println!(
        "cargo:rerun-if-changed={}",
        guest.join("Cargo.toml").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        repo.join("crates/ecom-plugin-sdk/src").display()
    );
    println!("cargo:rerun-if-changed={}", repo.join("wit/v1").display());

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args([
        "build",
        "--release",
        "--manifest-path",
        guest.join("Cargo.toml").to_str().unwrap(),
        "--target",
        "wasm32-wasip2",
    ]);
    command.env_remove("RUSTFLAGS");
    // An empty encoded value keeps the parent build's flags out of the guest.
    command.env("CARGO_ENCODED_RUSTFLAGS", "");
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("build bundled {id} guest"));
    if !status.success() {
        panic!("bundled {id} guest build failed");
    }
    let built = guest.join("target/wasm32-wasip2/release").join(wasm_name);
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join(id);
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm"))
        .expect("place guest wasm at manifest component path");
    fs::copy(guest.join("plugin.toml"), out.join("plugin.toml")).unwrap();
}
