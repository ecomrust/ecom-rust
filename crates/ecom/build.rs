use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest_dir.join("../..");
    let guest = repo.join("plugins/ecom.tax");
    println!(
        "cargo:rerun-if-changed={}",
        guest.join("plugin.toml").display()
    );
    println!("cargo:rerun-if-changed={}", guest.join("src").display());

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .args([
            "build",
            "--manifest-path",
            guest.join("Cargo.toml").to_str().unwrap(),
            "--target",
            "wasm32-wasip2",
        ])
        .status()
        .expect("build bundled ecom.tax guest");
    if !status.success() {
        panic!("bundled ecom.tax guest build failed");
    }
    let built = guest.join("target/wasm32-wasip2/debug/ecom_tax.wasm");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("ecom.tax");
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm"))
        .expect("place guest wasm at manifest component path");
    fs::copy(guest.join("plugin.toml"), out.join("plugin.toml")).unwrap();
}
