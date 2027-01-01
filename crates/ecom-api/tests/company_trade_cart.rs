use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{TestDb, test_dialect};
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
            email: "company-trade-cart@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Trade".into(),
            last_name: "Cart".into(),
            store_name: "Company Trade Cart".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-company-trade-cart-{}", setup.store_id));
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

fn shop_key(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

fn trade_key(key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-ecom-api-key", key.to_string()),
        ("x-ecom-channel", "wholesale".into()),
    ]
}

fn uuid_sql(id: Uuid) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("'{id}'"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

fn now_sql() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    }
}

fn money_sql(amount: &str) -> String {
    match test_dialect() {
        Dialect::Postgres => amount.to_string(),
        Dialect::Sqlite => {
            let value: f64 = amount.parse().unwrap();
            ((value * 10_000.0).round() as i64).to_string()
        }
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

async fn live_product(shop: &Shop, name: &str, price: &str) -> (Uuid, Uuid) {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(serde_json::json!({
            "name": name,
            "price": { "amount": price, "currency": "USD" },
            "stock": 40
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

async fn trade_channel(shop: &Shop) -> Uuid {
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
             VALUES ({}, {}, 'Wholesale', 'wholesale', 'trade', {active}, {default}, '{{}}', {}, {})",
            uuid_sql(channel),
            uuid_sql(shop.store_id),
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

async fn seed_catalog(shop: &Shop, company: Uuid, product: Uuid, variant: Uuid) {
    let catalog = Uuid::now_v7();
    let list = Uuid::now_v7();
    let store = uuid_sql(shop.store_id);
    let now = now_sql();
    exec(
        shop,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, status, minimum_order_quantity, products_count, created_at, updated_at) \
             VALUES ({}, {store}, 'Trade', 'active', 6, 1, {now}, {now})",
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        shop,
        &format!(
            "INSERT INTO catalog_products (id, store_id, catalog_id, product_id, created_at, updated_at) \
             VALUES ({}, {store}, {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(product)
        ),
    )
    .await;
    exec(
        shop,
        &format!(
            "INSERT INTO catalog_quantity_rules (id, store_id, catalog_id, variant_id, minimum_order_quantity, created_at, updated_at) \
             VALUES ({}, {store}, {}, {}, 6, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(variant)
        ),
    )
    .await;
    exec(
        shop,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, company_id, created_at, updated_at) \
             VALUES ({}, {store}, {}, 'company', {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(company)
        ),
    )
    .await;
    exec(
        shop,
        &format!(
            "INSERT INTO price_lists (id, store_id, name, status, catalog_id, created_at, updated_at) \
             VALUES ({}, {store}, 'Trade list', 'active', {}, {now}, {now})",
            uuid_sql(list),
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        shop,
        &format!(
            "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, min_quantity, created_at, updated_at) \
             VALUES ({}, {store}, {}, {}, 'USD', {}, 1, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(variant),
            uuid_sql(list),
            money_sql("9.00")
        ),
    )
    .await;
}

async fn default_method(shop: &Shop, headers: &[(&str, String)]) -> String {
    let (status, methods) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/delivery_methods",
        headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{methods}");
    methods["data"][0]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn trade_key_places_a_separate_company_cart() {
    let shop = shop().await;
    let (product, variant) = live_product(&shop, "Trade Lamp", "12.00").await;
    let channel = trade_channel(&shop).await;
    publish(&shop, product, channel).await;
    let key = unbound_key(&shop).await;

    let (status, company) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Acme", "po_number_required": true })),
    )
    .await;
    assert_eq!(status, 201, "{company}");
    let company_id = company["id"].as_str().unwrap().to_string();
    seed_catalog(
        &shop,
        Uuid::parse_str(&company_id).unwrap(),
        product,
        variant,
    )
    .await;

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &trade_key(&key),
        Some(serde_json::json!({
            "email": "buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let buyer_token = registered["access_token"].as_str().unwrap().to_string();
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{company_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({
            "customer_id": registered["customer_id"],
            "role": "buyer"
        })),
    )
    .await;
    assert_eq!(status, 201, "{added}");

    let (status, shop_cart) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &shop_key(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{shop_cart}");
    let shop_cart_id = shop_cart["id"].as_str().unwrap().to_string();
    let shop_cart_token = shop_cart["token"].as_str().unwrap().to_string();
    let mut shop_guest = shop_key(&shop);
    shop_guest.push(("x-ecom-cart-token", shop_cart_token.clone()));
    let (status, shop_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{shop_cart_id}/items"),
        &shop_guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{shop_added}");
    assert_eq!(shop_added["items"][0]["price"], "12.00");
    assert!(shop_added["company_id"].is_null(), "{shop_added}");

    let mut buyer = trade_key(&key);
    buyer.push(("authorization", format!("Bearer {buyer_token}")));
    let (status, trade_cart) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &buyer,
        Some(serde_json::json!({ "company_id": company_id })),
    )
    .await;
    assert_eq!(status, 201, "{trade_cart}");
    assert_eq!(trade_cart["company_id"].as_str(), Some(company_id.as_str()));
    assert_eq!(
        trade_cart["channel_id"].as_str(),
        Some(channel.to_string().as_str())
    );
    assert_eq!(trade_cart["po_number_required"], true);
    let trade_cart_id = trade_cart["id"].as_str().unwrap().to_string();
    let trade_cart_token = trade_cart["token"].as_str().unwrap().to_string();
    assert_ne!(trade_cart_id, shop_cart_id);

    let mut trade_guest = trade_key(&key);
    trade_guest.push(("x-ecom-cart-token", trade_cart_token.clone()));
    trade_guest.push(("authorization", format!("Bearer {buyer_token}")));
    let (status, crossed) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{shop_cart_id}"),
        &trade_guest,
        None,
    )
    .await;
    assert_eq!(status, 404, "{crossed}");
    let mut shop_on_trade = shop_key(&shop);
    shop_on_trade.push(("x-ecom-cart-token", trade_cart_token.clone()));
    shop_on_trade.push(("authorization", format!("Bearer {buyer_token}")));
    let (status, crossed_back) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{trade_cart_id}"),
        &shop_on_trade,
        None,
    )
    .await;
    assert_eq!(status, 404, "{crossed_back}");

    let (status, listed) = call(shop.app.clone(), "GET", "/api/v1/store/carts", &buyer, None).await;
    assert_eq!(status, 200, "{listed}");
    let ids: Vec<&str> = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![trade_cart_id.as_str()], "{listed}");

    let (status, too_few) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/items"),
        &trade_guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 422, "{too_few}");
    assert_eq!(too_few["error"]["code"], "quantity_below_catalog_rule");

    let (status, priced) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/items"),
        &trade_guest,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 6 })),
    )
    .await;
    assert_eq!(status, 200, "{priced}");
    assert_eq!(priced["items"][0]["price"], "9.00");

    let method = default_method(&shop, &buyer).await;
    let (status, ready) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{trade_cart_id}"),
        &trade_guest,
        Some(serde_json::json!({
            "email": "buyer@example.com",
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
    assert_eq!(status, 200, "{ready}");
    let codes: Vec<&str> = ready["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"po_number_required"), "{ready}");
    let (status, paid_early) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/payments"),
        &trade_guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{paid_early}");
    let (status, blocked) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/complete"),
        &trade_guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 422, "{blocked}");
    assert_eq!(blocked["error"]["code"], "checkout_incomplete");

    let (status, with_po) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{trade_cart_id}"),
        &trade_guest,
        Some(serde_json::json!({ "po_number": "PO-22" })),
    )
    .await;
    assert_eq!(status, 200, "{with_po}");
    let (status, paid) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/payments"),
        &trade_guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{paid}");
    let (status, done) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{trade_cart_id}/complete"),
        &trade_guest,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["kind"], "order");
    assert_eq!(
        done["order"]["company_id"].as_str(),
        Some(company_id.as_str())
    );
    assert_eq!(done["order"]["po_number"], "PO-22");
    assert_eq!(
        done["order"]["channel_id"].as_str(),
        Some(channel.to_string().as_str())
    );

    let (status, shop_still) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{shop_cart_id}"),
        &shop_guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shop_still}");
    assert_eq!(shop_still["items"][0]["quantity"], 1);
    assert_eq!(shop_still["items"][0]["price"], "12.00");
    assert!(shop_still["completed_at"].is_null(), "{shop_still}");

    let _ = shop.db;
}

#[tokio::test]
async fn cart_list_drops_company_price_after_membership_loss() {
    let shop = shop().await;
    let (product, variant) = live_product(&shop, "List Lamp", "12.00").await;
    let channel = trade_channel(&shop).await;
    publish(&shop, product, channel).await;
    let key = unbound_key(&shop).await;

    let (status, company) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "List Co" })),
    )
    .await;
    assert_eq!(status, 201, "{company}");
    let company_id = company["id"].as_str().unwrap().to_string();
    seed_catalog(
        &shop,
        Uuid::parse_str(&company_id).unwrap(),
        product,
        variant,
    )
    .await;

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &trade_key(&key),
        Some(serde_json::json!({
            "email": "list-buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let buyer_token = registered["access_token"].as_str().unwrap().to_string();
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{company_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({
            "customer_id": registered["customer_id"],
            "role": "buyer"
        })),
    )
    .await;
    assert_eq!(status, 201, "{added}");
    let member_id = added["member"]["id"].as_str().unwrap().to_string();

    let mut buyer = trade_key(&key);
    buyer.push(("authorization", format!("Bearer {buyer_token}")));
    let (status, trade_cart) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &buyer,
        Some(serde_json::json!({ "company_id": company_id })),
    )
    .await;
    assert_eq!(status, 201, "{trade_cart}");
    let cart_id = trade_cart["id"].as_str().unwrap().to_string();
    let mut cart_headers = buyer.clone();
    cart_headers.push((
        "x-ecom-cart-token",
        trade_cart["token"].as_str().unwrap().to_string(),
    ));
    let (status, priced) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &cart_headers,
        Some(serde_json::json!({ "variant_id": variant, "quantity": 6 })),
    )
    .await;
    assert_eq!(status, 200, "{priced}");
    assert_eq!(priced["items"][0]["price"], "9.00");

    let (status, removed) = call(
        shop.app.clone(),
        "DELETE",
        &format!("/api/v1/admin/companies/{company_id}/members/{member_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 204, "{removed}");

    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{cart_id}"),
        &cart_headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["items"][0]["price"], "12.00");

    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/carts",
        &buyer,
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"][0]["id"].as_str(), Some(cart_id.as_str()));
    assert_eq!(listed["data"][0]["items"][0]["price"], "12.00", "{listed}");
    assert_eq!(listed["data"][0]["item_total"], "72.00", "{listed}");
    assert_eq!(listed["data"][0]["total"], "72.00", "{listed}");

    let _ = shop.db;
}
