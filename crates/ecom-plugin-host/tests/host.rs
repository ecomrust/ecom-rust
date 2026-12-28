use ecom_plugin_host::Host;
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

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
