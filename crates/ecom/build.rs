use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest_dir.join("../..");
    build_guest(&repo, "ecom.tax", "ecom_tax.wasm");
    build_guest(&repo, "ecom.payments", "ecom_payments.wasm");
    build_guest(&repo, "ecom.shipping", "ecom_shipping.wasm");
    build_guest(&repo, "ecom.stripe", "ecom_stripe.wasm");
    build_guest(&repo, "ecom.email", "ecom_email.wasm");
    build_guest(&repo, "ecom.pricing", "ecom_pricing_plugin.wasm");
    build_guest(&repo, "ecom.inventory", "ecom_inventory_plugin.wasm");
    build_guest(&repo, "ecom.search", "ecom_search_plugin.wasm");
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

    let mut command = guest_build(repo, &guest, &[]);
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

/// Builds a guest whose component bytes do not depend on the checkout or Cargo home paths.
fn guest_build(repo: &std::path::Path, dir: &std::path::Path, extra: &[&str]) -> Command {
    let repo = repo.canonicalize().expect("repository root");
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    let mut flags = vec!["-C".to_string(), "strip=symbols".to_string()];
    if let Some(home) = cargo_home {
        let resolved = home.canonicalize().unwrap_or_else(|_| home.clone());
        // Cargo keeps a symlinked Cargo home as given in dependency paths.
        if resolved != home {
            flags.push(format!("--remap-path-prefix={}=/cargo", home.display()));
        }
        flags.push(format!("--remap-path-prefix={}=/cargo", resolved.display()));
    }
    flags.push(format!("--remap-path-prefix={}=/ecom", repo.display()));
    flags.extend(extra.iter().map(|flag| flag.to_string()));

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args([
        "build",
        "--release",
        "--locked",
        "--manifest-path",
        dir.join("Cargo.toml").to_str().unwrap(),
        "--target",
        "wasm32-wasip2",
    ]);
    for (name, _) in env::vars_os() {
        if name.to_string_lossy().starts_with("CARGO_PROFILE_RELEASE_") {
            command.env_remove(name);
        }
    }
    command.env_remove("RUSTFLAGS");
    command.env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"));
    command
}
