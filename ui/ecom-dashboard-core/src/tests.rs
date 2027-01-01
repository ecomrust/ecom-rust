use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use futures_executor::block_on;
use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use futures_util::future::join;
use serde_json::{Value, json};

use crate::*;

#[derive(Default)]
struct Fake {
    replies: RefCell<HashMap<String, VecDeque<Result<Response, ClientError>>>>,
    calls: RefCell<Vec<Request>>,
    sleeps: RefCell<Vec<std::time::Duration>>,
}

impl Transport for Fake {
    fn sleep(&self, duration: std::time::Duration) -> LocalBoxFuture<'static, ()> {
        self.sleeps.borrow_mut().push(duration);
        async {}.boxed_local()
    }

    fn send(&self, request: Request) -> LocalBoxFuture<'static, Result<Response, ClientError>> {
        let key = format!(
            "{} {}",
            request.method,
            request.url.strip_prefix(API_BASE).unwrap()
        );
        self.calls.borrow_mut().push(request);
        let reply = self
            .replies
            .borrow_mut()
            .get_mut(&key)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("unexpected {key}"));
        async move {
            yield_now().await;
            reply
        }
        .boxed_local()
    }
}

async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            std::task::Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await
}

impl Fake {
    fn reply(&self, key: &str, status: u16, body: Value) {
        let body = if status == 204 {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        };
        self.push(key, Ok(Response { status, body }));
    }

    fn error(&self, key: &str, status: u16, code: &str) {
        self.reply(
            key,
            status,
            json!({ "error": { "code": code, "message": "nope" } }),
        );
    }

    fn push(&self, key: &str, reply: Result<Response, ClientError>) {
        self.replies
            .borrow_mut()
            .entry(key.into())
            .or_default()
            .push_back(reply);
    }

    fn calls(&self, path: &str) -> Vec<Request> {
        let url = format!("{API_BASE}{path}");
        self.calls
            .borrow()
            .iter()
            .filter(|call| call.url == url)
            .cloned()
            .collect()
    }
}

fn user() -> Value {
    json!({ "id": "u1", "email": "a@example.com", "first_name": "A", "last_name": "B" })
}

fn auth(token: &str) -> Value {
    json!({ "access_token": token, "expires_in": 900, "user": user(), "stores": [{ "id": "s1", "name": "Shop" }] })
}

fn client() -> (std::rc::Rc<Fake>, AdminClient) {
    let fake = std::rc::Rc::new(Fake::default());
    let client = AdminClient::new(fake.clone());
    (fake, client)
}

fn signed_in() -> (std::rc::Rc<Fake>, AdminClient) {
    let (fake, client) = client();
    fake.reply("GET /auth/setup", 200, json!({ "setup_required": false }));
    fake.reply("POST /auth/refresh", 200, auth("t1"));
    block_on(client.restore());
    (fake, client)
}

#[test]
fn restore_runs_once_and_sends_the_cookie() {
    let (fake, client) = signed_in();
    block_on(client.restore());
    assert!(matches!(client.state(), SessionState::SignedIn(_)));
    let refresh = fake.calls("/auth/refresh");
    assert_eq!(refresh.len(), 1);
    assert!(refresh[0].include_credentials && refresh[0].body.is_none());
}

#[test]
fn restore_handles_401_and_network_failure() {
    let (fake, client) = client();
    fake.reply("GET /auth/setup", 200, json!({ "setup_required": false }));
    fake.push(
        "POST /auth/refresh",
        Err(ClientError::Network("down".into())),
    );
    block_on(client.restore());
    assert_eq!(client.state(), SessionState::Retry);

    fake.reply("GET /auth/setup", 200, json!({ "setup_required": false }));
    fake.error("POST /auth/refresh", 401, "invalid_refresh_token");
    block_on(client.restore());
    assert_eq!(client.state(), SessionState::SignedOut);
}

#[test]
fn concurrent_401s_share_one_refresh_and_retry_once() {
    let (fake, client) = signed_in();
    fake.error("POST /products", 401, "token_expired");
    fake.error("GET /orders", 401, "token_expired");
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    fake.error("POST /products", 401, "token_expired");
    fake.reply("GET /orders", 200, json!({ "data": [] }));

    let store = client.store("s1");
    let (created, listed) = block_on(join(
        store.request::<Value>("POST", "/products", Some(json!({ "name": "x" }))),
        store.get::<Value>("/orders"),
    ));
    assert_eq!(created.unwrap_err().code(), "token_expired");
    assert!(listed.is_ok());
    assert_eq!(fake.calls("/auth/refresh").len(), 2);

    let posts = fake.calls("/products");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].header("Authorization"), Some("Bearer t1"));
    assert_eq!(posts[1].header("Authorization"), Some("Bearer t2"));
    assert_eq!(posts[1].header("X-Ecom-Store-Id"), Some("s1"));
    let key = posts[0].header("Idempotency-Key").unwrap();
    assert_eq!(posts[1].header("Idempotency-Key"), Some(key));
    assert!(!posts[1].include_credentials);
    assert!(fake.calls("/orders")[0].header("Idempotency-Key").is_none());
    assert!(
        fake.calls("/auth/refresh")[0]
            .header("Idempotency-Key")
            .is_none()
    );
}

#[test]
fn keyed_request_reuses_key() {
    let (fake, client) = signed_in();
    let store = client.store("s1");
    let path = "/orders/o1/refunds";
    let call = "POST /orders/o1/refunds";
    let body = || Some(json!({ "payment_id": "p1", "amount": "500" }));
    fake.push(call, Err(ClientError::Network("down".into())));
    for _ in 0..3 {
        fake.reply(call, 201, json!({ "id": "r1" }));
    }

    let key = new_idempotency_key();
    assert_ne!(key, new_idempotency_key());
    let lost = block_on(store.request_with_key::<Value>("POST", path, body(), &key));
    assert_eq!(lost.unwrap_err().code(), "network_error");
    block_on(store.request_with_key::<Value>("POST", path, body(), &key)).unwrap();
    for _ in 0..2 {
        block_on(store.request::<Value>("POST", path, body())).unwrap();
    }

    let posts = fake.calls(path);
    assert_eq!(posts.len(), 4);
    assert_eq!(posts[0].header("Idempotency-Key"), Some(key.as_str()));
    assert_eq!(posts[1].header("Idempotency-Key"), Some(key.as_str()));
    assert_eq!(posts[0].body, posts[1].body);
    let fresh = posts[2].header("Idempotency-Key").unwrap();
    assert_ne!(fresh, key);
    assert_ne!(posts[3].header("Idempotency-Key").unwrap(), fresh);

    let long = "k".repeat(256);
    for bad in ["", "two words", "clé", long.as_str()] {
        let err = block_on(store.request_with_key::<Value>("POST", path, body(), bad)).unwrap_err();
        assert_eq!(err.code(), "invalid_idempotency_key");
    }
    assert_eq!(fake.calls(path).len(), 4);
}

#[test]
fn keyed_request_survives_refresh() {
    let (fake, client) = signed_in();
    fake.error("POST /orders/o1/refunds", 401, "invalid_token");
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    fake.reply("POST /orders/o1/refunds", 201, json!({ "id": "r1" }));

    let store = client.store("s1");
    block_on(store.request_with_key::<Value>(
        "POST",
        "/orders/o1/refunds",
        Some(json!({ "payment_id": "p1", "amount": "500" })),
        "held-refund-key",
    ))
    .unwrap();

    let posts = fake.calls("/orders/o1/refunds");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].header("Authorization"), Some("Bearer t2"));
    for post in &posts {
        assert_eq!(post.header("Idempotency-Key"), Some("held-refund-key"));
    }
    assert!(
        fake.calls("/auth/refresh")[1]
            .header("Idempotency-Key")
            .is_none()
    );
}

#[test]
fn uploads_and_me_use_the_contract_headers() {
    let (fake, client) = signed_in();
    fake.reply("POST /files", 201, json!({ "id": "f1" }));
    fake.reply(
        "GET /me",
        200,
        json!({ "user": user(), "stores": [], "current": null, "permissions": [] }),
    );
    fake.reply(
        "GET /me",
        200,
        json!({ "user": user(), "stores": [], "current": { "id": "s1", "name": "Shop" }, "permissions": ["read_orders"] }),
    );
    block_on(
        client
            .store("s1")
            .upload::<Value>("a.png", "image/png", b"x"),
    )
    .unwrap();
    let upload = &fake.calls("/files")[0];
    assert!(upload.header("Idempotency-Key").is_none());
    assert!(
        upload
            .header("Content-Type")
            .unwrap()
            .starts_with("multipart/form-data")
    );

    block_on(client.me()).unwrap();
    assert_eq!(
        block_on(client.store("s1").me()).unwrap().permissions,
        ["read_orders"]
    );
    let calls = fake.calls("/me");
    assert_eq!(calls[0].header("X-Ecom-Store-Id"), None);
    assert_eq!(calls[1].header("X-Ecom-Store-Id"), Some("s1"));
    assert!(!calls[0].include_credentials);
}

#[test]
fn private_upload_query() {
    let (fake, client) = signed_in();
    let store = client.store("s1");
    fake.reply("POST /files", 201, json!({ "id": "f1" }));
    fake.reply("POST /files", 201, json!({ "id": "f2" }));
    fake.reply("POST /files?visibility=private", 201, json!({ "id": "f3" }));
    fake.reply("POST /imports/upload", 201, json!({ "file_id": "f4" }));
    fake.reply("POST /imports/upload", 201, json!({ "file_id": "f5" }));
    fake.reply("POST /imports/upload", 201, json!({ "file_id": "f4" }));
    fake.reply("POST /imports/upload", 201, json!({ "file_id": "f4" }));

    block_on(store.upload::<Value>("a.png", "image/png", b"x")).unwrap();
    block_on(store.upload_with_visibility::<Value>(Visibility::Public, "a.png", "image/png", b"x"))
        .unwrap();
    assert_eq!(fake.calls("/files").len(), 2);

    let private = block_on(store.upload_with_visibility::<Value>(
        Visibility::Private,
        "a.pdf",
        "application/pdf",
        b"pdf",
    ))
    .unwrap();
    assert_eq!(private["id"], "f3");
    let sent = &fake.calls("/files?visibility=private")[0];
    assert!(sent.header("Idempotency-Key").is_none());
    assert_eq!(sent.header("X-Ecom-Store-Id"), Some("s1"));

    block_on(store.upload_to::<Value>("/imports/upload", "a.csv", "text/csv", b"sku")).unwrap();
    block_on(store.upload_to::<Value>("/imports/upload", "b.csv", "text/csv", b"sku")).unwrap();
    let csv = fake.calls("/imports/upload");
    assert!(csv[0].header("Idempotency-Key").is_some());
    assert_ne!(
        csv[0].header("Idempotency-Key"),
        csv[1].header("Idempotency-Key")
    );
    let body = String::from_utf8(csv[0].body.clone().unwrap()).unwrap();
    assert!(body.contains("name=\"file\"; filename=\"a.csv\""));
    assert!(body.contains("Content-Type: text/csv\r\n\r\nsku"));

    block_on(store.upload_to_with_key::<Value>(
        "/imports/upload",
        "a.csv",
        "text/csv",
        b"sku",
        "held-upload-key",
    ))
    .unwrap();
    block_on(store.upload_to_with_key::<Value>(
        "/imports/upload",
        "a.csv",
        "text/csv",
        b"sku",
        "held-upload-key",
    ))
    .unwrap();
    let held = fake.calls("/imports/upload");
    assert_eq!(held[2].header("Idempotency-Key"), Some("held-upload-key"));
    assert_eq!(held[3].header("Idempotency-Key"), Some("held-upload-key"));
    assert_eq!(held[2].body, held[3].body);
    let long = "k".repeat(256);
    for bad in ["", "two words", "clé", long.as_str()] {
        let err = block_on(store.upload_to_with_key::<Value>(
            "/imports/upload",
            "a.csv",
            "text/csv",
            b"sku",
            bad,
        ))
        .unwrap_err();
        assert_eq!(err.code(), "invalid_idempotency_key");
    }
    assert_eq!(fake.calls("/imports/upload").len(), 4);

    for bad in ["imports/upload", "/auth/login"] {
        let err = block_on(store.upload_to::<Value>(bad, "a.csv", "text/csv", b"x")).unwrap_err();
        assert_eq!(err.code(), "decode_error");
    }
}

#[test]
fn download_reads_json_url() {
    let (fake, client) = signed_in();
    let store = client.store("s1");
    let path = "/exports/e1";
    let key = "GET /exports/e1";
    fake.error(key, 401, "token_expired");
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    fake.reply(
        key,
        200,
        json!({ "url": "/files/private/tok", "expires_at": "2026-12-29T10:05:00Z" }),
    );
    assert_eq!(
        block_on(store.download(path)).unwrap(),
        Download {
            url: "/files/private/tok".into(),
            expires_at: "2026-12-29T10:05:00Z".into(),
        }
    );
    assert_eq!(
        fake.calls(path)[1].header("Authorization"),
        Some("Bearer t2")
    );
    assert!(fake.calls("/files/private/tok").is_empty());

    fake.push(
        key,
        Ok(Response {
            status: 200,
            body: b"sku,name\nA1,Mug\n".to_vec(),
        }),
    );
    assert_eq!(
        block_on(store.download(path)).unwrap_err().code(),
        "decode_error"
    );
    for url in ["javascript:alert(1)", "//evil.test/x", "/\\evil.test", ""] {
        fake.reply(key, 200, json!({ "url": url, "expires_at": "t" }));
        assert_eq!(
            block_on(store.download(path)).unwrap_err().code(),
            "decode_error",
            "{url}"
        );
    }
}

#[test]
fn logout_clears_the_token_even_when_the_server_fails() {
    let (fake, client) = signed_in();
    fake.error("POST /auth/logout", 500, "internal_error");
    block_on(client.logout());
    assert_eq!(client.state(), SessionState::SignedOut);
    assert!(fake.calls("/auth/logout")[0].include_credentials);
    let err = block_on(client.store("s1").get::<Value>("/orders")).unwrap_err();
    assert_eq!(err.status(), Some(401));
    assert!(fake.calls("/orders").is_empty());
}

#[test]
fn logout_wins_over_an_in_flight_refresh() {
    let (fake, client) = signed_in();
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    fake.reply("POST /auth/logout", 204, Value::Null);
    let (refreshed, ()) = block_on(join(client.refresh(), async {
        client.logout().await;
    }));
    assert!(refreshed.is_err());
    assert!(!client.is_signed_in());
}

#[test]
fn login_and_setup_send_the_contract_bodies() {
    let (fake, client) = client();
    fake.reply("GET /auth/setup", 200, json!({ "setup_required": true }));
    fake.error("POST /auth/refresh", 401, "invalid_refresh_token");
    fake.error("POST /auth/login", 401, "invalid_credentials");
    fake.reply(
        "GET /auth/setup/countries",
        200,
        json!({ "data": [{ "code": "US", "name": "United States", "currency": "USD", "locale": "en" }] }),
    );
    fake.reply("POST /auth/setup", 200, auth("t1"));
    block_on(client.restore());
    assert!(client.setup_required());
    let err = block_on(client.login("a@example.com", "pw")).unwrap_err();
    assert_eq!(err.to_string(), "nope");
    let sent: Value =
        serde_json::from_slice(fake.calls("/auth/login")[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(sent, json!({ "email": "a@example.com", "password": "pw" }));
    assert_eq!(
        block_on(client.setup_countries()).unwrap()[0].currency,
        "USD"
    );
    block_on(client.setup(&SetupRequest::default())).unwrap();
    assert!(!client.setup_required() && client.is_signed_in());
    let setup = fake
        .calls("/auth/setup")
        .into_iter()
        .find_map(|call| call.body)
        .unwrap();
    let body: HashMap<String, String> = serde_json::from_slice(&setup).unwrap();
    assert_eq!(body.len(), 7);
}

#[test]
fn next_must_stay_inside_admin() {
    assert_eq!(
        safe_next("/admin/s1/orders?x=1").as_deref(),
        Some("/admin/s1/orders?x=1")
    );
    for bad in [
        "https://evil.test/admin/",
        "//evil.test/admin",
        "/administrator",
        "/admin/../api",
        "/admin/%2E%2e/api",
        "/admin\\evil",
        "/admin/login",
        "",
    ] {
        assert_eq!(safe_next(bad), None, "{bad}");
    }
    assert_eq!(
        guard("/admin/s1/orders", "page=2", false, false).unwrap(),
        "/admin/login?next=/admin/s1/orders%3Fpage%3D2"
    );
    assert_eq!(
        guard("/admin/login", "next=/admin/s1/orders", true, false).unwrap(),
        "/admin/s1/orders"
    );
    assert_eq!(
        guard("/admin/login", "next=https%3A%2F%2Fevil.test", true, false).unwrap(),
        "/admin/"
    );
}

#[test]
fn setup_is_only_reachable_while_required() {
    assert_eq!(guard("/admin/setup", "token=x", false, true), None);
    assert_eq!(guard("/admin/setup", "", false, false).unwrap(), "/admin/");
    assert_eq!(guard("/admin/", "", false, false).unwrap(), "/admin/login");
}

#[test]
fn nav_follows_permission_keys() {
    let perms = |keys: &[&str]| Permissions::new(keys.iter().map(|key| key.to_string()));
    assert!(navigation(&perms(&[])).is_empty());

    let all = navigation(&perms(&["read_products", "read_categories", "read_orders"]));
    assert_eq!(
        all.iter().map(|e| e.key).collect::<Vec<_>>(),
        ["products", "orders"]
    );
    assert_eq!(all[0].children.len(), 4);

    let categories = navigation(&perms(&["read_categories"]));
    assert_eq!(categories[0].path, "products/categories");
    assert_eq!(navigation(&perms(&["read_orders"]))[0].key, "orders");
}

#[test]
fn routes_match_the_shell() {
    let route = |path| match match_path(path) {
        Matched::Page { route, id, .. } => Some((route, id)),
        _ => None,
    };
    assert_eq!(
        route("/admin/s1/products/categories"),
        Some((Route::Categories, None))
    );
    assert_eq!(
        route("/admin/s1/products/options"),
        Some((Route::Options, None))
    );
    assert_eq!(
        route("/admin/s1/products/new"),
        Some((Route::NewProduct, None))
    );
    assert_eq!(
        route("/admin/s1/orders/o1"),
        Some((Route::Order, Some("o1".into())))
    );
    assert_eq!(match_path("/admin/s1/settings/unknown"), Matched::NotFound);
    for key in [
        "nav.products",
        "nav.catalogs",
        "nav.price_lists",
        "nav.categories",
        "nav.options",
        "nav.orders",
        "nav.customer_groups",
        "nav.companies",
    ] {
        assert_ne!(text(key), key);
    }
    let store = |id: &str| Store {
        id: id.into(),
        name: id.into(),
    };
    assert_eq!(shell::preferred_store(&[store("a")], None).unwrap(), "a");
    assert_eq!(
        shell::preferred_store(&[store("a"), store("b")], Some("c".into())),
        None
    );
}

fn perms(keys: &[&str]) -> Permissions {
    Permissions::new(keys.iter().map(|key| key.to_string()))
}

#[test]
fn commerce_routes_match() {
    use Route::*;
    let cases = [
        ("inventory", Inventory, None, "read_stock"),
        ("transfers", Transfers, None, "read_stock"),
        ("transfers/t1", Transfer, Some("t1"), "read_stock"),
        ("customers", Customers, None, "read_customers"),
        ("customers/c1", Customer, Some("c1"), "read_customers"),
        ("customers/groups", CustomerGroups, None, "read_customers"),
        ("customers/groups/g1", CustomerGroup, Some("g1"), "read_customers"),
        ("companies", Companies, None, "read_customers"),
        ("companies/co1", Company, Some("co1"), "read_customers"),
        ("products/catalogs", Catalogs, None, "read_products"),
        ("products/catalogs/cat1", Catalog, Some("cat1"), "read_products"),
        ("products/price-lists", PriceLists, None, "read_products"),
        ("products/price_lists", PriceLists, None, "read_products"),
        ("products/price-lists/pl1", PriceList, Some("pl1"), "read_products"),
        ("loyalty/gift-cards", GiftCards, None, "read_gift_cards"),
        (
            "loyalty/store-credits",
            StoreCredits,
            None,
            "read_store_credits",
        ),
        ("promotions", Promotions, None, "read_promotions"),
        ("promotions/p1", Promotion, Some("p1"), "read_promotions"),
        ("settings", Settings, None, "read_settings"),
        ("settings/store", StoreSettings, None, "read_settings"),
        ("settings/payments", PaymentMethods, None, "read_settings"),
        ("settings/taxes", Taxes, None, "read_settings"),
        ("settings/delivery", Delivery, None, "read_settings"),
        (
            "settings/delivery/methods/m1",
            DeliveryMethod,
            Some("m1"),
            "read_delivery_methods",
        ),
        (
            "settings/stock-locations",
            StockLocations,
            None,
            "read_stock",
        ),
        ("settings/webhooks", Webhooks, None, "read_webhooks"),
        ("settings/webhooks/w1", Webhook, Some("w1"), "read_webhooks"),
        ("settings/imports", Imports, None, "write_products"),
    ];
    for (path, route, id, key) in cases {
        assert_eq!(
            match_path(&store_href("s1", path)),
            Matched::Page {
                route,
                store: Some("s1".into()),
                id: id.map(Into::into),
            },
            "{path}"
        );
        assert_eq!(route.permission(), Some(key), "{path}");
        assert!(route.allowed(&perms(&[key])), "{path}");
        assert!(!route.allowed(&perms(&["read_orders"])), "{path}");
    }
    assert!(Delivery.allowed(&perms(&["read_delivery_methods"])));
    assert!(!DeliveryMethod.allowed(&perms(&["read_settings"])));
    assert!(Imports.allowed(&perms(&["write_customers"])));
    assert!(!Imports.allowed(&perms(&["read_products", "read_customers"])));
    assert!(Settings.allowed(&perms(&["read_webhooks"])));
    assert_eq!(match_path("/admin/s1/loyalty"), Matched::NotFound);
    assert_eq!(
        match_path("/admin/s1/products/catalogs"),
        Matched::Page {
            route: Catalogs,
            store: Some("s1".into()),
            id: None,
        }
    );
    assert_ne!(
        match_path("/admin/s1/products/catalogs"),
        Matched::Page {
            route: Product,
            store: Some("s1".into()),
            id: Some("catalogs".into()),
        }
    );
}

#[test]
fn commerce_nav_order() {
    let all = perms(&[
        "write_products",
        "read_categories",
        "read_orders",
        "read_stock",
        "read_customers",
        "read_gift_cards",
        "read_store_credits",
        "read_promotions",
        "read_settings",
    ]);
    let nav = navigation(&all);
    let keys = |entries: &[NavEntry]| entries.iter().map(|e| e.key).collect::<Vec<_>>();
    assert_eq!(
        keys(&nav),
        [
            "products",
            "orders",
            "inventory",
            "customers",
            "companies",
            "loyalty",
            "promotions",
            "settings"
        ]
    );
    assert_eq!(
        keys(&nav[0].children),
        ["catalogs", "price_lists", "categories", "options"]
    );
    assert_eq!(keys(&nav[2].children), ["transfers"]);
    assert_eq!(keys(&nav[3].children), ["customer_groups"]);
    assert_eq!(nav[5].path, "loyalty/gift-cards");
    assert_eq!(keys(&nav[5].children), ["gift_cards", "store_credits"]);
    assert!(nav[7].children.is_empty());
    for entry in nav
        .iter()
        .flat_map(|e| std::iter::once(e).chain(&e.children))
    {
        let label = format!("nav.{}", entry.key);
        assert_ne!(text(&label), label);
        assert!(matches!(
            match_path(&store_href("s1", entry.path)),
            Matched::Page { .. }
        ));
    }

    assert_eq!(keys(&navigation(&perms(&["read_orders"]))), ["orders"]);
    let credit = navigation(&perms(&["read_store_credits"]));
    assert_eq!(keys(&credit), ["loyalty"]);
    assert_eq!(credit[0].path, "loyalty/store-credits");
    assert_eq!(keys(&navigation(&perms(&["read_webhooks"]))), ["settings"]);
}

#[test]
fn parented_plugin_entry_stays_under_core_nav() {
    let all = perms(&[
        "write_products",
        "read_categories",
        "read_orders",
        "read_stock",
        "read_customers",
        "read_gift_cards",
        "read_store_credits",
        "read_promotions",
        "read_settings",
    ]);
    let core = navigation(&all);
    let nav = with_plugin_nav(
        &core,
        &[PluginNavChild {
            parent: "products".into(),
            label: "Desk".into(),
            path: "x/acme.desk/desk.nav".into(),
        }],
    );
    let products = nav
        .iter()
        .find(|entry| entry.key == "products")
        .expect("products");
    assert!(
        products
            .children
            .iter()
            .any(|child| child.label.as_deref() == Some("Desk")
                && child.path == "x/acme.desk/desk.nav"),
        "{products:?}"
    );
    assert!(
        products
            .children
            .iter()
            .any(|child| child.key == "categories"),
        "{products:?}"
    );
    assert_eq!(
        nav.iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        core.iter().map(|entry| entry.key).collect::<Vec<_>>()
    );
}

fn drawn_plugin_nav(parent: &str) -> (Vec<crate::shell::ShellNavRow>, Vec<(String, String)>) {
    let all = perms(&[
        "write_products",
        "read_categories",
        "read_orders",
        "read_stock",
        "read_customers",
        "read_gift_cards",
        "read_store_credits",
        "read_promotions",
        "read_settings",
    ]);
    let nav = with_plugin_nav(
        &navigation(&all),
        &[PluginNavChild {
            parent: parent.into(),
            label: "Desk".into(),
            path: "x/acme.desk/desk.nav".into(),
        }],
    );
    (
        crate::shell::shell_nav_rows(&nav, "s1"),
        crate::shell::drawn_nav_links(&nav, "s1"),
    )
}

fn find_nav_row<'a>(
    rows: &'a [crate::shell::ShellNavRow],
    label: &str,
) -> Option<&'a crate::shell::ShellNavRow> {
    for row in rows {
        if row.label == label {
            return Some(row);
        }
        if let Some(found) = find_nav_row(&row.children, label) {
            return Some(found);
        }
    }
    None
}

#[test]
fn nested_parent_plugin_row_is_drawn_under_categories() {
    let (rows, drawn) = drawn_plugin_nav("categories");
    let categories = find_nav_row(&rows, "Categories").expect("categories");
    assert!(
        categories
            .children
            .iter()
            .any(|child| child.label == "Desk" && child.href == "/admin/s1/x/acme.desk/desk.nav"),
        "{categories:?}"
    );
    assert!(
        drawn
            .iter()
            .any(|(label, href)| label == "Desk" && href == "/admin/s1/x/acme.desk/desk.nav"),
        "{drawn:?}"
    );
}

#[test]
fn shell_draws_the_runtime_plugin_label_and_path() {
    let (_, drawn) = drawn_plugin_nav("products");
    assert!(
        drawn
            .iter()
            .any(|(label, href)| label == "Desk" && href == "/admin/s1/x/acme.desk/desk.nav"),
        "{drawn:?}"
    );
    assert!(
        drawn
            .iter()
            .all(|(label, _)| label != "nav.x/acme.desk/desk.nav"),
        "{drawn:?}"
    );
}

#[test]
fn nav_hides_unregistered_pages() {
    let all = perms(&[
        "write_products",
        "read_orders",
        "read_stock",
        "read_gift_cards",
        "read_store_credits",
        "read_settings",
    ]);
    let built = [
        Route::Products,
        Route::Options,
        Route::Orders,
        Route::Transfers,
        Route::StoreCredits,
        Route::Settings,
        Route::Webhooks,
    ];
    let nav = registered_navigation(&all, |route| built.contains(&route));
    let paths: Vec<_> = nav.iter().map(|e| e.path).collect();
    assert_eq!(
        paths,
        ["products", "orders", "transfers", "loyalty/store-credits"]
    );
    let nav = registered_navigation(&all, |route| {
        built.contains(&route) || route == Route::Taxes
    });
    assert_eq!(nav.last().unwrap().path, "settings");
}

#[test]
fn revoked_only_store_does_not_bounce_back_to_the_picker() {
    let (fake, client) = signed_in();
    fake.error("GET /me", 403, "access_denied");
    let SessionState::SignedIn(info) = client.state() else {
        panic!()
    };
    let store = shell::preferred_store(&info.stores, None).unwrap();
    let err = block_on(client.store(store).me()).unwrap_err();
    assert_eq!(shell::leave_store_on(&err, info.stores.len()), None);
    assert_eq!(shell::leave_store_on(&err, 2).as_deref(), Some("/admin/"));
    assert_eq!(
        shell::leave_store_on(&ClientError::Network("down".into()), 2),
        None
    );
}

#[test]
fn automatic_redirects_settle() {
    let paths = [
        "/admin/setup",
        "/admin/login",
        "/admin/",
        "/admin/s1",
        "/admin/s1/orders",
        "/admin/s1/x",
    ];
    for path in paths {
        for search in [
            "",
            "next=/admin/setup",
            "next=/admin/login",
            "next=/admin/s1/orders",
        ] {
            for (signed_in, setup) in [(false, false), (false, true), (true, false), (true, true)] {
                let (mut path, mut search) = (path.to_owned(), search.to_owned());
                let mut hops = 0;
                while let Some(next) = guard(&path, &search, signed_in, setup) {
                    hops += 1;
                    assert!(hops < 3, "redirect loop at {next}");
                    let (p, q) = next.split_once('?').unwrap_or((&next, ""));
                    (path, search) = (p.to_owned(), q.to_owned());
                }
            }
        }
    }
    for entry in navigation(&Permissions::new([
        "read_products".into(),
        "read_orders".into(),
    ])) {
        assert!(matches!(
            match_path(&store_href("s1", entry.path)),
            Matched::Page { .. }
        ));
    }
}

#[test]
fn refresh_waits_before_retrying_a_conflict() {
    let (fake, client) = signed_in();
    fake.error("POST /auth/refresh", 409, "refresh_in_progress");
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    block_on(client.refresh()).unwrap();
    assert_eq!(
        *fake.sleeps.borrow(),
        [std::time::Duration::from_millis(500)]
    );
    assert_eq!(fake.calls("/auth/refresh").len(), 3);

    fake.error("POST /auth/refresh", 409, "refresh_in_progress");
    fake.error("POST /auth/refresh", 409, "refresh_in_progress");
    assert!(block_on(client.refresh()).is_err());
    assert!(client.is_signed_in());
}

#[test]
fn login_redirect_keeps_encoded_query_values() {
    let login = guard("/admin/s1/orders", "q=a%26b%20c%2Bd&x=50%25", false, false).unwrap();
    let search = login.split_once('?').unwrap().1;
    assert_eq!(
        guard("/admin/login", search, true, false).unwrap(),
        "/admin/s1/orders?q=a%26b%20c%2Bd&x=50%25"
    );
    assert_eq!(
        guard("/admin/login", "next=%2F%2Fevil.test", true, false).unwrap(),
        "/admin/"
    );
}

#[test]
fn signing_in_again_waits_for_a_pending_logout() {
    let (fake, client) = signed_in();
    fake.reply("POST /auth/refresh", 200, auth("t2"));
    fake.reply("POST /auth/logout", 204, Value::Null);
    fake.reply("POST /auth/login", 200, auth("t3"));
    fake.reply("POST /auth/setup", 200, auth("t4"));
    let stale = client.refresh();
    let (_, login) = block_on(join(stale, async {
        let mut poll = Box::pin(client.logout());
        assert!((&mut poll).now_or_never().is_none());
        drop(poll);
        client.login("a@example.com", "pw").await
    }));
    login.unwrap();
    assert!(client.is_signed_in());
    let order: Vec<_> = fake
        .calls
        .borrow()
        .iter()
        .map(|c| c.url[API_BASE.len()..].to_owned())
        .collect();
    assert_eq!(order[2..], ["/auth/refresh", "/auth/logout", "/auth/login"]);

    fake.reply("POST /auth/logout", 204, Value::Null);
    drop(client.logout());
    block_on(client.setup(&SetupRequest::default())).unwrap();
    let calls = fake.calls.borrow();
    assert!(calls[calls.len() - 2].url.ends_with("/auth/logout"));
    assert!(calls[calls.len() - 1].url.ends_with("/auth/setup"));
    assert!(client.is_signed_in());
}

#[test]
fn plugins_routes_exist() {
    assert_eq!(
        match match_path("/admin/s1/settings/plugins") {
            Matched::Page { route, .. } => route,
            other => panic!("{other:?}"),
        },
        Route::Plugins
    );
    assert_eq!(
        match match_path("/admin/s1/settings/plugins/acme.desk") {
            Matched::Page { route, id, .. } => (route, id),
            other => panic!("{other:?}"),
        },
        (Route::Plugin, Some("acme.desk".into()))
    );
    assert_eq!(
        match match_path("/admin/s1/x/acme.desk/desk") {
            Matched::Page { route, id, .. } => (route, id),
            other => panic!("{other:?}"),
        },
        (Route::PluginPage, Some("acme.desk".into()))
    );
    let plugins_only = Permissions::new(["read_plugins".into()]);
    assert!(!Route::PluginPage.allowed_page(Some("acme.desk"), &plugins_only));
    let desk = Permissions::new(["read_acme.desk".into()]);
    assert!(Route::PluginPage.allowed_page(Some("acme.desk"), &desk));
}

#[test]
fn settings_route_allows_read_plugins() {
    let only = Permissions::new(["read_plugins".into()]);
    assert!(Route::Settings.allowed(&only));
    assert!(Route::Plugins.allowed(&only));
}
