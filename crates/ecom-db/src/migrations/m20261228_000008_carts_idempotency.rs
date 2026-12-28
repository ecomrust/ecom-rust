use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let uuid = match d {
            Dialect::Postgres => "uuid",
            Dialect::Sqlite => "BLOB",
        };
        let bytes = match d {
            Dialect::Postgres => "bytea",
            Dialect::Sqlite => "BLOB",
        };
        let ts = match d {
            Dialect::Postgres => "timestamptz",
            Dialect::Sqlite => "TEXT",
        };
        let json = match d {
            Dialect::Postgres => "jsonb",
            Dialect::Sqlite => "TEXT",
        };
        let small = match d {
            Dialect::Postgres => "smallint",
            Dialect::Sqlite => "INTEGER",
        };

        tenant_table(
            manager,
            "carts",
            TenantOpts {
                deleted_at: false,
                metadata: true,
            },
            &format!(
                "channel_id {uuid} NOT NULL, \
                 market_id {uuid} NOT NULL, \
                 token_hash {bytes} NOT NULL"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "carts",
            "carts_store_token_hash",
            "store_id, token_hash",
            None,
        )
        .await?;

        tenant_table(
            manager,
            "idempotency_keys",
            TenantOpts {
                deleted_at: false,
                metadata: false,
            },
            &format!(
                "surface TEXT NOT NULL CHECK (surface IN ('store', 'admin', 'seller')), \
                 caller_hash {bytes} NOT NULL, \
                 key TEXT NOT NULL, \
                 fingerprint {bytes} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'in_progress' \
                    CHECK (status IN ('in_progress', 'committed', 'completed')), \
                 lease_expires_at {ts} NOT NULL, \
                 response_status {small}, \
                 response_headers {json}, \
                 response_body {bytes}, \
                 expires_at {ts} NOT NULL"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "idempotency_keys",
            "idempotency_keys_caller_key",
            "store_id, surface, caller_hash, key",
            None,
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX idempotency_keys_expires_at ON idempotency_keys (expires_at)",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS idempotency_keys").await?;
        exec(manager, "DROP TABLE IF EXISTS carts").await?;
        Ok(())
    }
}
