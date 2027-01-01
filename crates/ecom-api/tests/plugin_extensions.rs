use std::sync::Arc;

use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, hash_password, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, Plugins, TenantContext};
use sea_orm::{ConnectionTrait, Statement};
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

async fn seed_staff(
    db: &TestDb,
    store_id: uuid::Uuid,
    email: &str,
    permissions: &str,
) {
    let user_id = uuid::Uuid::now_v7();
    let role_id = uuid::Uuid::now_v7();
    let assignment_id = uuid::Uuid::now_v7();
    let password_hash = hash_password("correct-horse").expect("hash");
    let kernel = Db::new(db.db().clone());
    let global = kernel.begin_global().await.expect("global");
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            global
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2, $3, 'Clerk', 'User', 'active', 0, 1, now(), now())",
                    [
                        user_id.to_string().into(),
                        email.into(),
                        password_hash.into(),
                    ],
                ))
                .await
                .expect("user");
        }
        ecom_db::Dialect::Sqlite => {
            global
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
                     VALUES (?, ?, ?, 'Clerk', 'User', 'active', 0, 1, datetime('now'), datetime('now'))",
                    [
                        user_id.as_bytes().to_vec().into(),
                        email.into(),
                        password_hash.into(),
                    ],
                ))
                .await
                .expect("user");
        }
    }
    global.commit().await.expect("commit user");
    let ctx = TenantContext::new(store_id, "system:test");
    let tx = kernel.begin(&ctx).await.expect("tenant");
    let perms = permissions.to_string();
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, 'store', $3, $4::jsonb, false, true, now(), now())",
                    [
                        role_id.to_string().into(),
                        store_id.to_string().into(),
                        email.into(),
                        perms.into(),
                    ],
                ))
                .await
                .expect("role");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 'system', NULL, now(), now())",
                    [
                        assignment_id.to_string().into(),
                        store_id.to_string().into(),
                        role_id.to_string().into(),
                        user_id.to_string().into(),
                    ],
                ))
                .await
                .expect("assign");
        }
        ecom_db::Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
                     VALUES (?, ?, 'store', ?, ?, 0, 1, datetime('now'), datetime('now'))",
                    [
                        role_id.as_bytes().to_vec().into(),
                        store_id.as_bytes().to_vec().into(),
                        email.into(),
                        perms.into(),
                    ],
                ))
                .await
                .expect("role");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'system', NULL, datetime('now'), datetime('now'))",
                    [
                        assignment_id.as_bytes().to_vec().into(),
                        store_id.as_bytes().to_vec().into(),
                        role_id.as_bytes().to_vec().into(),
                        user_id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .expect("assign");
        }
    }
    tx.commit().await.expect("commit role");
}

async fn login(app: axum::Router, email: &str) -> String {
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(serde_json::json!({"email": email, "password": "correct-horse"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn clerk_without_plugin_permission_is_refused() {
    let (db, app, token, _publishable, store_id, host) = shop("owner-plugin@example.com").await;
    host.install_package_approved(points_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.points")
        .await
        .expect("enable");
    seed_staff(&db, store_id, "clerk@example.com", "[]").await;
    seed_staff(
        &db,
        store_id,
        "reader@example.com",
        "[\"read_acme.points\"]",
    )
    .await;
    let clerk = login(app.clone(), "clerk@example.com").await;
    let clerk_headers = [
        ("authorization", format!("Bearer {clerk}")),
        ("x-ecom-store-id", store_id.to_string()),
    ];
    let (status, _) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/store",
        &clerk_headers,
        None,
    )
    .await;
    assert_eq!(status, 403);
    let (status, body) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/plugins/acme.points/ping",
        &clerk_headers,
        None,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let reader = login(app.clone(), "reader@example.com").await;
    let (status, body) = call(
        app.clone(),
        "GET",
        "/api/v1/admin/plugins/acme.points/ping",
        &[
            ("authorization", format!("Bearer {reader}")),
            ("x-ecom-store-id", store_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = call(
        app,
        "GET",
        "/api/v1/admin/plugins/acme.points/ping",
        &[
            ("authorization", format!("Bearer {token}")),
            ("x-ecom-store-id", store_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn guest_customer_plugin_route_is_refused() {
    let (_db, app, _token, publishable, store_id, host) = shop("guest-route@example.com").await;
    host.install_package_approved(points_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.points")
        .await
        .expect("enable");
    let guest = [("x-ecom-api-key", publishable)];
    let (status, body) = call(
        app,
        "GET",
        "/api/v1/store/plugins/acme.points/account",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 401, "{body}");
}

#[tokio::test]
async fn disabled_plugin_leaves_checkout() {
    let (db, app, _token, publishable, store_id, host) = shop("disable@example.com").await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("enable");
    host.disable_for_store(&tenant, "acme.desk")
        .await
        .expect("disable");
    let guest = [("x-ecom-api-key", publishable.clone())];
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/store/carts",
        &guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart = created["id"].as_str().unwrap();
    let headers = [
        ("x-ecom-api-key", publishable),
        (
            "x-ecom-cart-token",
            created["token"].as_str().unwrap_or("").to_string(),
        ),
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
        !codes.iter().any(|code| *code == "acme.desk.desk_required"),
        "{body}"
    );
    let _ = db;
}

#[tokio::test]
async fn checkout_requirement_sees_cart_currency() {
    let (db, app, _token, publishable, store_id, host) = shop("currency@example.com").await;
    host.install_package_approved(desk_package())
        .await
        .expect("install");
    let tenant = TenantContext::new(store_id, "test");
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("enable");
    let guest = [("x-ecom-api-key", publishable.clone())];
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/store/carts",
        &guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart = created["id"].as_str().unwrap().to_string();
    let kernel = Db::new(db.db().clone());
    let tx = kernel.begin(&tenant).await.expect("tx");
    match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "UPDATE carts SET currency = 'JPY' WHERE id = $1::uuid",
                    [cart.clone().into()],
                ))
                .await
                .expect("currency");
        }
        ecom_db::Dialect::Sqlite => {
            let id = uuid::Uuid::parse_str(&cart).unwrap();
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "UPDATE carts SET currency = 'JPY' WHERE id = ?",
                    [id.as_bytes().to_vec().into()],
                ))
                .await
                .expect("currency");
        }
    }
    tx.commit().await.expect("commit");
    let headers = [
        ("x-ecom-api-key", publishable),
        (
            "x-ecom-cart-token",
            created["token"].as_str().unwrap_or("").to_string(),
        ),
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
        codes.iter().any(|code| *code == "acme.desk.cart_seen"),
        "{body}"
    );
}
