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
            email: "companies@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Com".into(),
            last_name: "Pany".into(),
            store_name: "Companies".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-companies-{}", setup.store_id));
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

fn yesterday_sql() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now() - interval '1 day'",
        Dialect::Sqlite => "datetime('now', '-1 day')",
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

async fn register(shop: &Shop, email: &str) -> (String, String) {
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(shop),
        Some(serde_json::json!({
            "email": email,
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    (
        registered["access_token"].as_str().unwrap().to_string(),
        registered["customer_id"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn company_tree_members_tax_and_cart() {
    let shop = shop().await;
    let (status, root) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Acme", "po_number_required": true })),
    )
    .await;
    assert_eq!(status, 201, "{root}");
    let root_id = root["id"].as_str().unwrap().to_string();

    let (status, child) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "West",
            "kind": "division",
            "parent_id": root_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{child}");
    assert_eq!(child["depth"], 2);
    let child_id = child["id"].as_str().unwrap().to_string();

    let mut parent = child_id.clone();
    for level in 3..=5 {
        let (status, node) = call(
            shop.app.clone(),
            "POST",
            "/api/v1/admin/companies",
            &admin(&shop),
            Some(serde_json::json!({
                "name": format!("L{level}"),
                "kind": "division",
                "parent_id": parent
            })),
        )
        .await;
        assert_eq!(status, 201, "{node}");
        parent = node["id"].as_str().unwrap().to_string();
    }
    let (status, sixth) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "TooDeep",
            "kind": "division",
            "parent_id": parent
        })),
    )
    .await;
    assert_eq!(status, 422, "{sixth}");

    let (status, cycle) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{root_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "parent_id": child_id })),
    )
    .await;
    assert_eq!(status, 422, "{cycle}");

    let (admin_token, admin_customer) = register(&shop, "admin-member@example.com").await;
    let (buyer_token, buyer_customer) = register(&shop, "buyer-member@example.com").await;
    let (status, admin_member) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "customer_id": admin_customer, "role": "admin" })),
    )
    .await;
    assert_eq!(status, 201, "{admin_member}");
    assert_eq!(admin_member["member"]["role"], "admin");

    let (status, buyer_member) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "customer_id": buyer_customer, "role": "buyer" })),
    )
    .await;
    assert_eq!(status, 201, "{buyer_member}");
    assert_eq!(buyer_member["member"]["role"], "buyer");

    let (status, invite) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/members"),
        &admin(&shop),
        Some(serde_json::json!({ "email": "pending@example.com", "role": "buyer" })),
    )
    .await;
    assert_eq!(status, 201, "{invite}");
    assert_eq!(invite["invitation"]["status"], "pending");

    let (status, tax) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/tax_identifiers"),
        &admin(&shop),
        Some(serde_json::json!({ "kind": "eu_vat", "value": "de 123" })),
    )
    .await;
    assert_eq!(status, 201, "{tax}");
    assert_eq!(tax["value"], "DE123");

    let (status, reason) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/tax_exemption_reasons",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Resale", "code": "RESALE" })),
    )
    .await;
    assert_eq!(status, 201, "{reason}");
    let reason_id = reason["id"].as_str().unwrap().to_string();
    let (status, cert) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/companies/{root_id}/tax_exemption_certificates"),
        &admin(&shop),
        Some(serde_json::json!({
            "tax_exemption_reason_id": reason_id,
            "certificate_number": "RS-1"
        })),
    )
    .await;
    assert_eq!(status, 201, "{cert}");
    assert_eq!(cert["certificate_number"], "RS-1");

    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let cart_id = created["id"].as_str().unwrap();
    let cart_token = created["token"].as_str().unwrap();
    let (status, associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", cart_token.to_string()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{associated}");
    assert_eq!(associated["company_id"].as_str(), Some(root_id.as_str()));

    let (status, named) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", cart_token.to_string()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        Some(serde_json::json!({ "company_id": child_id, "po_number": "PO-9" })),
    )
    .await;
    assert_eq!(status, 200, "{named}");
    assert_eq!(named["company_id"].as_str(), Some(child_id.as_str()));
    assert_eq!(named["po_number"], "PO-9");

    let (status, guest_company) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={root_id}"),
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 404, "{guest_company}");

    let (status, member_company) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={root_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("authorization", format!("Bearer {admin_token}")),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{member_company}");

    let (status, buyer_catalog) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products?company_id={root_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{buyer_catalog}");

    let (status, buyer_cart) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(&shop),
        None,
    )
    .await;
    assert_eq!(status, 201, "{buyer_cart}");
    let buyer_cart_id = buyer_cart["id"].as_str().unwrap().to_string();
    let buyer_cart_token = buyer_cart["token"].as_str().unwrap().to_string();
    let (status, buyer_associated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{buyer_cart_id}/associate"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", buyer_cart_token.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{buyer_associated}");
    assert_eq!(buyer_associated["company_id"].as_str(), Some(root_id.as_str()));

    let (status, product) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Buyer mug",
            "price": { "amount": "12.00", "currency": "USD" },
            "stock": 10
        })),
    )
    .await;
    assert_eq!(status, 201, "{product}");
    let product_id = product["id"].as_str().unwrap().to_string();
    let variant_id = product["default_variant_id"].as_str().unwrap().to_string();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product_id}/activate"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    let catalog = Uuid::now_v7();
    let list = Uuid::now_v7();
    let store_sql = uuid_sql(shop.store_id);
    let now = now_sql();
    exec(
        &shop,
        &format!(
            "INSERT INTO catalogs (id, store_id, name, status, minimum_order_quantity, products_count, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Buyer trade', 'active', 1, 1, {now}, {now})",
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalog_products (id, store_id, catalog_id, product_id, created_at, updated_at) \
             VALUES ({}, {store_sql}, {}, {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(Uuid::parse_str(&product_id).unwrap())
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO price_lists (id, store_id, name, status, catalog_id, created_at, updated_at) \
             VALUES ({}, {store_sql}, 'Buyer list', 'active', {}, {now}, {now})",
            uuid_sql(list),
            uuid_sql(catalog)
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, company_id, created_at, updated_at) \
             VALUES ({}, {store_sql}, {}, 'company', {}, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(catalog),
            uuid_sql(Uuid::parse_str(&root_id).unwrap())
        ),
    )
    .await;
    exec(
        &shop,
        &format!(
            "INSERT INTO prices (id, store_id, variant_id, currency, amount, price_list_id, min_quantity, created_at, updated_at) \
             VALUES ({}, {store_sql}, {}, 'USD', {}, {}, 1, {now}, {now})",
            uuid_sql(Uuid::now_v7()),
            uuid_sql(Uuid::parse_str(&variant_id).unwrap()),
            money_sql("9.00"),
            uuid_sql(list)
        ),
    )
    .await;
    let (status, buyer_priced) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{buyer_cart_id}/items"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", buyer_cart_token.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        Some(serde_json::json!({ "variant_id": variant_id, "quantity": 1 })),
    )
    .await;
    assert_eq!(status, 200, "{buyer_priced}");
    assert_eq!(buyer_priced["items"][0]["price"], "9.00");

    let buyer_member_id = buyer_member["member"]["id"].as_str().unwrap();
    let (status, removed) = call(
        shop.app.clone(),
        "DELETE",
        &format!("/api/v1/admin/companies/{root_id}/members/{buyer_member_id}"),
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 204, "{removed}");
    let (status, stale) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{buyer_cart_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", buyer_cart_token.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        None,
    )
    .await;
    assert_eq!(status, 200, "{stale}");
    assert_eq!(stale["company_id"].as_str(), Some(root_id.as_str()));
    assert_eq!(stale["items"][0]["price"], "12.00");
    let codes: Vec<&str> = stale["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"company_not_purchasable"), "{stale}");
    let (status, blocked) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{buyer_cart_id}/complete"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", buyer_cart_token.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 422, "{blocked}");
    assert_eq!(blocked["error"]["code"], "checkout_incomplete");
    let (status, cleared) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{buyer_cart_id}"),
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("x-ecom-cart-token", buyer_cart_token.clone()),
            ("authorization", format!("Bearer {buyer_token}")),
        ],
        Some(serde_json::json!({ "company_id": null })),
    )
    .await;
    assert_eq!(status, 200, "{cleared}");
    assert!(cleared["company_id"].is_null(), "{cleared}");

    let (status, other_root) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Other" })),
    )
    .await;
    assert_eq!(status, 201, "{other_root}");
    let mut other_parent = other_root["id"].as_str().unwrap().to_string();
    for level in 2..=4 {
        let (status, node) = call(
            shop.app.clone(),
            "POST",
            "/api/v1/admin/companies",
            &admin(&shop),
            Some(serde_json::json!({
                "name": format!("Other{level}"),
                "kind": "division",
                "parent_id": other_parent
            })),
        )
        .await;
        assert_eq!(status, 201, "{node}");
        other_parent = node["id"].as_str().unwrap().to_string();
    }
    let (status, shallow) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Shallow",
            "kind": "division",
            "parent_id": root_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{shallow}");
    let shallow_id = shallow["id"].as_str().unwrap().to_string();
    let (status, moved) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{shallow_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "parent_id": other_parent })),
    )
    .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["depth"], 5);
    let (status, too_deep) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{child_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "parent_id": other_parent })),
    )
    .await;
    assert_eq!(status, 422, "{too_deep}");
    assert_eq!(too_deep["error"]["code"], "company_too_deep");

    let (status, leaf) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Leaf root" })),
    )
    .await;
    assert_eq!(status, 201, "{leaf}");
    let leaf_id = leaf["id"].as_str().unwrap().to_string();
    let (status, nested) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/companies",
        &admin(&shop),
        Some(serde_json::json!({
            "name": "Nested",
            "kind": "company",
            "parent_id": leaf_id
        })),
    )
    .await;
    assert_eq!(status, 201, "{nested}");
    let nested_id = nested["id"].as_str().unwrap().to_string();
    let (status, renamed) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{nested_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "name": "Nested still" })),
    )
    .await;
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(renamed["parent_id"].as_str(), Some(leaf_id.as_str()));
    let (status, detached) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/companies/{nested_id}"),
        &admin(&shop),
        Some(serde_json::json!({ "parent_id": null })),
    )
    .await;
    assert_eq!(status, 200, "{detached}");
    assert!(detached["parent_id"].is_null(), "{detached}");
    assert_eq!(detached["depth"], 1);
    assert_eq!(detached["kind"], "company");

    let token = invite["invitation"]["token"].as_str().unwrap().to_string();
    let invitation_id = invite["invitation"]["id"].as_str().unwrap().to_string();
    exec(
        &shop,
        &format!(
            "UPDATE invitations SET expires_at = {} WHERE store_id = {} AND id = {}",
            yesterday_sql(),
            uuid_sql(shop.store_id),
            uuid_sql(Uuid::parse_str(&invitation_id).unwrap())
        ),
    )
    .await;
    let (pending_token, _) = register(&shop, "pending@example.com").await;
    let (status, expired) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/company_invitations/accept",
        &[
            ("x-ecom-api-key", shop.publishable.clone()),
            ("authorization", format!("Bearer {pending_token}")),
        ],
        Some(serde_json::json!({ "token": token })),
    )
    .await;
    assert_eq!(status, 422, "{expired}");
    assert_eq!(expired["error"]["code"], "invitation_invalid");

    let _ = (shop.db, shop.kernel_db, Uuid::nil());
}
