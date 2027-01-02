use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, hash_password, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement, TransactionTrait};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    db: TestDb,
    kernel_db: Db,
    store_id: Uuid,
    token: String,
    publishable: String,
    app: axum::Router,
}

async fn shop(email: &str, store: &str) -> Shop {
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
            first_name: "Set".into(),
            last_name: "Tings".into(),
            store_name: store.into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-settings-{}", setup.store_id));
    let app = build_router(AppState::commerce(db.clone(), keys, files));
    Shop {
        db: test_db,
        kernel_db: db,
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app,
    }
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
    let request = if let Some(body) = body {
        builder
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    } else {
        builder.body(axum::body::Body::empty()).unwrap()
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn admin(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![
        ("authorization", format!("Bearer {}", shop.token)),
        ("x-ecom-store-id", shop.store_id.to_string()),
    ]
}

async fn insert_other_store_market(shop: &Shop) -> (Uuid, Uuid) {
    let store_b = Uuid::now_v7();
    let market_b = Uuid::now_v7();
    let conn = shop.db.db().conn();
    let txn = conn.begin().await.expect("begin other store");
    match shop.db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            txn.execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                "SELECT set_config('app.store_id', $1, true)",
                [store_b.to_string().into()],
            ))
            .await
            .expect("guc");
            txn.execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                 VALUES ($1::uuid, 'Other', 'other', 'en', '{}'::jsonb, 0, now(), now())",
                [store_b.to_string().into()],
            ))
            .await
            .expect("store b");
            txn.execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, tax_inclusive, is_default, position, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, 'Other', 'USD', 'en', 'US', false, true, 0, now(), now())",
                [market_b.to_string().into(), store_b.to_string().into()],
            ))
            .await
            .expect("market b");
        }
        ecom_db::Dialect::Sqlite => {
            txn.execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                 VALUES (?, 'Other', 'other', 'en', '{}', 0, datetime('now'), datetime('now'))",
                [store_b.as_bytes().to_vec().into()],
            ))
            .await
            .expect("store b");
            txn.execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, tax_inclusive, is_default, position, created_at, updated_at) \
                 VALUES (?, ?, 'Other', 'USD', 'en', 'US', 0, 1, 0, datetime('now'), datetime('now'))",
                [
                    market_b.as_bytes().to_vec().into(),
                    store_b.as_bytes().to_vec().into(),
                ],
            ))
            .await
            .expect("market b");
        }
    }
    txn.commit().await.expect("commit other store");
    (store_b, market_b)
}

#[tokio::test]
async fn store_settings_round_trip() {
    let shop = shop("settings@example.com", "Settings Store").await;
    let headers = admin(&shop);
    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/store",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["name"], "Settings Store");
    assert_eq!(shown["timezone"], "UTC");
    assert_eq!(shown["lock_version"], 0);
    assert_eq!(shown["tax_inclusive"], false);
    assert_eq!(shown["return_window_days"], 30);
    assert_eq!(shown["send_customer_emails"], true);
    assert_eq!(shown["reservation_hold_minutes"], 10);

    let (status, saved) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "name": "Renamed Store",
            "timezone": "America/New_York",
            "storefront_url": "https://shop.example",
            "sender_email": "hello@example.com",
            "support_email": "help@example.com",
            "send_customer_emails": false,
            "reservation_hold_minutes": 20,
            "return_window_days": 14,
            "lock_version": 0
        })),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["name"], "Renamed Store");
    assert_eq!(saved["timezone"], "America/New_York");
    assert_eq!(saved["storefront_url"], "https://shop.example");
    assert_eq!(saved["sender_email"], "hello@example.com");
    assert_eq!(saved["support_email"], "help@example.com");
    assert_eq!(saved["send_customer_emails"], false);
    assert_eq!(saved["reservation_hold_minutes"], 20);
    assert_eq!(saved["return_window_days"], 14);
    assert_eq!(saved["lock_version"], 1);

    let (status, context) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/dashboard_context",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{context}");
    assert_eq!(context["timezone"], "America/New_York");

    let (status, markets) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/markets",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{markets}");
    let market_id = markets["data"][0]["id"].as_str().expect("market id");
    assert_eq!(markets["data"][0]["default_country_code"], "US");
    let (status, patched) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/markets/{market_id}"),
        &headers,
        Some(serde_json::json!({
            "tax_inclusive": true,
            "return_window_days": 7
        })),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["tax_inclusive"], true);
    assert_eq!(patched["return_window_days"], 7);

    let (status, storefront) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/store",
        &[("x-ecom-api-key", shop.publishable.clone())],
        None,
    )
    .await;
    assert_eq!(status, 200, "{storefront}");
    assert_eq!(storefront["tax_inclusive"], true);
    assert_eq!(storefront["default_country_code"], "US");
    let _ = shop.kernel_db;
}

#[tokio::test]
async fn store_settings_reject_bad_timezone_and_email() {
    let shop = shop("fields@example.com", "Field Store").await;
    let headers = admin(&shop);
    let (status, zone) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "timezone": "Not/AZone",
            "lock_version": 0
        })),
    )
    .await;
    assert_eq!(status, 422, "{zone}");
    assert!(zone["error"]["fields"]["timezone"].is_array(), "{zone}");

    let (status, email) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "sender_email": "not-an-email",
            "lock_version": 0
        })),
    )
    .await;
    assert_eq!(status, 422, "{email}");
    assert!(
        email["error"]["fields"]["sender_email"].is_array(),
        "{email}"
    );
}

#[tokio::test]
async fn store_settings_store_trimmed_strings() {
    let shop = shop("trim@example.com", "Trim Store").await;
    let headers = admin(&shop);
    let (status, saved) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "name": "  Trimmed Store ",
            "timezone": " America/New_York ",
            "storefront_url": " https://shop.example ",
            "sender_email": " hello@example.com ",
            "support_email": "\thelp@example.com\n",
            "lock_version": 0
        })),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/store",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    for body in [&saved, &shown] {
        assert_eq!(body["name"], "Trimmed Store");
        assert_eq!(body["timezone"], "America/New_York");
        assert_eq!(body["storefront_url"], "https://shop.example");
        assert_eq!(body["sender_email"], "hello@example.com");
        assert_eq!(body["support_email"], "help@example.com");
    }
}

#[tokio::test]
async fn store_settings_accept_bundled_iana_zones() {
    let shop = shop("zones@example.com", "Zone Store").await;
    let headers = admin(&shop);
    for zone in ["leapseconds", "localtime", "posixrules", "utc"] {
        let (status, body) = call(
            shop.app.clone(),
            "PATCH",
            "/api/v1/admin/store",
            &headers,
            Some(serde_json::json!({ "timezone": zone, "lock_version": 0 })),
        )
        .await;
        assert_eq!(status, 422, "{zone}: {body}");
        assert!(body["error"]["fields"]["timezone"].is_array(), "{body}");
    }
    for (lock_version, zone) in [
        "UTC",
        "Etc/UTC",
        "Europe/Paris",
        "Asia/Kolkata",
        "Asia/Calcutta",
    ]
    .into_iter()
    .enumerate()
    {
        let (status, body) = call(
            shop.app.clone(),
            "PATCH",
            "/api/v1/admin/store",
            &headers,
            Some(serde_json::json!({ "timezone": zone, "lock_version": lock_version })),
        )
        .await;
        assert_eq!(status, 200, "{zone}: {body}");
        assert_eq!(body["timezone"], zone);
    }
}

#[tokio::test]
async fn stale_lock_version() {
    let shop = shop("stale@example.com", "Stale Store").await;
    let headers = admin(&shop);
    let (status, body) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "name": "Nope",
            "lock_version": 9
        })),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "stale_object");
}

#[tokio::test]
async fn other_store_cannot_read_markets() {
    let shop = shop("iso@example.com", "Iso Store").await;
    let headers = admin(&shop);
    let (_store_b, market_b) = insert_other_store_market(&shop).await;
    let (status, markets) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/markets",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{markets}");
    let ids: Vec<&str> = markets["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&market_b.to_string().as_str()),
        "store A must not see store B markets: {markets}"
    );
    let (status, body) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/markets/{market_b}"),
        &headers,
        Some(serde_json::json!({ "tax_inclusive": true })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
}

#[tokio::test]
async fn settings_require_store_and_permission() {
    let shop = shop("perm@example.com", "Perm Store").await;
    let (status, body) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/store",
        &[("authorization", format!("Bearer {}", shop.token))],
        None,
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "store_required");

    let user_id = Uuid::now_v7();
    let role_id = Uuid::now_v7();
    let assignment_id = Uuid::now_v7();
    let password_hash = hash_password("correct-horse").expect("hash");
    let global = shop.kernel_db.begin_global().await.expect("global");
    match shop.db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            global
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2, $3, 'Clerk', 'User', 'active', 0, 1, now(), now())",
                    [
                        user_id.to_string().into(),
                        "clerk@example.com".into(),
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
                        "clerk@example.com".into(),
                        password_hash.into(),
                    ],
                ))
                .await
                .expect("user");
        }
    }
    global.commit().await.expect("commit user");
    let ctx = TenantContext::new(shop.store_id, "system:test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("tenant");
    match shop.db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, 'store', 'clerk', '[]'::jsonb, false, true, now(), now())",
                    [role_id.to_string().into(), shop.store_id.to_string().into()],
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
                        shop.store_id.to_string().into(),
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
                     VALUES (?, ?, 'store', 'clerk', '[]', 0, 1, datetime('now'), datetime('now'))",
                    [
                        role_id.as_bytes().to_vec().into(),
                        shop.store_id.as_bytes().to_vec().into(),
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
                        shop.store_id.as_bytes().to_vec().into(),
                        role_id.as_bytes().to_vec().into(),
                        user_id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .expect("assign");
        }
    }
    tx.commit().await.expect("commit role");
    let (status, login) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(serde_json::json!({
            "email": "clerk@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200, "{login}");
    let token = login["access_token"].as_str().unwrap();
    let (status, denied) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/store",
        &[
            ("authorization", format!("Bearer {token}")),
            ("x-ecom-store-id", shop.store_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(status, 403, "{denied}");
}

#[tokio::test]
async fn marketplace_settings_are_rejected_when_the_feature_is_off() {
    let shop = shop("market-off@example.com", "Market Off").await;
    let headers = admin(&shop);
    let (status, body) = call(
        shop.app.clone(),
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(serde_json::json!({
            "lock_version": 0,
            "auto_approve_sellers": true
        })),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "feature_disabled");
}
