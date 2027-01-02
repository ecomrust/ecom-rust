use ecom_plugin_host::{
    BUNDLED_PLUGINS, BUNDLED_TAX_WASM, DESK_MANIFEST, DESK_WASM, FIXTURE_EXTENSION_WASM,
    FIXTURE_HOOK_WASM, FIXTURE_PAYMENT_WASM, FIXTURE_TRAP_CALCULATOR_WASM, FIXTURE_TRAP_DELIVERY_WASM,
    FIXTURE_TRAP_CHECKOUT_WASM, FIXTURE_TRAP_HOOK_WASM, FIXTURE_TRAP_JOB_WASM,
    FIXTURE_TRAP_PAYMENT_WASM, Host, Package,
    default_policy, parse_manifest, read_package_dir,
};
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::fs;
use std::path::{Path, PathBuf};

#[tokio::test]
async fn install_bundled_ecom_tax() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax")
        .await
        .expect("install bundled ecom.tax");

    let backend = match db.db().dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.host_api AS host_api FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'ecom.tax'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.host_api AS host_api FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'ecom.tax'"
        }
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .expect("query host_api")
        .expect("plugin_versions row");
    let host_api: String = row.try_get("", "host_api").expect("host_api");
    assert_eq!(host_api, "^1.0");
}

fn fixture_package(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("ecom-plugin-fixture-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .join("plugin.toml");
    fs::copy(src, dir.join("plugin.toml")).expect("copy fixture manifest");
    fs::write(dir.join("component.wasm"), BUNDLED_TAX_WASM).expect("write fixture component");
    dir
}

#[tokio::test]
async fn incompatible_host_api_is_rejected() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");

    let compatible = fixture_package("compatible-host-api");
    let compatible_pkg = read_package_dir(&compatible).expect("compatible package");
    host.install_package(compatible_pkg)
        .await
        .expect("host_api ^1.0 installs");

    let incompatible = fixture_package("incompatible-host-api");
    let incompatible_pkg = read_package_dir(&incompatible).expect("incompatible package");
    let err = host
        .install_package(incompatible_pkg)
        .await
        .expect_err("^2.0 must be rejected");
    assert_eq!(err.code, "incompatible_host_api");

    let _ = fs::remove_dir_all(&compatible);
    let _ = fs::remove_dir_all(&incompatible);
}

#[tokio::test]
async fn unsigned_directory_install_is_rejected() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let dir = fixture_package("compatible-host-api");
    let err = host
        .install(dir.to_str().expect("fixture path"))
        .await
        .expect_err("directory install must refuse unsigned packages");
    assert_eq!(err.code, "untrusted_publisher");
    let _ = fs::remove_dir_all(&dir);
}

async fn exec(db: &TestDb, sql: &str) {
    db.db().conn().execute_unprepared(sql).await.expect(sql);
}

async fn versions(db: &TestDb) -> Vec<(String, String, String)> {
    let backend = db.db().conn().get_database_backend();
    db.db()
        .conn()
        .query_all_raw(Statement::from_string(
            backend,
            "SELECT version, status, digest FROM plugin_versions ORDER BY version",
        ))
        .await
        .expect("versions")
        .iter()
        .map(|row| {
            (
                row.try_get("", "version").unwrap(),
                row.try_get("", "status").unwrap(),
                row.try_get("", "digest").unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn bundled_upgrade_newer_version() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(
        &db,
        "UPDATE plugin_versions SET version = '0.0.1', digest = 'stale'",
    )
    .await;

    let first = Host::new(db.db().clone()).expect("host");
    let second = Host::new(db.db().clone()).expect("host");
    let (a, b) = tokio::join!(first.reload_installed(), second.reload_installed());
    a.expect("first upgrade");
    b.expect("concurrent upgrade");
    first.reload_installed().await.expect("repeat reload");

    let embedded = ecom_plugin_host::bundled_package("ecom.tax").unwrap();
    assert_eq!(
        versions(&db).await,
        [
            ("0.0.1".into(), "standby".into(), "stale".into()),
            (
                embedded.manifest.version,
                "active".into(),
                ecom_plugin_host::digest_hex(&embedded.component)
            ),
        ]
    );
}

#[tokio::test]
async fn bundled_upgrade_reactivates_an_earlier_component() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(
        &db,
        "UPDATE plugin_versions SET version = '0.0.1', status = 'retired'",
    )
    .await;
    let mut later = ecom_plugin_host::bundled_package("ecom.tax").unwrap();
    later.manifest.version = "0.0.2".into();
    later.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")).to_vec();
    host.install_package(later).await.expect("install later");

    let fresh = Host::new(db.db().clone()).expect("host");
    fresh.reload_installed().await.expect("reactivate");
    let embedded = ecom_plugin_host::bundled_package("ecom.tax").unwrap();
    let rows = versions(&db).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].0.as_str(), rows[0].1.as_str()),
        ("0.0.2", "standby")
    );
    assert_eq!(
        rows[1],
        (
            embedded.manifest.version,
            "active".into(),
            ecom_plugin_host::digest_hex(&embedded.component)
        )
    );
    let backend = db.db().conn().get_database_backend();
    let linked = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT v.version FROM plugin_installations i JOIN plugin_versions v ON v.id = i.active_version_id",
        ))
        .await
        .unwrap()
        .expect("active version link");
    assert_eq!(linked.try_get::<String>("", "version").unwrap(), rows[1].0);
}

#[tokio::test]
async fn same_version_digest_mismatch_fails() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(&db, "UPDATE plugin_versions SET digest = 'stale'").await;
    let err = host.reload_installed().await.expect_err("same version");
    assert_eq!(err.code, "invalid_package");

    exec(&db, "UPDATE plugin_versions SET version = '999.0.0'").await;
    let err = host.reload_installed().await.expect_err("older embedded");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(versions(&db).await.len(), 1);
}

use ecom_kernel::ports::dto::{ProviderRef, TaxDestination, TaxRateInfo, WorkflowError};
use ecom_kernel::{CoreServices, PluginHost, ProviderCall, TenantContext};
use ecom_plugin_host::{HostConfig, SmtpRelay};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn probe_package(id: &str, capabilities: &str) -> Package {
    let manifest = format!(
        "id = \"{id}\"\nversion = \"0.1.0\"\nhost_api = \"^1.0\"\nname = \"Probe\"\n\
         [capabilities]\n{capabilities}\n\
         [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\nsecrets = [\"secret_key\"]\n"
    );
    Package {
        manifest: parse_manifest(&manifest).expect("probe manifest"),
        manifest_toml: manifest,
        component: include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm"))
            .to_vec(),
        source_kind: "file",
        source_ref: "probe".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    }
}

async fn probe(host: &Host, tenant: &TenantContext, id: &str, command: &str) -> String {
    let out = host
        .invoke_provider(
            tenant,
            ProviderCall {
                contract: "payment".into(),
                provider: format!("{id}:offline"),
                owner_id: Some("pm_1".into()),
                config: json!({}),
                operation: "dashboard-url".into(),
                idempotency_key: "idem-1".into(),
                payload: json!(command),
            },
        )
        .await
        .expect("probe");
    out.as_str().expect("probe output").to_string()
}

struct Services;

#[async_trait::async_trait]
impl CoreServices for Services {
    async fn tax_rates(
        &self,
        _tenant: &TenantContext,
        dest: &TaxDestination,
        _categories: &[Uuid],
    ) -> Result<Vec<TaxRateInfo>, WorkflowError> {
        Ok(vec![TaxRateInfo {
            id: Uuid::now_v7(),
            name: "Sales".into(),
            rate: "0.1".into(),
            tax_category_id: None,
            included_in_price: false,
            country_code: dest.country_code.clone(),
            state_code: None,
        }])
    }

    async fn binding_secret(
        &self,
        _tenant: &TenantContext,
        provider: &ProviderRef,
        owner: Option<&str>,
        key: &str,
    ) -> Result<Option<String>, WorkflowError> {
        Ok(
            (provider.plugin_id == "probe.granted" && owner == Some("pm_1") && key == "secret_key")
                .then(|| "sk_live_hidden".to_string()),
        )
    }

    async fn resolve_prices(
        &self,
        _tenant: &TenantContext,
        req: &ecom_kernel::ports::dto::PriceRequest,
    ) -> Result<Vec<ecom_kernel::ports::dto::PriceQuote>, WorkflowError> {
        Ok(req
            .variant_ids
            .iter()
            .map(|variant_id| ecom_kernel::ports::dto::PriceQuote {
                variant_id: *variant_id,
                amount: "12.50".into(),
                currency: req.currency.clone(),
            })
            .collect())
    }

    async fn stock_levels(
        &self,
        _tenant: &TenantContext,
        variants: &[Uuid],
        _location: Option<Uuid>,
    ) -> Result<Vec<ecom_kernel::ports::dto::LevelInfo>, WorkflowError> {
        Ok(variants
            .iter()
            .map(|variant_id| ecom_kernel::ports::dto::LevelInfo {
                id: Uuid::now_v7(),
                stock_location_id: Uuid::now_v7(),
                variant_id: *variant_id,
                count_on_hand: 4,
                allocated_count: 0,
                reserved_count: 1,
                incoming_count: 0,
                backorderable: false,
            })
            .collect())
    }

    async fn search_products(
        &self,
        _tenant: &TenantContext,
        query: &str,
    ) -> Result<Vec<Uuid>, WorkflowError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![Uuid::now_v7()])
    }
}

async fn http_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]);
            let reply = if request.starts_with("GET /redirect") {
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/\r\nContent-Length: 0\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong"
            };
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn http_send_denied_without_capability() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install_package(probe_package("probe.bare", ""))
        .await
        .expect("install probe");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let run = |command: &'static str| probe(&host, &tenant, "probe.bare", command);

    assert_eq!(run("http https://api.stripe.com/v1").await, "denied");
    assert_eq!(run("tax US").await, "denied");
    assert_eq!(run("smtp").await, "denied");
    assert_eq!(run("data").await, "denied");
    assert_eq!(run("config").await, "denied");
    assert_eq!(run("secret other").await, "denied");
    assert_eq!(run("secret secret_key").await, "ok:None");
    assert_eq!(run("context").await, "true idem-1 pm_1 true");
    assert_eq!(run("hmac body").await, "32:true");
}

#[tokio::test]
async fn private_address_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install_package(probe_package(
        "probe.granted",
        "http = [\"api.stripe.com\", \"localhost\", \"127.0.0.1\", \"10.0.0.1\", \"169.254.169.254\", \"::1\"]\n\
         core_services = [\"tax\"]\nsmtp = [\"mail.smtp\"]",
    ))
    .await
    .expect("install probe");
    host.approve("probe.granted", "0.1.0")
        .await
        .expect("approve probe grants");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let run = |command: String| {
        let (host, tenant) = (&host, &tenant);
        async move { probe(host, tenant, "probe.granted", &command).await }
    };

    for url in [
        "https://localhost/",
        "https://127.0.0.1/",
        "https://2130706433/",
        "https://10.0.0.1/",
        "https://169.254.169.254/latest",
        "https://[::1]/",
        "http://api.stripe.com/v1",
        "https://example.org/",
    ] {
        assert_eq!(run(format!("http {url}")).await, "denied", "{url}");
    }

    let mock = http_server().await.replace("127.0.0.1", "localhost");
    let overrides = [("api.stripe.com".to_string(), mock)].into_iter().collect();
    host.configure(HostConfig {
        development: true,
        dev_http_overrides: overrides,
        ..Default::default()
    });
    assert_eq!(
        run("http https://api.stripe.com/v1".into()).await,
        "ok:\"200 pong\""
    );
    assert_eq!(
        run("http https://api.stripe.com/redirect".into()).await,
        "denied"
    );
    assert_eq!(run("http https://127.0.0.1/".into()).await, "denied");

    assert_eq!(
        run("secret secret_key".into()).await,
        "ok:Some(\"sk_live_hidden\")"
    );
    let leak = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "payment".into(),
                provider: "probe.granted:offline".into(),
                owner_id: Some("pm_1".into()),
                operation: "refund".into(),
                payload: json!({"payment_id": "p", "reference": "r", "operation_id": "o", "provider_data": "{}"}),
                ..Default::default()
            },
        )
        .await
        .expect_err("refund error");
    assert_eq!(leak.message, "leaked [redacted]");
    assert_eq!(run("tax US".into()).await, "ok:[\"0.1\"]");
    assert_eq!(run("smtp".into()).await, "denied");
}

async fn smtp_server() -> (u16, tokio::sync::oneshot::Receiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (done, received) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_all(b"220 test\r\n").await.unwrap();
        let mut seen = String::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.push_str(&chunk);
            let reply: &[u8] = if chunk.starts_with("DATA") {
                b"354 go\r\n"
            } else if chunk.starts_with("QUIT") {
                socket.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else if chunk.ends_with("\r\n.\r\n") {
                b"250 queued-1\r\n"
            } else {
                b"250 ok\r\n"
            };
            socket.write_all(reply).await.unwrap();
        }
        let _ = done.send(seen);
    });
    (port, received)
}

#[tokio::test]
async fn smtp_send_uses_the_relay_or_the_development_sink() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!(concat!(env!("OUT_DIR"), "/email-send/plugin.toml"));
    host.install_package(Package {
        manifest: parse_manifest(manifest).unwrap(),
        manifest_toml: manifest.into(),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")).to_vec(),
        source_kind: "file",
        source_ref: "email".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    })
    .await
    .expect("install email probe");
    host.approve("ecom.fixture.email", "0.1.0")
        .await
        .expect("approve email grants");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let send = |relay: &str| {
        host.invoke_provider(
            &tenant,
            ProviderCall {
                contract: "email-delivery".into(),
                provider: "ecom.fixture.email:smtp".into(),
                operation: "send".into(),
                payload: json!({
                    "from": {"address": "shop@example.com"},
                    "to": [{"address": "buyer@example.com"}],
                    "cc": [], "bcc": [], "headers": [], "attachments": [],
                    "subject": "Subject: hi\r\n\r\nhello\r\n",
                    "text": relay,
                }),
                ..Default::default()
            },
        )
    };

    let err = send("").await.expect_err("production needs mail.smtp");
    assert_eq!(err.code, "unavailable");
    let err = send("evil.example").await.expect_err("unlisted relay");
    assert!(err.message.starts_with("denied"), "{err}");

    let sink = std::env::temp_dir().join(format!("ecom-mail-sink-{}", Uuid::now_v7()));
    host.configure(HostConfig {
        development: true,
        mail_sink_dir: Some(sink.clone()),
        ..Default::default()
    });
    let receipt: Value = send("").await.expect("sink");
    let id = receipt["message_id"].as_str().unwrap();
    let file = sink.join(format!("{id}.eml"));
    assert!(file.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&sink), 0o700);
        assert_eq!(mode(&file), 0o600);
    }
    let attachment = json!({"filename": "a", "content_type": "text/plain", "body": []});
    let err = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "email_delivery".into(),
                provider: "ecom.fixture.email:smtp".into(),
                operation: "send".into(),
                payload: json!({
                    "from": {"address": "shop@example.com"},
                    "to": [{"address": "buyer@example.com"}],
                    "cc": [], "bcc": [], "headers": [],
                    "attachments": vec![attachment; 4],
                    "subject": "hi",
                }),
                ..Default::default()
            },
        )
        .await
        .expect_err("smtp send limit");
    assert!(err.message.contains("too many smtp sends"), "{err}");
    let _ = fs::remove_dir_all(&sink);

    let (port, received) = smtp_server().await;
    host.configure(HostConfig {
        development: true,
        smtp: Some(SmtpRelay {
            host: "127.0.0.1".into(),
            port,
            username: None,
            password: None,
            tls: "none".into(),
        }),
        ..Default::default()
    });
    let receipt = send("").await.expect("relay");
    assert_eq!(receipt["message_id"], "queued-1");
    assert!(received.await.unwrap().contains("hello"));
}

#[tokio::test]
async fn nested_bindings_must_match_the_call() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!(concat!(env!("OUT_DIR"), "/delivery-rate/plugin.toml"));
    host.install_package(Package {
        manifest: parse_manifest(manifest).unwrap(),
        manifest_toml: manifest.into(),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/delivery-rate/component.wasm"))
            .to_vec(),
        source_kind: "file",
        source_ref: "delivery".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    })
    .await
    .expect("install delivery probe");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let request = json!({
        "parcel": {
            "key": "p1",
            "stock_location_id": "loc",
            "origin": {"line1": "1 Main", "city": "Town", "country": "US"},
            "items": [],
            "currency": "USD",
        },
        "calculator_amount": {"amount": "5.00", "currency": "USD"},
    });
    let estimates = |request: Value| {
        host.invoke_provider(
            &tenant,
            ProviderCall {
                contract: "delivery-rate".into(),
                provider: "ecom.fixture.delivery:internal".into(),
                owner_id: Some("dm_1".into()),
                operation: "estimates".into(),
                payload: json!([request]),
                ..Default::default()
            },
        )
    };
    let out = estimates(request.clone()).await.expect("estimates");
    assert_eq!(out[0][0]["name"], "dm_1");
    assert_eq!(out[0][0]["cost"]["amount"], "5.00");

    let mut same = request.clone();
    same["binding"] = json!({"key": "internal", "owner_id": "dm_1", "config": {}});
    estimates(same).await.expect("matching binding");

    let mut other = request;
    other["binding"] = json!({"key": "internal", "owner_id": "dm_2", "config": {}});
    let err = estimates(other).await.expect_err("foreign binding");
    assert_eq!(err.code, "invalid");
}

#[tokio::test]
async fn tax_guest_estimates_rate() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install("bundled:ecom.tax").await.expect("install");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let usd = |amount: &str| json!({"amount": amount, "currency": "USD"});
    let estimate = |inclusive: bool| {
        host.invoke_provider(
            &tenant,
            ProviderCall {
                contract: "tax".into(),
                provider: "ecom.tax:internal".into(),
                operation: "estimate".into(),
                payload: json!({
                    "purchase": {
                        "id": "cart", "kind": "cart", "currency": "USD", "lines": [],
                        "item_total": usd("20.00"), "discount_total": usd("0.00"),
                        "shipping_total": usd("0.00"), "tax_total": usd("0.00"), "total": usd("20.00"),
                        "custom_fields": "{}", "metadata": "{}",
                    },
                    "items": [{
                        "id": "line", "kind": "line_item", "quantity": 1,
                        "amount": usd("20.00"), "discount": usd("0.00"),
                        "tax_category_id": Uuid::now_v7(),
                        "destination": {"line1": "", "city": "Austin", "country": "US"},
                    }],
                    "tax_date": "2026-01-01",
                    "exemptions": [],
                    "inclusive": inclusive,
                    "context": {"exponent": 2},
                }),
                ..Default::default()
            },
        )
    };
    let out = estimate(false).await.expect("estimate");
    assert_eq!(out[0]["lines"][0]["amount"], usd("2.00"));
    assert_eq!(out[0]["lines"][0]["rate"], "0.1");
    assert_eq!(out[0]["lines"][0]["label"], "Sales");
    assert_eq!(out[0]["pre_tax_amount"], usd("20.00"));
    let out = estimate(true).await.expect("inclusive estimate");
    assert_eq!(out[0]["lines"][0]["amount"], usd("1.82"));
    assert_eq!(out[0]["lines"][0]["included"], true);
    assert_eq!(out[0]["pre_tax_amount"], usd("18.18"));
}

use base64::Engine;
use ecom_plugin_host::{TrustedKey, digest_hex, load_trusted_keys, verify_signed_archive};
use ed25519_dalek::{Signer, SigningKey};
use std::collections::BTreeMap;
use std::io::Read;

fn fixture_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn signed_manifest(host_api: &str) -> String {
    format!(
        "id = \"acme.fixture\"\nversion = \"1.0.0\"\nhost_api = \"{host_api}\"\nname = \"Fixture\"\ncomponent = \"component.wasm\"\n"
    )
}

fn checksum_text(files: &BTreeMap<String, Vec<u8>>) -> String {
    files
        .iter()
        .map(|(path, data)| format!("{}  {path}\n", digest_hex(data)))
        .collect()
}

fn sign_envelope(key: &SigningKey, publisher: &str, key_id: &str, checksums: &str) -> Vec<u8> {
    let digest = format!("sha256:{}", digest_hex(checksums.as_bytes()));
    let message = format!("ecom-plugin-v1\n{publisher}\n{key_id}\n{digest}");
    let signature = key.sign(message.as_bytes());
    serde_json::json!({
        "alg": "ed25519",
        "key_id": key_id,
        "publisher": publisher,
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

fn signed_archive(
    host_api: &str,
    key: &SigningKey,
    mutate: impl FnOnce(&mut BTreeMap<String, Vec<u8>>),
) -> Vec<u8> {
    let mut files = BTreeMap::new();
    files.insert("component.wasm".into(), BUNDLED_TAX_WASM.to_vec());
    files.insert(
        "manifest.toml".into(),
        signed_manifest(host_api).into_bytes(),
    );
    mutate(&mut files);
    let checksums = checksum_text(&files);
    let signature = sign_envelope(key, "acme", "acme-2026-01", &checksums);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), b'0', signature));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    pack_ustar(&entries)
}

async fn trust_fixture_key(db: &TestDb, key: &SigningKey) {
    load_trusted_keys(
        db.db(),
        &[TrustedKey {
            publisher: "acme".into(),
            key_id: "acme-2026-01".into(),
            public_key: key.verifying_key().to_bytes().to_vec(),
        }],
    )
    .await
    .expect("trust fixture key");
}

fn write_archive(bytes: &[u8]) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ecom-signed-{}-{}.ecompkg",
        std::process::id(),
        Uuid::now_v7()
    ));
    fs::write(&path, bytes).expect("write archive");
    path
}

#[tokio::test]
async fn signed_package_verifies() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let bytes = signed_archive("^1.0", &key, |_| {});
    let package = verify_signed_archive(db.db(), &bytes, "file", "fixture.ecompkg".into())
        .await
        .expect("signed package");
    let checksums = {
        let decoder = zstd::stream::read::Decoder::new(bytes.as_slice()).unwrap();
        let mut archive = tar::Archive::new(decoder);
        let mut found = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            if entry.path().unwrap().as_os_str() == "CHECKSUMS" {
                entry.read_to_end(&mut found).unwrap();
            }
        }
        found
    };
    assert_eq!(
        package.digest.as_deref(),
        Some(digest_hex(&checksums).as_str())
    );
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(package).await.expect("install signed");
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT digest FROM plugin_versions WHERE digest IS NOT NULL",
        ))
        .await
        .unwrap()
        .expect("version");
    let digest: String = row.try_get("", "digest").unwrap();
    assert_eq!(digest, digest_hex(&checksums));
}

#[tokio::test]
async fn bad_signature_refused() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let other = SigningKey::from_bytes(&[9u8; 32]);
    let bytes = signed_archive("^1.0", &other, |_| {});
    let err = verify_signed_archive(db.db(), &bytes, "file", "bad.ecompkg".into())
        .await
        .expect_err("bad signature");
    assert_eq!(err.code, "bad_signature");
}

#[tokio::test]
async fn unknown_publisher_refused() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    let bytes = signed_archive("^1.0", &key, |_| {});
    let err = verify_signed_archive(db.db(), &bytes, "file", "unknown.ecompkg".into())
        .await
        .expect_err("unknown publisher");
    assert_eq!(err.code, "untrusted_publisher");
}

#[tokio::test]
async fn checksum_mismatch_refused() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    // Sign the original checksums, then replace the component so the archive no longer matches.
    let mut files = BTreeMap::new();
    files.insert("component.wasm".into(), BUNDLED_TAX_WASM.to_vec());
    files.insert("manifest.toml".into(), signed_manifest("^1.0").into_bytes());
    let checksums = checksum_text(&files);
    files.insert("component.wasm".into(), b"tampered-component".to_vec());
    let signature = sign_envelope(&key, "acme", "acme-2026-01", &checksums);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), b'0', signature));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let tampered = pack_ustar(&entries);
    let err = verify_signed_archive(db.db(), &tampered, "file", "mismatch.ecompkg".into())
        .await
        .expect_err("checksum mismatch");
    assert_eq!(err.code, "invalid_package");
}

#[tokio::test]
async fn incompatible_host_api_refused() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let bytes = signed_archive("^2.0", &key, |_| {});
    let package = verify_signed_archive(db.db(), &bytes, "file", "api.ecompkg".into())
        .await
        .expect("signature still verifies");
    let host = Host::new(db.db().clone()).expect("host");
    let err = host
        .install_package(package)
        .await
        .expect_err("incompatible host_api");
    assert_eq!(err.code, "incompatible_host_api");
}

#[tokio::test]
async fn path_traversal_refused() {
    let bytes = pack_ustar(&[("../escape".into(), b'0', b"nope".to_vec())]);
    let err = ecom_plugin_host::archive_is_signed(&bytes).expect_err("path traversal");
    assert_eq!(err.code, "invalid_package");
}

#[tokio::test]
async fn symlink_entry_refused() {
    let bytes = pack_ustar(&[("component.wasm".into(), b'2', Vec::new())]);
    let err = ecom_plugin_host::archive_is_signed(&bytes).expect_err("symlink");
    assert_eq!(err.code, "invalid_package");
}

#[tokio::test]
async fn oversized_archive_refused() {
    let path = write_archive(&vec![0u8; 64 * 1024 * 1024 + 1]);
    let err = ecom_plugin_host::read_archive_file(&path).expect_err("oversized");
    assert_eq!(err.code, "invalid_package");
    let err = ecom_plugin_host::archive_is_signed(&vec![0u8; 64 * 1024 * 1024 + 1])
        .expect_err("oversized bytes");
    assert_eq!(err.code, "invalid_package");
    let _ = fs::remove_file(&path);
}

#[tokio::test]
async fn bundled_install_still_works() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax")
        .await
        .expect("bundled install");
}

#[tokio::test]
async fn cache_path_traversal_id_refused() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let bytes = signed_archive("^1.0", &key, |_| {});
    let mut package = verify_signed_archive(db.db(), &bytes, "file", "fixture.ecompkg".into())
        .await
        .expect("signed package");
    package.manifest.id = "acme.x/../../../plugin-install-probe-escape/pwn".into();
    let cache = std::env::temp_dir().join(format!("ecom-cache-{}", Uuid::now_v7()));
    let escape = std::env::temp_dir().join("plugin-install-probe-escape");
    let _ = fs::remove_dir_all(&escape);
    let err = ecom_plugin_host::store_archive(&package, Some(&cache)).expect_err("traversal id");
    assert_eq!(err.code, "invalid_manifest");
    assert!(!escape.exists(), "traversal id wrote outside the cache");
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn named_component_size_limit_refused() {
    let key = fixture_signing_key();
    let mut files = BTreeMap::new();
    files.insert(
        "manifest.toml".into(),
        b"id = \"acme.fixture\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Fixture\"\ncomponent = \"payload.wasm\"\n"
            .to_vec(),
    );
    files.insert("payload.wasm".into(), vec![0u8; 32 * 1024 * 1024 + 1]);
    let checksums = checksum_text(&files);
    let signature = sign_envelope(&key, "acme", "acme-2026-01", &checksums);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), b'0', signature));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let bytes = pack_ustar(&entries);
    let err = ecom_plugin_host::archive_is_signed(&bytes).expect_err("named component limit");
    assert_eq!(err.code, "invalid_package");
    assert!(err.message.contains("component exceeds"));
}

fn capability_package(id: &str, version: &str, digest: &str, capabilities: &str) -> Package {
    let manifest = format!(
        "id = \"{id}\"\nversion = \"{version}\"\nhost_api = \"^1.0\"\nname = \"Probe\"\n\
         [capabilities]\n{capabilities}\n\
         [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\nsecrets = [\"secret_key\"]\n"
    );
    Package {
        manifest: parse_manifest(&manifest).expect("capability manifest"),
        manifest_toml: manifest,
        component: include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm"))
            .to_vec(),
        source_kind: "file",
        source_ref: digest.into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    }
}

async fn capability_rows(
    db: &TestDb,
    plugin: &str,
    version: &str,
) -> Vec<(String, String, String)> {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT c.kind AS kind, c.value AS value, c.status AS status FROM plugin_capabilities c \
             JOIN plugin_versions v ON v.id = c.plugin_version_id \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = $2 ORDER BY c.kind, c.value"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT c.kind AS kind, c.value AS value, c.status AS status FROM plugin_capabilities c \
             JOIN plugin_versions v ON v.id = c.plugin_version_id \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = ? ORDER BY c.kind, c.value"
        }
    };
    db.db()
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .expect("capability rows")
        .iter()
        .map(|row| {
            (
                row.try_get("", "kind").unwrap(),
                row.try_get("", "value").unwrap(),
                row.try_get("", "status").unwrap(),
            )
        })
        .collect()
}

async fn version_status(db: &TestDb, plugin: &str, version: &str) -> String {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.status AS status FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.status AS status FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = ?"
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .expect("version status")
        .expect("version row")
        .try_get("", "status")
        .unwrap()
}

#[tokio::test]
async fn install_records_requested_capabilities() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.caps",
        "0.1.0",
        "digest-caps-1",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    assert_eq!(
        capability_rows(&db, "probe.caps", "0.1.0").await,
        [
            ("core_services".into(), "tax".into(), "requested".into()),
            ("http".into(), "api.stripe.com".into(), "requested".into()),
        ]
    );
    assert_eq!(
        version_status(&db, "probe.caps", "0.1.0").await,
        "pending_approval"
    );
}

#[tokio::test]
async fn upgrade_copies_prior_grants() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.caps",
        "0.1.0",
        "digest-caps-1",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.approve("probe.caps", "0.1.0").await.expect("approve");
    let mut upgrade = capability_package(
        "probe.caps",
        "0.2.0",
        "digest-caps-2",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    );
    upgrade.component = payments_v1();
    host.install_package(upgrade).await.expect("upgrade");
    assert_eq!(
        capability_rows(&db, "probe.caps", "0.2.0").await,
        [
            ("core_services".into(), "tax".into(), "granted".into()),
            ("http".into(), "api.stripe.com".into(), "granted".into()),
        ]
    );
    assert_eq!(version_status(&db, "probe.caps", "0.2.0").await, "active");
}

#[tokio::test]
async fn upgrade_new_capability_stays_pending() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install_package(capability_package(
        "probe.granted",
        "0.1.0",
        "digest-up-1",
        "core_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.approve("probe.granted", "0.1.0")
        .await
        .expect("approve");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        probe(&host, &tenant, "probe.granted", "tax US").await,
        "ok:[\"0.1\"]"
    );
    let mut upgrade = capability_package(
        "probe.granted",
        "0.2.0",
        "digest-up-2",
        "core_services = [\"tax\"]\nhttp = [\"api.stripe.com\"]",
    );
    upgrade.component = payments_v1();
    host.install_package(upgrade).await.expect("upgrade");
    assert_eq!(
        version_status(&db, "probe.granted", "0.2.0").await,
        "pending_approval"
    );
    assert_eq!(
        version_status(&db, "probe.granted", "0.1.0").await,
        "active"
    );
    assert_eq!(
        capability_rows(&db, "probe.granted", "0.2.0").await,
        [
            ("core_services".into(), "tax".into(), "granted".into()),
            ("http".into(), "api.stripe.com".into(), "requested".into()),
        ]
    );
    assert_eq!(
        probe(&host, &tenant, "probe.granted", "tax US").await,
        "ok:[\"0.1\"]"
    );
}

#[tokio::test]
async fn deny_one_grant_other_activates() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.caps",
        "0.1.0",
        "digest-mix-1",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.grant_capability("probe.caps", "0.1.0", "core_services", "tax")
        .await
        .expect("grant tax");
    assert_eq!(
        version_status(&db, "probe.caps", "0.1.0").await,
        "pending_approval"
    );
    host.deny_capability("probe.caps", "0.1.0", "http", "api.stripe.com")
        .await
        .expect("deny http");
    assert_eq!(version_status(&db, "probe.caps", "0.1.0").await, "active");
}

#[tokio::test]
async fn activation_blocked_while_requested() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.caps",
        "0.1.0",
        "digest-block-1",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.grant_capability("probe.caps", "0.1.0", "core_services", "tax")
        .await
        .expect("grant tax");
    assert_eq!(
        version_status(&db, "probe.caps", "0.1.0").await,
        "pending_approval"
    );
}

#[tokio::test]
async fn deny_does_not_block_activation() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.caps",
        "0.1.0",
        "digest-deny-1",
        "http = [\"api.stripe.com\"]",
    ))
    .await
    .expect("install");
    host.deny_capability("probe.caps", "0.1.0", "http", "api.stripe.com")
        .await
        .expect("deny");
    assert_eq!(version_status(&db, "probe.caps", "0.1.0").await, "active");
    assert_eq!(
        capability_rows(&db, "probe.caps", "0.1.0").await,
        [("http".into(), "api.stripe.com".into(), "denied".into())]
    );
}

#[tokio::test]
async fn denied_import_fails_granted_import_works() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install_package(capability_package(
        "probe.granted",
        "0.1.0",
        "digest-deny-import",
        "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.grant_capability("probe.granted", "0.1.0", "core_services", "tax")
        .await
        .expect("grant tax");
    host.deny_capability("probe.granted", "0.1.0", "http", "api.stripe.com")
        .await
        .expect("deny http");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        probe(
            &host,
            &tenant,
            "probe.granted",
            "http https://api.stripe.com/v1"
        )
        .await,
        "denied"
    );
    assert_eq!(
        probe(&host, &tenant, "probe.granted", "tax US").await,
        "ok:[\"0.1\"]"
    );
}

#[tokio::test]
async fn upgrade_waits_for_new_capability() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install_package(capability_package(
        "probe.wait",
        "0.1.0",
        "digest-wait-1",
        "core_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.approve("probe.wait", "0.1.0").await.expect("approve");
    let mut upgrade = capability_package(
        "probe.wait",
        "0.2.0",
        "digest-wait-2",
        "core_services = [\"tax\"]\nhttp = [\"api.stripe.com\"]",
    );
    upgrade.component = include_bytes!(concat!(
        env!("OUT_DIR"),
        "/payment-charge-alt/component.wasm"
    ))
    .to_vec();
    host.install_package(upgrade).await.expect("upgrade");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        probe(&host, &tenant, "probe.wait", "tax US").await,
        "ok:[\"0.1\"]"
    );
    host.deny_capability("probe.wait", "0.2.0", "http", "api.stripe.com")
        .await
        .expect("deny new http");
    assert_eq!(version_status(&db, "probe.wait", "0.2.0").await, "active");
    assert_eq!(
        probe(
            &host,
            &tenant,
            "probe.wait",
            "http https://api.stripe.com/v1"
        )
        .await,
        "denied"
    );
    assert_eq!(
        probe(&host, &tenant, "probe.wait", "tax US").await,
        "ok:[\"0.1\"]"
    );
}

#[tokio::test]
async fn manifest_flag_alone_does_not_grant() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.granted",
        "0.1.0",
        "digest-flag-1",
        "http = [\"api.stripe.com\"]",
    ))
    .await
    .expect("install");
    host.deny_capability("probe.granted", "0.1.0", "http", "api.stripe.com")
        .await
        .expect("deny declared host");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        probe(
            &host,
            &tenant,
            "probe.granted",
            "http https://api.stripe.com/v1"
        )
        .await,
        "denied"
    );
}

#[tokio::test]
async fn already_active_bundled_plugin_without_grants_keeps_tax() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(&db, "DELETE FROM plugin_capabilities").await;

    let host = Host::new(db.db().clone()).expect("fresh host");
    host.attach_core_services(Arc::new(Services));
    host.ensure_bundled("ecom.tax")
        .await
        .expect("ensure already-active tax");
    host.reload_installed().await.expect("reload");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let usd = |amount: &str| json!({"amount": amount, "currency": "USD"});
    let out = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "tax".into(),
                provider: "ecom.tax:internal".into(),
                operation: "estimate".into(),
                payload: json!({
                    "purchase": {
                        "id": "cart", "kind": "cart", "currency": "USD", "lines": [],
                        "item_total": usd("20.00"), "discount_total": usd("0.00"),
                        "shipping_total": usd("0.00"), "tax_total": usd("0.00"), "total": usd("20.00"),
                        "custom_fields": "{}", "metadata": "{}",
                    },
                    "items": [{
                        "id": "line", "kind": "line_item", "quantity": 1,
                        "amount": usd("20.00"), "discount": usd("0.00"),
                        "tax_category_id": Uuid::now_v7(),
                        "destination": {"line1": "", "city": "Austin", "country": "US"},
                    }],
                    "tax_date": "2026-01-01",
                    "exemptions": [],
                    "inclusive": false,
                    "context": {"exponent": 2},
                }),
                ..Default::default()
            },
        )
        .await
        .expect("tax after grant backfill");
    assert_eq!(out[0]["lines"][0]["amount"], usd("2.00"));
}

#[tokio::test]
async fn concurrent_last_grant_and_deny_activate() {
    let db = TestDb::new().await;
    if db.db().dialect() != ecom_db::Dialect::Postgres {
        return;
    }
    for n in 0..20 {
        let host = Host::new(db.db().clone()).expect("host");
        let id = format!("probe.race{n}");
        host.install_package(capability_package(
            &id,
            "0.1.0",
            &format!("digest-race-{n}"),
            "http = [\"api.stripe.com\"]\ncore_services = [\"tax\"]",
        ))
        .await
        .expect("install");
        let grant = host.grant_capability(&id, "0.1.0", "core_services", "tax");
        let deny = host.deny_capability(&id, "0.1.0", "http", "api.stripe.com");
        let (granted, denied) = tokio::join!(grant, deny);
        granted.expect("grant tax");
        denied.expect("deny http");
        assert_eq!(
            version_status(&db, &id, "0.1.0").await,
            "active",
            "run {n} stayed pending after every capability was decided"
        );
    }
}

fn swap_package(id: &str, version: &str, component: Vec<u8>) -> Package {
    let manifest = format!(
        "id = \"{id}\"\nversion = \"{version}\"\nhost_api = \"^1.0\"\nname = \"Swap\"\n\
         [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n"
    );
    Package {
        manifest: parse_manifest(&manifest).expect("swap manifest"),
        manifest_toml: manifest,
        component,
        source_kind: "file",
        source_ref: "swap".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    }
}

fn payments_v1() -> Vec<u8> {
    ecom_plugin_host::BUNDLED_PAYMENTS_WASM.to_vec()
}

fn payments_v2() -> Vec<u8> {
    include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm")).to_vec()
}

async fn charge_ref(host: &Host, tenant: &TenantContext, id: &str, payment_id: &str) -> String {
    let money = json!({"amount": "10.00", "currency": "USD"});
    let out = host
        .invoke_provider(
            tenant,
            ProviderCall {
                contract: "payment".into(),
                provider: format!("{id}:offline"),
                operation: "charge".into(),
                payload: json!({
                    "payment_id": payment_id,
                    "payment_number": payment_id,
                    "amount": money,
                    "purchase": {
                        "id": payment_id, "kind": "cart", "currency": "USD", "lines": [],
                        "item_total": money, "discount_total": money, "shipping_total": money,
                        "tax_total": money, "total": money, "custom_fields": "{}", "metadata": "{}",
                    },
                    "initiator": "customer",
                    "provider_data": "{}",
                }),
                ..Default::default()
            },
        )
        .await
        .expect("charge");
    out["reference"].as_str().expect("reference").to_string()
}

async fn version_row(db: &TestDb, plugin: &str, version: &str) -> String {
    version_status(db, plugin, version).await
}

#[tokio::test]
async fn request_snapshot_is_stable() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(std::env::temp_dir().join(format!("ecom-snap-{}", std::process::id())));
    host.install_package(swap_package("probe.snap", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let snapshot = host.plugins().snapshot();
    ecom_kernel::with_plugin_snapshot(snapshot, async {
        let first = charge_ref(&host, &tenant, "probe.snap", "pay_a").await;
        host.install_package(swap_package("probe.snap", "2.0.0", payments_v2()))
            .await
            .expect("activate v2");
        let second = charge_ref(&host, &tenant, "probe.snap", "pay_b").await;
        assert_eq!(first, "offline-pay_a");
        assert_eq!(second, "offline-pay_b");
    })
    .await;
    assert_eq!(
        charge_ref(&host, &tenant, "probe.snap", "pay_c").await,
        "fixture-charge-pay_c"
    );
}

#[tokio::test]
async fn inflight_call_keeps_old_version() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.flight", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let snapshot = host.plugins().snapshot();
    let started = host.clone();
    let tenant_call = tenant.clone();
    let inflight = tokio::spawn(ecom_kernel::with_plugin_snapshot(snapshot, async move {
        charge_ref(&started, &tenant_call, "probe.flight", "pay_old").await
    }));
    host.install_package(swap_package("probe.flight", "2.0.0", payments_v2()))
        .await
        .expect("activate v2");
    assert_eq!(inflight.await.expect("join"), "offline-pay_old");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.flight", "pay_new").await,
        "fixture-charge-pay_new"
    );
}

#[tokio::test]
async fn previous_version_stays_standby() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.standby", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    host.install_package(swap_package("probe.standby", "2.0.0", payments_v2()))
        .await
        .expect("activate v2");
    assert_eq!(version_row(&db, "probe.standby", "1.0.0").await, "standby");
    assert_eq!(version_row(&db, "probe.standby", "2.0.0").await, "active");
}

#[tokio::test]
async fn rollback_restores_previous() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.roll", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    host.install_package(swap_package("probe.roll", "2.0.0", payments_v2()))
        .await
        .expect("activate v2");
    host.rollback("probe.roll").await.expect("rollback");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.roll", "pay_r").await,
        "offline-pay_r"
    );
    assert_eq!(version_row(&db, "probe.roll", "1.0.0").await, "active");
}

#[tokio::test]
async fn uninstall_disables_and_keeps_data() {
    let db = TestDb::new().await;
    let seeded = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.gone", "1.0.0", payments_v1()))
        .await
        .expect("install");
    let backend = db.db().conn().get_database_backend();
    let plugin_sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id FROM plugin_installations WHERE key = 'probe.gone'"
        }
        ecom_db::Dialect::Sqlite => "SELECT id FROM plugin_installations WHERE key = 'probe.gone'",
    };
    let plugin_id = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend, plugin_sql))
        .await
        .unwrap()
        .unwrap();
    let store_plugin = Uuid::now_v7();
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            let id: String = plugin_id.try_get("", "id").unwrap();
            let kernel_db = ecom_kernel::Db::new(db.db().clone());
            let ctx = TenantContext::new(seeded.store_a, "test");
            let tx = kernel_db.begin(&ctx).await.expect("tenant tx");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, 'enabled', '1.0.0', now(), now())",
                    [
                        store_plugin.to_string().into(),
                        seeded.store_a.to_string().into(),
                        id.into(),
                    ],
                ))
                .await
                .expect("store plugin");
            tx.commit().await.expect("commit store plugin");
        }
        ecom_db::Dialect::Sqlite => {
            let id: Vec<u8> = plugin_id.try_get("", "id").unwrap();
            db.db()
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES (?, ?, ?, 'enabled', '1.0.0', datetime('now'), datetime('now'))",
                    [
                        store_plugin.as_bytes().to_vec().into(),
                        seeded.store_a.as_bytes().to_vec().into(),
                        id.into(),
                    ],
                ))
                .await
                .unwrap();
        }
    }
    host.uninstall("probe.gone").await.expect("uninstall");
    let status: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT status FROM plugin_installations WHERE key = 'probe.gone'",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "status")
        .unwrap();
    assert_eq!(status, "uninstalled");
    let store_status: String = if db.db().dialect() == ecom_db::Dialect::Postgres {
        let kernel_db = ecom_kernel::Db::new(db.db().clone());
        let ctx = TenantContext::new(seeded.store_a, "test");
        let tx = kernel_db.begin_read(&ctx).await.expect("tenant read");
        let status = tx
            .conn()
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT status FROM store_plugins WHERE plugin_id IN (SELECT id FROM plugin_installations WHERE key = 'probe.gone')",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "status")
            .unwrap();
        tx.commit().await.unwrap();
        status
    } else {
        db.db()
            .conn()
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT status FROM store_plugins WHERE plugin_id IN (SELECT id FROM plugin_installations WHERE key = 'probe.gone')",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "status")
            .unwrap()
    };
    assert_eq!(store_status, "disabled");
}

#[tokio::test]
async fn purge_removes_kept_data() {
    let db = TestDb::new().await;
    let seeded = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.purge", "1.0.0", payments_v1()))
        .await
        .expect("install");
    let _ = seeded;
    host.uninstall("probe.purge").await.expect("uninstall");
    host.purge("probe.purge").await.expect("purge");
    let backend = db.db().conn().get_database_backend();
    let kept = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT 1 FROM store_plugins WHERE plugin_id IN (SELECT id FROM plugin_installations WHERE key = 'probe.purge')",
        ))
        .await
        .unwrap();
    assert!(kept.is_none());
}

#[tokio::test]
async fn bundled_default_uninstall_refused_while_selected() {
    let db = TestDb::new().await;
    ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.payments")
        .await
        .expect("install payments");
    host.uninstall("ecom.payments")
        .await
        .expect("stores that do not select payments can uninstall");

    let selected = TestDb::new().await;
    let selected_stores = ecom_test_support::seed_two_stores(selected.db())
        .await
        .expect("stores");
    let selected_host = Host::new(selected.db().clone()).expect("host");
    selected_host
        .install("bundled:ecom.payments")
        .await
        .expect("install payments");
    enable_store_plugin(&selected, selected_stores.store_a, "ecom.payments").await;
    let err = selected_host
        .uninstall("ecom.payments")
        .await
        .expect_err("selected bundled default");
    assert_eq!(err.code, "plugin_in_use");
}

#[tokio::test]
async fn bundled_platform_defaults_uninstall_refused_while_store_live() {
    let db = TestDb::new().await;
    ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let host = Host::new(db.db().clone()).expect("host");
    host.ensure_default_bundled()
        .await
        .expect("bundled defaults");
    for plugin in ["ecom.tax", "ecom.shipping", "ecom.email", "ecom.pricing", "ecom.inventory", "ecom.search"] {
        let err = host
            .uninstall(plugin)
            .await
            .expect_err("live store still uses the bundled default");
        assert_eq!(err.code, "plugin_in_use", "{plugin}");
    }
    host.uninstall("ecom.payments")
        .await
        .expect("payments stays uninstallable until a store selects it");
}

#[tokio::test]
async fn uninstall_then_reinstall_same_package_serves_again() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let package = swap_package("probe.reup", "1.0.0", payments_v1());
    host.install_package(package.clone())
        .await
        .expect("install");
    host.uninstall("probe.reup").await.expect("uninstall");
    host.install_package(package)
        .await
        .expect("reinstall same package");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.reup", "pay_re").await,
        "offline-pay_re"
    );
    host.uninstall("probe.reup")
        .await
        .expect("uninstall after reinstall");
    host.purge("probe.reup").await.expect("purge");
    let backend = db.db().conn().get_database_backend();
    let kept = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT 1 FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id WHERE i.key = 'probe.reup'",
        ))
        .await
        .unwrap();
    assert!(kept.is_none(), "purge must remove kept version rows");
}

#[tokio::test]
async fn reinstalling_active_package_keeps_standby_for_rollback() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.live", "1.0.0", payments_v1()))
        .await
        .expect("install 1.0.0");
    let active = swap_package("probe.live", "2.0.0", payments_v2());
    host.install_package(active.clone())
        .await
        .expect("install 2.0.0");
    host.install_package(active)
        .await
        .expect("reinstall active package");
    assert_eq!(version_status(&db, "probe.live", "1.0.0").await, "standby");
    assert_eq!(version_status(&db, "probe.live", "2.0.0").await, "active");
    host.rollback("probe.live").await.expect("rollback");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.live", "pay_live").await,
        "offline-pay_live"
    );
}

#[tokio::test]
async fn version_bump_with_same_bytes_keeps_previous_version() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.bump", "1.0.0", payments_v1()))
        .await
        .expect("install 1.0.0");
    let err = host
        .install_package(swap_package("probe.bump", "2.0.0", payments_v1()))
        .await
        .expect_err("same digest cannot become a new version");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(version_status(&db, "probe.bump", "1.0.0").await, "active");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.bump", "pay_bump").await,
        "offline-pay_bump"
    );
}

#[tokio::test]
async fn reinstall_same_version_writes_the_new_digest() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.bytes", "1.0.0", payments_v1()))
        .await
        .expect("install");
    host.uninstall("probe.bytes").await.expect("uninstall");
    host.install_package(swap_package("probe.bytes", "1.0.0", payments_v2()))
        .await
        .expect("reinstall new bytes");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.bytes", "pay_probe").await,
        "fixture-charge-pay_probe"
    );
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.digest AS digest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = '1.0.0'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.digest AS digest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = '1.0.0'"
        }
    };
    let digest: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            ["probe.bytes".into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "digest")
        .unwrap();
    assert_eq!(digest, digest_hex(&payments_v2()));
    assert_ne!(digest, digest_hex(&payments_v1()));
}

#[tokio::test]
async fn reinstall_refuses_digest_and_version_from_different_rows() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.hist", "1.0.0", payments_v1()))
        .await
        .expect("install 1.0.0");
    host.install_package(swap_package("probe.hist", "2.0.0", payments_v2()))
        .await
        .expect("install 2.0.0");
    host.uninstall("probe.hist").await.expect("uninstall");
    let err = host
        .install_package(swap_package("probe.hist", "2.0.0", payments_v1()))
        .await
        .expect_err("digest and version name different kept rows");
    assert_eq!(err.code, "invalid_package");
    host.install_package(swap_package("probe.hist", "2.0.0", payments_v2()))
        .await
        .expect("reinstall original 2.0.0");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.hist", "pay_hist").await,
        "fixture-charge-pay_hist"
    );
}

#[tokio::test]
async fn refused_live_install_keeps_stored_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-livebytes-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.livebytes", "1.0.0", payments_v1()))
        .await
        .expect("install");
    let err = host
        .install_package(swap_package("probe.livebytes", "1.0.0", payments_v2()))
        .await
        .expect_err("live rewrite refused");
    assert_eq!(err.code, "invalid_package");
    let stored = fs::read(
        cache
            .join("plugins")
            .join("probe.livebytes")
            .join("1.0.0")
            .join("component.wasm"),
    )
    .expect("stored component");
    assert_eq!(stored, payments_v1());
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh
        .reload_installed()
        .await
        .expect("reload accepted component");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.livebytes", "pay_probe").await,
        "offline-pay_probe"
    );
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn refused_mixed_reinstall_keeps_stored_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-mixed-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.mixed", "1.0.0", payments_v1()))
        .await
        .expect("install 1.0.0");
    host.install_package(swap_package("probe.mixed", "2.0.0", payments_v2()))
        .await
        .expect("install 2.0.0");
    host.uninstall("probe.mixed").await.expect("uninstall");
    let err = host
        .install_package(swap_package("probe.mixed", "2.0.0", payments_v1()))
        .await
        .expect_err("mixed digest and version refused");
    assert_eq!(err.code, "invalid_package");
    let stored = fs::read(
        cache
            .join("plugins")
            .join("probe.mixed")
            .join("2.0.0")
            .join("component.wasm"),
    )
    .expect("stored component");
    assert_eq!(stored, payments_v2());
    host.install_package(swap_package("probe.mixed", "2.0.0", payments_v2()))
        .await
        .expect("reinstall original");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh
        .reload_installed()
        .await
        .expect("reload accepted component");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.mixed", "pay_probe").await,
        "fixture-charge-pay_probe"
    );
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn reinstall_records_an_added_capability() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.capsadd",
        "1.0.0",
        "digest-caps-add-1",
        "core_services = [\"tax\"]",
    ))
    .await
    .expect("install");
    host.approve("probe.capsadd", "1.0.0")
        .await
        .expect("approve");
    host.uninstall("probe.capsadd").await.expect("uninstall");
    host.install_package(capability_package(
        "probe.capsadd",
        "1.0.0",
        "digest-caps-add-2",
        "core_services = [\"tax\"]\nhttp = [\"api.stripe.com\"]",
    ))
    .await
    .expect("reinstall");
    assert_eq!(
        capability_rows(&db, "probe.capsadd", "1.0.0").await,
        [
            ("core_services".into(), "tax".into(), "granted".into()),
            ("http".into(), "api.stripe.com".into(), "requested".into()),
        ]
    );
    assert_eq!(
        version_status(&db, "probe.capsadd", "1.0.0").await,
        "pending_approval"
    );
}

#[tokio::test]
async fn reinstall_drops_a_removed_capability() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(capability_package(
        "probe.capsdrop",
        "1.0.0",
        "digest-caps-drop-1",
        "core_services = [\"tax\"]\nhttp = [\"api.stripe.com\"]",
    ))
    .await
    .expect("install");
    host.approve("probe.capsdrop", "1.0.0")
        .await
        .expect("approve");
    host.uninstall("probe.capsdrop").await.expect("uninstall");
    host.install_package(capability_package(
        "probe.capsdrop",
        "1.0.0",
        "digest-caps-drop-2",
        "core_services = [\"tax\"]",
    ))
    .await
    .expect("reinstall");
    assert_eq!(
        capability_rows(&db, "probe.capsdrop", "1.0.0").await,
        [("core_services".into(), "tax".into(), "granted".into())]
    );
}

#[tokio::test]
async fn signed_reload_refuses_replaced_component() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let bytes = signed_archive("^1.0", &key, |_| {});
    let package = verify_signed_archive(db.db(), &bytes, "file", "fixture.ecompkg".into())
        .await
        .expect("signed package");
    let cache = std::env::temp_dir().join(format!("ecom-signed-reload-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(package).await.expect("install signed");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh
        .reload_installed()
        .await
        .expect("intact signed package reloads");
    let component = cache
        .join("plugins")
        .join("acme.fixture")
        .join("1.0.0")
        .join("component.wasm");
    fs::write(&component, payments_v2()).expect("replace stored component");
    let again = Host::new(db.db().clone()).expect("again");
    again.set_cache_dir(&cache);
    let err = again
        .reload_installed()
        .await
        .expect_err("replaced signed component");
    assert_eq!(err.code, "invalid_package");
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn unsigned_reload_refuses_replaced_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-unsigned-reload-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.mismatch", "1.0.0", payments_v1()))
        .await
        .expect("install");
    let component = cache
        .join("plugins")
        .join("probe.mismatch")
        .join("1.0.0")
        .join("component.wasm");
    fs::write(&component, payments_v2()).expect("replace stored component");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    let err = fresh
        .reload_installed()
        .await
        .expect_err("replaced unsigned component");
    assert_eq!(err.code, "invalid_package");
    let _ = fs::remove_dir_all(&cache);
}

fn signed_payment_archive(
    id: &str,
    version: &str,
    component: Vec<u8>,
    key: &SigningKey,
) -> Vec<u8> {
    let mut files = BTreeMap::new();
    files.insert("component.wasm".into(), component);
    files.insert(
        "manifest.toml".into(),
        format!(
            "id = \"{id}\"\nversion = \"{version}\"\nhost_api = \"^1.0\"\nname = \"Roll\"\n\
             component = \"component.wasm\"\n\
             [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n"
        )
        .into_bytes(),
    );
    let checksums = checksum_text(&files);
    let signature = sign_envelope(key, "acme", "acme-2026-01", &checksums);
    let mut entries: Vec<(String, u8, Vec<u8>)> = files
        .into_iter()
        .map(|(name, data)| (name, b'0', data))
        .collect();
    entries.push(("CHECKSUMS".into(), b'0', checksums.into_bytes()));
    entries.push(("SIGNATURE".into(), b'0', signature));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    pack_ustar(&entries)
}

async fn install_signed_payment(
    db: &TestDb,
    host: &Host,
    id: &str,
    version: &str,
    component: Vec<u8>,
    key: &SigningKey,
) {
    let bytes = signed_payment_archive(id, version, component, key);
    let package = verify_signed_archive(db.db(), &bytes, "file", format!("{id}-{version}.ecompkg"))
        .await
        .expect("signed payment");
    host.install_package(package)
        .await
        .unwrap_or_else(|err| panic!("install {id} {version}: {err}"));
}

#[tokio::test]
async fn rollback_refuses_replaced_standby_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-uroll-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.uroll", "1.0.0", payments_v1()))
        .await
        .expect("install 1.0.0");
    host.install_package(swap_package("probe.uroll", "2.0.0", payments_v2()))
        .await
        .expect("install 2.0.0");
    let standby = cache
        .join("plugins")
        .join("probe.uroll")
        .join("1.0.0")
        .join("component.wasm");
    fs::write(
        &standby,
        include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")),
    )
    .expect("replace standby");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh.reload_installed().await.expect("reload active");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.uroll", "pay_uroll").await,
        "fixture-charge-pay_uroll"
    );
    let err = fresh
        .rollback("probe.uroll")
        .await
        .expect_err("replaced standby");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.uroll", "pay_keep").await,
        "fixture-charge-pay_keep"
    );
    assert_eq!(version_status(&db, "probe.uroll", "2.0.0").await, "active");
    assert_eq!(version_status(&db, "probe.uroll", "1.0.0").await, "standby");
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn signed_rollback_refuses_replaced_standby_component() {
    let db = TestDb::new().await;
    let key = fixture_signing_key();
    trust_fixture_key(&db, &key).await;
    let cache = std::env::temp_dir().join(format!("ecom-sroll-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    install_signed_payment(&db, &host, "acme.roll", "1.0.0", payments_v1(), &key).await;
    install_signed_payment(&db, &host, "acme.roll", "2.0.0", payments_v2(), &key).await;
    let standby = cache
        .join("plugins")
        .join("acme.roll")
        .join("1.0.0")
        .join("component.wasm");
    fs::write(
        &standby,
        include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")),
    )
    .expect("replace standby");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh.reload_installed().await.expect("reload active");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "acme.roll", "pay_roll").await,
        "fixture-charge-pay_roll"
    );
    let err = fresh
        .rollback("acme.roll")
        .await
        .expect_err("replaced signed standby");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(
        charge_ref(&fresh, &tenant, "acme.roll", "pay_keep").await,
        "fixture-charge-pay_keep"
    );
    assert_eq!(version_status(&db, "acme.roll", "2.0.0").await, "active");
    assert_eq!(version_status(&db, "acme.roll", "1.0.0").await, "standby");
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn approve_refuses_replaced_pending_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-pend-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.pend", "1.0.0", payments_v2()))
        .await
        .expect("install active");
    let mut pending_package = capability_package(
        "probe.pend",
        "2.0.0",
        "digest-pend-2",
        "http = [\"api.stripe.com\"]",
    );
    pending_package.component = payments_v1();
    host.install_package(pending_package)
        .await
        .expect("install pending");
    let pending = cache
        .join("plugins")
        .join("probe.pend")
        .join("2.0.0")
        .join("component.wasm");
    fs::write(
        &pending,
        include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")),
    )
    .expect("replace pending");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh.reload_installed().await.expect("reload active");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.pend", "pay_pend").await,
        "fixture-charge-pay_pend"
    );
    let err = fresh
        .approve("probe.pend", "2.0.0")
        .await
        .expect_err("replaced pending component");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.pend", "pay_keep").await,
        "fixture-charge-pay_keep"
    );
    assert_eq!(version_status(&db, "probe.pend", "1.0.0").await, "active");
    assert_eq!(
        version_status(&db, "probe.pend", "2.0.0").await,
        "pending_approval"
    );
    let _ = fs::remove_dir_all(&cache);
}

#[tokio::test]
async fn last_capability_decision_refuses_replaced_pending_component() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-decide-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.decide", "1.0.0", payments_v2()))
        .await
        .expect("install active");
    let mut pending_package = capability_package(
        "probe.decide",
        "2.0.0",
        "digest-decide-2",
        "http = [\"api.stripe.com\"]",
    );
    pending_package.component = payments_v1();
    host.install_package(pending_package)
        .await
        .expect("install pending");
    let pending = cache
        .join("plugins")
        .join("probe.decide")
        .join("2.0.0")
        .join("component.wasm");
    fs::write(
        &pending,
        include_bytes!(concat!(env!("OUT_DIR"), "/email-send/component.wasm")),
    )
    .expect("replace pending");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh.reload_installed().await.expect("reload active");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.decide", "pay_decide").await,
        "fixture-charge-pay_decide"
    );
    let err = fresh
        .deny_capability("probe.decide", "2.0.0", "http", "api.stripe.com")
        .await
        .expect_err("replaced pending component");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.decide", "pay_keep").await,
        "fixture-charge-pay_keep"
    );
    assert_eq!(version_status(&db, "probe.decide", "1.0.0").await, "active");
    assert_eq!(
        version_status(&db, "probe.decide", "2.0.0").await,
        "pending_approval"
    );
    assert_eq!(
        capability_rows(&db, "probe.decide", "2.0.0").await,
        [("http".into(), "api.stripe.com".into(), "requested".into())]
    );
    let _ = fs::remove_dir_all(&cache);
}

async fn enable_store_plugin(db: &TestDb, store_id: Uuid, plugin: &str) {
    let backend = db.db().conn().get_database_backend();
    let plugin_sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id FROM plugin_installations WHERE key = $1"
        }
        ecom_db::Dialect::Sqlite => "SELECT id FROM plugin_installations WHERE key = ?",
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            plugin_sql,
            [plugin.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    let store_plugin = Uuid::now_v7();
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            let id: String = row.try_get("", "id").unwrap();
            let kernel_db = ecom_kernel::Db::new(db.db().clone());
            let ctx = TenantContext::new(store_id, "test");
            let tx = kernel_db.begin(&ctx).await.expect("tenant tx");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, 'enabled', '1.0.0', now(), now())",
                    [
                        store_plugin.to_string().into(),
                        store_id.to_string().into(),
                        id.into(),
                    ],
                ))
                .await
                .expect("store plugin");
            tx.commit().await.expect("commit store plugin");
        }
        ecom_db::Dialect::Sqlite => {
            let id: Vec<u8> = row.try_get("", "id").unwrap();
            db.db()
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
                     VALUES (?, ?, ?, 'enabled', '1.0.0', datetime('now'), datetime('now'))",
                    [
                        store_plugin.as_bytes().to_vec().into(),
                        store_id.as_bytes().to_vec().into(),
                        id.into(),
                    ],
                ))
                .await
                .unwrap();
        }
    }
}

fn email_as_payment(id: &str, version: &str) -> Package {
    swap_package(id, version, ecom_plugin_host::FIXTURE_EMAIL_WASM.to_vec())
}

#[tokio::test]
async fn concurrent_successor_installs_publish_the_database_active_guest() {
    if std::env::var("ECOM_TEST_DB").ok().as_deref() != Some("postgres") {
        return;
    }
    for n in 0..8 {
        let db = TestDb::new().await;
        let host = Host::new(db.db().clone()).expect("host");
        let id = format!("probe.race{n}");
        host.install_package(swap_package(&id, "1.0.0", payments_v1()))
            .await
            .expect("install v1");
        let left = host.clone();
        let right = host.clone();
        let left_id = id.clone();
        let right_id = id.clone();
        let (a, b) = tokio::join!(
            left.install_package(swap_package(&left_id, "2.0.0", payments_v2())),
            right.install_package(email_as_payment(&right_id, "3.0.0")),
        );
        a.expect("install 2.0.0");
        b.expect("install 3.0.0");
        let active = version_status_active(&db, &id).await;
        let tenant = TenantContext::new(Uuid::now_v7(), "test");
        let money = json!({"amount": "10.00", "currency": "USD"});
        let charged = host
            .invoke_provider(
                &tenant,
                ProviderCall {
                    contract: "payment".into(),
                    provider: format!("{id}:offline"),
                    operation: "charge".into(),
                    payload: json!({
                        "payment_id": "pay_race",
                        "payment_number": "pay_race",
                        "amount": money,
                        "purchase": {
                            "id": "pay_race", "kind": "cart", "currency": "USD", "lines": [],
                            "item_total": money, "discount_total": money, "shipping_total": money,
                            "tax_total": money, "total": money, "custom_fields": "{}", "metadata": "{}",
                        },
                        "initiator": "customer",
                        "provider_data": "{}",
                    }),
                    ..Default::default()
                },
            )
            .await;
        if active == "2.0.0" {
            assert_eq!(
                charged.expect("database active payment guest")["reference"],
                "fixture-charge-pay_race"
            );
        } else {
            assert_eq!(active, "3.0.0");
            charged.expect_err("database active email guest");
        }
    }
}

async fn version_status_active(db: &TestDb, plugin: &str) -> String {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.version AS version FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.status = 'active'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.version AS version FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.status = 'active'"
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "version")
        .unwrap()
}

#[tokio::test]
async fn concurrent_uninstall_and_install_keep_the_later_commit() {
    for n in 0..6 {
        let db = TestDb::new().await;
        let host = Host::new(db.db().clone()).expect("host");
        let id = format!("probe.urun{n}");
        host.install_package(swap_package(&id, "1.0.0", payments_v1()))
            .await
            .expect("install v1");
        let uninstall_host = host.clone();
        let install_host = host.clone();
        let uninstall_id = id.clone();
        let install_id = id.clone();
        let (uninstalled, installed) = tokio::join!(
            uninstall_host.uninstall(&uninstall_id),
            install_host.install_package(swap_package(&install_id, "2.0.0", payments_v2())),
        );
        uninstalled.expect("uninstall");
        installed.expect("install");
        let backend = db.db().conn().get_database_backend();
        let sql = match db.db().dialect() {
            ecom_db::Dialect::Postgres => "SELECT status FROM plugin_installations WHERE key = $1",
            ecom_db::Dialect::Sqlite => "SELECT status FROM plugin_installations WHERE key = ?",
        };
        let status: String = db
            .db()
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [id.clone().into()],
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "status")
            .unwrap();
        let tenant = TenantContext::new(Uuid::now_v7(), "test");
        if status == "uninstalled" {
            let err = host
                .invoke_provider(
                    &tenant,
                    ProviderCall {
                        contract: "payment".into(),
                        provider: format!("{id}:offline"),
                        operation: "available".into(),
                        payload: json!({}),
                        ..Default::default()
                    },
                )
                .await
                .expect_err("uninstalled plugin stays gone");
            assert_eq!(err.code, "plugin_unavailable");
        } else {
            assert_eq!(status, "installed");
        }
    }
}

#[tokio::test]
async fn failed_load_keeps_previous() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.fail", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    let mut broken = swap_package("probe.fail", "2.0.0", payments_v2());
    broken.component = b"not-a-component".to_vec();
    host.install_package(broken)
        .await
        .expect_err("broken component");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&host, &tenant, "probe.fail", "pay_keep").await,
        "offline-pay_keep"
    );
}

#[tokio::test]
async fn failed_load_reports_error() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(swap_package("probe.report", "1.0.0", payments_v1()))
        .await
        .expect("install v1");
    let mut broken = swap_package("probe.report", "2.0.0", payments_v2());
    broken.component = b"not-a-component".to_vec();
    let err = host.install_package(broken).await.expect_err("reports");
    assert_eq!(err.code, "invalid_package");
}

#[tokio::test]
async fn reload_uses_stored_non_bundled_package() {
    let db = TestDb::new().await;
    let cache = std::env::temp_dir().join(format!("ecom-stored-{}", Uuid::now_v7()));
    let host = Host::new(db.db().clone()).expect("host");
    host.set_cache_dir(&cache);
    host.install_package(swap_package("probe.stored", "1.0.0", payments_v1()))
        .await
        .expect("install");
    let fresh = Host::new(db.db().clone()).expect("fresh");
    fresh.set_cache_dir(&cache);
    fresh.reload_installed().await.expect("reload stored");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    assert_eq!(
        charge_ref(&fresh, &tenant, "probe.stored", "pay_s").await,
        "offline-pay_s"
    );
    let _ = fs::remove_dir_all(&cache);
}

const REVIEW_MIGRATION: &str = r#"
[[operations]]
op = "create_table"
table = "reviews"
columns = [
  { name = "body", type = "text", nullable = false },
]
"#;

const DROP_MIGRATION: &str = r#"
[[operations]]
op = "drop_table"
table = "reviews"
"#;

fn data_package(id: &str, version: &str, migration: &str) -> (PathBuf, Package) {
    data_package_files(id, version, &[("0001_reviews.toml", migration)])
}

fn data_package_files(id: &str, version: &str, migrations: &[(&str, &str)]) -> (PathBuf, Package) {
    let dir = std::env::temp_dir().join(format!(
        "ecom-plugin-data-{id}-{version}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("migrations")).expect("migration dir");
    let manifest = format!(
        "id = \"{id}\"\nversion = \"{version}\"\nhost_api = \"^1.0\"\nname = \"Data\"\n\
         [capabilities]\nstorage = true\ncustom_fields = true\n\
         [[custom_fields]]\nresource = \"product\"\nkey = \"note\"\ntype = \"short_text\"\nlabel = \"Note\"\n\
         [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n"
    );
    fs::write(dir.join("plugin.toml"), manifest).unwrap();
    fs::write(
        dir.join("component.wasm"),
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm")),
    )
    .unwrap();
    for (name, source) in migrations {
        fs::write(dir.join("migrations").join(name), source).unwrap();
    }
    let package = read_package_dir(&dir).expect("data package");
    (dir, package)
}

async fn table_exists(db: &TestDb, name: &str) -> bool {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT 1 AS n FROM information_schema.tables WHERE table_name = $1"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT 1 AS n FROM sqlite_master WHERE type = 'table' AND name = ?"
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, sql, [name.into()]))
        .await
        .unwrap()
        .is_some()
}

async fn table_prefix(db: &TestDb, plugin: &str) -> String {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => "SELECT table_prefix FROM plugin_installations WHERE key = $1",
        ecom_db::Dialect::Sqlite => "SELECT table_prefix FROM plugin_installations WHERE key = ?",
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, sql, [plugin.into()]))
        .await
        .unwrap()
        .expect("prefix")
        .try_get("", "table_prefix")
        .unwrap()
}

#[tokio::test]
async fn plugin_table_created() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.reviews", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let prefix = table_prefix(&db, "acme.reviews").await;
    let physical = format!("plg_{prefix}__reviews");
    assert!(table_exists(&db, &physical).await, "{physical}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_migration_recorded() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.recorded", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT sequence, name, checksum FROM plugin_migrations",
        ))
        .await
        .unwrap()
        .expect("migration row");
    let sequence: i32 = row.try_get("", "sequence").unwrap();
    let name: String = row.try_get("", "name").unwrap();
    let checksum: String = row.try_get("", "checksum").unwrap();
    assert_eq!(sequence, 1);
    assert_eq!(name, "0001_reviews.toml");
    assert_eq!(checksum.len(), 64);
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn destructive_plugin_migration_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.drop", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate v1");
    let (dir2, mut next) = data_package_files(
        "acme.drop",
        "2.0.0",
        &[
            ("0001_reviews.toml", REVIEW_MIGRATION),
            ("0002_drop.toml", DROP_MIGRATION),
        ],
    );
    next.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    let err = host
        .install_package_approved(next)
        .await
        .expect_err("drop refused");
    assert!(err.message.contains("destructive"), "{}", err.message);
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(dir2);
}

#[tokio::test]
async fn plugin_storage_round_trip() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.store", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    let inserted = probe(&host, &tenant, "acme.store", "storage-insert hello").await;
    assert!(inserted.starts_with("ok:"), "{inserted}");
    let selected = probe(&host, &tenant, "acme.store", "storage-select reviews").await;
    assert!(selected.contains("hello"), "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_isolates_stores() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.iso", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let a = TenantContext::new(stores.store_a, "test");
    let b = TenantContext::new(stores.store_b, "test");
    probe(&host, &a, "acme.iso", "storage-insert only-a").await;
    let seen = probe(&host, &b, "acme.iso", "storage-select reviews").await;
    assert!(!seen.contains("only-a"), "{seen}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_rejects_other_plugin() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir_a, a) = data_package("acme.one", "1.0.0", REVIEW_MIGRATION);
    let (dir_b, b) = data_package(
        "acme.two",
        "1.0.0",
        "[[operations]]\nop = \"create_table\"\ntable = \"notes\"\ncolumns = [{ name = \"body\", type = \"text\", nullable = false }]\n",
    );
    host.install_package_approved(a).await.expect("a");
    host.install_package_approved(b).await.expect("b");
    let tenant = TenantContext::new(stores.store_a, "test");
    let denied = probe(&host, &tenant, "acme.two", "storage-select reviews").await;
    assert_eq!(denied, "denied");
    let _ = fs::remove_dir_all(dir_a);
    let _ = fs::remove_dir_all(dir_b);
}

#[tokio::test]
async fn plugin_storage_rejects_core_table() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.core", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    let denied = probe(&host, &tenant, "acme.core", "storage-select products").await;
    assert_eq!(denied, "denied");
    let _ = fs::remove_dir_all(dir);
}

async fn seed_product(db: &TestDb, store_id: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Tee', 'tee', 'active', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES (?, ?, 'Tee', 'tee', 'active', datetime('now'), datetime('now'))"
        }
    };
    let store = match db.db().dialect() {
        ecom_db::Dialect::Postgres => store_id.to_string().into(),
        ecom_db::Dialect::Sqlite => store_id.as_bytes().to_vec().into(),
    };
    let product = match db.db().dialect() {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    };
    let tx = db
        .db()
        .begin_tenant(store_id, "test", false)
        .await
        .expect("tenant");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [product, store],
        ))
        .await
        .expect("product");
    tx.commit().await.expect("commit product");
    id
}

#[tokio::test]
async fn custom_field_on_core_record() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let product = seed_product(&db, stores.store_a).await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.fields", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    host.enable_for_store(&tenant, "acme.fields")
        .await
        .expect("enable");
    let written = probe(
        &host,
        &tenant,
        "acme.fields",
        &format!("custom-set {product} soft"),
    )
    .await;
    assert!(written.starts_with("ok:"), "{written}");
    let extensions = host
        .record_extensions(&tenant, "product", product)
        .await
        .expect("extensions");
    assert_eq!(extensions["acme.fields"]["note"], "soft");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn custom_field_requires_grant() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let product = seed_product(&db, stores.store_a).await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.nogrant", "1.0.0", REVIEW_MIGRATION);
    host.install_package(package).await.expect("install");
    host.grant_capability("acme.nogrant", "1.0.0", "storage", "")
        .await
        .expect("grant storage");
    host.deny_capability("acme.nogrant", "1.0.0", "custom_fields", "")
        .await
        .expect("deny custom fields");
    let tenant = TenantContext::new(stores.store_a, "test");
    host.enable_for_store(&tenant, "acme.nogrant")
        .await
        .expect("enable");
    let denied = probe(
        &host,
        &tenant,
        "acme.nogrant",
        &format!("custom-set {product} soft"),
    )
    .await;
    assert_eq!(denied, "denied");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn custom_field_isolates_stores() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let product = seed_product(&db, stores.store_a).await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.cfiso", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("activate");
    let a = TenantContext::new(stores.store_a, "test");
    let b = TenantContext::new(stores.store_b, "test");
    host.enable_for_store(&a, "acme.cfiso")
        .await
        .expect("enable a");
    probe(
        &host,
        &a,
        "acme.cfiso",
        &format!("custom-set {product} soft"),
    )
    .await;
    let extensions = host
        .record_extensions(&b, "product", product)
        .await
        .expect("store b");
    assert!(extensions.get("acme.cfiso").is_none(), "{extensions}");
    let _ = fs::remove_dir_all(dir);
}

const UNIQUE_REVIEW_MIGRATION: &str = r#"
[[operations]]
op = "create_table"
table = "reviews"
columns = [
  { name = "body", type = "text", nullable = false },
]
indexes = [
  { columns = ["body"], unique = true },
]
"#;

const RATING_MIGRATION: &str = r#"
[[operations]]
op = "add_column"
table = "reviews"
column = { name = "rating", type = "integer", nullable = true }
"#;

#[tokio::test]
async fn plugin_two_migrations_activate() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package_files(
        "acme.pair",
        "1.0.0",
        &[
            ("0001_reviews.toml", REVIEW_MIGRATION),
            ("0002_rating.toml", RATING_MIGRATION),
        ],
    );
    host.install_package_approved(package)
        .await
        .expect("two migrations");
    let prefix = table_prefix(&db, "acme.pair").await;
    assert!(table_exists(&db, &format!("plg_{prefix}__reviews")).await);
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_upgrade_without_migrations_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.keep", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package).await.expect("v1");
    let (dir2, mut next) = data_package("acme.keep", "2.0.0", REVIEW_MIGRATION);
    next.migrations.clear();
    next.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    let err = host
        .install_package_approved(next)
        .await
        .expect_err("missing migrations");
    assert!(err.message.contains("previously applied"), "{}", err.message);
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(dir2);
}

#[tokio::test]
async fn plugin_storage_requires_grant() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.nostore", "1.0.0", REVIEW_MIGRATION);
    host.install_package(package).await.expect("install");
    host.deny_capability("acme.nostore", "1.0.0", "storage", "")
        .await
        .expect("deny storage");
    host.grant_capability("acme.nostore", "1.0.0", "custom_fields", "")
        .await
        .expect("grant fields");
    let tenant = TenantContext::new(stores.store_a, "test");
    let denied = probe(&host, &tenant, "acme.nostore", "storage-insert hello").await;
    assert_eq!(denied, "denied");
    let _ = fs::remove_dir_all(dir);
}

async fn storage_case(id: &str, command_setup: &[&str]) -> (TestDb, Host, TenantContext, PathBuf) {
    storage_case_with(id, REVIEW_MIGRATION, command_setup).await
}

async fn storage_case_with(
    id: &str,
    migration: &str,
    command_setup: &[&str],
) -> (TestDb, Host, TenantContext, PathBuf) {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package(id, "1.0.0", migration);
    host.install_package_approved(package).await.expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    for command in command_setup {
        let result = probe(&host, &tenant, id, command).await;
        assert!(result.starts_with("ok:"), "{command}: {result}");
    }
    (db, host, tenant, dir)
}

#[tokio::test]
async fn plugin_storage_upsert_updates_conflict() {
    let (_db, host, tenant, dir) =
        storage_case_with("acme.upsert", UNIQUE_REVIEW_MIGRATION, &[]).await;
    probe(&host, &tenant, "acme.upsert", "storage-upsert gamma").await;
    probe(&host, &tenant, "acme.upsert", "storage-upsert gamma").await;
    let selected = probe(&host, &tenant, "acme.upsert", "storage-select reviews").await;
    assert_eq!(selected.matches("gamma").count(), 1, "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_aggregate_counts_rows() {
    let (_db, host, tenant, dir) =
        storage_case("acme.count", &["storage-insert alpha", "storage-insert beta"]).await;
    let counted = probe(&host, &tenant, "acme.count", "storage-count").await;
    assert!(counted.contains('2'), "{counted}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_batch_rolls_back() {
    let (_db, host, tenant, dir) = storage_case("acme.batch", &[]).await;
    let failed = probe(&host, &tenant, "acme.batch", "storage-batch-fail").await;
    assert!(!failed.starts_with("ok:"), "{failed}");
    let selected = probe(&host, &tenant, "acme.batch", "storage-select reviews").await;
    assert!(!selected.contains("leftover"), "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_update_and_delete_honor_limit() {
    let (_db, host, tenant, dir) = storage_case(
        "acme.limit",
        &[
            "storage-insert alpha",
            "storage-insert alpha",
            "storage-insert beta",
            "storage-insert beta",
        ],
    )
    .await;
    let updated = probe(&host, &tenant, "acme.limit", "storage-update-limit alpha").await;
    assert!(updated.contains('1'), "{updated}");
    let deleted = probe(&host, &tenant, "acme.limit", "storage-delete-limit beta").await;
    assert!(deleted.contains('1'), "{deleted}");
    let selected = probe(&host, &tenant, "acme.limit", "storage-select reviews").await;
    assert_eq!(selected.matches("updated").count(), 1, "{selected}");
    assert_eq!(selected.matches("beta").count(), 1, "{selected}");
    let prefixed = probe(&host, &tenant, "acme.limit", "storage-prefix up").await;
    assert!(prefixed.contains("updated"), "{prefixed}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_disable_hides_custom_fields_and_purge_drops_them() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let product = seed_product(&db, stores.store_a).await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.purgecf", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package).await.expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    host.enable_for_store(&tenant, "acme.purgecf")
        .await
        .expect("enable");
    probe(
        &host,
        &tenant,
        "acme.purgecf",
        &format!("custom-set {product} soft"),
    )
    .await;
    host.disable_for_store(&tenant, "acme.purgecf")
        .await
        .expect("disable");
    let hidden = host
        .record_extensions(&tenant, "product", product)
        .await
        .expect("hidden");
    assert!(hidden.get("acme.purgecf").is_none(), "{hidden}");
    let definition = definition_id(&db, stores.store_a, "acme.purgecf").await;
    insert_choice(&db, stores.store_a, definition).await;
    assert_eq!(choice_count(&db, stores.store_a, definition).await, 1);
    host.uninstall("acme.purgecf").await.expect("uninstall");
    host.purge("acme.purgecf").await.expect("purge");
    let prefix = table_prefix(&db, "acme.purgecf").await;
    assert!(!table_exists(&db, &format!("plg_{prefix}__reviews")).await);
    assert_eq!(choice_count(&db, stores.store_a, definition).await, 0);
    let _ = fs::remove_dir_all(dir);
}

async fn definition_id(db: &TestDb, store_id: Uuid, plugin: &str) -> Uuid {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id FROM custom_field_definitions WHERE store_id = $1::uuid AND plugin_id = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM custom_field_definitions WHERE store_id = ? AND plugin_id = ?"
        }
    };
    let store = match db.db().dialect() {
        ecom_db::Dialect::Postgres => store_id.to_string().into(),
        ecom_db::Dialect::Sqlite => store_id.as_bytes().to_vec().into(),
    };
    let tx = db.db().begin_tenant(store_id, "test", false).await.expect("tenant");
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, sql, [store, plugin.into()]))
        .await
        .unwrap()
        .expect("definition");
    tx.commit().await.unwrap();
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => row.try_get::<String>("", "id").unwrap().parse().unwrap(),
        ecom_db::Dialect::Sqlite => Uuid::from_slice(&row.try_get::<Vec<u8>>("", "id").unwrap()).unwrap(),
    }
}

async fn insert_choice(db: &TestDb, store_id: Uuid, definition: Uuid) {
    let id = Uuid::now_v7();
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO custom_field_choices (id, store_id, definition_id, value, label, position, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 'a', 'A', 0, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO custom_field_choices (id, store_id, definition_id, value, label, position, created_at, updated_at) \
             VALUES (?, ?, ?, 'a', 'A', 0, datetime('now'), datetime('now'))"
        }
    };
    let vals: Vec<sea_orm::Value> = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![id.to_string().into(), store_id.to_string().into(), definition.to_string().into()],
        ecom_db::Dialect::Sqlite => vec![
            id.as_bytes().to_vec().into(),
            store_id.as_bytes().to_vec().into(),
            definition.as_bytes().to_vec().into(),
        ],
    };
    let tx = db.db().begin_tenant(store_id, "test", false).await.expect("tenant");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(backend, sql, vals))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn choice_count(db: &TestDb, store_id: Uuid, definition: Uuid) -> i64 {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT COUNT(*) AS n FROM custom_field_choices WHERE store_id = $1::uuid AND definition_id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT COUNT(*) AS n FROM custom_field_choices WHERE store_id = ? AND definition_id = ?"
        }
    };
    let vals: Vec<sea_orm::Value> = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store_id.to_string().into(), definition.to_string().into()],
        ecom_db::Dialect::Sqlite => vec![store_id.as_bytes().to_vec().into(), definition.as_bytes().to_vec().into()],
    };
    let tx = db.db().begin_tenant(store_id, "test", true).await.expect("tenant");
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, sql, vals))
        .await
        .unwrap()
        .expect("count");
    tx.commit().await.unwrap();
    row.try_get::<i64>("", "n").unwrap()
}

#[tokio::test]
async fn cached_migration_tamper_refuses_approve() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let cache = std::env::temp_dir().join(format!("ecom-plugin-cache-tamper-{}", std::process::id()));
    let _ = fs::remove_dir_all(&cache);
    host.set_cache_dir(&cache);
    let (dir, package) = data_package("acme.tamper", "1.0.0", REVIEW_MIGRATION);
    host.install_package(package).await.expect("pending");
    let cached = cache
        .join("plugins")
        .join("acme.tamper")
        .join("1.0.0")
        .join("migrations")
        .join("0001_reviews.toml");
    fs::write(
        &cached,
        "[[operations]]\nop = \"create_table\"\ntable = \"stolen\"\ncolumns = [{ name = \"body\", type = \"text\", nullable = false }]\n",
    )
    .unwrap();
    let err = host
        .approve("acme.tamper", "1.0.0")
        .await
        .expect_err("tampered cache");
    assert!(err.message.contains("no longer match"), "{}", err.message);
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(cache);
}

const RATING_TABLE: &str = r#"
[[operations]]
op = "create_table"
table = "reviews"
columns = [
  { name = "body", type = "text", nullable = false },
  { name = "rating", type = "integer", nullable = true },
]
"#;

const NOT_NULL_CREATE: &str = r#"
[[operations]]
op = "create_table"
table = "reviews"
columns = [
  { name = "body", type = "text", nullable = true },
]
"#;

const NOT_NULL_SET: &str = r#"
[[operations]]
op = "set_not_null"
table = "reviews"
column = "body"
"#;

const ADD_BODY_INDEX: &str = r#"
[[operations]]
op = "add_index"
table = "reviews"
columns = ["body"]
"#;

#[tokio::test]
async fn plugin_storage_refuses_unsafe_aggregate_alias() {
    let (_db, host, tenant, dir) = storage_case("acme.alias", &["storage-insert hello"]).await;
    let refused = probe(&host, &tenant, "acme.alias", "storage-alias n FROM products --").await;
    assert!(!refused.starts_with("ok:"), "{refused}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_long_id_creates_table() {
    let db = TestDb::new().await;
    if db.db().dialect() != ecom_db::Dialect::Postgres {
        return;
    }
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert_eq!(id.len(), 63);
    let (dir, package) = data_package(id, "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package)
        .await
        .expect("long plugin id");
    let prefix = table_prefix(&db, id).await;
    assert!(prefix.len() <= 20, "{prefix}");
    let physical = format!("plg_{prefix}__reviews");
    assert!(physical.len() <= 63, "{physical}");
    assert!(table_exists(&db, &physical).await, "{physical}");
    let tenant = TenantContext::new(stores.store_a, "test");
    let selected = probe(&host, &tenant, id, "storage-select reviews").await;
    assert!(selected.starts_with("ok:"), "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_set_not_null_is_enforced_or_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package_files(
        "acme.notnull",
        "1.0.0",
        &[
            ("0001_reviews.toml", NOT_NULL_CREATE),
            ("0002_required.toml", NOT_NULL_SET),
        ],
    );
    let installed = host.install_package_approved(package).await;
    if db.db().dialect() == ecom_db::Dialect::Sqlite {
        let err = installed.expect_err("sqlite refuses set_not_null");
        assert!(err.message.contains("set_not_null"), "{}", err.message);
        let recorded = migration_count(&db, "acme.notnull").await;
        assert_eq!(recorded, 1);
    } else {
        installed.expect("postgres set_not_null");
        let prefix = table_prefix(&db, "acme.notnull").await;
        let physical = format!("plg_{prefix}__reviews");
        let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
        let failed = insert_null_body(&db, stores.store_a, &physical).await;
        assert!(failed, "postgres must reject NULL");
    }
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_add_increments_rating() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.add", "1.0.0", RATING_TABLE);
    host.install_package_approved(package).await.expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    let inserted = probe(&host, &tenant, "acme.add", "storage-insert-rating alpha").await;
    assert!(inserted.starts_with("ok:"), "{inserted}");
    let updated = probe(&host, &tenant, "acme.add", "storage-add alpha").await;
    assert!(updated.contains('1'), "{updated}");
    let selected = probe(&host, &tenant, "acme.add", "storage-select-rating").await;
    assert!(selected.contains('3'), "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_select_pages_with_cursor() {
    let (_db, host, tenant, dir) = storage_case(
        "acme.page",
        &["storage-insert alpha", "storage-insert beta"],
    )
    .await;
    let first = probe(&host, &tenant, "acme.page", "storage-page 1").await;
    let cursor = first
        .split("next-cursor: Some(\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or("")
        .to_string();
    assert!(!cursor.is_empty(), "{first}");
    let second = probe(&host, &tenant, "acme.page", &format!("storage-page 1 {cursor}")).await;
    assert_ne!(
        first.contains("alpha"),
        second.contains("alpha"),
        "{first} / {second}"
    );
    assert!(
        first.contains("beta") || second.contains("beta"),
        "{first} / {second}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_migration_gap_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let dir = std::env::temp_dir().join(format!("ecom-plugin-gap-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("migrations")).unwrap();
    fs::write(
        dir.join("plugin.toml"),
        "id = \"acme.gap\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Data\"\n[capabilities]\nstorage = true\n[[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("component.wasm"),
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm")),
    )
    .unwrap();
    fs::write(dir.join("migrations").join("0001_reviews.toml"), REVIEW_MIGRATION).unwrap();
    fs::write(dir.join("migrations").join("0003_rating.toml"), RATING_MIGRATION).unwrap();
    let err = read_package_dir(&dir).expect_err("gap");
    assert!(err.message.contains("without gaps"), "{}", err.message);
    let _ = host;
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_table_limit_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let mut migration = String::new();
    for index in 0..21 {
        migration.push_str(&format!(
            "[[operations]]\nop = \"create_table\"\ntable = \"t{index}\"\ncolumns = [{{ name = \"body\", type = \"text\", nullable = false }}]\n"
        ));
    }
    let (dir, package) = data_package("acme.many", "1.0.0", &migration);
    let err = host
        .install_package_approved(package)
        .await
        .expect_err("table limit");
    assert!(err.message.contains("table limit"), "{}", err.message);
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_add_index_on_existing_table() {
    let db = TestDb::new().await;
    if db.db().dialect() != ecom_db::Dialect::Postgres {
        return;
    }
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.idx", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package).await.expect("v1");
    let (dir2, mut next) = data_package_files(
        "acme.idx",
        "2.0.0",
        &[
            ("0001_reviews.toml", REVIEW_MIGRATION),
            ("0002_index.toml", ADD_BODY_INDEX),
        ],
    );
    next.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    host.install_package_approved(next).await.expect("index");
    let prefix = table_prefix(&db, "acme.idx").await;
    let index = format!("plg_{prefix}__reviews_body_idx");
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT 1 AS n FROM pg_indexes WHERE indexname = $1",
            [index.clone().into()],
        ))
        .await
        .unwrap();
    assert!(row.is_some(), "{index}");
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(dir2);
}

async fn migration_count(db: &TestDb, plugin: &str) -> i64 {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT COUNT(*) AS n FROM plugin_migrations m JOIN plugin_installations i ON i.id = m.plugin_id WHERE i.key = $1"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT COUNT(*) AS n FROM plugin_migrations m JOIN plugin_installations i ON i.id = m.plugin_id WHERE i.key = ?"
        }
    };
    db.db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, sql, [plugin.into()]))
        .await
        .unwrap()
        .expect("count")
        .try_get("", "n")
        .unwrap()
}

async fn insert_null_body(db: &TestDb, store_id: Uuid, physical: &str) -> bool {
    let id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO {physical} (id, store_id, body, created_at, updated_at) VALUES ($1::uuid, $2::uuid, NULL, now(), now())"
    );
    let tx = db.db().begin_tenant(store_id, "test", false).await.expect("tenant");
    let result = tx
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            [id.to_string().into(), store_id.to_string().into()],
        ))
        .await;
    let _ = tx.rollback().await;
    result.is_err()
}

const TYPED_MIGRATION: &str = r#"
[[operations]]
op = "create_table"
table = "items"
columns = [
  { name = "product_id", type = "ref", resource = "product", nullable = false },
  { name = "amount", type = "decimal", nullable = false },
  { name = "payload", type = "json", nullable = false },
]
"#;

const UNIQUE_BODY_INDEX: &str = r#"
[[operations]]
op = "add_index"
table = "reviews"
columns = ["body"]
unique = true
"#;

#[tokio::test]
async fn plugin_storage_select_honors_order() {
    let (_db, host, tenant, dir) = storage_case(
        "acme.order",
        &[
            "storage-insert alpha",
            "storage-insert beta",
            "storage-insert hello",
            "storage-insert help",
        ],
    )
    .await;
    let selected = probe(&host, &tenant, "acme.order", "storage-order-desc").await;
    let help = selected.find("help").expect("help");
    let hello = selected.find("hello").expect("hello");
    assert!(help < hello, "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_sum_and_avg_return_values() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.agg", "1.0.0", RATING_TABLE);
    host.install_package_approved(package).await.expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    probe(&host, &tenant, "acme.agg", "storage-insert-rating alpha").await;
    let sum = probe(&host, &tenant, "acme.agg", "storage-sum").await;
    let avg = probe(&host, &tenant, "acme.agg", "storage-avg").await;
    assert!(sum.contains('1') && !sum.contains("Null"), "{sum}");
    assert!(avg.contains('1') && !avg.contains("Null"), "{avg}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_storage_typed_columns_round_trip() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.typed", "1.0.0", TYPED_MIGRATION);
    host.install_package_approved(package).await.expect("activate");
    let tenant = TenantContext::new(stores.store_a, "test");
    let product = Uuid::now_v7();
    let inserted = probe(
        &host,
        &tenant,
        "acme.typed",
        &format!("storage-insert-typed {product}"),
    )
    .await;
    assert!(inserted.starts_with("ok:"), "{inserted}");
    let selected = probe(&host, &tenant, "acme.typed", "storage-select-typed").await;
    assert!(selected.contains("Decimal") || selected.contains("1.5"), "{selected}");
    assert!(selected.contains("Json"), "{selected}");
    assert!(!selected.contains("Null"), "{selected}");
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test]
async fn plugin_concurrent_index_retry_requires_valid_match() {
    let db = TestDb::new().await;
    if db.db().dialect() != ecom_db::Dialect::Postgres {
        return;
    }
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let host = Host::new(db.db().clone()).expect("host");
    let (dir, package) = data_package("acme.uidx", "1.0.0", REVIEW_MIGRATION);
    host.install_package_approved(package).await.expect("v1");
    let tenant = TenantContext::new(stores.store_a, "test");
    probe(&host, &tenant, "acme.uidx", "storage-insert dup").await;
    probe(&host, &tenant, "acme.uidx", "storage-insert dup").await;
    let (dir2, mut next) = data_package_files(
        "acme.uidx",
        "2.0.0",
        &[
            ("0001_reviews.toml", REVIEW_MIGRATION),
            ("0002_unique.toml", UNIQUE_BODY_INDEX),
        ],
    );
    next.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    let err = host
        .install_package_approved(next)
        .await
        .expect_err("unique index");
    assert!(!err.message.is_empty());
    let prefix = table_prefix(&db, "acme.uidx").await;
    let index = format!("plg_{prefix}__reviews_body_idx");
    assert!(!index_valid(&db, &index).await, "{index}");
    assert_eq!(migration_count(&db, "acme.uidx").await, 1);
    let (dir3, mut retry) = data_package_files(
        "acme.uidx",
        "2.0.0",
        &[
            ("0001_reviews.toml", REVIEW_MIGRATION),
            ("0002_unique.toml", UNIQUE_BODY_INDEX),
        ],
    );
    retry.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    let retry_err = host.approve("acme.uidx", "2.0.0").await.expect_err("invalid index");
    assert!(!retry_err.message.is_empty());
    assert_eq!(migration_count(&db, "acme.uidx").await, 1);
    assert!(!index_valid(&db, &index).await || migration_count(&db, "acme.uidx").await == 1);

    let host2 = Host::new(db.db().clone()).expect("host");
    let (dir4, package4) = data_package("acme.widx", "1.0.0", RATING_TABLE);
    host2.install_package_approved(package4).await.expect("rating");
    let prefix = table_prefix(&db, "acme.widx").await;
    let physical = format!("plg_{prefix}__reviews");
    let wrong = format!("{physical}_rating_idx");
    let owner = ecom_db::connect(db.owner_url()).await.expect("owner");
    owner
        .conn()
        .execute_unprepared(&format!("CREATE INDEX {wrong} ON {physical} (store_id)"))
        .await
        .expect("wrong index");
    let (dir5, mut upgrade) = data_package_files(
        "acme.widx",
        "2.0.0",
        &[
            ("0001_reviews.toml", RATING_TABLE),
            ("0002_index.toml", "[[operations]]\nop = \"add_index\"\ntable = \"reviews\"\ncolumns = [\"rating\"]\n"),
        ],
    );
    upgrade.component =
        include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge-alt/component.wasm")).to_vec();
    let mismatch = host2
        .install_package_approved(upgrade)
        .await
        .expect_err("wrong index");
    assert!(mismatch.message.contains("does not match"), "{}", mismatch.message);
    assert_eq!(migration_count(&db, "acme.widx").await, 1);
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir_all(dir2);
    let _ = fs::remove_dir_all(dir3);
    let _ = fs::remove_dir_all(dir4);
    let _ = fs::remove_dir_all(dir5);
}

#[tokio::test]
async fn plugin_storage_timeout_is_two_seconds() {
    let db = TestDb::new().await;
    let stores = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    if db.db().dialect() == ecom_db::Dialect::Postgres {
        let tx = db
            .db()
            .begin_tenant(stores.store_a, "test", false)
            .await
            .expect("tenant");
        let before: String = tx
            .conn()
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SHOW statement_timeout",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "statement_timeout")
            .unwrap();
        assert_eq!(before, "15s");
        ecom_plugin_host::apply_storage_timeout(tx.conn(), db.db().dialect())
            .await
            .expect("timeout");
        let after: String = tx
            .conn()
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SHOW statement_timeout",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "statement_timeout")
            .unwrap();
        assert_eq!(after, "2s");
        tx.commit().await.unwrap();
    } else {
        let timed = ecom_plugin_host::sqlite_storage_deadline(async {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        })
        .await;
        assert!(timed.is_err());
    }
}

async fn index_valid(db: &TestDb, name: &str) -> bool {
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT i.indisvalid AS valid FROM pg_class c JOIN pg_index i ON i.indexrelid = c.oid WHERE c.relname = $1",
            [name.into()],
        ))
        .await
        .unwrap();
    row.and_then(|row| row.try_get::<bool>("", "valid").ok())
        .unwrap_or(false)
}

fn extension_package(id: &str, wasm: &[u8], manifest: &str) -> Package {
    let mut manifest = manifest.replace("id = \"acme.points\"", &format!("id = \"{id}\""));
    manifest = manifest.replace("id = \"acme.desk\"", &format!("id = \"{id}\""));
    Package {
        manifest: parse_manifest(&manifest).expect("manifest"),
        manifest_toml: manifest,
        component: wasm.to_vec(),
        source_kind: "file",
        source_ref: id.into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    }
}

fn purchase() -> serde_json::Value {
    serde_json::json!({
        "id": "cart",
        "kind": "cart",
        "currency": "USD",
        "lines": [],
        "item_total": {"amount": "10.00", "currency": "USD"},
        "discount_total": {"amount": "0.00", "currency": "USD"},
        "shipping_total": {"amount": "0.00", "currency": "USD"},
        "tax_total": {"amount": "0.00", "currency": "USD"},
        "total": {"amount": "10.00", "currency": "USD"},
        "custom_fields": "{}",
        "metadata": "{}",
    })
}

const POINTS_MANIFEST: &str = include_str!("fixtures/extension-points/plugin.toml");

#[tokio::test]
async fn bundled_components_still_load() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    for plugin in BUNDLED_PLUGINS {
        host.ensure_bundled(plugin.id).await.expect(plugin.id);
    }
}

#[tokio::test]
async fn fixture_exports_new_points() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("extension fixture loads");
}

#[tokio::test]
async fn missing_export_refused() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = "id = \"acme.missing\"\nversion = \"0.1.0\"\nhost_api = \"^1.0\"\nname = \"Missing\"\n\
         [[extensions]]\npoint = \"hook:carts.add_item.validate\"\n";
    let err = host
        .install_package_approved(extension_package(
            "acme.missing",
            FIXTURE_PAYMENT_WASM,
            manifest,
        ))
        .await
        .expect_err("declared hook without export");
    assert_eq!(err.code, "invalid_package");
}

async fn enable_points(host: &Host, db: &TestDb, id: &str) -> ecom_kernel::TenantContext {
    let stores = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let tenant = ecom_kernel::TenantContext::new(stores.store_a, "test");
    host.enable_for_store(&tenant, id).await.expect("enable");
    tenant
}

#[tokio::test]
async fn hook_order_priority_then_plugin_id() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let stores = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let tenant = ecom_kernel::TenantContext::new(stores.store_a, "test");
    for (id, priority) in [("acme.bbb", 100), ("acme.aaa", 100), ("acme.zzz", 1)] {
        let manifest = POINTS_MANIFEST
            .replace("id = \"acme.points\"", &format!("id = \"{id}\""))
            .replace("priority = 100", &format!("priority = {priority}"));
        host.install_package_approved(extension_package(id, FIXTURE_EXTENSION_WASM, &manifest))
            .await
            .expect(id);
        host.enable_for_store(&tenant, id).await.expect("enable");
    }
    let out = host
        .plugins()
        .dispatch_hook(&tenant, "hook:carts.add_item.validate", serde_json::json!({}))
        .await
        .expect("hooks");
    let order: Vec<String> = out["order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(order, ["acme.zzz", "acme.aaa", "acme.bbb"]);
}

#[tokio::test]
async fn calculator_returns_amount() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    let out = host
        .plugins()
        .compute_calculator(&tenant, "acme.points", "flat", purchase())
        .await
        .expect("calculator");
    assert_eq!(out[0]["amount"]["amount"], "4.00");
}

#[tokio::test]
async fn plugin_job_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    host.plugins()
        .handle_route(
            &tenant,
            "acme.points",
            "admin",
            "POST",
            "/enqueue",
            Some(serde_json::json!({})),
        )
        .await
        .expect("enqueue");
    let plugins = std::sync::Arc::new(host.plugins());
    let mut jobs = ecom_jobs::Jobs::new(ecom_kernel::Db::new(db.db().clone()));
    jobs.hold_plugins(plugins);
    jobs.run_once().await.expect("run job");
    jobs.run_once().await.expect("job stays done");
}

fn desk_package() -> Package {
    Package {
        manifest: parse_manifest(DESK_MANIFEST).expect("desk"),
        manifest_toml: DESK_MANIFEST.into(),
        component: DESK_WASM.to_vec(),
        source_kind: "file",
        source_ref: "plugins/acme.desk".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: vec![(
            "0001_notes.toml".into(),
            include_str!("../../../plugins/acme.desk/migrations/0001_notes.toml").into(),
        )],
    }
}

#[tokio::test]
async fn extension_hook_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    host.deny_capability("acme.desk", "1.0.0", "http", "api.acme.example")
        .await
        .ok();
    let out = host
        .plugins()
        .dispatch_hook(&tenant, "hook:carts.add_item.validate", serde_json::json!({}))
        .await
        .expect("hook");
    assert_eq!(out["order"], serde_json::json!(["acme.desk"]));
    let prefix = table_prefix(&db, "acme.desk").await;
    assert!(table_exists(&db, &format!("plg_{prefix}__notes")).await);
}

#[tokio::test]
async fn extension_route_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let out = host
        .plugins()
        .handle_route(&tenant, "acme.desk", "admin", "GET", "/ping", None)
        .await
        .expect("route");
    assert_eq!(out["status"], 200);
}

#[tokio::test]
async fn extension_job_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let out = host
        .plugins()
        .run_plugin_job(
            &tenant,
            &serde_json::json!({"id":"01900000-0000-7000-8000-000000000001","plugin":"acme.desk","job":"once","payload":{}}),
        )
        .await
        .expect("job");
    assert_eq!(out, serde_json::json!("done"));
}

#[tokio::test]
async fn extension_calculator_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let out = host
        .plugins()
        .compute_calculator(&tenant, "acme.desk", "desk", purchase())
        .await
        .expect("calculator");
    assert_eq!(out[0]["amount"]["amount"], "7.00");
}

#[tokio::test]
async fn extension_checkout_requirement_runs_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let rows = host
        .plugins()
        .checkout_requirements(&tenant, purchase(), false)
        .await
        .expect("requirements");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["code"], "acme.desk.desk_required");
}

#[tokio::test]
async fn disabled_plugin_skips_checkout_and_job() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    host.disable_for_store(&tenant, "acme.desk")
        .await
        .expect("disable");
    let rows = host
        .plugins()
        .checkout_requirements(&tenant, purchase(), false)
        .await
        .expect("requirements");
    assert!(
        rows.iter()
            .all(|row| row["code"] != "acme.desk.desk_required"),
        "{rows:?}"
    );
    let err = host
        .plugins()
        .run_plugin_job(
            &tenant,
            &serde_json::json!({"id":"01900000-0000-7000-8000-000000000002","plugin":"acme.desk","job":"once","payload":{}}),
        )
        .await
        .expect_err("disabled job");
    assert_ne!(err.message, "done");
}

#[tokio::test]
async fn calculator_default_key_does_not_match_flat() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    let err = host
        .plugins()
        .compute_calculator(&tenant, "acme.points", "default", purchase())
        .await
        .expect_err("default is not the declared key");
    assert_eq!(err.code, "invalid");
}

#[tokio::test]
async fn hook_only_guest_loads() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/extension-hook/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.hook",
        FIXTURE_HOOK_WASM,
        manifest,
    ))
    .await
    .expect("hook-only guest");
    let tenant = enable_points(&host, &db, "acme.hook").await;
    let out = host
        .plugins()
        .dispatch_hook(&tenant, "hook:carts.add_item.validate", serde_json::json!({}))
        .await
        .expect("hook");
    assert_eq!(out["order"], serde_json::json!(["acme.hook"]));
}

#[tokio::test]
async fn extension_call_context_follows_the_request() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    let out = ecom_kernel::with_plugin_call(
        ecom_kernel::PluginCall {
            surface: "admin".into(),
            actor_kind: "staff".into(),
            actor_id: Some("staff-1".into()),
            currency: "JPY".into(),
        },
        host.plugins()
            .handle_route(&tenant, "acme.points", "admin", "GET", "/ping", None),
    )
    .await
    .expect("route");
    let body: serde_json::Value =
        serde_json::from_str(out["body"].as_str().unwrap()).expect("body");
    assert_eq!(body["currency"], "JPY");
    assert!(body["surface"].as_str().unwrap().contains("Admin"), "{body}");
    assert!(body["actor"].as_str().unwrap().contains("Staff"), "{body}");
}

#[tokio::test]
async fn failed_route_rolls_back_enqueue() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    let err = host
        .plugins()
        .handle_route(
            &tenant,
            "acme.points",
            "admin",
            "POST",
            "/enqueue-fail",
            Some(serde_json::json!({})),
        )
        .await
        .expect_err("route fails");
    assert!(!err.code.is_empty());
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin_read(&tenant).await.expect("tenant read");
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            "SELECT name FROM outbox_events WHERE name = 'plugins.run_job'",
        ))
        .await
        .expect("outbox");
    tx.rollback().await.expect("rollback");
    assert!(rows.is_empty(), "failed route left a job");
}

#[tokio::test]
async fn plugin_job_receives_outbox_id() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    host.plugins()
        .handle_route(
            &tenant,
            "acme.points",
            "admin",
            "POST",
            "/enqueue",
            Some(serde_json::json!({})),
        )
        .await
        .expect("enqueue");
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin_read(&tenant).await.expect("tenant read");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT payload::text AS payload FROM outbox_events WHERE name = 'plugins.run_job'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT payload FROM outbox_events WHERE name = 'plugins.run_job'"
        }
    };
    let payload: String = tx
        .conn()
        .query_one_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            sql,
        ))
        .await
        .expect("query")
        .expect("row")
        .try_get("", "payload")
        .expect("payload");
    tx.rollback().await.expect("rollback");
    let payload: serde_json::Value = serde_json::from_str(&payload).expect("json");
    let id = payload["id"].as_str().expect("outbox id");
    assert_ne!(id, "job");
    let plugins = std::sync::Arc::new(host.plugins());
    let mut jobs = ecom_jobs::Jobs::new(ecom_kernel::Db::new(db.db().clone()));
    jobs.hold_plugins(plugins);
    jobs.run_once().await.expect("run job");
}

fn trap_hook_manifest(id: &str, point: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"0.1.0\"\nhost_api = \"^1.0\"\nname = \"Trap hook\"\n\
         component = \"component.wasm\"\n\
         [[extensions]]\npoint = \"{point}\"\npriority = 100\n"
    )
}

async fn store_plugin_status(db: &TestDb, store: uuid::Uuid, plugin: &str) -> String {
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tenant = TenantContext::new(store, "test");
    let tx = kernel.begin_read(&tenant).await.expect("tenant");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.status AS status FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.status AS status FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store.to_string().into(), plugin.into()],
        ecom_db::Dialect::Sqlite => vec![store.as_bytes().to_vec().into(), plugin.into()],
    };
    let status = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            sql,
            values,
        ))
        .await
        .expect("status")
        .expect("row")
        .try_get("", "status")
        .expect("status");
    tx.rollback().await.expect("rollback");
    status
}

#[tokio::test]
async fn default_policy_by_point() {
    assert_eq!(default_policy("hook:carts.add_item.validate"), "fail");
    assert_eq!(default_policy("route"), "fail");
    assert_eq!(default_policy("checkout_requirement"), "fail");
    assert_eq!(default_policy("hook:carts.add_item.observe"), "skip");
    assert_eq!(default_policy("calculator:promotion"), "skip");
    assert_eq!(default_policy("provider:search"), "fallback");
    assert_eq!(default_policy("provider:delivery_rate"), "fallback");
    assert_eq!(default_policy("job"), "retry");
}

#[tokio::test]
async fn operator_override_wins() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.trap", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.trap",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    host.set_policy("acme.trap", "hook:carts.add_item.validate", "skip", None)
        .await
        .expect("override");
    assert_eq!(
        host.effective_policy("acme.trap", "hook:carts.add_item.validate")
            .await
            .expect("policy"),
        "skip"
    );
    let tenant = enable_points(&host, &db, "acme.trap").await;
    let out = host
        .plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.validate",
            serde_json::json!("trap"),
        )
        .await
        .expect("skip continues");
    assert_eq!(out["order"], serde_json::json!([]));
}

#[tokio::test]
async fn money_moving_calls_stay_fail() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/trap-payment/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.paytrap",
        FIXTURE_TRAP_PAYMENT_WASM,
        manifest,
    ))
    .await
    .expect("install");
    host.set_policy("acme.paytrap", "provider:payment", "skip", None)
        .await
        .expect("override ignored");
    let tenant = enable_points(&host, &db, "acme.paytrap").await;
    let err = host
        .plugins()
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "payment".into(),
                provider: "acme.paytrap:offline".into(),
                owner_id: Some("pm_1".into()),
                config: serde_json::json!({}),
                operation: "charge".into(),
                idempotency_key: "pay-1".into(),
                payload: serde_json::json!({
                    "payment_id": "pay-1",
                    "payment_number": "pay-1",
                    "amount": {"amount": "10.00", "currency": "USD"},
                    "purchase": purchase(),
                    "initiator": "customer",
                    "provider_data": "{}",
                }),
            },
        )
        .await
        .expect_err("money-moving trap stays fail");
    assert_eq!(err.code, "ambiguous");
}

#[tokio::test]
async fn fail_hook_trap_fails_operation() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.trap", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.trap",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.trap").await;
    let err = host
        .plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.validate",
            serde_json::json!("trap"),
        )
        .await
        .expect_err("fail hook");
    assert_eq!(err.code, "plugin_unavailable");
}

#[tokio::test]
async fn skip_hook_trap_continues() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.skip", "hook:carts.add_item.observe");
    host.install_package_approved(extension_package(
        "acme.skip",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.skip").await;
    let out = host
        .plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.observe",
            serde_json::json!("trap"),
        )
        .await
        .expect("skip continues");
    assert_eq!(out["order"], serde_json::json!([]));
}

#[tokio::test]
async fn fallback_provider_trap_uses_alternative() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let working = include_str!(concat!(env!("OUT_DIR"), "/delivery-rate/plugin.toml"));
    host.install_package(Package {
        manifest: parse_manifest(working).unwrap(),
        manifest_toml: working.into(),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/delivery-rate/component.wasm"))
            .to_vec(),
        source_kind: "file",
        source_ref: "delivery".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    })
    .await
    .expect("working delivery");
    let manifest = include_str!("fixtures/trap-delivery/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.rates",
        FIXTURE_TRAP_DELIVERY_WASM,
        manifest,
    ))
    .await
    .expect("install");
    host.set_policy(
        "acme.rates",
        "provider:delivery_rate",
        "fallback",
        Some("ecom.fixture.delivery:internal"),
    )
    .await
    .expect("fallback");
    let tenant = enable_points(&host, &db, "acme.rates").await;
    host.enable_for_store(&tenant, "ecom.fixture.delivery")
        .await
        .expect("enable fallback");
    let request = serde_json::json!({
        "parcel": {
            "key": "p1",
            "stock_location_id": "loc",
            "origin": {"line1": "1 Main", "city": "Town", "country": "US"},
            "items": [],
            "currency": "USD",
        },
        "calculator_amount": {"amount": "5.00", "currency": "USD"},
    });
    let out = host
        .plugins()
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "delivery-rate".into(),
                provider: "acme.rates:trap".into(),
                owner_id: Some("dm_1".into()),
                operation: "estimates".into(),
                payload: serde_json::json!([request]),
                ..Default::default()
            },
        )
        .await
        .expect("fallback estimates");
    assert!(out.is_array(), "{out}");
}

#[tokio::test]
async fn retry_job_trap_requeues() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/trap-job/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.trapjob",
        FIXTURE_TRAP_JOB_WASM,
        manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.trapjob").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let mut tx = kernel.begin(&tenant).await.expect("enqueue tx");
    tx.enqueue(
        "plugins.run_job",
        &serde_json::json!({"plugin":"acme.trapjob","job":"once","payload":{}}).to_string(),
    )
    .await
    .expect("enqueue");
    tx.commit().await.expect("commit");
    let plugins = std::sync::Arc::new(host.plugins());
    let mut jobs = ecom_jobs::Jobs::new(ecom_kernel::Db::new(db.db().clone()));
    jobs.hold_plugins(plugins);
    let err = jobs.run_once().await.expect_err("trap requeues");
    assert!(!err.to_string().is_empty());
    let tx = kernel.begin_read(&tenant).await.expect("read");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT status, attempts FROM outbox_events WHERE name = 'plugins.run_job'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT status, attempts FROM outbox_events WHERE name = 'plugins.run_job'"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            sql,
        ))
        .await
        .expect("outbox")
        .expect("row");
    let status: String = row.try_get("", "status").expect("status");
    tx.rollback().await.expect("rollback");
    assert_ne!(status, "failed");
    assert_ne!(status, "done");
}

#[tokio::test]
async fn breaker_suspends_one_store() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.break", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.break",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let stores = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let a = TenantContext::new(stores.store_a, "test");
    let b = TenantContext::new(stores.store_b, "test");
    host.enable_for_store(&a, "acme.break").await.expect("a");
    host.enable_for_store(&b, "acme.break").await.expect("b");
    for _ in 0..5 {
        let _ = host
            .plugins()
            .dispatch_hook(
                &a,
                "hook:carts.add_item.validate",
                serde_json::json!("trap"),
            )
            .await;
    }
    assert_eq!(
        store_plugin_status(&db, stores.store_a, "acme.break").await,
        "suspended"
    );
    assert_eq!(
        store_plugin_status(&db, stores.store_b, "acme.break").await,
        "enabled"
    );
    let still = host
        .plugins()
        .dispatch_hook(&b, "hook:carts.add_item.validate", serde_json::json!("ok"))
        .await
        .expect("store b still runs");
    assert_eq!(still["order"], serde_json::json!(["acme.break"]));
}

#[tokio::test]
async fn breaker_leaves_process_up() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.up", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.up",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.up").await;
    for _ in 0..5 {
        let _ = host
            .plugins()
            .dispatch_hook(
                &tenant,
                "hook:carts.add_item.validate",
                serde_json::json!("trap"),
            )
            .await;
    }
    host.plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.validate",
            serde_json::json!("ok"),
        )
        .await
        .expect_err("suspended fail hook");
}

#[tokio::test]
async fn bundled_default_not_suspended() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.ensure_bundled("ecom.tax").await.expect("tax");
    let stores = ecom_test_support::seed_two_stores(db.db())
        .await
        .expect("stores");
    let tenant = TenantContext::new(stores.store_a, "test");
    host.enable_for_store(&tenant, "ecom.tax")
        .await
        .expect("enable tax");
    for _ in 0..5 {
        let _ = host
            .plugins()
            .invoke_provider(
                &tenant,
                ProviderCall {
                    contract: "tax".into(),
                    provider: "internal".into(),
                    operation: "missing-op".into(),
                    payload: serde_json::json!({}),
                    ..Default::default()
                },
            )
            .await;
    }
    assert_eq!(
        store_plugin_status(&db, stores.store_a, "ecom.tax").await,
        "enabled"
    );
}

#[tokio::test]
async fn memory_limit_traps_growth() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.mem", "hook:carts.add_item.observe");
    host.install_package_approved(extension_package(
        "acme.mem",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.mem").await;
    let out = host
        .plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.observe",
            serde_json::json!("grow"),
        )
        .await
        .expect("memory trap follows skip");
    assert_eq!(out["order"], serde_json::json!([]));
}

async fn breaker_count(db: &TestDb, store: uuid::Uuid, plugin: &str) -> i32 {
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tenant = TenantContext::new(store, "test");
    let tx = kernel.begin_read(&tenant).await.expect("tenant");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT b.failure_count AS failure_count FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT b.failure_count AS failure_count FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = ? AND i.key = ?"
        }
    };
    let values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store.to_string().into(), plugin.into()],
        ecom_db::Dialect::Sqlite => vec![store.as_bytes().to_vec().into(), plugin.into()],
    };
    let count = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            sql,
            values,
        ))
        .await
        .expect("count")
        .map(|row| row.try_get("", "failure_count").unwrap_or(0))
        .unwrap_or(0);
    tx.rollback().await.expect("rollback");
    count
}

async fn breaker_retry_set(db: &TestDb, store: uuid::Uuid, plugin: &str) -> bool {
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tenant = TenantContext::new(store, "test");
    let tx = kernel.begin_read(&tenant).await.expect("tenant");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT b.retry_at IS NOT NULL AS retry_set FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT b.retry_at IS NOT NULL AS retry_set FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = ? AND i.key = ?"
        }
    };
    let values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store.to_string().into(), plugin.into()],
        ecom_db::Dialect::Sqlite => vec![store.as_bytes().to_vec().into(), plugin.into()],
    };
    let set = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            sql,
            values,
        ))
        .await
        .expect("retry")
        .map(|row| match db.db().dialect() {
            ecom_db::Dialect::Postgres => row.try_get::<bool>("", "retry_set").unwrap_or(false),
            ecom_db::Dialect::Sqlite => row.try_get::<i32>("", "retry_set").unwrap_or(0) != 0,
        })
        .unwrap_or(false);
    tx.rollback().await.expect("rollback");
    set
}

#[tokio::test]
async fn concurrent_breaker_keeps_every_failure() {
    for _ in 0..3 {
        let db = TestDb::new().await;
        let host = Host::new(db.db().clone()).expect("host");
        let manifest = trap_hook_manifest("acme.race", "hook:carts.add_item.validate");
        host.install_package_approved(extension_package(
            "acme.race",
            FIXTURE_TRAP_HOOK_WASM,
            &manifest,
        ))
        .await
        .expect("install");
        let stores = ecom_test_support::seed_two_stores(db.db())
            .await
            .expect("stores");
        let a = TenantContext::new(stores.store_a, "test");
        let b = TenantContext::new(stores.store_b, "test");
        host.enable_for_store(&a, "acme.race")
            .await
            .expect("enable a");
        host.enable_for_store(&b, "acme.race")
            .await
            .expect("enable b");
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let host = host.clone();
            let tenant = a.clone();
            tasks.push(tokio::spawn(async move {
                let _ = host
                    .plugins()
                    .dispatch_hook(
                        &tenant,
                        "hook:carts.add_item.validate",
                        serde_json::json!("trap"),
                    )
                    .await;
            }));
        }
        for _ in 0..3 {
            let host = host.clone();
            let tenant = b.clone();
            tasks.push(tokio::spawn(async move {
                let _ = host
                    .plugins()
                    .dispatch_hook(
                        &tenant,
                        "hook:carts.add_item.validate",
                        serde_json::json!("trap"),
                    )
                    .await;
            }));
        }
        for task in tasks {
            task.await.expect("join");
        }
        assert_eq!(breaker_count(&db, stores.store_a, "acme.race").await, 5);
        assert_eq!(
            store_plugin_status(&db, stores.store_a, "acme.race").await,
            "suspended"
        );
        assert_eq!(breaker_count(&db, stores.store_b, "acme.race").await, 3);
        assert_eq!(
            store_plugin_status(&db, stores.store_b, "acme.race").await,
            "enabled"
        );
    }
}

#[tokio::test]
async fn checkout_requirements_return_while_cart_write_is_held() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("cart write");
    let rows = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ecom_kernel::with_held_tx(
            &tx,
            ecom_kernel::with_enabled_plugins(
                vec!["acme.desk".into()],
                host.plugins()
                    .checkout_requirements(&tenant, purchase(), false),
            ),
        ),
    )
    .await
    .expect("checkout requirements must not wait on a second connection")
    .expect("requirements");
    tx.rollback().await.expect("rollback");
    assert_eq!(rows[0]["code"], "acme.desk.desk_required");
}

#[tokio::test]
async fn fail_job_marks_outbox_failed() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/trap-job/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.trapjob",
        FIXTURE_TRAP_JOB_WASM,
        manifest,
    ))
    .await
    .expect("install");
    host.set_policy("acme.trapjob", "job", "fail", None)
        .await
        .expect("fail policy");
    let tenant = enable_points(&host, &db, "acme.trapjob").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let mut tx = kernel.begin(&tenant).await.expect("enqueue tx");
    tx.enqueue(
        "plugins.run_job",
        &serde_json::json!({"plugin":"acme.trapjob","job":"once","payload":{}}).to_string(),
    )
    .await
    .expect("enqueue");
    tx.commit().await.expect("commit");
    let plugins = std::sync::Arc::new(host.plugins());
    let mut jobs = ecom_jobs::Jobs::new(ecom_kernel::Db::new(db.db().clone()));
    jobs.hold_plugins(plugins);
    let _ = jobs.run_once().await;
    let tx = kernel.begin_read(&tenant).await.expect("read");
    let row = tx
        .conn()
        .query_one_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            "SELECT status FROM outbox_events WHERE name = 'plugins.run_job'",
        ))
        .await
        .expect("outbox")
        .expect("row");
    let status: String = row.try_get("", "status").expect("status");
    tx.rollback().await.expect("rollback");
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn shipping_calculator_trap_falls_back() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("working calculator");
    let manifest = include_str!("fixtures/trap-calculator/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.shipcalc",
        FIXTURE_TRAP_CALCULATOR_WASM,
        manifest,
    ))
    .await
    .expect("trap calculator");
    host.set_policy(
        "acme.shipcalc",
        "calculator:shipping",
        "fallback",
        Some("acme.points:flat"),
    )
    .await
    .expect("fallback");
    let tenant = enable_points(&host, &db, "acme.shipcalc").await;
    host.enable_for_store(&tenant, "acme.points")
        .await
        .expect("enable fallback");
    let out = host
        .plugins()
        .compute_calculator(&tenant, "acme.shipcalc", "trap", purchase())
        .await
        .expect("fallback calculator");
    assert_eq!(out[0]["amount"]["amount"], "4.00");

    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("working calculator");
    host.install_package_approved(extension_package(
        "acme.shipcalc",
        FIXTURE_TRAP_CALCULATOR_WASM,
        include_str!("fixtures/trap-calculator/plugin.toml"),
    ))
    .await
    .expect("trap calculator");
    let tenant = enable_points(&host, &db, "acme.shipcalc").await;
    host.enable_for_store(&tenant, "acme.points")
        .await
        .expect("enable default fallback");
    let out = host
        .plugins()
        .compute_calculator(&tenant, "acme.shipcalc", "trap", purchase())
        .await
        .expect("default fallback calculator");
    assert_eq!(out[0]["amount"]["amount"], "4.00");
}

#[tokio::test]
async fn suspended_delivery_provider_still_falls_back() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let working = include_str!(concat!(env!("OUT_DIR"), "/delivery-rate/plugin.toml"));
    host.install_package(Package {
        manifest: parse_manifest(working).unwrap(),
        manifest_toml: working.into(),
        component: include_bytes!(concat!(env!("OUT_DIR"), "/delivery-rate/component.wasm"))
            .to_vec(),
        source_kind: "file",
        source_ref: "delivery".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    })
    .await
    .expect("working delivery");
    let manifest = include_str!("fixtures/trap-delivery/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.rates",
        FIXTURE_TRAP_DELIVERY_WASM,
        manifest,
    ))
    .await
    .expect("install");
    host.set_policy(
        "acme.rates",
        "provider:delivery_rate",
        "fallback",
        Some("ecom.fixture.delivery:internal"),
    )
    .await
    .expect("fallback");
    let tenant = enable_points(&host, &db, "acme.rates").await;
    host.enable_for_store(&tenant, "ecom.fixture.delivery")
        .await
        .expect("enable fallback");
    let request = serde_json::json!({
        "parcel": {
            "key": "p1",
            "stock_location_id": "loc",
            "origin": {"line1": "1 Main", "city": "Town", "country": "US"},
            "items": [],
            "currency": "USD",
        },
        "calculator_amount": {"amount": "5.00", "currency": "USD"},
    });
    for _ in 0..5 {
        host.plugins()
            .invoke_provider(
                &tenant,
                ProviderCall {
                    contract: "delivery-rate".into(),
                    provider: "acme.rates:trap".into(),
                    owner_id: Some("dm_1".into()),
                    operation: "estimates".into(),
                    payload: serde_json::json!([request.clone()]),
                    ..Default::default()
                },
            )
            .await
            .expect("fallback while counting");
    }
    let out = host
        .plugins()
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "delivery-rate".into(),
                provider: "acme.rates:trap".into(),
                owner_id: Some("dm_1".into()),
                operation: "estimates".into(),
                payload: serde_json::json!([request]),
                ..Default::default()
            },
        )
        .await
        .expect("suspended still falls back");
    assert!(out.is_array(), "{out}");
}

#[tokio::test]
async fn half_open_probe_closes_after_success() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.probe", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.probe",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.probe").await;
    for _ in 0..5 {
        let _ = host
            .plugins()
            .dispatch_hook(
                &tenant,
                "hook:carts.add_item.validate",
                serde_json::json!("trap"),
            )
            .await;
    }
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.probe").await,
        "suspended"
    );
    assert!(breaker_retry_set(&db, tenant.store_id(), "acme.probe").await);
    host.plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.validate",
            serde_json::json!("ok"),
        )
        .await
        .expect_err("open breaker waits for retry_at");
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("retry");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE plugin_circuit_breakers SET retry_at = now() - interval '1 second'"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE plugin_circuit_breakers SET retry_at = datetime('now', '-1 second')"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            sql,
        ))
        .await
        .expect("retry_at");
    tx.commit().await.expect("commit retry");
    let mut probes = Vec::new();
    for _ in 0..2 {
        let host = host.clone();
        let tenant = tenant.clone();
        probes.push(tokio::spawn(async move {
            host.plugins()
                .dispatch_hook(
                    &tenant,
                    "hook:carts.add_item.validate",
                    serde_json::json!("trap"),
                )
                .await
        }));
    }
    let mut failed = 0;
    for probe in probes {
        if probe.await.expect("join").is_err() {
            failed += 1;
        }
    }
    assert_eq!(failed, 2);
    assert_eq!(breaker_count(&db, tenant.store_id(), "acme.probe").await, 6);
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.probe").await,
        "suspended"
    );
    let tx = kernel.begin(&tenant).await.expect("retry again");
    tx.conn()
        .execute_raw(Statement::from_string(
            db.db().conn().get_database_backend(),
            sql,
        ))
        .await
        .expect("retry_at");
    tx.commit().await.expect("commit retry");
    let out = host
        .plugins()
        .dispatch_hook(
            &tenant,
            "hook:carts.add_item.validate",
            serde_json::json!("ok"),
        )
        .await
        .expect("probe succeeds");
    assert_eq!(out["order"], serde_json::json!(["acme.probe"]));
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.probe").await,
        "enabled"
    );
}

async fn breaker_open_count(db: &TestDb, store: uuid::Uuid, plugin: &str) -> i32 {
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tenant = TenantContext::new(store, "test");
    let tx = kernel.begin_read(&tenant).await.expect("tenant");
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT b.open_count AS open_count FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT b.open_count AS open_count FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = ? AND i.key = ?"
        }
    };
    let values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store.to_string().into(), plugin.into()],
        ecom_db::Dialect::Sqlite => vec![store.as_bytes().to_vec().into(), plugin.into()],
    };
    let count = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            sql,
            values,
        ))
        .await
        .expect("open count")
        .map(|row| row.try_get("", "open_count").unwrap_or(0))
        .unwrap_or(0);
    tx.rollback().await.expect("rollback");
    count
}

#[tokio::test]
async fn shipping_fallback_failure_returns_unavailable() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/trap-calculator/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.shipcalc",
        FIXTURE_TRAP_CALCULATOR_WASM,
        manifest,
    ))
    .await
    .expect("first trap");
    host.install_package_approved(extension_package(
        "acme.othercalc",
        FIXTURE_TRAP_CALCULATOR_WASM,
        &manifest.replace("acme.shipcalc", "acme.othercalc"),
    ))
    .await
    .expect("second trap");
    host.set_policy(
        "acme.shipcalc",
        "calculator:shipping",
        "fallback",
        Some("acme.othercalc:trap"),
    )
    .await
    .expect("fallback");
    let tenant = enable_points(&host, &db, "acme.shipcalc").await;
    host.enable_for_store(&tenant, "acme.othercalc")
        .await
        .expect("enable alternative");
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        host.plugins()
            .compute_calculator(&tenant, "acme.shipcalc", "trap", purchase()),
    )
    .await
    .expect("fallback must not recurse")
    .expect_err("both calculators fail");
    assert_eq!(err.code, "plugin_unavailable");
}

#[tokio::test]
async fn suspended_checkout_requirement_fails() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let manifest = include_str!("fixtures/trap-checkout/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.need",
        FIXTURE_TRAP_CHECKOUT_WASM,
        manifest,
    ))
    .await
    .expect("trap checkout");
    let tenant = enable_points(&host, &db, "acme.need").await;
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("desk");
    for _ in 0..5 {
        let _ = host
            .plugins()
            .checkout_requirements(&tenant, purchase(), false)
            .await;
    }
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.need").await,
        "suspended"
    );
    let err = ecom_kernel::with_enabled_plugins(
        vec!["acme.desk".into()],
        host.plugins()
            .checkout_requirements(&tenant, purchase(), false),
    )
    .await
    .expect_err("suspended checkout plugin fails");
    assert_eq!(err.code, "plugin_unavailable");
}

#[tokio::test]
async fn sqlite_checkout_keeps_skip_override() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let manifest = include_str!("fixtures/trap-checkout/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.need",
        FIXTURE_TRAP_CHECKOUT_WASM,
        manifest,
    ))
    .await
    .expect("trap checkout");
    host.set_policy("acme.need", "checkout_requirement", "skip", None)
        .await
        .expect("skip");
    let tenant = enable_points(&host, &db, "acme.need").await;
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("desk");
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("cart write");
    let rows = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ecom_kernel::with_held_tx(
            &tx,
            ecom_kernel::with_enabled_plugins(
                vec!["acme.need".into(), "acme.desk".into()],
                host.plugins()
                    .checkout_requirements(&tenant, purchase(), false),
            ),
        ),
    )
    .await
    .expect("skip override must not wait on a second connection")
    .expect("skip continues");
    tx.rollback().await.expect("rollback");
    assert!(
        rows.iter().any(|row| row["code"] == "acme.desk.desk_required"),
        "{rows:?}"
    );
}

#[tokio::test]
async fn concurrent_failures_open_the_breaker_once() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = trap_hook_manifest("acme.once", "hook:carts.add_item.validate");
    host.install_package_approved(extension_package(
        "acme.once",
        FIXTURE_TRAP_HOOK_WASM,
        &manifest,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.once").await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let host = host.clone();
        let tenant = tenant.clone();
        tasks.push(tokio::spawn(async move {
            let _ = host
                .plugins()
                .dispatch_hook(
                    &tenant,
                    "hook:carts.add_item.validate",
                    serde_json::json!("trap"),
                )
                .await;
        }));
    }
    for task in tasks {
        task.await.expect("join");
    }
    assert_eq!(breaker_count(&db, tenant.store_id(), "acme.once").await, 8);
    assert_eq!(
        breaker_open_count(&db, tenant.store_id(), "acme.once").await,
        1
    );
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.once").await,
        "suspended"
    );
}

#[tokio::test]
async fn route_half_open_probe_restores_enabled() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(extension_package(
        "acme.points",
        FIXTURE_EXTENSION_WASM,
        POINTS_MANIFEST,
    ))
    .await
    .expect("install");
    let tenant = enable_points(&host, &db, "acme.points").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("suspend");
    let lookup = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = 'acme.points'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = 'acme.points'"
        }
    };
    let lookup_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![tenant.store_id().to_string().into()],
        ecom_db::Dialect::Sqlite => vec![tenant.store_id().as_bytes().to_vec().into()],
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            lookup,
            lookup_values,
        ))
        .await
        .expect("store plugin")
        .expect("row");
    let store_plugin_id = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            uuid::Uuid::parse_str(&row.try_get::<String>("", "id").expect("id")).expect("uuid")
        }
        ecom_db::Dialect::Sqlite => {
            uuid::Uuid::from_slice(&row.try_get::<Vec<u8>>("", "id").expect("id")).expect("uuid")
        }
    };
    let suspend = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = ? AND id = ?"
        }
    };
    let id_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![
            tenant.store_id().to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            tenant.store_id().as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            suspend,
            id_values.clone(),
        ))
        .await
        .expect("suspend plugin");
    let insert = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 'open', 5, 1, now() - interval '1 second', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
             VALUES (?, ?, ?, 'open', 5, 1, datetime('now', '-1 second'), datetime('now'), datetime('now'))"
        }
    };
    let breaker_id = uuid::Uuid::now_v7();
    let insert_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![
            breaker_id.to_string().into(),
            tenant.store_id().to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            breaker_id.as_bytes().to_vec().into(),
            tenant.store_id().as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            insert,
            insert_values,
        ))
        .await
        .expect("open breaker");
    tx.commit().await.expect("commit suspend");
    let out = host
        .plugins()
        .handle_route(&tenant, "acme.points", "admin", "GET", "/ping", None)
        .await
        .expect("route probe");
    assert_eq!(out["status"], 200);
    assert_eq!(
        store_plugin_status(&db, tenant.store_id(), "acme.points").await,
        "enabled"
    );
}

#[tokio::test]
async fn checkout_requirements_without_enabled_list_return_while_cart_write_is_held() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("cart write");
    let rows = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ecom_kernel::with_held_tx(
            &tx,
            host.plugins()
                .checkout_requirements(&tenant, purchase(), false),
        ),
    )
    .await
    .expect("checkout requirements must read status on the held connection")
    .expect("requirements");
    tx.rollback().await.expect("rollback");
    assert_eq!(rows[0]["code"], "acme.desk.desk_required");
}

async fn open_breaker_for_probe(db: &TestDb, tenant: &TenantContext, plugin: &str) {
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(tenant).await.expect("open breaker");
    let lookup = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let lookup_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![tenant.store_id().to_string().into(), plugin.into()],
        ecom_db::Dialect::Sqlite => {
            vec![tenant.store_id().as_bytes().to_vec().into(), plugin.into()]
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            lookup,
            lookup_values,
        ))
        .await
        .expect("store plugin")
        .expect("row");
    let store_plugin_id = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            uuid::Uuid::parse_str(&row.try_get::<String>("", "id").expect("id")).expect("uuid")
        }
        ecom_db::Dialect::Sqlite => {
            uuid::Uuid::from_slice(&row.try_get::<Vec<u8>>("", "id").expect("id")).expect("uuid")
        }
    };
    let suspend = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = ? AND id = ?"
        }
    };
    let id_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![
            tenant.store_id().to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            tenant.store_id().as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            suspend,
            id_values,
        ))
        .await
        .expect("suspend");
    let insert = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 'open', 5, 1, now() - interval '1 second', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
             VALUES (?, ?, ?, 'open', 5, 1, datetime('now', '-1 second'), datetime('now'), datetime('now'))"
        }
    };
    let breaker_id = uuid::Uuid::now_v7();
    let insert_values = match db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![
            breaker_id.to_string().into(),
            tenant.store_id().to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            breaker_id.as_bytes().to_vec().into(),
            tenant.store_id().as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            db.db().conn().get_database_backend(),
            insert,
            insert_values,
        ))
        .await
        .expect("breaker");
    tx.commit().await.expect("commit breaker");
}

async fn wait_for_store_plugin_status(db: &TestDb, store: uuid::Uuid, plugin: &str, want: &str) {
    for _ in 0..50 {
        if store_plugin_status(db, store, plugin).await == want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(store_plugin_status(db, store, plugin).await, want);
}

#[tokio::test]
async fn sqlite_checkout_half_open_probe_restores_enabled() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package_approved(desk_package())
        .await
        .expect("desk");
    let tenant = enable_points(&host, &db, "acme.desk").await;
    open_breaker_for_probe(&db, &tenant, "acme.desk").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("cart write");
    let rows = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ecom_kernel::with_held_tx(
            &tx,
            ecom_kernel::with_enabled_plugins(
                Vec::new(),
                host.plugins()
                    .checkout_requirements(&tenant, purchase(), false),
            ),
        ),
    )
    .await
    .expect("checkout probe must not wait on a second connection")
    .expect("successful checkout probe");
    tx.rollback().await.expect("rollback");
    assert_eq!(rows[0]["code"], "acme.desk.desk_required");
    wait_for_store_plugin_status(&db, tenant.store_id(), "acme.desk", "enabled").await;
}

#[tokio::test]
async fn sqlite_checkout_failed_probe_reopens_breaker() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let manifest = include_str!("fixtures/trap-checkout/plugin.toml");
    host.install_package_approved(extension_package(
        "acme.need",
        FIXTURE_TRAP_CHECKOUT_WASM,
        manifest,
    ))
    .await
    .expect("trap checkout");
    let tenant = enable_points(&host, &db, "acme.need").await;
    open_breaker_for_probe(&db, &tenant, "acme.need").await;
    let kernel = ecom_kernel::Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("cart write");
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ecom_kernel::with_held_tx(
            &tx,
            ecom_kernel::with_enabled_plugins(
                Vec::new(),
                host.plugins()
                    .checkout_requirements(&tenant, purchase(), false),
            ),
        ),
    )
    .await
    .expect("failed probe must not wait on a second connection")
    .expect_err("failed checkout probe");
    tx.rollback().await.expect("rollback");
    assert_eq!(err.code, "plugin_unavailable");
    wait_for_store_plugin_status(&db, tenant.store_id(), "acme.need", "suspended").await;
    for _ in 0..50 {
        if breaker_open_count(&db, tenant.store_id(), "acme.need").await == 2 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        breaker_open_count(&db, tenant.store_id(), "acme.need").await,
        2
    );
}

#[tokio::test]
async fn bundled_pricing_invokes() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install("bundled:ecom.pricing").await.expect("install");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let out = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "pricing".into(),
                provider: "ecom.pricing:internal".into(),
                operation: "prices".into(),
                payload: json!({
                    "context": { "currency": "USD", "at": 0 },
                    "items": [
                        { "variant_id": first, "quantity": 1 },
                        { "variant_id": second, "quantity": 2 },
                    ],
                }),
                ..Default::default()
            },
        )
        .await
        .expect("batched prices");
    let rows = out.as_array().expect("price answers");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["priced"]["amount"]["amount"], "12.50");
    assert_eq!(rows[1]["priced"]["amount"]["currency"], "USD");
}

#[tokio::test]
async fn bundled_inventory_invokes() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install("bundled:ecom.inventory")
        .await
        .expect("install");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let variant = Uuid::now_v7();
    let out = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "inventory".into(),
                provider: "ecom.inventory:internal".into(),
                operation: "stock-levels".into(),
                payload: json!({
                    "variant_ids": [variant],
                    "location": null,
                }),
                ..Default::default()
            },
        )
        .await
        .expect("stock levels");
    assert_eq!(out[0]["on_hand"], 4);
    assert_eq!(out[0]["variant_id"], variant.to_string());
}

#[tokio::test]
async fn bundled_search_invokes() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.attach_core_services(Arc::new(Services));
    host.install("bundled:ecom.search").await.expect("install");
    let tenant = TenantContext::new(Uuid::now_v7(), "test");
    let out = host
        .invoke_provider(
            &tenant,
            ProviderCall {
                contract: "search".into(),
                provider: "ecom.search:database".into(),
                operation: "search".into(),
                payload: json!({
                    "scope": {
                        "audience": "storefront",
                        "catalog_ids": [],
                        "locale": "en",
                        "currency": "USD",
                        "prices_hidden": false,
                    },
                    "query": "lamp",
                    "filters": [],
                    "page": { "limit": 20 },
                }),
                ..Default::default()
            },
        )
        .await
        .expect("search");
    assert_eq!(out["product_ids"].as_array().expect("ids").len(), 1);
    assert_eq!(out["total"], 1);
}

#[tokio::test]
async fn plugin_new_then_build_self_tests() {
    let db = TestDb::new().await;
    let dir = std::env::temp_dir().join(format!(
        "ecom-author-{}-{}",
        std::process::id(),
        uuid_stamp()
    ));
    let _ = fs::remove_dir_all(&dir);
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ecom-plugin-sdk");
    ecom_plugin_host::plugin_new("acme.built", &dir, &sdk).expect("plugin new");
    let package_path = ecom_plugin_host::plugin_build(&dir, None).expect("plugin build");
    let bytes = fs::read(&package_path).expect("package");
    let public = fs::read(dir.join("keys/local.pub")).expect("public key");
    load_trusted_keys(
        db.db(),
        &[TrustedKey {
            publisher: "acme".into(),
            key_id: "local".into(),
            public_key: public,
        }],
    )
    .await
    .expect("trusted key");
    let package = verify_signed_archive(db.db(), &bytes, "file", package_path.display().to_string())
        .await
        .expect("verify");
    let host = Host::new(db.db().clone()).expect("host");
    host.install_package(package)
        .await
        .expect("host self-test");
    let _ = fs::remove_dir_all(&dir);
}

fn uuid_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}
