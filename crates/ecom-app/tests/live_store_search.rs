use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct LiveShop {
    store_id: uuid::Uuid,
    token: String,
    publishable: String,
    addr: std::net::SocketAddr,
    _db: TestDb,
}

async fn live_shop() -> LiveShop {
    let test_db = TestDb::new().await;
    let pool = test_db.db().clone();
    let db = Db::new(pool.clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "live-search@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Live".into(),
            last_name: "Search".into(),
            store_name: "Live Search Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-live-search-{}", setup.store_id));
    std::fs::create_dir_all(&files).expect("files root");
    // edition 2024: set_var is unsafe
    unsafe {
        std::env::set_var("ECOM_FILES_ROOT", &files);
    }
    let host = ecom_plugin_host::Host::new(pool.clone()).expect("plugin host");
    let kernel = ecom_kernel::Kernel::with_ports(
        db.clone(),
        std::sync::Arc::new(host.plugins()),
        ecom_app::commerce_ports(db, std::sync::Arc::new(host.plugins())),
    );
    let state = AppState::new(kernel.db.clone(), keys, kernel);
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    LiveShop {
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        addr,
        _db: test_db,
    }
}

async fn http(
    shop: &LiveShop,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
) -> (u16, serde_json::Value) {
    let mut stream = TcpStream::connect(shop.addr).await.expect("connect");
    let payload = body.unwrap_or(&[]);
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        shop.addr,
        payload.len()
    );
    if body.is_some() {
        request.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write headers");
    if !payload.is_empty() {
        stream.write_all(payload).await.expect("write body");
    }
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let json = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn admin(shop: &LiveShop) -> Vec<(&'static str, String)> {
    vec![
        ("authorization", format!("Bearer {}", shop.token)),
        ("x-ecom-store-id", shop.store_id.to_string()),
    ]
}

fn store(shop: &LiveShop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

async fn create_product(shop: &LiveShop, name: &str, price: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({ "name": name, "stock": 3 });
    if let Some(price) = price {
        body["price"] = serde_json::json!({ "amount": price, "currency": "USD" });
    }
    let bytes = serde_json::to_vec(&body).unwrap();
    let (status, created) = http(
        shop,
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(&bytes),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    created
}

async fn activate(shop: &LiveShop, id: &str) {
    let (status, activated) = http(
        shop,
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &admin(shop),
        Some(b"{}"),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
}

#[tokio::test]
async fn live_commerce_ports_search_returns_published_priced_matches() {
    let shop = live_shop().await;
    let live = create_product(&shop, "Hello Lamp", Some("12.00")).await;
    let draft = create_product(&shop, "Hello Draft", Some("12.00")).await;
    let bare = create_product(&shop, "Hello Unpriced", None).await;
    activate(&shop, live["id"].as_str().unwrap()).await;
    activate(&shop, bare["id"].as_str().unwrap()).await;
    let _ = draft;

    let (status, hits) = http(
        &shop,
        "GET",
        "/api/v1/store/products?filter%5Bsearch%5D%5Bcontains%5D=hel",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{hits}");
    let names: Vec<&str> = hits["data"]
        .as_array()
        .unwrap_or_else(|| panic!("search body {hits}"))
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Hello Lamp"], "{hits}");
    assert_eq!(hits["data"][0]["in_stock"], true, "{hits}");
}
