use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, Statement};
use uuid::Uuid;

pub const CURRENT_STORE_FN: &str = "ecom_current_store";

pub fn create_current_store_fn_sql() -> &'static str {
    "CREATE OR REPLACE FUNCTION ecom_current_store() RETURNS uuid \
     LANGUAGE sql STABLE AS \
     $$ SELECT nullif(current_setting('app.store_id', true), '')::uuid $$"
}

pub fn grant_current_store_fn_sql() -> &'static str {
    "REVOKE ALL ON FUNCTION ecom_current_store() FROM PUBLIC; \
     GRANT EXECUTE ON FUNCTION ecom_current_store() TO ecom_app"
}

pub fn enable_force_rls_sql(table: &str, predicate: &str) -> Vec<String> {
    vec![
        format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"),
        format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"),
        format!(
            "CREATE POLICY tenant_isolation ON {table} USING ({predicate}) WITH CHECK ({predicate})"
        ),
    ]
}

pub fn store_predicate() -> &'static str {
    "id = ecom_current_store()"
}

pub fn tenant_predicate() -> &'static str {
    "store_id = ecom_current_store()"
}

pub async fn set_store_id<C: ConnectionTrait>(conn: &C, store_id: Uuid) -> Result<(), DbErr> {
    conn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [store_id.to_string().into()],
    ))
    .await?;
    Ok(())
}
