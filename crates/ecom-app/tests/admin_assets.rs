use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use ecom_app::Config;
use http_body_util::BodyExt;
use tower::ServiceExt;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ecom-admin-assets-{}", uuid::Uuid::now_v7()));
        let admin = root.join("admin");
        std::fs::create_dir_all(admin.join("assets")).unwrap();
        std::fs::write(root.join("secret.json"), "{\"secret\":true}").unwrap();
        std::fs::write(
            admin.join("index.html"),
            "<html><head><!--ecom-config--></head><body></body></html>",
        )
        .unwrap();
        std::fs::write(admin.join("assets/app.wasm"), b"\0asm").unwrap();
        std::fs::write(admin.join("assets/notes.txt"), "not a web asset").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("secret.json"), admin.join("assets/link.json"))
            .unwrap();
        Self(root)
    }

    fn config(&self) -> Config {
        let mut config = Config::default();
        config.portals.admin_dir = Some(self.0.join("admin").to_string_lossy().into_owned());
        config
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn get(app: &Router, path: &str) -> (StatusCode, HeaderMap, String) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn serves_the_admin_portal_beside_health_and_api() {
    let fixture = Fixture::new();
    let test_db = ecom_test_support::TestDb::new().await;
    let api = ecom_api::AppState::foundation(
        ecom_kernel::Db::new(test_db.db().clone()),
        ecom_identity::AuthKeys::generate().unwrap(),
    );
    let app = ecom_app::router(&fixture.config(), Some(api)).unwrap();

    let (status, headers, _) = get(&app, "/admin").await;
    assert!(status.is_redirection());
    let (status, headers, index) = get(&app, headers["location"].to_str().unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(index.contains("<script type=\"application/json\" id=\"ecom-config\">{"));
    assert!(index.contains("\"api_base\":\"/api/v1/admin\""));
    assert!(!index.contains("<!--ecom-config-->"));
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("script-src 'self' 'wasm-unsafe-eval'")
    );
    assert_eq!(headers["x-frame-options"], "DENY");

    let (status, _, deep) = get(&app, "/admin/store-1/products/p1").await;
    assert_eq!((status, deep.as_str()), (StatusCode::OK, index.as_str()));

    let (status, headers, _) = get(&app, "/admin/assets/app.wasm").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/wasm");
    assert_eq!(headers["x-content-type-options"], "nosniff");

    for path in [
        "/admin/assets/missing.js",
        "/admin/assets/notes.txt",
        "/admin/assets/link.json",
        "/admin/assets/../../secret.json",
        "/admin/assets/%2e%2e/%2e%2e/secret.json",
        "/admin/../secret.json",
    ] {
        let (status, _, body) = get(&app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(!body.contains("secret"), "{path}");
    }

    assert_eq!(get(&app, "/health/live").await.2, "ok");
    let (status, headers, _) = get(&app, "/api/v1/admin/openapi.json").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-security-policy").is_none());
}

#[tokio::test]
async fn uninstalled_portal_answers_503() {
    let app = ecom_app::router(&Config::default(), None).unwrap();
    let (status, _, body) = get(&app, "/admin/").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("admin portal is not installed"));
    assert_eq!(get(&app, "/health/live").await.0, StatusCode::OK);
}

#[test]
fn portal_directory_without_index_fails() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.0.join("admin/index.html")).unwrap();
    let err = ecom_app::router(&fixture.config(), None).unwrap_err();
    assert!(err.to_string().contains("index.html was not found"));
}

#[test]
fn mislaid_portal_builds_fail_startup() {
    let fixture = Fixture::new();
    std::fs::remove_dir_all(fixture.0.join("admin/assets")).unwrap();
    let err = ecom_app::router(&fixture.config(), None).unwrap_err();
    assert!(err.to_string().contains("assets directory was not found"));

    let fixture = Fixture::new();
    std::fs::write(fixture.0.join("admin/index.html"), "<html></html>").unwrap();
    let err = ecom_app::router(&fixture.config(), None).unwrap_err();
    assert!(
        err.to_string()
            .contains("<!--ecom-config--> marker is missing")
    );
}
