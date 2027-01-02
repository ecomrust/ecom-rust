use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn app() -> (TestDb, axum::Router) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "openapi@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Open".into(),
            last_name: "Api".into(),
            store_name: "Docs".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    (test_db, build_router(AppState::foundation(db, keys)))
}

async fn openapi_version(app: axum::Router, uri: &str) -> String {
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{uri}");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    json["openapi"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn openapi_reports_3_1() {
    let (_db, app) = app().await;
    let store = openapi_version(app.clone(), "/api/v1/store/openapi.json").await;
    let admin = openapi_version(app.clone(), "/api/v1/admin/openapi.json").await;
    assert!(store.starts_with("3.1"), "store openapi {store}");
    assert!(admin.starts_with("3.1"), "admin openapi {admin}");

    let response = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/store/openapi.json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    for path in [
        "/api/v1/store/store",
        "/api/v1/store/products",
        "/api/v1/store/products/filters",
        "/api/v1/store/categories",
        "/api/v1/store/categories/{id_or_permalink}",
        "/api/v1/store/carts",
        "/api/v1/store/carts/{id}",
        "/api/v1/store/carts/{id}/items",
        "/api/v1/store/carts/{id}/items/{item_id}",
        "/api/v1/store/carts/{id}/payment_methods",
        "/api/v1/store/delivery_methods",
        "/api/v1/store/carts/{id}/fulfillments/{fulfillment_id}",
        "/api/v1/store/carts/{id}/associate",
        "/api/v1/store/carts/{id}/payments",
        "/api/v1/store/carts/{id}/complete",
        "/api/v1/store/orders/{id}",
        "/api/v1/store/orders/{id}/cancel",
        "/api/v1/store/auth/register",
        "/api/v1/store/auth/login",
    ] {
        assert!(json["paths"][path].is_object(), "missing {path} in {json}");
    }

    let response = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/admin/openapi.json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    for path in [
        "/api/v1/admin/auth/login",
        "/api/v1/admin/auth/refresh",
        "/api/v1/admin/auth/logout",
        "/api/v1/admin/auth/setup",
        "/api/v1/admin/auth/setup/countries",
        "/api/v1/admin/me",
        "/api/v1/admin/dashboard_context",
        "/api/v1/admin/store",
        "/api/v1/admin/markets",
        "/api/v1/admin/markets/{id}",
        "/api/v1/admin/delivery_profiles",
        "/api/v1/admin/delivery_zones",
        "/api/v1/admin/delivery_zones/{id}",
        "/api/v1/admin/delivery_methods",
        "/api/v1/admin/delivery_methods/{id}",
        "/api/v1/admin/products/{id}",
        "/api/v1/admin/products/{id}/archive",
        "/api/v1/admin/products/{id}/draft",
        "/api/v1/admin/products/{id}/variants/{vid}",
        "/api/v1/admin/option_types/{id}",
        "/api/v1/admin/products/{id}/media",
        "/api/v1/admin/products/{id}/media/{mid}",
        "/api/v1/admin/orders",
        "/api/v1/admin/orders/{id}",
        "/api/v1/admin/orders/{id}/cancel",
        "/api/v1/admin/orders/{id}/payments",
        "/api/v1/admin/variants",
        "/api/v1/admin/stock_locations",
        "/api/v1/admin/stock_locations/{id}",
        "/api/v1/admin/stock_levels",
        "/api/v1/admin/stock_levels/bulk_upsert",
        "/api/v1/admin/stock_levels/{id}",
        "/api/v1/admin/stock_movements",
        "/api/v1/admin/stock_reservations",
        "/api/v1/admin/sellers",
        "/api/v1/admin/sellers/{seller_id}/invitations/{id}/acceptance_link",
        "/api/v1/admin/seller_requirements",
    ] {
        assert!(json["paths"][path].is_object(), "missing {path} in {json}");
    }

    let seller = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/seller/openapi.json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seller.status(), 404);

    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let state = AppState::foundation(db, keys);
    let settings = ecom_api::ServerSettings {
        marketplace: true,
        ..(*state.settings).clone()
    };
    let on = build_router(state.with_settings(settings));
    let response = on
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/seller/openapi.json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        json["openapi"]
            .as_str()
            .unwrap_or_default()
            .starts_with("3.1")
    );
    for path in [
        "/api/v1/seller/auth/login",
        "/api/v1/seller/auth/refresh",
        "/api/v1/seller/auth/logout",
        "/api/v1/seller/auth/invitations/lookup",
        "/api/v1/seller/auth/invitations/accept",
        "/api/v1/seller/me",
        "/api/v1/seller/profile",
        "/api/v1/seller/onboarding",
        "/api/v1/seller/onboarding/submit_for_review",
        "/api/v1/seller/requirements/{requirement_id}/submissions",
        "/api/v1/seller/requirement_submissions/{id}/download",
    ] {
        assert!(json["paths"][path].is_object(), "missing {path}");
    }
}
