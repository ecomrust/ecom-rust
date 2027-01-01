use ecom_api::{build_router, AppState};
use ecom_identity::{consume_setup, hash_password, issue_setup_token, AuthKeys, SetupInput};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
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

async fn shop(email: &str, store: &str) -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Cat".into(),
            last_name: "Alog".into(),
            store_name: store.into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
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
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let request = builder
        .body(axum::body::Body::from(body.unwrap_or_default()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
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

fn png() -> Vec<u8> {
    // 1x1 PNG
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

fn multipart(png: &[u8]) -> (String, Vec<u8>) {
    let boundary = "ecomcatalog";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"tee.png\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: image/png\r\n\r\n");
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[tokio::test]
async fn staff_can_create_activate_and_store_can_read() {
    let shop = shop("owner@example.com", "Catalog Store").await;
    let headers = admin(&shop);
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({
                "name": "Canvas Tote",
                "price": {"amount": "18.00", "currency": "USD"},
                "stock": 4
            }))
            .unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().expect("id");
    let slug = created["slug"].as_str().expect("slug").to_string();
    assert_eq!(created["status"], "draft");

    let (status, _) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{slug}"),
        &[("x-ecom-api-key", shop.publishable.clone())],
        None,
        None,
    )
    .await;
    assert_eq!(status, 404);

    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &headers,
        Some(b"{}".to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    assert_eq!(activated["status"], "active");
    assert_eq!(activated["purchasable"], true);

    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{slug}"),
        &[("x-ecom-api-key", shop.publishable.clone())],
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["price"]["amount"], "18.00");
    assert_eq!(shown["purchasable"], true);
}

#[tokio::test]
async fn unpriced_live_variant_is_not_purchasable() {
    let shop = shop("price@example.com", "Price Store").await;
    let headers = admin(&shop);
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &headers,
        Some(serde_json::to_vec(&serde_json::json!({"name": "Bare", "stock": 2})).unwrap()),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["purchasable"], false);
    let id = created["id"].as_str().unwrap();
    let (_, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &headers,
        Some(b"{}".to_vec()),
        Some("application/json"),
    )
    .await;
    assert_eq!(activated["purchasable"], false);
    let (status, _) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/products/{id}"),
        &[("x-ecom-api-key", shop.publishable.clone())],
        None,
        None,
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn options_categories_and_media_attach() {
    let shop = shop("media@example.com", "Media Store").await;
    let headers = admin(&shop);
    let (_, option) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/option_types",
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({"label": "Size", "values": ["M"]})).unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    let type_id = option["id"].as_str().expect("option type");
    let value_id = option["values"][0]["id"].as_str().expect("option value");

    let (_, category) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/categories",
        &headers,
        Some(serde_json::to_vec(&serde_json::json!({"name": "Bags"})).unwrap()),
        Some("application/json"),
    )
    .await;
    let category_id = category["id"].as_str().expect("category");

    let (_, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({
                "name": "Option Tee",
                "price": {"amount": "12.00"},
                "stock": 1
            }))
            .unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    let product_id = created["id"].as_str().unwrap().to_string();

    let (status, patched) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/admin/products/{product_id}"),
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({"category_ids": [category_id]})).unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["category_ids"][0], category_id);

    let (status, variant) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product_id}/variants"),
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({
                "sku": "TEE-M",
                "price": {"amount": "12.00"},
                "stock": 2,
                "options": [{"option_type_id": type_id, "option_value_id": value_id}]
            }))
            .unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 201, "{variant}");
    assert_eq!(variant["option_value_ids"][0], value_id);

    let (content_type, body) = multipart(&png());
    let (status, file) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/files",
        &headers,
        Some(body),
        Some(&content_type),
    )
    .await;
    assert_eq!(status, 201, "{file}");
    let file_id = file["id"].as_str().expect("file");
    let (status, media) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{product_id}/media"),
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({"file_id": file_id, "alt": "front"})).unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 201, "{media}");
    assert_eq!(media["alt"], "front");
}

#[tokio::test]
async fn catalog_permissions_and_cross_store_reads() {
    let shop = shop("perm@example.com", "Perm Store").await;
    let (status, _) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/products",
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(status, 401);

    seed_clerk(&shop).await;
    let (status, login) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(
            serde_json::to_vec(&serde_json::json!({
                "email": "clerk@example.com",
                "password": "correct-horse"
            }))
            .unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 200, "{login}");
    let clerk = login["access_token"].as_str().unwrap();
    let (status, denied) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &[
            ("authorization", format!("Bearer {clerk}")),
            ("x-ecom-store-id", shop.store_id.to_string()),
        ],
        Some(serde_json::to_vec(&serde_json::json!({"name": "Nope"})).unwrap()),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 403, "{denied}");

    let headers = admin(&shop);
    let (_, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &headers,
        Some(
            serde_json::to_vec(&serde_json::json!({
                "name": "Hidden",
                "price": {"amount": "9.00"},
                "stock": 1
            }))
            .unwrap(),
        ),
        Some("application/json"),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    let _ = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &headers,
        Some(b"{}".to_vec()),
        Some("application/json"),
    )
    .await;

    let (content_type, body) = multipart(&png());
    let (_, file) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/files",
        &headers,
        Some(body),
        Some(&content_type),
    )
    .await;
    let file_id = file["id"].as_str().unwrap().to_string();
    let (_, media) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/media"),
        &headers,
        Some(serde_json::to_vec(&serde_json::json!({"file_id": file_id, "alt": "x"})).unwrap()),
        Some("application/json"),
    )
    .await;
    let media_id = media["id"].as_str().unwrap().to_string();

    let other = shop_second(&shop).await;
    let (status, _) = call(
        other.app.clone(),
        "GET",
        &format!("/api/v1/admin/products/{id}"),
        &admin(&other),
        None,
        None,
    )
    .await;
    assert!(status == 404 || status == 403, "other store product read {status}");
    let (status, _) = call(
        other.app.clone(),
        "GET",
        &format!("/api/v1/admin/media/{media_id}"),
        &admin(&other),
        None,
        None,
    )
    .await;
    assert!(status == 404 || status == 403, "other store media read {status}");
}

async fn shop_second(first: &Shop) -> Shop {
    // A second store cannot be created through setup. Insert one and mint no token:
    // reuse the first staff token against the other store id, which must 404.
    let store_id = Uuid::now_v7();
    let ctx = TenantContext::new(store_id, "system:test");
    let tx = first.kernel_db.begin(&ctx).await.expect("tenant");
    let sql = match first.db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, metadata, created_at, updated_at) \
             VALUES ($1::uuid, 'Other', $2, 'en', '{}'::jsonb, 0, '{}'::jsonb, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, metadata, created_at, updated_at) \
             VALUES (?, 'Other', ?, 'en', '{}', 0, '{}', datetime('now'), datetime('now'))"
        }
    };
    let code = format!("other-{}", &store_id.to_string()[..8]);
    let values: Vec<sea_orm::Value> = match first.db.db().dialect() {
        ecom_db::Dialect::Postgres => vec![store_id.to_string().into(), code.into()],
        ecom_db::Dialect::Sqlite => vec![store_id.as_bytes().to_vec().into(), code.into()],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match first.db.db().dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            values,
        ))
        .await
        .expect("insert store");
    tx.commit().await.expect("commit store");
    Shop {
        db: TestDb::new().await,
        kernel_db: first.kernel_db.clone(),
        store_id,
        token: first.token.clone(),
        publishable: first.publishable.clone(),
        app: first.app.clone(),
    }
}

async fn seed_clerk(shop: &Shop) {
    let user_id = Uuid::now_v7();
    let role_id = Uuid::now_v7();
    let assignment_id = Uuid::now_v7();
    let password_hash = hash_password("correct-horse").expect("hash");
    let global = shop.kernel_db.begin_global().await.expect("global");
    let dialect = shop.db.db().dialect();
    let backend = match dialect {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    };
    let user_sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
             VALUES ($1::uuid, 'clerk@example.com', $2, 'Clerk', 'User', 'active', 0, 1, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
             VALUES (?, 'clerk@example.com', ?, 'Clerk', 'User', 'active', 0, 1, datetime('now'), datetime('now'))"
        }
    };
    let user_val = match dialect {
        ecom_db::Dialect::Postgres => user_id.to_string().into(),
        ecom_db::Dialect::Sqlite => user_id.as_bytes().to_vec().into(),
    };
    global
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            user_sql,
            [user_val, password_hash.into()],
        ))
        .await
        .expect("user");
    global.commit().await.expect("commit user");
    let ctx = TenantContext::new(shop.store_id, "system:test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("tenant");
    let role_sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'store', 'clerk', '[]'::jsonb, false, true, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES (?, ?, 'store', 'clerk', '[]', 0, 1, datetime('now'), datetime('now'))"
        }
    };
    let (role_val, store_val, assign_val, user_val): (
        sea_orm::Value,
        sea_orm::Value,
        sea_orm::Value,
        sea_orm::Value,
    ) = match dialect {
        ecom_db::Dialect::Postgres => (
            role_id.to_string().into(),
            shop.store_id.to_string().into(),
            assignment_id.to_string().into(),
            user_id.to_string().into(),
        ),
        ecom_db::Dialect::Sqlite => (
            role_id.as_bytes().to_vec().into(),
            shop.store_id.as_bytes().to_vec().into(),
            assignment_id.as_bytes().to_vec().into(),
            user_id.as_bytes().to_vec().into(),
        ),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            role_sql,
            [role_val, store_val.clone()],
        ))
        .await
        .expect("role");
    let assign_sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 'system', NULL, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'system', NULL, datetime('now'), datetime('now'))"
        }
    };
    let role_val = match dialect {
        ecom_db::Dialect::Postgres => role_id.to_string().into(),
        ecom_db::Dialect::Sqlite => role_id.as_bytes().to_vec().into(),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            assign_sql,
            [assign_val, store_val, role_val, user_val],
        ))
        .await
        .expect("assignment");
    tx.commit().await.expect("commit role");
}

#[tokio::test]
async fn openapi_lists_catalog_paths() {
    let shop = shop("docs@example.com", "Docs Store").await;
    let (_, admin) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/openapi.json",
        &[],
        None,
        None,
    )
    .await;
    let paths = admin["paths"].as_object().expect("paths");
    assert!(paths.contains_key("/api/v1/admin/products"));
    assert!(paths.contains_key("/api/v1/admin/products/{id}/activate"));
    let (_, store) = call(
        shop.app,
        "GET",
        "/api/v1/store/openapi.json",
        &[],
        None,
        None,
    )
    .await;
    let paths = store["paths"].as_object().expect("store paths");
    assert!(paths.contains_key("/api/v1/store/products/{id_or_slug}"));
}

#[test]
fn validation_error_includes_fields() {
    use ecom_api::ApiError;
    use ecom_kernel::ports::dto::WorkflowError;
    let err = ApiError::from_workflow(WorkflowError::invalid("name", "is required"));
    assert_eq!(err.status.as_u16(), 422);
    assert_eq!(err.code, "validation_error");
    assert_eq!(err.fields["name"], ["is required"]);
    let unknown = ApiError::from_workflow(WorkflowError::new("no_such_code", "secret"));
    assert_eq!(unknown.status.as_u16(), 500);
    assert_eq!(unknown.code, "internal_error");
    assert!(unknown.fields.is_empty());
}

async fn rejected_field(path: &str, body: serde_json::Value, field: &str) {
    let shop = shop("fields@example.com", "Field Store").await;
    let (status, out) = call(
        shop.app.clone(),
        "POST",
        path,
        &admin(&shop),
        Some(serde_json::to_vec(&body).unwrap()),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["code"], "validation_error");
    assert!(out["error"]["fields"][field].is_array(), "{out}");
}

#[tokio::test]
async fn category_blank_name_has_field() {
    rejected_field("/api/v1/admin/categories", serde_json::json!({ "name": "  " }), "name").await;
}

#[tokio::test]
async fn option_type_blank_label_has_field() {
    rejected_field("/api/v1/admin/option_types", serde_json::json!({ "label": "  " }), "label").await;
}

#[tokio::test]
async fn colliding_option_type_slugs() {
    let shop = shop("slugs@example.com", "Slug Store").await;
    let headers = admin(&shop);
    let create = |label: &str| {
        let body = serde_json::to_vec(&serde_json::json!({"label": label, "values": ["A"]})).unwrap();
        call(shop.app.clone(), "POST", "/api/v1/admin/option_types", &headers, Some(body), Some("application/json"))
    };
    let (status, first) = create("Shoe Size").await;
    assert_eq!(status, 201, "{first}");
    let (status, second) = create("shoe-size").await;
    assert_eq!(status, 201, "{second}");
    assert_eq!(first["name"], "shoe-size");
    assert_eq!(second["name"], "shoe-size-2");
    let ((a, third), (b, fourth)) = tokio::join!(create("Shoe size"), create("SHOE SIZE"));
    assert_eq!((a, b), (201, 201), "{third} {fourth}");
    let mut names = [third["name"].as_str().unwrap(), fourth["name"].as_str().unwrap()];
    names.sort();
    assert_eq!(names, ["shoe-size-3", "shoe-size-4"]);
}
