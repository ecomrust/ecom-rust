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

fn json_breaks(variant: &str, list: &str, rows: &[(i32, &str)]) -> serde_json::Value {
    serde_json::json!({
        "prices": rows.iter().map(|(qty, amount)| serde_json::json!({
            "variant_id": variant,
            "price_list_id": list,
            "min_quantity": qty,
            "price": { "amount": amount, "currency": "USD" }
        })).collect::<Vec<_>>()
    })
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
        Some(serde_json::json!({
            "description": "Company assortment",
            "minimum_order_quantity": 6
        })),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["description"], "Company assortment");
    assert_eq!(updated["minimum_order_quantity"], 6);

    let (status, cleared) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/catalogs/{catalog_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "minimum_order_quantity": null })),
    )
    .await;
    assert_eq!(status, 200, "{cleared}");
    assert!(cleared["minimum_order_quantity"].is_null(), "{cleared}");

    let (status, bare) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/catalogs",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Bare" })),
    )
    .await;
    assert_eq!(status, 201, "{bare}");
    let (status, refused) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/catalogs/{}/activate", bare["id"].as_str().unwrap()),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "audience_required");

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

    let (status, catalog_products) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/catalogs/{catalog_id}/products?currency=USD"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{catalog_products}");
    let variant = &catalog_products["data"][0]["variants"][0];
    assert_eq!(variant["price"]["amount"], "9.00");
    assert_eq!(variant["source"], "price_list");
    assert_eq!(variant["breaks"].as_array().unwrap().len(), 2);
    assert_eq!(variant["quantity_rule"]["minimum_order_quantity"], 6);

    let rising = json_breaks(&variant_id, &owned_list, &[(1, "9.00"), (10, "11.00")]);
    let (status, rising_body) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/prices/bulk_upsert",
        &admin(&shop),
        Some(rising),
    )
    .await;
    assert_eq!(status, 422, "{rising_body}");

    let mut eleven = Vec::new();
    for qty in 1..=11 {
        eleven.push(serde_json::json!({
            "variant_id": variant_id,
            "price_list_id": owned_list,
            "min_quantity": qty,
            "price": { "amount": "9.00", "currency": "USD" }
        }));
    }
    let (status, too_many) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/prices/bulk_upsert",
        &admin(&shop),
        Some(serde_json::json!({ "prices": eleven })),
    )
    .await;
    assert_eq!(status, 422, "{too_many}");

    let (status, cleared_price) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/prices/bulk_upsert",
        &admin(&shop),
        Some(serde_json::json!({
            "prices": [{
                "variant_id": variant_id,
                "price_list_id": owned_list,
                "min_quantity": 10,
                "price": null
            }]
        })),
    )
    .await;
    assert_eq!(status, 200, "{cleared_price}");
    let (status, after_clear) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/price_lists/{owned_list}/products"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{after_clear}");
    let mins: Vec<i64> = after_clear["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["min_quantity"].as_i64().unwrap())
        .collect();
    assert_eq!(mins, vec![1], "{after_clear}");

    let body = serde_json::json!({
        "prices": [{
            "variant_id": variant_id,
            "price_list_id": owned_list,
            "min_quantity": 1,
            "price": { "amount": "9.00", "currency": "USD" }
        }]
    });
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let app = shop.app.clone();
        let headers = admin(&shop);
        let body = body.clone();
        tasks.push(tokio::spawn(async move {
            call(app, "POST", "/api/v1/admin/prices/bulk_upsert", &headers, Some(body)).await
        }));
    }
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 200, "{body}");
    }
    let (status, concurrent) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/price_lists/{owned_list}/products"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{concurrent}");
    assert_eq!(concurrent["data"].as_array().unwrap().len(), 1, "{concurrent}");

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
    assert_eq!(group_shown["customer_ids"][0], customer_id);

    let (status, other) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/customers",
        &admin(&shop),
        Some(serde_json::json!({ "email": "other@example.com" })),
    )
    .await;
    assert_eq!(status, 201, "{other}");
    let (status, filtered) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/customers?filter[customer_group_id][eq]={group_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{filtered}");
    let emails: Vec<&str> = filtered["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["email"].as_str().unwrap())
        .collect();
    assert_eq!(emails, vec!["buyer@example.com"], "{filtered}");

    let (status, bulk_ids) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/customers/bulk_add_to_groups",
        &admin(&shop),
        Some(serde_json::json!({
            "ids": [other["id"]],
            "customer_group_ids": [group_id]
        })),
    )
    .await;
    assert_eq!(status, 200, "{bulk_ids}");
    assert_eq!(bulk_ids["added_count"], 1);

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
