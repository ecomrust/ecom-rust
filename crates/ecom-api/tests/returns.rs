use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Shop {
    _db: TestDb,
    staff: String,
    publishable: String,
    store_id: String,
    app: axum::Router,
}

impl Shop {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let db = Db::new(test.db().clone());
        let keys = AuthKeys::generate().unwrap();
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: issue_setup_token(&db, &keys).await.unwrap(),
                email: "owner@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Return".into(),
                last_name: "Shop".into(),
                store_name: "Returns".into(),
                country_code: "US".into(),
            },
        )
        .await
        .unwrap();
        let plugins = ecom_test_support::fixture_plugins(&db).await;
        let files = std::env::temp_dir().join(format!("ecom-returns-{}", setup.store_id));
        let app = build_router(AppState::commerce_with_plugins(db, keys, files, plugins));
        Self {
            _db: test,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            store_id: setup.store_id.to_string(),
            app,
        }
    }

    async fn call(&self, method: &str, uri: &str, headers: &[(&str, String)], body: Option<Value>) -> (u16, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(format!("/api/v1{uri}"));
        for (name, value) in headers {
            builder = builder.header(*name, value);
        }
        let bytes = body.map(|v| serde_json::to_vec(&v).unwrap()).unwrap_or_default();
        if !bytes.is_empty() {
            builder = builder.header("content-type", "application/json");
        }
        let res = self.app.clone().oneshot(builder.body(axum::body::Body::from(bytes)).unwrap()).await.unwrap();
        let status = res.status().as_u16();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn admin(&self) -> Vec<(&str, String)> {
        vec![
            ("authorization", format!("Bearer {}", self.staff)),
            ("x-ecom-store-id", self.store_id.clone()),
        ]
    }

    fn store(&self) -> Vec<(&str, String)> {
        vec![("x-ecom-api-key", self.publishable.clone())]
    }
}

async fn live_variant(shop: &Shop) -> String {
    let (status, product) = shop
        .call(
            "POST",
            "/admin/products",
            &shop.admin(),
            Some(json!({"name": "Return Tee", "price": {"amount": "18.00", "currency": "USD"}, "stock": 5})),
        )
        .await;
    assert_eq!(status, 201, "{product}");
    shop.call(
        "POST",
        &format!("/admin/products/{}/activate", product["id"].as_str().unwrap()),
        &shop.admin(),
        Some(json!({})),
    )
    .await;
    product["default_variant_id"].as_str().unwrap().to_string()
}

async fn checkout(shop: &Shop, extra: &[(&str, String)]) -> (String, String, String) {
    let variant = live_variant(shop).await;
    let (status, cart) = shop.call("POST", "/store/carts", &shop.store(), Some(json!({}))).await;
    assert_eq!(status, 201, "{cart}");
    let cart_id = cart["id"].as_str().unwrap().to_string();
    let token = cart["token"].as_str().unwrap().to_string();
    let mut headers = shop.store();
    headers.push(("x-ecom-cart-token", token.clone()));
    headers.extend_from_slice(extra);
    shop.call(
        "POST",
        &format!("/store/carts/{cart_id}/items"),
        &headers,
        Some(json!({"variant_id": variant, "quantity": 1})),
    )
    .await;
    if extra.iter().any(|(k, _)| *k == "authorization") {
        shop.call(
            "POST",
            &format!("/store/carts/{cart_id}/associate"),
            &headers,
            Some(json!({})),
        )
        .await;
    }
    let methods = shop.call("GET", "/store/delivery_methods", &shop.store(), None).await.1;
    let method = methods["data"][0]["id"].as_str().unwrap().to_string();
    shop.call(
        "PATCH",
        &format!("/store/carts/{cart_id}"),
        &headers,
        Some(json!({
            "email": "buyer@example.com",
            "delivery_method_id": method,
            "shipping_address": {"first_name": "Ada", "last_name": "Buyer", "address1": "1 Main", "city": "Austin", "postal_code": "78701", "country_code": "US"}
        })),
    )
    .await;
    shop.call("POST", &format!("/store/carts/{cart_id}/payments"), &headers, Some(json!({}))).await;
    let (status, done) = shop
        .call("POST", &format!("/store/carts/{cart_id}/complete"), &headers, Some(json!({})))
        .await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    let listed = shop
        .call("GET", &format!("/admin/orders/{order}/fulfillments"), &shop.admin(), None)
        .await
        .1;
    let fulfillment = listed["data"]
        .as_array()
        .and_then(|rows| rows[0]["id"].as_str())
        .or_else(|| listed[0]["id"].as_str())
        .unwrap()
        .to_string();
    let (status, shipped) = shop
        .call(
            "POST",
            &format!("/admin/orders/{order}/fulfillments/{fulfillment}/fulfill"),
            &shop.admin(),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{shipped}");
    let item = shipped["items"][0]["id"].as_str().unwrap().to_string();
    (order, item, token)
}

#[tokio::test]
async fn customer_return_request() {
    let shop = Shop::new().await;
    let (status, session) = shop
        .call(
            "POST",
            "/store/auth/register",
            &shop.store(),
            Some(json!({"email": "ada@example.com", "password": "correct-horse"})),
        )
        .await;
    assert_eq!(status, 201, "{session}");
    let bearer = format!("Bearer {}", session["access_token"].as_str().unwrap());
    let (order, item, _) = checkout(&shop, &[("authorization", bearer.clone())]).await;
    let mut customer = shop.store();
    customer.push(("authorization", bearer));
    let (status, created) = shop
        .call(
            "POST",
            &format!("/store/orders/{order}/returns"),
            &customer,
            Some(json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]})),
        )
        .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["status"], "requested");
    let reasons = shop.call("GET", "/store/return_reasons", &shop.store(), None).await;
    assert_eq!(reasons.0, 200, "{}", reasons.1);
    assert!(!reasons.1["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn guest_cannot_create_store_return() {
    let shop = Shop::new().await;
    let (order, item, token) = checkout(&shop, &[]).await;
    let mut guest = shop.store();
    guest.push(("x-ecom-cart-token", token));
    let (status, out) = shop
        .call(
            "POST",
            &format!("/store/orders/{order}/returns"),
            &guest,
            Some(json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]})),
        )
        .await;
    assert_eq!(status, 401, "{out}");
}

#[tokio::test]
async fn store_return_list_omits_staff_memo() {
    let shop = Shop::new().await;
    let (status, session) = shop
        .call(
            "POST",
            "/store/auth/register",
            &shop.store(),
            Some(json!({"email": "memo@example.com", "password": "correct-horse"})),
        )
        .await;
    assert_eq!(status, 201, "{session}");
    let bearer = format!("Bearer {}", session["access_token"].as_str().unwrap());
    let (order, item, _) = checkout(&shop, &[("authorization", bearer.clone())]).await;
    let (status, created) = shop
        .call(
            "POST",
            &format!("/admin/orders/{order}/returns"),
            &shop.admin(),
            Some(json!({"items": [{"fulfillment_item_id": item, "quantity": 1}], "memo": "staff note"})),
        )
        .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["memo"], "staff note");
    let mut customer = shop.store();
    customer.push(("authorization", bearer));
    let listed = shop
        .call("GET", &format!("/store/orders/{order}/returns"), &customer, None)
        .await;
    assert_eq!(listed.0, 200, "{}", listed.1);
    assert!(listed.1["data"][0].get("memo").is_none(), "{}", listed.1);
}

#[tokio::test]
async fn return_create_refuses_unknown_location() {
    let shop = Shop::new().await;
    let (order, item, _) = checkout(&shop, &[]).await;
    let (status, out) = shop
        .call(
            "POST",
            &format!("/admin/orders/{order}/returns"),
            &shop.admin(),
            Some(json!({
                "items": [{"fulfillment_item_id": item, "quantity": 1}],
                "stock_location_id": "01900000-0000-7000-8000-000000000099"
            })),
        )
        .await;
    assert_eq!(status, 422, "{out}");
}

#[tokio::test]
async fn admin_return_create_rejects_invalid_json() {
    let shop = Shop::new().await;
    let (order, _, _) = checkout(&shop, &[]).await;
    let mut builder = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/v1/admin/orders/{order}/returns"))
        .header("content-type", "application/json");
    for (name, value) in shop.admin() {
        builder = builder.header(name, value);
    }
    let response = shop
        .app
        .clone()
        .oneshot(builder.body(axum::body::Body::from("{")).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let out: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["code"], "validation_error");
}
