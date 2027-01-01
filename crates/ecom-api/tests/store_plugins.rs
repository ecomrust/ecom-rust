use std::sync::Arc;

use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, Plugins, TenantContext};
use ecom_plugin_host::{parse_manifest, Host, Package, DESK_MANIFEST, DESK_WASM};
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

async fn shop() -> (TestDb, axum::Router, String, uuid::Uuid, Host) {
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
    let state = AppState::commerce_with_plugins(db, keys, files, plugins);
    (
        test_db,
        build_router(state),
        setup.access_token,
        setup.store_id,
        host,
    )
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
    let (_db, app, token, store, host) = shop().await;
    host.install_package(desk_package()).await.expect("install");
    let (status, body) = call(app, "GET", "/api/v1/admin/store_plugins", &token, store, None).await;
    assert_eq!(status, 200, "{body}");
    let rows = body["data"].as_array().expect("data");
    assert!(rows.iter().any(|row| row["plugin"] == "acme.desk"), "{body}");
}

#[tokio::test]
async fn get_store_plugin() {
    let (_db, app, token, store, host) = shop().await;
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
    let (_db, app, token, store, host) = shop().await;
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
async fn enable_disable_config() {
    let (_db, app, token, store, host) = shop().await;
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
async fn plugin_ui_filters_permissions() {
    let (_db, app, token, store, host) = shop().await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    host.enable_for_store(&TenantContext::new(store, "test"), "acme.desk")
        .await
        .expect("enable");
    let (status, body) = call(app, "GET", "/api/v1/admin/plugin_ui", &token, store, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("generation").is_some(), "{body}");
    let plugins = body["plugins"].as_array().cloned().unwrap_or_default();
    assert!(
        plugins.iter().any(|plugin| plugin["plugin"] == "acme.desk"),
        "{body}"
    );
}

#[tokio::test]
async fn plugin_ui_includes_routes_locale_and_etag() {
    let (_db, app, token, store, host) = shop().await;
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
    assert!(etag.as_deref().is_some_and(|value| value.len() > 2), "{etag:?}");
    let plugin = body["plugins"]
        .as_array()
        .and_then(|plugins| plugins.iter().find(|plugin| plugin["plugin"] == "acme.desk"))
        .cloned()
        .expect("plugin");
    assert_eq!(plugin["routes"]["ping"]["path"], "/ping", "{plugin}");
    assert_eq!(plugin["strings"]["desk.panel"], "Schreibtisch", "{plugin}");
    assert_eq!(plugin["contributions"]["panels"][0]["label"], "Schreibtisch", "{plugin}");
    let (_, other, _) = call_etag(app, "/api/v1/admin/plugin_ui?locale=en", &token, store).await;
    assert_ne!(etag, other);
}

#[tokio::test]
async fn plugin_ui_data_requires_grant() {
    let (_db, app, token, store, host) = shop().await;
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

    let (_db, app, token, store, host) = shop().await;
    let mut granted = desk_package();
    granted.manifest_toml = granted.manifest_toml.replace(
        "[capabilities]\nstorage = true",
        "[capabilities]\ndata = [\"read:products\"]\nstorage = true",
    );
    granted.manifest = parse_manifest(&granted.manifest_toml).expect("grant");
    host.install_package_approved(granted).await.expect("install");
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
    let (_db, app, token, store, host) = shop().await;
    let mut granted = desk_package();
    granted.manifest_toml = granted.manifest_toml.replace(
        "[capabilities]\nstorage = true",
        "[capabilities]\ndata = [\"write:products\", \"read:categories\"]\nstorage = true",
    );
    granted.manifest = parse_manifest(&granted.manifest_toml).expect("grant");
    host.install_package_approved(granted).await.expect("install");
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
