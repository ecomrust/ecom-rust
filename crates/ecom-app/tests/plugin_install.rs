use base64::Engine;
use ecom_plugin_host::{BUNDLED_TAX_WASM, digest_hex, permit_loopback_package_fetch};
use ecom_test_support::TestDb;
use ed25519_dalek::{Signer, SigningKey};
use sea_orm::{ConnectionTrait, Statement};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

fn fixture_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn signed_manifest() -> String {
    "id = \"acme.fixture\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Fixture\"\ncomponent = \"component.wasm\"\n"
        .into()
}

fn checksum_text(files: &BTreeMap<String, Vec<u8>>) -> String {
    files
        .iter()
        .map(|(path, data)| format!("{}  {path}\n", digest_hex(data)))
        .collect()
}

fn sign_envelope(key: &SigningKey, checksums: &str) -> Vec<u8> {
    let digest = format!("sha256:{}", digest_hex(checksums.as_bytes()));
    let message = format!("ecom-plugin-v1\nacme\nacme-2026-01\n{digest}");
    let signature = key.sign(message.as_bytes());
    serde_json::json!({
        "alg": "ed25519",
        "key_id": "acme-2026-01",
        "publisher": "acme",
        "digest": digest,
        "signature": base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    })
    .to_string()
    .into_bytes()
}

fn ustar_header(name: &str, size: usize, typeflag: u8) -> [u8; 512] {
    let mut header = [0u8; 512];
    header[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_field = format!("{size:011o}\0");
    header[124..136].copy_from_slice(size_field.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
    let chk = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(chk.as_bytes());
    header
}

fn pack_ustar(entries: &[(String, u8, Vec<u8>)]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, kind, data) in entries {
        tar.extend_from_slice(&ustar_header(name, data.len(), *kind));
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat(0).take(pad));
    }
    tar.extend_from_slice(&[0u8; 1024]);
    zstd::encode_all(tar.as_slice(), 0).expect("zstd")
}

fn signed_ecompkg() -> Vec<u8> {
    let key = fixture_signing_key();
    let mut files = BTreeMap::new();
    files.insert("component.wasm".into(), BUNDLED_TAX_WASM.to_vec());
    files.insert("manifest.toml".into(), signed_manifest().into_bytes());
    let checksums = checksum_text(&files);
    let signature = sign_envelope(&key, &checksums);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), b'0', signature));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    pack_ustar(&entries)
}

fn unsigned_ecompkg() -> Vec<u8> {
    let mut files = BTreeMap::new();
    files.insert("component.wasm".into(), BUNDLED_TAX_WASM.to_vec());
    files.insert("manifest.toml".into(), signed_manifest().into_bytes());
    let checksums = checksum_text(&files);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    pack_ustar(&entries)
}

fn write_temp(name: &str, bytes: &[u8]) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("{name}-{}-{}", std::process::id(), Uuid::now_v7()));
    fs::write(&path, bytes).unwrap();
    path
}

fn trusted_key_env() -> String {
    let key = fixture_signing_key();
    format!(
        "acme:acme-2026-01:{}",
        base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes())
    )
}

fn configure(db: &TestDb, mode: &str, allow_unsigned: bool) {
    unsafe {
        std::env::set_var("ECOM_MODE", mode);
        std::env::set_var("ECOM_DATABASE__URL", db.owner_url());
        std::env::set_var(
            "ECOM_PLUGINS__ALLOW_UNSIGNED",
            if allow_unsigned { "true" } else { "false" },
        );
        std::env::set_var("ECOM_PLUGINS__TRUSTED_KEYS", trusted_key_env());
    }
}

async fn installed_version(db: &TestDb) -> String {
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT v.version AS version FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'acme.fixture'",
        ))
        .await
        .unwrap()
        .expect("installed version");
    row.try_get("", "version").unwrap()
}

async fn oci_digest(db: &TestDb) -> String {
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT source_ref FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'acme.fixture'",
        ))
        .await
        .unwrap()
        .expect("oci source");
    row.try_get("", "source_ref").unwrap()
}

struct TlsServer {
    port: u16,
    cert_pem: String,
}

async fn https_server(archive: Vec<u8>, oci: bool) -> TlsServer {
    https_server_with(archive, oci, false, false).await
}

async fn https_server_with(
    archive: Vec<u8>,
    oci: bool,
    blob_mismatch: bool,
    oversized_stream: bool,
) -> TlsServer {
    https_server_opts(archive, oci, blob_mismatch, oversized_stream, false).await
}

async fn https_server_opts(
    archive: Vec<u8>,
    oci: bool,
    blob_mismatch: bool,
    oversized_stream: bool,
    omit_digest_header: bool,
) -> TlsServer {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .expect("cert");
    let cert_pem = certified.cert.pem();
    let key_pem = certified.key_pair.serialize_pem();
    let mut certs = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
        .unwrap()
        .unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs.drain(..).collect(), key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let blob_digest = format!("sha256:{}", digest_hex(&archive));
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let archive = archive.clone();
            let blob_digest = blob_digest.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = vec![0u8; 4096];
                let n = tls.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                if oversized_stream {
                    let header = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = tls.write_all(header.as_bytes()).await;
                    let chunk = vec![b'x'; 1024 * 1024];
                    for _ in 0..65 {
                        let frame = format!("{:x}\r\n", chunk.len());
                        let _ = tls.write_all(frame.as_bytes()).await;
                        let _ = tls.write_all(&chunk).await;
                        let _ = tls.write_all(b"\r\n").await;
                    }
                    let _ = tls.write_all(b"0\r\n\r\n").await;
                    return;
                }
                let (status, headers, body) = if oci && path.contains("/manifests/") {
                    let manifest = serde_json::json!({
                        "schemaVersion": 2,
                        "artifactType": "application/vnd.ecom.plugin.v1",
                        "layers": [{
                            "mediaType": "application/vnd.ecom.plugin.package.v1+tar+zstd",
                            "digest": blob_digest,
                            "size": archive.len(),
                        }]
                    })
                    .to_string()
                    .into_bytes();
                    let digest = format!("sha256:{}", digest_hex(&manifest));
                    let headers = if omit_digest_header {
                        "Content-Type: application/vnd.oci.image.manifest.v1+json\r\n".to_string()
                    } else {
                        format!(
                            "Docker-Content-Digest: {digest}\r\nContent-Type: application/vnd.oci.image.manifest.v1+json\r\n"
                        )
                    };
                    ("200 OK", headers, manifest)
                } else if oci && path.contains("/blobs/") {
                    let body = if blob_mismatch {
                        b"not-the-declared-blob".to_vec()
                    } else {
                        archive
                    };
                    (
                        "200 OK",
                        "Content-Type: application/octet-stream\r\n".into(),
                        body,
                    )
                } else {
                    (
                        "200 OK",
                        "Content-Type: application/octet-stream\r\n".into(),
                        archive,
                    )
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = tls.write_all(reply.as_bytes()).await;
                let _ = tls.write_all(&body).await;
            });
        }
    });
    TlsServer { port, cert_pem }
}

#[tokio::test]
async fn trusted_keys_load_at_startup() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let config = ecom_app::load_config().unwrap();
    ecom_app::load_publisher_keys(db.db(), &config)
        .await
        .expect("load keys");
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT publisher, key_id, status FROM plugin_publisher_keys",
        ))
        .await
        .unwrap()
        .expect("publisher key");
    assert_eq!(row.try_get::<String>("", "publisher").unwrap(), "acme");
    assert_eq!(row.try_get::<String>("", "key_id").unwrap(), "acme-2026-01");
    assert_eq!(row.try_get::<String>("", "status").unwrap(), "active");

    unsafe {
        std::env::set_var(
            "ECOM_PLUGINS__TRUSTED_KEYS",
            format!(
                "ecom:ecom-1:{}",
                base64::engine::general_purpose::STANDARD
                    .encode(fixture_signing_key().verifying_key().to_bytes())
            ),
        );
    }
    let reserved = ecom_app::load_config().unwrap();
    let err = ecom_app::load_publisher_keys(db.db(), &reserved)
        .await
        .expect_err("publisher ecom reserved");
    assert!(err.to_string().contains("ecom"));
}

#[tokio::test]
async fn file_install_signed() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let path = write_temp("signed.ecompkg", &signed_ecompkg());
    ecom_app::plugin_install(path.to_str().unwrap())
        .await
        .expect("production signed file install");
    assert_eq!(installed_version(&db).await, "1.0.0");
    let _ = fs::remove_file(path);
}

#[tokio::test]
async fn development_signed_file_install_without_unsigned_flag() {
    let db = TestDb::new().await;
    configure(&db, "development", false);
    let path = write_temp("signed-dev.ecompkg", &signed_ecompkg());
    ecom_app::plugin_install(path.to_str().unwrap())
        .await
        .expect("development signed file install");
    assert_eq!(installed_version(&db).await, "1.0.0");
    let _ = fs::remove_file(path);
}

#[tokio::test]
async fn url_install_signed() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let err = ecom_app::plugin_install("https://127.0.0.1/pkg.ecompkg")
        .await
        .expect_err("private address");
    assert!(
        err.to_string().contains("private"),
        "private address must be refused: {err}"
    );
    let archive = signed_ecompkg();
    let server = https_server(archive, false).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let url = format!("https://127.0.0.1:{}/pkg.ecompkg", server.port);
    ecom_app::plugin_install(&url)
        .await
        .expect("production HTTPS URL install");
    assert_eq!(installed_version(&db).await, "1.0.0");
}

#[tokio::test]
async fn oci_install_signed() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let server = https_server(signed_ecompkg(), true).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let source = format!("oci://127.0.0.1:{}/acme/fixture:1.0.0", server.port);
    ecom_app::plugin_install(&source)
        .await
        .expect("production OCI install");
    assert_eq!(installed_version(&db).await, "1.0.0");
    let digest = oci_digest(&db).await;
    assert!(digest.starts_with("sha256:"), "{digest}");
}

#[tokio::test]
async fn oci_records_manifest_digest() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let archive = signed_ecompkg();
    let blob_digest = format!("sha256:{}", digest_hex(&archive));
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "artifactType": "application/vnd.ecom.plugin.v1",
        "layers": [{
            "mediaType": "application/vnd.ecom.plugin.package.v1+tar+zstd",
            "digest": blob_digest,
            "size": archive.len(),
        }]
    })
    .to_string()
    .into_bytes();
    let manifest_digest = format!("sha256:{}", digest_hex(&manifest));
    let server = https_server(archive, true).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let source = format!("oci://127.0.0.1:{}/acme/fixture:1.0.0", server.port);
    ecom_app::plugin_install(&source)
        .await
        .expect("production OCI install");
    let recorded = oci_digest(&db).await;
    assert_eq!(recorded, manifest_digest);
    assert_ne!(recorded, blob_digest);
}

#[tokio::test]
async fn oci_manifest_digest_header_required() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let server = https_server_opts(signed_ecompkg(), true, false, false, true).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let source = format!("oci://127.0.0.1:{}/acme/fixture:1.0.0", server.port);
    let err = ecom_app::plugin_install(&source)
        .await
        .expect_err("missing Docker-Content-Digest");
    assert!(
        err.to_string().contains("Docker-Content-Digest"),
        "OCI manifest without Docker-Content-Digest must be refused: {err}"
    );
}

#[tokio::test]
async fn production_loopback_fetch_refused() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let server = https_server(signed_ecompkg(), false).await;
    let url = format!("https://127.0.0.1:{}/pkg.ecompkg", server.port);
    let err = ecom_app::plugin_install(&url)
        .await
        .expect_err("production loopback");
    assert!(
        err.to_string().contains("private"),
        "production loopback fetch must stay refused: {err}"
    );
}

#[tokio::test]
async fn oci_blob_digest_mismatch_refused() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let server = https_server_with(signed_ecompkg(), true, true, false).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let source = format!("oci://127.0.0.1:{}/acme/fixture:1.0.0", server.port);
    let err = ecom_app::plugin_install(&source)
        .await
        .expect_err("blob digest mismatch");
    assert!(
        err.to_string().contains("blob digest"),
        "OCI blob digest mismatch must be refused: {err}"
    );
}

#[tokio::test]
async fn url_stream_exceeds_compressed_limit_refused() {
    let db = TestDb::new().await;
    configure(&db, "production", false);
    let server = https_server_with(Vec::new(), false, false, true).await;
    permit_loopback_package_fetch(server.cert_pem.as_bytes());
    let url = format!("https://127.0.0.1:{}/pkg.ecompkg", server.port);
    let err = ecom_app::plugin_install(&url)
        .await
        .expect_err("streamed oversized body");
    assert!(
        err.to_string().contains("compressed size limit"),
        "streamed URL body must honor the compressed limit: {err}"
    );
}

#[tokio::test]
async fn production_refuses_unsigned_directory() {
    let db = TestDb::new().await;
    configure(&db, "production", true);
    let dir = std::env::temp_dir().join(format!("ecom-unsigned-dir-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("manifest.toml"), signed_manifest()).unwrap();
    fs::write(dir.join("component.wasm"), BUNDLED_TAX_WASM).unwrap();
    let err = ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect_err("production directory");
    assert!(err.to_string().contains("unsigned"));
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn development_unsigned_requires_flag() {
    let db = TestDb::new().await;
    configure(&db, "development", false);
    let dir = std::env::temp_dir().join(format!("ecom-unsigned-dev-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("manifest.toml"),
        "id = \"acme.unsigned\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Fixture\"\ncomponent = \"component.wasm\"\n",
    )
    .unwrap();
    fs::write(dir.join("component.wasm"), BUNDLED_TAX_WASM).unwrap();
    let err = ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect_err("development without flag");
    assert!(err.to_string().contains("unsigned"));
    configure(&db, "development", true);
    ecom_app::plugin_install(dir.to_str().unwrap())
        .await
        .expect("development with flag");
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT v.version AS version FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'acme.unsigned'",
        ))
        .await
        .unwrap()
        .expect("installed version");
    let version: String = row.try_get("", "version").unwrap();
    assert_eq!(version, "1.0.0");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn production_refuses_unsigned_ecompkg() {
    let db = TestDb::new().await;
    configure(&db, "production", true);
    let path = write_temp("unsigned.ecompkg", &unsigned_ecompkg());
    let err = ecom_app::plugin_install(path.to_str().unwrap())
        .await
        .expect_err("unsigned archive");
    assert!(err.to_string().contains("unsigned") || err.to_string().contains("SIGNATURE"));
    let _ = fs::remove_file(path);
}
