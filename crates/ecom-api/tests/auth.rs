use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, hash_password, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    test_db: TestDb,
    db: Db,
    keys: AuthKeys,
    store_id: Uuid,
    app: axum::Router,
}

async fn seeded() -> Fixture {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "staff@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Staff".into(),
            last_name: "User".into(),
            store_name: "Auth Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState::foundation(db.clone(), keys.clone()));
    Fixture {
        test_db,
        db,
        keys,
        store_id: setup.store_id,
        app,
    }
}

async fn json_request(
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
    let json = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, json)
}

#[tokio::test]
async fn login_returns_access_token() {
    let fixture = seeded().await;
    let (status, json) = json_request(
        fixture.app,
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(serde_json::json!({
            "email": "staff@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200);
    let token = json["access_token"].as_str().expect("access_token");
    fixture
        .keys
        .verify_access(token, "admin_api")
        .expect("admin audience");
    let _ = fixture.test_db;
}

#[tokio::test]
async fn missing_permission_returns_403() {
    let fixture = seeded().await;
    seed_limited_staff(&fixture).await;
    let (status, login) = json_request(
        fixture.app.clone(),
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(serde_json::json!({
            "email": "clerk@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200);
    let token = login["access_token"].as_str().expect("access_token");
    let (status, body) = json_request(
        fixture.app,
        "GET",
        "/api/v1/admin",
        &[
            ("authorization", format!("Bearer {token}")),
            ("x-ecom-store-id", fixture.store_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "access_denied");
}

async fn seed_limited_staff(fixture: &Fixture) {
    let user_id = Uuid::now_v7();
    let role_id = Uuid::now_v7();
    let assignment_id = Uuid::now_v7();
    let password_hash = hash_password("correct-horse").expect("hash");
    let global = fixture.db.begin_global().await.expect("global");
    match fixture.test_db.db().dialect() {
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
                .expect("insert user");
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
                .expect("insert user");
        }
    }
    global.commit().await.expect("commit user");

    let ctx = TenantContext::new(fixture.store_id, "system:test");
    let tx = fixture.db.begin(&ctx).await.expect("tenant");
    match fixture.test_db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, 'store', 'clerk', '[]'::jsonb, false, true, now(), now())",
                    [
                        role_id.to_string().into(),
                        fixture.store_id.to_string().into(),
                    ],
                ))
                .await
                .expect("insert role");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 'system', NULL, now(), now())",
                    [
                        assignment_id.to_string().into(),
                        fixture.store_id.to_string().into(),
                        role_id.to_string().into(),
                        user_id.to_string().into(),
                    ],
                ))
                .await
                .expect("assign role");
        }
        ecom_db::Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
                     VALUES (?, ?, 'store', 'clerk', '[]', 0, 1, datetime('now'), datetime('now'))",
                    [
                        role_id.as_bytes().to_vec().into(),
                        fixture.store_id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .expect("insert role");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'system', NULL, datetime('now'), datetime('now'))",
                    [
                        assignment_id.as_bytes().to_vec().into(),
                        fixture.store_id.as_bytes().to_vec().into(),
                        role_id.as_bytes().to_vec().into(),
                        user_id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .expect("assign role");
        }
    }
    tx.commit().await.expect("commit role");
}

async fn login_from(app: &axum::Router, ip: [u8; 4], email: &str, password: Option<&str>) -> axum::response::Response {
    let mut body = serde_json::json!({ "email": email });
    if let Some(password) = password {
        body["password"] = password.into();
    }
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v1/admin/auth/login")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((ip, 4000))));
    app.clone().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn login_rate_limit_returns_429() {
    let fixture = seeded().await;
    let app = &fixture.app;
    for _ in 0..6 {
        let ok = login_from(app, [192, 0, 2, 1], "staff@example.com", Some("correct-horse")).await;
        assert_eq!(ok.status(), 200);
        assert_eq!(ok.headers()["ratelimit-remaining"], "5");
    }
    for _ in 0..5 {
        let bad = login_from(app, [192, 0, 2, 1], "staff@example.com", Some("wrong-password")).await;
        assert_eq!(bad.status(), 401);
    }
    let limited = login_from(app, [192, 0, 2, 1], "other@example.com", None).await;
    assert_eq!(limited.status(), 429);
    assert!(limited.headers().contains_key("retry-after"));
    let bytes = limited.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["error"]["code"], "rate_limit_exceeded");

    let same_email = login_from(app, [192, 0, 2, 2], " Staff@Example.com ", Some("correct-horse")).await;
    assert_eq!(same_email.status(), 429);
    assert!(same_email.headers().contains_key("retry-after"));
}

async fn publishable(fixture: &Fixture, server_side: bool) -> String {
    ecom_identity::api_keys::create_publishable(
        &fixture.db,
        &fixture.keys,
        fixture.store_id,
        "storefront",
        None,
        server_side,
    )
    .await
    .expect("publishable key")
    .plaintext_token
}

async fn store_post(app: &axum::Router, path: &str, ip: [u8; 4], headers: &[(&str, &str)], body: &str) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/v1/store{path}"))
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(axum::body::Body::from(body.to_string())).unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((ip, 4000))));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn repeated_email_key_keeps_the_account_limit() {
    let fixture = seeded().await;
    let key = publishable(&fixture, false).await;
    let app = build_router(AppState::commerce(fixture.db.clone(), fixture.keys.clone(), std::env::temp_dir()));
    let body = r#"{"email":"decoy@example.com","email":"victim@example.com","password":"wrong-password"}"#;
    for n in 0..5 {
        let (status, out) = store_post(&app, "/auth/login", [192, 0, 2, n], &[("x-ecom-api-key", &key)], body).await;
        assert_eq!(status, 401, "{out}");
    }
    let (status, out) = store_post(&app, "/auth/login", [192, 0, 2, 9], &[("x-ecom-api-key", &key)], body).await;
    assert_eq!(status, 429, "{out}");
}

#[tokio::test]
async fn server_side_keys_forward_buyer_addresses() {
    let fixture = seeded().await;
    let app = &fixture.app;
    let server = publishable(&fixture, true).await;
    let browser = publishable(&fixture, false).await;
    let register = async |key: &str, buyer: &str| {
        store_post(app, "/auth/register", [192, 0, 2, 1], &[("x-ecom-api-key", key), ("x-ecom-buyer-ip", buyer)], "{}").await
    };

    let (status, out) = register(&server, "not-an-ip").await;
    assert_eq!(status, 400, "{out}");
    assert_eq!(out["error"]["code"], "invalid_buyer_ip");

    for _ in 0..3 {
        assert_eq!(register(&browser, "not-an-ip").await.0, 422);
    }
    assert_eq!(register(&browser, "198.51.100.1").await.0, 429);

    for n in 0..60 {
        let (status, out) = register(&server, &format!("198.51.100.{n}")).await;
        assert_eq!(status, 422, "{n}: {out}");
    }
    // The ceiling refills once a second while these requests run.
    let mut status = 0;
    for n in 0..60 {
        status = register(&server, &format!("203.0.113.{n}")).await.0;
        if status == 429 {
            break;
        }
    }
    assert_eq!(status, 429);
}

#[tokio::test]
async fn webhook_limit_is_per_endpoint() {
    let fixture = seeded().await;
    let state = AppState::foundation(fixture.db.clone(), fixture.keys.clone());
    let endpoint = Uuid::now_v7();
    for _ in 0..600 {
        assert!(ecom_api::limit_webhook(&state, fixture.store_id, endpoint).is_ok());
    }
    let mut refused = None;
    for _ in 0..100 {
        if let Err(response) = ecom_api::limit_webhook(&state, fixture.store_id, endpoint) {
            refused = Some(response);
            break;
        }
    }
    assert_eq!(refused.expect("endpoint limit").status(), 429);
    assert!(ecom_api::limit_webhook(&state, fixture.store_id, Uuid::now_v7()).is_ok());
}

#[tokio::test]
async fn every_admin_login_body_form_charges_the_email() {
    let fixture = seeded().await;
    let nested = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let forms = [
        r#"["EMAIL","wrong-password"]"#.to_string(),
        r#"{"email":"EMAIL","password":"wrong-password","extra":1e400}"#.to_string(),
        r#"{"email":"EMAIL","password":"wrong-password","extra":"\ud800"}"#.to_string(),
        format!(r#"{{"email":"EMAIL","password":"wrong-password","extra":{nested}}}"#),
    ];
    for (i, form) in forms.iter().enumerate() {
        let email = format!("victim{i}@example.com");
        let body = form.replace("EMAIL", &email);
        let send = async |n: u8| {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/admin/auth/login")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.clone()))
                .unwrap();
            let ip = [198, 51, i as u8, n];
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((ip, 4000))));
            fixture.app.clone().oneshot(request).await.unwrap().status().as_u16()
        };
        for n in 0..5 {
            assert_eq!(send(n).await, 401, "form {i}");
        }
        assert_eq!(send(9).await, 429, "form {i}");
    }
}
