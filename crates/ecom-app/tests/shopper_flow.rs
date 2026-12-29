//! The storefront's shopping path over HTTP against the server's real assembly.

use std::net::SocketAddr;
use std::sync::Arc;

use ecom_identity::{SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, Kernel, Plugins};
use ecom_test_support::TestDb;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

async fn http(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> (u16, Value) {
    let bytes = body.map(|b| b.to_string()).unwrap_or_default();
    let mut request = format!(
        "{method} /api/v1{path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n",
        bytes.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if method != "GET" {
        request.push_str(&format!("idempotency-key: {}\r\n", Uuid::now_v7()));
    }
    request.push_str("\r\n");
    request.push_str(&bytes);
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    conn.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shopper_browses_buys_and_cancels_through_the_store_api() {
    let test_db = TestDb::new().await;
    let pool = test_db.db().clone();
    let home = std::env::temp_dir().join(format!("ecom-flow-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let config = ecom_app::Config::default();
    let secrets = ecom_app::secrets::resolve_secrets(&config, &home).unwrap();
    std::fs::remove_dir_all(&home).unwrap();

    let db = Db::new(pool);
    let plugins: Arc<Plugins> = ecom_test_support::fixture_plugins(&db).await;
    let kernel = Kernel::with_ports(db.clone(), plugins.clone(), ecom_app::commerce_ports(db.clone(), plugins));
    let api = ecom_api::AppState::new(db.clone(), secrets.keys.clone(), kernel).with_settings(secrets.settings.clone());
    let setup = consume_setup(
        &db,
        &secrets.keys,
        SetupInput {
            setup_token: issue_setup_token(&db, &secrets.keys).await.unwrap(),
            email: "flow@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Flow".into(),
            last_name: "Shop".into(),
            store_name: "Flow Shop".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();

    let app = ecom_app::router(&config, Some(api)).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let bearer = format!("Bearer {}", setup.access_token);
    let store_id = setup.store_id.to_string();
    let staff = [("authorization", bearer.as_str()), ("x-ecom-store-id", store_id.as_str())];
    for name in ["Linen Shirt", "Straw Hat"] {
        let (status, product) = http(
            addr,
            "POST",
            "/admin/products",
            &staff,
            Some(json!({"name": name, "stock": 10, "price": {"amount": "25.00", "currency": "USD"}})),
        )
        .await;
        assert_eq!(status, 201, "{product}");
        let id = product["id"].as_str().unwrap();
        let (status, out) = http(addr, "POST", &format!("/admin/products/{id}/activate"), &staff, Some(json!({}))).await;
        assert_eq!(status, 200, "{out}");
    }

    let key = ("x-ecom-api-key", setup.publishable_key.as_str());
    let (status, store) = http(addr, "GET", "/store/store", &[key], None).await;
    assert_eq!(status, 200, "{store}");
    assert_eq!(store["name"], "Flow Shop");
    let (status, listed) = http(addr, "GET", "/store/products", &[key], None).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"].as_array().unwrap().len(), 2);
    let (_, found) = http(addr, "GET", "/store/products?filter[search][contains]=linen", &[key], None).await;
    assert_eq!(found["data"].as_array().unwrap().len(), 1, "{found}");
    let slug = found["data"][0]["slug"].as_str().unwrap();
    let (status, shirt) = http(addr, "GET", &format!("/store/products/{slug}"), &[key], None).await;
    assert_eq!(status, 200, "{shirt}");
    let shirt = shirt["variants"][0]["id"].clone();
    let hat = listed["data"].as_array().unwrap().iter().find(|p| p["name"] == "Straw Hat").unwrap()["default_variant_id"].clone();

    let (status, cart) = http(addr, "POST", "/store/carts", &[key], Some(json!({}))).await;
    assert_eq!(status, 201, "{cart}");
    let token = cart["token"].as_str().unwrap().to_string();
    let base = format!("/store/carts/{}", cart["id"].as_str().unwrap());
    let guest = [key, ("x-ecom-cart-token", token.as_str())];
    let ok = |method: &'static str, path: String, body: Option<Value>| {
        let guest = guest.clone();
        async move {
            let (status, out) = http(addr, method, &path, &guest, body).await;
            assert!(status == 200 || status == 201, "{method} {path}: {status} {out}");
            out
        }
    };

    let cart = ok("POST", format!("{base}/items"), Some(json!({"variant_id": shirt, "quantity": 1}))).await;
    let shirt_line = cart["items"][0]["id"].as_str().unwrap().to_string();
    let cart = ok("POST", format!("{base}/items"), Some(json!({"variant_id": hat, "quantity": 1}))).await;
    let hat_line = cart["items"].as_array().unwrap().iter().find(|l| l["variant_id"] == hat).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cart = ok("PATCH", format!("{base}/items/{shirt_line}"), Some(json!({"quantity": 2}))).await;
    assert_eq!(cart["total"], "75.00");
    let cart = ok("DELETE", format!("{base}/items/{hat_line}"), None).await;
    assert_eq!(cart["total"], "50.00");

    let delivery = ok("GET", "/store/delivery_methods".into(), None).await;
    let cart = ok(
        "PATCH",
        base.clone(),
        Some(json!({
            "email": "shopper@example.com",
            "delivery_method_id": delivery["data"][0]["id"],
            "shipping_address": {
                "first_name": "Ada", "last_name": "Buyer", "address1": "1 Main", "address2": "Unit 4",
                "city": "Austin", "state_code": "TX", "postal_code": "78701", "country_code": "US"
            }
        })),
    )
    .await;
    assert_eq!(cart["requirements"], json!([{"code": "payment_required", "step": "payment"}]));
    let methods = ok("GET", format!("{base}/payment_methods"), None).await;
    let method = &methods["data"][0];
    assert_eq!(method["storefront_adapter"], "offline");
    ok("POST", format!("{base}/payments"), Some(json!({"payment_method_id": method["id"]}))).await;
    let cart = ok("GET", base.clone(), None).await;
    assert_eq!(cart["requirements"], json!([]));
    assert_eq!(cart["shipping_address"]["state_code"], "TX");

    let done = ok("POST", format!("{base}/complete"), Some(json!({"expected_total": cart["total"]}))).await;
    assert_eq!(done["kind"], "order");
    let id = done["order"]["id"].as_str().unwrap().to_string();
    let order = ok("GET", format!("/store/orders/{id}"), None).await;
    assert_eq!(order, done["order"]);
    assert_eq!(order["status"], "placed");
    assert_eq!(order["items"][0]["quantity"], 2);
    assert_eq!(order["payments"][0]["payment_method"]["name"], "Pay later");
    assert_eq!(order["payments"][0]["amount"], "50.00");
    assert_eq!(ok("GET", base.clone(), None).await["order_id"], id.as_str());

    let (status, payments) = http(addr, "GET", &format!("/admin/orders/{id}/payments"), &staff, None).await;
    assert_eq!(status, 200, "{payments}");
    let mut staff_view = payments["data"].clone();
    for key in ["can_capture", "can_void", "refundable_amount", "needs_review"] {
        assert!(staff_view[0].as_object_mut().unwrap().remove(key).is_some(), "{key}");
    }
    assert_eq!(staff_view, order["payments"]);

    let canceled = ok("POST", format!("/store/orders/{id}/cancel"), Some(json!({}))).await;
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(canceled["payments"][0]["status"], "void");
    server.abort();
}
