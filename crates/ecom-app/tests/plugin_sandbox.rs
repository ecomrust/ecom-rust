use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, Plugins, TenantContext};
use ecom_plugin_host::{Host, Package, parse_manifest, read_archive_file};
use ecom_test_support::TestDb;
use std::sync::Arc;
use tower::ServiceExt;

fn desk_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/acme.desk")
}

async fn signed_desk(db: &TestDb) -> Package {
    let public = std::fs::read(desk_dir().join("keys/acme-2026-01.pub")).unwrap();
    ecom_plugin_host::load_trusted_keys(
        db.db(),
        &[ecom_plugin_host::TrustedKey {
            publisher: "acme".into(),
            key_id: "acme-2026-01".into(),
            public_key: public,
        }],
    )
    .await
    .unwrap();
    let path = desk_dir().join("dist/acme.desk-1.0.0.ecompkg");
    let bytes = read_archive_file(&path).unwrap();
    ecom_plugin_host::verify_signed_archive(db.db(), &bytes, "file", path.display().to_string())
        .await
        .unwrap()
}

async fn shop(sandbox: Option<&str>) -> (TestDb, axum::Router, String, uuid::Uuid, Host) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "sandbox@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Sandbox".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let host = Host::new(test_db.db().clone()).unwrap();
    let package = signed_desk(&test_db).await;
    host.set_cache_dir(std::env::temp_dir().join(format!("ecom-sandbox-{}", setup.store_id)));
    host.install_package_approved(package).await.unwrap();
    host.enable_for_store(&TenantContext::new(setup.store_id, "test"), "acme.desk")
        .await
        .unwrap();
    host.reload_installed().await.unwrap();
    let plugins = Arc::new(Plugins::new(Arc::new(host.clone())));
    let files = std::env::temp_dir().join(format!("ecom-sandbox-files-{}", setup.store_id));
    let mut state = ecom_api::AppState::commerce_with_plugins(db, keys, files, plugins);
    let mut settings = (*state.settings).clone();
    settings.sandbox_origin = sandbox.map(str::to_string);
    settings.public_url = "http://admin.example".into();
    state = state.with_settings(settings);
    let mut config = ecom_app::Config::default();
    config.portals.sandbox_origin = sandbox.map(str::to_string);
    let app = ecom_app::router(&config, Some(state)).unwrap();
    (test_db, app, setup.access_token, setup.store_id, host)
}

#[tokio::test]
async fn sandbox_origin_serves_screen() {
    let label = ecom_plugin_host::plugin_label("acme.desk");
    let (_db, app, token, store, host) = shop(Some("http://sandbox.localhost:8080")).await;
    let detail = host
        .store_plugin_detail(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .unwrap();
    let digest = detail["digest"].as_str().unwrap();
    let request = axum::http::Request::get(format!("/{digest}/desk/index.html"))
        .header("host", format!("{label}.sandbox.localhost:8080"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let csp = response
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let script = axum::http::Request::get(format!("/{digest}/desk/screen.js"))
        .header("host", format!("{label}.sandbox.localhost:8080"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.clone().oneshot(script).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let script = String::from_utf8(body.to_vec()).unwrap();
    assert!(script.contains("type: \"hello\""), "{script}");
    assert!(script.contains("versions: [1]"), "{script}");
    assert!(csp.contains("base-uri 'none'"), "{csp}");
    assert!(csp.contains("form-action 'none'"), "{csp}");
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    assert!(csp.contains("img-src 'self' data: blob:"), "{csp}");
    assert!(
        csp.contains("frame-ancestors http://admin.example"),
        "{csp}"
    );
    let packaged = axum::http::Request::get("/package/desk/index.html")
        .header("host", format!("{label}.sandbox.localhost:8080"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.clone().oneshot(packaged).await.unwrap();
    assert_eq!(response.status(), 404);
    let portal = axum::http::Request::get("/health/live")
        .header("host", "admin.example")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.oneshot(portal).await.unwrap();
    assert_eq!(response.status(), 200);
    let _ = token;
}

#[tokio::test]
async fn csp_frame_src_includes_sandbox() {
    let fixture = std::env::temp_dir().join(format!("ecom-csp-{}", uuid::Uuid::now_v7()));
    let admin = fixture.join("admin");
    std::fs::create_dir_all(admin.join("assets")).unwrap();
    std::fs::write(
        admin.join("index.html"),
        "<html><head><!--ecom-config--></head><body></body></html>",
    )
    .unwrap();
    std::fs::write(admin.join("assets/app.wasm"), b"\0asm").unwrap();
    let mut config = ecom_app::Config::default();
    config.portals.admin_dir = Some(admin.to_string_lossy().into_owned());
    config.portals.sandbox_origin = Some("http://sandbox.localhost:8080".into());
    let app = ecom_app::router(&config, None).unwrap();
    let response = app
        .oneshot(
            axum::http::Request::get("/admin/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(csp.contains("http://sandbox.localhost:8080"), "{csp}");
    let _ = std::fs::remove_dir_all(fixture);
}

#[tokio::test]
async fn missing_sandbox_omits_screens() {
    let (_db, app, token, store, _host) = shop(None).await;
    let request = axum::http::Request::get("/api/v1/admin/plugin_ui")
        .header("authorization", format!("Bearer {token}"))
        .header("x-ecom-store-id", store.to_string())
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let plugins = body["plugins"].as_array().cloned().unwrap_or_default();
    let desk = plugins
        .iter()
        .find(|plugin| plugin["plugin"] == "acme.desk")
        .expect("desk");
    assert!(desk["screens"].as_array().unwrap().is_empty(), "{body}");
}

fn screen_sends_hello(screen: &str) {
    assert!(screen.contains("location.hash"), "{screen}");
    assert!(screen.contains("ecom: \"ui\""), "{screen}");
    assert!(screen.contains("type: \"hello\""), "{screen}");
    assert!(screen.contains("versions: [1]"), "{screen}");
    assert!(screen.contains("window.parent"), "{screen}");
}

#[test]
fn committed_desk_screen_sends_hello() {
    let html = std::fs::read_to_string(desk_dir().join("ui/screen.html")).unwrap();
    let script = std::fs::read_to_string(desk_dir().join("ui/screen.js")).unwrap();
    assert!(html.contains("screen.js"), "{html}");
    screen_sends_hello(&script);
    let archive = std::fs::read(desk_dir().join("dist/acme.desk-1.0.0.ecompkg")).unwrap();
    let packed_html = ecom_plugin_host::archive_file(&archive, "ui/screen.html")
        .unwrap()
        .expect("archive screen");
    let packed_script = ecom_plugin_host::archive_file(&archive, "ui/screen.js")
        .unwrap()
        .expect("archive screen script");
    let packed_html = String::from_utf8(packed_html).unwrap();
    let packed_script = String::from_utf8(packed_script).unwrap();
    assert!(packed_html.contains("screen.js"), "{packed_html}");
    screen_sends_hello(&packed_script);
}

#[tokio::test]
async fn signed_fixture_installs_panel_and_screen() {
    let db = TestDb::new().await;
    unsafe {
        std::env::set_var("ECOM_MODE", "development");
        std::env::set_var("ECOM_DATABASE__URL", db.app_url());
        std::env::set_var("ECOM_DATABASE__MIGRATION_URL", db.owner_url());
        std::env::set_var("ECOM_PLUGINS__ALLOW_UNSIGNED", "false");
        let public = std::fs::read(desk_dir().join("keys/acme-2026-01.pub")).unwrap();
        std::env::set_var(
            "ECOM_PLUGINS__TRUSTED_KEYS",
            format!(
                "acme:acme-2026-01:{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, public)
            ),
        );
        std::env::set_var(
            "ECOM_PLUGINS__CACHE_DIR",
            std::env::temp_dir().join(format!("ecom-fixture-{}", uuid::Uuid::now_v7())),
        );
    }
    let package = desk_dir().join("dist/acme.desk-1.0.0.ecompkg");
    ecom_app::plugin_install_with(package.to_str().unwrap(), true)
        .await
        .expect("signed fixture install");
    let archive = std::fs::read(&package).unwrap();
    let contributions = ecom_plugin_host::archive_file(&archive, "ui/contributions.json")
        .unwrap()
        .expect("archive contributions");
    let contributions = String::from_utf8(contributions).unwrap();
    assert!(contributions.contains("@desk.panel"), "{contributions}");
    assert!(
        ecom_plugin_host::archive_file(&archive, "locales/en.json")
            .unwrap()
            .is_some()
    );
    assert!(
        ecom_plugin_host::archive_file(&archive, "locales/de.json")
            .unwrap()
            .is_some()
    );
    let manifest = std::fs::read_to_string(desk_dir().join("plugin.toml")).unwrap();
    assert!(manifest.contains("ui/screen.html"));
    assert!(contributions.contains("desk.panel"));
    let parsed = parse_manifest(&manifest).unwrap();
    assert!(
        parsed
            .ui
            .unwrap()
            .screens
            .iter()
            .any(|screen| screen.id == "desk")
    );
}

#[tokio::test]
async fn production_startup_omits_fixture_key() {
    let db = TestDb::new().await;
    unsafe {
        std::env::set_var("ECOM_MODE", "production");
        std::env::set_var("ECOM_DATABASE__URL", db.owner_url());
        std::env::remove_var("ECOM_PLUGINS__TRUSTED_KEYS");
    }
    let config = ecom_app::load_config().unwrap();
    assert!(config.plugins.trusted_keys.is_empty());
    ecom_app::load_publisher_keys(db.db(), &config)
        .await
        .unwrap();
    use sea_orm::{ConnectionTrait, Statement};
    let backend = db.db().conn().get_database_backend();
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT key_id FROM plugin_publisher_keys WHERE key_id = 'acme-2026-01'",
        ))
        .await
        .unwrap();
    assert!(row.is_none());
}
