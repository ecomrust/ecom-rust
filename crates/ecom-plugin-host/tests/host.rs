use ecom_plugin_host::{BUNDLED_TAX_WASM, Host, read_package_dir};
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
            ("0.0.1".into(), "retired".into(), "stale".into()),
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
        ("0.0.2", "retired")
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
use ecom_plugin_host::{HostConfig, Package, SmtpRelay, parse_manifest};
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
    })
    .await
    .expect("install email probe");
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
