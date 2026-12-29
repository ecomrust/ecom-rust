use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    token: String,
    publishable: String,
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
            first_name: "Cat".into(),
            last_name: "Alog".into(),
            store_name: "Gap Store".into(),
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
        publishable: setup.publishable_key,
        files,
    }
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(axum::body::Body::from(body)).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

async fn admin_as(
    app: &axum::Router,
    token: &str,
    store: Uuid,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let payload = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let (status, _, bytes) = send(
        app,
        method,
        &format!("/api/v1/admin{path}"),
        &[
            ("authorization", &format!("Bearer {token}")),
            ("x-ecom-store-id", &store.to_string()),
            ("content-type", "application/json"),
        ],
        payload,
    )
    .await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

impl Shop {
    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        admin_as(&self.app, &self.token, self.store_id, method, path, body).await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, json) = self.call(method, path, body).await;
        assert!((200..300).contains(&status), "{method} {path}: {status} {json}");
        json
    }

    async fn product(&self, body: Value) -> Value {
        self.ok("POST", "/products", body).await
    }

    async fn store(&self, path: &str) -> (u16, Value) {
        let (status, _, bytes) = send(
            &self.app,
            "GET",
            &format!("/api/v1/store{path}"),
            &[("x-ecom-api-key", &self.publishable)],
            Vec::new(),
        )
        .await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(&self.state.db, &self.state.keys, store, "test", &scopes)
            .await
            .expect("secret key")
            .plaintext_token
    }

    /// Runs SQL written with `$1` placeholders and returns rows as text columns.
    async fn sql(&self, sql: &str, ids: &[Uuid], column: Option<&str>) -> Vec<String> {
        let ctx = TenantContext::new(self.store_id, "system:test");
        let tx = self.state.db.begin(&ctx).await.unwrap();
        let dialect = tx.dialect();
        let mut text = sql.to_string();
        let mut values: Vec<sea_orm::Value> = Vec::new();
        for (i, id) in std::iter::once(self.store_id).chain(ids.iter().copied()).enumerate() {
            let n = i + 1;
            match dialect {
                Dialect::Postgres => {
                    text = text.replace(&format!("${n}"), &format!("${n}::uuid"));
                    values.push(id.to_string().into());
                }
                Dialect::Sqlite => {
                    text = text.replace(&format!("${n}"), &format!("?{n}"));
                    values.push(id.as_bytes().to_vec().into());
                }
            }
        }
        let backend = match dialect {
            Dialect::Postgres => DatabaseBackend::Postgres,
            Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let stmt = Statement::from_sql_and_values(backend, text, values);
        let out = match column {
            Some(column) => tx
                .conn()
                .query_all_raw(stmt)
                .await
                .unwrap()
                .iter()
                .map(|row| row.try_get::<String>("", column).unwrap())
                .collect(),
            None => {
                tx.conn().execute_raw(stmt).await.unwrap();
                Vec::new()
            }
        };
        tx.commit().await.unwrap();
        out
    }

    async fn events(&self, name: &str) -> usize {
        self.sql(
            &format!("SELECT name FROM outbox_events WHERE store_id = $1 AND name = '{name}'"),
            &[],
            Some("name"),
        )
        .await
        .len()
    }
}

fn id(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

fn uuid(value: &str) -> Uuid {
    Uuid::parse_str(value).unwrap()
}

fn field_error(body: &Value, field: &str) {
    let messages = body["error"]["fields"][field].as_array();
    assert!(
        messages.is_some_and(|m| !m.is_empty() && m.iter().all(Value::is_string)),
        "missing fields.{field}: {body}"
    );
}

fn tee() -> Value {
    json!({"name": "Tee", "sku": "TEE-1", "price": {"amount": "10.00"}, "stock": 3})
}

#[tokio::test]
async fn variant_edit_persists_sku_price_stock_and_options() {
    let shop = shop().await;
    let size = shop
        .ok("POST", "/option_types", json!({"label": "Size", "values": ["S", "M"]}))
        .await;
    let color = shop
        .ok("POST", "/option_types", json!({"label": "Color", "values": ["Red"]}))
        .await;
    let product = shop.product(tee()).await;
    let pid = id(&product);
    let vid = id(&product["variants"][0]);
    let path = format!("/products/{pid}/variants/{vid}");

    let edited = shop
        .ok("PATCH", &path, json!({"sku": "TEE-2", "price": {"amount": "12.00"}, "stock": 7}))
        .await;
    assert_eq!(edited["sku"], "TEE-2");
    assert_eq!(edited["price"]["amount"], "12.00");
    assert_eq!(edited["stock"], 7);
    assert_eq!(edited["available_stock"], 7);
    assert_eq!(edited["in_stock"], true);
    assert_eq!(edited["purchasable"], true);

    let small = id(&size["values"][0]);
    let medium = id(&size["values"][1]);
    shop.ok("PATCH", &path, json!({"options": [{"option_type_id": id(&size), "option_value_id": small}]}))
        .await;
    let swapped = shop
        .ok("PATCH", &path, json!({"options": [{"option_type_id": id(&size), "option_value_id": medium}]}))
        .await;
    assert_eq!(swapped["option_value_ids"], json!([medium]));
    assert_eq!(swapped["sku"], "TEE-2", "omitted keys stay unchanged");

    let (status, _) = shop
        .call("PATCH", &path, json!({"options": [{"option_type_id": id(&size), "option_value_id": id(&color["values"][0])}]}))
        .await;
    assert!((400..500).contains(&status), "foreign option value gave {status}");

    let shown = shop.ok("GET", &format!("/products/{pid}"), Value::Null).await;
    assert_eq!(shown["variants"][0], swapped);
    assert_eq!(shop.events("variant.updated").await, 3);

    let other = shop.product(json!({"name": "Other"})).await;
    let wrong = format!("/products/{}/variants/{vid}", id(&other));
    assert_eq!(shop.call("PATCH", &wrong, json!({"stock": 1})).await.0, 404);
    assert_eq!(shop.call("DELETE", &wrong, Value::Null).await.0, 404);
}

#[tokio::test]
async fn variant_edits_need_write_permission() {
    let shop = shop().await;
    let product = shop.product(tee()).await;
    let path = format!("/products/{}/variants/{}", id(&product), id(&product["variants"][0]));
    let reader = shop.key(shop.store_id, &["read_products"]).await;
    for method in ["PATCH", "DELETE"] {
        let (status, body) = admin_as(&shop.app, &reader, shop.store_id, method, &path, json!({})).await;
        assert_eq!(status, 403, "{method}: {body}");
    }
}

#[tokio::test]
async fn variant_delete_promotes_next_and_keeps_the_last() {
    let shop = shop().await;
    let product = shop.product(tee()).await;
    let pid = id(&product);
    let first = id(&product["variants"][0]);
    shop.ok("POST", &format!("/products/{pid}/activate"), Value::Null).await;
    let second = shop
        .ok(
            "POST",
            &format!("/products/{pid}/variants"),
            json!({"sku": "ZEBRA", "price": {"amount": "11.00"}, "stock": 0}),
        )
        .await;
    assert_eq!(second["in_stock"], false);
    assert_eq!(second["purchasable"], false);
    let sid = id(&second);
    let (_, hits) = shop.store("/products?filter[search][contains]=zebra").await;
    assert_eq!(hits["data"].as_array().unwrap().len(), 1, "new SKU is searchable");

    shop.ok("PATCH", &format!("/products/{pid}/variants/{first}"), json!({"sku": "GIRAFFE"})).await;
    let (_, hits) = shop.store("/products?filter[search][contains]=giraffe").await;
    assert_eq!(hits["data"].as_array().unwrap().len(), 1, "changed SKU is searchable");

    let (status, _) = shop.call("DELETE", &format!("/products/{pid}/variants/{first}"), Value::Null).await;
    assert_eq!(status, 204);
    let (_, hits) = shop.store("/products?filter[search][contains]=giraffe").await;
    assert_eq!(hits["data"].as_array().unwrap().len(), 0, "removed SKU leaves search");
    let shown = shop.ok("GET", &format!("/products/{pid}"), Value::Null).await;
    assert_eq!(shown["default_variant_id"], sid);
    assert_eq!(shown["variants"].as_array().unwrap().len(), 1);
    assert_eq!(shown["purchasable"], false);
    assert_eq!(shop.events("variant.deleted").await, 1);

    let (status, body) = shop.call("DELETE", &format!("/products/{pid}/variants/{sid}"), Value::Null).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "last_variant");
}

#[tokio::test]
async fn availability_subtracts_allocated_stock() {
    let shop = shop().await;
    let product = shop.product(tee()).await;
    let pid = id(&product);
    let vid = uuid(&id(&product["variants"][0]));
    shop.sql("UPDATE stock_levels SET allocated_count = 3 WHERE store_id = $1 AND variant_id = $2", &[vid], None)
        .await;
    let shown = shop.ok("GET", &format!("/products/{pid}"), Value::Null).await;
    let variant = &shown["variants"][0];
    assert_eq!(variant["stock"], 3);
    assert_eq!(variant["available_stock"], 0);
    assert_eq!(variant["in_stock"], false);
    assert_eq!(shown["purchasable"], false);
}

#[tokio::test]
async fn conflicts_and_validation_name_their_fields() {
    let shop = shop().await;
    shop.product(json!({"name": "One", "slug": "one", "sku": "SAME"})).await;
    let two = shop.product(json!({"name": "Two"})).await;
    let path = format!("/products/{}/variants/{}", id(&two), id(&two["variants"][0]));

    let (status, body) = shop.call("PATCH", &path, json!({"sku": "same"})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "sku_taken");
    field_error(&body, "sku");

    let (status, body) = shop.call("POST", "/products", json!({"name": "X", "slug": "one"})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "slug_taken");
    field_error(&body, "slug");

    for (method, path, input, field) in [
        ("POST", "/products", json!({"name": " "}), "name"),
        ("POST", "/products", json!({"name": "X", "price": {"amount": "abc"}}), "price"),
        ("POST", "/products", json!({"name": "X", "stock": -1}), "stock"),
        ("PATCH", path.as_str(), json!({"price": {"amount": "-2"}}), "price"),
        ("PATCH", path.as_str(), json!({"stock": -4}), "stock"),
        ("PATCH", path.as_str(), json!({"stock": "lots"}), "stock"),
    ] {
        let (status, body) = shop.call(method, path, input).await;
        assert_eq!(status, 422, "{field}: {body}");
        assert_eq!(body["error"]["code"], "validation_error");
        field_error(&body, field);
    }
}

#[tokio::test]
async fn setup_validation_names_the_field() {
    let shop = shop().await;
    for (field, bad) in [
        ("email", "nope"),
        ("password", "short"),
        ("first_name", ""),
        ("last_name", ""),
        ("store_name", ""),
        ("country_code", "ZZ"),
    ] {
        let mut input = json!({
            "setup_token": "x", "email": "a@example.com", "password": "correct-horse",
            "first_name": "A", "last_name": "B", "store_name": "C", "country_code": "US"
        });
        input[field] = json!(bad);
        let (status, body) = shop.call("POST", "/auth/setup", input).await;
        assert_eq!(status, 422, "{field}: {body}");
        field_error(&body, field);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_variant_edits_and_deletes_keep_one_variant() {
    let shop = std::sync::Arc::new(shop().await);
    let product = shop.product(tee()).await;
    let pid = id(&product);
    let mut variants = vec![id(&product["variants"][0])];
    for n in 0..3 {
        let v = shop
            .ok("POST", &format!("/products/{pid}/variants"), json!({"sku": format!("C-{n}")}))
            .await;
        variants.push(id(&v));
    }
    let mut tasks = Vec::new();
    for (n, vid) in variants.iter().enumerate() {
        let path = format!("/products/{pid}/variants/{vid}");
        let s = shop.clone();
        let p = path.clone();
        tasks.push(tokio::spawn(async move {
            s.call("PATCH", &p, json!({"stock": n + 1, "price": {"amount": "5.00"}})).await.0
        }));
        let s = shop.clone();
        tasks.push(tokio::spawn(async move { s.call("DELETE", &path, Value::Null).await.0 }));
    }
    for task in tasks {
        let status = task.await.unwrap();
        assert!(matches!(status, 200 | 204 | 404 | 409), "unexpected {status}");
    }
    let shown = shop.ok("GET", &format!("/products/{pid}"), Value::Null).await;
    let left = shown["variants"].as_array().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(shown["default_variant_id"], left[0]["id"]);
}

#[tokio::test]
async fn archive_and_draft_hide_products_and_repeat_as_no_ops() {
    let shop = shop().await;
    let product = shop.product(tee()).await;
    let pid = id(&product);
    for (action, status_name, event) in [
        ("archive", "archived", "product.archived"),
        ("draft", "draft", "product.drafted"),
    ] {
        shop.ok("POST", &format!("/products/{pid}/activate"), Value::Null).await;
        assert_eq!(shop.store(&format!("/products/{pid}")).await.0, 200);
        for _ in 0..2 {
            let moved = shop.ok("POST", &format!("/products/{pid}/{action}"), Value::Null).await;
            assert_eq!(moved["status"], status_name);
        }
        assert_eq!(shop.events(event).await, 1);
        assert_eq!(shop.store(&format!("/products/{pid}")).await.0, 404);
    }
}

#[tokio::test]
async fn product_delete_removes_it_from_reads_and_search() {
    let shop = shop().await;
    let category = shop.ok("POST", "/categories", json!({"name": "Shirts"})).await;
    let mut input = tee();
    input["category_ids"] = json!([id(&category)]);
    let product = shop.product(input).await;
    let pid = id(&product);
    shop.ok("POST", &format!("/products/{pid}/activate"), Value::Null).await;
    let docs = "SELECT title FROM search_documents WHERE store_id = $1";
    assert_eq!(shop.sql(docs, &[], Some("title")).await.len(), 1);

    assert_eq!(shop.call("DELETE", &format!("/products/{pid}"), Value::Null).await.0, 204);
    assert_eq!(shop.call("DELETE", &format!("/products/{pid}"), Value::Null).await.0, 404);
    assert_eq!(shop.call("GET", &format!("/products/{pid}"), Value::Null).await.0, 404);
    let list = shop.ok("GET", "/products", Value::Null).await;
    assert!(list["data"].as_array().unwrap().is_empty());
    assert_eq!(shop.store(&format!("/products/{pid}")).await.0, 404);
    let (_, hits) = shop.store("/products?filter[search][contains]=tee").await;
    assert!(hits["data"].as_array().unwrap().is_empty());
    assert!(shop.sql(docs, &[], Some("title")).await.is_empty());
    if shop.state.db.pool().dialect() == Dialect::Sqlite {
        let fts = shop.sql("SELECT title FROM search_documents_fts WHERE store_id = $1", &[], Some("title"));
        assert!(fts.await.is_empty());
    }
    let links = "SELECT 'x' AS v FROM product_categories WHERE store_id = $1";
    assert!(shop.sql(links, &[], Some("v")).await.is_empty());
    let live = "SELECT 'x' AS v FROM variants WHERE store_id = $1 AND deleted_at IS NULL";
    assert!(shop.sql(live, &[], Some("v")).await.is_empty());
    let levels = "SELECT 'x' AS v FROM stock_levels WHERE store_id = $1 AND deleted_at IS NULL";
    assert_eq!(shop.sql(levels, &[], Some("v")).await.len(), 1, "stock levels remain");
    assert_eq!(shop.events("product.deleted").await, 1);
}

#[tokio::test]
async fn admin_search_matches_name_or_sku_literally() {
    let shop = shop().await;
    let a = shop.product(json!({"name": "Blue Mug", "sku": "MUG-01", "price": {"amount": "4.00"}})).await;
    let b = shop.product(json!({"name": "100% Cotton"})).await;
    let c = shop.product(json!({"name": "Gone", "sku": "X1"})).await;
    let extra = shop.ok("POST", &format!("/products/{}/variants", id(&c)), json!({"sku": "OLDIE"})).await;
    shop.ok("DELETE", &format!("/products/{}/variants/{}", id(&c), id(&extra)), Value::Null).await;

    for (query, expected) in [
        ("", vec![id(&c), id(&b), id(&a)]),
        ("blue", vec![id(&a)]),
        ("mug-01", vec![id(&a)]),
        ("%25", vec![id(&b)]),
        ("_", vec![]),
        ("oldie", vec![]),
    ] {
        let list = shop.ok("GET", &format!("/products?filter[search][contains]={query}"), Value::Null).await;
        let found: Vec<String> = list["data"].as_array().unwrap().iter().map(id).collect();
        assert_eq!(found, expected, "search {query:?}");
    }
    let long = "a".repeat(257);
    let (status, _) = shop.call("GET", &format!("/products?filter[search][contains]={long}"), Value::Null).await;
    assert_eq!(status, 422);
    let (status, _) = shop.call("GET", "/products?filter[search][contains]=%%E2%82", Value::Null).await;
    assert_eq!(status, 200);

    assert_eq!(a["price"]["amount"], "4.00");
    assert!(b["price"].is_null());
    for key in ["created_at", "updated_at"] {
        let stamp = a[key].as_str().unwrap();
        assert!(stamp.len() >= 20 && stamp.as_bytes()[10] == b'T' && stamp.ends_with('Z'), "{stamp}");
    }
    let unpriced = shop.product(json!({"name": "Fallback"})).await;
    shop.ok("POST", &format!("/products/{}/variants", id(&unpriced)), json!({"price": {"amount": "2.00"}})).await;
    let shown = shop.ok("GET", &format!("/products/{}", id(&unpriced)), Value::Null).await;
    assert_eq!(shown["price"]["amount"], "2.00");
}

#[tokio::test]
async fn option_types_rename_and_replace_values() {
    let shop = shop().await;
    let size = shop.ok("POST", "/option_types", json!({"label": "Size", "values": ["S", "M", "L"]})).await;
    let tid = id(&size);
    let path = format!("/option_types/{tid}");
    let s = id(&size["values"][0]);
    let m = id(&size["values"][1]);

    let edited = shop
        .ok(
            "PATCH",
            &path,
            json!({"label": "Fit", "option_values": [{"id": m, "label": "Medium"}, {"id": s, "label": "S"}, {"label": "XL"}]}),
        )
        .await;
    assert_eq!(edited["label"], "Fit");
    assert_eq!(edited["name"], "size");
    let labels: Vec<_> = edited["values"].as_array().unwrap().iter().map(|v| v["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Medium", "S", "XL"]);
    assert_eq!(edited["values"][0]["name"], "m");
    let xl = id(&edited["values"][2]);

    let (status, body) = shop.call("PATCH", &path, json!({"values": [{"id": s, "label": "S"}, {"label": "s"}]})).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "validation_error");

    let product = shop.product(tee()).await;
    shop.ok(
        "PATCH",
        &format!("/products/{}/variants/{}", id(&product), id(&product["variants"][0])),
        json!({"options": [{"option_type_id": tid, "option_value_id": xl}]}),
    )
    .await;
    let (status, body) = shop.call("PATCH", &path, json!({"label": "Nope", "values": [{"id": s, "label": "S"}]})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "option_value_in_use");
    let list = shop.ok("GET", "/option_types", Value::Null).await;
    assert_eq!(list["data"][0], edited);

    shop.ok("DELETE", &format!("/products/{}", id(&product)), Value::Null).await;
    let cleared = shop.ok("PATCH", &path, json!({"values": [{"id": s, "label": "S"}]})).await;
    assert_eq!(cleared["values"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn product_delete_and_option_removal_race_safely() {
    let shop = std::sync::Arc::new(shop().await);
    for round in 0..4 {
        let product = shop.product(json!({"name": format!("Race {round}")})).await;
        let pid = id(&product);
        let vid = id(&product["variants"][0]);
        let mut tasks = Vec::new();
        for (method, path, body) in [
            ("DELETE", format!("/products/{pid}"), Value::Null),
            ("PATCH", format!("/products/{pid}"), json!({"description": "x"})),
            ("POST", format!("/products/{pid}/activate"), Value::Null),
            ("POST", format!("/products/{pid}/archive"), Value::Null),
            ("POST", format!("/products/{pid}/variants"), json!({})),
            ("PATCH", format!("/products/{pid}/variants/{vid}"), json!({"stock": 1})),
        ] {
            let s = shop.clone();
            tasks.push(tokio::spawn(async move { s.call(method, &path, body).await.0 }));
        }
        for task in tasks {
            let status = task.await.unwrap();
            assert!(matches!(status, 200 | 201 | 204 | 404), "unexpected {status}");
        }
        let live = "SELECT 'x' AS v FROM variants WHERE store_id = $1 AND product_id = $2 AND deleted_at IS NULL";
        assert!(shop.sql(live, &[uuid(&pid)], Some("v")).await.is_empty());
        let docs = "SELECT title FROM search_documents WHERE store_id = $1 AND product_id = $2";
        assert!(shop.sql(docs, &[uuid(&pid)], Some("title")).await.is_empty());

        let option = shop.ok("POST", "/option_types", json!({"label": format!("Opt {round}"), "values": ["A", "B"]})).await;
        let product = shop.product(json!({"name": format!("Holder {round}")})).await;
        let keep = id(&option["values"][0]);
        let gone = id(&option["values"][1]);
        let s = shop.clone();
        let remove = format!("/option_types/{}", id(&option));
        let remover = tokio::spawn(async move {
            s.call("PATCH", &remove, json!({"option_values": [{"id": keep, "label": "A"}]})).await.0
        });
        let attach = json!({"options": [{"option_type_id": id(&option), "option_value_id": gone}]});
        let target = format!("/products/{}/variants/{}", id(&product), id(&product["variants"][0]));
        let (attached, _) = shop.call("PATCH", &target, attach).await;
        let removed = remover.await.unwrap();
        assert!(matches!((attached, removed), (200, 409) | (404, 200)), "{attached} {removed}");
    }
    let dangling = "SELECT 'x' AS v FROM variant_option_values o LEFT JOIN option_values w \
                    ON w.store_id = o.store_id AND w.id = o.option_value_id WHERE o.store_id = $1 AND w.id IS NULL";
    assert!(shop.sql(dangling, &[], Some("v")).await.is_empty());
}
