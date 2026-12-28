use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;

struct Shop {
    store_id: uuid::Uuid,
    token: String,
    publishable: String,
    app: axum::Router,
    _db: TestDb,
}

async fn shop(email: &str, store: &str) -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Cat".into(),
            last_name: "Alog".into(),
            store_name: store.into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-browse-{}", setup.store_id));
    let app = build_router(AppState::commerce(db, keys, files));
    Shop {
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app,
        _db: test_db,
    }
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<Vec<u8>>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(axum::body::Body::from(body.unwrap_or_default()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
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

async fn create_product(shop: &Shop, name: &str, price: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({ "name": name, "stock": 3 });
    if let Some(price) = price {
        body["price"] = serde_json::json!({ "amount": price, "currency": "USD" });
    }
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(serde_json::to_vec(&body).unwrap()),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    created
}

async fn activate(shop: &Shop, id: &str) {
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &admin(shop),
        Some(b"{}".to_vec()),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
}

#[tokio::test]
async fn store_lists_published_priced_products_and_hides_drafts() {
    let shop = shop("browse@example.com", "Browse Store").await;
    let live = create_product(&shop, "Canvas Tote", Some("18.00")).await;
    let draft = create_product(&shop, "Hidden Draft", Some("9.00")).await;
    let bare = create_product(&shop, "Unpriced", None).await;
    activate(&shop, live["id"].as_str().unwrap()).await;
    activate(&shop, bare["id"].as_str().unwrap()).await;

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    let names: Vec<&str> = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Canvas Tote"), "{listed}");
    assert!(!names.contains(&"Hidden Draft"), "{listed}");
    assert!(!names.contains(&"Unpriced"), "{listed}");
    assert_eq!(listed["data"][0]["price"]["amount"], "18.00");
    assert_eq!(listed["meta"]["has_more"], false);
    let _ = draft;

    let (status, filters) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products/filters",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{filters}");
    assert_eq!(filters["total_count"], 1);
}

#[tokio::test]
async fn search_matches_published_title_and_hides_drafts() {
    let shop = shop("search@example.com", "Search Store").await;
    let live = create_product(&shop, "Hello Lamp", Some("12.00")).await;
    let draft = create_product(&shop, "Hello Draft", Some("12.00")).await;
    activate(&shop, live["id"].as_str().unwrap()).await;

    let (status, hits) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products?filter%5Bsearch%5D%5Bcontains%5D=hel",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{hits}");
    let names: Vec<&str> = hits["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Hello Lamp"], "{hits}");
    let _ = draft;

    let (status, empty) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products?filter%5Bsearch%5D%5Bcontains%5D=",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["data"].as_array().unwrap().len(), 0, "{empty}");
}

#[tokio::test]
async fn category_listing_filters_products() {
    let shop = shop("cats@example.com", "Category Store").await;
    let (status, category) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/categories",
        &admin(&shop),
        Some(serde_json::to_vec(&serde_json::json!({ "name": "Bags" })).unwrap()),
    )
    .await;
    assert_eq!(status, 201, "{category}");
    let category_id = category["id"].as_str().unwrap();
    let permalink = category["permalink"].as_str().unwrap();

    let mut product = create_product(&shop, "Market Bag", Some("22.00")).await;
    let id = product["id"].as_str().unwrap().to_string();
    let (status, updated) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/products/{id}"),
        &admin(&shop),
        Some(
            serde_json::to_vec(&serde_json::json!({ "category_ids": [category_id] })).unwrap(),
        ),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    activate(&shop, &id).await;
    product = updated;

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/categories",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"][0]["permalink"], permalink);

    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/categories/{permalink}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["name"], "Bags");

    let (status, filtered) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?filter%5Bcategory_id%5D%5Bin%5D={category_id}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{filtered}");
    assert_eq!(filtered["data"][0]["name"], "Market Bag", "{filtered}");
    let _ = product;
}
