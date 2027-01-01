use ecom_api::{build_router, AppState};
use ecom_db::Dialect;
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{test_dialect, TestDb};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    db: TestDb,
    kernel_db: Db,
    keys: AuthKeys,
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
            email: "trade-channel@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Trade".into(),
            last_name: "Channel".into(),
            store_name: "Trade Channel".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-trade-channel-{}", setup.store_id));
    let plugins = ecom_test_support::fixture_plugins(&db).await;
    let app = build_router(AppState::commerce_with_plugins(
        db.clone(),
        keys.clone(),
        files,
        plugins,
    ));
    Shop {
        db: test_db,
        kernel_db: db,
        keys,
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

fn store(shop: &Shop, key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-ecom-api-key", key.to_string()),
        ("x-ecom-channel", "wholesale".into()),
    ]
}

fn uuid_sql(id: Uuid) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

fn now_sql() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    }
}

fn settings_sql(access: &str) -> String {
    let json = format!("{{\"storefront_access\":\"{access}\"}}");
    match test_dialect() {
        Dialect::Postgres => format!("'{json}'::jsonb"),
        Dialect::Sqlite => format!("'{json}'"),
    }
}

async fn exec(shop: &Shop, sql: &str) {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("begin");
    tx.conn()
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"));
    tx.commit().await.expect("commit");
}

async fn live_product(shop: &Shop, name: &str, price: &str) -> Uuid {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(serde_json::json!({
            "name": name,
            "price": { "amount": price, "currency": "USD" },
            "stock": 8
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let product = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product}/activate"),
        &admin(shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    product
}

async fn unbound_key(shop: &Shop) -> String {
    let plaintext = format!("pk_{}", Uuid::now_v7().simple());
    let digest = shop.keys.digest(&plaintext);
    let prefix: String = plaintext.chars().take(12).collect();
    let dialect = test_dialect();
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("begin");
    let sql = match dialect {
        Dialect::Postgres => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Unbound', 'publishable', $3, $4, $5, '[]'::jsonb, NULL, false, 'active', 'system', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES (?, ?, 'Unbound', 'publishable', ?, ?, ?, '[]', NULL, 0, 'active', 'system', datetime('now'), datetime('now'))"
        }
    };
    let uuid_val = |id: Uuid| -> sea_orm::Value {
        match dialect {
            Dialect::Postgres => id.to_string().into(),
            Dialect::Sqlite => id.as_bytes().to_vec().into(),
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match dialect {
                Dialect::Postgres => DatabaseBackend::Postgres,
                Dialect::Sqlite => DatabaseBackend::Sqlite,
            },
            sql,
            [
                uuid_val(Uuid::now_v7()),
                uuid_val(shop.store_id),
                digest.into(),
                prefix.into(),
                plaintext.clone().into(),
            ],
        ))
        .await
        .expect("insert unbound key");
    tx.commit().await.expect("commit");
    plaintext
}

async fn trade_channel(shop: &Shop, access: &str) -> Uuid {
    let channel = Uuid::now_v7();
    let active = match test_dialect() {
        Dialect::Postgres => "TRUE",
        Dialect::Sqlite => "1",
    };
    let default = match test_dialect() {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };
    exec(
        shop,
        &format!(
            "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
             VALUES ({}, {}, 'Wholesale', 'wholesale', 'trade', {active}, {default}, {}, {}, {})",
            uuid_sql(channel),
            uuid_sql(shop.store_id),
            settings_sql(access),
            now_sql(),
            now_sql()
        ),
    )
    .await;
    channel
}

async fn publish(shop: &Shop, product: Uuid, channel: Uuid) {
    exec(
        shop,
        &format!(
            "INSERT INTO product_publications (id, store_id, product_id, channel_id, created_at, updated_at) \
             VALUES ({}, {}, {}, {}, {}, {})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(shop.store_id),
            uuid_sql(product),
            uuid_sql(channel),
            now_sql(),
            now_sql()
        ),
    )
    .await;
}

fn ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids: Vec<String> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

fn no_amount(row: &serde_json::Value) {
    assert!(row["price"].is_null(), "{row}");
}

#[tokio::test]
async fn prices_hidden_trade_channel_hides_guest_amounts() {
    let shop = shop().await;
    let cheap = live_product(&shop, "Cheap Bolt", "8.00").await;
    let dear = live_product(&shop, "Dear Bolt", "20.00").await;
    let channel = trade_channel(&shop, "prices_hidden").await;
    publish(&shop, cheap, channel).await;
    publish(&shop, dear, channel).await;
    let key = unbound_key(&shop).await;
    let guest = store(&shop, &key);

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"].as_array().unwrap().len(), 2, "{listed}");
    for row in listed["data"].as_array().unwrap() {
        no_amount(row);
    }
    let unfiltered = ids(&listed);

    let (status, filtered) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products?filter%5Bprice%5D%5Blte%5D=10.00",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{filtered}");
    assert_eq!(ids(&filtered), unfiltered, "{filtered}");
    for row in filtered["data"].as_array().unwrap() {
        no_amount(row);
    }

    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{cheap}"),
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    no_amount(&shown);

    let (status, searched) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products?filter%5Bsearch%5D%5Bcontains%5D=Bolt",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{searched}");
    assert!(!searched["data"].as_array().unwrap().is_empty(), "{searched}");
    for row in searched["data"].as_array().unwrap() {
        no_amount(row);
    }

    let (status, guest_company) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={}", Uuid::now_v7()),
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 404, "{guest_company}");

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop, &key),
        Some(serde_json::json!({
            "email": "plain@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let mut plain = guest.clone();
    plain.push((
        "authorization",
        format!("Bearer {}", registered["access_token"].as_str().unwrap()),
    ));
    let (status, outsider) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{cheap}"),
        &plain,
        None,
    )
    .await;
    assert_eq!(status, 200, "{outsider}");
    no_amount(&outsider);

    let (status, company) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Acme" })),
    )
    .await;
    assert_eq!(status, 201, "{company}");
    let company_id = company["id"].as_str().unwrap();
    let (status, member) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop, &key),
        Some(serde_json::json!({
            "email": "buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{member}");
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{company_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({
            "customer_id": member["customer_id"],
            "role": "buyer"
        })),
    )
    .await;
    assert_eq!(status, 201, "{added}");
    let mut buyer = guest.clone();
    buyer.push((
        "authorization",
        format!("Bearer {}", member["access_token"].as_str().unwrap()),
    ));
    let (status, priced) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{cheap}"),
        &buyer,
        None,
    )
    .await;
    assert_eq!(status, 200, "{priced}");
    assert_eq!(priced["price"]["amount"], "8.00", "{priced}");

    let (status, retail) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products?filter%5Bprice%5D%5Blte%5D=10.00",
        &[("x-ecom-api-key", shop.publishable.clone())],
        None,
    )
    .await;
    assert_eq!(status, 200, "{retail}");
    assert_eq!(retail["data"].as_array().unwrap().len(), 1, "{retail}");
    assert_eq!(retail["data"][0]["price"]["amount"], "8.00", "{retail}");

    let _ = shop.db;
}

#[tokio::test]
async fn login_required_trade_channel_gates_catalog() {
    let shop = shop().await;
    let product = live_product(&shop, "Gate Bolt", "11.00").await;
    let channel = trade_channel(&shop, "login_required").await;
    publish(&shop, product, channel).await;
    let key = unbound_key(&shop).await;
    let guest = store(&shop, &key);

    let (status, blocked) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 401, "{blocked}");

    let (status, open) = call(shop.app.clone(), "GET", "/api/v1/store", &guest, None).await;
    assert_eq!(status, 200, "{open}");

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &guest,
        Some(serde_json::json!({
            "email": "outsider@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let mut outsider = guest.clone();
    outsider.push((
        "authorization",
        format!("Bearer {}", registered["access_token"].as_str().unwrap()),
    ));
    let (status, denied) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products",
        &outsider,
        None,
    )
    .await;
    assert_eq!(status, 403, "{denied}");
    assert_eq!(denied["error"]["code"], "trade_access_required", "{denied}");

    let group = Uuid::now_v7();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_groups (id, store_id, name, created_at, updated_at) \
             VALUES ({}, {}, 'Wholesale', {}, {})",
            uuid_sql(group),
            uuid_sql(shop.store_id),
            now_sql(),
            now_sql()
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO channel_customer_groups (id, store_id, channel_id, customer_group_id, created_at, updated_at) \
             VALUES ({}, {}, {}, {}, {}, {})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(shop.store_id),
            uuid_sql(channel),
            uuid_sql(group),
            now_sql(),
            now_sql()
        ),
    )
    .await;
    let customer = Uuid::parse_str(registered["customer_id"].as_str().unwrap()).unwrap();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_group_members (id, store_id, customer_group_id, customer_id, created_at, updated_at) \
             VALUES ({}, {}, {}, {}, {}, {})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(shop.store_id),
            uuid_sql(group),
            uuid_sql(customer),
            now_sql(),
            now_sql()
        ),
    )
    .await;
    let (status, allowed) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &outsider,
        None,
    )
    .await;
    assert_eq!(status, 200, "{allowed}");
    assert_eq!(allowed["price"]["amount"], "11.00", "{allowed}");
}

fn hidden_return_amounts(body: &serde_json::Value) {
    assert!(body["refund_total"].is_null(), "{body}");
    assert!(body["refundable_total"].is_null(), "{body}");
    assert!(body["settlement_amount"].is_null(), "{body}");
    let lines = body["lines"].as_array().expect("return lines");
    assert!(!lines.is_empty(), "{body}");
    for line in lines {
        assert!(line["pre_tax_amount"].is_null(), "{line}");
    }
}

#[tokio::test]
async fn prices_hidden_return_hides_refund_amounts() {
    let shop = shop().await;
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Return Bolt",
            "price": { "amount": "8.00", "currency": "USD" },
            "stock": 8
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let product = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let variant = created["default_variant_id"].as_str().unwrap().to_string();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product}/activate"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    let channel = trade_channel(&shop, "prices_hidden").await;
    publish(&shop, product, channel).await;
    let key = unbound_key(&shop).await;
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop, &key),
        Some(serde_json::json!({
            "email": "return-buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let mut customer = store(&shop, &key);
    customer.push((
        "authorization",
        format!("Bearer {}", registered["access_token"].as_str().unwrap()),
    ));
    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &customer,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    no_amount(&shown);

    let (status, cart) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &customer,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{cart}");
    let cart_id = cart["id"].as_str().unwrap().to_string();
    let mut cart_headers = customer.clone();
    cart_headers.push(("x-ecom-cart-token", cart["token"].as_str().unwrap().to_string()));
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &cart_headers,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert!(added["items"][0]["price"].is_null(), "{added}");
    let (status, associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/associate"),
        &cart_headers,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{associated}");
    let (status, methods) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/delivery_methods",
        &customer,
        None,
    )
    .await;
    assert_eq!(status, 200, "{methods}");
    let method = methods["data"][0]["id"].as_str().unwrap();
    let (status, patched) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &cart_headers,
        Some(serde_json::json!({
            "email": "return-buyer@example.com",
            "delivery_method_id": method,
            "shipping_address": {
                "first_name": "Ada",
                "last_name": "Buyer",
                "address1": "1 Main",
                "city": "Austin",
                "postal_code": "78701",
                "country_code": "US"
            }
        })),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    let (status, paid) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/payments"),
        &cart_headers,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{paid}");
    let (status, done) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &cart_headers,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    let (status, order_read) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/orders/{order}"),
        &cart_headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{order_read}");
    assert!(order_read["total"].is_null(), "{order_read}");

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/orders/{order}/fulfillments"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    let fulfillment = listed["data"]
        .as_array()
        .and_then(|rows| rows[0]["id"].as_str())
        .or_else(|| listed[0]["id"].as_str())
        .unwrap()
        .to_string();
    let (status, shipped) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/orders/{order}/fulfillments/{fulfillment}/fulfill"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{shipped}");
    let item = shipped["items"][0]["id"].as_str().unwrap();
    let (status, requested) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/orders/{order}/returns"),
        &customer,
        Some(serde_json::json!({
            "items": [{ "fulfillment_item_id": item, "quantity": 1 }]
        })),
    )
    .await;
    assert_eq!(status, 201, "{requested}");
    hidden_return_amounts(&requested);
    let (status, returns) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/orders/{order}/returns"),
        &customer,
        None,
    )
    .await;
    assert_eq!(status, 200, "{returns}");
    hidden_return_amounts(&returns["data"][0]);
}
