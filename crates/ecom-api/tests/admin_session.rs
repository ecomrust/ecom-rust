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

    fn cookie(&self) -> String {
        self.set_cookie().split(';').next().unwrap().to_string()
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

fn setup_body(token: &str) -> Value {
    json!({
        "setup_token": token,
        "email": "owner@example.com",
        "password": "correct-horse",
        "first_name": "Ada",
        "last_name": "Lovelace",
        "store_name": "Northwind",
        "country_code": "IN",
    })
}

async fn refresh(app: &Router, cookie: &str) -> Reply {
    call(app, "POST", "/auth/refresh", &[("cookie", cookie)], None).await
}

async fn me(app: &Router, session: &Reply) -> Reply {
    call(
        app,
        "GET",
        "/me",
        &[("authorization", &bearer(session))],
        None,
    )
    .await
}

async fn sql(fixture: &Fixture, postgres: &str, sqlite: &str) {
    use sea_orm::ConnectionTrait;
    let pool = fixture.db.pool();
    let statement = match pool.dialect() {
        ecom_db::Dialect::Postgres => postgres,
        ecom_db::Dialect::Sqlite => sqlite,
    };
    pool.conn().execute_unprepared(statement).await.unwrap();
}

fn app_with(fixture: &Fixture, development: bool, public_url: &str) -> Router {
    let state = AppState::foundation(fixture.db.clone(), fixture.keys.clone());
    let settings = ServerSettings {
        public_url: public_url.into(),
        development,
        ..(*state.settings).clone()
    };
    build_router(state.with_settings(settings))
}

#[tokio::test]
async fn setup_creates_the_owner_and_a_refreshable_session() {
    let fixture = empty().await;
    let app = &fixture.app;
    let status = call(app, "GET", "/auth/setup", &[], None).await;
    assert_eq!(status.body, json!({ "setup_required": true }));
    assert_eq!(status.headers["cache-control"], "no-store");

    let countries = call(app, "GET", "/auth/setup/countries", &[], None).await;
    let india = countries.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|country| country["code"] == "IN")
        .unwrap()
        .clone();
    assert_eq!(
        india,
        json!({ "code": "IN", "name": "India", "currency": "INR", "locale": "en" })
    );

    let token = issue_setup_token(&fixture.db, &fixture.keys).await.unwrap();
    let bad = call(app, "POST", "/auth/setup", &[], Some(setup_body("st_bad"))).await;
    assert_eq!((bad.status, bad.code()), (404, "setup_unavailable"));

    let mut short = setup_body(&token);
    short["password"] = json!("short");
    let short = call(app, "POST", "/auth/setup", &[], Some(short)).await;
    assert_eq!((short.status, short.code()), (422, "validation_error"));

    let done = call(app, "POST", "/auth/setup", &[], Some(setup_body(&token))).await;
    assert_eq!(done.status, 200, "{}", done.body);
    assert_eq!(done.body["expires_in"], 300);
    assert_eq!(done.body["stores"][0]["name"], "Northwind");
    assert!(done.body.get("publishable_key").is_none());

    let status = call(app, "GET", "/auth/setup", &[], None).await;
    assert_eq!(status.body, json!({ "setup_required": false }));
    let reused = call(app, "POST", "/auth/setup", &[], Some(setup_body(&token))).await;
    assert_eq!((reused.status, reused.code()), (404, "setup_unavailable"));

    let refreshed = refresh(app, &format!("theme=dark; {}", done.cookie())).await;
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    let store = done.body["stores"][0]["id"].as_str().unwrap();
    let context = call(
        app,
        "GET",
        "/dashboard_context",
        &[
            ("authorization", &bearer(&refreshed)),
            ("x-ecom-store-id", store),
        ],
        None,
    )
    .await;
    assert_eq!(context.status, 200, "{}", context.body);
    assert_eq!(
        context.body,
        json!({
            "store_id": store,
            "name": "Northwind",
            "timezone": "UTC",
            "default_currency": "INR",
            "currencies": ["INR"],
            "content_locale": "en",
            "locales": ["en"],
            "default_country": "IN",
        })
    );
    let foreign = Uuid::now_v7().to_string();
    let denied = call(
        app,
        "GET",
        "/dashboard_context",
        &[
            ("authorization", &bearer(&refreshed)),
            ("x-ecom-store-id", &foreign),
        ],
        None,
    )
    .await;
    assert_eq!((denied.status, denied.code()), (403, "access_denied"));
}

#[tokio::test]
async fn refresh_rotates_and_reuse_revokes_the_session() {
    let (fixture, _) = seeded().await;
    let app = &fixture.app;
    let missing = call(app, "POST", "/auth/refresh", &[], None).await;
    assert_eq!(
        (missing.status, missing.code()),
        (401, "invalid_refresh_token")
    );

    let first = login(app).await;
    let body_only = call(
        app,
        "POST",
        "/auth/refresh",
        &[],
        Some(json!({ "refresh_token": first.cookie().split('=').nth(1).unwrap() })),
    )
    .await;
    assert_eq!(body_only.status, 401);

    let second = refresh(app, &first.cookie()).await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_ne!(second.cookie(), first.cookie());
    assert_ne!(second.body["access_token"], first.body["access_token"]);
    assert_eq!(second.body["user"], first.body["user"]);

    let racing = refresh(app, &first.cookie()).await;
    assert_eq!((racing.status, racing.code()), (409, "refresh_in_progress"));
    assert!(!racing.headers.contains_key("set-cookie"));
    assert_eq!(me(app, &second).await.status, 200);

    sql(
        &fixture,
        "UPDATE refresh_tokens SET consumed_at = now() - interval '11 seconds' WHERE consumed_at IS NOT NULL",
        "UPDATE refresh_tokens SET consumed_at = datetime('now', '-11 seconds') WHERE consumed_at IS NOT NULL",
    )
    .await;
    let reused = refresh(app, &first.cookie()).await;
    assert_eq!(
        (reused.status, reused.code()),
        (401, "invalid_refresh_token")
    );
    assert_eq!(me(app, &second).await.status, 401);
    assert_eq!(refresh(app, &second.cookie()).await.status, 401);
}

#[tokio::test]
async fn refresh_refuses_changed_credentials_and_expired_tokens() {
    let (fixture, _) = seeded().await;
    let session = login(&fixture.app).await;
    sql(
        &fixture,
        "UPDATE refresh_tokens SET expires_at = now() - interval '1 second'",
        "UPDATE refresh_tokens SET expires_at = datetime('now', '-1 second')",
    )
    .await;
    assert_eq!(refresh(&fixture.app, &session.cookie()).await.status, 401);

    let session = login(&fixture.app).await;
    let bump = "UPDATE users SET credential_version = credential_version + 1";
    sql(&fixture, bump, bump).await;
    let refused = refresh(&fixture.app, &session.cookie()).await;
    assert_eq!(
        (refused.status, refused.code()),
        (401, "invalid_refresh_token")
    );
}

#[tokio::test]
async fn logout_clears_the_cookie_for_any_token() {
    let (fixture, _) = seeded().await;
    let app = &fixture.app;
    let session = login(app).await;
    let cookie = session.cookie();
    for headers in [
        vec![("cookie", cookie.as_str())],
        vec![("cookie", "ecom_admin_refresh=rt_unknown")],
        vec![],
    ] {
        let out = call(app, "POST", "/auth/logout", &headers, None).await;
        assert_eq!(out.status, 204);
        let cleared = out.set_cookie();
        assert!(cleared.starts_with("ecom_admin_refresh=;"), "{cleared}");
        assert!(cleared.contains("Max-Age=0") && cleared.contains("Path=/api/v1/admin/auth"));
    }
    assert_eq!(me(app, &session).await.status, 401);
    assert_eq!(refresh(app, &cookie).await.status, 401);

    let session = login(app).await;
    let auth = bearer(&session);
    let out = call(
        app,
        "POST",
        "/auth/logout",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(out.status, 204);
    assert_eq!(refresh(app, &session.cookie()).await.status, 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refreshes_have_one_winner() {
    let (fixture, _) = seeded().await;
    let session = login(&fixture.app).await;
    let cookie = session.cookie();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let (app, cookie) = (fixture.app.clone(), cookie.clone());
        tasks.spawn(async move { refresh(&app, &cookie).await });
    }
    let mut winner = None;
    while let Some(reply) = tasks.join_next().await {
        let reply = reply.unwrap();
        match reply.status {
            200 => assert!(winner.replace(reply).is_none()),
            409 => assert_eq!(reply.code(), "refresh_in_progress"),
            other => panic!("{other} {}", reply.body),
        }
    }
    let winner = winner.unwrap();
    assert_eq!(refresh(&fixture.app, &winner.cookie()).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logout_wins_against_a_concurrent_refresh() {
    let (fixture, _) = seeded().await;
    let app = &fixture.app;
    for _ in 0..8 {
        let session = login(app).await;
        let cookie = session.cookie();
        let headers = [("cookie", cookie.as_str())];
        let (refreshed, out) = tokio::join!(
            refresh(app, &cookie),
            call(app, "POST", "/auth/logout", &headers, None),
        );
        assert_eq!(out.status, 204);
        assert_eq!(me(app, &session).await.status, 401);
        match refreshed.status {
            200 => {
                assert_eq!(me(app, &refreshed).await.status, 401);
                assert_eq!(refresh(app, &refreshed.cookie()).await.status, 401);
            }
            401 => {}
            other => panic!("{other} {}", refreshed.body),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_setups_create_one_owner() {
    let fixture = empty().await;
    let token = issue_setup_token(&fixture.db, &fixture.keys).await.unwrap();
    let (a, b) = tokio::join!(
        call(
            &fixture.app,
            "POST",
            "/auth/setup",
            &[],
            Some(setup_body(&token))
        ),
        call(
            &fixture.app,
            "POST",
            "/auth/setup",
            &[],
            Some(setup_body(&token))
        ),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [200, 404], "{} {}", a.body, b.body);
}

#[tokio::test]
async fn auth_posts_require_a_trusted_origin() {
    let (fixture, _) = seeded().await;
    let app = app_with(&fixture, false, "https://shop.example.com");
    for path in [
        "/auth/login",
        "/auth/setup",
        "/auth/refresh",
        "/auth/logout",
    ] {
        for headers in [
            vec![("origin", "https://evil.example.com")],
            vec![("origin", "null")],
            vec![("sec-fetch-site", "same-site")],
            vec![
                ("origin", "http://other.example.com"),
                ("host", "other.example.com"),
            ],
        ] {
            let reply = call(&app, "POST", path, &headers, credentials()).await;
            assert_eq!(
                (reply.status, reply.code()),
                (403, "origin_not_allowed"),
                "{path}"
            );
        }
        let ok = call(
            &app,
            "POST",
            path,
            &[
                ("origin", "https://shop.example.com"),
                ("sec-fetch-site", "same-origin"),
            ],
            credentials(),
        )
        .await;
        assert_ne!(ok.status, 403, "{path}");
    }

    let dev = app_with(&fixture, true, "http://localhost:8080");
    let local = [
        ("origin", "http://127.0.0.1:8080"),
        ("host", "127.0.0.1:8080"),
    ];
    assert_eq!(
        call(&dev, "POST", "/auth/logout", &local, None)
            .await
            .status,
        204
    );
    let foreign = [
        ("origin", "http://127.0.0.1:9000"),
        ("host", "127.0.0.1:8080"),
    ];
    assert_eq!(
        call(&dev, "POST", "/auth/logout", &foreign, None)
            .await
            .status,
        403
    );
}
