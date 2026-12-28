use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) != Dialect::Postgres {
            return Ok(());
        }
        exec(
            manager,
            "CREATE OR REPLACE FUNCTION resolve_api_key(p_digest bytea) \
             RETURNS TABLE(store_id uuid, api_key_id uuid) \
             LANGUAGE sql \
             SECURITY DEFINER \
             SET search_path = public, pg_temp \
             AS $$ SELECT store_id, id FROM api_keys \
                    WHERE token_digest = p_digest AND status = 'active' $$",
        )
        .await?;
        exec(manager, "GRANT SELECT ON TABLE api_keys TO ecom_system").await?;
        exec(
            manager,
            "ALTER FUNCTION resolve_api_key(bytea) OWNER TO ecom_system",
        )
        .await?;
        exec(
            manager,
            "REVOKE ALL ON FUNCTION resolve_api_key(bytea) FROM PUBLIC",
        )
        .await?;
        exec(
            manager,
            "GRANT EXECUTE ON FUNCTION resolve_api_key(bytea) TO ecom_app",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) != Dialect::Postgres {
            return Ok(());
        }
        exec(manager, "DROP FUNCTION IF EXISTS resolve_api_key(bytea)").await
    }
}
