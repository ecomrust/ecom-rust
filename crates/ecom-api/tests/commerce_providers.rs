use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::ports::dto::{PriceRequest, SearchRequest, StockQuery};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    db: TestDb,
    store_id: Uuid,
    token: String,
    publishable: String,
    app: axum::Router,
    ports: ecom_kernel::Ports,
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
            first_name: "Cart".into(),
            last_name: "Shop".into(),
            store_name: store.into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-providers-{}", setup.store_id));
    let plugins = ecom_test_support::fixture_plugins(&db).await;
    let state = AppState::commerce_with_plugins(db.clone(), keys, files, plugins);
    let ports = state.kernel.ports.clone();
    Shop {
        db: test_db,
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app: build_router(state),
        ports,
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

async fn live_variant(shop: &Shop, name: &str, price: &str, stock: i32) -> (Uuid, Uuid) {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(serde_json::json!({
            "name": name,
            "stock": stock,
            "price": { "amount": price, "currency": "USD" },
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let product = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let variant = Uuid::parse_str(created["default_variant_id"].as_str().unwrap()).unwrap();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product}/activate"),
        &admin(shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    (product, variant)
}

#[tokio::test]
async fn checkout_prices_through_host() {
    let shop = shop("prices-host@example.com", "Host Prices").await;
    let (_product, first) = live_variant(&shop, "Lamp", "12.50", 4).await;
    let (_product, second) = live_variant(&shop, "Shade", "8.00", 4).await;
    let tenant = TenantContext::new(shop.store_id, "test");
    let quotes = shop
        .ports
        .pricing
        .prices(
            &tenant,
            &PriceRequest {
                variant_ids: vec![first, second],
                currency: "USD".into(),
            },
        )
        .await
        .expect("batched prices");
    assert_eq!(quotes.len(), 2);
    assert_eq!(quotes[0].amount, "12.50");
    assert_eq!(quotes[1].amount, "8.00");

    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart_id = created["id"].as_str().unwrap();
    let token = created["token"].as_str().unwrap();
    let guest = [
        ("x-ecom-api-key", shop.publishable.clone()),
        ("x-ecom-cart-token", token.to_string()),
    ];
    for variant in [first, second] {
        let (status, cart) = call(
            shop.app.clone(),
            "POST",
            &format!("/api/v1/store/carts/{cart_id}/items"),
            &guest,
            Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
        )
        .await;
        assert_eq!(status, 200, "{cart}");
    }
    let (status, cart) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{cart}");
    assert_eq!(cart["item_total"], "20.50");
}

#[tokio::test]
async fn checkout_reserves_through_host() {
    let shop = shop("stock-host@example.com", "Host Stock").await;
    let (_product, variant) = live_variant(&shop, "Crate", "9.00", 2).await;
    let tenant = TenantContext::new(shop.store_id, "test");
    let answers = shop
        .ports
        .inventory
        .availability(
            &tenant,
            &[StockQuery {
                variant_id: variant,
                quantity: 1,
            }],
        )
        .await
        .expect("availability");
    assert_eq!(answers[0].available, 2);

    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart_id = created["id"].as_str().unwrap();
    let token = created["token"].as_str().unwrap();
    let guest = [
        ("x-ecom-api-key", shop.publishable.clone()),
        ("x-ecom-cart-token", token.to_string()),
    ];
    let (status, cart) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 2 })),
    )
    .await;
    assert_eq!(status, 200, "{cart}");
    let (status, refused) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "out_of_stock");
}

#[tokio::test]
async fn storefront_search_through_host() {
    let shop = shop("search-host@example.com", "Host Search").await;
    let (live, _) = live_variant(&shop, "Hello Lamp", "12.00", 3).await;
    let (status, draft) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Hello Draft",
            "stock": 3,
            "price": { "amount": "12.00", "currency": "USD" },
        })),
    )
    .await;
    assert_eq!(status, 201, "{draft}");

    let tenant = TenantContext::new(shop.store_id, "storefront");
    let page = shop
        .ports
        .search
        .search(
            &tenant,
            &SearchRequest {
                query: "hel".into(),
            },
        )
        .await
        .expect("search");
    assert!(page.product_ids.contains(&live), "{:?}", page.product_ids);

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
}

#[tokio::test]
async fn newline_search_returns_the_published_product() {
    let shop = shop("search-newline@example.com", "Newline Search").await;
    let (live, _) = live_variant(&shop, "Hello Lamp", "12.00", 3).await;
    let tenant = TenantContext::new(shop.store_id, "storefront");
    let request = SearchRequest {
        query: "Hello\nLamp".into(),
    };
    let database = shop
        .ports
        .search
        .database_search(&tenant, &request)
        .await
        .expect("database search");
    assert!(
        database.product_ids.contains(&live),
        "published product must still match: {:?}",
        database.product_ids
    );
    let page = shop
        .ports
        .search
        .search(&tenant, &request)
        .await
        .expect("plugin search");
    assert!(
        page.product_ids.contains(&live),
        "newline query returned no products: {:?}",
        page.product_ids
    );
}

#[tokio::test]
async fn disabled_store_pricing_does_not_return_plugin_prices() {
    let shop = shop("prices-disabled@example.com", "Disabled Prices").await;
    let (_product, variant) = live_variant(&shop, "Disable Lamp", "8.00", 2).await;
    let tenant = TenantContext::new(shop.store_id, "test");
    let before = shop
        .ports
        .pricing
        .prices(
            &tenant,
            &PriceRequest {
                variant_ids: vec![variant],
                currency: "USD".into(),
            },
        )
        .await
        .expect("enabled prices");
    assert_eq!(before[0].amount, "8.00");

    let host = ecom_plugin_host::Host::new(shop.db.db().clone()).expect("host");
    host.disable_for_store(&tenant, "ecom.pricing")
        .await
        .expect("disable pricing");
    let after = shop
        .ports
        .pricing
        .prices(
            &tenant,
            &PriceRequest {
                variant_ids: vec![variant],
                currency: "USD".into(),
            },
        )
        .await;
    assert!(
        after.as_ref().err().is_some()
            || after
                .as_ref()
                .ok()
                .is_some_and(|quotes| quotes.iter().all(|quote| quote.amount != "8.00")),
        "disabled store plugin still returned plugin prices: {after:?}"
    );
}
