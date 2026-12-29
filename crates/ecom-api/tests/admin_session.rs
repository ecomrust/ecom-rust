use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use ecom_api::{AppState, ServerSettings, build_router};
use ecom_identity::{AuthKeys, SetupInput, SetupResult, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    _test_db: TestDb,
    db: Db,
    keys: AuthKeys,
    app: Router,
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn set_cookie(&self) -> &str {
        self.headers["set-cookie"].to_str().unwrap()
    }

    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or_default()
    }
}

async fn empty() -> Fixture {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let app = build_router(AppState::foundation(db.clone(), keys.clone()));
    Fixture {
        _test_db: test_db,
        db,
        keys,
        app,
    }
}

async fn seeded() -> (Fixture, SetupResult) {
    let fixture = empty().await;
    let token = issue_setup_token(&fixture.db, &fixture.keys).await.unwrap();
    let setup = consume_setup(
        &fixture.db,
        &fixture.keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Northwind".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    (fixture, setup)
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let uri = if path.starts_with("/api/") {
        path.to_string()
    } else {
        format!("/api/v1/admin{path}")
    };
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    };
    let response = app.clone().oneshot(request.unwrap()).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Reply {
        status: parts.status.as_u16(),
        headers: parts.headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

fn credentials() -> Option<Value> {
    Some(json!({ "email": "owner@example.com", "password": "correct-horse" }))
}

async fn login(app: &Router) -> Reply {
    let reply = call(app, "POST", "/auth/login", &[], credentials()).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply
}

fn bearer(reply: &Reply) -> String {
    format!("Bearer {}", reply.body["access_token"].as_str().unwrap())
}

#[tokio::test]
async fn login_returns_the_auth_contract_and_refresh_cookie() {
    let (fixture, setup) = seeded().await;
    let reply = call(
        &fixture.app,
        "POST",
        "/auth/login",
        &[("idempotency-key", "ignored")],
        credentials(),
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["expires_in"], 300);
    assert_eq!(
        reply.body["user"],
        json!({
            "id": setup.user_id.to_string(),
            "email": "owner@example.com",
            "first_name": "Ada",
            "last_name": "Lovelace",
        })
    );
    assert_eq!(
        reply.body["stores"],
        json!([{ "id": setup.store_id.to_string(), "name": "Northwind" }])
    );
    assert!(reply.body.get("refresh_token").is_none());
    let cookie = reply.set_cookie();
    for part in [
        "ecom_admin_refresh=rt_",
        "HttpOnly",
        "Path=/api/v1/admin/auth",
        "SameSite=Strict",
        "Max-Age=1209600",
        "Secure",
    ] {
        assert!(cookie.contains(part), "{cookie}");
    }
    assert_eq!(reply.headers["cache-control"], "no-store");

    let failed = call(
        &fixture.app,
        "POST",
        "/auth/login",
        &[],
        Some(json!({ "email": "owner@example.com", "password": "wrong-password" })),
    )
    .await;
    assert_eq!((failed.status, failed.code()), (401, "invalid_credentials"));
    assert_eq!(failed.headers["cache-control"], "no-store");
}

#[tokio::test]
async fn only_http_development_drops_secure_from_the_cookie() {
    let (fixture, _) = seeded().await;
    for (development, url, secure) in [
        (true, "http://localhost:8080", false),
        (true, "https://shop.example.com", true),
        (false, "http://shop.example.com", true),
        (false, "https://shop.example.com", true),
    ] {
        let state = AppState::foundation(fixture.db.clone(), fixture.keys.clone());
        let settings = ServerSettings {
            public_url: url.into(),
            development,
            ..(*state.settings).clone()
        };
        let app = build_router(state.with_settings(settings));
        let reply = login(&app).await;
        assert_eq!(
            reply.set_cookie().contains("Secure"),
            secure,
            "{development} {url}"
        );
    }
}

#[tokio::test]
async fn me_works_with_and_without_a_store() {
    let (fixture, setup) = seeded().await;
    let session = login(&fixture.app).await;
    let auth = bearer(&session);
    let auth = ("authorization", auth.as_str());
    let store = json!({ "id": setup.store_id.to_string(), "name": "Northwind" });

    let bare = call(&fixture.app, "GET", "/me", &[auth], None).await;
    assert_eq!(bare.status, 200, "{}", bare.body);
    assert_eq!(bare.body["user"], session.body["user"]);
    assert_eq!(bare.body["stores"], json!([store]));
    assert_eq!(bare.body.get("current"), Some(&Value::Null));
    assert_eq!(bare.body["permissions"], json!([]));

    let id = setup.store_id.to_string();
    let scoped = call(
        &fixture.app,
        "GET",
        "/me",
        &[auth, ("x-ecom-store-id", &id)],
        None,
    )
    .await;
    assert_eq!(scoped.status, 200, "{}", scoped.body);
    assert_eq!(scoped.body["current"], store);
    let permissions: Vec<String> =
        serde_json::from_value(scoped.body["permissions"].clone()).unwrap();
    assert!(permissions.contains(&"write_products".to_string()));
    assert!(permissions.is_sorted());

    let foreign = Uuid::now_v7().to_string();
    let denied = call(
        &fixture.app,
        "GET",
        "/me",
        &[auth, ("x-ecom-store-id", &foreign)],
        None,
    )
    .await;
    assert_eq!((denied.status, denied.code()), (403, "access_denied"));

    let anonymous = call(&fixture.app, "GET", "/me", &[], None).await;
    assert_eq!(anonymous.status, 401);

    let scopes = vec!["read_products".to_string()];
    let key = ecom_identity::create_secret_key(
        &fixture.db,
        &fixture.keys,
        setup.store_id,
        "robot",
        &scopes,
    )
    .await
    .unwrap();
    let header = format!("Bearer {}", key.plaintext_token);
    let robot = call(
        &fixture.app,
        "GET",
        "/me",
        &[("authorization", &header)],
        None,
    )
    .await;
    assert_eq!(robot.status, 200, "{}", robot.body);
    assert_eq!(robot.body.get("user"), Some(&Value::Null));
    assert_eq!(robot.body["api_key"], json!({ "id": key.id.to_string() }));
    assert_eq!(robot.body["current"], store);
    assert_eq!(robot.body["permissions"], json!(["read_products"]));
}
