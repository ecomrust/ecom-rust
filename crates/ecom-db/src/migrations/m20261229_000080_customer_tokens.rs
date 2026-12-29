use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, ts, bytes) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "timestamptz", "bytea"),
            Dialect::Sqlite => ("BLOB", "TEXT", "BLOB"),
        };
        let opts = TenantOpts { deleted_at: false, metadata: false };
        tenant_table(
            manager,
            "customer_refresh_tokens",
            opts,
            &format!(
                "session_id {uuid} NOT NULL, \
                 token_digest {bytes} NOT NULL, \
                 expires_at {ts} NOT NULL, \
                 consumed_at {ts}, \
                 replaced_by_id {uuid}"
            ),
        )
        .await?;
        tenant_fk(manager, "customer_refresh_tokens", "session_id", "customer_sessions").await?;
        tenant_unique(manager, "customer_refresh_tokens", "customer_refresh_tokens_digest", "store_id, token_digest", None).await?;
        tenant_unique(
            manager,
            "customer_refresh_tokens",
            "customer_refresh_tokens_live",
            "store_id, session_id",
            Some("consumed_at IS NULL"),
        )
        .await?;

        tenant_table(
            manager,
            "customer_password_reset_tokens",
            opts,
            &format!(
                "customer_id {uuid} NOT NULL, \
                 request_id {uuid} NOT NULL, \
                 token_digest {bytes} NOT NULL, \
                 expires_at {ts} NOT NULL, \
                 consumed_at {ts}"
            ),
        )
        .await?;
        tenant_fk(manager, "customer_password_reset_tokens", "customer_id", "customers").await?;
        tenant_unique(
            manager,
            "customer_password_reset_tokens",
            "customer_password_reset_tokens_digest",
            "store_id, token_digest",
            None,
        )
        .await?;
        tenant_unique(
            manager,
            "customer_password_reset_tokens",
            "customer_password_reset_tokens_live",
            "store_id, customer_id",
            Some("consumed_at IS NULL"),
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS customer_password_reset_tokens").await?;
        exec(manager, "DROP TABLE IF EXISTS customer_refresh_tokens").await
    }
}
