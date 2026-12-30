use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::{TestDb, seed_two_stores};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    keys: AuthKeys,
    store_id: Uuid,
    staff: String,
    publishable: String,
    app: axum::Router,
}

impl Shop {
    async fn new() -> Self {
        Self::in_country("US").await
    }

    async fn in_country(country: &str) -> Self {
        let test_db = TestDb::new().await;
        let db = Db::new(test_db.db().clone());
        let keys = AuthKeys::generate().expect("keys");
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: issue_setup_token(&db, &keys).await.expect("issue"),
                email: "owner@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Delivery".into(),
                last_name: "Shop".into(),
                store_name: "Delivery".into(),
                country_code: country.into(),
            },
        )
        .await
        .expect("setup");
        let files = std::env::temp_dir().join(format!("ecom-delivery-{}", setup.store_id));
        let plugins = ecom_test_support::fixture_plugins(&db).await;
        let app = build_router(AppState::commerce_with_plugins(
            db.clone(),
            keys.clone(),
            files,
            plugins,
        ));
        Self {
            _db: test_db,
            db,
            keys,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            app,
        }
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let bytes = body
            .map(|value| serde_json::to_vec(&value).unwrap())
            .unwrap_or_default();
        if !bytes.is_empty() {
            builder = builder.header("content-type", "application/json");
        }
        let response = self
            .app
            .clone()
            .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn admin(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        self.call(
            method,
            &format!("/admin{path}"),
            &[("authorization", &bearer), ("x-ecom-store-id", &store)],
            body,
        )
        .await
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, out) = self.admin(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        let key = create_secret_key(&self.db, &self.keys, store, "robot", &scopes)
            .await
            .unwrap();
        format!("Bearer {}", key.plaintext_token)
    }

    async fn as_key(
        &self,
        key: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        self.call(
            method,
            &format!("/admin{path}"),
            &[("authorization", key)],
            body,
        )
        .await
    }

    async fn store(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        if !token.is_empty() {
            headers.push(("x-ecom-cart-token", token));
        }
        self.call(method, &format!("/store{path}"), &headers, body)
            .await
    }

    async fn method(&self, name: &str, zone: Option<&str>, kind: &str, amount: &str) -> String {
        let out = self
            .ok(
                "POST",
                "/delivery_methods",
                Some(json!({
                    "name": name,
                    "fulfillment_type": "shipping",
                    "delivery_zone_id": zone,
                    "calculator": { "kind": kind, "amount": amount },
                    "estimated_transit_business_days_min": 2,
                    "estimated_transit_business_days_max": 4,
                })),
            )
            .await;
        out["id"].as_str().unwrap().into()
    }

    /// A cart with two units of a 10.00 product, addressed to `country`.
    async fn cart(&self, country: &str) -> (String, String, Value) {
        self.cart_in(country, "USD").await
    }

    async fn cart_in(&self, country: &str, currency: &str) -> (String, String, Value) {
        let product = self
            .ok("POST", "/products", Some(json!({"name": "Tote", "stock": 20, "price": {"amount": "10", "currency": currency}})))
            .await;
        let id = product["id"].as_str().unwrap();
        self.ok("POST", &format!("/products/{id}/activate"), Some(json!({})))
            .await;
        let (_, created) = self.store("POST", "/carts", "", Some(json!({}))).await;
        let path = format!("/carts/{}", created["id"].as_str().unwrap());
        let token = created["token"].as_str().unwrap().to_string();
        let (status, out) = self
            .store(
                "POST",
                &format!("{path}/items"),
                &token,
                Some(json!({"variant_id": product["default_variant_id"], "quantity": 2})),
            )
            .await;
        assert_eq!(status, 200, "{out}");
        let (status, out) = self
            .store(
                "PATCH",
                &path,
                &token,
                Some(json!({"email": "buyer@example.com", "shipping_address": {"city": "Austin", "country_code": country}})),
            )
            .await;
        assert_eq!(status, 200, "{out}");
        (path, token, out)
    }
}

fn rate<'a>(cart: &'a Value, name: &str) -> &'a Value {
    cart["fulfillments"][0]["delivery_rates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no {name} rate in {cart}"))
}

#[tokio::test]
async fn list_delivery_profiles() {
    let shop = Shop::new().await;
    let out = shop.ok("GET", "/delivery_profiles", None).await;
    let profiles = out["data"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert!(profiles[0]["id"].is_string());
    assert_eq!(
        (&profiles[0]["kind"], &profiles[0]["is_default"]),
        (&json!("shipping"), &json!(true))
    );
    assert_eq!(
        (&profiles[1]["kind"], &profiles[1]["is_default"]),
        (&json!("digital"), &json!(false))
    );
    for scope in ["read_products", "read_settings"] {
        let key = shop.key(shop.store_id, &[scope]).await;
        let (status, again) = shop.as_key(&key, "GET", "/delivery_profiles", None).await;
        assert_eq!(status, 200, "{again}");
        assert_eq!(again, out);
    }
    let key = shop.key(shop.store_id, &["read_orders"]).await;
    assert_eq!(
        shop.as_key(&key, "GET", "/delivery_profiles", None).await.0,
        403
    );
}

#[tokio::test]
async fn delivery_setup_crud_follows_permissions() {
    let shop = Shop::new().await;
    let (status, zone) = shop
        .admin(
            "POST",
            "/delivery_zones",
            Some(json!({"name": " North ", "members": ["us", "CA", "US"]})),
        )
        .await;
    assert_eq!(status, 201, "{zone}");
    assert_eq!(zone["name"], "North");
    assert_eq!(zone["members"], json!(["CA", "US"]));
    let zone_id = zone["id"].as_str().unwrap();
    let zone_path = format!("/delivery_zones/{zone_id}");
    let (status, out) = shop
        .admin(
            "POST",
            "/delivery_zones",
            Some(json!({"name": "north", "members": ["US"]})),
        )
        .await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("name_taken")));
    let (status, out) = shop
        .admin(
            "POST",
            "/delivery_zones",
            Some(json!({"name": "Bad", "members": ["USA"]})),
        )
        .await;
    assert_eq!(status, 422, "{out}");
    let out = shop
        .ok("PATCH", &zone_path, Some(json!({"members": ["US"]})))
        .await;
    assert_eq!(out["members"], json!(["US"]));
    assert_eq!(shop.ok("GET", &zone_path, None).await, out);
    assert_eq!(
        shop.ok("GET", "/delivery_zones", None).await["data"],
        json!([out])
    );

    let method = shop
        .method("Express", Some(zone_id), "flat_rate", "7.50")
        .await;
    let path = format!("/delivery_methods/{method}");
    let shown = shop.ok("GET", &path, None).await;
    assert_eq!(shown["delivery_zone"]["name"], "North");
    assert_eq!(
        shown["calculator"],
        json!({"kind": "flat_rate", "amount": "7.50", "currency": "USD"})
    );
    let updated = shop.ok("PATCH", &path, Some(json!({"delivery_zone_id": null, "calculator": {"kind": "per_item", "amount": "2"}}))).await;
    assert!(updated["delivery_zone_id"].is_null());
    assert_eq!(updated["calculator"]["kind"], "per_item");
    assert_eq!(updated["estimated_transit_business_days_max"], 4);
    for bad in [
        json!({"name": "X", "calculator": {"kind": "price_sack", "amount": "1"}}),
        json!({"name": "X", "calculator": {"kind": "flat_rate", "amount": "-1"}}),
        json!({"name": "X", "calculator": {"kind": "flat_rate", "amount": "1"}, "estimated_transit_business_days_min": 5, "estimated_transit_business_days_max": 2}),
        json!({"name": "X", "calculator": {"kind": "flat_rate", "amount": "1"}, "fulfillment_type": "digital"}),
    ] {
        let (status, out) = shop
            .admin("POST", "/delivery_methods", Some(bad.clone()))
            .await;
        assert_eq!(status, 422, "{bad}: {out}");
    }
    let methods = shop.ok("GET", "/delivery_methods", None).await;
    let digital = methods["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["fulfillment_type"] == "digital")
        .unwrap();
    assert_eq!(digital["editable"], false);
    let digital_path = format!("/delivery_methods/{}", digital["id"].as_str().unwrap());
    assert_eq!(shop.admin("DELETE", &digital_path, None).await.0, 409);

    let (_, store_digital) = shop
        .store(
            "GET",
            "/delivery_methods?filter[fulfillment_type][eq]=digital",
            "",
            None,
        )
        .await;
    assert_eq!(store_digital["data"].as_array().unwrap().len(), 1);
    let (_, store_all) = shop.store("GET", "/delivery_methods", "", None).await;
    assert!(
        store_all["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["fulfillment_type"] == "shipping")
    );
    let (_, pickup) = shop
        .store(
            "GET",
            "/delivery_methods?filter%5Bfulfillment_type%5D%5Beq%5D=pickup",
            "",
            None,
        )
        .await;
    assert_eq!(pickup["data"], json!([]));

    let reader = shop.key(shop.store_id, &["read_delivery_methods"]).await;
    assert_eq!(
        shop.as_key(&reader, "GET", "/delivery_methods", None)
            .await
            .0,
        200
    );
    assert_eq!(
        shop.as_key(&reader, "GET", "/delivery_zones", None).await.0,
        200
    );
    assert_eq!(shop.as_key(&reader, "DELETE", &path, None).await.0, 403);
    assert_eq!(
        shop.as_key(&reader, "DELETE", &zone_path, None).await.0,
        403
    );
    let settings = shop.key(shop.store_id, &["read_settings"]).await;
    assert_eq!(
        shop.as_key(&settings, "GET", "/delivery_zones", None)
            .await
            .0,
        200
    );
    assert_eq!(
        shop.as_key(&settings, "GET", "/delivery_methods", None)
            .await
            .0,
        403
    );

    shop.ok("PATCH", &path, Some(json!({"delivery_zone_id": zone_id})))
        .await;
    assert_eq!(shop.admin("DELETE", &zone_path, None).await.0, 204);
    assert_eq!(shop.admin("GET", &path, None).await.0, 404);
    let other = shop.method("Other", None, "flat_rate", "1").await;
    assert_eq!(
        shop.admin("DELETE", &format!("/delivery_methods/{other}"), None)
            .await
            .0,
        204
    );
}

#[tokio::test]
async fn other_store_cannot_edit_methods() {
    let shop = Shop::new().await;
    let zone = shop
        .ok(
            "POST",
            "/delivery_zones",
            Some(json!({"name": "Home", "members": ["US"]})),
        )
        .await;
    let zone_id = zone["id"].as_str().unwrap();
    let method = shop
        .method("Express", Some(zone_id), "flat_rate", "5")
        .await;
    let other = seed_two_stores(shop.db.pool()).await.unwrap().store_b;
    let key = shop
        .key(
            other,
            &[
                "read_settings",
                "write_settings",
                "read_delivery_methods",
                "write_delivery_methods",
            ],
        )
        .await;
    for path in [
        format!("/delivery_methods/{method}"),
        format!("/delivery_zones/{zone_id}"),
    ] {
        assert_eq!(shop.as_key(&key, "GET", &path, None).await.0, 404);
        assert_eq!(
            shop.as_key(&key, "PATCH", &path, Some(json!({"name": "Taken"})))
                .await
                .0,
            404
        );
        assert_eq!(shop.as_key(&key, "DELETE", &path, None).await.0, 404);
    }
    let (status, out) = shop
        .as_key(&key, "POST", "/delivery_methods", Some(json!({"name": "Borrow", "delivery_zone_id": zone_id, "calculator": {"kind": "flat_rate", "amount": "1"}})))
        .await;
    assert_eq!(status, 422, "{out}");
    assert_eq!(
        shop.as_key(&key, "GET", "/delivery_zones", None).await.1["data"],
        json!([])
    );
    assert_eq!(
        shop.ok("GET", &format!("/delivery_methods/{method}"), None)
            .await["name"],
        "Express"
    );
}

#[tokio::test]
async fn select_rate_replay() {
    let shop = Shop::new().await;
    let zone = shop
        .ok(
            "POST",
            "/delivery_zones",
            Some(json!({"name": "Home", "members": ["US"]})),
        )
        .await;
    let express = shop
        .method("Express", zone["id"].as_str(), "per_item", "3.00")
        .await;
    let (path, token, cart) = shop.cart("US").await;
    let fulfillment = cart["fulfillments"][0]["id"].as_str().unwrap();
    assert!(cart["fulfillments"][0]["selected_delivery_rate_id"].is_null());
    let chosen = rate(&cart, "Express");
    assert_eq!(chosen["cost"], "6.00");
    assert!(chosen["estimated_delivery_date"].is_string());

    let uri = format!("/store{path}/fulfillments/{fulfillment}");
    let headers = [
        ("x-ecom-api-key", shop.publishable.as_str()),
        ("x-ecom-cart-token", token.as_str()),
        ("idempotency-key", "pick"),
    ];
    let body = json!({"selected_delivery_rate_id": chosen["id"]});
    let first = shop.call("PATCH", &uri, &headers, Some(body.clone())).await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first.1["delivery_total"], "6.00");
    assert_eq!(first.1["total"], "26.00");
    assert_eq!(first.1["delivery_method_id"], express.as_str());
    assert_eq!(
        shop.call("PATCH", &uri, &headers, Some(body.clone())).await,
        first
    );

    let (_, read) = shop.store("GET", &path, &token, None).await;
    let selected = read["fulfillments"][0]["delivery_rates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["selected"] == true)
        .count();
    assert_eq!(selected, 1);
    assert_eq!(
        read["fulfillments"][0]["selected_delivery_rate_id"],
        chosen["id"]
    );

    let select = format!("{path}/fulfillments/{fulfillment}");
    let (status, out) = shop
        .store(
            "PATCH",
            &select,
            &token,
            Some(json!({"selected_delivery_rate_id": Uuid::now_v7()})),
        )
        .await;
    assert_eq!(
        (status, &out["error"]["code"]),
        (422, &json!("rate_not_on_fulfillment"))
    );
    let (status, _) = shop
        .store("PATCH", &select, "wrong", Some(body.clone()))
        .await;
    assert_eq!(status, 404);

    // Raising the quantity requotes the per-item rate and keeps the choice.
    let line = cart["items"][0]["id"].as_str().unwrap();
    let (status, out) = shop
        .store(
            "PATCH",
            &format!("{path}/items/{line}"),
            &token,
            Some(json!({"quantity": 3})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["delivery_total"], "9.00");
    assert_eq!(out["total"], "39.00");
    assert_eq!(
        out["fulfillments"][0]["selected_delivery_rate_id"],
        chosen["id"]
    );

    let standard = rate(&out, "Standard")["delivery_method_id"].clone();
    let (_, out) = shop
        .store(
            "PATCH",
            &path,
            &token,
            Some(json!({"delivery_method_id": standard})),
        )
        .await;
    assert_eq!(out["delivery_total"], "0.00");
    assert_eq!(rate(&out, "Standard")["selected"], true);
    let (_, out) = shop
        .store(
            "PATCH",
            &path,
            &token,
            Some(json!({"delivery_method_id": express})),
        )
        .await;
    assert_eq!(out["delivery_total"], "9.00");

    // A changed setup invalidates the open choice until the cart is read again.
    shop.ok(
        "PATCH",
        &format!("/delivery_methods/{express}"),
        Some(json!({"calculator": {"kind": "flat_rate", "amount": "4"}})),
    )
    .await;
    let (status, out) = shop
        .store("PATCH", &select, &token, Some(body.clone()))
        .await;
    assert_eq!(
        (status, &out["error"]["code"]),
        (422, &json!("delivery_unavailable"))
    );
    let (_, out) = shop.store("GET", &path, &token, None).await;
    assert_eq!(out["delivery_total"], "4.00");

    // Leaving the zone drops the choice, and choosing it again is refused.
    let (_, out) = shop
        .store(
            "PATCH",
            &path,
            &token,
            Some(json!({"shipping_address": {"city": "Toronto", "country_code": "CA"}})),
        )
        .await;
    assert!(out["delivery_method_id"].is_null(), "{out}");
    assert_eq!(out["delivery_total"], "0.00");
    let (status, out) = shop
        .store(
            "PATCH",
            &path,
            &token,
            Some(json!({"delivery_method_id": express})),
        )
        .await;
    assert_eq!(
        (status, &out["error"]["code"]),
        (422, &json!("delivery_unavailable"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_rate_choices_keep_one_selection() {
    let shop = std::sync::Arc::new(Shop::new().await);
    shop.method("Express", None, "flat_rate", "8.00").await;
    let (path, token, cart) = shop.cart("US").await;
    let fulfillment = cart["fulfillments"][0]["id"].as_str().unwrap().to_string();
    let mut tasks = Vec::new();
    for name in ["Express", "Standard", "Express", "Standard"] {
        let (shop, token) = (shop.clone(), token.clone());
        let uri = format!("{path}/fulfillments/{fulfillment}");
        let body = json!({"selected_delivery_rate_id": rate(&cart, name)["id"]});
        tasks.push(tokio::spawn(async move {
            shop.store("PATCH", &uri, &token, Some(body)).await
        }));
    }
    for task in tasks {
        let (status, out) = task.await.unwrap();
        assert_eq!(status, 200, "{out}");
    }
    let (_, out) = shop.store("GET", &path, &token, None).await;
    let f = &out["fulfillments"][0];
    let chosen: Vec<_> = f["delivery_rates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["selected"] == true)
        .collect();
    assert_eq!(chosen.len(), 1);
    assert_eq!(out["delivery_total"], chosen[0]["cost"]);
    assert_eq!(out["delivery_method_id"], chosen[0]["delivery_method_id"]);

    let (status, paid) = shop
        .store("POST", &format!("{path}/payments"), &token, Some(json!({})))
        .await;
    assert_eq!(status, 201, "{paid}");
    assert_eq!(paid["amount"], out["total"]);
    let (status, done) = shop
        .store(
            "POST",
            &format!("{path}/complete"),
            &token,
            Some(json!({"expected_total": out["total"]})),
        )
        .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["order"]["delivery_total"], out["delivery_total"]);
}

#[tokio::test]
async fn currencies_without_decimals_offer_configured_rates() {
    let shop = Shop::in_country("JP").await;
    let methods = shop.ok("GET", "/delivery_methods", None).await;
    let standard = &methods["data"][0];
    assert_eq!(
        standard["calculator"],
        json!({"kind": "flat_rate", "amount": "0", "currency": "JPY"})
    );
    let path = format!("/delivery_methods/{}", standard["id"].as_str().unwrap());
    shop.ok(
        "PATCH",
        &path,
        Some(json!({"calculator": standard["calculator"]})),
    )
    .await;

    let express = shop.method("Express", None, "flat_rate", "500").await;
    let path = format!("/delivery_methods/{express}");
    let shown = shop.ok("GET", &path, None).await;
    assert_eq!(shown["calculator"]["amount"], "500");
    shop.ok(
        "PATCH",
        &path,
        Some(json!({"calculator": shown["calculator"]})),
    )
    .await;

    let (cart_path, token, cart) = shop.cart_in("JP", "JPY").await;
    assert_eq!(cart["currency"], "JPY");
    assert_eq!(rate(&cart, "Express")["cost"], "500.00");
    let (status, out) = shop
        .store(
            "PATCH",
            &cart_path,
            &token,
            Some(json!({"delivery_method_id": express})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["delivery_total"], "500");
    assert_eq!(out["total"], "520");
}

#[tokio::test]
async fn rates_that_overflow_the_total_are_left_out() {
    let shop = Shop::new().await;
    let huge = shop
        .method("Huge", None, "flat_rate", "922337203685477.00")
        .await;
    let (path, token, cart) = shop.cart("US").await;
    let rates = cart["fulfillments"][0]["delivery_rates"]
        .as_array()
        .unwrap();
    assert!(rates.iter().all(|r| r["name"] != "Huge"), "{cart}");
    let (status, out) = shop
        .store(
            "PATCH",
            &path,
            &token,
            Some(json!({"delivery_method_id": huge})),
        )
        .await;
    assert_eq!(
        (status, &out["error"]["code"]),
        (422, &json!("delivery_unavailable"))
    );
    let (status, out) = shop.store("GET", &path, &token, None).await;
    assert_eq!(status, 200, "{out}");
    assert!(out["delivery_method_id"].is_null());
}

#[tokio::test]
async fn associating_a_cart_refreshes_its_delivery_quote() {
    let shop = Shop::new().await;
    let express = shop.method("Express", None, "flat_rate", "5.00").await;
    let (path, token, _) = shop.cart("US").await;
    shop.store(
        "PATCH",
        &path,
        &token,
        Some(json!({"delivery_method_id": express})),
    )
    .await;
    shop.ok(
        "PATCH",
        &format!("/delivery_methods/{express}"),
        Some(json!({"calculator": {"kind": "flat_rate", "amount": "7.00"}})),
    )
    .await;
    let (status, customer) = shop
        .store(
            "POST",
            "/auth/register",
            "",
            Some(json!({"email": "buyer@example.com", "password": "correct-horse"})),
        )
        .await;
    assert_eq!(status, 201, "{customer}");
    let bearer = format!("Bearer {}", customer["access_token"].as_str().unwrap());
    let (status, out) = shop
        .call(
            "POST",
            &format!("/store{path}/associate"),
            &[
                ("x-ecom-api-key", &shop.publishable),
                ("x-ecom-cart-token", &token),
                ("authorization", &bearer),
            ],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["delivery_total"], "7.00");
    assert_eq!(rate(&out, "Express")["cost"], "7.00");
    assert!(
        !out["requirements"]
            .to_string()
            .contains("delivery_unavailable"),
        "{out}"
    );
}

impl Shop {
    async fn pickup_spot(&self, name: &str, variant: &Value, count: i32) -> String {
        let spot = self
            .ok("POST", "/stock_locations", Some(json!({"name": name, "kind": "store", "city": "Austin", "country_code": "US", "pickup_enabled": true, "pickup_instructions": "Front desk"})))
            .await;
        let id = spot["id"].as_str().unwrap().to_string();
        self.ok("POST", "/stock_levels/bulk_upsert", Some(json!({"stock_levels": [{"variant_id": variant, "stock_location_id": id, "count_on_hand": count}]})))
            .await;
        id
    }

    async fn pickup_method(&self, spots: &[&str], amount: &str) -> String {
        let out = self
            .ok("POST", "/delivery_methods", Some(json!({
                "name": "Collect",
                "fulfillment_type": "pickup",
                "calculator": {"kind": "flat_rate", "amount": amount},
                "stock_location_ids": spots,
            })))
            .await;
        assert_eq!(out["fulfillment_type"], "pickup");
        assert_eq!(out["stock_location_ids"].as_array().unwrap().len(), spots.len());
        out["id"].as_str().unwrap().into()
    }

    async fn on(&self, token: &str, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.store(method, path, token, Some(body)).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }
}

#[tokio::test]
async fn pickup_without_address() {
    let shop = Shop::in_country("JP").await;
    let product = shop.ok("POST", "/products", Some(json!({"name": "Tote", "stock": 5, "price": {"amount": "100", "currency": "JPY"}}))).await;
    shop.ok("POST", &format!("/products/{}/activate", product["id"].as_str().unwrap()), Some(json!({}))).await;
    let variant = &product["default_variant_id"];
    let full = shop.pickup_spot("Full", variant, 4).await;
    let short = shop.pickup_spot("Short", variant, 1).await;

    let bad = json!({"name": "X", "fulfillment_type": "pickup", "calculator": {"kind": "flat_rate", "amount": "0"}});
    assert_eq!(shop.admin("POST", "/delivery_methods", Some(bad)).await.0, 422);
    let bad = json!({"name": "X", "calculator": {"kind": "flat_rate", "amount": "0"}, "stock_location_ids": [full]});
    assert_eq!(shop.admin("POST", "/delivery_methods", Some(bad)).await.0, 422);
    let method = shop.pickup_method(&[&full, &short], "50").await;
    let (_, listed) = shop.store("GET", "/delivery_methods?filter[fulfillment_type][eq]=pickup", "", None).await;
    assert_eq!(listed["data"][0]["id"], method.as_str());

    let (_, created) = shop.store("POST", "/carts", "", Some(json!({}))).await;
    let cart_id = created["id"].as_str().unwrap();
    let path = format!("/carts/{cart_id}");
    let token = created["token"].as_str().unwrap();
    shop.on(token, "POST", &format!("{path}/items"), json!({"variant_id": variant, "quantity": 2})).await;

    let spots = format!("/delivery_methods/{method}/pickup_locations");
    assert_eq!(shop.store("GET", &spots, "", None).await.1["data"].as_array().unwrap().len(), 2);
    let for_cart = format!("{spots}?cart_id={cart_id}");
    assert_eq!(shop.store("GET", &for_cart, "", None).await.0, 404);
    let (status, found) = shop.store("GET", &for_cart, token, None).await;
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["data"].as_array().unwrap().len(), 1);
    assert_eq!(found["data"][0]["id"], full.as_str());
    assert_eq!(found["data"][0]["pickup_instructions"], "Front desk");

    let cart = shop.on(token, "PATCH", &path, json!({"email": "buyer@example.com", "delivery_method_id": method})).await;
    assert_eq!(cart["requirements"][0], json!({"code": "pickup_location_required", "step": "delivery"}));
    let (status, out) = shop.store("PATCH", &path, token, Some(json!({"preferred_stock_location_id": short}))).await;
    assert_eq!(status, 422, "{out}");
    let (status, _) = shop.store("PATCH", &path, token, Some(json!({"preferred_stock_location_id": Uuid::now_v7()}))).await;
    assert_eq!(status, 422);

    let cart = shop.on(token, "PATCH", &path, json!({"preferred_stock_location_id": full})).await;
    assert_eq!(cart["preferred_stock_location_id"], full.as_str());
    assert_eq!(cart["requirements"], json!([{"code": "payment_required", "step": "payment"}]), "{cart}");
    assert_eq!(cart["delivery_total"], "50");
    assert_eq!(cart["fulfillments"][0]["fulfillment_type"], "pickup");
    assert_eq!(cart["fulfillments"][0]["pickup_location"]["name"], "Full");

    shop.on(token, "POST", &format!("{path}/payments"), json!({})).await;
    let order = shop.on(token, "POST", &format!("{path}/complete"), json!({})).await["order"].clone();
    assert!(order["shipping_address"].is_null());
    let f = &order["fulfillments"][0];
    assert_eq!(f["fulfillment_type"], "pickup");
    assert_eq!(f["stock_location_id"], full.as_str());
    assert_eq!(f["pickup_location"]["id"], full.as_str());
    let ready = shop
        .ok("POST", &format!("/orders/{}/fulfillments/{}/fulfill", order["id"].as_str().unwrap(), f["id"].as_str().unwrap()), None)
        .await;
    assert_eq!(ready["status"], "fulfilled");
    let levels = shop.ok("GET", &format!("/stock_levels?filter[stock_location_id][eq]={full}"), None).await;
    let level = levels["data"].as_array().unwrap().iter().find(|l| l["stock_location_id"] == full.as_str()).unwrap();
    assert_eq!(level["count_on_hand"], 2);
}

#[tokio::test]
async fn preferred_stock_location_replay() {
    let shop = Shop::new().await;
    let (path, token, cart) = shop.cart("US").await;
    let variant = cart["items"][0]["variant_id"].clone();
    let a = shop.pickup_spot("A", &variant, 10).await;
    let b = shop.pickup_spot("B", &variant, 10).await;
    let method = shop.pickup_method(&[&a, &b], "0").await;

    // A pickup method chosen on an addressed cart waits for its location.
    let waiting = shop.on(&token, "PATCH", &path, json!({"delivery_method_id": method})).await;
    assert_eq!(waiting["delivery_method_id"], method.as_str());
    assert_eq!(waiting["requirements"][0]["code"], "pickup_location_required");

    let headers = [("x-ecom-api-key", shop.publishable.as_str()), ("x-ecom-cart-token", token.as_str()), ("idempotency-key", "spot")];
    let pick = json!({"preferred_stock_location_id": a});
    let (status, first) = shop.call("PATCH", &format!("/store{path}"), &headers, Some(pick.clone())).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(shop.call("PATCH", &format!("/store{path}"), &headers, Some(pick.clone())).await.1, first);
    let again = shop.on(&token, "PATCH", &path, pick).await;
    assert_eq!(again["preferred_stock_location_id"], a.as_str());
    assert_eq!(again["fulfillments"].as_array().unwrap().len(), 1);
    assert_eq!(again["delivery_method_id"], method.as_str());

    let f = &again["fulfillments"][0];
    let choose = format!("{path}/fulfillments/{}", f["id"].as_str().unwrap());
    let body = json!({"pickup_location_id": b, "selected_delivery_rate_id": f["delivery_rates"][0]["id"]});
    for _ in 0..2 {
        let moved = shop.on(&token, "PATCH", &choose, body.clone()).await;
        assert_eq!(moved["preferred_stock_location_id"], b.as_str());
        assert_eq!(moved["fulfillments"][0]["id"], f["id"]);
        assert_eq!(moved["fulfillments"][0]["pickup_location"]["id"], b.as_str());
        assert_eq!(moved["delivery_method_id"], method.as_str());
    }
    assert_eq!(shop.store("PATCH", &choose, &token, Some(json!({}))).await.0, 422);

    let back = shop.on(&token, "PATCH", &path, json!({"preferred_stock_location_id": null})).await;
    assert!(back["preferred_stock_location_id"].is_null());
    assert_eq!(back["fulfillments"][0]["fulfillment_type"], "shipping");
    assert!(back["delivery_method_id"].is_null());

    let edited = shop.ok("PATCH", &format!("/delivery_methods/{method}"), Some(json!({"stock_location_ids": [a]}))).await;
    assert_eq!(edited["stock_location_ids"], json!([a]));
    let (status, out) = shop.store("PATCH", &path, &token, Some(json!({"delivery_method_id": method, "preferred_stock_location_id": b}))).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("delivery_unavailable")));
}

#[tokio::test]
async fn pickup_only_stock_can_be_bought() {
    let shop = Shop::new().await;
    let product = shop.ok("POST", "/products", Some(json!({"name": "Kettle", "stock": 0, "price": {"amount": "20", "currency": "USD"}}))).await;
    let pid = product["id"].as_str().unwrap();
    shop.ok("POST", &format!("/products/{pid}/activate"), Some(json!({}))).await;
    let variant = &product["default_variant_id"];
    let spot = shop.pickup_spot("Shop", variant, 3).await;
    let shown = format!("/products/{pid}");
    // A location no pickup method offers sells nothing.
    assert_eq!(shop.store("GET", &shown, "", None).await.1["in_stock"], false);
    let method = shop.pickup_method(&[&spot], "0").await;
    let (_, seen) = shop.store("GET", &shown, "", None).await;
    assert_eq!(seen["in_stock"], true, "{seen}");
    assert_eq!(seen["variants"][0]["purchasable"], true);
    let staff = shop.ok("GET", &shown, None).await;
    assert_eq!(staff["variants"][0]["stock"], 0);
    assert_eq!(staff["variants"][0]["available_stock"], 0);
    assert_eq!(staff["variants"][0]["in_stock"], false);
    assert_eq!(staff["variants"][0]["purchasable"], false);
    assert_eq!(staff["purchasable"], false);

    let (_, created) = shop.store("POST", "/carts", "", Some(json!({}))).await;
    let path = format!("/carts/{}", created["id"].as_str().unwrap());
    let token = created["token"].as_str().unwrap();
    let items = format!("{path}/items");
    let (status, out) = shop.store("POST", &items, token, Some(json!({"variant_id": variant, "quantity": 4}))).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("out_of_stock")), "{out}");
    let cart = shop.on(token, "POST", &items, json!({"variant_id": variant, "quantity": 1})).await;
    let line = format!("{items}/{}", cart["items"][0]["id"].as_str().unwrap());
    let cart = shop.on(token, "PATCH", &path, json!({"email": "buyer@example.com"})).await;
    assert!(!cart["requirements"].to_string().contains("out_of_stock"), "{cart}");
    shop.on(token, "PATCH", &line, json!({"quantity": 2})).await;
    shop.on(token, "POST", &items, json!({"variant_id": variant, "quantity": 1})).await;

    // Shipping still draws on the default location.
    let (status, out) = shop.store("PATCH", &path, token, Some(json!({"shipping_address": {"city": "Austin", "country_code": "US"}}))).await;
    assert_eq!(status, 422, "{out}");

    let cart = shop.on(token, "PATCH", &path, json!({"delivery_method_id": method, "preferred_stock_location_id": spot})).await;
    assert_eq!(cart["requirements"], json!([{"code": "payment_required", "step": "payment"}]), "{cart}");
    shop.on(token, "POST", &format!("{path}/payments"), json!({})).await;
    let order = shop.on(token, "POST", &format!("{path}/complete"), json!({})).await["order"].clone();
    assert_eq!(order["fulfillments"][0]["stock_location_id"], spot.as_str());
    assert_eq!(shop.store("GET", &shown, "", None).await.1["in_stock"], false);
}

#[tokio::test]
async fn pickup_stock_policy_is_local_only() {
    let shop = Shop::new().await;
    let spot = shop.ok("POST", "/stock_locations", Some(json!({"name": "Shop", "city": "Austin", "pickup_enabled": true}))).await;
    assert_eq!(spot["pickup_stock_policy"], "local");
    let path = format!("/stock_locations/{}", spot["id"].as_str().unwrap());
    assert_eq!(shop.admin("PATCH", &path, Some(json!({"pickup_stock_policy": "any"}))).await.0, 422);
    assert_eq!(shop.admin("POST", "/stock_locations", Some(json!({"name": "Other", "pickup_stock_policy": "any"}))).await.0, 422);
    assert_eq!(shop.ok("PATCH", &path, Some(json!({"pickup_stock_policy": "local"}))).await["pickup_stock_policy"], "local");
}
