use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    db: TestDb,
    kernel_db: Db,
    store_id: Uuid,
    token: String,
    publishable: String,
    app: axum::Router,
}

async fn shop() -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "companies@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Com".into(),
            last_name: "Pany".into(),
            store_name: "Companies".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-companies-{}", setup.store_id));
    let app = build_router(AppState::commerce(db.clone(), keys, files));
    Shop {
        db: test_db,
        kernel_db: db,
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app,
    }
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value).unwrap())
        .unwrap_or_default();
    if !bytes.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn admin(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![
        ("authorization", format!("Bearer {}", shop.token)),
        ("x-ecom-store-id", shop.store_id.to_string()),
    ]
}

fn store(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

async fn register(shop: &Shop, email: &str) -> (String, String) {
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(shop),
        Some(serde_json::json!({
            "email": email,
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    (
        registered["access_token"].as_str().unwrap().to_string(),
        registered["customer_id"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn company_tree_members_tax_and_cart() {
    let shop = shop().await;
    let (status, root) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Acme", "po_number_required": true })),
    )
    .await;
    assert_eq!(status, 201, "{root}");
    let root_id = root["id"].as_str().unwrap().to_string();

    let (status, child) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "West",
            "kind": "division",
            "parent_id": root_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{child}");
    assert_eq!(child["depth"], 2);
    let child_id = child["id"].as_str().unwrap().to_string();

    let mut parent = child_id.clone();
    for level in 3..=5 {
        let (status, node) = call(
            shop.app.clone(),
            "POST",
            "/api/v1/admin/companies",
            &admin(&shop),
            Some(serde_json::json!({
                "name": format!("L{level}"),
                "kind": "division",
                "parent_id": parent
            })),
        )
        .await;
        assert_eq!(status, 201, "{node}");
        parent = node["id"].as_str().unwrap().to_string();
    }
    let (status, sixth) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "TooDeep",
            "kind": "division",
            "parent_id": parent
        })),
    )
    .await;
    assert_eq!(status, 422, "{sixth}");

    let (status, cycle) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{root_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "parent_id": child_id })),
    )
    .await;
    assert_eq!(status, 422, "{cycle}");

    let (admin_token, admin_customer) = register(&shop, "admin-member@example.com").await;
    let (_buyer_token, buyer_customer) = register(&shop, "buyer-member@example.com").await;
    let (status, admin_member) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "customer_id": admin_customer, "role": "admin" })),
    )
    .await;
    assert_eq!(status, 201, "{admin_member}");
    assert_eq!(admin_member["member"]["role"], "admin");

    let (status, buyer_member) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "customer_id": buyer_customer, "role": "buyer" })),
    )
    .await;
    assert_eq!(status, 201, "{buyer_member}");
    assert_eq!(buyer_member["member"]["role"], "buyer");

    let (status, invite) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "email": "pending@example.com", "role": "buyer" })),
    )
    .await;
    assert_eq!(status, 201, "{invite}");
    assert_eq!(invite["invitation"]["status"], "pending");

    let (status, tax) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/tax_identifiers"),
        &admin(&shop),
        Some(serde_json::json!({ "kind": "eu_vat", "value": "de 123" })),
    )
    .await;
    assert_eq!(status, 201, "{tax}");
    assert_eq!(tax["value"], "DE123");

    let (status, reason) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/tax_exemption_reasons",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Resale", "code": "RESALE" })),
    )
    .await;
    assert_eq!(status, 201, "{reason}");
    let reason_id = reason["id"].as_str().unwrap().to_string();
    let (status, cert) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/tax_exemption_certificates"),
        &admin(&shop),
        Some(serde_json::json!({
            "tax_exemption_reason_id": reason_id,
            "certificate_number": "RS-1"
        })),
    )
    .await;
    assert_eq!(status, 201, "{cert}");
    assert_eq!(cert["certificate_number"], "RS-1");

    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart_id = created["id"].as_str().unwrap();
    let cart_token = created["token"].as_str().unwrap();
    let (status, associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", cart_token.to_string()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{associated}");
    assert_eq!(associated["company_id"].as_str(), Some(root_id.as_str()));

    let (status, named) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", cart_token.to_string()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        Some(serde_json::json!({ "company_id": child_id, "po_number": "PO-9" })),
    )
    .await;
    assert_eq!(status, 200, "{named}");
    assert_eq!(named["company_id"].as_str(), Some(child_id.as_str()));
    assert_eq!(named["po_number"], "PO-9");

    let (status, guest_company) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={root_id}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 404, "{guest_company}");

    let (status, member_company) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={root_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{member_company}");

    let _ = (shop.db, shop.kernel_db, Uuid::nil());
}
