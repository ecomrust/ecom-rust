use std::sync::Arc;

use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, Plugins, TenantContext};
use ecom_plugin_host::{DESK_MANIFEST, DESK_WASM, Host, Package, parse_manifest};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

fn desk_package() -> Package {
    Package {
        manifest: parse_manifest(DESK_MANIFEST).expect("desk"),
        manifest_toml: DESK_MANIFEST.into(),
        component: DESK_WASM.to_vec(),
        source_kind: "file",
        source_ref: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/acme.desk")
            .display()
            .to_string(),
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

async fn shop() -> (TestDb, axum::Router, String, uuid::Uuid, Host, Db, AuthKeys) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "plugins@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Plug".into(),
            last_name: "Owner".into(),
            store_name: "Plugins".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let host = Host::new(test_db.db().clone()).expect("host");
    let files = std::env::temp_dir().join(format!("ecom-store-plugins-{}", setup.store_id));
    let plugins = Arc::new(Plugins::new(Arc::new(host.clone())));
    let mut state = AppState::commerce_with_plugins(db.clone(), keys.clone(), files, plugins);
    let mut settings = (*state.settings).clone();
    settings.sandbox_origin = Some("http://sandbox.localhost:8080".into());
    state = state.with_settings(settings);
    (
        test_db,
        build_router(state),
        setup.access_token,
        setup.store_id,
        host,
        db,
        keys,
    )
}

async fn plugins_reader(db: &Db, keys: &AuthKeys, store: uuid::Uuid) -> String {
    create_secret_key(db, keys, store, "plugins", &["read_plugins".into()])
        .await
        .expect("read_plugins key")
        .plaintext_token
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    store: uuid::Uuid,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("x-ecom-store-id", store.to_string());
    let bytes = if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        serde_json::to_vec(&body).unwrap()
    } else {
        Vec::new()
    };
    let request = builder.body(axum::body::Body::from(bytes)).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn call_etag(
    app: axum::Router,
    uri: &str,
    token: &str,
    store: uuid::Uuid,
) -> (u16, Option<String>, serde_json::Value) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("x-ecom-store-id", store.to_string())
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, etag, json)
}

#[tokio::test]
async fn list_store_plugins() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package(desk_package()).await.expect("install");
    let (status, body) = call(
        app,
        "GET",
        "/api/v1/admin/store_plugins",
        &token,
        store,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let rows = body["data"].as_array().expect("data");
    assert!(
        rows.iter().any(|row| row["plugin"] == "acme.desk"),
        "{body}"
    );
}

#[tokio::test]
async fn get_store_plugin() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package(desk_package()).await.expect("install");
    let (status, body) = call(
        app,
        "GET",
        "/api/v1/admin/store_plugins/acme.desk",
        &token,
        store,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["plugin"], "acme.desk");
    assert!(body["capabilities"].as_array().is_some(), "{body}");
    assert!(body.get("active_version").is_some(), "{body}");
    assert!(body.get("config_schema").is_some(), "{body}");
    assert!(body["secret_keys"].as_array().is_some(), "{body}");
    assert!(body["internal_keys"].as_array().is_some(), "{body}");
}

#[tokio::test]
async fn decide_capabilities() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package(desk_package()).await.expect("install");
    let (_, detail) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/store_plugins/acme.desk",
        &token,
        store,
        None,
    )
    .await;
    let decisions: Vec<_> = detail["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["status"] == "requested")
        .map(|row| {
            serde_json::json!({
                "kind": row["kind"],
                "value": row["value"],
                "status": "granted",
            })
        })
        .collect();
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/capabilities",
        &token,
        store,
        Some(serde_json::json!({ "decisions": decisions })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["version_status"], "active", "{body}");
    let tenant = TenantContext::new(store, "test");
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("enable after approval");
}

#[tokio::test]
async fn failed_capability_save_leaves_no_grants() {
    let (_db, app, token, store, host, _, _) = shop().await;
    let cache = std::env::temp_dir().join(format!("ecom-cap-{}", uuid::Uuid::now_v7()));
    host.set_cache_dir(&cache);
    host.install_package(desk_package()).await.expect("install");
    let (_, detail) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/store_plugins/acme.desk",
        &token,
        store,
        None,
    )
    .await;
    let decisions: Vec<_> = detail["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["status"] == "requested")
        .map(|row| {
            serde_json::json!({
                "kind": row["kind"],
                "value": row["value"],
                "status": "granted",
            })
        })
        .collect();
    assert!(decisions.len() > 1, "{detail}");
    let stored = cache.join("plugins/acme.desk/1.0.0");
    let backup = cache.join("backup");
    std::fs::rename(&stored, &backup).expect("remove stored package");
    let body = serde_json::json!({ "decisions": decisions });
    let (status, failed) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/capabilities",
        &token,
        store,
        Some(body.clone()),
    )
    .await;
    assert_ne!(status, 200, "{failed}");
    let (_, after) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/store_plugins/acme.desk",
        &token,
        store,
        None,
    )
    .await;
    let rows = after["capabilities"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        rows.iter().all(|row| row["status"] == "requested"),
        "failed save left grants written: {after}"
    );
    std::fs::rename(&backup, &stored).expect("restore stored package");
    let (status, done) = call(
        app,
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/capabilities",
        &token,
        store,
        Some(body),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["version_status"], "active", "{done}");
    let _ = std::fs::remove_dir_all(cache);
}

#[tokio::test]
async fn enable_before_approval_is_plugin_not_active() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package(desk_package()).await.expect("install");
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/enable",
        &token,
        store,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "plugin_not_active", "{body}");
}

#[tokio::test]
async fn enable_disable_config() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/enable",
        &token,
        store,
        Some(serde_json::json!({ "config": { "note": "on" } })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "enabled", "{body}");
    let revision = body["revision"].as_i64().unwrap_or(1);
    let (status, body) = call(
        app.clone(),
        "PATCH",
        "/api/v1/admin/store_plugins/acme.desk/config",
        &token,
        store,
        Some(serde_json::json!({ "config": { "note": "saved" }, "revision": revision })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/store_plugins/acme.desk/disable",
        &token,
        store,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "disabled", "{body}");
}

#[tokio::test]
async fn plugin_ui_generation_changes_on_enable_and_disable() {
    let (_db, app, _token, store, host, db, keys) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    let reader = plugins_reader(&db, &keys, store).await;
    let (status, before, _) =
        call_etag(app.clone(), "/api/v1/admin/plugin_ui", &reader, store).await;
    assert_eq!(status, 200);
    let before_generation = plugin_ui_generation(&app, &reader, store).await;
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let enabled_generation = plugin_ui_generation(&app, &reader, store).await;
    let (_, enabled_etag, _) =
        call_etag(app.clone(), "/api/v1/admin/plugin_ui", &reader, store).await;
    assert_ne!(
        enabled_generation, before_generation,
        "enable left generation unchanged"
    );
    assert_ne!(enabled_etag, before, "enable left the ETag unchanged");
    host.disable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("disable");
    let disabled_generation = plugin_ui_generation(&app, &reader, store).await;
    let (_, disabled_etag, _) =
        call_etag(app.clone(), "/api/v1/admin/plugin_ui", &reader, store).await;
    assert_ne!(
        disabled_generation, enabled_generation,
        "disable left generation unchanged"
    );
    assert_ne!(
        disabled_etag, enabled_etag,
        "disable left the ETag unchanged"
    );
    let restarted = Host::new(_db.db().clone()).expect("restart");
    restarted.reload_installed().await.expect("load generation");
    let ui = ecom_kernel::Plugins::new(std::sync::Arc::new(restarted))
        .plugin_ui(
            &TenantContext::new(store, "test"),
            &["read_plugins".into()],
            None,
            "en",
        )
        .await
        .expect("plugin ui");
    assert_eq!(ui["generation"], disabled_generation);
}

async fn plugin_ui_generation(app: &axum::Router, token: &str, store: uuid::Uuid) -> u64 {
    let (_, _, body) = call_etag(app.clone(), "/api/v1/admin/plugin_ui", token, store).await;
    body["generation"].as_u64().unwrap_or(0)
}

#[tokio::test]
async fn plugin_ui_filters_permissions() {
    let (_db, app, token, store, host, db, keys) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, body) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/plugin_ui",
        &token,
        store,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("generation").is_some(), "{body}");
    let plugins = body["plugins"].as_array().cloned().unwrap_or_default();
    let desk = plugins
        .iter()
        .find(|plugin| plugin["plugin"] == "acme.desk")
        .cloned()
        .expect("desk");
    assert!(
        desk["contributions"]["panels"]
            .as_array()
            .is_some_and(|panels| panels.iter().any(|panel| panel["id"] == "desk.panel")),
        "{body}"
    );
    assert!(
        desk["screens"]
            .as_array()
            .is_some_and(|screens| screens.iter().any(|screen| screen["id"] == "desk")),
        "{body}"
    );
    let limited = plugins_reader(&db, &keys, store).await;
    let (status, body) = call(app, "GET", "/api/v1/admin/plugin_ui", &limited, store, None).await;
    assert_eq!(status, 200, "{body}");
    let plugins = body["plugins"].as_array().cloned().unwrap_or_default();
    let desk = plugins
        .iter()
        .find(|plugin| plugin["plugin"] == "acme.desk");
    let panels = desk
        .and_then(|plugin| plugin["contributions"]["panels"].as_array())
        .cloned()
        .unwrap_or_default();
    let screens = desk
        .and_then(|plugin| plugin["screens"].as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !panels.iter().any(|panel| panel["id"] == "desk.panel"),
        "{body}"
    );
    assert!(
        !screens.iter().any(|screen| screen["id"] == "desk"),
        "{body}"
    );
}

#[tokio::test]
async fn plugin_ui_includes_routes_locale_and_etag() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, etag, body) = call_etag(
        app.clone(),
        "/api/v1/admin/plugin_ui?locale=de",
        &token,
        store,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        etag.as_deref().is_some_and(|value| value.len() > 2),
        "{etag:?}"
    );
    let plugin = body["plugins"]
        .as_array()
        .and_then(|plugins| {
            plugins
                .iter()
                .find(|plugin| plugin["plugin"] == "acme.desk")
        })
        .cloned()
        .expect("plugin");
    assert_eq!(plugin["routes"]["ping"]["path"], "/ping", "{plugin}");
    assert_eq!(plugin["strings"]["desk.panel"], "Schreibtisch", "{plugin}");
    assert_eq!(
        plugin["contributions"]["panels"][0]["label"], "Schreibtisch",
        "{plugin}"
    );
    let (_, other, _) = call_etag(app, "/api/v1/admin/plugin_ui?locale=en", &token, store).await;
    assert_ne!(etag, other);
}

#[tokio::test]
async fn plugin_ui_data_requires_grant() {
    let (_db, app, token, store, host, _, _) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/plugin_ui/acme.desk/data",
        &token,
        store,
        Some(serde_json::json!({ "op": "get", "resource": "products", "id": "p1" })),
    )
    .await;
    assert_eq!(status, 403, "{body}");

    let (_db, app, token, store, host, _, _) = shop().await;
    let mut granted = desk_package();
    granted.manifest_toml = granted.manifest_toml.replace(
        "[capabilities]\nstorage = true",
        "[capabilities]\ndata = [\"read:products\"]\nstorage = true",
    );
    granted.manifest = parse_manifest(&granted.manifest_toml).expect("grant");
    host.install_package_approved(granted)
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/products",
        &token,
        store,
        Some(serde_json::json!({ "name": "Desk mug", "price": { "amount": "12.00", "currency": "USD" } })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().expect("id");
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/plugin_ui/acme.desk/data",
        &token,
        store,
        Some(serde_json::json!({ "op": "get", "resource": "products", "id": id })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["name"], "Desk mug", "{body}");
    assert_eq!(body["data"]["price"]["amount"], "12.00", "{body}");
}

#[tokio::test]
async fn plugin_ui_data_runs_granted_write_and_category() {
    let (_db, app, token, store, host, _, _) = shop().await;
    let mut granted = desk_package();
    granted.manifest_toml = granted.manifest_toml.replace(
        "[capabilities]\nstorage = true",
        "[capabilities]\ndata = [\"write:products\", \"read:categories\"]\nstorage = true",
    );
    granted.manifest = parse_manifest(&granted.manifest_toml).expect("grant");
    host.install_package_approved(granted)
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/plugin_ui/acme.desk/data",
        &token,
        store,
        Some(serde_json::json!({
            "op": "create",
            "resource": "products",
            "body": { "name": "Desk lamp", "price": { "amount": "12.00", "currency": "USD" } }
        })),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["data"]["name"], "Desk lamp", "{created}");
    assert_eq!(created["data"]["price"]["amount"], "12.00", "{created}");
    let (status, categories) = call(
        app,
        "POST",
        "/api/v1/admin/plugin_ui/acme.desk/data",
        &token,
        store,
        Some(serde_json::json!({ "op": "list", "resource": "categories" })),
    )
    .await;
    assert_eq!(status, 200, "{categories}");
    assert!(categories["data"].as_array().is_some(), "{categories}");
}
