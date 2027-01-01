use std::path::PathBuf;

use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use ecom_api::{AppState, build_router};
use ecom_app::secrets::resolve_secrets;
use ecom_app::{Config, KeyEntry};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ecom-secrets-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join(".ecom/dev-secrets.toml")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn key(byte: u8) -> String {
    base64::engine::general_purpose::STANDARD.encode([byte; 32])
}

fn production() -> Config {
    let mut config = Config {
        mode: "production".into(),
        ..Config::default()
    };
    config.server.public_url = Some("https://shop.example.com/".into());
    config.auth.jwt_keys = vec![KeyEntry {
        id: "k1".into(),
        key: key(1),
    }];
    config.auth.token_pepper = Some(key(2));
    config.secrets.keys = vec![KeyEntry {
        id: "s1".into(),
        key: key(3),
    }];
    config.secrets.signing_key = Some(key(4));
    config
}

#[test]
fn development_secrets_persist_in_a_private_file() {
    let dir = Dir::new();
    let config = Config::default();
    let first = resolve_secrets(&config, &dir.0).unwrap();
    let second = resolve_secrets(&config, &dir.0).unwrap();
    assert_eq!(first.keys.pepper(), second.keys.pepper());
    assert_eq!(first.settings.secret_keys, second.settings.secret_keys);
    assert_eq!(first.settings.signing_key, second.settings.signing_key);
    let sealed = first
        .settings
        .secrets
        .seal(
            Uuid::nil(),
            "payments",
            "token",
            Uuid::nil(),
            b"token-bytes",
        )
        .expect("seal with resolved keys");
    let opened = second
        .settings
        .secrets
        .open(Uuid::nil(), "payments", "token", Uuid::nil(), &sealed)
        .expect("open with the same resolved keys");
    assert_eq!(opened, b"token-bytes");
    let token = first
        .keys
        .issue_access("admin_api", Uuid::nil(), Uuid::nil(), 1, 300)
        .unwrap();
    second.keys.verify_access(&token, "admin_api").unwrap();
    assert_eq!(first.settings.public_url, "http://localhost:8080");
    assert!(first.settings.development);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(std::fs::read_dir(dir.0.join(".ecom")).unwrap().count(), 1);

    std::fs::write(dir.file(), "not [ toml").unwrap();
    assert!(resolve_secrets(&config, &dir.0).is_err());
}

#[test]
fn racing_development_loads_share_one_file() {
    let dir = Dir::new();
    let peppers: Vec<_> = (0..8)
        .map(|_| {
            let path = dir.0.clone();
            std::thread::spawn(move || {
                resolve_secrets(&Config::default(), &path)
                    .unwrap()
                    .keys
                    .pepper()
                    .to_vec()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert!(peppers.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(std::fs::read_dir(dir.0.join(".ecom")).unwrap().count(), 1);
}

#[test]
fn production_names_every_missing_secret() {
    let dir = Dir::new();
    let config = Config {
        mode: "production".into(),
        ..Config::default()
    };
    let err = resolve_secrets(&config, &dir.0).unwrap_err();
    for name in [
        "server.public_url",
        "auth.jwt_keys",
        "auth.token_pepper",
        "secrets.keys",
        "secrets.signing_key",
    ] {
        assert!(err.contains(name), "{err}");
    }
    let resolved = resolve_secrets(&production(), &dir.0).unwrap();
    assert_eq!(resolved.settings.public_url, "https://shop.example.com");
    assert!(!resolved.settings.development);
    assert!(!dir.0.join(".ecom").exists());

    let mut short = production();
    short.auth.token_pepper = Some("c2hvcnQ=".into());
    let err = resolve_secrets(&short, &dir.0).unwrap_err();
    assert!(err.contains("auth.token_pepper") && !err.contains("c2hvcnQ="));
}

#[test]
fn config_debug_hides_key_material() {
    let shown = format!("{:?}", production());
    for byte in 1..=4 {
        assert!(!shown.contains(&key(byte)), "{shown}");
    }
    assert!(shown.contains("k1"));
}

#[test]
fn jwt_verification_follows_kid() {
    let old = [7u8; 32];
    let new = [8u8; 32];
    let pepper = [9u8; 32];
    let before = AuthKeys::from_config(vec![("old".into(), old)], pepper).unwrap();
    let rotated =
        AuthKeys::from_config(vec![("new".into(), new), ("old".into(), old)], pepper).unwrap();
    let after = AuthKeys::from_config(vec![("new".into(), new)], pepper).unwrap();
    let issue = |keys: &AuthKeys| {
        keys.issue_access("admin_api", Uuid::nil(), Uuid::nil(), 1, 300)
            .unwrap()
    };
    let legacy = issue(&before);
    rotated.verify_access(&legacy, "admin_api").unwrap();
    assert!(after.verify_access(&legacy, "admin_api").is_err());
    after.verify_access(&issue(&rotated), "admin_api").unwrap();
}

async fn create_cart(app: axum::Router, api_key: &str) -> (u16, bool, Vec<u8>) {
    let request = Request::post("/api/v1/store/carts")
        .header("x-ecom-api-key", api_key)
        .header("idempotency-key", "replay-me")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let replayed = response.headers().contains_key("idempotent-replayed");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, replayed, body.to_vec())
}

#[tokio::test]
async fn idempotent_responses_replay_across_states_with_the_same_secrets() {
    let dir = Dir::new();
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let config = production();
    let first = resolve_secrets(&config, &dir.0).unwrap();
    let token = issue_setup_token(&db, &first.keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &first.keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Shop".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let state = |config: &Config| {
        let secrets = resolve_secrets(config, &dir.0).unwrap();
        build_router(
            AppState::commerce(db.clone(), secrets.keys, dir.0.join("files"))
                .with_settings(secrets.settings),
        )
    };
    let (status, replayed, body) = create_cart(state(&config), &setup.publishable_key).await;
    assert_eq!((status, replayed), (201, false));

    let mut rotated = config.clone();
    rotated.secrets.keys.insert(
        0,
        KeyEntry {
            id: "s2".into(),
            key: key(5),
        },
    );
    let (status, replayed, again) = create_cart(state(&rotated), &setup.publishable_key).await;
    assert_eq!((status, replayed), (201, true));
    assert_eq!(body, again);

    let derived = AppState::foundation(db.clone(), first.keys.clone());
    let twin = AppState::foundation(db, first.keys);
    assert_eq!(derived.settings.secret_keys, twin.settings.secret_keys);
}
