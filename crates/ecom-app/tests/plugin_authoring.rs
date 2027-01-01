use base64::Engine;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_plugin_host::Host;
use ecom_test_support::TestDb;
use std::fs;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ecom-app-{name}-{}", Uuid::now_v7()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sdk() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ecom-plugin-sdk")
}

fn trusted_from_pub(path: &std::path::Path) -> String {
    let public = fs::read(path).unwrap();
    format!(
        "acme:local:{}",
        base64::engine::general_purpose::STANDARD.encode(public)
    )
}

fn configure(db: &TestDb, mode: &str, keys: &str, cache: &std::path::Path) {
    unsafe {
        std::env::set_var("ECOM_MODE", mode);
        std::env::set_var("ECOM_DATABASE__URL", db.app_url());
        std::env::set_var("ECOM_DATABASE__MIGRATION_URL", db.owner_url());
        std::env::set_var("ECOM_PLUGINS__ALLOW_UNSIGNED", "false");
        std::env::set_var("ECOM_PLUGINS__TRUSTED_KEYS", keys);
        std::env::set_var("ECOM_PLUGINS__CACHE_DIR", cache);
        std::env::set_var("ECOM_JOBS__ENABLED", "false");
    }
}

#[tokio::test]
async fn production_plugin_build_installs_with_trusted_key() {
    let db = TestDb::new().await;
    let work = temp_dir("prod-build");
    let project = work.join("acme.prod");
    ecom_plugin_host::plugin_new("acme.prod", &project, &sdk()).unwrap();
    let package = ecom_plugin_host::plugin_build(&project, None).unwrap();
    configure(
        &db,
        "production",
        &trusted_from_pub(&project.join("keys/local.pub")),
        &work.join("cache"),
    );
    ecom_app::plugin_install(package.to_str().unwrap())
        .await
        .expect("production signed install");
}

#[tokio::test]
async fn plugin_dev_hot_swaps() {
    let db = TestDb::new().await;
    let work = temp_dir("dev-swap");
    let project = work.join("acme.swap");
    ecom_plugin_host::plugin_new("acme.swap", &project, &sdk()).unwrap();
    let package = ecom_plugin_host::plugin_build(&project, None).unwrap();
    let cache = work.join("cache");
    configure(
        &db,
        "development",
        &trusted_from_pub(&project.join("keys/local.pub")),
        &cache,
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let jwt = [9u8; 32];
    let pepper = [8u8; 32];
    let secret = [7u8; 32];
    let signing = [6u8; 32];
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    unsafe {
        std::env::set_var("ECOM_SERVER__BIND", format!("127.0.0.1:{port}"));
        std::env::set_var("ECOM_FILES_ROOT", work.join("files"));
        std::env::set_var("ECOM_AUTH__JWT_KEYS", format!("k1:{}", encode(&jwt)));
        std::env::set_var("ECOM_AUTH__TOKEN_PEPPER", encode(&pepper));
        std::env::set_var("ECOM_SECRETS__KEYS", format!("k1:{}", encode(&secret)));
        std::env::set_var("ECOM_SECRETS__SIGNING_KEY", encode(&signing));
    }
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&work).unwrap();
    ecom_app::plugin_install_with(package.to_str().unwrap(), true)
        .await
        .expect("install");
    let keys = AuthKeys::from_config(vec![("k1".into(), jwt)], pepper).unwrap();
    let identity = Db::new(db.db().clone());
    let token = issue_setup_token(&identity, &keys).await.unwrap();
    let setup = consume_setup(
        &identity,
        &keys,
        SetupInput {
            setup_token: token,
            email: "swap@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Swap".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let host = Host::new(db.db().clone()).unwrap();
    host.set_cache_dir(&cache);
    host.reload_installed().await.unwrap();
    host.enable_for_store(
        &ecom_kernel::TenantContext::new(setup.store_id, "test"),
        "acme.swap",
    )
    .await
    .unwrap();

    let server = tokio::spawn(async move {
        let _ = ecom_app::serve().await;
    });
    wait_health(port).await;
    let first = plugin_ping(port, &setup.access_token, setup.store_id).await;
    assert!(first.contains("v1"), "{first}");

    fs::write(
        project.join("src/lib.rs"),
        ecom_plugin_host::guest_source("v2"),
    )
    .unwrap();
    let manifest = fs::read_to_string(project.join("plugin.toml")).unwrap();
    fs::write(
        project.join("plugin.toml"),
        manifest.replace("version = \"1.0.0\"", "version = \"1.0.1\""),
    )
    .unwrap();
    ecom_app::plugin_dev(project.to_str().unwrap(), true)
        .await
        .expect("plugin dev");
    let mut second = String::new();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        second = plugin_ping(port, &setup.access_token, setup.store_id).await;
        if second.contains("v2") {
            break;
        }
    }
    server.abort();
    std::env::set_current_dir(previous).unwrap();
    assert!(second.contains("v2"), "{second}");
}

async fn wait_health(port: u16) {
    for _ in 0..600 {
        if http(port, "GET", "/health/live", &[], None)
            .await
            .is_ok_and(|body| body.contains("ok"))
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("server did not start");
}

async fn plugin_ping(port: u16, token: &str, store: Uuid) -> String {
    http(
        port,
        "GET",
        "/api/v1/admin/plugins/acme.swap/ping",
        &[
            ("authorization", &format!("Bearer {token}")),
            ("x-ecom-store-id", &store.to_string()),
        ],
        None,
    )
    .await
    .unwrap_or_default()
}

async fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<String, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| e.to_string())?;
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    if let Some(body) = body {
        request.push_str(body);
    }
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    stream
        .read_to_end(&mut buf)
        .await
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}
