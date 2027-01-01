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
    let fixtures = manifest_dir.join("tests/fixtures");
    build_fixture_guest(
        &fixtures.join("payment-charge"),
        "ecom_fixture_payment.wasm",
        &["--cfg", "ecom_plugin_payment"],
    );
    build_fixture_guest_as(
        &fixtures.join("payment-charge"),
        "ecom_fixture_payment.wasm",
        &[
            "--cfg",
            "ecom_plugin_payment",
            "--cfg",
            "ecom_plugin_payment_alt",
        ],
        "payment-charge-alt",
    );
    build_fixture_guest(&fixtures.join("email-send"), "ecom_fixture_email.wasm", &[]);
    build_fixture_guest(
        &fixtures.join("delivery-rate"),
        "ecom_fixture_delivery.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("extension-points"),
        "ecom_fixture_extension.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("extension-hook"),
        "ecom_fixture_hook.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("trap-hook"),
        "ecom_fixture_trap_hook.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("trap-job"),
        "ecom_fixture_trap_job.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("trap-delivery"),
        "ecom_fixture_trap_delivery.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("trap-payment"),
        "ecom_fixture_trap_payment.wasm",
        &["--cfg", "ecom_plugin_payment"],
    );
    build_fixture_guest(
        &fixtures.join("trap-calculator"),
        "ecom_fixture_trap_calculator.wasm",
        &[],
    );
    build_fixture_guest(
        &fixtures.join("trap-checkout"),
        "ecom_fixture_trap_checkout.wasm",
        &[],
    );
    build_guest(&repo, "acme.desk", "acme_desk.wasm");
}

fn build_fixture_guest(dir: &std::path::Path, wasm_name: &str, rustflags: &[&str]) {
    let out_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("fixture directory name");
    build_fixture_guest_as(dir, wasm_name, rustflags, out_name);
}

fn build_fixture_guest_as(
    dir: &std::path::Path,
    wasm_name: &str,
    rustflags: &[&str],
    out_name: &str,
) {
    println!(
        "cargo:rerun-if-changed={}",
        dir.join("Cargo.toml").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        dir.join("Cargo.lock").display()
    );
    println!("cargo:rerun-if-changed={}", dir.join("src").display());

    let repo = dir.join("../../../../..");
    let mut command = guest_build(&repo, dir, rustflags);
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("build fixture guest"));
    if !status.success() {
        panic!("fixture guest build failed");
    }
    let built = dir.join("target/wasm32-wasip2/release").join(wasm_name);
    if !built.is_file() {
        panic!("fixture guest did not emit wasm");
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join(out_name);
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm")).expect("place fixture wasm at component.wasm");
    fs::copy(dir.join("plugin.toml"), out.join("plugin.toml")).expect("copy fixture plugin.toml");
}

fn build_guest(repo: &std::path::Path, id: &str, wasm_name: &str) {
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
        repo.join("crates/ecom-plugin-sdk/Cargo.toml").display()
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
    if !built.is_file() {
        panic!("guest did not emit {}", built.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join(id);
    fs::create_dir_all(&out).unwrap();
    fs::copy(&built, out.join("component.wasm")).expect("place guest wasm at component.wasm");
    fs::copy(guest.join("plugin.toml"), out.join("plugin.toml")).expect("copy plugin.toml");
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
