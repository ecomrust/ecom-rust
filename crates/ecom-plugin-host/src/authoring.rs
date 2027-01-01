//! Authoring helpers behind `ecom plugin new`, `build`, and `dev`.

use crate::error::HostError;
use crate::manifest::parse_manifest;
use crate::package::{digest_hex, pack_signed_archive};
use ed25519_dalek::SigningKey;
use rand::RngCore;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Writes a cdylib plugin project that builds for `wasm32-wasip2`.
pub fn plugin_new(id: &str, dir: &Path, sdk: &Path) -> Result<(), HostError> {
    require_plugin_id(id)?;
    if dir.exists() {
        return Err(HostError::new(
            "invalid_package",
            format!("{} already exists", dir.display()),
        ));
    }
    fs::create_dir_all(dir.join("src")).map_err(io_err)?;
    let crate_name = id.replace('.', "-");
    let sdk = sdk
        .canonicalize()
        .map_err(|e| HostError::new("invalid_package", format!("plugin SDK: {e}")))?;
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             license = \"Apache-2.0\"\npublish = false\n\n[workspace]\n\n[lib]\n\
             crate-type = [\"cdylib\"]\npath = \"src/lib.rs\"\n\n[dependencies]\n\
             ecom-plugin-sdk = {{ path = \"{}\", features = [\"extension-route\"] }}\nwit-bindgen = \"=0.64.1\"\n",
            sdk.display()
        ),
    )
    .map_err(io_err)?;
    fs::write(
        dir.join("plugin.toml"),
        format!(
            "id = \"{id}\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"{id}\"\n\
             component = \"component.wasm\"\n\n[[routes]]\nid = \"ping\"\nsurface = \"admin\"\n\
             method = \"GET\"\npath = \"/ping\"\npermission = \"read_{id}\"\n\n\
             [[permissions]]\nscope = \"{id}\"\nlabel = \"{id}\"\ngroup = \"operations\"\n\
             audiences = [\"store\"]\n"
        ),
    )
    .map_err(io_err)?;
    fs::write(dir.join("src/lib.rs"), guest_source("v1")).map_err(io_err)?;
    fs::create_dir_all(dir.join("keys")).map_err(io_err)?;
    let mut secret = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut secret);
    let signing = SigningKey::from_bytes(&secret);
    fs::write(dir.join("keys/local.sec"), secret).map_err(io_err)?;
    fs::write(
        dir.join("keys/local.pub"),
        signing.verifying_key().to_bytes(),
    )
    .map_err(io_err)?;
    generate_lockfile(dir)?;
    Ok(())
}

/// Compiles a release guest, writes `CHECKSUMS`, and signs a `.ecompkg`.
pub fn plugin_build(dir: &Path, key: Option<&Path>) -> Result<PathBuf, HostError> {
    let manifest_toml = fs::read_to_string(dir.join("plugin.toml")).map_err(io_err)?;
    let manifest = parse_manifest(&manifest_toml)?;
    build_guest(dir)?;
    let wasm_name = format!("{}.wasm", dir_crate_name(dir)?);
    let built = cargo_target_dir(dir)?
        .join("wasm32-wasip2/release")
        .join(&wasm_name);
    if !built.is_file() {
        return Err(HostError::new(
            "invalid_package",
            format!("guest did not emit {wasm_name}"),
        ));
    }
    let component = fs::read(&built).map_err(io_err)?;
    let mut files = BTreeMap::new();
    files.insert("manifest.toml".into(), manifest_toml.into_bytes());
    files.insert(
        manifest
            .component
            .clone()
            .unwrap_or_else(|| "component.wasm".into()),
        component,
    );
    collect_tree(dir, "migrations", &mut files)?;
    collect_tree(dir, "ui", &mut files)?;
    collect_tree(dir, "locales", &mut files)?;
    let publisher = manifest
        .id
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string();
    let key_path = key
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.join("keys/local.sec"));
    let secret = read_secret(&key_path)?;
    let key_id = key_path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("local")
        .to_string();
    let archive = pack_signed_archive(&files, &publisher, &key_id, &secret)?;
    let dist = dir.join("dist");
    fs::create_dir_all(&dist).map_err(io_err)?;
    let out = dist.join(format!("{}-{}.ecompkg", manifest.id, manifest.version));
    fs::write(&out, archive).map_err(io_err)?;
    Ok(out)
}

pub fn find_sdk(start: &Path) -> Result<PathBuf, HostError> {
    if let Ok(path) = std::env::var("ECOM_PLUGIN_SDK") {
        return Ok(PathBuf::from(path));
    }
    let mut cursor = start.canonicalize().unwrap_or_else(|_| start.to_path_buf());
    loop {
        let candidate = cursor.join("crates/ecom-plugin-sdk");
        if candidate.join("Cargo.toml").is_file() {
            return Ok(candidate);
        }
        if !cursor.pop() {
            break;
        }
    }
    Err(HostError::new(
        "invalid_package",
        "could not find crates/ecom-plugin-sdk",
    ))
}

pub fn guest_source(mark: &str) -> String {
    format!(
        "use ecom_plugin_sdk::prelude::*;\n\nstruct PluginRoot;\n\nimpl Plugin for PluginRoot {{}}\n\n\
         impl RouteHandler for PluginRoot {{\n    fn handle(\n        _ctx: CallContext,\n        \
         _request: RouteRequest,\n    ) -> Result<RouteResponse, PluginError> {{\n        \
         Ok(RouteResponse {{\n            status: 200,\n            headers: Vec::new(),\n            \
         body: Some(\"{{\\\"mark\\\":\\\"{mark}\\\"}}\".into()),\n        }})\n    }}\n}}\n\n\
         ecom_plugin_sdk::export_plugin!(PluginRoot);\n"
    )
}

fn cargo_target_dir(dir: &Path) -> Result<PathBuf, HostError> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(dir.join("Cargo.toml"))
        .output()
        .map_err(io_err)?;
    if !output.status.success() {
        return Err(HostError::new(
            "invalid_package",
            "plugin target directory lookup failed",
        ));
    }
    let meta: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let target = meta["target_directory"]
        .as_str()
        .ok_or_else(|| HostError::new("invalid_package", "plugin target directory missing"))?;
    Ok(PathBuf::from(target))
}

fn build_guest(dir: &Path) -> Result<(), HostError> {
    if !dir.join("Cargo.lock").is_file() {
        generate_lockfile(dir)?;
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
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
    command.env_remove("RUSTFLAGS");
    command.env("CARGO_ENCODED_RUSTFLAGS", "-C\u{1f}strip=symbols");
    let status = command
        .status()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !status.success() {
        return Err(HostError::new(
            "invalid_package",
            "plugin guest build failed",
        ));
    }
    Ok(())
}

fn generate_lockfile(dir: &Path) -> Result<(), HostError> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .args([
            "generate-lockfile",
            "--manifest-path",
            dir.join("Cargo.toml").to_str().unwrap(),
        ])
        .status()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !status.success() {
        return Err(HostError::new(
            "invalid_package",
            "plugin lockfile generation failed",
        ));
    }
    Ok(())
}

fn dir_crate_name(dir: &Path) -> Result<String, HostError> {
    let text = fs::read_to_string(dir.join("Cargo.toml")).map_err(io_err)?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("name = ") {
            return Ok(name.trim_matches('"').replace('-', "_"));
        }
    }
    Err(HostError::new(
        "invalid_package",
        "plugin crate name is missing",
    ))
}

fn collect_tree(
    root: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), HostError> {
    let dir = root.join(prefix);
    if !dir.is_dir() {
        return Ok(());
    }
    collect_tree_inner(&dir, prefix, files)
}

fn collect_tree_inner(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), HostError> {
    for entry in fs::read_dir(dir).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{prefix}/{name}");
        let kind = entry.file_type().map_err(io_err)?;
        if kind.is_dir() {
            collect_tree_inner(&entry.path(), &path, files)?;
        } else if kind.is_file() {
            files.insert(path, fs::read(entry.path()).map_err(io_err)?);
        }
    }
    Ok(())
}

fn read_secret(path: &Path) -> Result<[u8; 32], HostError> {
    let bytes = fs::read(path).map_err(io_err)?;
    bytes
        .try_into()
        .map_err(|_| HostError::new("invalid_package", "plugin signing key must be 32 raw bytes"))
}

fn require_plugin_id(id: &str) -> Result<(), HostError> {
    let Some((publisher, name)) = id.split_once('.') else {
        return Err(HostError::new(
            "invalid_manifest",
            "plugin id must be publisher.name",
        ));
    };
    if name.contains('.') || publisher.is_empty() || name.is_empty() {
        return Err(HostError::new(
            "invalid_manifest",
            "plugin id must be publisher.name",
        ));
    }
    let _ = digest_hex(id.as_bytes());
    Ok(())
}

fn io_err(err: std::io::Error) -> HostError {
    HostError::new("invalid_package", err.to_string())
}
