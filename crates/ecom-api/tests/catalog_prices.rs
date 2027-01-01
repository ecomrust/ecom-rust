use ecom_api::{build_router, AppState};
use ecom_db::Dialect;
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::{test_dialect, TestDb};
use http_body_util::BodyExt;
use sea_orm::ConnectionTrait;
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    db: TestDb,
    kernel_db: Db,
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
            email: "catalog-prices@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Cat".into(),
            last_name: "Alog".into(),
            store_name: "Catalog Prices".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-catalog-prices-{}", setup.store_id));
    let app = build_router(AppState::commerce(db.clone(), keys, files));
    Shop {
        db: test_db,
        kernel_db: db,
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

fn store(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

fn guest(shop: &Shop, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-ecom-api-key", shop.publishable.clone()),
        ("x-ecom-cart-token", token.to_string()),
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

struct Trade {
    company: Uuid,
    catalog: Uuid,
    list: Uuid,
}

async fn seed_company_catalog(shop: &Shop, product: Uuid, variant: Uuid) -> Trade {
    let company = Uuid::now_v7();
    let catalog = Uuid::now_v7();
    let list = Uuid::now_v7();
    let store = uuid_sql(shop.store_id);
    let now = now_sql();
    let po = match test_dialect() {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };
    exec(
        shop,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store}, NULL, {id}, 1, 'Acme', 'company', {po}, {now}, {now})",
            id = uuid_sql(company)
        ),
    )
    .await;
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
            "INSERT INTO price_lists (id, store_id, name, status, catalog_id, created_at, updated_at) \
             VALUES ({}, {store}, 'Trade list', 'active', {}, {now}, {now})",
            uuid_sql(list),
            uuid_sql(catalog)
        ),
    )
    .await;
    for (min, amount) in [(1, "9.00"), (10, "7.00")] {
        exec(
            shop,
            &format!(
                "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, min_quantity, created_at, updated_at) \
                 VALUES ({}, {store}, {}, {}, 'USD', {}, {min}, {now}, {now})",
                uuid_sql(Uuid::now_v7()),
                uuid_sql(variant),
                uuid_sql(list),
                money_sql(amount)
            ),
        )
        .await;
    }
    Trade {
        company,
        catalog,
        list,
    }
}

async fn create_cart(shop: &Shop) -> (String, String) {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    (
        created["id"].as_str().unwrap().to_string(),
        created["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn company_catalog_prices_breaks_and_quantity_rule() {
    let shop = shop().await;
    let (product, variant) = live_product(&shop, "Lamp", "12.00").await;
    let (other, other_variant) = live_product(&shop, "Shade", "4.00").await;
    let trade = seed_company_catalog(&shop, product, variant).await;

    let (status, guest_product) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{guest_product}");
    assert_eq!(guest_product["price"]["amount"], "12.00");

    let (status, admin_base) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/products/{product}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{admin_base}");
    assert_eq!(admin_base["price"]["amount"], "12.00");

    let (status, admin_resolved) = call(
        shop.app.clone(),
        "GET",
        &format!(
            "/api/v1/admin/products/{product}?company_id={}",
            trade.company
        ),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{admin_resolved}");
    assert_eq!(admin_resolved["price"]["amount"], "9.00");

    let (status, store_company) = call(
        shop.app.clone(),
        "GET",
        &format!(
            "/api/v1/store/products/{product}?company_id={}",
            trade.company
        ),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 404, "{store_company}");

    let (status, store_base) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{store_base}");
    assert_eq!(store_base["price"]["amount"], "12.00");

    let (status, hidden) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{other}?company_id={}", trade.company),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 404, "{hidden}");

    let (cart_id, token) = create_cart(&shop).await;
    exec(
        &shop,
        &format!(
            "UPDATE carts SET company_id = {} WHERE store_id = {} AND id = {}",
            uuid_sql(trade.company),
            uuid_sql(shop.store_id),
            uuid_sql(Uuid::parse_str(&cart_id).unwrap())
        ),
    )
    .await;

    let (status, refused) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "quantity_below_catalog_rule");

    let (status, outside) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": other_variant, "quantity": 6 })),
    )
    .await;
    assert_eq!(status, 422, "{outside}");
    assert_eq!(outside["error"]["code"], "not_orderable");

    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 6 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["items"][0]["price"], "9.00");

    let (status, broken) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 4 })),
    )
    .await;
    assert_eq!(status, 200, "{broken}");
    assert_eq!(broken["items"][0]["quantity"], 10);
    assert_eq!(broken["items"][0]["price"], "7.00");

    let (eval_cart, eval_token) = create_cart(&shop).await;
    let (status, eval_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{eval_cart}/items"),
        &guest(&shop, &eval_token),
        Some(serde_json::json!({ "variant_id": other_variant, "quantity": 6 })),
    )
    .await;
    assert_eq!(status, 200, "{eval_added}");
    exec(
        &shop,
        &format!(
            "UPDATE carts SET company_id = {} WHERE store_id = {} AND id = {}",
            uuid_sql(trade.company),
            uuid_sql(shop.store_id),
            uuid_sql(Uuid::parse_str(&eval_cart).unwrap())
        ),
    )
    .await;
    let (status, evaluated) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{eval_cart}"),
        &guest(&shop, &eval_token),
        None,
    )
    .await;
    assert_eq!(status, 200, "{evaluated}");
    let codes: Vec<&str> = evaluated["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"not_orderable"), "{evaluated}");
    assert!(!codes.contains(&"quantity_below_catalog_rule"), "{evaluated}");

    let (guest_cart, guest_token) = create_cart(&shop).await;
    let (status, base_cart) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{guest_cart}/items"),
        &guest(&shop, &guest_token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{base_cart}");
    assert_eq!(base_cart["items"][0]["price"], "12.00");

    let _ = (trade.catalog, trade.list, shop.db);
}

#[tokio::test]
async fn customer_group_catalog_prices_store_reads() {
    let shop = shop().await;
    let (product, variant) = live_product(&shop, "Bolt", "15.00").await;
    let group = Uuid::now_v7();
    let catalog = Uuid::now_v7();
    let list = Uuid::now_v7();
    let store_id = uuid_sql(shop.store_id);
    let now = now_sql();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_groups (id, store_id, name, created_at, updated_at) \
             VALUES ({}, {store_id}, 'Wholesale', {now}, {now})",
            uuid_sql(group)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, status, products_count, created_at, updated_at) \
             VALUES ({}, {store_id}, 'Group trade', 'active', 0, {now}, {now})",
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, 'customer_group', {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(group)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO price_lists (id, store_id, name, status, catalog_id, created_at, updated_at) \
             VALUES ({}, {store_id}, 'Group list', 'active', {}, {now}, {now})",
            uuid_sql(list),
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, min_quantity, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, {}, 'USD', {}, 1, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(variant),
            uuid_sql(list),
            money_sql("11.00")
        ),
    )
    .await;

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop),
        Some(serde_json::json!({
            "email": "group-buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let (status, logged) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/login",
        &store(&shop),
        Some(serde_json::json!({
            "email": "group-buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200, "{logged}");
    let access = logged["access_token"].as_str().unwrap().to_string();
    let customer = Uuid::parse_str(logged["customer_id"].as_str().unwrap()).unwrap();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_group_members (id, store_id, customer_group_id, customer_id, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(group),
            uuid_sql(customer)
        ),
    )
    .await;

    let (status, guest) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{guest}");
    assert_eq!(guest["price"]["amount"], "15.00");

    let mut headers = store(&shop);
    headers.push(("authorization", format!("Bearer {access}")));
    let (status, resolved) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{resolved}");
    assert_eq!(resolved["price"]["amount"], "11.00");

    let (status, admin) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/products/{product}?customer_id={customer}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{admin}");
    assert_eq!(admin["price"]["amount"], "11.00");
}

async fn seed_priced_catalog(
    shop: &Shop,
    company: Uuid,
    product: Uuid,
    variant: Uuid,
    name: &str,
    amount: &str,
) {
    let catalog = Uuid::now_v7();
    let list = Uuid::now_v7();
    let store = uuid_sql(shop.store_id);
    let now = now_sql();
    exec(
        shop,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, status, products_count, created_at, updated_at) \
             VALUES ({}, {store}, '{name}', 'active', 1, {now}, {now})",
            uuid_sql(catalog)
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
            "INSERT INTO price_lists (id, store_id, name, status, catalog_id, created_at, updated_at) \
             VALUES ({}, {store}, '{name} list', 'active', {}, {now}, {now})",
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
            money_sql(amount)
        ),
    )
    .await;
}

#[tokio::test]
async fn nearer_company_catalog_keeps_its_price() {
    let shop = shop().await;
    let (product, variant) = live_product(&shop, "Nut", "12.00").await;
    let parent = Uuid::now_v7();
    let child = Uuid::now_v7();
    let store = uuid_sql(shop.store_id);
    let now = now_sql();
    let po = match test_dialect() {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };
    exec(
        &shop,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({id}, {store}, NULL, {id}, 1, 'Parent', 'company', {po}, {now}, {now})",
            id = uuid_sql(parent)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ({child}, {store}, {parent}, {parent}, 2, 'Child', 'division', {po}, {now}, {now})",
            child = uuid_sql(child),
            parent = uuid_sql(parent)
        ),
    )
    .await;
    seed_priced_catalog(&shop, child, product, variant, "Child trade", "9.00").await;
    seed_priced_catalog(&shop, parent, product, variant, "Parent trade", "5.00").await;

    let (status, admin) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/admin/products/{product}?company_id={child}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{admin}");
    assert_eq!(admin["price"]["amount"], "9.00");

    let (cart_id, token) = create_cart(&shop).await;
    exec(
        &shop,
        &format!(
            "UPDATE carts SET company_id = {} WHERE store_id = {} AND id = {}",
            uuid_sql(child),
            uuid_sql(shop.store_id),
            uuid_sql(Uuid::parse_str(&cart_id).unwrap())
        ),
    )
    .await;
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["items"][0]["price"], "9.00");
}

#[tokio::test]
async fn store_filters_count_the_buyer_assortment() {
    let shop = shop().await;
    let (kept, _) = live_product(&shop, "Kept", "10.00").await;
    let (_hidden, _) = live_product(&shop, "Hidden", "8.00").await;
    let group = Uuid::now_v7();
    let catalog = Uuid::now_v7();
    let store_id = uuid_sql(shop.store_id);
    let now = now_sql();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_groups (id, store_id, name, created_at, updated_at) \
             VALUES ({}, {store_id}, 'Filter group', {now}, {now})",
            uuid_sql(group)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, status, products_count, created_at, updated_at) \
             VALUES ({}, {store_id}, 'Filter trade', 'active', 1, {now}, {now})",
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, 'customer_group', {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(group)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalog_products (id, store_id, catalog_id, product_id, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(kept)
        ),
    )
    .await;
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop),
        Some(serde_json::json!({
            "email": "filter-buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let customer = Uuid::parse_str(registered["customer_id"].as_str().unwrap()).unwrap();
    let access = registered["access_token"].as_str().unwrap().to_string();
    exec(
        &shop,
        &format!(
            "INSERT INTO customer_group_members (id, store_id, customer_group_id, customer_id, created_at, updated_at) \
             VALUES ({}, {store_id}, {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(group),
            uuid_sql(customer)
        ),
    )
    .await;

    let (status, guest) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products/filters",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{guest}");
    assert_eq!(guest["total_count"], 2);

    let mut headers = store(&shop);
    headers.push(("authorization", format!("Bearer {access}")));
    let (status, filtered) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/store/products/filters",
        &headers,
        None,
    )
    .await;
    assert_eq!(status, 200, "{filtered}");
    assert_eq!(filtered["total_count"], 1);
}
