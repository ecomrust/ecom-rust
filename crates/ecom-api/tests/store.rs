use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn seeded() -> (TestDb, axum::Router, String) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "store@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Store".into(),
            last_name: "Owner".into(),
            store_name: "Storefront".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let app = build_router(AppState::foundation(db, keys));
    (test_db, app, setup.publishable_key)
}

#[tokio::test]
async fn store_request_succeeds_with_publishable_key() {
    let (_db, app, key) = seeded().await;
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/store")
                .header("x-ecom-api-key", key)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
}

#[tokio::test]
async fn store_request_fails_without_publishable_key() {
    let (_db, app, _key) = seeded().await;
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/store")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
}

#[tokio::test]
async fn storefront_store_returns_the_store_and_key_kind() {
    let (_db, app, key) = seeded().await;
    let get = |key: Option<String>| {
        let mut request = axum::http::Request::builder().uri("/api/v1/store/store");
        if let Some(key) = key {
            request = request.header("x-ecom-api-key", key);
        }
        request.body(axum::body::Body::empty()).unwrap()
    };
    let anonymous = app.clone().oneshot(get(None)).await.unwrap();
    assert_eq!(anonymous.status(), 401);
    let response = app.oneshot(get(Some(key))).await.unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(uuid::Uuid::parse_str(json["id"].as_str().unwrap()).is_ok());
    assert_eq!(json["name"], "Storefront");
    assert_eq!(json["default_currency"], "USD");
    assert_eq!(json["default_locale"], "en");
    assert_eq!(json["default_country_code"], "US");
    assert_eq!(json["server_side_key"], false);
}
