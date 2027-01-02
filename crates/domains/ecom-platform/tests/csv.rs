use axum::body::{Body, Bytes};
use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::files::CSV_IMPORT_MAX_BYTES;
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const PRODUCTS: &str = "slug,sku,name,price,status,description,inventory_count,stock_location,tax_category,category1,option1_name,option1_value";
const CUSTOMERS: &str = "email,first_name,last_name,phone,address1,address2,city,state_code,postal_code,country_code";

struct Shop {
    _db: TestDb,
    state: AppState,
    ctx: TenantContext,
    staff: String,
    files: std::path::PathBuf,
    owner: String,
    app: axum::Router,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

fn stmt(tx: &Tx, sql: &str) -> Statement {
    let store = tx.store_id();
    match tx.dialect() {
        Dialect::Postgres => Statement::from_sql_and_values(DatabaseBackend::Postgres, sql.replace("$1", "$1::uuid"), [sea_orm::Value::from(store.to_string())]),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql.replace("$1", "?1").replace("now()", "datetime('now')").replace("::text", ""),
            [sea_orm::Value::from(store.as_bytes().to_vec())],
        ),
    }
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn head(name: &str) -> Vec<u8> {
    format!("--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: text/csv\r\n\r\n").into_bytes()
}

const TAIL: &[u8] = b"\r\n--b--\r\n";

/// A multipart body holding a CSV of exactly `size` bytes, streamed in chunks.
fn sized(size: u64) -> Body {
    let header = b"email\n".to_vec();
    // Long rows keep a 100 MiB file under the 500,000-row import cap.
    let chunk = Bytes::from(format!("a@example.com{}\n", "x".repeat(300)).repeat(200));
    let left = size - header.len() as u64;
    let body = futures_util::stream::unfold((0u8, left), move |(step, left)| {
        let (header, chunk) = (header.clone(), chunk.clone());
        async move {
            let (bytes, next) = match step {
                0 => (Bytes::from(head("big.csv")), (1, left)),
                1 => (Bytes::from(header), (2, left)),
                2 if left > 0 => {
                    let n = left.min(chunk.len() as u64) as usize;
                    (chunk.slice(..n), (2, left - n as u64))
                }
                2 => (Bytes::from_static(TAIL), (3, 0)),
                _ => return None,
            };
            Some((Ok::<_, std::io::Error>(bytes), next))
        }
    });
    Body::from_stream(body)
}

impl Shop {
    async fn new(country: &str) -> Self {
        let test = TestDb::new().await;
        let owner = test.owner_url().to_string();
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
        let files = std::env::temp_dir().join(format!("ecom-csv-{}", setup.store_id));
        let state = AppState::commerce(db, keys, files.clone());
        Self {
            _db: test,
            app: build_router(state.clone()),
            state,
            ctx: TenantContext::new(setup.store_id, "test"),
            staff: setup.access_token,
            files,
            owner,
        }
    }

    /// Run DDL the app role may not run, such as a trigger that simulates an outage.
    async fn owner_exec(&self, sql: &str) {
        let db = sea_orm::Database::connect(&self.owner).await.unwrap();
        db.execute_unprepared(sql).await.unwrap();
    }

    fn request(&self, method: &str, path: &str) -> axum::http::request::Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/admin{path}"))
            .header("authorization", format!("Bearer {}", self.staff))
            .header("x-ecom-store-id", self.ctx.store_id().to_string())
    }

    async fn send(&self, req: axum::http::Request<Body>) -> (u16, Value) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status().as_u16();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        self.send(self.request(method, path).header("content-type", "application/json").body(Body::from(bytes)).unwrap()).await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.call(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn post_body(&self, path: &str, body: Body) -> (u16, Value) {
        self.send(self.request("POST", path).header("content-type", "multipart/form-data; boundary=b").body(body).unwrap()).await
    }

    async fn upload(&self, csv: &str) -> String {
        let body = [head("data.csv"), csv.as_bytes().to_vec(), TAIL.to_vec()].concat();
        let (status, out) = self.post_body("/imports/upload", Body::from(body)).await;
        assert_eq!(status, 201, "{out}");
        id(&out)
    }

    async fn import(&self, kind: &str, csv: &str) -> Value {
        let file = self.upload(csv).await;
        let import = self.ok("POST", "/imports", json!({"kind": kind, "file_id": file})).await;
        assert_eq!(import["status"], "mapping");
        import
    }

    async fn run(&self, import: &Value) -> Value {
        let path = format!("/imports/{}", id(import));
        self.ok("POST", &format!("{path}/complete_mapping"), json!({"mappings": import["mappings"]})).await;
        self.jobs().await;
        self.ok("GET", &path, Value::Null).await
    }

    async fn jobs(&self) {
        ecom_app::job_handlers(&self.state.kernel, &ecom_app::JobsConfig::default()).run_once().await.unwrap();
    }

    async fn rows(&self, sql: &str) -> Vec<QueryResult> {
        let tx = self.state.db.begin_read(&self.ctx).await.unwrap();
        let rows = tx.conn().query_all_raw(stmt(&tx, sql)).await.unwrap();
        tx.commit().await.unwrap();
        rows
    }

    async fn exec(&self, sql: &str) {
        let tx = self.state.db.begin(&self.ctx).await.unwrap();
        tx.conn().execute_raw(stmt(&tx, sql)).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn count(&self, table: &str, filter: &str) -> usize {
        self.rows(&format!("SELECT id FROM {table} WHERE store_id = $1 AND {filter}")).await.len()
    }

    fn stored(&self) -> Vec<std::path::PathBuf> {
        let dir = self.files.join(self.ctx.store_id().to_string()).join("csv");
        std::fs::read_dir(dir).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default()
    }
}

#[tokio::test]
async fn csv_upload_100mb() {
    let shop = Shop::new("US").await;
    let (status, out) = shop.post_body("/imports/upload", sized(CSV_IMPORT_MAX_BYTES)).await;
    assert_eq!(status, 201, "{out}");
    assert_eq!(out["byte_size"], CSV_IMPORT_MAX_BYTES);
    let stored = shop.stored();
    assert_eq!(stored.len(), 1);
    assert_eq!(std::fs::metadata(&stored[0]).unwrap().len(), CSV_IMPORT_MAX_BYTES);
    let import = shop.ok("POST", "/imports", json!({"kind": "customers", "file_id": out["id"]})).await;
    assert!(import["sample_row"]["email"].as_str().unwrap().starts_with("a@example.com"), "{import}");
}

#[tokio::test]
async fn csv_upload_over_limit() {
    let shop = Shop::new("US").await;
    let (status, out) = shop.post_body("/imports/upload", sized(CSV_IMPORT_MAX_BYTES + 1)).await;
    assert_eq!(status, 413, "{out}");
    assert!(shop.stored().is_empty());
    assert_eq!(shop.count("files", "id IS NOT NULL").await, 0);
    let (status, _) = shop.post_body("/files", sized(10 * 1024 * 1024 + 64 * 1024 + 1)).await;
    assert_eq!(status, 413);
}

#[tokio::test]
async fn quoted_csv_rows() {
    let shop = Shop::new("US").await;
    let csv = format!("\u{feff}{PRODUCTS}\r\ntee,TEE-1,\"Tee, classic\",12.50,active,\"Line one\nLine \"\"two\"\"\",7,,Default,Shirts,Size,M\r\ntee,TEE-2,\"Tee, classic\",13.00,,,3,,,,Size,L\r\n");
    let import = shop.import("products", &csv).await;
    assert_eq!(import["csv_headers"][0], "slug");
    assert_eq!(import["sample_row"]["name"], "Tee, classic");
    let done = shop.run(&import).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!((done["rows_count"].as_i64(), done["completed_rows_count"].as_i64()), (Some(2), Some(2)), "{done}");

    let products = shop.ok("GET", "/products", Value::Null).await;
    let product = &products["data"][0];
    assert_eq!(product["name"], "Tee, classic");
    assert_eq!(product["description"], "Line one\nLine \"two\"");
    assert_eq!(product["status"], "active");
    assert!(product["tax_category_id"].is_string());
    assert_eq!(product["category_ids"].as_array().unwrap().len(), 1);
    assert_eq!(product["variants"].as_array().unwrap().len(), 2);
    assert_eq!(product["variants"][0]["stock"], 7);
    assert_eq!(product["variants"][0]["price"]["amount"], "12.50");
    assert_eq!(product["variants"][1]["option_value_ids"].as_array().unwrap().len(), 1);

    let again = shop.import("products", "slug,sku,name,price\ntee,tee-1,Renamed,15\n").await;
    assert_eq!(shop.run(&again).await["completed_rows_count"], 1);
    let product = shop.ok("GET", &format!("/products/{}", id(product)), Value::Null).await;
    assert_eq!(product["name"], "Renamed");
    assert_eq!(product["description"], "Line one\nLine \"two\"");
    assert_eq!(product["variants"][0]["price"]["amount"], "15.00");
    assert_eq!(product["variants"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn customers_import_and_failed_rows_retry() {
    let shop = Shop::new("US").await;
    let csv = format!("{CUSTOMERS}\nAnn@Example.com,Ann,Lee,+15550100,1 Main St,,Austin,TX,78701,us\nnot-an-email,Bad,,,,,,,,\nbob@example.com,Bob,,,,,,,,\n");
    let import = shop.import("customers", &csv).await;
    let done = shop.run(&import).await;
    assert_eq!(done["status"], "completed");
    assert_eq!((done["completed_rows_count"].as_i64(), done["failed_rows_count"].as_i64()), (Some(2), Some(1)));
    let path = format!("/imports/{}", id(&import));
    let failed = shop.ok("GET", &format!("{path}/rows?filter[status][eq]=failed"), Value::Null).await;
    assert_eq!(failed["data"].as_array().unwrap().len(), 1);
    assert_eq!(failed["data"][0]["row_number"], 2);
    assert_eq!(failed["data"][0]["errors"]["field"], "email");

    let customers = shop.ok("GET", "/customers?filter[search][contains]=ann", Value::Null).await;
    let ann = &customers["data"][0];
    assert_eq!(ann["email"], "ann@example.com");
    assert!(ann["default_shipping_address_id"].is_string());

    let updates = shop.count("outbox_events", "name = 'customer.updated'").await;
    shop.exec("UPDATE import_rows SET data = '{\"email\":\"cy@example.com\"}' WHERE store_id = $1 AND status = 'failed'").await;
    let retry = format!("{path}/retry_failed_rows");
    let ((a, _), (b, _)) = tokio::join!(shop.call("POST", &retry, Value::Null), shop.call("POST", &retry, Value::Null));
    let mut codes = [a, b];
    codes.sort();
    assert_eq!(codes, [200, 422]);
    shop.jobs().await;
    let done = shop.ok("GET", &path, Value::Null).await;
    assert_eq!((done["completed_rows_count"].as_i64(), done["failed_rows_count"].as_i64()), (Some(3), Some(0)), "{done}");
    assert_eq!(shop.count("customers", "id IS NOT NULL").await, 3);
    assert_eq!(shop.count("outbox_events", "name = 'customer.updated'").await, updates);
    let (status, out) = shop.call("POST", &retry, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("no_failed_rows")));
}

#[tokio::test]
async fn import_start_replay() {
    let shop = Shop::new("JP").await;
    let import = shop.import("products", "slug,sku,name,price,inventory_count\nmug,MUG,Mug,1200,4\ncup,CUP,Cup,800,2\n").await;
    let path = format!("/imports/{}/complete_mapping", id(&import));
    let keyed = || {
        shop.send(shop.request("POST", &path).header("idempotency-key", "start-once").header("content-type", "application/json").body(Body::from("{}")).unwrap())
    };
    let (status, first) = keyed().await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["status"], "completed_mapping");
    assert_eq!(keyed().await, (200, first));
    let (status, out) = shop.call("POST", &path, json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("import_not_mapping")));
    assert_eq!(shop.count("outbox_events", "name = 'imports.process'").await, 1);

    let import_id: Uuid = id(&import).parse().unwrap();
    let ports = &shop.state.kernel.ports;
    let job = || ecom_platform::csv::process(&shop.state.db, ports, &shop.ctx, import_id, 1);
    let (a, b) = tokio::join!(job(), job());
    a.unwrap();
    b.unwrap();
    shop.jobs().await;
    job().await.unwrap();
    let done = shop.ok("GET", &format!("/imports/{import_id}"), Value::Null).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["completed_rows_count"], 2);
    assert_eq!(shop.count("products", "id IS NOT NULL").await, 2);
    assert_eq!(shop.count("outbox_events", "name = 'product.created'").await, 2);
    assert_eq!(shop.count("outbox_events", "name = 'product.updated'").await, 0);
    let products = shop.ok("GET", "/products?filter[search][contains]=Mug", Value::Null).await;
    assert_eq!(products["data"][0]["price"]["amount"], "1200");
}

#[tokio::test]
async fn mapping_rules_and_broken_files() {
    let shop = Shop::new("US").await;
    let import = shop.import("customers", "Mail,Given Name\nann@example.com,Ann\n").await;
    let path = format!("/imports/{}", id(&import));
    let start = format!("{path}/complete_mapping");
    let (status, out) = shop.call("POST", &start, json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("missing_required_fields")));
    assert_eq!(out["error"]["details"]["fields"], json!(["email"]));
    let twice = json!({"mappings": [{"schema_field": "email", "file_column": "Mail"}, {"schema_field": "first_name", "file_column": "Mail"}]});
    assert_eq!(shop.call("POST", &start, twice).await.1["error"]["code"], "duplicate_column");
    let mapped = json!({"mappings": [{"schema_field": "email", "file_column": "Mail"}, {"schema_field": "first_name", "file_column": "Given Name"}]});
    shop.ok("POST", &start, mapped).await;
    let (status, out) = shop.call("DELETE", &path, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("import_in_progress")));
    shop.jobs().await;
    assert_eq!(shop.count("customers", "first_name = 'Ann'").await, 1);
    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert!(shop.stored().is_empty());
    assert_eq!(shop.count("import_rows", "id IS NOT NULL").await, 0);

    let broken = shop.import("customers", "email,phone\na@example.com,1\nb@example.com\n").await;
    let done = shop.run(&broken).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!((done["completed_rows_count"].as_i64(), done["failed_rows_count"].as_i64()), (Some(1), Some(1)));
    assert_eq!(shop.count("customers", "email = 'a@example.com'").await, 1);

    let body = [head("bad.csv"), b"email,email\n".to_vec(), TAIL.to_vec()].concat();
    let (status, out) = shop.post_body("/imports/upload", Body::from(body)).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_csv")));
}

#[tokio::test]
async fn stalled_jobs_resume_and_uploads_replay() {
    let shop = Shop::new("US").await;
    let body = [head("data.csv"), b"email\nann@example.com\n".to_vec(), TAIL.to_vec()].concat();
    let send = || {
        shop.send(
            shop.request("POST", "/imports/upload")
                .header("idempotency-key", "upload-once")
                .header("content-type", "multipart/form-data; boundary=b")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
    };
    let first = send().await;
    assert_eq!(first.0, 201, "{}", first.1);
    assert_eq!(send().await, first);
    assert_eq!(shop.stored().len(), 1);

    let import = shop.ok("POST", "/imports", json!({"kind": "customers", "file_id": first.1["id"]})).await;
    shop.ok("POST", &format!("/imports/{}/complete_mapping", id(&import)), json!({})).await;
    let export = shop.ok("POST", "/exports", json!({"kind": "customers"})).await;
    shop.exec("DELETE FROM outbox_events WHERE store_id = $1 AND name IN ('imports.process', 'exports.generate')").await;
    for table in ["imports", "exports"] {
        shop.exec(&format!("UPDATE {table} SET updated_at = '2000-01-01 00:00:00' WHERE store_id = $1")).await;
    }
    ecom_platform::csv::recover(&shop.state.db, &shop.ctx).await.unwrap();
    shop.jobs().await;
    assert_eq!(shop.ok("GET", &format!("/imports/{}", id(&import)), Value::Null).await["status"], "completed");
    assert_eq!(shop.ok("GET", &format!("/exports/{}", id(&export)), Value::Null).await["status"], "completed");
}

#[tokio::test]
async fn price_only_rows_update_and_create_rows_need_identity() {
    let shop = Shop::new("US").await;
    let product = shop.ok("POST", "/products", json!({"name": "Mug", "slug": "mug", "sku": "MUG", "price": {"amount": "10", "currency": "USD"}})).await;
    let import = shop.import("products", "sku,name,price\nMUG,,12\n,Cup,8\nNEW,Bowl,6\n").await;
    assert_eq!(import["schema_fields"].as_array().unwrap().iter().filter(|f| f["required"] == true).count(), 1);
    let start = format!("/imports/{}/complete_mapping", id(&import));
    shop.ok("POST", &start, json!({})).await;
    shop.jobs().await;
    let done = shop.ok("GET", &format!("/imports/{}", id(&import)), Value::Null).await;
    assert_eq!((done["completed_rows_count"].as_i64(), done["failed_rows_count"].as_i64()), (Some(2), Some(1)), "{done}");
    let mug = shop.ok("GET", &format!("/products/{}", id(&product)), Value::Null).await;
    assert_eq!(mug["name"], "Mug");
    assert_eq!(mug["price"]["amount"], "12.00");
    let failed = shop.ok("GET", &format!("/imports/{}/rows?filter[status][eq]=failed", id(&import)), Value::Null).await;
    assert_eq!(failed["data"][0]["errors"]["field"], "sku");
    assert_eq!(shop.ok("GET", "/products?filter[search][contains]=Bowl", Value::Null).await["data"][0]["slug"], "bowl");
}

#[tokio::test]
async fn abandoned_uploads_are_purged_after_two_days() {
    let shop = Shop::new("US").await;
    let kept = shop.upload("email\nann@example.com\n").await;
    let _stale = shop.upload("email\nbob@example.com\n").await;
    shop.ok("POST", "/imports", json!({"kind": "customers", "file_id": kept})).await;
    shop.exec("UPDATE files SET created_at = '2000-01-01 00:00:00' WHERE store_id = $1").await;
    assert_eq!(shop.stored().len(), 2);
    ecom_platform::csv::purge_uploads(&shop.state.db, &shop.state.kernel.ports, &shop.ctx).await.unwrap();
    assert_eq!(shop.stored().len(), 1);
    assert_eq!(shop.count("files", "deleted_at IS NOT NULL").await, 1);
    let fresh = shop.upload("email\ncy@example.com\n").await;
    ecom_platform::csv::purge_uploads(&shop.state.db, &shop.state.kernel.ports, &shop.ctx).await.unwrap();
    shop.ok("POST", "/imports", json!({"kind": "customers", "file_id": fresh})).await;
}

#[tokio::test]
async fn too_many_rows_are_refused_at_upload() {
    let shop = Shop::new("US").await;
    let mut csv = String::from("email\n");
    for _ in 0..=ecom_platform::csv::MAX_IMPORT_ROWS {
        csv.push_str("a@b.c\n");
    }
    let body = [head("many.csv"), csv.into_bytes(), TAIL.to_vec()].concat();
    let (status, out) = shop.post_body("/imports/upload", Body::from(body)).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_csv")), "{out}");
    assert!(shop.stored().is_empty());
}

#[tokio::test]
async fn exports_include_archived_products_like_the_list() {
    let shop = Shop::new("US").await;
    for (name, archived) in [("Kept mug", false), ("Old mug", true)] {
        let p = shop.ok("POST", "/products", json!({"name": name, "price": {"amount": "5", "currency": "USD"}})).await;
        if archived {
            shop.ok("POST", &format!("/products/{}/archive", id(&p)), json!({})).await;
        }
    }
    for filters in [json!([]), json!([{"field": "search", "op": "contains", "value": "mug"}])] {
        let export = shop.ok("POST", "/exports", json!({"kind": "products", "filters": filters})).await;
        ecom_platform::csv::generate(&shop.state.db, &shop.state.kernel.ports, &shop.ctx, id(&export).parse().unwrap()).await.unwrap();
        let done = shop.ok("GET", &format!("/exports/{}", id(&export)), Value::Null).await;
        assert_eq!(done["rows_count"], 2, "{done}");
    }
}

#[tokio::test]
async fn export_resumes_from_its_saved_draft() {
    let shop = Shop::new("US").await;
    for n in 0..3 {
        shop.ok("POST", "/products", json!({"name": format!("Item {n}"), "sku": format!("S{n}"), "price": {"amount": "5", "currency": "USD"}})).await;
    }
    let export = shop.ok("POST", "/exports", json!({"kind": "products"})).await;
    let export_id: Uuid = id(&export).parse().unwrap();
    // A run that stopped after the first product leaves its draft and cursor behind.
    let first = shop.ok("GET", "/products", Value::Null).await["data"][0].clone();
    let header = ecom_platform::csv::Kind::Products.columns().join(",");
    let partial = format!("{header}\r\n{},{},{},5.00,draft,,,,,,,\r\n", first["slug"].as_str().unwrap(), first["variants"][0]["sku"].as_str().unwrap_or(""), first["name"].as_str().unwrap());
    let dir = shop.files.join(shop.ctx.store_id().to_string()).join("csv");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("export-{export_id}.part")), format!("{partial}junk from a torn write")).unwrap();
    std::fs::write(dir.join(format!("export-{export_id}.json")), json!({"after": first["id"], "rows": 1, "bytes": partial.len()}).to_string()).unwrap();
    ecom_platform::csv::generate(&shop.state.db, &shop.state.kernel.ports, &shop.ctx, export_id).await.unwrap();
    let done = shop.ok("GET", &format!("/exports/{export_id}"), Value::Null).await;
    assert_eq!(done["rows_count"], 3, "{done}");
    assert!(done["byte_size"].as_u64().unwrap() > partial.len() as u64);
    assert!(!dir.join(format!("export-{export_id}.json")).exists());
    assert!(!dir.join(format!("export-{export_id}.part")).exists());
}

#[tokio::test]
async fn leftover_export_draft_without_progress_is_rewritten() {
    let shop = Shop::new("US").await;
    shop.ok("POST", "/products", json!({"name": "Mug", "sku": "MUG", "price": {"amount": "5", "currency": "USD"}})).await;
    let export = shop.ok("POST", "/exports", json!({"kind": "products"})).await;
    let dir = shop.files.join(shop.ctx.store_id().to_string()).join("csv");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("export-{}.part", id(&export))), "torn leftover").unwrap();
    ecom_platform::csv::generate(&shop.state.db, &shop.state.kernel.ports, &shop.ctx, id(&export).parse().unwrap()).await.unwrap();
    let done = shop.ok("GET", &format!("/exports/{}", id(&export)), Value::Null).await;
    assert_eq!(done["status"], "completed");
    let files = shop.rows("SELECT storage_key FROM files WHERE store_id = $1 AND storage_key LIKE '%csv/export-%'").await;
    let key: String = files[0].try_get("", "storage_key").unwrap();
    let text = std::fs::read_to_string(shop.files.join(key)).unwrap();
    assert!(text.starts_with("slug,sku,name,price"), "{text}");
}

#[tokio::test]
async fn create_rows_without_slug_get_a_free_slug() {
    let shop = Shop::new("US").await;
    shop.ok("POST", "/products", json!({"name": "Taken", "price": {"amount": "5", "currency": "USD"}})).await;
    let import = shop.import("products", "sku,name,price\nNEW,Taken,6\n").await;
    let done = shop.run(&import).await;
    assert_eq!(done["completed_rows_count"], 1, "{done}");
    let list = shop.ok("GET", "/products?filter[search][contains]=Taken", Value::Null).await;
    let mut slugs: Vec<String> = list["data"].as_array().unwrap().iter().map(|p| p["slug"].as_str().unwrap().to_string()).collect();
    slugs.sort();
    assert_eq!(slugs, ["taken", "taken-2"]);
}

#[tokio::test]
async fn internal_save_error_keeps_the_row_pending() {
    let shop = Shop::new("US").await;
    let import = shop.import("customers", "email\nann@example.com\n").await;
    shop.ok("POST", &format!("/imports/{}/complete_mapping", id(&import)), json!({})).await;
    let dialect = shop.state.db.begin_read(&shop.ctx).await.unwrap().dialect();
    let (create, drop) = match dialect {
        ecom_db::Dialect::Sqlite => (
            "CREATE TRIGGER csv_fail BEFORE INSERT ON customers BEGIN SELECT RAISE(ABORT, 'outage'); END",
            "DROP TRIGGER csv_fail",
        ),
        ecom_db::Dialect::Postgres => (
            "CREATE FUNCTION csv_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'outage'; END $$; \
             CREATE TRIGGER csv_fail BEFORE INSERT ON customers FOR EACH ROW EXECUTE FUNCTION csv_fail()",
            "DROP TRIGGER csv_fail ON customers; DROP FUNCTION csv_fail()",
        ),
    };
    shop.owner_exec(create).await;
    let import_id: Uuid = id(&import).parse().unwrap();
    let failed = ecom_platform::csv::process(&shop.state.db, &shop.state.kernel.ports, &shop.ctx, import_id, 1).await;
    assert_eq!(failed.unwrap_err().code, "internal_error");
    let rows = shop.ok("GET", &format!("/imports/{import_id}/rows"), Value::Null).await;
    assert_eq!(rows["data"][0]["status"], "pending", "{rows}");
    shop.owner_exec(drop).await;
    ecom_platform::csv::process(&shop.state.db, &shop.state.kernel.ports, &shop.ctx, import_id, 1).await.unwrap();
    let done = shop.ok("GET", &format!("/imports/{import_id}"), Value::Null).await;
    assert_eq!(done["completed_rows_count"], 1, "{done}");
}

#[tokio::test]
async fn short_rows_fail_alone_and_later_rows_import() {
    let shop = Shop::new("US").await;
    let import = shop.import("customers", "email,first_name\nbad@example.com\nann@example.com,Ann\n").await;
    let done = shop.run(&import).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!((done["completed_rows_count"].as_i64(), done["failed_rows_count"].as_i64()), (Some(1), Some(1)), "{done}");
    let failed = shop.ok("GET", &format!("/imports/{}/rows?filter[status][eq]=failed", id(&import)), Value::Null).await;
    assert_eq!(failed["data"][0]["row_number"], 1);
    assert_eq!(shop.count("customers", "email = 'ann@example.com'").await, 1);
}

#[tokio::test]
async fn unclosed_quotes_are_refused_and_closed_quotes_import() {
    let shop = Shop::new("US").await;
    let body = [head("open.csv"), b"email,first_name\n\"unclosed,Ann\nok@example.com,Ok\n".to_vec(), TAIL.to_vec()].concat();
    let (status, out) = shop.post_body("/imports/upload", Body::from(body)).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_csv")), "{out}");
    assert!(shop.stored().is_empty());
    let import = shop.import("customers", "email,first_name\n\"ann@example.com\",\"Ann, \"\"Q\"\" Lee\"\nbob@example.com,Bob\n").await;
    let done = shop.run(&import).await;
    assert_eq!(done["completed_rows_count"], 2, "{done}");
    let closed = shop.import("customers", "email,first_name\n\"dee@example.com\",\"Dee\"").await;
    assert_eq!(shop.run(&closed).await["completed_rows_count"], 1);
    let quoted = shop.import("products", "slug,sku,name,price,description\nquote-nl,QNL,Quoted,10,\"Line one\nLine two\"\n").await;
    assert_eq!(shop.run(&quoted).await["completed_rows_count"], 1);
    let bom = [head("bom.csv"), b"\xef\xbb\xbf\"unclosed,Ann\nok@example.com,Ok\n".to_vec(), TAIL.to_vec()].concat();
    let (status, out) = shop.post_body("/imports/upload", Body::from(bom)).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_csv")), "{out}");
    // A file changed after upload is refused again while its rows load.
    let late = shop.import("customers", "email\ncy@example.com\n").await;
    shop.ok("POST", &format!("/imports/{}/complete_mapping", id(&late)), json!({})).await;
    let key: String = shop.rows("SELECT storage_key FROM files WHERE store_id = $1 AND storage_key LIKE '%csv/import-%' ORDER BY id DESC LIMIT 1").await[0]
        .try_get("", "storage_key")
        .unwrap();
    std::fs::write(shop.files.join(key), "email\n\"open\n").unwrap();
    shop.jobs().await;
    let failed = shop.ok("GET", &format!("/imports/{}", id(&late)), Value::Null).await;
    assert_eq!(failed["status"], "failed", "{failed}");
}

#[tokio::test]
async fn short_row_marker_stays_internal() {
    let shop = Shop::new("US").await;
    let import = shop.import("customers", "email,first_name\nbad@example.com\n").await;
    assert_eq!(import["sample_row"], json!({"email": "bad@example.com"}));
    let done = shop.run(&import).await;
    assert_eq!(done["failed_rows_count"], 1, "{done}");
    let rows = shop.ok("GET", &format!("/imports/{}/rows", id(&import)), Value::Null).await;
    assert_eq!(rows["data"][0]["data"], json!({"email": "bad@example.com"}));
}

#[tokio::test]
async fn cells_column_stays_visible() {
    let shop = Shop::new("US").await;
    let import = shop.import("customers", "email,_cells\nann@example.com,2\n").await;
    assert_eq!(import["sample_row"], json!({"email": "ann@example.com", "_cells": "2"}));
    let shown = shop.ok("GET", &format!("/imports/{}", id(&import)), Value::Null).await;
    assert_eq!(shown["sample_row"], json!({"email": "ann@example.com", "_cells": "2"}));
    let done = shop.run(&import).await;
    assert_eq!(done["completed_rows_count"], 1, "{done}");
    let rows = shop.ok("GET", &format!("/imports/{}/rows", id(&import)), Value::Null).await;
    assert_eq!(rows["data"][0]["data"], json!({"email": "ann@example.com", "_cells": "2"}));
    assert_eq!(shop.count("customers", "email = 'ann@example.com'").await, 1);
}
