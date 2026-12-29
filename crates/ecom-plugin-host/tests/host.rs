use ecom_plugin_host::{BUNDLED_TAX_WASM, Host, read_package_dir};
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::fs;
use std::path::{Path, PathBuf};

#[tokio::test]
async fn install_bundled_ecom_tax() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax")
        .await
        .expect("install bundled ecom.tax");

    let backend = match db.db().dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let sql = match db.db().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT v.host_api AS host_api FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'ecom.tax'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT v.host_api AS host_api FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = 'ecom.tax'"
        }
    };
    let row = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .expect("query host_api")
        .expect("plugin_versions row");
    let host_api: String = row.try_get("", "host_api").expect("host_api");
    assert_eq!(host_api, "^1.0");
}

fn fixture_package(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("ecom-plugin-fixture-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .join("plugin.toml");
    fs::copy(src, dir.join("plugin.toml")).expect("copy fixture manifest");
    fs::write(dir.join("component.wasm"), BUNDLED_TAX_WASM).expect("write fixture component");
    dir
}

#[tokio::test]
async fn incompatible_host_api_is_rejected() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");

    let compatible = fixture_package("compatible-host-api");
    let compatible_pkg = read_package_dir(&compatible).expect("compatible package");
    host.install_package(compatible_pkg)
        .await
        .expect("host_api ^1.0 installs");

    let incompatible = fixture_package("incompatible-host-api");
    let incompatible_pkg = read_package_dir(&incompatible).expect("incompatible package");
    let err = host
        .install_package(incompatible_pkg)
        .await
        .expect_err("^2.0 must be rejected");
    assert_eq!(err.code, "incompatible_host_api");

    let _ = fs::remove_dir_all(&compatible);
    let _ = fs::remove_dir_all(&incompatible);
}

#[tokio::test]
async fn unsigned_directory_install_is_rejected() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    let dir = fixture_package("compatible-host-api");
    let err = host
        .install(dir.to_str().expect("fixture path"))
        .await
        .expect_err("directory install must refuse unsigned packages");
    assert_eq!(err.code, "untrusted_publisher");
    let _ = fs::remove_dir_all(&dir);
}

async fn exec(db: &TestDb, sql: &str) {
    db.db().conn().execute_unprepared(sql).await.expect(sql);
}

async fn versions(db: &TestDb) -> Vec<(String, String, String)> {
    let backend = db.db().conn().get_database_backend();
    db.db()
        .conn()
        .query_all_raw(Statement::from_string(
            backend,
            "SELECT version, status, digest FROM plugin_versions ORDER BY version",
        ))
        .await
        .expect("versions")
        .iter()
        .map(|row| {
            (
                row.try_get("", "version").unwrap(),
                row.try_get("", "status").unwrap(),
                row.try_get("", "digest").unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn bundled_upgrade_newer_version() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(
        &db,
        "UPDATE plugin_versions SET version = '0.0.1', digest = 'stale'",
    )
    .await;

    let first = Host::new(db.db().clone()).expect("host");
    let second = Host::new(db.db().clone()).expect("host");
    let (a, b) = tokio::join!(first.reload_installed(), second.reload_installed());
    a.expect("first upgrade");
    b.expect("concurrent upgrade");
    first.reload_installed().await.expect("repeat reload");

    let embedded = ecom_plugin_host::bundled_package("ecom.tax").unwrap();
    assert_eq!(
        versions(&db).await,
        [
            ("0.0.1".into(), "retired".into(), "stale".into()),
            (
                embedded.manifest.version,
                "active".into(),
                ecom_plugin_host::digest_hex(&embedded.component)
            ),
        ]
    );
}

#[tokio::test]
async fn same_version_digest_mismatch_fails() {
    let db = TestDb::new().await;
    let host = Host::new(db.db().clone()).expect("host");
    host.install("bundled:ecom.tax").await.expect("install");
    exec(&db, "UPDATE plugin_versions SET digest = 'stale'").await;
    let err = host.reload_installed().await.expect_err("same version");
    assert_eq!(err.code, "invalid_package");

    exec(&db, "UPDATE plugin_versions SET version = '999.0.0'").await;
    let err = host.reload_installed().await.expect_err("older embedded");
    assert_eq!(err.code, "invalid_package");
    assert_eq!(versions(&db).await.len(), 1);
}
