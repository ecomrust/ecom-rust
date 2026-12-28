use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::{test_dialect, TestDb};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use tower::ServiceExt;

struct Seed {
    db: TestDb,
    app: axum::Router,
    publishable_key: String,
}

async fn seeded() -> Seed {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "cart@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Cart".into(),
            last_name: "Owner".into(),
            store_name: "Cart Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState { db, keys });
    Seed {
        db: test_db,
        app,
        publishable_key: setup.publishable_key,
    }
}

async fn send(
    app: axum::Router,
    method: &str,
    uri: &str,
    key: &str,
    idem: Option<&str>,
    cart_token: Option<&str>,
    body: &str,
) -> (u16, axum::http::HeaderMap, serde_json::Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("x-ecom-api-key", key)
        .header("content-type", "application/json");
    if let Some(idem) = idem {
        builder = builder.header("idempotency-key", idem);
    }
    if let Some(cart_token) = cart_token {
        builder = builder.header("x-ecom-cart-token", cart_token);
    }
    let response = app
        .oneshot(
            builder
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, json)
}

#[tokio::test]
async fn cart_create_with_idempotency_key() {
    let seed = seeded().await;
    let (status, _, json) = send(
        seed.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("cart-create-1"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 201, "guest cart create must succeed: {json}");
    let token = json["token"].as_str().expect("cart token");
    assert!(!token.is_empty());
    let cart_id = json["id"].as_str().expect("cart id").to_string();

    let (status, headers, replay) = send(
        seed.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("cart-create-1"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(replay, json);
    assert_eq!(
        headers
            .get("idempotent-replayed")
            .and_then(|value| value.to_str().ok()),
        Some("true")
    );

    let (status, _, body) = send(
        seed.app,
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &seed.publishable_key,
        Some("cart-patch-1"),
        Some(token),
        "{}",
    )
    .await;
    assert_eq!(status, 200, "cart token write must pass middleware: {body}");
}

#[tokio::test]
async fn guest_write_without_token_unsupported() {
    let seed = seeded().await;
    let (status, _, created) = send(
        seed.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("cart-create-2"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart_id = created["id"].as_str().expect("cart id");
    let (status, _, json) = send(
        seed.app,
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &seed.publishable_key,
        Some("cart-patch-2"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(json["error"]["code"], "idempotency_unsupported");
}

#[tokio::test]
async fn carts_and_idempotency_keys_force_rls() {
    if test_dialect() != ecom_db::Dialect::Postgres {
        return;
    }
    let seed = seeded().await;
    for table in ["carts", "idempotency_keys"] {
        let row = seed
            .db
            .db()
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT c.relrowsecurity, c.relforcerowsecurity \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = $1",
                [table.into()],
            ))
            .await
            .expect("catalog query")
            .unwrap_or_else(|| panic!("{table} missing"));
        let enabled: bool = row.try_get("", "relrowsecurity").expect("enabled");
        let forced: bool = row.try_get("", "relforcerowsecurity").expect("forced");
        assert!(enabled, "{table} must ENABLE ROW LEVEL SECURITY");
        assert!(forced, "{table} must FORCE ROW LEVEL SECURITY");
    }
}
