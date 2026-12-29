use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn setup_creates_first_staff_and_store() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue setup");
    let result = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token.clone(),
            email: "Owner@Example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Northwind".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("consume setup");

    let dialect = test_db.db().dialect();
    let backend = match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let users = count(test_db.db().conn(), backend, "SELECT count(*) AS n FROM users").await;
    assert_eq!(users, 1);

    let ctx = ecom_kernel::TenantContext::new(result.store_id, "system:test");
    let tx = db.begin(&ctx).await.expect("tenant tx");
    let stores = count_tx(&tx, "SELECT count(*) AS n FROM stores WHERE id = ").await;
    let channels = count_tx(&tx, "SELECT count(*) AS n FROM channels WHERE store_id = ").await;
    let markets = count_tx(&tx, "SELECT count(*) AS n FROM markets WHERE store_id = ").await;
    assert_eq!(stores, 1);
    assert_eq!(channels, 1);
    assert_eq!(markets, 1);
    tx.commit().await.expect("commit");

    let hash = password_hash(test_db.db().conn(), backend).await;
    assert!(hash.starts_with("$argon2id$"), "password must be argon2id");
    assert!(!hash.contains("correct-horse"));

    let again = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "other@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Other".into(),
            last_name: "User".into(),
            store_name: "Other".into(),
            country_code: "US".into(),
        },
    )
    .await;
    let err = again.expect_err("second setup");
    assert_eq!(err.code, "setup_unavailable");

    let claims = keys
        .verify_access(&result.access_token, "admin_api")
        .expect("admin token");
    assert_eq!(claims.aud, "admin_api");
    assert!(keys.verify_access(&result.access_token, "store_api").is_err());
}

async fn count<C: ConnectionTrait>(conn: &C, backend: DatabaseBackend, sql: &str) -> i64 {
    let row = conn
        .query_one_raw(Statement::from_string(backend, sql.to_string()))
        .await
        .expect("count")
        .expect("row");
    row.try_get("", "n").expect("n")
}

async fn count_tx(tx: &ecom_kernel::Tx, prefix: &str) -> i64 {
    match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            let sql = format!("{prefix}$1::uuid");
            let row = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    &sql,
                    [tx.store_id().to_string().into()],
                ))
                .await
                .expect("count")
                .expect("row");
            row.try_get("", "n").expect("n")
        }
        ecom_db::Dialect::Sqlite => {
            let sql = format!("{prefix}?");
            let row = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    &sql,
                    [tx.store_id().as_bytes().to_vec().into()],
                ))
                .await
                .expect("count")
                .expect("row");
            row.try_get("", "n").expect("n")
        }
    }
}

async fn password_hash<C: ConnectionTrait>(conn: &C, backend: DatabaseBackend) -> String {
    let row = conn
        .query_one_raw(Statement::from_string(
            backend,
            "SELECT password_hash FROM users".to_string(),
        ))
        .await
        .expect("hash")
        .expect("row");
    row.try_get("", "password_hash").expect("password_hash")
}

fn input(token: &str) -> SetupInput {
    SetupInput {
        setup_token: token.into(),
        email: "owner@example.com".into(),
        password: "correct-horse".into(),
        first_name: "Ada".into(),
        last_name: "Lovelace".into(),
        store_name: "Northwind".into(),
        country_code: "JP".into(),
    }
}

#[tokio::test]
async fn setup_rejects_blank_names_and_unknown_countries() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let edits: [fn(&mut SetupInput); 4] = [
        |i| i.first_name = " ".into(),
        |i| i.last_name.clear(),
        |i| i.store_name = "  ".into(),
        |i| i.country_code = "XX".into(),
    ];
    for edit in edits {
        let mut candidate = input(&token);
        edit(&mut candidate);
        let err = consume_setup(&db, &keys, candidate).await.unwrap_err();
        assert_eq!(err.code, "validation_error");
    }
    let result = consume_setup(&db, &keys, input(&token)).await.unwrap();
    let tx = db
        .begin_read(&ecom_kernel::TenantContext::new(result.store_id, "system:test"))
        .await
        .unwrap();
    let store = ecom_stores::store_context(&tx).await.unwrap().unwrap();
    assert_eq!((store.default_currency.as_str(), store.content_locale.as_str()), ("JPY", "ja"));
    tx.rollback().await.unwrap();
    ecom_identity::sessions::refresh(&db, &keys, &result.refresh_token)
        .await
        .expect("setup session refreshes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_setup_token_issues_leave_one_pending_token() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let (db, keys) = (db.clone(), keys.clone());
        tasks.spawn(async move { issue_setup_token(&db, &keys).await });
    }
    while let Some(issued) = tasks.join_next().await {
        issued.unwrap().expect("issue");
    }
    let dialect = test_db.db().dialect();
    let backend = match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let pending = count(
        test_db.db().conn(),
        backend,
        "SELECT count(*) AS n FROM setup_tokens WHERE status = 'pending'",
    )
    .await;
    assert_eq!(pending, 1);
}
