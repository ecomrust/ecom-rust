use std::sync::Arc;

use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, Plugins, TenantContext};
use ecom_plugin_host::{
    parse_manifest, Host, Package, DESK_MANIFEST, DESK_WASM, FIXTURE_EXTENSION_WASM,
};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

fn points_package() -> Package {
    let manifest = include_str!("../../ecom-plugin-host/tests/fixtures/extension-points/plugin.toml");
    Package {
        manifest: parse_manifest(manifest).expect("manifest"),
        manifest_toml: manifest.into(),
        component: FIXTURE_EXTENSION_WASM.to_vec(),
        source_kind: "file",
        source_ref: "points".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: Vec::new(),
    }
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

async fn shop(email: &str) -> (TestDb, axum::Router, String, String, uuid::Uuid, Host) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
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
    let files = std::env::temp_dir().join(format!("ecom-plugin-ext-{}", setup.store_id));
    let plugins = Arc::new(Plugins::new(Arc::new(host.clone())));
    let state = AppState::commerce_with_plugins(db, keys, files, plugins);
    (
        test_db,
        build_router(state),
        setup.access_token,
        setup.publishable_key,
        setup.store_id,
        host,
    )
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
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

#[tokio::test]
async fn plugin_route_dispatches() {
    let (_db, app, token, publishable, store_id, host) = shop("route@example.com").await;
    host.install_package_approved(points_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.points")
        .await
        .expect("enable");
    let admin = [
        ("authorization", format!("Bearer {token}")),
        ("x-ecom-store-id", store_id.to_string()),
    ];
    let (status, body) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/plugins/acme.points/ping",
        &admin,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["route"], "ping");
    let guest = [("x-ecom-api-key", publishable)];
    let (status, body) = call(
        app,
        "GET",
        "/api/v1/store/plugins/acme.points/ping",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["route"], "store_ping");
}

#[tokio::test]
async fn checkout_requirement_adds_unsatisfied() {
    let (_db, app, token, publishable, store_id, host) = shop("checkout@example.com").await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("enable");
    let guest = [("x-ecom-api-key", publishable.clone())];
    let (status, created) = call(app.clone(), "POST", "/api/v1/store/carts", &guest, Some(serde_json::json!({}))).await;
    assert_eq!(status, 201, "{created}");
    let cart = created["id"].as_str().unwrap();
    let cart_token = created["token"].as_str().unwrap_or("");
    let headers = [
        ("x-ecom-api-key", publishable),
        ("x-ecom-cart-token", cart_token.to_string()),
    ];
    let (status, body) = call(
        app,
        "GET",
        &format!("/api/v1/store/carts/{cart}"),
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let codes: Vec<&str> = body["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["code"].as_str())
        .collect();
    assert!(
        codes.iter().any(|code| *code == "line_items_required"),
        "{body}"
    );
    assert!(
        codes.iter().any(|code| *code == "acme.desk.desk_required"),
        "{body}"
    );
    let _ = token;
}
