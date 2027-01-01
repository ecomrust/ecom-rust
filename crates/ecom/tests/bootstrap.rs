use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ecom_test_support::{Dialect, TestDb};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};

fn ecom_bin() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_ecom")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_ecom"))
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_ecom").into())
}

struct Workdir {
    dir: PathBuf,
    url: String,
    port: u16,
}

impl Workdir {
    fn new(db: &TestDb) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ecom-bootstrap-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let work = Self {
            dir,
            url: db.app_url().to_string(),
            port,
        };
        // `ecom migrate` also creates the job tables the server's workers use.
        let migrated = work
            .command(&["migrate"])
            .env("ECOM_DATABASE__MIGRATION_URL", db.owner_url())
            .output()
            .unwrap();
        assert!(
            migrated.status.success(),
            "{}",
            String::from_utf8_lossy(&migrated.stderr)
        );
        work
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ecom_bin());
        command
            .args(args)
            .current_dir(&self.dir)
            .env("ECOM_MODE", "development")
            .env("ECOM_DATABASE__URL", &self.url)
            .env_remove("ECOM_DATABASE__MIGRATION_URL")
            .env_remove("ECOM_JOBS__ENABLED")
            .env("ECOM_SERVER__BIND", format!("127.0.0.1:{}", self.port))
            .env("ECOM_FILES_ROOT", self.dir.join("files"));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> (String, String) {
        let output = self.run(args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {stderr}");
        (stdout, stderr)
    }

    fn start(&self) -> Server {
        let mut child = self
            .command(&["server"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (stdout, out) = drain(child.stdout.take().unwrap());
        let (stderr, err) = drain(child.stderr.take().unwrap());
        let mut server = Server {
            child,
            stdout,
            stderr,
            readers: vec![out, err],
        };
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(120) {
            if let Some(status) = server.child.try_wait().unwrap() {
                server.join();
                panic!(
                    "server exited with {status}: {}",
                    server.stderr.lock().unwrap()
                );
            }
            if request(self.port, "GET", "/health/live", &[], None).is_ok_and(|r| r.status == 200) {
                return server;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("server did not start: {}", server.stderr.lock().unwrap());
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        request(
            self.port,
            method,
            path,
            headers,
            body.map(|b| b.to_string()),
        )
        .unwrap()
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn drain(mut pipe: impl Read + Send + 'static) -> (Arc<Mutex<String>>, JoinHandle<()>) {
    let text = Arc::new(Mutex::new(String::new()));
    let sink = text.clone();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    (text, handle)
}

struct Server {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    readers: Vec<JoinHandle<()>>,
}

impl Server {
    fn join(&mut self) {
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }

    fn stop(mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.join();
        self.stdout.lock().unwrap().clone()
    }

    fn setup_token(&self) -> String {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            let text = self.stdout.lock().unwrap().clone();
            if text.ends_with('\n') && text.contains("/admin/setup?token=") {
                return setup_token(&text);
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("no setup URL in {:?}", self.stdout.lock().unwrap());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.join();
    }
}

fn setup_token(output: &str) -> String {
    let url = output
        .lines()
        .find_map(|line| line.strip_prefix("Setup URL: "))
        .unwrap_or_else(|| panic!("no setup URL in {output:?}"));
    assert!(url.starts_with("http://localhost:"), "{url}");
    url.split_once("/admin/setup?token=")
        .unwrap()
        .1
        .trim()
        .to_string()
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    raw: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.raw).unwrap_or_else(|_| panic!("{} {}", self.status, self.raw))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn cookie(&self) -> String {
        let cookie = self.header("set-cookie").expect("set-cookie");
        assert!(!cookie.contains("Secure"), "{cookie}");
        cookie.split(';').next().unwrap().to_string()
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.json()["access_token"].as_str().unwrap())
    }
}

fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> std::io::Result<Reply> {
    exchange(TcpStream::connect(("127.0.0.1", port))?, port, method, path, headers, body)
}

fn exchange(
    mut stream: TcpStream,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> std::io::Result<Reply> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let body = body.unwrap_or_default();
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    stream.write_all(head.as_bytes())?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    let (head, raw) = text.split_once("\r\n\r\n").expect("http response");
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect();
    Ok(Reply {
        status,
        headers,
        raw: raw.to_string(),
    })
}

fn setup_body(token: &str) -> Value {
    json!({
        "setup_token": token,
        "email": "owner@example.com",
        "password": "correct-horse",
        "first_name": "Ada",
        "last_name": "Lovelace",
        "store_name": "Northwind",
        "country_code": "US",
    })
}

async fn active_plugins(db: &TestDb) -> Vec<String> {
    let backend = match db.db().dialect() {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let sql = "SELECT i.key FROM plugin_installations i JOIN plugin_versions v ON v.plugin_id = i.id \
               WHERE i.status = 'installed' AND v.status = 'active' ORDER BY i.key";
    db.db()
        .conn()
        .query_all_raw(Statement::from_string(backend, sql))
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get("", "key").unwrap())
        .collect()
}

#[tokio::test]
async fn a_fresh_server_sets_up_and_survives_restart() {
    let db = TestDb::new().await;
    let work = Workdir::new(&db);
    assert!(active_plugins(&db).await.is_empty());

    let server = work.start();
    let first_token = server.setup_token();
    assert_eq!(active_plugins(&db).await, ["ecom.email", "ecom.inventory", "ecom.payments", "ecom.pricing", "ecom.search", "ecom.shipping", "ecom.tax"]);

    let (rotated, _) = work.ok(&["setup", "token"]);
    let token = setup_token(&rotated);
    assert_ne!(token, first_token);
    let stale = work.call(
        "POST",
        "/api/v1/admin/auth/setup",
        &[],
        Some(setup_body(&first_token)),
    );
    assert_eq!(stale.status, 404);
    let origin = format!("http://localhost:{}", work.port);
    let setup = work.call(
        "POST",
        "/api/v1/admin/auth/setup",
        &[("Origin", &origin)],
        Some(setup_body(&token)),
    );
    assert_eq!(setup.status, 200, "{}", setup.raw);
    assert!(!work.run(&["setup", "token"]).status.success());

    let login = work.call(
        "POST",
        "/api/v1/admin/auth/login",
        &[],
        Some(json!({ "email": "owner@example.com", "password": "correct-horse" })),
    );
    assert_eq!(login.status, 200, "{}", login.raw);
    let bearer = login.bearer();
    let cookie = login.cookie();
    let store = login.json()["stores"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let account = [
        ("Authorization", bearer.as_str()),
        ("X-Ecom-Store-Id", store.as_str()),
    ];
    let me = work.call("GET", "/api/v1/admin/me", &account, None);
    assert_eq!(me.status, 200, "{}", me.raw);
    assert!(
        me.json()["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("write_products"))
    );

    let (key, chosen) = work.ok(&[
        "api-keys",
        "create",
        "--name",
        "storefront",
        "--kind",
        "publishable",
        "--server-side",
    ]);
    let key = key.trim();
    assert!(
        key.starts_with("pk_") && !key.contains(char::is_whitespace),
        "{key}"
    );
    assert!(chosen.contains(&store), "{chosen}");
    let storefront = [("X-Ecom-Api-Key", key)];
    let shown = work.call("GET", "/api/v1/store/store", &storefront, None);
    assert_eq!(shown.status, 200, "{}", shown.raw);
    assert_eq!(shown.json()["name"], "Northwind");
    assert_eq!(shown.json()["server_side_key"], true);

    let cart_headers = [
        ("X-Ecom-Api-Key", key),
        ("Idempotency-Key", "bootstrap-cart"),
    ];
    let cart = work.call("POST", "/api/v1/store/carts", &cart_headers, None);
    assert_eq!(cart.status, 201, "{}", cart.raw);

    let output = server.stop();
    assert_eq!(output.matches("Setup URL:").count(), 1, "{output}");

    let server = work.start();
    assert_eq!(active_plugins(&db).await, ["ecom.email", "ecom.inventory", "ecom.payments", "ecom.pricing", "ecom.search", "ecom.shipping", "ecom.tax"]);
    assert_eq!(
        work.call("GET", "/api/v1/admin/me", &account, None).status,
        200
    );
    let refreshed = work.call(
        "POST",
        "/api/v1/admin/auth/refresh",
        &[("Cookie", &cookie)],
        None,
    );
    assert_eq!(refreshed.status, 200, "{}", refreshed.raw);
    assert_ne!(refreshed.cookie(), cookie);
    assert_eq!(
        work.call("GET", "/api/v1/store/store", &storefront, None)
            .status,
        200
    );
    let replay = work.call("POST", "/api/v1/store/carts", &cart_headers, None);
    assert_eq!(
        replay.header("idempotent-replayed"),
        Some("true"),
        "{}",
        replay.raw
    );
    assert_eq!(replay.raw, cart.raw);

    let (secret, _) = work.ok(&[
        "api-keys",
        "create",
        "--name",
        "robot",
        "--kind",
        "secret",
        "--scopes",
        "read_products,read_orders",
    ]);
    let secret = format!("Bearer {}", secret.trim());
    let robot = work.call(
        "GET",
        "/api/v1/admin/me",
        &[("Authorization", &secret)],
        None,
    );
    assert_eq!(
        robot.json()["permissions"],
        json!(["read_orders", "read_products"])
    );

    assert!(!server.stop().contains("Setup URL:"));
}

#[tokio::test]
async fn api_key_creation_needs_an_explicit_store_among_several() {
    let db = TestDb::new().await;
    let work = Workdir::new(&db);
    let args = [
        "api-keys",
        "create",
        "--name",
        "web",
        "--kind",
        "publishable",
    ];
    assert!(!work.run(&args).status.success());

    let seeded = ecom_test_support::seed_two_stores(db.db()).await.unwrap();
    let output = work.run(&args);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--store"));

    let store = seeded.store_b.to_string();
    let mut chosen = args.to_vec();
    chosen.extend(["--store", store.as_str(), "--channel", "ch-b"]);
    let (key, stderr) = work.ok(&chosen);
    assert!(key.starts_with("pk_"));
    assert!(stderr.contains(&store));
    let mut missing = args.to_vec();
    missing.extend(["--store", store.as_str(), "--channel", "ch-a"]);
    assert!(!work.run(&missing).status.success());
}

#[tokio::test]
async fn production_startup_requires_secrets() {
    let db = TestDb::new().await;
    let work = Workdir::new(&db);
    let production = |args: &[&str]| {
        let mut command = work.command(args);
        command.env("ECOM_MODE", "production");
        command
    };
    let output = production(&["server"]).output().unwrap();
    assert!(!output.status.success());
    assert!(!work.dir.join(".ecom").exists());
    if db.db().dialect() != Dialect::Postgres {
        return;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("auth.jwt_keys") && stderr.contains("secrets.signing_key"),
        "{stderr}"
    );

    // Exercises the environment string form of both key lists through figment.
    let key = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
    let output = production(&["setup", "token"])
        .env("ECOM_SERVER__PUBLIC_URL", "https://shop.example.com/")
        .env("ECOM_AUTH__JWT_KEYS", format!("a:{key},b:{key}"))
        .env("ECOM_AUTH__TOKEN_PEPPER", key)
        .env("ECOM_SECRETS__KEYS", format!("s:{key}"))
        .env("ECOM_SECRETS__SIGNING_KEY", key)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with("Setup URL: https://shop.example.com/admin/setup?token="),
        "{stdout}"
    );
    assert!(!work.dir.join(".ecom").exists());
}

async fn login_from(port: u16, source: [u8; 4]) -> u16 {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind((source, 0).into()).unwrap();
    let stream = socket
        .connect(([127, 0, 0, 1], port).into())
        .await
        .unwrap()
        .into_std()
        .unwrap();
    stream.set_nonblocking(false).unwrap();
    let body = Some("{}".to_string());
    exchange(stream, port, "POST", "/api/v1/admin/auth/login", &[], body)
        .unwrap()
        .status
}

#[tokio::test]
async fn live_server_limits_each_socket_address() {
    let db = TestDb::new().await;
    let work = Workdir::new(&db);
    let _server = work.start();
    for _ in 0..5 {
        assert_eq!(login_from(work.port, [127, 0, 0, 2]).await, 422);
    }
    assert_eq!(login_from(work.port, [127, 0, 0, 2]).await, 429);
    assert_eq!(login_from(work.port, [127, 0, 0, 3]).await, 422);
}

#[tokio::test]
async fn default_server_relays_outbox_rows() {
    let db = TestDb::new().await;
    let work = Workdir::new(&db);
    let store = ecom_test_support::seed_two_stores(db.db()).await.unwrap().store_a;
    let (backend, insert, select, id) = match db.db().dialect() {
        Dialect::Postgres => (
            DatabaseBackend::Postgres,
            "INSERT INTO outbox_events (store_id, id, name, payload, actor) \
             VALUES ($1::uuid, $1::uuid, 'store.updated', '{}'::jsonb, '{}'::jsonb)",
            "SELECT status FROM outbox_events WHERE store_id = $1::uuid",
            sea_orm::Value::from(store.to_string()),
        ),
        Dialect::Sqlite => (
            DatabaseBackend::Sqlite,
            "INSERT INTO outbox_events (store_id, id, name, payload, actor, available_at) \
             VALUES (?1, ?1, 'store.updated', '{}', '{}', datetime('now'))",
            "SELECT status FROM outbox_events WHERE store_id = ?1",
            sea_orm::Value::from(store.as_bytes().to_vec()),
        ),
    };
    let tx = db.db().begin_tenant(store, "test", false).await.unwrap();
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(backend, insert, [id.clone()]))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let server = work.start();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        let tx = db.db().begin_tenant(store, "test", true).await.unwrap();
        let status: String = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(backend, select, [id.clone()]))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "status")
            .unwrap();
        tx.commit().await.unwrap();
        if status == "dispatched" {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "default server did not relay the outbox row: {}",
        server.stderr.lock().unwrap()
    );
}
