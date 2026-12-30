use axum::body::Body;
use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::files::CSV_IMPORT_MAX_BYTES;
use ecom_kernel::{Db, TenantContext};
use ecom_platform::csv::{self, Kind};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store: Uuid,
    staff: String,
    files: std::path::PathBuf,
    app: axum::Router,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn multipart(csv: &[u8]) -> Vec<u8> {
    let head = b"--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"data.csv\"\r\nContent-Type: text/csv\r\n\r\n";
    [&head[..], csv, b"\r\n--b--\r\n"].concat()
}

impl Shop {
    async fn new(country: &str) -> Self {
        let test = TestDb::new().await;
        let db = Db::new(test.db().clone());
        let keys = AuthKeys::generate().unwrap();
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: issue_setup_token(&db, &keys).await.unwrap(),
                email: "owner@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Csv".into(),
                last_name: "Owner".into(),
                store_name: "Csv Shop".into(),
                country_code: country.into(),
            },
        )
        .await
        .unwrap();
        let files = std::env::temp_dir().join(format!("ecom-csv-api-{}", setup.store_id));
        let state = AppState::commerce(db, keys, files.clone());
        Self { _db: test, app: build_router(state.clone()), state, store: setup.store_id, staff: setup.access_token, files }
    }

    fn ctx(&self) -> TenantContext {
        TenantContext::new(self.store, "test")
    }

    async fn raw(&self, req: axum::http::Request<Body>) -> (u16, axum::http::HeaderMap, Vec<u8>) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    async fn send(&self, token: &str, method: &str, path: &str, kind: &str, body: Vec<u8>) -> (u16, Value) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/admin{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("x-ecom-store-id", self.store.to_string())
            .header("content-type", kind)
            .body(Body::from(body))
            .unwrap();
        let (status, _, out) = self.raw(req).await;
        (status, serde_json::from_slice(&out).unwrap_or(Value::Null))
    }

    async fn as_(&self, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        self.send(token, method, path, "application/json", bytes).await
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.as_(&self.staff, method, path, body).await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.call(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn upload(&self, path: &str, csv: &[u8]) -> (u16, Value) {
        self.send(&self.staff, "POST", path, "multipart/form-data; boundary=b", multipart(csv)).await
    }

    async fn key(&self, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(&self.state.db, &self.state.keys, self.store, "robot", &scopes).await.unwrap().plaintext_token
    }

    async fn download(&self, link: &Value) -> String {
        assert!(link["expires_at"].is_string(), "{link}");
        let req = axum::http::Request::get(link["url"].as_str().unwrap()).body(Body::empty()).unwrap();
        let (status, headers, body) = self.raw(req).await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "text/csv");
        String::from_utf8(body).unwrap()
    }

    async fn export(&self, body: Value) -> (Value, String) {
        let export = self.ok("POST", "/exports", body).await;
        assert_eq!(export["status"], "pending");
        assert!(export["url"].is_null());
        let export_id: Uuid = id(&export).parse().unwrap();
        let ports = &self.state.kernel.ports;
        let ctx = self.ctx();
        let (a, b) = tokio::join!(csv::generate(&self.state.db, ports, &ctx, export_id), csv::generate(&self.state.db, ports, &ctx, export_id));
        a.unwrap();
        b.unwrap();
        let done = self.ok("GET", &format!("/exports/{export_id}"), Value::Null).await;
        assert_eq!(done["status"], "completed", "{done}");
        let text = self.download(&done).await;
        (done, text)
    }
}

#[tokio::test]
async fn export_escapes_formulas() {
    let shop = Shop::new("JP").await;
    let product = shop
        .ok("POST", "/products", json!({"name": "=HYPERLINK(1)", "slug": "mug", "sku": "MUG", "description": "@sum", "price": {"amount": "1500", "currency": "JPY"}, "stock": 3}))
        .await;
    shop.ok("POST", "/products", json!({"name": "Other", "sku": "OTH", "price": {"amount": "10", "currency": "JPY"}})).await;
    shop.ok("POST", "/customers", json!({"email": "ann@example.com", "first_name": "-Ann", "phone": "+81312345678"})).await;

    let (export, text) = shop.export(json!({"kind": "products", "filters": [{"field": "search", "op": "contains", "value": "MUG"}]})).await;
    assert_eq!(export["rows_count"], 1);
    let mut lines = text.split("\r\n");
    assert_eq!(lines.next().unwrap(), Kind::Products.columns().join(","));
    let row = lines.next().unwrap();
    assert!(row.starts_with("mug,MUG,'=HYPERLINK(1),1500,draft,'@sum,3,"), "{row}");

    let (_, people) = shop.export(json!({"kind": "customers"})).await;
    let mut lines = people.split("\r\n");
    assert_eq!(lines.next().unwrap(), Kind::Customers.columns().join(","));
    assert!(lines.next().unwrap().starts_with("ann@example.com,'-Ann,,'+81312345678,"), "{people}");

    // Importing the export back restores the original values.
    let (_, file) = shop.upload("/imports/upload", text.as_bytes()).await;
    let import = shop.ok("POST", "/imports", json!({"kind": "products", "file_id": file["id"]})).await;
    shop.ok("POST", &format!("/imports/{}/complete_mapping", id(&import)), Value::Null).await;
    csv::process(&shop.state.db, &shop.state.kernel.ports, &shop.ctx(), id(&import).parse().unwrap(), 1).await.unwrap();
    let done = shop.ok("GET", &format!("/imports/{}", id(&import)), Value::Null).await;
    assert_eq!(done["completed_rows_count"], 1, "{done}");
    let again = shop.ok("GET", &format!("/products/{}", id(&product)), Value::Null).await;
    assert_eq!(again["name"], "=HYPERLINK(1)");
    assert_eq!(again["description"], "@sum");

    assert_eq!(shop.call("DELETE", &format!("/exports/{}", id(&export)), Value::Null).await.0, 204);
    let req = axum::http::Request::get(export["url"].as_str().unwrap()).body(Body::empty()).unwrap();
    assert_eq!(shop.raw(req).await.0, 404);
}

#[tokio::test]
async fn import_upload_route_limit() {
    let shop = Shop::new("US").await;
    let mut csv = b"email\n".to_vec();
    while csv.len() < 7 * 1024 * 1024 {
        csv.extend_from_slice(b"someone@example.com\n");
    }
    assert_eq!(shop.upload("/files", &csv).await.0, 413);
    let (status, out) = shop.upload("/imports/upload", &csv).await;
    assert_eq!(status, 201, "{out}");
    assert_eq!(out["byte_size"], csv.len());
    let req = axum::http::Request::post("/api/v1/admin/imports/upload")
        .header("authorization", format!("Bearer {}", shop.staff))
        .header("x-ecom-store-id", shop.store.to_string())
        .header("content-type", "multipart/form-data; boundary=b")
        .header("content-length", (CSV_IMPORT_MAX_BYTES + 1024 * 1024).to_string())
        .body(Body::empty())
        .unwrap();
    assert_eq!(shop.raw(req).await.0, 413);
    let (status, out) = shop.upload("/imports/upload", &[0xff, 0xfe, b'\n']).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_csv")));
}

#[tokio::test]
async fn templates_and_kind_permissions() {
    let shop = Shop::new("US").await;
    let link = shop.ok("GET", "/imports/template?kind=customers", Value::Null).await;
    assert_eq!(shop.download(&link).await, format!("{}\r\n", Kind::Customers.columns().join(",")));
    let again = shop.ok("GET", "/imports/template?kind=customers", Value::Null).await;
    let file_of = |l: &Value| l["url"].as_str().unwrap().split('.').nth(1).unwrap().to_string();
    assert_eq!(file_of(&link), file_of(&again));

    let (_, file) = shop.upload("/imports/upload", b"email\nann@example.com\n").await;
    let fid = id(&file);
    assert_eq!(shop.call("GET", &format!("/files/{fid}/download"), Value::Null).await.0, 404);
    let profiles = shop.ok("GET", "/delivery_profiles", Value::Null).await;
    let digital = profiles["data"].as_array().unwrap().iter().find(|p| p["kind"] == "digital").unwrap()["id"].clone();
    let product = shop.ok("POST", "/products", json!({"name": "Guide", "delivery_profile_id": digital})).await;
    let (status, out) = shop.call("POST", &format!("/products/{}/digital_assets", id(&product)), json!({"file_token": fid})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("upload_not_found")), "{out}");

    let import = shop.ok("POST", "/imports", json!({"kind": "customers", "file_id": fid})).await;
    let export = shop.ok("POST", "/exports", json!({"kind": "customers"})).await;
    let products = shop.key(&["write_products"]).await;
    let reader = shop.key(&["read_customers"]).await;

    assert_eq!(shop.as_(&products, "GET", &format!("/imports/{}", id(&import)), Value::Null).await.0, 403);
    assert_eq!(shop.as_(&products, "GET", "/imports", Value::Null).await.1["data"], json!([]));
    assert_eq!(shop.as_(&products, "GET", "/imports/template?kind=customers", Value::Null).await.0, 403);
    assert_eq!(shop.as_(&products, "POST", "/imports", json!({"kind": "customers", "file_id": fid})).await.0, 403);
    assert_eq!(shop.as_(&products, "GET", &format!("/exports/{}", id(&export)), Value::Null).await.0, 403);
    assert_eq!(shop.as_(&products, "POST", "/exports", json!({"kind": "customers"})).await.0, 403);
    assert_eq!(shop.as_(&reader, "GET", &format!("/exports/{}", id(&export)), Value::Null).await.0, 200);
    assert_eq!(shop.as_(&reader, "GET", "/imports", Value::Null).await.0, 403);
    let (status, _) = shop.send(&reader, "POST", "/imports/upload", "multipart/form-data; boundary=b", multipart(b"email\n")).await;
    assert_eq!(status, 403);

    // A template cannot be imported.
    let template = Uuid::parse_str(&file_of(&link)).unwrap();
    let (status, out) = shop.call("POST", "/imports", json!({"kind": "customers", "file_id": template})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("upload_not_found")));

    shop.ok("POST", &format!("/imports/{}/complete_mapping", id(&import)), json!({})).await;
    let (status, out) = shop.call("DELETE", &format!("/imports/{}", id(&import)), Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("import_in_progress")));
}

#[tokio::test]
async fn upload_key_replays_only_the_same_upload() {
    let shop = Shop::new("US").await;
    let send = |key: &str, body: Vec<u8>| {
        axum::http::Request::post("/api/v1/admin/imports/upload")
            .header("authorization", format!("Bearer {}", shop.staff))
            .header("x-ecom-store-id", shop.store.to_string())
            .header("idempotency-key", key)
            .header("content-type", "multipart/form-data; boundary=b")
            .body(Body::from(body))
            .unwrap()
    };
    let a = multipart(b"email\nann@example.com\n");
    let (status, _, first) = shop.raw(send("upload-a", a.clone())).await;
    assert_eq!(status, 201);
    let (status, headers, again) = shop.raw(send("upload-a", a)).await;
    assert_eq!((status, again), (201, first));
    assert_eq!(headers["idempotent-replayed"], "true");
    // A different file, or a key another admin write used, is refused and stores nothing.
    let (status, _, out) = shop.raw(send("upload-a", multipart(b"email\nbob@example.com\n"))).await;
    let out: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!((status, &out["error"]["code"]), (422, &json!("idempotency_key_reused")));
    let create = axum::http::Request::post("/api/v1/admin/customers")
        .header("authorization", format!("Bearer {}", shop.staff))
        .header("x-ecom-store-id", shop.store.to_string())
        .header("idempotency-key", "customer-key")
        .header("content-type", "application/json")
        .body(Body::from(json!({"email": "cy@example.com"}).to_string()))
        .unwrap();
    assert_eq!(shop.raw(create).await.0, 201);
    let (status, _, out) = shop.raw(send("customer-key", multipart(b"email\nann@example.com\n"))).await;
    let out: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!((status, &out["error"]["code"]), (422, &json!("idempotency_key_reused")));
}
