use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_kernel::files::{private_token, unix_now};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

const MIB: usize = 1024 * 1024;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    staff: String,
    files: std::path::PathBuf,
    app: axum::Router,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

impl Shop {
    async fn new() -> Self {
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
                first_name: "File".into(),
                last_name: "Owner".into(),
                store_name: "Files".into(),
                country_code: "US".into(),
            },
        )
        .await
        .unwrap();
        let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
        let state = AppState::commerce(db, keys, files.clone());
        Self {
            _db: test,
            app: build_router(state.clone()),
            state,
            store_id: setup.store_id,
            staff: setup.access_token,
            files,
        }
    }

    async fn send(&self, req: axum::http::Request<axum::body::Body>) -> (u16, axum::http::HeaderMap, Vec<u8>) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    fn admin(&self, method: &str, path: &str) -> axum::http::request::Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/admin{path}"))
            .header("authorization", format!("Bearer {}", self.staff))
            .header("x-ecom-store-id", self.store_id.to_string())
    }

    async fn upload(&self, path: &str, name: &str, kind: &str, bytes: &[u8]) -> (u16, Value) {
        let mut body = format!(
            "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {kind}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n--b--\r\n");
        let req = self
            .admin("POST", path)
            .header("content-type", "multipart/form-data; boundary=b")
            .body(axum::body::Body::from(body))
            .unwrap();
        let (status, _, out) = self.send(req).await;
        (status, serde_json::from_slice(&out).unwrap_or(Value::Null))
    }

    async fn download(&self, id: &str) -> (u16, Value) {
        let req = self.admin("GET", &format!("/files/{id}/download")).body(axum::body::Body::empty()).unwrap();
        let (status, _, out) = self.send(req).await;
        (status, serde_json::from_slice(&out).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (u16, axum::http::HeaderMap, Vec<u8>) {
        self.send(axum::http::Request::get(path).body(axum::body::Body::empty()).unwrap()).await
    }
}

fn png(len: usize) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.resize(len, 0);
    bytes
}

#[tokio::test]
async fn private_digital_upload_limit() {
    let shop = Shop::new().await;
    let full = vec![b'a'; 20 * MIB];
    let (status, file) = shop.upload("/files?visibility=private", "guide.pdf", "Application/PDF; x=1", &full).await;
    assert_eq!(status, 201, "{file}");
    assert_eq!(file["content_type"], "application/pdf");
    assert_eq!(file["byte_size"], 20 * MIB);
    let id = file["id"].as_str().unwrap();

    let (status, link) = shop.download(id).await;
    assert_eq!(status, 200, "{link}");
    let expires = link["expires_at"].as_str().unwrap();
    assert!(expires.ends_with('Z') && expires.contains('T'), "{expires}");
    let url = link["url"].as_str().unwrap();
    assert!(url.starts_with("/files/private/"));
    let (status, headers, body) = shop.get(url).await;
    assert_eq!(status, 200);
    assert_eq!(body.len(), full.len());
    assert_eq!(headers["content-disposition"], "attachment; filename=\"guide.pdf\"");
    assert_eq!(headers["x-content-type-options"], "nosniff");

    let over = vec![b'a'; 20 * MIB + 1];
    assert_eq!(shop.upload("/files?visibility=private", "big.pdf", "application/pdf", &over).await.0, 413);
    assert_eq!(shop.upload("/files?visibility=secret", "a.pdf", "application/pdf", b"x").await.0, 422);
    assert_eq!(shop.upload("/files?visibility=private", "a", "not a type", b"x").await.0, 422);
    assert_eq!(shop.upload("/files?visibility=private", "a", "text/plain", b"").await.0, 422);

    // A private file never reaches the public image route.
    let ctx = ecom_kernel::TenantContext::new(shop.store_id, "test");
    let tx = shop.state.db.begin_read(&ctx).await.unwrap();
    let file_id: Uuid = id.parse().unwrap();
    let info = shop.state.kernel.ports.file.get_many(&tx, &[file_id]).await.unwrap().remove(&file_id).unwrap();
    tx.commit().await.unwrap();
    assert_eq!(shop.get(&format!("/files/public/{}", info.storage_key)).await.0, 404);
    let (_, image) = shop.upload("/files?visibility=private", "p.png", "image/png", &png(64)).await;
    let image_id: Uuid = image["id"].as_str().unwrap().parse().unwrap();
    let tx = shop.state.db.begin_read(&ctx).await.unwrap();
    let info = shop.state.kernel.ports.file.get_many(&tx, &[image_id]).await.unwrap().remove(&image_id).unwrap();
    tx.commit().await.unwrap();
    assert_eq!(shop.get(&format!("/files/public/{}", info.storage_key)).await.0, 404);
}

#[tokio::test]
async fn image_limit_unchanged() {
    let shop = Shop::new().await;
    let (status, image) = shop.upload("/files", "a.png", "image/png", &png(10 * MIB)).await;
    assert_eq!(status, 201, "{image}");
    assert_eq!(shop.download(image["id"].as_str().unwrap()).await.0, 404);
    assert_eq!(shop.upload("/files", "b.png", "image/png", &png(10 * MIB + 1)).await.0, 413);
    assert_eq!(shop.upload("/files", "c.png", "image/png", &png(11 * MIB)).await.0, 413);
    assert_eq!(shop.upload("/files", "d.pdf", "application/pdf", b"%PDF").await.0, 422);
}

#[tokio::test]
async fn private_token_expiry() {
    let shop = Shop::new().await;
    let (_, file) = shop.upload("/files?visibility=private", "a.txt", "text/plain", b"hello").await;
    let id: Uuid = file["id"].as_str().unwrap().parse().unwrap();
    let key = shop.state.settings.signing_key;
    let live = private_token(&key, shop.store_id, id, unix_now() + 60);
    assert_eq!(shop.get(&format!("/files/private/{live}")).await.2, b"hello");
    let expired = private_token(&key, shop.store_id, id, unix_now() - 1);
    assert_eq!(shop.get(&format!("/files/private/{expired}")).await.0, 403);
    let forged = private_token(&[0; 32], shop.store_id, id, unix_now() + 60);
    assert_eq!(shop.get(&format!("/files/private/{forged}")).await.0, 403);
    assert_eq!(shop.get("/files/private/nonsense").await.0, 403);
}
