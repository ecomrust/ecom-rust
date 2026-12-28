use ecom_db::DbError;

/// Create Apalis tables on the primary database. PostgreSQL objects stay in `apalis`.
pub async fn setup(url: &str) -> Result<(), DbError> {
    if ecom_db::Dialect::is_sqlite_url(url) {
        let pool = apalis_sqlite::SqlitePool::connect(url)
            .await
            .map_err(|e| DbError(e.to_string()))?;
        apalis_sqlite::SqliteStorage::<()>::setup(&pool)
            .await
            .map_err(|e| DbError(e.to_string()))?;
        return Ok(());
    }
    let pool = apalis_postgres::PgPool::connect(url)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    apalis_postgres::PostgresStorage::<()>::setup(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT USAGE ON SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    sqlx::query("GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA apalis TO ecom_app")
        .execute(&pool)
        .await
        .map_err(|e| DbError(e.to_string()))?;
    Ok(())
}

pub async fn wire_primary(url: &str) -> Result<(), DbError> {
    setup(url).await
}
