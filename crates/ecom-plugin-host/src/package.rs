use crate::error::HostError;
use crate::manifest::{Manifest, parse_manifest};
use base64::Engine;
use ecom_db::Pool;
use ecom_kernel::network::is_public;
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::Url;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub const BUNDLED_TAX_MANIFEST: &str = include_str!("../../../plugins/ecom.tax/plugin.toml");
pub const BUNDLED_TAX_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/ecom.tax/component.wasm"));
pub const BUNDLED_PAYMENTS_MANIFEST: &str =
    include_str!("../../../plugins/ecom.payments/plugin.toml");
pub const BUNDLED_PAYMENTS_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/ecom.payments/component.wasm"));
/// Payment guest used by lifecycle tests to tell two versions apart.
pub const FIXTURE_PAYMENT_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm"));
/// Email guest used to tell a concurrent successor install from a payment guest.
pub const FIXTURE_EMAIL_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm"));
/// Extension guest used by host tests for the public points.
pub const FIXTURE_EXTENSION_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/extension-points/component.wasm"));
/// Hook-only guest that exports lifecycle and hook.
pub const FIXTURE_HOOK_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/extension-hook/component.wasm"));
pub const FIXTURE_TRAP_HOOK_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-hook/component.wasm"));
pub const FIXTURE_TRAP_JOB_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-job/component.wasm"));
pub const FIXTURE_TRAP_DELIVERY_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-delivery/component.wasm"));
pub const FIXTURE_TRAP_PAYMENT_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-payment/component.wasm"));
pub const FIXTURE_TRAP_CALCULATOR_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-calculator/component.wasm"));
pub const FIXTURE_TRAP_CHECKOUT_WASM: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trap-checkout/component.wasm"));
pub const DESK_WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/acme.desk/component.wasm"));
pub const DESK_MANIFEST: &str = include_str!("../../../plugins/acme.desk/plugin.toml");

const MAX_COMPRESSED: u64 = 64 * 1024 * 1024;
const MAX_UNCOMPRESSED: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_COMPONENT: u64 = 32 * 1024 * 1024;
const OCI_ARTIFACT: &str = "application/vnd.ecom.plugin.v1";
const OCI_LAYER: &str = "application/vnd.ecom.plugin.package.v1+tar+zstd";

#[derive(Debug, Clone)]
pub struct Package {
    pub manifest: Manifest,
    pub manifest_toml: String,
    pub component: Vec<u8>,
    pub source_kind: &'static str,
    pub source_ref: String,
    pub bundled: bool,
    /// SHA-256 of `CHECKSUMS` for a signed archive. Bundled and directory packages leave this empty.
    pub digest: Option<String>,
    pub archive: Option<Vec<u8>>,
    pub publisher_key_id: Option<String>,
    /// Numbered TOML migrations shipped with the package, in apply order.
    pub migrations: Vec<(String, String)>,
}

/// One plugin compiled into this binary.
pub struct BundledPlugin {
    pub id: &'static str,
    pub manifest: &'static str,
    pub component: &'static [u8],
}

pub const BUNDLED_PLUGINS: &[BundledPlugin] = &[
    BundledPlugin {
        id: "ecom.tax",
        manifest: BUNDLED_TAX_MANIFEST,
        component: BUNDLED_TAX_WASM,
    },
    BundledPlugin {
        id: "ecom.payments",
        manifest: BUNDLED_PAYMENTS_MANIFEST,
        component: BUNDLED_PAYMENTS_WASM,
    },
    BundledPlugin {
        id: "ecom.shipping",
        manifest: include_str!("../../../plugins/ecom.shipping/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.shipping/component.wasm")),
    },
    BundledPlugin {
        id: "ecom.stripe",
        manifest: include_str!("../../../plugins/ecom.stripe/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.stripe/component.wasm")),
    },
    BundledPlugin {
        id: "ecom.email",
        manifest: include_str!("../../../plugins/ecom.email/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.email/component.wasm")),
    },
    BundledPlugin {
        id: "ecom.pricing",
        manifest: include_str!("../../../plugins/ecom.pricing/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.pricing/component.wasm")),
    },
    BundledPlugin {
        id: "ecom.inventory",
        manifest: include_str!("../../../plugins/ecom.inventory/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.inventory/component.wasm")),
    },
    BundledPlugin {
        id: "ecom.search",
        manifest: include_str!("../../../plugins/ecom.search/plugin.toml"),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/ecom.search/component.wasm")),
    },
];

/// The bundled plugin an install source names, with or without the `bundled:` prefix.
pub fn bundled_source(source: &str) -> Option<&'static BundledPlugin> {
    let source = source.trim();
    let id = source.strip_prefix("bundled:").unwrap_or(source);
    BUNDLED_PLUGINS.iter().find(|plugin| plugin.id == id)
}

pub fn bundled_package(id: &str) -> Result<Package, HostError> {
    let plugin = BUNDLED_PLUGINS
        .iter()
        .find(|plugin| plugin.id == id)
        .ok_or_else(|| {
            HostError::new("invalid_package", format!("unknown bundled package {id}"))
        })?;
    package_from_parts(
        plugin.manifest,
        plugin.component.to_vec(),
        "bundled",
        format!("bundled:{id}"),
        true,
    )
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
    let mut package = package_from_parts(
        &manifest_toml,
        component,
        "file",
        dir.display().to_string(),
        false,
    )?;
    package.migrations = read_migration_dir(dir)?;
    Ok(package)
}

fn read_migration_dir(dir: &Path) -> Result<Vec<(String, String)>, HostError> {
    let migrations = dir.join("migrations");
    if !migrations.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in
        fs::read_dir(&migrations).map_err(|e| HostError::new("invalid_package", e.to_string()))?
    {
        let entry = entry.map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".toml") {
            let source = fs::read_to_string(entry.path())
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            files.push((name, source));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    check_migration_numbers(&files)?;
    Ok(files)
}

fn check_migration_numbers(files: &[(String, String)]) -> Result<(), HostError> {
    for (index, (name, _)) in files.iter().enumerate() {
        let expected = format!("{:04}_", index + 1);
        let numbered = name.len() > 9
            && name.as_bytes().get(4) == Some(&b'_')
            && name.ends_with(".toml")
            && name.as_bytes()[..4].iter().all(u8::is_ascii_digit);
        if !numbered || !name.starts_with(&expected) {
            return Err(HostError::new(
                "invalid_package",
                "plugin migrations must be numbered without gaps",
            ));
        }
    }
    Ok(())
}

fn migrations_from_files(
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<(String, String)>, HostError> {
    let mut out = Vec::new();
    for (path, bytes) in files {
        let Some(name) = path.strip_prefix("migrations/") else {
            continue;
        };
        if name.contains('/') || !name.ends_with(".toml") {
            continue;
        }
        let source = String::from_utf8(bytes.clone())
            .map_err(|_| HostError::new("invalid_package", "plugin migration is not UTF-8"))?;
        out.push((name.to_string(), source));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    check_migration_numbers(&out)?;
    Ok(out)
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
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    })
}

pub(crate) fn archive_migrations(bytes: &[u8]) -> Result<Vec<(String, String)>, HostError> {
    let opened = open_archive(bytes)?;
    migrations_from_files(&opened.files)
}

pub(crate) fn archive_component(
    bytes: &[u8],
    component_name: &str,
) -> Result<(String, Vec<u8>), HostError> {
    let opened = open_archive(bytes)?;
    let component = opened
        .files
        .get(component_name)
        .cloned()
        .ok_or_else(|| HostError::new("invalid_package", "component is missing"))?;
    Ok((opened.digest, component))
}

/// Packs a signed `.ecompkg`: sorted ustar entries, `CHECKSUMS`, then `SIGNATURE`.
pub fn pack_signed_archive(
    files: &BTreeMap<String, Vec<u8>>,
    publisher: &str,
    key_id: &str,
    secret: &[u8; 32],
) -> Result<Vec<u8>, HostError> {
    if files.contains_key("CHECKSUMS") || files.contains_key("SIGNATURE") {
        return Err(HostError::new(
            "invalid_package",
            "package files must not include CHECKSUMS or SIGNATURE",
        ));
    }
    let checksums = files
        .iter()
        .map(|(path, data)| format!("{}  {path}\n", digest_hex(data)))
        .collect::<String>();
    let digest = format!("sha256:{}", digest_hex(checksums.as_bytes()));
    let message = format!("ecom-plugin-v1\n{publisher}\n{key_id}\n{digest}");
    let signing = ed25519_dalek::SigningKey::from_bytes(secret);
    let signature = ed25519_dalek::Signer::sign(&signing, message.as_bytes());
    let envelope = serde_json::json!({
        "alg": "ed25519",
        "key_id": key_id,
        "publisher": publisher,
        "digest": digest,
        "signature": base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    })
    .to_string()
    .into_bytes();
    let mut entries: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(name, data)| (name.clone(), data.clone()))
        .collect();
    entries.push(("CHECKSUMS".into(), checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), envelope));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    pack_ustar(&entries)
}

/// Reads one regular file from a signed or unsigned archive.
pub fn archive_file(bytes: &[u8], path: &str) -> Result<Option<Vec<u8>>, HostError> {
    Ok(open_archive(bytes)?.files.get(path).cloned())
}

fn pack_ustar(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, HostError> {
    let mut tar = Vec::new();
    for (name, data) in entries {
        if name.len() > 100 {
            return Err(HostError::new(
                "invalid_package",
                "archive path is longer than 100 bytes",
            ));
        }
        tar.extend_from_slice(&ustar_header(name, data.len()));
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat_n(0, pad));
    }
    tar.extend_from_slice(&[0u8; 1024]);
    zstd::encode_all(tar.as_slice(), 0).map_err(|e| HostError::new("invalid_package", e.to_string()))
}

fn ustar_header(name: &str, size: usize) -> [u8; 512] {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_field = format!("{size:011o}\0");
    header[124..136].copy_from_slice(size_field.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
    let chk = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(chk.as_bytes());
    header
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
    if let Some(plugin) = bundled_source(source) {
        return bundled_package(plugin.id);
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

/// Bytes fetched for one install source, before signature checks.
pub enum FetchedSource {
    Directory(Package),
    Archive {
        bytes: Vec<u8>,
        source_kind: &'static str,
        source_ref: String,
    },
}

#[derive(Debug, Clone)]
pub struct TrustedKey {
    pub publisher: String,
    pub key_id: String,
    pub public_key: Vec<u8>,
}

struct OpenedArchive {
    files: BTreeMap<String, Vec<u8>>,
    digest: String,
    signature: Option<SignatureEnvelope>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureEnvelope {
    alg: String,
    key_id: String,
    publisher: String,
    digest: String,
    signature: String,
}

struct FetchPermit {
    #[cfg(feature = "test-fetch")]
    loopback: bool,
    #[cfg(feature = "test-fetch")]
    roots: Vec<Vec<u8>>,
}

static FETCH_PERMIT: Mutex<FetchPermit> = Mutex::new(FetchPermit {
    #[cfg(feature = "test-fetch")]
    loopback: false,
    #[cfg(feature = "test-fetch")]
    roots: Vec::new(),
});

/// Test-only: lets a test process fetch a package from a loopback HTTPS server.
/// Production builds omit this function.
#[cfg(feature = "test-fetch")]
pub fn permit_loopback_package_fetch(root_pem: &[u8]) {
    let mut permit = FETCH_PERMIT.lock().expect("package fetch permit");
    permit.loopback = true;
    permit.roots = vec![root_pem.to_vec()];
}

pub fn read_archive_file(path: &Path) -> Result<Vec<u8>, HostError> {
    let meta = fs::metadata(path).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if meta.len() > MAX_COMPRESSED {
        return Err(HostError::new(
            "invalid_package",
            "archive exceeds the compressed size limit",
        ));
    }
    fs::read(path).map_err(|e| HostError::new("invalid_package", e.to_string()))
}

pub async fn fetch_source(source: &str) -> Result<FetchedSource, HostError> {
    let source = source.trim();
    if source.starts_with("https://") {
        let bytes = fetch_https(source).await?;
        return Ok(FetchedSource::Archive {
            bytes,
            source_kind: "url",
            source_ref: source.to_string(),
        });
    }
    if source.starts_with("http://") {
        return Err(HostError::new(
            "invalid_package",
            "package URL must use HTTPS",
        ));
    }
    if let Some(reference) = source.strip_prefix("oci://") {
        let (bytes, digest) = fetch_oci(reference).await?;
        return Ok(FetchedSource::Archive {
            bytes,
            source_kind: "oci",
            source_ref: digest,
        });
    }
    let path = PathBuf::from(source);
    if path.is_dir() {
        return Ok(FetchedSource::Directory(read_package_dir(&path)?));
    }
    if path.is_file() {
        return Ok(FetchedSource::Archive {
            bytes: read_archive_file(&path)?,
            source_kind: "file",
            source_ref: path.display().to_string(),
        });
    }
    Err(HostError::new(
        "invalid_package",
        format!("unsupported plugin source {source}"),
    ))
}

pub fn archive_is_signed(bytes: &[u8]) -> Result<bool, HostError> {
    Ok(open_archive(bytes)?.signature.is_some())
}

pub fn open_unsigned_archive(
    bytes: &[u8],
    source_kind: &'static str,
    source_ref: String,
) -> Result<Package, HostError> {
    let opened = open_archive(bytes)?;
    if opened.signature.is_some() {
        return Err(HostError::new(
            "invalid_package",
            "signed archives use the signed install path",
        ));
    }
    package_from_archive(opened, bytes, source_kind, source_ref, None)
}

pub async fn verify_signed_archive(
    pool: &Pool,
    bytes: &[u8],
    source_kind: &'static str,
    source_ref: String,
) -> Result<Package, HostError> {
    let opened = open_archive(bytes)?;
    let envelope = opened
        .signature
        .as_ref()
        .ok_or_else(|| HostError::new("untrusted_publisher", "package has no SIGNATURE"))?;
    if envelope.publisher == "ecom" {
        return Err(HostError::new(
            "untrusted_publisher",
            "publisher ecom is reserved for bundled plugins",
        ));
    }
    let key = active_publisher_key(pool, &envelope.key_id).await?;
    if key.publisher != envelope.publisher {
        return Err(HostError::new(
            "untrusted_publisher",
            "publisher key does not match the signature envelope",
        ));
    }
    if envelope.alg != "ed25519" {
        return Err(HostError::new(
            "bad_signature",
            "signature algorithm must be ed25519",
        ));
    }
    let expected = format!("sha256:{}", opened.digest);
    if envelope.digest != expected {
        return Err(HostError::new(
            "invalid_package",
            "signature digest does not match CHECKSUMS",
        ));
    }
    let public =
        VerifyingKey::from_bytes(key.bytes.as_slice().try_into().map_err(|_| {
            HostError::new("untrusted_publisher", "publisher key must be 32 bytes")
        })?)
        .map_err(|_| HostError::new("untrusted_publisher", "publisher key is not Ed25519"))?;
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .decode(envelope.signature.trim())
        .map_err(|_| HostError::new("bad_signature", "signature is not valid base64"))?;
    let signature = Signature::from_slice(&signature_bytes)
        .map_err(|_| HostError::new("bad_signature", "signature is not Ed25519"))?;
    let message = format!(
        "ecom-plugin-v1\n{}\n{}\n{}",
        envelope.publisher, envelope.key_id, envelope.digest
    );
    public
        .verify_strict(message.as_bytes(), &signature)
        .map_err(|_| HostError::new("bad_signature", "package signature is not valid"))?;
    let publisher = envelope.publisher.clone();
    let key_id = envelope.key_id.clone();
    let package = package_from_archive(opened, bytes, source_kind, source_ref, Some(key_id))?;
    if !package.manifest.id.starts_with(&format!("{publisher}.")) {
        return Err(HostError::new(
            "untrusted_publisher",
            "manifest id must start with the publisher prefix",
        ));
    }
    require_same_publisher(pool, &package.manifest.id, &publisher).await?;
    Ok(package)
}

pub async fn load_trusted_keys(pool: &Pool, keys: &[TrustedKey]) -> Result<(), HostError> {
    for key in keys {
        if key.publisher == "ecom" {
            return Err(HostError::new(
                "untrusted_publisher",
                "publisher ecom is reserved for bundled plugins",
            ));
        }
        if key.public_key.len() != 32 {
            return Err(HostError::new(
                "invalid_package",
                "trusted publisher key must be 32 bytes",
            ));
        }
        upsert_publisher_key(pool, key).await?;
    }
    Ok(())
}

pub fn store_archive(package: &Package, cache_dir: Option<&Path>) -> Result<(), HostError> {
    let (Some(dir), Some(archive), Some(digest)) =
        (cache_dir, package.archive.as_ref(), package.digest.as_ref())
    else {
        return Ok(());
    };
    require_plugin_id(&package.manifest.id)?;
    if package.manifest.version.contains(['/', '\\'])
        || package.manifest.version.split('.').any(|part| part == "..")
        || !digest.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(HostError::new(
            "invalid_package",
            "cache path contains an unsafe segment",
        ));
    }
    fs::create_dir_all(dir).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let root = dir
        .canonicalize()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let parent = root
        .join("plugins")
        .join(&package.manifest.id)
        .join(&package.manifest.version);
    fs::create_dir_all(&parent).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let parent = parent
        .canonicalize()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !parent.starts_with(&root) {
        return Err(HostError::new(
            "invalid_package",
            "cache path leaves plugins.cache_dir",
        ));
    }
    let path = parent.join(format!("{digest}.ecompkg"));
    fs::write(path, archive).map_err(|e| HostError::new("invalid_package", e.to_string()))
}

fn package_from_archive(
    opened: OpenedArchive,
    bytes: &[u8],
    source_kind: &'static str,
    source_ref: String,
    publisher_key_id: Option<String>,
) -> Result<Package, HostError> {
    let manifest_toml = String::from_utf8(
        opened
            .files
            .get("manifest.toml")
            .cloned()
            .ok_or_else(|| HostError::new("invalid_package", "manifest.toml is required"))?,
    )
    .map_err(|_| HostError::new("invalid_package", "manifest.toml is not UTF-8"))?;
    let manifest = parse_manifest(&manifest_toml)?;
    let component_name = manifest
        .component
        .clone()
        .unwrap_or_else(|| "component.wasm".into());
    let component = opened
        .files
        .get(&component_name)
        .cloned()
        .ok_or_else(|| HostError::new("invalid_package", "component is missing"))?;
    if component.is_empty() {
        return Err(HostError::new("invalid_package", "component.wasm is empty"));
    }
    let migrations = migrations_from_files(&opened.files)?;
    Ok(Package {
        manifest,
        manifest_toml,
        component,
        source_kind,
        source_ref,
        bundled: false,
        digest: Some(opened.digest),
        archive: Some(bytes.to_vec()),
        publisher_key_id,
        migrations,
    })
}

fn open_archive(bytes: &[u8]) -> Result<OpenedArchive, HostError> {
    if bytes.len() as u64 > MAX_COMPRESSED {
        return Err(HostError::new(
            "invalid_package",
            "archive exceeds the compressed size limit",
        ));
    }
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(bytes))
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let mut limited = decoder.take(MAX_UNCOMPRESSED + 1);
    let mut tar_bytes = Vec::new();
    limited
        .read_to_end(&mut tar_bytes)
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if tar_bytes.len() as u64 > MAX_UNCOMPRESSED {
        return Err(HostError::new(
            "invalid_package",
            "archive exceeds the uncompressed size limit",
        ));
    }
    let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
    let mut files = BTreeMap::new();
    let mut last_path: Option<String> = None;
    let mut entries = 0usize;
    for entry in archive
        .entries()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
    {
        let mut entry = entry.map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(HostError::new(
                "invalid_package",
                "archive exceeds the entry limit",
            ));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink()
            || kind.is_hard_link()
            || kind.is_character_special()
            || kind.is_block_special()
            || kind.is_fifo()
        {
            return Err(HostError::new(
                "invalid_package",
                "archive entries must be regular files",
            ));
        }
        if !kind.is_file() {
            return Err(HostError::new(
                "invalid_package",
                "archive entries must be regular files",
            ));
        }
        let path = entry
            .path()
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        check_archive_path(&path)?;
        if last_path
            .as_ref()
            .is_some_and(|prev| path.as_str() <= prev.as_str())
        {
            return Err(HostError::new(
                "invalid_package",
                "archive paths must be sorted",
            ));
        }
        last_path = Some(path.clone());
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        files.insert(path, data);
    }
    let checksums = files
        .remove("CHECKSUMS")
        .ok_or_else(|| HostError::new("invalid_package", "CHECKSUMS is required"))?;
    let signature = match files.remove("SIGNATURE") {
        Some(raw) => Some(
            serde_json::from_slice(&raw)
                .map_err(|e| HostError::new("bad_signature", e.to_string()))?,
        ),
        None => None,
    };
    verify_checksums(&files, &checksums)?;
    let opened = OpenedArchive {
        digest: digest_hex(&checksums),
        files,
        signature,
    };
    check_named_component(&opened)?;
    Ok(opened)
}

fn check_named_component(opened: &OpenedArchive) -> Result<(), HostError> {
    let Some(manifest_toml) = opened.files.get("manifest.toml") else {
        return Ok(());
    };
    let Ok(text) = std::str::from_utf8(manifest_toml) else {
        return Ok(());
    };
    let Ok(manifest) = parse_manifest(text) else {
        return Ok(());
    };
    require_plugin_id(&manifest.id)?;
    let component_name = manifest
        .component
        .clone()
        .unwrap_or_else(|| "component.wasm".into());
    if let Some(component) = opened.files.get(&component_name)
        && component.len() as u64 > MAX_COMPONENT
    {
        return Err(HostError::new(
            "invalid_package",
            "component exceeds the size limit",
        ));
    }
    Ok(())
}

fn require_plugin_id(id: &str) -> Result<(), HostError> {
    let Some((publisher, name)) = id.split_once('.') else {
        return Err(HostError::new(
            "invalid_manifest",
            "plugin id must be publisher.name",
        ));
    };
    if name.contains('.') || !id_segment(publisher) || !id_segment(name) {
        return Err(HostError::new(
            "invalid_manifest",
            "plugin id must match the design pattern",
        ));
    }
    Ok(())
}

fn id_segment(part: &str) -> bool {
    let mut chars = part.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    (1..=30).contains(&rest.len())
        && rest
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
}

fn check_archive_path(path: &str) -> Result<(), HostError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(HostError::new(
            "invalid_package",
            "archive path is not a safe relative path",
        ));
    }
    Ok(())
}

fn verify_checksums(files: &BTreeMap<String, Vec<u8>>, checksums: &[u8]) -> Result<(), HostError> {
    let text = std::str::from_utf8(checksums)
        .map_err(|_| HostError::new("invalid_package", "CHECKSUMS is not UTF-8"))?;
    let mut listed = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (hash, path) = line.split_once("  ").ok_or_else(|| {
            HostError::new(
                "invalid_package",
                "CHECKSUMS line must be '<sha256>  <path>'",
            )
        })?;
        if listed.insert(path.to_string(), hash.to_string()).is_some() {
            return Err(HostError::new(
                "invalid_package",
                "CHECKSUMS lists a path twice",
            ));
        }
    }
    if listed.len() != files.len() {
        return Err(HostError::new(
            "invalid_package",
            "CHECKSUMS does not match the archive files",
        ));
    }
    for (path, data) in files {
        let expected = listed.get(path).ok_or_else(|| {
            HostError::new("invalid_package", format!("CHECKSUMS is missing {path}"))
        })?;
        if digest_hex(data) != *expected {
            return Err(HostError::new(
                "invalid_package",
                format!("checksum mismatch for {path}"),
            ));
        }
    }
    Ok(())
}

struct PublisherKey {
    publisher: String,
    bytes: Vec<u8>,
}

async fn active_publisher_key(pool: &Pool, key_id: &str) -> Result<PublisherKey, HostError> {
    let tx = pool.begin_global().await?;
    let (backend, sql) = match pool.dialect() {
        ecom_db::Dialect::Postgres => (
            DatabaseBackend::Postgres,
            "SELECT publisher, public_key, status, \
             (expires_at IS NOT NULL AND expires_at <= now()) AS expired \
             FROM plugin_publisher_keys WHERE key_id = $1",
        ),
        ecom_db::Dialect::Sqlite => (
            DatabaseBackend::Sqlite,
            "SELECT publisher, public_key, status, \
             CASE WHEN expires_at IS NOT NULL AND expires_at <= datetime('now') THEN 1 ELSE 0 END AS expired \
             FROM plugin_publisher_keys WHERE key_id = ?",
        ),
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [key_id.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    tx.rollback().await?;
    let Some(row) = row else {
        return Err(HostError::new(
            "untrusted_publisher",
            format!("unknown publisher key {key_id}"),
        ));
    };
    let status: String = row
        .try_get("", "status")
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if status != "active" {
        return Err(HostError::new(
            "untrusted_publisher",
            "publisher key is not active",
        ));
    }
    let expired = match pool.dialect() {
        ecom_db::Dialect::Sqlite => {
            row.try_get::<i32>("", "expired")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                != 0
        }
        ecom_db::Dialect::Postgres => row
            .try_get::<bool>("", "expired")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    };
    if expired {
        return Err(HostError::new(
            "untrusted_publisher",
            "publisher key has expired",
        ));
    }
    Ok(PublisherKey {
        publisher: row
            .try_get("", "publisher")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        bytes: row
            .try_get("", "public_key")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    })
}

async fn require_same_publisher(
    pool: &Pool,
    plugin_id: &str,
    publisher: &str,
) -> Result<(), HostError> {
    let tx = pool.begin_global().await?;
    let (backend, sql) = match pool.dialect() {
        ecom_db::Dialect::Postgres => (
            DatabaseBackend::Postgres,
            "SELECT publisher FROM plugin_installations WHERE key = $1",
        ),
        ecom_db::Dialect::Sqlite => (
            DatabaseBackend::Sqlite,
            "SELECT publisher FROM plugin_installations WHERE key = ?",
        ),
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin_id.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    tx.rollback().await?;
    if let Some(row) = row {
        let installed: String = row
            .try_get("", "publisher")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if installed != publisher {
            return Err(HostError::new(
                "untrusted_publisher",
                "upgrade must keep the installed publisher",
            ));
        }
    }
    Ok(())
}

async fn upsert_publisher_key(pool: &Pool, key: &TrustedKey) -> Result<(), HostError> {
    let tx = pool.begin_global().await?;
    let id = Uuid::now_v7();
    match pool.dialect() {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO plugin_publisher_keys \
                     (id, publisher, key_id, public_key, status, added_by, created_at, updated_at) \
                     VALUES ($1::uuid, $2, $3, $4, 'active', 'startup', now(), now()) \
                     ON CONFLICT (key_id) DO UPDATE SET publisher = EXCLUDED.publisher, \
                     public_key = EXCLUDED.public_key, status = 'active', updated_at = now()",
                    [
                        id.to_string().into(),
                        key.publisher.clone().into(),
                        key.key_id.clone().into(),
                        key.public_key.clone().into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
        ecom_db::Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO plugin_publisher_keys \
                     (id, publisher, key_id, public_key, status, added_by, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'active', 'startup', datetime('now'), datetime('now')) \
                     ON CONFLICT(key_id) DO UPDATE SET publisher = excluded.publisher, \
                     public_key = excluded.public_key, status = 'active', updated_at = datetime('now')",
                    [
                        id.as_bytes().to_vec().into(),
                        key.publisher.clone().into(),
                        key.key_id.clone().into(),
                        key.public_key.clone().into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn fetch_https(url: &str) -> Result<Vec<u8>, HostError> {
    let parsed =
        Url::parse(url).map_err(|_| HostError::new("invalid_package", "package URL is invalid"))?;
    if parsed.scheme() != "https" {
        return Err(HostError::new(
            "invalid_package",
            "package URL must use HTTPS",
        ));
    }
    let (client, request_url) = fetch_client(&parsed).await?;
    let response = client
        .get(request_url)
        .send()
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !response.status().is_success() {
        return Err(HostError::new(
            "invalid_package",
            format!("package URL returned {}", response.status()),
        ));
    }
    read_limited(response).await
}

async fn fetch_oci(reference: &str) -> Result<(Vec<u8>, String), HostError> {
    let (registry, name, tag) = parse_oci(reference)?;
    let manifest_url = format!("https://{registry}/v2/{name}/manifests/{tag}");
    let parsed = Url::parse(&manifest_url)
        .map_err(|_| HostError::new("invalid_package", "OCI reference is invalid"))?;
    let (client, request_url) = fetch_client(&parsed).await?;
    let response = client
        .get(request_url)
        .header(
            "Accept",
            "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json",
        )
        .send()
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !response.status().is_success() {
        return Err(HostError::new(
            "invalid_package",
            format!("OCI manifest returned {}", response.status()),
        ));
    }
    let header_digest = response
        .headers()
        .get("docker-content-digest")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            HostError::new(
                "invalid_package",
                "OCI manifest response omitted Docker-Content-Digest",
            )
        })?;
    let manifest_bytes = read_limited(response).await?;
    let manifest_digest = format!("sha256:{}", digest_hex(&manifest_bytes));
    if header_digest != manifest_digest {
        return Err(HostError::new(
            "invalid_package",
            "OCI manifest digest does not match the manifest body",
        ));
    }
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let artifact = manifest
        .get("artifactType")
        .and_then(|value| value.as_str())
        .or_else(|| {
            manifest
                .pointer("/config/mediaType")
                .and_then(|value| value.as_str())
        });
    if artifact != Some(OCI_ARTIFACT) {
        return Err(HostError::new(
            "invalid_package",
            "OCI artifact type must be application/vnd.ecom.plugin.v1",
        ));
    }
    let layers = manifest
        .get("layers")
        .and_then(|value| value.as_array())
        .ok_or_else(|| HostError::new("invalid_package", "OCI manifest has no layers"))?;
    if layers.len() != 1 {
        return Err(HostError::new(
            "invalid_package",
            "OCI plugin manifest must have one layer",
        ));
    }
    let layer = &layers[0];
    if layer.get("mediaType").and_then(|value| value.as_str()) != Some(OCI_LAYER) {
        return Err(HostError::new(
            "invalid_package",
            "OCI layer type must be application/vnd.ecom.plugin.package.v1+tar+zstd",
        ));
    }
    let blob = layer
        .get("digest")
        .and_then(|value| value.as_str())
        .ok_or_else(|| HostError::new("invalid_package", "OCI layer has no digest"))?;
    let blob_url = format!("https://{registry}/v2/{name}/blobs/{blob}");
    let blob_parsed = Url::parse(&blob_url)
        .map_err(|_| HostError::new("invalid_package", "OCI blob URL is invalid"))?;
    let (client, request_url) = fetch_client(&blob_parsed).await?;
    let response = client
        .get(request_url)
        .send()
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if !response.status().is_success() {
        return Err(HostError::new(
            "invalid_package",
            format!("OCI blob returned {}", response.status()),
        ));
    }
    let bytes = read_limited(response).await?;
    let blob_digest = format!("sha256:{}", digest_hex(&bytes));
    if blob_digest != blob {
        return Err(HostError::new(
            "invalid_package",
            "OCI blob digest does not match the layer digest",
        ));
    }
    Ok((bytes, manifest_digest))
}

fn parse_oci(reference: &str) -> Result<(String, String, String), HostError> {
    let (name, tag) = reference
        .rsplit_once(':')
        .ok_or_else(|| HostError::new("invalid_package", "OCI reference needs a tag"))?;
    let (registry, repo) = name
        .split_once('/')
        .ok_or_else(|| HostError::new("invalid_package", "OCI reference needs a repository"))?;
    if registry.is_empty() || repo.is_empty() || tag.is_empty() || tag.contains('/') {
        return Err(HostError::new(
            "invalid_package",
            "OCI reference is invalid",
        ));
    }
    Ok((registry.to_string(), repo.to_string(), tag.to_string()))
}

async fn fetch_client(url: &Url) -> Result<(reqwest::Client, Url), HostError> {
    let host = url
        .host_str()
        .ok_or_else(|| HostError::new("invalid_package", "package URL needs a host"))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = match host.parse() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| HostError::new("invalid_package", "package host could not be resolved"))?
            .collect(),
    };
    if addrs.is_empty() {
        return Err(HostError::new(
            "invalid_package",
            "package host could not be resolved",
        ));
    }
    let permit = FETCH_PERMIT.lock().expect("package fetch permit");
    #[cfg(feature = "test-fetch")]
    let loopback_ok = permit.loopback && addrs.iter().all(|addr| addr.ip().is_loopback());
    #[cfg(not(feature = "test-fetch"))]
    let loopback_ok = false;
    if !loopback_ok && addrs.iter().any(|addr| !is_public(addr.ip())) {
        return Err(HostError::new(
            "invalid_package",
            "package host resolved to a private address",
        ));
    }
    let builder = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addrs);
    #[cfg(feature = "test-fetch")]
    let mut builder = builder;
    #[cfg(feature = "test-fetch")]
    for pem in &permit.roots {
        let cert = reqwest::Certificate::from_pem(pem)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        builder = builder.add_root_certificate(cert);
    }
    drop(permit);
    let client = builder
        .build()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok((client, url.clone()))
}

async fn read_limited(mut response: reqwest::Response) -> Result<Vec<u8>, HostError> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_COMPRESSED)
    {
        return Err(HostError::new(
            "invalid_package",
            "archive exceeds the compressed size limit",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
    {
        let next = bytes.len() as u64 + chunk.len() as u64;
        if next > MAX_COMPRESSED {
            return Err(HostError::new(
                "invalid_package",
                "archive exceeds the compressed size limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
