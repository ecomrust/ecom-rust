use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

#[tokio::test]
async fn admin_missing_store_returns_store_required() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "tenant@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ten".into(),
            last_name: "Ant".into(),
            store_name: "Tenant".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState::foundation(db, keys));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/admin")
                .header("authorization", format!("Bearer {}", setup.access_token))
                .header("host", "other-store.example")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["code"], "store_required");
}
