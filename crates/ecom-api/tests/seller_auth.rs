use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ecom_api::{AppState, ServerSettings, build_router};
use ecom_identity::sellers::{accept_seller_invitation, invite_seller_member, seed_seller_roles};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    _test_db: TestDb,
    db: Db,
    keys: AuthKeys,
    app: Router,
    store_id: Uuid,
    user_id: Uuid,
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    };
    let response = app.clone().oneshot(request.unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn marketplace_fixture(email: &str) -> Fixture {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Northwind".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let files = std::env::temp_dir().join(format!("ecom-seller-auth-{}", setup.store_id));
    let state = AppState::commerce(db.clone(), keys.clone(), files);
    let settings = ServerSettings {
        marketplace: true,
        ..(*state.settings).clone()
    };
    Fixture {
        _test_db: test_db,
        db,
        keys,
        app: build_router(state.with_settings(settings)),
        store_id: setup.store_id,
        user_id: setup.user_id,
    }
}

async fn insert_seller(db: &Db, store_id: Uuid, name: &str, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    let ctx = TenantContext::new(store_id, "test");
    let tx = db.begin(&ctx).await.expect("tx");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, $4, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES (?, ?, ?, ?, datetime('now'), datetime('now'))"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            id.to_string().into(),
            store_id.to_string().into(),
            name.to_string().into(),
            slug.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            id.as_bytes().to_vec().into(),
            store_id.as_bytes().to_vec().into(),
            name.to_string().into(),
            slug.to_string().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            values,
        ))
        .await
        .expect("seller");
    tx.commit().await.expect("commit");
    id
}

async fn invite_owner(db: &Db, store_id: Uuid, seller_id: Uuid, email: &str) -> String {
    let ctx = TenantContext::new(store_id, "test");
    let mut tx = db.begin(&ctx).await.expect("tx");
    seed_seller_roles(&mut tx, seller_id).await.expect("seed");
    let owner = ecom_identity::sellers::seller_owner_role(&mut tx, seller_id)
        .await
        .expect("owner");
    let invite = invite_seller_member(&mut tx, seller_id, email, owner)
        .await
        .expect("invite");
    tx.commit().await.expect("commit");
    invite.token
}

async fn create_other_store(db: &Db) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = db
        .begin(&TenantContext::new(id, "system:test"))
        .await
        .unwrap();
    ecom_stores::create_store(
        &mut tx,
        ecom_stores::NewStore {
            id,
            name: "Seller Shop".into(),
            country_code: "US".into(),
            currency: None,
            locale: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn seller_token_is_refused_on_admin_me() {
    let shop = marketplace_fixture("owner-a@example.com").await;
    let seller_id = insert_seller(&shop.db, shop.store_id, "Ada", "ada").await;
    let token = invite_owner(&shop.db, shop.store_id, seller_id, "seller-a@example.com").await;
    let accepted = accept_seller_invitation(
        &shop.db,
        &shop.keys,
        &token,
        "correct-horse-seller",
        Some("Ada"),
        Some("Seller"),
        None,
    )
    .await
    .expect("accept");

    let (status, body) = call(
        &shop.app,
        "GET",
        "/api/v1/admin/me",
        &[("authorization", bearer(&accepted.access_token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16(), "{body}");
    assert_eq!(body["error"]["code"], "invalid_token");
}

#[tokio::test]
async fn seller_session_cannot_select_a_foreign_seller() {
    let shop = marketplace_fixture("owner-b@example.com").await;
    let seller_id = insert_seller(&shop.db, shop.store_id, "Ada", "ada").await;
    let other_id = insert_seller(&shop.db, shop.store_id, "Bea", "bea").await;
    let token = invite_owner(&shop.db, shop.store_id, seller_id, "seller-b@example.com").await;
    accept_seller_invitation(
        &shop.db,
        &shop.keys,
        &token,
        "correct-horse-seller",
        Some("Ada"),
        Some("Seller"),
        None,
    )
    .await
    .expect("accept");

    let (status, login) = call(
        &shop.app,
        "POST",
        "/api/v1/seller/auth/login",
        &[],
        Some(json!({
            "email": "seller-b@example.com",
            "password": "correct-horse-seller"
        })),
    )
    .await;
    assert_eq!(status, 200, "{login}");
    let access = login["access_token"].as_str().unwrap();

    let (own_status, own) = call(
        &shop.app,
        "GET",
        "/api/v1/seller/me",
        &[
            ("authorization", bearer(access)),
            ("x-ecom-seller-id", seller_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(own_status, 200, "{own}");
    let permissions = own["permissions"].as_array().cloned().unwrap_or_default();
    for key in [
        "read_seller_team",
        "write_seller_team",
        "read_product_types",
        "read_delivery_methods",
        "write_delivery_methods",
        "read_package_types",
        "write_package_types",
    ] {
        assert!(
            permissions.iter().any(|value| value.as_str() == Some(key)),
            "owner missing {key}: {own}"
        );
    }

    let (foreign_status, foreign) = call(
        &shop.app,
        "GET",
        "/api/v1/seller/me",
        &[
            ("authorization", bearer(access)),
            ("x-ecom-seller-id", other_id.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(foreign_status, 403, "{foreign}");
    assert_eq!(foreign["error"]["code"], "access_denied");
}

#[tokio::test]
async fn staff_plus_seller_cannot_select_the_seller_only_store_on_admin() {
    let shop = marketplace_fixture("staff-seller@example.com").await;
    let other = create_other_store(&shop.db).await;
    let seller_id = insert_seller(&shop.db, other, "Ada", "ada").await;
    let token = invite_owner(&shop.db, other, seller_id, "staff-seller@example.com").await;
    accept_seller_invitation(
        &shop.db,
        &shop.keys,
        &token,
        "correct-horse",
        Some("Ada"),
        Some("Lovelace"),
        None,
    )
    .await
    .expect("accept");

    let (login_status, login) = call(
        &shop.app,
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(json!({
            "email": "staff-seller@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(login_status, 200, "{login}");
    let stores = login["stores"].as_array().cloned().unwrap_or_default();
    let store_ids: Vec<&str> = stores
        .iter()
        .filter_map(|store| store["id"].as_str())
        .collect();
    assert_eq!(store_ids, vec![shop.store_id.to_string()]);

    let access = login["access_token"].as_str().unwrap();
    let (me_status, me) = call(
        &shop.app,
        "GET",
        "/api/v1/admin/me",
        &[("authorization", bearer(access))],
        None,
    )
    .await;
    assert_eq!(me_status, 200, "{me}");
    let me_ids: Vec<&str> = me["stores"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|store| store["id"].as_str())
        .collect();
    assert_eq!(me_ids, vec![shop.store_id.to_string()]);

    let (denied_status, denied) = call(
        &shop.app,
        "GET",
        "/api/v1/admin/store",
        &[
            ("authorization", bearer(access)),
            ("x-ecom-store-id", other.to_string()),
        ],
        None,
    )
    .await;
    assert_eq!(denied_status, 403, "{denied}");
    assert_eq!(denied["error"]["code"], "access_denied");
    let _ = shop.user_id;
}

#[tokio::test]
async fn marketplace_content_types_must_be_media_types() {
    let shop = marketplace_fixture("types@example.com").await;
    let (login_status, login) = call(
        &shop.app,
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(json!({
            "email": "types@example.com",
            "password": "correct-horse"
        })),
    )
    .await;
    assert_eq!(login_status, 200, "{login}");
    let access = login["access_token"].as_str().unwrap();
    let headers = [
        ("authorization", bearer(access)),
        ("x-ecom-store-id", shop.store_id.to_string()),
    ];
    let (get_status, store) = call(&shop.app, "GET", "/api/v1/admin/store", &headers, None).await;
    assert_eq!(get_status, 200, "{store}");
    let lock_version = store["lock_version"].as_i64().unwrap();

    let (bad_status, bad) = call(
        &shop.app,
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(json!({
            "lock_version": lock_version,
            "seller_digital_asset_content_types": ["not-a-type"]
        })),
    )
    .await;
    assert_eq!(bad_status, 422, "{bad}");
    assert_eq!(bad["error"]["code"], "validation_error");

    let (ok_status, ok) = call(
        &shop.app,
        "PATCH",
        "/api/v1/admin/store",
        &headers,
        Some(json!({
            "lock_version": lock_version,
            "seller_digital_asset_content_types": ["application/pdf", "image/*"]
        })),
    )
    .await;
    assert_eq!(ok_status, 200, "{ok}");
}
