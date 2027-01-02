use axum::Router;
use axum::body::Body;
use axum::http::Request;
use ecom_api::{AppState, ServerSettings, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    app: Router,
    store_id: Uuid,
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    };
    let response = app.clone().oneshot(request.unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn shop(email: &str) -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Northwind".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let files = std::env::temp_dir().join(format!("ecom-marketplace-{}", setup.store_id));
    let state = AppState::commerce(db.clone(), keys, files).with_marketplace();
    let settings = ServerSettings {
        marketplace: true,
        ..(*state.settings).clone()
    };
    let ctx = TenantContext::new(setup.store_id, "test");
    let mut tx = db.begin(&ctx).await.unwrap();
    ecom_marketplace::ensure_defaults(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    Shop {
        _db: test_db,
        app: build_router(state.with_settings(settings)),
        store_id: setup.store_id,
    }
}

async fn admin_token(app: &Router, email: &str) -> String {
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(json!({"email": email, "password": "correct-horse"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body["access_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn seller_submits_staff_approves_and_cross_seller_read_is_refused() {
    let shop = shop("owner-onboard@example.com").await;
    let admin = admin_token(&shop.app, "owner-onboard@example.com").await;
    let store = shop.store_id.to_string();

    let (status, created) = call(
        &shop.app,
        "POST",
        "/api/v1/admin/sellers",
        &[
            ("authorization", bearer(&admin)),
            ("x-ecom-store-id", store.clone()),
        ],
        Some(json!({"name": "Ada"})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let seller_id = created["id"].as_str().unwrap().to_string();

    let (status, invited) = call(
        &shop.app,
        "POST",
        &format!("/api/v1/admin/sellers/{seller_id}/invite"),
        &[
            ("authorization", bearer(&admin)),
            ("x-ecom-store-id", store.clone()),
        ],
        Some(json!({"email": "ada-seller@example.com"})),
    )
    .await;
    assert_eq!(status, 200, "{invited}");
    let token = invited["invitation_token"].as_str().unwrap().to_string();

    let (status, accepted) = call(
        &shop.app,
        "POST",
        "/api/v1/seller/auth/invitations/accept",
        &[],
        Some(json!({
            "token": token,
            "password": "correct-horse-seller",
            "first_name": "Ada",
            "last_name": "Seller"
        })),
    )
    .await;
    assert_eq!(status, 200, "{accepted}");
    let seller_token = accepted["access_token"].as_str().unwrap().to_string();

    let (status, checklist) = call(
        &shop.app,
        "GET",
        &format!("/api/v1/admin/sellers/{seller_id}/onboarding"),
        &[
            ("authorization", bearer(&admin)),
            ("x-ecom-store-id", store.clone()),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{checklist}");
    for line in checklist["requirements"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        if line["blocking"].as_bool() == Some(true) {
            let requirement = line["id"].as_str().unwrap();
            let (waive_status, waived) = call(
                &shop.app,
                "POST",
                &format!("/api/v1/admin/sellers/{seller_id}/requirement_submissions"),
                &[
                    ("authorization", bearer(&admin)),
                    ("x-ecom-store-id", store.clone()),
                ],
                Some(json!({"requirement_id": requirement})),
            )
            .await;
            assert_eq!(waive_status, 201, "{waived}");
        }
    }

    let (status, submitted) = call(
        &shop.app,
        "POST",
        "/api/v1/seller/onboarding/submit_for_review",
        &[
            ("authorization", bearer(&seller_token)),
            ("x-ecom-seller-id", seller_id.clone()),
        ],
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{submitted}");
    assert_eq!(submitted["status"], "ready_for_review");

    let (status, approved) = call(
        &shop.app,
        "POST",
        &format!("/api/v1/admin/sellers/{seller_id}/approve"),
        &[
            ("authorization", bearer(&admin)),
            ("x-ecom-store-id", store.clone()),
        ],
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["status"], "approved");

    let (status, other) = call(
        &shop.app,
        "POST",
        "/api/v1/admin/sellers",
        &[
            ("authorization", bearer(&admin)),
            ("x-ecom-store-id", store.clone()),
        ],
        Some(json!({"name": "Bea"})),
    )
    .await;
    assert_eq!(status, 201, "{other}");
    let other_id = other["id"].as_str().unwrap().to_string();

    let (status, refused) = call(
        &shop.app,
        "GET",
        "/api/v1/seller/profile",
        &[
            ("authorization", bearer(&seller_token)),
            ("x-ecom-seller-id", other_id),
        ],
        None,
    )
    .await;
    assert_eq!(status, 403, "{refused}");
}
