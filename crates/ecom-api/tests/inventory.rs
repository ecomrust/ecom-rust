use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    token: String,
    app: axum::Router,
    files: std::path::PathBuf,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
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
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "In".into(),
            last_name: "Ventory".into(),
            store_name: "Stock Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
    let state = AppState::commerce(db, keys, files.clone());
    Shop {
        _db: test_db,
        app: build_router(state.clone()),
        state,
        store_id: setup.store_id,
        token: setup.access_token,
        files,
    }
}

async fn send(
    app: &axum::Router,
    token: &str,
    store: Uuid,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(format!("/api/v1/admin{path}"))
        .header("authorization", format!("Bearer {token}"))
        .header("x-ecom-store-id", store.to_string())
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    let payload = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let response = app
        .clone()
        .oneshot(builder.body(axum::body::Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn id(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

fn rows(value: &Value) -> &Vec<Value> {
    value["data"].as_array().expect("data")
}

impl Shop {
    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        send(
            &self.app,
            &self.token,
            self.store_id,
            method,
            path,
            None,
            body,
        )
        .await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, json) = self.call(method, path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {json}"
        );
        json
    }

    async fn get(&self, path: &str) -> Value {
        self.ok("GET", path, Value::Null).await
    }

    async fn variant(&self, name: &str, sku: &str, stock: i32) -> String {
        let product = self
            .ok(
                "POST",
                "/products",
                json!({"name": name, "sku": sku, "price": {"amount": "10.00"}, "stock": stock}),
            )
            .await;
        product["default_variant_id"].as_str().unwrap().to_string()
    }

    async fn level_of(&self, variant: &str) -> Value {
        let levels = self.get("/stock_levels").await;
        rows(&levels)
            .iter()
            .find(|l| l["variant_id"] == variant)
            .expect("level")
            .clone()
    }

    async fn movements(&self, level: &str) -> Vec<Value> {
        rows(
            &self
                .get(&format!(
                    "/stock_movements?filter[stock_level_id][eq]={level}"
                ))
                .await,
        )
        .clone()
    }

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(&self.state.db, &self.state.keys, store, "test", &scopes)
            .await
            .expect("secret key")
            .plaintext_token
    }
}

#[tokio::test]
async fn adjust_level_writes_movement() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 5).await;
    let level = shop.level_of(&variant).await;
    assert_eq!(level["variant_name"], "Tee");
    assert_eq!(level["variant_sku"], "TEE-1");
    assert_eq!(level["stock_location_name"], "Stock Store");
    assert_eq!(level["available_count"], 5);
    let lid = id(&level);
    let path = format!("/stock_levels/{lid}");

    let updated = shop
        .ok(
            "PATCH",
            &path,
            json!({"adjustment": -2, "reason": "  damaged "}),
        )
        .await;
    assert_eq!(updated["count_on_hand"], 3);
    let updated = shop
        .ok(
            "PATCH",
            &path,
            json!({"count_on_hand": 10, "reason": "recount"}),
        )
        .await;
    assert_eq!(updated["count_on_hand"], 10);
    let moves = shop.movements(&lid).await;
    let seen: Vec<_> = moves
        .iter()
        .map(|m| {
            (
                m["kind"].as_str().unwrap(),
                m["quantity"].as_i64().unwrap(),
                m["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("adjusted", 7, "recount"),
            ("adjusted", -2, "damaged"),
            ("adjusted", 5, "manual_adjustment")
        ]
    );
    assert!(moves[0]["created_at"].as_str().unwrap().ends_with('Z'));

    for (body, code) in [
        (json!({"adjustment": -11}), "negative_stock"),
        (json!({"count_on_hand": -1}), "negative_stock"),
        (
            json!({"adjustment": 1, "count_on_hand": 2}),
            "conflicting_correction",
        ),
        (json!({"adjustment": i32::MAX}), "quantity_overflow"),
        (json!({"adjustment": 1.5}), "validation_error"),
    ] {
        let (status, err) = shop.call("PATCH", &path, body).await;
        assert_eq!(
            (status, err["error"]["code"].as_str()),
            (422, Some(code)),
            "{err}"
        );
    }
    assert_eq!(shop.get(&path).await["count_on_hand"], 10);
    assert_eq!(shop.movements(&lid).await.len(), 3);

    let page = shop
        .get(&format!(
            "/stock_movements?filter[stock_level_id][eq]={lid}&limit=2"
        ))
        .await;
    assert_eq!(page["meta"]["has_more"], true);
    let cursor = page["meta"]["next_cursor"].as_str().unwrap();
    let rest = shop
        .get(&format!(
            "/stock_movements?filter[stock_level_id][eq]={lid}&limit=2&cursor={cursor}"
        ))
        .await;
    assert_eq!(rows(&rest).len(), 1);
    assert_eq!(rest["meta"]["has_more"], false);

    let (status, _) = shop
        .call(
            "PATCH",
            &format!("/stock_movements/{}", id(&moves[0])),
            json!({}),
        )
        .await;
    assert!(status == 404 || status == 405);

    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(shop.call("GET", &path, Value::Null).await.0, 404);
    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 404);
    assert_eq!(
        shop.movements(&lid).await.len(),
        3,
        "history stays readable"
    );
}

#[tokio::test]
async fn adjust_replay_is_idempotent() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 5).await;
    let level = shop.level_of(&variant).await;
    let lid = id(&level);
    let path = format!("/stock_levels/{lid}");
    let body = json!({"adjustment": 3});
    let first = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "PATCH",
        &path,
        Some("adjust-1"),
        body.clone(),
    )
    .await;
    let again = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "PATCH",
        &path,
        Some("adjust-1"),
        body,
    )
    .await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first, again);
    assert_eq!(shop.get(&path).await["count_on_hand"], 8);
    assert_eq!(shop.movements(&lid).await.len(), 2);

    let bulk = json!({"stock_levels": [{
        "variant_id": variant,
        "stock_location_id": level["stock_location_id"],
        "adjustment": 2,
    }]});
    let path = "/stock_levels/bulk_upsert";
    let first = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "POST",
        path,
        Some("bulk-1"),
        bulk.clone(),
    )
    .await;
    let again = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "POST",
        path,
        Some("bulk-1"),
        bulk,
    )
    .await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first, again);
    assert_eq!(shop.level_of(&variant).await["count_on_hand"], 10);
    assert_eq!(shop.movements(&lid).await.len(), 3);
}

#[tokio::test]
async fn locations_and_bulk_levels_round_trip() {
    let shop = shop().await;
    let tee = shop.variant("Tee", "TEE-1", 5).await;
    let hat = shop.variant("Hat", "HAT-1", 2).await;
    let (status, east) = shop
        .call(
            "POST",
            "/stock_locations",
            json!({
                "name": "  East   Depot ", "kind": "store", "city": "Pune", "country_code": "in",
                "pickup_enabled": true, "pickup_instructions": "Ring twice",
            }),
        )
        .await;
    assert_eq!(status, 201, "{east}");
    assert_eq!(east["name"], "East Depot");
    assert_eq!(east["country_code"], "IN");
    assert_eq!(east["is_default"], false);
    let eid = id(&east);
    let path = format!("/stock_locations/{eid}");
    let (status, err) = shop
        .call("POST", "/stock_locations", json!({"name": "east depot"}))
        .await;
    assert_eq!(
        (status, err["error"]["code"].as_str()),
        (409, Some("name_taken"))
    );
    let (status, err) = shop
        .call("POST", "/stock_locations", json!({"name": " "}))
        .await;
    assert_eq!(status, 422);
    assert!(err["error"]["fields"]["name"].is_array());

    let patched = shop
        .ok("PATCH", &path, json!({"city": null, "active": false}))
        .await;
    assert_eq!(patched["city"], Value::Null);
    assert_eq!(patched["active"], false);
    assert_eq!(patched["pickup_enabled"], true);
    assert_eq!(shop.get(&path).await["name"], "East Depot");
    assert_eq!(
        rows(
            &shop
                .get("/stock_locations?filter[search][contains]=east")
                .await
        )
        .len(),
        1
    );

    let bulk = json!({"stock_levels": [{"variant_id": tee, "stock_location_id": eid, "count_on_hand": 0}]});
    assert_eq!(
        shop.ok("POST", "/stock_levels/bulk_upsert", bulk.clone())
            .await["stock_level_count"],
        1
    );
    assert_eq!(
        shop.ok("POST", "/stock_levels/bulk_upsert", bulk).await["stock_level_count"],
        0
    );
    let at_east = shop
        .get(&format!(
            "/stock_levels?filter[stock_location_id][eq]={eid}"
        ))
        .await;
    assert_eq!(rows(&at_east).len(), 1);
    assert_eq!(rows(&at_east)[0]["stock_location_name"], "East Depot");
    assert_eq!(
        rows(
            &shop
                .get("/stock_levels?filter[search][contains]=hat-")
                .await
        )
        .len(),
        1
    );

    let first = shop.get("/stock_levels?limit=2").await;
    assert_eq!(rows(&first).len(), 2);
    let cursor = first["meta"]["next_cursor"].as_str().unwrap();
    let second = shop
        .get(&format!("/stock_levels?limit=2&cursor={cursor}"))
        .await;
    assert_eq!(rows(&second).len(), 1);
    assert_eq!(second["meta"]["next_cursor"], Value::Null);
    assert_eq!(
        shop.call("GET", "/stock_levels?limit=0", Value::Null)
            .await
            .0,
        422
    );

    let picks = shop.get("/variants?filter[search][contains]=HAT").await;
    assert_eq!(rows(&picks).len(), 1);
    assert_eq!(rows(&picks)[0]["id"], hat.as_str());
    assert_eq!(rows(&picks)[0]["product_name"], "Hat");
    assert!(rows(&picks)[0]["options_text"].is_string());

    let level = shop.level_of(&hat).await;
    let lid = Uuid::parse_str(&id(&level)).unwrap();
    let tx = shop
        .state
        .db
        .begin(&TenantContext::new(shop.store_id, "test"))
        .await
        .unwrap();
    let lit = |v: Uuid| match tx.dialect() {
        Dialect::Postgres => format!("'{v}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", v.simple()),
    };
    let (now, later) = match tx.dialect() {
        Dialect::Postgres => ("now()", "now() + interval '5 minutes'"),
        Dialect::Sqlite => ("datetime('now')", "datetime('now', '+5 minutes')"),
    };
    let cart = Uuid::now_v7();
    tx.conn()
        .execute_unprepared(&format!(
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, cart_id, quantity, \
             expires_at, created_at, updated_at) VALUES ({}, {}, {}, {}, {}, 1, {later}, {now}, {now})",
            lit(Uuid::now_v7()), lit(shop.store_id), lit(lid), lit(Uuid::now_v7()), lit(cart)
        ))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let held = shop
        .get(&format!(
            "/stock_reservations?filter[stock_level_id][eq]={lid}"
        ))
        .await;
    assert_eq!(rows(&held)[0]["cart_id"], cart.to_string());
    assert_eq!(rows(&held)[0]["active"], true);
    let other = id(&rows(&at_east)[0]);
    assert!(
        rows(
            &shop
                .get(&format!(
                    "/stock_reservations?filter[stock_level_id][eq]={other}"
                ))
                .await
        )
        .is_empty()
    );

    let default = id(&rows(&shop.get("/stock_locations").await)[0]);
    let (status, err) = shop
        .call(
            "DELETE",
            &format!("/stock_locations/{default}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        (status, err["error"]["code"].as_str()),
        (409, Some("default_location"))
    );
    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(
        shop.call("GET", &format!("/stock_levels/{other}"), Value::Null)
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn inventory_routes_require_their_permissions() {
    let shop = shop().await;
    let reader = shop.key(shop.store_id, &["read_stock"]).await;
    let as_reader = |method: &'static str, path: String| {
        let (app, reader, store) = (shop.app.clone(), reader.clone(), shop.store_id);
        async move {
            send(&app, &reader, store, method, &path, None, json!({}))
                .await
                .0
        }
    };
    assert_eq!(as_reader("GET", "/stock_levels".into()).await, 200);
    let any = Uuid::now_v7();
    for (method, path) in [
        ("GET", "/variants".to_string()),
        ("POST", "/stock_locations".to_string()),
        ("PATCH", format!("/stock_locations/{any}")),
        ("DELETE", format!("/stock_locations/{any}")),
        ("POST", "/stock_levels/bulk_upsert".to_string()),
        ("PATCH", format!("/stock_levels/{any}")),
        ("DELETE", format!("/stock_levels/{any}")),
        ("POST", format!("/stock_levels/recount")),
        ("DELETE", format!("/stock_reservations/{any}")),
        ("POST", format!("/stock_transfers")),
        ("PATCH", format!("/stock_transfers/{any}")),
        ("DELETE", format!("/stock_transfers/{any}")),
        ("POST", format!("/stock_transfers/{any}/mark_in_transit")),
        ("POST", format!("/stock_transfers/{any}/stock_receipts")),
        ("POST", format!("/stock_transfers/{any}/close")),
        ("POST", format!("/stock_transfers/{any}/cancel")),
    ] {
        assert_eq!(
            as_reader(method, path.clone()).await,
            403,
            "{method} {path}"
        );
    }
    let writer = shop.key(shop.store_id, &["write_stock"]).await;
    let (status, _) = send(
        &shop.app,
        &writer,
        shop.store_id,
        "POST",
        "/stock_locations",
        None,
        json!({"name": "X"}),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn other_store_cannot_read_levels() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 5).await;
    let level = shop.level_of(&variant).await;
    let lid = id(&level);
    let loc = level["stock_location_id"].as_str().unwrap().to_string();

    let other = Uuid::now_v7();
    let mut tx = shop
        .state
        .db
        .begin(&TenantContext::new(other, "system:test"))
        .await
        .unwrap();
    ecom_stores::create_store(
        &mut tx,
        ecom_stores::NewStore {
            id: other,
            name: "Other".into(),
            country_code: "US".into(),
            currency: None,
            locale: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let key = shop
        .key(
            other,
            &[
                "read_stock",
                "write_stock",
                "write_settings",
                "read_products",
            ],
        )
        .await;
    let call = |method: &'static str, path: String, body: Value| {
        let (app, key) = (shop.app.clone(), key.clone());
        async move { send(&app, &key, other, method, &path, None, body).await }
    };
    for path in [
        "/stock_levels".to_string(),
        "/stock_locations".to_string(),
        "/variants".to_string(),
        format!("/stock_movements?filter[stock_level_id][eq]={lid}"),
        format!("/stock_reservations?filter[stock_level_id][eq]={lid}"),
    ] {
        let (status, body) = call("GET", path.clone(), Value::Null).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(rows(&body).is_empty(), "{path}: {body}");
    }
    for (method, path) in [
        ("GET", format!("/stock_levels/{lid}")),
        ("PATCH", format!("/stock_levels/{lid}")),
        ("DELETE", format!("/stock_levels/{lid}")),
        ("GET", format!("/stock_locations/{loc}")),
        ("PATCH", format!("/stock_locations/{loc}")),
        ("DELETE", format!("/stock_locations/{loc}")),
    ] {
        let body = if method == "PATCH" {
            json!({})
        } else {
            Value::Null
        };
        let (status, err) = call(method, path.clone(), body).await;
        assert_eq!(status, 404, "{method} {path}: {err}");
    }
    let annex = shop
        .ok("POST", "/stock_locations", json!({"name": "Annex"}))
        .await;
    let transfer = shop
        .ok(
            "POST",
            "/stock_transfers",
            json!({"source_location_id": loc, "destination_location_id": id(&annex)}),
        )
        .await;
    let tpath = format!("/stock_transfers/{}", id(&transfer));
    assert!(rows(&call("GET", "/stock_transfers".into(), Value::Null).await.1).is_empty());
    for (method, suffix, body) in [
        ("GET", "", Value::Null),
        ("PATCH", "", json!({})),
        ("DELETE", "", Value::Null),
        ("POST", "/mark_in_transit", Value::Null),
        ("POST", "/stock_receipts", Value::Null),
        ("POST", "/close", Value::Null),
        ("POST", "/cancel", Value::Null),
    ] {
        let (status, err) = call(method, format!("{tpath}{suffix}"), body).await;
        assert_eq!(status, 404, "{method} {suffix}: {err}");
    }
    let (_, mine) = call("POST", "/stock_locations".into(), json!({"name": "Mine"})).await;
    for location in [loc.clone(), id(&mine)] {
        let bulk = json!({"stock_levels": [{"variant_id": variant, "stock_location_id": location, "count_on_hand": 1}]});
        let (status, err) = call("POST", "/stock_levels/bulk_upsert".into(), bulk).await;
        assert_eq!(status, 404, "{err}");
    }
    assert_eq!(shop.level_of(&variant).await["count_on_hand"], 5);
}

#[tokio::test]
async fn inventory_writes_mark_their_idempotency_claim_committed() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 5).await;
    let level = shop.level_of(&variant).await;
    let lid = id(&level);
    let owner = sea_orm::Database::connect(shop._db.owner_url())
        .await
        .unwrap();
    let trigger = match ecom_test_support::test_dialect() {
        Dialect::Postgres => {
            "CREATE FUNCTION keep_committed() RETURNS trigger AS $$ BEGIN \
             RAISE EXCEPTION 'claim was not committed'; END $$ LANGUAGE plpgsql; \
             CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys FOR EACH ROW \
             WHEN (NEW.status = 'completed' AND OLD.status = 'in_progress') \
             EXECUTE FUNCTION keep_committed();"
        }
        Dialect::Sqlite => {
            "CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys \
             WHEN NEW.status = 'completed' AND OLD.status = 'in_progress' \
             BEGIN SELECT RAISE(ABORT, 'claim was not committed'); END;"
        }
    };
    owner.execute_unprepared(trigger).await.unwrap();
    owner.close().await.unwrap();

    let keyed = |method: &'static str, path: String, key: &'static str, body: Value| {
        let (app, token, store) = (shop.app.clone(), shop.token.clone(), shop.store_id);
        async move {
            let (status, body) = send(&app, &token, store, method, &path, Some(key), body).await;
            assert!(
                (200..300).contains(&status),
                "{method} {path}: {status} {body}"
            );
            body
        }
    };
    let created = keyed(
        "POST",
        "/stock_locations".into(),
        "k1",
        json!({"name": "Annex"}),
    )
    .await;
    let loc = format!("/stock_locations/{}", id(&created));
    keyed("PATCH", loc.clone(), "k2", json!({"city": "Pune"})).await;
    keyed(
        "POST",
        "/stock_levels/bulk_upsert".into(),
        "k3",
        json!({"stock_levels": [
            {"variant_id": variant, "stock_location_id": id(&created), "count_on_hand": 2}
        ]}),
    )
    .await;
    keyed(
        "PATCH",
        format!("/stock_levels/{lid}"),
        "k4",
        json!({"adjustment": 1}),
    )
    .await;
    let route = json!({"source_location_id": level["stock_location_id"], "destination_location_id": id(&created)});
    let spare = keyed("POST", "/stock_transfers".into(), "t1", route.clone()).await;
    keyed(
        "DELETE",
        format!("/stock_transfers/{}", id(&spare)),
        "t2",
        Value::Null,
    )
    .await;
    let items = json!({"items": [{"variant_id": variant, "quantity_shipped": 2}]});
    let first = keyed("POST", "/stock_transfers".into(), "t3", route.clone()).await;
    let path = format!("/stock_transfers/{}", id(&first));
    let edited = keyed("PATCH", path.clone(), "t4", items.clone()).await;
    keyed("POST", format!("{path}/mark_in_transit"), "t5", Value::Null).await;
    let line = id(&edited["items"][0]);
    keyed(
        "POST",
        format!("{path}/stock_receipts"),
        "t6",
        json!({"items": [{"line_id": line, "quantity_accepted": 1}]}),
    )
    .await;
    keyed("POST", format!("{path}/close"), "t7", Value::Null).await;
    let second = keyed("POST", "/stock_transfers".into(), "t8", route).await;
    keyed(
        "POST",
        format!("/stock_transfers/{}/cancel", id(&second)),
        "t9",
        Value::Null,
    )
    .await;
    keyed("POST", "/stock_levels/recount".into(), "t10", Value::Null).await;
    keyed(
        "DELETE",
        format!("/stock_reservations/{}", Uuid::now_v7()),
        "t11",
        Value::Null,
    )
    .await;
    keyed("DELETE", format!("/stock_levels/{lid}"), "k5", Value::Null).await;
    keyed("DELETE", loc, "k6", Value::Null).await;

    let tx = shop
        .state
        .db
        .begin(&TenantContext::new(shop.store_id, "test"))
        .await
        .unwrap();
    let done = tx
        .conn()
        .execute_unprepared(
            "UPDATE idempotency_keys SET updated_at = updated_at WHERE status = 'completed'",
        )
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 17);
}

#[tokio::test]
async fn listed_levels_and_variants_carry_their_options() {
    let shop = shop().await;
    let size = shop
        .ok(
            "POST",
            "/option_types",
            json!({"label": "Size", "values": ["S", "M"]}),
        )
        .await;
    let color = shop
        .ok(
            "POST",
            "/option_types",
            json!({"label": "Color", "values": ["Red"]}),
        )
        .await;
    let product = shop
        .ok(
            "POST",
            "/products",
            json!({"name": "Tee", "sku": "TEE-1", "price": {"amount": "10.00"}, "stock": 3}),
        )
        .await;
    let pid = id(&product);
    let vid = id(&product["variants"][0]);
    shop.ok(
        "PATCH",
        &format!("/products/{pid}/variants/{vid}"),
        json!({"options": [
            {"option_type_id": id(&size), "option_value_id": id(&size["values"][0])},
            {"option_type_id": id(&color), "option_value_id": id(&color["values"][0])},
        ]}),
    )
    .await;
    let plain = shop.variant("Hat", "HAT-1", 1).await;

    let variant = Uuid::parse_str(&vid).unwrap();
    let tx = shop
        .state
        .db
        .begin_read(&TenantContext::new(shop.store_id, "test"))
        .await
        .unwrap();
    let expected = shop
        .state
        .kernel
        .ports
        .catalog_domain
        .options_text(&tx, variant)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(expected.contains(", "), "{expected}");

    let level = shop.level_of(&vid).await;
    assert_eq!(level["options_text"], expected.as_str());
    assert_eq!(
        shop.get(&format!("/stock_levels/{}", id(&level))).await["options_text"],
        expected.as_str()
    );
    assert_eq!(shop.level_of(&plain).await["options_text"], "");
    let picks = shop.get("/variants").await;
    let pick = rows(&picks)
        .iter()
        .find(|v| v["id"] == vid.as_str())
        .unwrap();
    assert_eq!(pick["options_text"], expected.as_str());
}

#[tokio::test]
async fn product_stock_follows_the_default_location() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 5).await;
    let level = shop.level_of(&variant).await;
    let annex = shop
        .ok("POST", "/stock_locations", json!({"name": "Annex"}))
        .await;
    shop.ok(
        "POST",
        "/stock_levels/bulk_upsert",
        json!({"stock_levels": [
            {"variant_id": variant, "stock_location_id": id(&annex), "count_on_hand": 10}
        ]}),
    )
    .await;
    let pid = level["product_id"].as_str().unwrap();
    let product = shop.get(&format!("/products/{pid}")).await;
    assert_eq!(product["variants"][0]["stock"], 5);

    let default = level["stock_location_id"].as_str().unwrap();
    let (status, err) = shop
        .call(
            "PATCH",
            &format!("/stock_locations/{default}"),
            json!({"active": false}),
        )
        .await;
    assert_eq!(
        (status, err["error"]["code"].as_str()),
        (409, Some("inactive_default_location"))
    );
}

impl Shop {
    async fn keyed(&self, method: &str, path: &str, key: &str, body: Value) -> (u16, Value) {
        send(
            &self.app,
            &self.token,
            self.store_id,
            method,
            path,
            Some(key),
            body,
        )
        .await
    }

    async fn refused(&self, method: &str, path: &str, body: Value) -> (u16, String) {
        let (status, err) = self.call(method, path, body).await;
        (
            status,
            err["error"]["code"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    }

    async fn sql(&self, sql: &str) {
        let tx = self
            .state
            .db
            .begin(&TenantContext::new(self.store_id, "test"))
            .await
            .unwrap();
        let sql = match tx.dialect() {
            Dialect::Postgres => sql.to_string(),
            Dialect::Sqlite => sql.replace("now()", "datetime('now')"),
        };
        tx.conn().execute_unprepared(&sql).await.unwrap();
        tx.commit().await.unwrap();
    }
}

fn lit(v: impl AsRef<str>) -> String {
    let id = Uuid::parse_str(v.as_ref()).unwrap();
    match ecom_test_support::test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

#[tokio::test]
async fn transfer_routes_round_trip() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 10).await;
    let level = shop.level_of(&variant).await;
    let source = level["stock_location_id"].as_str().unwrap().to_string();
    let annex = id(&shop
        .ok("POST", "/stock_locations", json!({"name": "Annex"}))
        .await);
    let code = |status: u16, code: &str| (status, code.to_string());

    let same = json!({"source_location_id": source, "destination_location_id": source});
    assert_eq!(
        shop.refused("POST", "/stock_transfers", same).await,
        code(422, "same_location")
    );
    let route = json!({"source_location_id": source, "destination_location_id": annex, "reference": "Run 7"});
    let (status, created) = shop.call("POST", "/stock_transfers", route.clone()).await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["status"], "draft");
    assert_eq!(created["editable"], true);
    assert_eq!(created["source_location_name"], "Stock Store");
    assert_eq!(created["destination_location_name"], "Annex");
    let path = format!("/stock_transfers/{}", id(&created));
    let ship = format!("{path}/mark_in_transit");
    assert_eq!(
        shop.refused("POST", &ship, Value::Null).await,
        code(422, "items_required")
    );

    let items = |n: i32| json!({"items": [{"variant_id": variant, "quantity_shipped": n}]});
    shop.ok("PATCH", &path, items(11)).await;
    assert_eq!(
        shop.refused("POST", &ship, Value::Null).await,
        code(422, "insufficient_stock")
    );
    let edited = shop.ok("PATCH", &path, items(6)).await;
    let line = id(&edited["items"][0]);
    assert_eq!(edited["items"][0]["variant_name"], "Tee");
    assert_eq!(edited["items"][0]["variant_sku"], "TEE-1");

    let shipped = shop.keyed("POST", &ship, "ship-1", Value::Null).await;
    assert_eq!(shipped.0, 200, "{}", shipped.1);
    assert_eq!(shipped.1["status"], "in_transit");
    assert_eq!(
        shop.keyed("POST", &ship, "ship-1", Value::Null).await,
        shipped
    );
    assert_eq!(shop.level_of(&variant).await["count_on_hand"], 4);
    assert_eq!(
        shop.movements(&id(&level)).await[0]["stock_transfer_id"],
        id(&created)
    );
    assert_eq!(
        shop.refused("PATCH", &path, items(1)).await,
        code(409, "not_editable")
    );
    assert_eq!(
        shop.refused("DELETE", &path, Value::Null).await,
        code(409, "not_editable")
    );

    let receipts = format!("{path}/stock_receipts");
    let body = json!({"items": [{"line_id": line, "quantity_accepted": 2}]});
    let received = shop.keyed("POST", &receipts, "recv-1", body.clone()).await;
    assert_eq!(received.0, 201, "{}", received.1);
    assert_eq!(received.1["number"], "SR1");
    assert_eq!(received.1["stock_transfer"]["status"], "partially_received");
    assert_eq!(
        shop.keyed("POST", &receipts, "recv-1", body).await,
        received
    );
    let at_annex = format!("/stock_levels?filter[stock_location_id][eq]={annex}");
    let dest = rows(&shop.get(&at_annex).await)[0].clone();
    assert_eq!(
        (
            dest["count_on_hand"].as_i64(),
            dest["incoming_count"].as_i64()
        ),
        (Some(2), Some(4))
    );

    assert_eq!(
        shop.refused(
            "DELETE",
            &format!("/stock_levels/{}", id(&dest)),
            Value::Null
        )
        .await,
        code(409, "incoming_stock")
    );
    let shown = shop.get(&path).await;
    assert_eq!(shown["editable"], false);
    assert_eq!(shown["items"][0]["outstanding"], 4);
    let listed = shop
        .get("/stock_transfers?filter[search][contains]=run%207")
        .await;
    assert_eq!(rows(&listed).len(), 1);
    assert_eq!(rows(&listed)[0]["number"], "T1");

    let cancel = format!("{path}/cancel");
    assert_eq!(
        shop.refused("POST", &cancel, json!({})).await,
        code(422, "in_transit_resolution_required")
    );
    let body = json!({"on_in_transit": "restock", "reason": "wrong depot"});
    let canceled = shop.keyed("POST", &cancel, "cancel-1", body.clone()).await;
    assert_eq!(canceled.0, 200, "{}", canceled.1);
    assert_eq!(canceled.1["status"], "canceled");
    assert_eq!(
        shop.keyed("POST", &cancel, "cancel-1", body).await,
        canceled
    );
    assert_eq!(shop.level_of(&variant).await["count_on_hand"], 8);
    assert_eq!(rows(&shop.get(&at_annex).await)[0]["incoming_count"], 0);

    let spare = shop.ok("POST", "/stock_transfers", route.clone()).await;
    let spare = format!("/stock_transfers/{}", id(&spare));
    assert_eq!(shop.call("DELETE", &spare, Value::Null).await.0, 204);
    assert_eq!(shop.call("GET", &spare, Value::Null).await.0, 404);

    let mut next = route;
    next["items"] = items(3)["items"].clone();
    let next = shop.ok("POST", "/stock_transfers", next).await;
    let path = format!("/stock_transfers/{}", id(&next));
    shop.ok("POST", &format!("{path}/mark_in_transit"), Value::Null)
        .await;
    shop.ok(
        "POST",
        &format!("{path}/stock_receipts"),
        json!({"items": [{"line_id": id(&next["items"][0]), "quantity_accepted": 1}]}),
    )
    .await;
    let closed = shop
        .ok("POST", &format!("{path}/close"), json!({"reason": "short"}))
        .await;
    assert_eq!(closed["status"], "received");
    assert_eq!(closed["closed_short"], true);
    assert_eq!(closed["close_reason"], "short");
}

#[tokio::test]
async fn reservation_release_replay() {
    let shop = shop().await;
    let variant = shop.variant("Tee", "TEE-1", 10).await;
    let level = shop.level_of(&variant).await;
    let lid = id(&level);
    let store = lit(shop.store_id.to_string());
    let later = match ecom_test_support::test_dialect() {
        Dialect::Postgres => "now() + interval '5 minutes'",
        Dialect::Sqlite => "datetime('now', '+5 minutes')",
    };
    let (hold, allocation) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());
    for (rid, owner, quantity) in [(&hold, "cart_id", 3), (&allocation, "order_id", 2)] {
        shop.sql(&format!(
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, {owner}, quantity, \
             expires_at, created_at, updated_at) VALUES ({}, {store}, {}, {}, {}, {quantity}, {later}, now(), now())",
            lit(rid),
            lit(&lid),
            lit(Uuid::now_v7().to_string()),
            lit(Uuid::now_v7().to_string()),
        ))
        .await;
    }
    shop.sql(&format!(
        "UPDATE stock_levels SET reserved_count = 7, incoming_count = 5, allocated_count = 2 WHERE store_id = {store}"
    ))
    .await;

    let rebuilt = shop.ok("POST", "/stock_levels/recount", Value::Null).await;
    assert_eq!(rebuilt["stock_level_count"], 1);
    let now = shop.level_of(&variant).await;
    assert_eq!(now["reserved_count"], 3);
    assert_eq!(now["incoming_count"], 0);
    assert_eq!(now["allocated_count"], 2);
    assert_eq!(
        shop.ok("POST", "/stock_levels/recount", Value::Null).await["stock_level_count"],
        0
    );

    let path = format!("/stock_reservations/{hold}");
    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(shop.level_of(&variant).await["reserved_count"], 0);
    let moves = shop.movements(&lid).await;
    assert_eq!(moves[0]["kind"], "unreserved");
    assert_eq!(moves[0]["quantity"], 3);
    assert_eq!(moves[1]["reason"], "recount");

    let refused = shop
        .refused(
            "DELETE",
            &format!("/stock_reservations/{allocation}"),
            Value::Null,
        )
        .await;
    assert_eq!(refused, (409, "not_editable".to_string()));
    let left = shop.get("/stock_reservations").await;
    assert_eq!(rows(&left).len(), 1);
    assert_eq!(rows(&left)[0]["id"], allocation.as_str());
}
