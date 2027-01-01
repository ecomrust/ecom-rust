use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::{test_dialect, TestDb};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

struct Seed {
    db: TestDb,
    app: axum::Router,
    publishable_key: String,
    store_id: Uuid,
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
    let files = std::env::temp_dir().join(format!("ecom-idem-{}", setup.store_id));
    let app = build_router(AppState::commerce(db, keys, files));
    Seed {
        db: test_db,
        app,
        publishable_key: setup.publishable_key,
        store_id: setup.store_id,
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

#[tokio::test]
async fn idempotency_key_reused() {
    let seed = seeded().await;
    let (status, _, created) = send(
        seed.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("reuse-key"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let (status, _, json) = send(
        seed.app,
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("reuse-key"),
        None,
        "{\"note\":\"other\"}",
    )
    .await;
    assert_eq!(status, 422);
    assert_eq!(json["error"]["code"], "idempotency_key_reused");
}

#[tokio::test]
async fn idempotency_key_in_progress() {
    let seed = seeded().await;
    insert_live_claim(&seed, "busy-key", b"{}").await;
    let (status, headers, json) = send(
        seed.app,
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("busy-key"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 409, "{json}");
    assert_eq!(json["error"]["code"], "idempotency_key_in_progress");
    assert_eq!(
        headers
            .get("retry-after")
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );
}

#[tokio::test]
async fn expired_lease_takeover_creates_one_cart() {
    let seed = seeded().await;
    for i in 0..8 {
        let key = format!("expired-lease-{i}");
        insert_expired_claim(&seed, &key, b"{}").await;
        let app_a = seed.app.clone();
        let app_b = seed.app.clone();
        let pk_a = seed.publishable_key.clone();
        let pk_b = seed.publishable_key.clone();
        let key_a = key.clone();
        let key_b = key.clone();
        let (a, b) = tokio::join!(
            send(
                app_a,
                "POST",
                "/api/v1/store/carts",
                &pk_a,
                Some(&key_a),
                None,
                "{}"
            ),
            send(
                app_b,
                "POST",
                "/api/v1/store/carts",
                &pk_b,
                Some(&key_b),
                None,
                "{}"
            ),
        );
        let created = [a, b]
            .into_iter()
            .filter(|(status, _, json)| *status == 201 && json["id"].as_str().is_some())
            .map(|(_, _, json)| json["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(
            created.len() <= 1 || created[0] == created[1],
            "expired lease race created two carts: {created:?}"
        );
        assert!(
            !created.is_empty(),
            "one retry must create or replay a cart"
        );
    }
    assert_eq!(cart_count(&seed).await, 8);
}

#[tokio::test]
async fn invalid_idempotency_key() {
    let seed = seeded().await;
    let (status, _, json) = send(
        seed.app,
        "POST",
        "/api/v1/store/carts",
        &seed.publishable_key,
        Some("bad key"),
        None,
        "{}",
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(json["error"]["code"], "invalid_idempotency_key");
}

async fn insert_expired_claim(seed: &Seed, key: &str, body: &[u8]) {
    insert_claim_row(seed, key, body, true).await;
}

async fn insert_live_claim(seed: &Seed, key: &str, body: &[u8]) {
    insert_claim_row(seed, key, body, false).await;
}

async fn insert_claim_row(seed: &Seed, key: &str, body: &[u8], expired: bool) {
    let dialect = seed.db.db().dialect();
    let api_key_id = lookup_key_id(seed).await;
    let identity = format!("api_key:{api_key_id}");
    let caller_hash = Sha256::digest(identity.as_bytes()).to_vec();
    let mut hasher = Sha256::new();
    hasher.update(b"POST\n/carts\n\n");
    hasher.update(body);
    let fingerprint = hasher.finalize().to_vec();
    let id = Uuid::now_v7();
    let txn = seed.db.db().conn().begin().await.expect("begin");
    if dialect == ecom_db::Dialect::Postgres {
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT set_config('app.store_id', $1, true)",
            [seed.store_id.to_string().into()],
        ))
        .await
        .expect("set store");
    }
    let sql = match dialect {
        ecom_db::Dialect::Postgres if expired => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'store', $3, $4, $5, 'in_progress', now() - interval '1 second', now() + interval '24 hours', now(), now())"
        }
        ecom_db::Dialect::Postgres => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'store', $3, $4, $5, 'in_progress', now() + interval '60 seconds', now() + interval '24 hours', now(), now())"
        }
        ecom_db::Dialect::Sqlite if expired => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, 'store', ?, ?, ?, 'in_progress', datetime('now', '-1 second'), datetime('now', '+24 hours'), datetime('now'), datetime('now'))"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, 'store', ?, ?, ?, 'in_progress', datetime('now', '+60 seconds'), datetime('now', '+24 hours'), datetime('now'), datetime('now'))"
        }
    };
    txn.execute_raw(Statement::from_sql_and_values(
        backend(dialect),
        sql,
        [
            uuid_val(dialect, id),
            uuid_val(dialect, seed.store_id),
            caller_hash.into(),
            key.to_string().into(),
            fingerprint.into(),
        ],
    ))
    .await
    .expect("insert claim");
    txn.commit().await.expect("commit");
}

async fn lookup_key_id(seed: &Seed) -> Uuid {
    let dialect = seed.db.db().dialect();
    let txn = seed.db.db().conn().begin().await.expect("begin");
    if dialect == ecom_db::Dialect::Postgres {
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT set_config('app.store_id', $1, true)",
            [seed.store_id.to_string().into()],
        ))
        .await
        .expect("set store");
    }
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM api_keys WHERE store_id = $1::uuid AND kind = 'publishable'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM api_keys WHERE store_id = ? AND kind = 'publishable'"
        }
    };
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [uuid_val(dialect, seed.store_id)],
        ))
        .await
        .expect("lookup key")
        .expect("publishable key");
    txn.commit().await.expect("commit");
    if let Ok(id) = row.try_get::<Uuid>("", "id") {
        return id;
    }
    if let Ok(raw) = row.try_get::<String>("", "id") {
        return Uuid::parse_str(&raw).expect("uuid");
    }
    let bytes: Vec<u8> = row.try_get("", "id").expect("id bytes");
    Uuid::from_slice(&bytes).expect("uuid bytes")
}

async fn cart_count(seed: &Seed) -> i64 {
    let dialect = seed.db.db().dialect();
    let txn = seed.db.db().conn().begin().await.expect("begin");
    if dialect == ecom_db::Dialect::Postgres {
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT set_config('app.store_id', $1, true)",
            [seed.store_id.to_string().into()],
        ))
        .await
        .expect("set store");
    }
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT count(*)::bigint AS n FROM carts WHERE store_id = $1::uuid"
        }
        ecom_db::Dialect::Sqlite => "SELECT count(*) AS n FROM carts WHERE store_id = ?",
    };
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [uuid_val(dialect, seed.store_id)],
        ))
        .await
        .expect("count carts")
        .expect("count row");
    txn.commit().await.expect("commit");
    row.try_get("", "n").expect("n")
}

fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}
