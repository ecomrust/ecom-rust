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
            "CREATE OR REPLACE FUNCTION list_store_ids(p_after uuid, p_limit integer) \
             RETURNS TABLE(store_id uuid) \
             LANGUAGE sql \
             SECURITY DEFINER \
             SET search_path = public, pg_temp \
             AS $$ SELECT id FROM stores \
                    WHERE deleted_at IS NULL AND (p_after IS NULL OR id > p_after) \
                    ORDER BY id LIMIT p_limit $$",
        )
        .await?;
        exec(manager, "GRANT SELECT ON TABLE stores TO ecom_system").await?;
        exec(
            manager,
            "ALTER FUNCTION list_store_ids(uuid, integer) OWNER TO ecom_system",
        )
        .await?;
        exec(
            manager,
            "REVOKE ALL ON FUNCTION list_store_ids(uuid, integer) FROM PUBLIC",
        )
        .await?;
        exec(
            manager,
            "GRANT EXECUTE ON FUNCTION list_store_ids(uuid, integer) TO ecom_app",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) != Dialect::Postgres {
            return Ok(());
        }
        exec(
            manager,
            "DROP FUNCTION IF EXISTS list_store_ids(uuid, integer)",
        )
        .await
    }
}
