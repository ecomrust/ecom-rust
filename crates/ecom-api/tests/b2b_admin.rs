use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    store_id: Uuid,
    token: String,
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
            email: "b2b-admin@example.com".into(),
            password: "correct-horse".into(),
            first_name: "B2b".into(),
            last_name: "Admin".into(),
            store_name: "B2B Admin".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-b2b-admin-{}", setup.store_id));
    let app = build_router(AppState::commerce(db, keys, files));
    Shop {
        _db: test_db,
        store_id: setup.store_id,
        token: setup.access_token,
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

#[tokio::test]
async fn admin_api_creates_catalog_price_list_break_group_and_assignment() {
    let shop = shop().await;
    let (status, product) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Crate",
            "price": { "amount": "12.00", "currency": "USD" },
            "stock": 20
        })),
    )
    .await;
    assert_eq!(status, 201, "{product}");
    let product_id = product["id"].as_str().unwrap().to_string();
    let variant_id = product["default_variant_id"].as_str().unwrap().to_string();

    let (status, customer) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/customers",
        &admin(&shop),
        Some(serde_json::json!({ "email": "buyer@example.com" })),
    )
    .await;
    assert_eq!(status, 201, "{customer}");
    let customer_id = customer["id"].as_str().unwrap().to_string();

    let (status, group) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/customer_groups",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Wholesale" })),
    )
    .await;
    assert_eq!(status, 201, "{group}");
    let group_id = group["id"].as_str().unwrap().to_string();

    let (status, added) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/customers/bulk_add_to_groups",
        &admin(&shop),
        Some(serde_json::json!({
            "customer_ids": [customer_id],
            "customer_group_ids": [group_id]
        })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["added_count"], 1);

    let (status, company) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Acme" })),
    )
    .await;
    assert_eq!(status, 201, "{company}");
    let company_id = company["id"].as_str().unwrap().to_string();

    let (status, catalog) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/catalogs",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Trade" })),
    )
    .await;
    assert_eq!(status, 201, "{catalog}");
    let catalog_id = catalog["id"].as_str().unwrap().to_string();
    let owned_list = catalog["price_list_id"]
        .as_str()
        .expect("catalog owns a price list")
        .to_string();

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/catalogs",
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"][0]["id"], catalog_id);

    let (status, updated) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/catalogs/{catalog_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "description": "Company assortment" })),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["description"], "Company assortment");

    let (status, products) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{catalog_id}/products"),
        &admin(&shop),
        Some(serde_json::json!({ "product_ids": [product_id] })),
    )
    .await;
    assert_eq!(status, 200, "{products}");
    assert_eq!(products["added_count"], 1);

    let (status, rules) = call(
        shop.app.clone(),
        "PUT",
        &format!("/api/v1/admin/catalogs/{catalog_id}/quantity_rules"),
        &admin(&shop),
        Some(serde_json::json!({
            "terms": [{ "variant_id": variant_id, "minimum_order_quantity": 6 }]
        })),
    )
    .await;
    assert_eq!(status, 200, "{rules}");
    assert_eq!(rules["updated_count"], 1);

    let (status, both) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{catalog_id}/assign"),
        &admin(&shop),
        Some(serde_json::json!({
            "customer_group_id": group_id,
            "company_id": company_id
        })),
    )
    .await;
    assert_eq!(status, 422, "{both}");

    let (status, assignment) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{catalog_id}/assign"),
        &admin(&shop),
        Some(serde_json::json!({
            "audience_type": "company",
            "audience_id": company_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{assignment}");
    assert_eq!(assignment["company_id"], company_id);
    assert!(assignment["customer_group_id"].is_null());

    let (status, group_assignment) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{catalog_id}/assign"),
        &admin(&shop),
        Some(serde_json::json!({
            "audience_type": "customer_group",
            "audience_id": group_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{group_assignment}");
    assert_eq!(group_assignment["customer_group_id"], group_id);
    assert!(group_assignment["company_id"].is_null());

    let (status, price_list) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/price_lists",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Standalone" })),
    )
    .await;
    assert_eq!(status, 201, "{price_list}");
    let list_id = price_list["id"].as_str().unwrap().to_string();

    let (status, breaks) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/prices/bulk_upsert",
        &admin(&shop),
        Some(serde_json::json!({
            "prices": [
                {
                    "variant_id": variant_id,
                    "price_list_id": owned_list,
                    "min_quantity": 1,
                    "price": { "amount": "9.00", "currency": "USD" }
                },
                {
                    "variant_id": variant_id,
                    "price_list_id": owned_list,
                    "min_quantity": 10,
                    "price": { "amount": "7.00", "currency": "USD" }
                },
                {
                    "variant_id": variant_id,
                    "price_list_id": list_id,
                    "min_quantity": 5,
                    "price": { "amount": "8.00", "currency": "USD" }
                }
            ]
        })),
    )
    .await;
    assert_eq!(status, 200, "{breaks}");
    assert_eq!(breaks["price_count"], 3);

    let (status, base) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/prices?filter[variant_id][eq]={variant_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{base}");
    assert_eq!(base["data"][0]["price"]["amount"], "12.00");

    let (status, owned_prices) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/price_lists/{owned_list}/products"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{owned_prices}");
    let mins: Vec<i64> = owned_prices["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["min_quantity"].as_i64().unwrap())
        .collect();
    assert!(mins.contains(&1) && mins.contains(&10), "{owned_prices}");

    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{catalog_id}/activate"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    assert_eq!(activated["status"], "active");

    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/catalogs/{catalog_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["assignments"].as_array().unwrap().len(), 2);

    let (status, group_shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/customer_groups/{group_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{group_shown}");
    assert_eq!(group_shown["customers_count"], 1);

    let (status, companies) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/companies",
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{companies}");
    assert_eq!(companies["data"][0]["id"], company_id);
}
