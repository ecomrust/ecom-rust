use crate::error::HostError;
use crate::manifest::{Manifest, parse_manifest};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const BUNDLED_TAX_MANIFEST: &str = include_str!("../../../plugins/ecom.tax/plugin.toml");
pub const BUNDLED_TAX_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/ecom.tax/component.wasm"));
pub const BUNDLED_PAYMENTS_MANIFEST: &str =
    include_str!("../../../plugins/ecom.payments/plugin.toml");
pub const BUNDLED_PAYMENTS_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/ecom.payments/component.wasm"));

#[derive(Debug, Clone)]
pub struct Package {
    pub manifest: Manifest,
    pub manifest_toml: String,
    pub component: Vec<u8>,
    pub source_kind: &'static str,
    pub source_ref: String,
    pub bundled: bool,
}

pub fn bundled_package(id: &str) -> Result<Package, HostError> {
    match id {
        "ecom.tax" => package_from_parts(
            BUNDLED_TAX_MANIFEST,
            BUNDLED_TAX_WASM.to_vec(),
            "bundled",
            "bundled:ecom.tax".into(),
            true,
        ),
        "ecom.payments" => package_from_parts(
            BUNDLED_PAYMENTS_MANIFEST,
            BUNDLED_PAYMENTS_WASM.to_vec(),
            "bundled",
            "bundled:ecom.payments".into(),
            true,
        ),
        _ => Err(HostError::new(
            "invalid_package",
            format!("unknown bundled package {id}"),
        )),
    }
}

pub fn read_package_dir(dir: &Path) -> Result<Package, HostError> {
    let manifest_toml = fs::read_to_string(dir.join("plugin.toml"))
        .or_else(|_| fs::read_to_string(dir.join("manifest.toml")))
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let manifest = parse_manifest(&manifest_toml)?;
    let component_name = manifest
        .component
        .clone()
        .unwrap_or_else(|| "component.wasm".into());
    let component = fs::read(dir.join(&component_name))
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    package_from_parts(
        &manifest_toml,
        component,
        "file",
        dir.display().to_string(),
        false,
    )
}

pub fn package_from_parts(
    manifest_toml: &str,
    component: Vec<u8>,
    source_kind: &'static str,
    source_ref: String,
    bundled: bool,
) -> Result<Package, HostError> {
    let manifest = parse_manifest(manifest_toml)?;
    if component.is_empty() {
        return Err(HostError::new("invalid_package", "component.wasm is empty"));
    }
    Ok(Package {
        manifest,
        manifest_toml: manifest_toml.to_string(),
        component,
        source_kind,
        source_ref,
        bundled,
    })
}

pub fn digest_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn resolve_source(source: &str) -> Result<Package, HostError> {
    let source = source.trim();
    if source == "ecom.tax" || source == "bundled:ecom.tax" {
        return bundled_package("ecom.tax");
    }
    if source == "ecom.payments" || source == "bundled:ecom.payments" {
        return bundled_package("ecom.payments");
    }
    let path = PathBuf::from(source);
    if path.is_dir() {
        return read_package_dir(&path);
    }
    Err(HostError::new(
        "invalid_package",
        format!("unsupported plugin source {source}"),
    ))
}
