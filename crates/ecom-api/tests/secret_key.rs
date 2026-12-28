use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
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
            email: "keys@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Key".into(),
            last_name: "Owner".into(),
            store_name: "Key Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState {
        db: db.clone(),
        keys: keys.clone(),
    });
    Fixture {
        test_db,
        db,
        keys,
        store_id: setup.store_id,
        app,
    }
}

async fn json_get(app: axum::Router, headers: &[(&str, String)]) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder()
        .method("GET")
        .uri("/api/v1/admin");
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let response = app
        .oneshot(builder.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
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
async fn issue_secret_key_returns_plaintext_once() {
    let fixture = seeded().await;
    let created = create_secret_key(
        &fixture.db,
        &fixture.keys,
        fixture.store_id,
        "Admin CLI",
        &["read_settings".into()],
    )
    .await
    .expect("create");
    assert!(created.plaintext_token.starts_with("sk_"));

    let ctx = TenantContext::new(fixture.store_id, "system:test");
    let tx = fixture.db.begin_read(&ctx).await.expect("tenant");
    let sql = match fixture.test_db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT kind, public_token, token_digest, scopes::text AS scopes \
             FROM api_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT kind, public_token, token_digest, scopes \
             FROM api_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match fixture.test_db.db().dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [
                match fixture.test_db.db().dialect() {
                    ecom_db::Dialect::Postgres => fixture.store_id.to_string().into(),
                    ecom_db::Dialect::Sqlite => fixture.store_id.as_bytes().to_vec().into(),
                },
                match fixture.test_db.db().dialect() {
                    ecom_db::Dialect::Postgres => created.id.to_string().into(),
                    ecom_db::Dialect::Sqlite => created.id.as_bytes().to_vec().into(),
                },
            ],
        ))
        .await
        .expect("query")
        .expect("row");
    let kind: String = row.try_get("", "kind").expect("kind");
    assert_eq!(kind, "secret");
    let public_token: Option<String> = row.try_get("", "public_token").ok().flatten();
    assert!(public_token.is_none());
    let digest: Vec<u8> = row.try_get("", "token_digest").expect("digest");
    assert_eq!(digest, fixture.keys.digest(&created.plaintext_token));
    assert_ne!(digest, created.plaintext_token.as_bytes());
    let scopes: String = row.try_get("", "scopes").expect("scopes");
    assert!(scopes.contains("read_settings"));
    tx.rollback().await.expect("rollback");

    let empty = create_secret_key(
        &fixture.db,
        &fixture.keys,
        fixture.store_id,
        "No scopes",
        &[],
    )
    .await;
    assert!(empty.is_err());
    let _ = fixture.test_db;
}

#[tokio::test]
async fn admin_call_with_secret_key_succeeds() {
    let fixture = seeded().await;
    let created = create_secret_key(
        &fixture.db,
        &fixture.keys,
        fixture.store_id,
        "Admin CLI",
        &["read_settings".into()],
    )
    .await
    .expect("create");
    let (status, body) = json_get(
        fixture.app.clone(),
        &[(
            "authorization",
            format!("Bearer {}", created.plaintext_token),
        )],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);

    let other = Uuid::now_v7();
    let (status, body) = json_get(
        fixture.app,
        &[
            (
                "authorization",
                format!("Bearer {}", created.plaintext_token),
            ),
            ("x-ecom-store-id", other.to_string()),
        ],
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "store_mismatch");
    let _ = fixture.test_db;
}

#[tokio::test]
async fn admin_call_with_bad_secret_key_returns_401() {
    let fixture = seeded().await;
    let (status, body) = json_get(
        fixture.app,
        &[("authorization", "Bearer sk_not-a-real-secret-key".into())],
    )
    .await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    let _ = fixture.test_db;
}
