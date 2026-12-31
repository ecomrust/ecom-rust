use std::sync::Arc;

use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, PluginHost, Plugins, TenantContext};
use ecom_plugin_host::{Host, Package, read_package_dir};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::ConnectionTrait;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn product_responses_include_custom_fields() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "fields@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Field".into(),
            last_name: "Owner".into(),
            store_name: "Fields".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let host = Host::new(test_db.db().clone()).expect("host");
    let dir = std::env::temp_dir().join(format!("ecom-api-fields-{}", setup.store_id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "id = \"acme.fields\"\nversion = \"1.0.0\"\nhost_api = \"^1.0\"\nname = \"Fields\"\n\
         [capabilities]\ncustom_fields = true\n\
         [[custom_fields]]\nresource = \"product\"\nkey = \"note\"\ntype = \"short_text\"\nlabel = \"Note\"\n\
         [[providers]]\ncontract = \"payment\"\nkey = \"offline\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("component.wasm"),
        ecom_plugin_host::FIXTURE_PAYMENT_WASM,
    )
    .unwrap();
    let package: Package = read_package_dir(&dir).expect("package");
    host.install_package_approved(package).await.expect("install");
    let tenant = TenantContext::new(setup.store_id, "test");
    host.enable_for_store(&tenant, "acme.fields")
        .await
        .expect("enable");

    let files = std::env::temp_dir().join(format!("ecom-api-fields-files-{}", setup.store_id));
    let plugins = Arc::new(Plugins::new(Arc::new(host.clone())));
    let state = AppState::commerce_with_plugins(db.clone(), keys, files, plugins);
    let app = build_router(state);
    let admin = [
        ("authorization", format!("Bearer {}", setup.access_token)),
        ("x-ecom-store-id", setup.store_id.to_string()),
    ];
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin,
        Some(serde_json::json!({ "name": "Tote", "stock": 3, "price": { "amount": "18.00", "currency": "USD" } })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let product = created["id"].as_str().unwrap().to_string();
    host.invoke_provider(
        &tenant,
        ecom_kernel::ProviderCall {
            contract: "payment".into(),
            provider: "acme.fields:offline".into(),
            owner_id: Some("pm_1".into()),
            config: serde_json::json!({}),
            operation: "dashboard-url".into(),
            idempotency_key: "idem-1".into(),
            payload: serde_json::json!(format!("custom-set {product} soft")),
        },
    )
    .await
    .expect("write field");

    let (status, activated) = call(
        app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product}/activate"),
        &admin,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    assert_eq!(activated["extensions"]["acme.fields"]["note"], "soft", "{activated}");

    let guest = [("x-ecom-api-key", setup.publishable_key.clone())];
    let (status, hidden) = call(
        app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{hidden}");
    assert!(hidden["extensions"]["acme.fields"]["note"].is_null(), "{hidden}");

    set_visible(&test_db, setup.store_id).await;
    let (status, shown) = call(
        app.clone(),
        "GET",
        &format!("/api/v1/store/products/{product}"),
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["extensions"]["acme.fields"]["note"], "soft", "{shown}");
    let (status, listed) = call(
        app.clone(),
        "GET",
        "/api/v1/store/products",
        &guest,
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    let row = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == product)
        .expect("listed product");
    assert_eq!(row["extensions"]["acme.fields"]["note"], "soft", "{listed}");

    for path in [
        format!("/api/v1/admin/products/{product}/archive"),
        format!("/api/v1/admin/products/{product}/draft"),
    ] {
        let (status, body) = call(app.clone(), "POST", &path, &admin, Some(serde_json::json!({}))).await;
        assert_eq!(status, 200, "{path} {body}");
        assert_eq!(body["extensions"]["acme.fields"]["note"], "soft", "{path} {body}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

async fn set_visible(db: &TestDb, store_id: Uuid) {
    let backend = db.db().conn().get_database_backend();
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE custom_field_definitions SET storefront_visible = TRUE WHERE store_id = $1::uuid AND plugin_id = 'acme.fields'"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE custom_field_definitions SET storefront_visible = 1 WHERE store_id = ? AND plugin_id = 'acme.fields'"
        }
    };
    let store = match db.db().dialect() {
        ecom_db::Dialect::Postgres => store_id.to_string().into(),
        ecom_db::Dialect::Sqlite => store_id.as_bytes().to_vec().into(),
    };
    let tx = db.db().begin_tenant(store_id, "test", false).await.expect("tenant");
    tx.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(backend, sql, [store]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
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
    let bytes = if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        serde_json::to_vec(&body).unwrap()
    } else {
        Vec::new()
    };
    let request = builder.body(axum::body::Body::from(bytes)).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}
