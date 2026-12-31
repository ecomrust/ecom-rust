pub mod stripe_mock;

pub use ecom_db::Dialect;
use ecom_db::Pool;
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement, TransactionTrait};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_PG_PASSWORD: &str = "local-ecom-test";
const POSTGRES_TEMPLATE: &str = "ecom_test_template";

pub struct TestDb {
    pool: Pool,
    app_url: String,
    owner_url: String,
    admin_url: Option<String>,
    db_name: Option<String>,
    sqlite_path: Option<std::path::PathBuf>,
}

impl TestDb {
    pub async fn new() -> Self {
        sinks().0 += 1;
        let dialect = test_dialect();
        match dialect {
            Dialect::Sqlite => Self::sqlite().await,
            Dialect::Postgres => Self::postgres().await,
        }
    }

    pub fn db(&self) -> &Pool {
        &self.pool
    }

    pub fn app_url(&self) -> &str {
        &self.app_url
    }

    pub fn owner_url(&self) -> &str {
        &self.owner_url
    }

    pub fn superuser_url(&self) -> String {
        postgres_admin_url()
    }

    pub fn bypassrls_url(&self) -> String {
        let db = self.db_name.as_deref().expect("postgres TestDb");
        format!(
            "postgres://ecom_rls_bypass:{}@127.0.0.1:5432/{db}",
            pg_password()
        )
    }

    async fn sqlite() -> Self {
        let template = sqlite_template().await;
        let id = unique_id();
        let path = std::env::temp_dir().join(format!("ecom-test-{id}.sqlite"));
        std::fs::copy(&template, &path).expect("copy sqlite template");
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = ecom_db::connect(&url).await.expect("sqlite connect");
        ecom_db::require_migrated(&pool)
            .await
            .expect("sqlite template is migrated");
        Self {
            pool,
            app_url: url.clone(),
            owner_url: url,
            admin_url: None,
            db_name: None,
            sqlite_path: Some(path),
        }
    }

    async fn postgres() -> Self {
        let admin_url = postgres_admin_url();
        let admin = Database::connect(&admin_url)
            .await
            .expect("postgres admin connect");
        admin
            .execute_unprepared("SELECT pg_advisory_lock(8811003)")
            .await
            .expect("lock postgres role bootstrap");
        ensure_roles(&admin).await;
        ensure_postgres_template(&admin).await;
        let db_name = format!("ecom_test_{}", unique_id());
        admin
            .execute_unprepared(&format!(
                "CREATE DATABASE {db_name} TEMPLATE {POSTGRES_TEMPLATE} OWNER ecom_owner"
            ))
            .await
            .expect("clone postgres template");
        admin
            .execute_unprepared(&format!(
                "GRANT CONNECT ON DATABASE {db_name} TO ecom_app, ecom_rls_bypass"
            ))
            .await
            .expect("grant connect");
        admin
            .execute_unprepared("SELECT pg_advisory_unlock(8811003)")
            .await
            .expect("unlock postgres role bootstrap");

        let password = pg_password();
        let owner_url = format!("postgres://ecom_owner:{password}@127.0.0.1:5432/{db_name}");
        let app_url = format!("postgres://ecom_app:{password}@127.0.0.1:5432/{db_name}");
        let pool = ecom_db::connect(&app_url)
            .await
            .expect("connect as ecom_app");
        ecom_db::assert_app_role(&pool)
            .await
            .expect("ecom_app role");
        ecom_db::require_migrated(&pool)
            .await
            .expect("postgres template is migrated");
        Self {
            pool,
            app_url,
            owner_url,
            admin_url: Some(admin_url),
            db_name: Some(db_name),
            sqlite_path: None,
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        {
            let mut held = sinks();
            held.0 -= 1;
            if held.0 == 0 {
                held.1.clear();
            }
        }
        if let Some(path) = &self.sqlite_path {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(format!("{}-wal", path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", path.display()));
        }
        if let (Some(admin_url), Some(db_name)) = (&self.admin_url, &self.db_name) {
            let admin_url = admin_url.clone();
            let db_name = db_name.clone();
            let _ = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                if let Ok(rt) = rt {
                    rt.block_on(async move {
                        if let Ok(admin) = Database::connect(&admin_url).await {
                            let _ = admin
                                .execute_unprepared(&format!(
                                    "DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"
                                ))
                                .await;
                        }
                    });
                }
            })
            .join();
        }
    }
}

pub struct TwoStores {
    pub store_a: Uuid,
    pub store_b: Uuid,
}

/// Insert two stores and one default channel each. Later plans reuse this fixture.
pub async fn seed_two_stores(pool: &Pool) -> Result<TwoStores, ecom_db::DbError> {
    let store_a = Uuid::now_v7();
    let store_b = Uuid::now_v7();
    seed_store(pool, store_a, "a").await?;
    seed_store(pool, store_b, "b").await?;
    Ok(TwoStores { store_a, store_b })
}

async fn seed_store(pool: &Pool, store_id: Uuid, code: &str) -> Result<(), ecom_db::DbError> {
    let conn = pool.conn();
    let txn = conn
        .begin()
        .await
        .map_err(|e| ecom_db::DbError(e.to_string()))?;
    match pool.dialect() {
        Dialect::Postgres => {
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT set_config('app.store_id', $1, true)",
                [store_id.to_string().into()],
            ))
            .await
            .map_err(|e| ecom_db::DbError(e.to_string()))?;
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                 VALUES ($1::uuid, $2, $3, 'en', '{}'::jsonb, 0, now(), now())",
                [
                    store_id.to_string().into(),
                    format!("Store {code}").into(),
                    code.into(),
                ],
            ))
            .await
            .map_err(|e| ecom_db::DbError(e.to_string()))?;
            let channel_id = Uuid::now_v7();
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3, $4, 'retail', true, true, '{}'::jsonb, now(), now())",
                [
                    channel_id.to_string().into(),
                    store_id.to_string().into(),
                    format!("Channel {code}").into(),
                    format!("ch-{code}").into(),
                ],
            ))
            .await
            .map_err(|e| ecom_db::DbError(e.to_string()))?;
        }
        Dialect::Sqlite => {
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                 VALUES (?, ?, ?, 'en', '{}', 0, datetime('now'), datetime('now'))",
                [
                    store_id.as_bytes().to_vec().into(),
                    format!("Store {code}").into(),
                    code.into(),
                ],
            ))
            .await
            .map_err(|e| ecom_db::DbError(e.to_string()))?;
            let channel_id = Uuid::now_v7();
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, 'retail', 1, 1, '{}', datetime('now'), datetime('now'))",
                [
                    channel_id.as_bytes().to_vec().into(),
                    store_id.as_bytes().to_vec().into(),
                    format!("Channel {code}").into(),
                    format!("ch-{code}").into(),
                ],
            ))
            .await
            .map_err(|e| ecom_db::DbError(e.to_string()))?;
        }
    }
    txn.commit()
        .await
        .map_err(|e| ecom_db::DbError(e.to_string()))?;
    Ok(())
}

pub fn test_dialect() -> Dialect {
    let value = std::env::var("ECOM_TEST_DB").unwrap_or_else(|_| {
        panic!("ECOM_TEST_DB must be sqlite or postgres");
    });
    match value.as_str() {
        "sqlite" => Dialect::Sqlite,
        "postgres" => Dialect::Postgres,
        other => panic!("ECOM_TEST_DB must be sqlite or postgres, got {other}"),
    }
}

fn unique_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{nanos}_{seq}")
}

fn pg_password() -> String {
    std::env::var("ECOM_TEST_PG_PASSWORD").unwrap_or_else(|_| DEFAULT_PG_PASSWORD.into())
}

fn postgres_admin_url() -> String {
    std::env::var("ECOM_TEST_PG_ADMIN").unwrap_or_else(|_| {
        format!(
            "postgres://postgres:{}@127.0.0.1:5432/postgres",
            pg_password()
        )
    })
}

async fn sqlite_template() -> std::path::PathBuf {
    let stamp = ecom_db::migration_stamp();
    let template = std::env::temp_dir().join(format!("ecom-test-template-{stamp}.sqlite"));
    let lock_path = template.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(&lock_path)
        .expect("sqlite template lock");
    lock.lock().expect("lock sqlite template");
    let stamp_path = template.with_extension("stamp");
    if template.is_file()
        && std::fs::read_to_string(&stamp_path).ok().as_deref() == Some(stamp.as_str())
    {
        return template;
    }
    let building = std::env::temp_dir().join(format!("ecom-test-template-{stamp}.building.sqlite"));
    let _ = std::fs::remove_file(&building);
    let _ = std::fs::remove_file(format!("{}-wal", building.display()));
    let _ = std::fs::remove_file(format!("{}-shm", building.display()));
    let url = format!("sqlite://{}?mode=rwc", building.display());
    ecom_db::migrate(&url)
        .await
        .expect("migrate sqlite template");
    let pool = ecom_db::connect(&url)
        .await
        .expect("sqlite template connect");
    pool.conn()
        .execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
        .await
        .expect("checkpoint sqlite template");
    drop(pool);
    std::fs::copy(&building, &template).expect("store sqlite template");
    std::fs::write(&stamp_path, stamp.as_bytes()).expect("store sqlite template stamp");
    let _ = std::fs::remove_file(&building);
    let _ = std::fs::remove_file(format!("{}-wal", building.display()));
    let _ = std::fs::remove_file(format!("{}-shm", building.display()));
    template
}

async fn ensure_postgres_template(admin: &sea_orm::DatabaseConnection) {
    let exists = admin
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!("SELECT 1 FROM pg_database WHERE datname = '{POSTGRES_TEMPLATE}'"),
        ))
        .await
        .expect("lookup postgres template")
        .is_some();
    if exists && postgres_template_ready(admin).await {
        return;
    }
    if exists {
        admin
            .execute_unprepared(&format!(
                "DROP DATABASE IF EXISTS {POSTGRES_TEMPLATE} WITH (FORCE)"
            ))
            .await
            .expect("drop stale postgres template");
    }
    admin
        .execute_unprepared(&format!(
            "CREATE DATABASE {POSTGRES_TEMPLATE} OWNER ecom_owner"
        ))
        .await
        .expect("create postgres template");
    admin
        .execute_unprepared(&format!(
            "GRANT CONNECT ON DATABASE {POSTGRES_TEMPLATE} TO ecom_app, ecom_rls_bypass"
        ))
        .await
        .expect("grant template connect");
    let password = pg_password();
    let owner_url = format!("postgres://ecom_owner:{password}@127.0.0.1:5432/{POSTGRES_TEMPLATE}");
    ecom_db::migrate(&owner_url)
        .await
        .expect("migrate postgres template");
    let stamp = ecom_db::migration_stamp();
    admin
        .execute_unprepared(&format!(
            "COMMENT ON DATABASE {POSTGRES_TEMPLATE} IS '{stamp}'"
        ))
        .await
        .expect("store postgres template stamp");
}

async fn postgres_template_ready(admin: &sea_orm::DatabaseConnection) -> bool {
    let stamp = ecom_db::migration_stamp();
    let stored = admin
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "SELECT shobj_description(oid, 'pg_database') AS stamp \
                 FROM pg_database WHERE datname = '{POSTGRES_TEMPLATE}'"
            ),
        ))
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<Option<String>>("", "stamp").ok())
        .flatten();
    if stored.as_deref() != Some(stamp.as_str()) {
        return false;
    }
    let password = pg_password();
    let url = format!("postgres://ecom_owner:{password}@127.0.0.1:5432/{POSTGRES_TEMPLATE}");
    let Ok(pool) = ecom_db::connect(&url).await else {
        return false;
    };
    ecom_db::require_migrated(&pool).await.is_ok()
}

async fn ensure_roles(admin: &sea_orm::DatabaseConnection) {
    let password = pg_password();
    let stmts = [
        format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ecom_owner') THEN
                 CREATE ROLE ecom_owner LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS CREATEDB;
               END IF;
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ecom_app') THEN
                 CREATE ROLE ecom_app LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS;
               END IF;
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ecom_system') THEN
                 CREATE ROLE ecom_system NOLOGIN BYPASSRLS NOSUPERUSER;
               END IF;
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ecom_rls_bypass') THEN
                 CREATE ROLE ecom_rls_bypass LOGIN PASSWORD '{password}' NOSUPERUSER BYPASSRLS;
               END IF;
             END $$;"
        ),
        "GRANT ecom_system TO ecom_owner".to_string(),
    ];
    for sql in stmts {
        admin.execute_unprepared(&sql).await.expect("ensure roles");
    }
    let _ = admin
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT 1",
        ))
        .await;
}

/// A temporary mail sink directory, removed when dropped.
pub struct MailSink(std::path::PathBuf);

impl MailSink {
    pub fn new() -> Self {
        Self(std::env::temp_dir().join(format!("ecom-test-mail-{}", Uuid::now_v7())))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    /// The messages written so far, oldest first.
    pub fn messages(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.0) else {
            return Vec::new();
        };
        let mut paths: Vec<_> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
        paths.sort();
        paths
            .iter()
            .map(|p| std::fs::read_to_string(p).expect("mail"))
            .collect()
    }
}

impl Default for MailSink {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MailSink {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Fixture sinks live until the last `TestDb` drops, because the host and its ports hold each other.
static SINKS: std::sync::Mutex<(usize, Vec<MailSink>)> = std::sync::Mutex::new((0, Vec::new()));

fn sinks() -> std::sync::MutexGuard<'static, (usize, Vec<MailSink>)> {
    SINKS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(feature = "plugin-host")]
async fn fixture_host(
    db: &ecom_kernel::Db,
    sink: Option<&std::path::Path>,
    stripe: Option<&stripe_mock::StripeMock>,
) -> std::sync::Arc<ecom_kernel::Plugins> {
    let host = ecom_plugin_host::Host::new(db.pool().clone()).expect("plugin host");
    let dir = match sink {
        Some(dir) => dir.to_path_buf(),
        None => {
            let own = MailSink::new();
            let dir = own.path().to_path_buf();
            sinks().1.push(own);
            dir
        }
    };
    host.configure(ecom_plugin_host::HostConfig {
        development: true,
        dev_http_overrides: stripe
            .map(|mock| ("api.stripe.com".into(), mock.url()))
            .into_iter()
            .collect(),
        mail_sink_dir: Some(dir),
        ..Default::default()
    });
    host.ensure_default_bundled()
        .await
        .expect("install bundled plugins");
    if stripe.is_some() {
        host.install("bundled:ecom.stripe")
            .await
            .expect("install stripe");
    }
    host.reload_installed().await.expect("reload plugins");
    std::sync::Arc::new(host.plugins())
}

/// A real plugin host with the bundled plugins the server loads at boot.
#[cfg(feature = "plugin-host")]
pub async fn fixture_plugins(db: &ecom_kernel::Db) -> std::sync::Arc<ecom_kernel::Plugins> {
    fixture_host(db, None, None).await
}

/// [`fixture_plugins`] writing its mail into the caller's `sink` directory.
#[cfg(feature = "plugin-host")]
pub async fn fixture_plugins_with_mail(
    db: &ecom_kernel::Db,
    sink: &std::path::Path,
) -> std::sync::Arc<ecom_kernel::Plugins> {
    fixture_host(db, Some(sink), None).await
}

/// A real plugin host with the bundled Stripe plugin installed and its API sent to `mock`.
#[cfg(feature = "plugin-host")]
pub async fn stripe_plugins(
    db: &ecom_kernel::Db,
    mock: &stripe_mock::StripeMock,
) -> std::sync::Arc<ecom_kernel::Plugins> {
    fixture_host(db, None, Some(mock)).await
}
