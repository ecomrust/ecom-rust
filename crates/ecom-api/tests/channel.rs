use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use tower::ServiceExt;
use uuid::Uuid;

struct Seed {
    db: TestDb,
    app: axum::Router,
    keys: AuthKeys,
    store_id: Uuid,
    channel_id: Uuid,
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
            email: "channel@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Channel".into(),
            last_name: "Owner".into(),
            store_name: "Channel Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState::foundation(db, keys.clone()));
    Seed {
        db: test_db,
        app,
        keys,
        store_id: setup.store_id,
        channel_id: setup.channel_id,
        publishable_key: setup.publishable_key,
    }
}

async fn with_store<F, Fut>(seed: &Seed, f: F)
where
    F: FnOnce(sea_orm::DatabaseTransaction) -> Fut,
    Fut: std::future::Future<Output = sea_orm::DatabaseTransaction>,
{
    let txn = seed.db.db().conn().begin().await.expect("begin");
    if seed.db.db().dialect() == ecom_db::Dialect::Postgres {
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT set_config('app.store_id', $1, true)",
            [seed.store_id.to_string().into()],
        ))
        .await
        .expect("set store");
    }
    let txn = f(txn).await;
    txn.commit().await.expect("commit");
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

async fn insert_channel(seed: &Seed, code: &str, active: bool) -> Uuid {
    let id = Uuid::now_v7();
    let dialect = seed.db.db().dialect();
    with_store(seed, |txn| async move {
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3, $4, 'retail', $5, false, '{}'::jsonb, now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, 'retail', ?, 0, '{}', datetime('now'), datetime('now'))"
            }
        };
        let active_val: sea_orm::Value = match dialect {
            ecom_db::Dialect::Postgres => active.into(),
            ecom_db::Dialect::Sqlite => i32::from(active).into(),
        };
        txn.execute_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [
                uuid_val(dialect, id),
                uuid_val(dialect, seed.store_id),
                format!("Channel {code}").into(),
                code.to_string().into(),
                active_val,
            ],
        ))
        .await
        .expect("insert channel");
        txn
    })
    .await;
    id
}

async fn deactivate(seed: &Seed, channel_id: Uuid) {
    let dialect = seed.db.db().dialect();
    with_store(seed, |txn| async move {
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE channels SET active = false WHERE store_id = $1::uuid AND id = $2::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE channels SET active = 0 WHERE store_id = ? AND id = ?"
            }
        };
        txn.execute_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [
                uuid_val(dialect, seed.store_id),
                uuid_val(dialect, channel_id),
            ],
        ))
        .await
        .expect("deactivate");
        txn
    })
    .await;
}

async fn unbound_key(seed: &Seed) -> String {
    let plaintext = format!("pk_{}", Uuid::now_v7().simple());
    let digest = seed.keys.digest(&plaintext);
    let prefix: String = plaintext.chars().take(12).collect();
    let id = Uuid::now_v7();
    let dialect = seed.db.db().dialect();
    let stored = plaintext.clone();
    with_store(seed, |txn| async move {
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, 'Unbound', 'publishable', $3, $4, $5, '[]'::jsonb, NULL, false, 'active', 'system', now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
                 VALUES (?, ?, 'Unbound', 'publishable', ?, ?, ?, '[]', NULL, 0, 'active', 'system', datetime('now'), datetime('now'))"
            }
        };
        txn.execute_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [
                uuid_val(dialect, id),
                uuid_val(dialect, seed.store_id),
                digest.into(),
                prefix.into(),
                stored.into(),
            ],
        ))
        .await
        .expect("insert unbound key");
        txn
    })
    .await;
    plaintext
}

fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

async fn store_get(
    app: axum::Router,
    key: &str,
    channel: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder()
        .uri("/api/v1/store")
        .header("x-ecom-api-key", key);
    if let Some(channel) = channel {
        builder = builder.header("x-ecom-channel", channel);
    }
    let response = app
        .oneshot(builder.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test]
async fn unknown_header_channel_not_found() {
    let seed = seeded().await;
    let key = unbound_key(&seed).await;
    let (status, json) = store_get(seed.app.clone(), &key, Some("missing")).await;
    assert_eq!(status, 422);
    assert_eq!(json["error"]["code"], "channel_not_found");

    let (status, json) = store_get(seed.app, &key, Some("")).await;
    assert_eq!(status, 422);
    assert_eq!(json["error"]["code"], "channel_not_found");
}

#[tokio::test]
async fn bound_conflict_channel_mismatch() {
    let seed = seeded().await;
    insert_channel(&seed, "wholesale", true).await;
    let (status, json) = store_get(seed.app, &seed.publishable_key, Some("wholesale")).await;
    assert_eq!(status, 422);
    assert_eq!(json["error"]["code"], "channel_mismatch");
}

#[tokio::test]
async fn inactive_channel_inactive() {
    let seed = seeded().await;
    deactivate(&seed, seed.channel_id).await;
    let (status, json) = store_get(seed.app.clone(), &seed.publishable_key, None).await;
    assert_eq!(status, 403);
    assert_eq!(json["error"]["code"], "channel_inactive");

    let seed = seeded().await;
    let key = unbound_key(&seed).await;
    insert_channel(&seed, "closed", false).await;
    let (status, json) = store_get(seed.app, &key, Some("closed")).await;
    assert_eq!(status, 403);
    assert_eq!(json["error"]["code"], "channel_inactive");
}

#[tokio::test]
async fn omitted_header_uses_default_channel() {
    let seed = seeded().await;
    let key = unbound_key(&seed).await;
    insert_channel(&seed, "wholesale", true).await;
    let (status, json) = store_get(seed.app, &key, None).await;
    assert_eq!(status, 200);
    assert_eq!(json["channel"], "online");
}
