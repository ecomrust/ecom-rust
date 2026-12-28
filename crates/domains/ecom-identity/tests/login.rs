use ecom_identity::{consume_setup, issue_setup_token, login, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;

async fn seeded() -> (TestDb, Db, AuthKeys) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "staff@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Staff".into(),
            last_name: "User".into(),
            store_name: "Login Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    (test_db, db, keys)
}

#[tokio::test]
async fn login_valid_credentials() {
    let (_test_db, db, keys) = seeded().await;
    let result = login(&db, &keys, "staff@example.com", "correct-horse")
        .await
        .expect("valid login");
    let claims = keys
        .verify_access(&result.access_token, "admin_api")
        .expect("admin audience");
    assert_eq!(claims.aud, "admin_api");
    assert!(keys.verify_access(&result.access_token, "store_api").is_err());
    assert!(!result.refresh_token.is_empty());
}

#[tokio::test]
async fn login_invalid_credentials() {
    let (_test_db, db, keys) = seeded().await;
    let wrong = login(&db, &keys, "staff@example.com", "wrong-password")
        .await
        .expect_err("wrong password");
    let unknown = login(&db, &keys, "nobody@example.com", "correct-horse")
        .await
        .expect_err("unknown email");
    assert_eq!(wrong.code, "invalid_credentials");
    assert_eq!(unknown.code, "invalid_credentials");
    assert_eq!(wrong.message, unknown.message);

    for _ in 0..5 {
        let _ = login(&db, &keys, "staff@example.com", "wrong-password").await;
    }
    let locked = login(&db, &keys, "staff@example.com", "correct-horse")
        .await
        .expect_err("locked account");
    assert_eq!(locked.code, "invalid_credentials");
}
