use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, Kernel, PluginHost, PluginSnapshot, Plugins};
use ecom_test_support::TestDb;
use tower::ServiceExt;

struct RecordingHost {
    snapshots: AtomicU64,
}

#[async_trait::async_trait]
impl PluginHost for RecordingHost {
    fn snapshot(&self) -> PluginSnapshot {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        PluginSnapshot::new(7)
    }
}

#[tokio::test]
async fn middleware_stores_snapshot() {
    let src = include_str!("../src/middleware.rs");
    assert!(
        !src.contains("pub struct PluginSnapshot;"),
        "middleware must store the kernel registry snapshot"
    );
    assert!(src.contains("state.kernel.plugins.snapshot()"));

    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "store@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Store".into(),
            last_name: "Owner".into(),
            store_name: "Storefront".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let host = Arc::new(RecordingHost {
        snapshots: AtomicU64::new(0),
    });
    let kernel = Kernel::new(db, Arc::new(Plugins::new(host.clone())));
    let app = build_router(AppState::new(kernel.db.clone(), keys, kernel));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/store")
                .header("x-ecom-api-key", setup.publishable_key)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(host.snapshots.load(Ordering::SeqCst) >= 1);
}
