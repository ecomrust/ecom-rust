use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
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

async fn shop(email: &str, store: &str) -> Shop {
    build_shop(email, store, false).await
}

async fn build_shop(email: &str, store: &str, live_host: bool) -> Shop {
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
    let files = std::env::temp_dir().join(format!("ecom-cart-{}", setup.store_id));
    let state = if live_host {
        let plugins = ecom_test_support::fixture_plugins(&db).await;
        let state = AppState::commerce_with_plugins(db.clone(), keys, files, plugins.clone());
        assert!(std::sync::Arc::ptr_eq(&state.kernel.ports.plugins, &plugins));
        state
    } else {
        AppState::commerce(db.clone(), keys, files)
    };
    let app = build_router(state);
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

fn store(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

fn guest(shop: &Shop, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-ecom-api-key", shop.publishable.clone()),
        ("x-ecom-cart-token", token.to_string()),
    ]
}

async fn live_variant(shop: &Shop, name: &str, price: Option<&str>, stock: i32) -> Uuid {
    let mut body = serde_json::json!({ "name": name, "stock": stock });
    if let Some(price) = price {
        body["price"] = serde_json::json!({ "amount": price, "currency": "USD" });
    }
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &[
            ("authorization", format!("Bearer {}", shop.token)),
            ("x-ecom-store-id", shop.store_id.to_string()),
        ],
        Some(body),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let variant = created["default_variant_id"]
        .as_str()
        .expect("default variant")
        .to_string();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &[
            ("authorization", format!("Bearer {}", shop.token)),
            ("x-ecom-store-id", shop.store_id.to_string()),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    Uuid::parse_str(&variant).unwrap()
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

fn codes(cart: &serde_json::Value) -> Vec<String> {
    cart["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["code"].as_str().unwrap().to_string())
        .collect()
}

async fn default_method(shop: &Shop) -> String {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM delivery_methods WHERE store_id = $1::uuid AND is_default"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM delivery_methods WHERE store_id = ? AND is_default = 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("method query")
        .expect("seeded method");
    tx.commit().await.expect("commit");
    if let Ok(id) = row.try_get::<Uuid>("", "id") {
        return id.to_string();
    }
    if let Ok(raw) = row.try_get::<String>("", "id") {
        return raw;
    }
    let bytes: Vec<u8> = row.try_get("", "id").expect("id");
    Uuid::from_slice(&bytes).unwrap().to_string()
}

#[tokio::test]
async fn guest_creates_hmac_cart_and_adds_priced_variant() {
    let shop = shop("guest@example.com", "Guest Cart").await;
    let variant = live_variant(&shop, "Canvas Tote", Some("18.00"), 3).await;
    let (cart_id, token) = create_cart(&shop).await;
    assert!(token.starts_with("ct_"), "{token}");

    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(added["total_quantity"], 1);
    assert_eq!(added["item_total"], "18.00");
    assert!(codes(&added).contains(&"email_required".into()));
}

#[tokio::test]
async fn unpriced_variant_is_not_orderable() {
    let shop = shop("bare@example.com", "Bare Cart").await;
    let variant = live_variant(&shop, "Bare", None, 2).await;
    let (cart_id, token) = create_cart(&shop).await;
    let (status, body) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "not_orderable");
}

#[tokio::test]
async fn foreign_cart_token_is_not_found() {
    let shop = shop("foreign@example.com", "Foreign Cart").await;
    let (cart_id, _) = create_cart(&shop).await;
    let (_, other) = create_cart(&shop).await;
    let (status, body) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest(&shop, &other),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");
}

#[tokio::test]
async fn checkout_lists_requirements_and_refuses_oversell() {
    let shop = shop("ready@example.com", "Ready Cart").await;
    let variant = live_variant(&shop, "Mug", Some("12.00"), 1).await;
    let (cart_id, token) = create_cart(&shop).await;
    let (status, empty) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest(&shop, &token),
        None,
    )
    .await;
    assert_eq!(status, 200, "{empty}");
    assert!(codes(&empty).contains(&"line_items_required".into()));

    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let (other_id, other_token) = create_cart(&shop).await;
    let (status, other_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{other_id}/items"),
        &guest(&shop, &other_token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{other_added}");
    let unmet = codes(&added);
    assert!(unmet.contains(&"email_required".into()), "{unmet:?}");
    assert!(unmet.contains(&"ship_address_required".into()), "{unmet:?}");
    assert!(unmet.contains(&"delivery_method_required".into()), "{unmet:?}");
    assert!(unmet.contains(&"payment_required".into()), "{unmet:?}");

    let method = default_method(&shop).await;
    let (status, patched) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest(&shop, &token),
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
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["delivery_total"], "0.00");
    assert_eq!(patched["email"], "buyer@example.com");

    let (status, refused) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{other_id}"),
        &guest(&shop, &other_token),
        Some(serde_json::json!({ "email": "other@example.com" })),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "out_of_stock");
}

#[tokio::test]
async fn customer_can_register_login_and_associate() {
    let shop = shop("owner2@example.com", "Customer Cart").await;
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop),
        Some(serde_json::json!({
            "email": "Buyer@Example.com",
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
            "email": "buyer@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200, "{logged}");
    let access = logged["access_token"].as_str().unwrap().to_string();
    let (cart_id, token) = create_cart(&shop).await;
    let (status, associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", token),
            ("authorization", format!("Bearer {access}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{associated}");
    assert_eq!(
        associated["customer_id"].as_str().unwrap(),
        logged["customer_id"].as_str().unwrap()
    );
    let _ = shop.db;
}

async fn reserved_qty(shop: &Shop, cart_id: &str) -> i64 {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let cart = Uuid::parse_str(cart_id).unwrap();
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT COALESCE(SUM(quantity), 0)::bigint AS held FROM stock_reservations \
             WHERE store_id = $1::uuid AND cart_id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT COALESCE(SUM(quantity), 0) AS held FROM stock_reservations \
             WHERE store_id = ? AND cart_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                    ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
                },
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => cart.to_string().into(),
                    ecom_db::Dialect::Sqlite => cart.as_bytes().to_vec().into(),
                },
            ],
        ))
        .await
        .expect("reservation query")
        .expect("reservation row");
    let held: i64 = row.try_get("", "held").expect("held");
    tx.commit().await.expect("commit");
    held
}

#[tokio::test]
async fn associate_filled_cart_reserves_last_unit() {
    let shop = shop("assoc@example.com", "Associate Cart").await;
    let variant = live_variant(&shop, "Last Mug", Some("12.00"), 1).await;
    let (cart_id, token) = create_cart(&shop).await;
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    assert_eq!(reserved_qty(&shop, &cart_id).await, 0);

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop),
        Some(serde_json::json!({
            "email": "holder@example.com",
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
            "email": "holder@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200, "{logged}");
    let access = logged["access_token"].as_str().unwrap().to_string();
    let (status, associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", token.clone()),
            ("authorization", format!("Bearer {access}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{associated}");
    assert_eq!(associated["email"], "holder@example.com");
    assert_eq!(reserved_qty(&shop, &cart_id).await, 1);

    let (other_id, other_token) = create_cart(&shop).await;
    let (status, other_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{other_id}/items"),
        &guest(&shop, &other_token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 422, "{other_added}");
    assert_eq!(other_added["error"]["code"], "out_of_stock");
}

#[tokio::test]
async fn associate_refuses_when_last_unit_already_reserved() {
    let shop = shop("taken@example.com", "Taken Cart").await;
    let variant = live_variant(&shop, "Taken Mug", Some("12.00"), 1).await;
    let (first_id, first_token) = create_cart(&shop).await;
    let (status, first_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{first_id}/items"),
        &guest(&shop, &first_token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{first_added}");

    let (second_id, second_token) = create_cart(&shop).await;
    let (status, second_added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{second_id}/items"),
        &guest(&shop, &second_token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{second_added}");

    let (status, reserved) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{first_id}"),
        &guest(&shop, &first_token),
        Some(serde_json::json!({ "email": "first@example.com" })),
    )
    .await;
    assert_eq!(status, 200, "{reserved}");
    assert_eq!(reserved_qty(&shop, &first_id).await, 1);

    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(&shop),
        Some(serde_json::json!({
            "email": "second@example.com",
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
            "email": "second@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 200, "{logged}");
    let access = logged["access_token"].as_str().unwrap().to_string();
    let (status, refused) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{second_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", second_token),
            ("authorization", format!("Bearer {access}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "out_of_stock");
    assert_eq!(reserved_qty(&shop, &second_id).await, 0);
}

#[tokio::test]
async fn shared_assembly_places_order() {
    let shop = build_shop("assembly@example.com", "Assembly Cart", true).await;
    let variant = live_variant(&shop, "Tote", Some("18.00"), 3).await;
    let (cart_id, token) = create_cart(&shop).await;
    let cart = format!("/api/v1/store/carts/{cart_id}");
    let method = default_method(&shop).await;
    for (verb, path, body, expected) in [
        ("POST", format!("{cart}/items"), serde_json::json!({ "variant_id": variant, "quantity": 1 }), 200),
        ("PATCH", cart.clone(), serde_json::json!({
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
        }), 200),
        ("POST", format!("{cart}/payments"), serde_json::json!({}), 201),
    ] {
        let (status, out) = call(shop.app.clone(), verb, &path, &guest(&shop, &token), Some(body)).await;
        assert_eq!(status, expected, "{path}: {out}");
    }
    let (status, done) = call(
        shop.app.clone(),
        "POST",
        &format!("{cart}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["kind"], "order");
    assert_eq!(done["order"]["status"], "placed");
}
