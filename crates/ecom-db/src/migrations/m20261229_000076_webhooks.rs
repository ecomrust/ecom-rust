use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, json, ts, bytes) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "jsonb", "timestamptz", "bytea"),
            Dialect::Sqlite => ("BLOB", "TEXT", "TEXT", "BLOB"),
        };
        tenant_table(
            manager,
            "webhook_endpoints",
            TenantOpts { deleted_at: true, metadata: false },
            &format!(
                "name TEXT, \
                 url TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')), \
                 subscriptions {json} NOT NULL DEFAULT '[]', \
                 secret {bytes} NOT NULL, \
                 consecutive_failures INTEGER NOT NULL DEFAULT 0, \
                 disabled_at {ts}, \
                 disabled_reason TEXT, \
                 created_by_type TEXT, \
                 created_by_id {uuid}, \
                 CHECK ((status = 'disabled') = (disabled_at IS NOT NULL))"
            ),
        )
        .await?;
        tenant_unique(manager, "webhook_endpoints", "webhook_endpoints_url", "store_id, url", Some("deleted_at IS NULL")).await?;
        exec(manager, "CREATE INDEX webhook_endpoints_status_idx ON webhook_endpoints (store_id, status) WHERE deleted_at IS NULL").await?;

        tenant_table(
            manager,
            "webhook_deliveries",
            TenantOpts { deleted_at: false, metadata: false },
            &format!(
                "webhook_endpoint_id {uuid} NOT NULL, \
                 event_id {uuid}, \
                 event_name TEXT NOT NULL, \
                 redelivery_of_id {uuid}, \
                 payload {json} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'pending' \
                    CHECK (status IN ('pending', 'retrying', 'succeeded', 'failed', 'canceled')), \
                 attempts INTEGER NOT NULL DEFAULT 0, \
                 response_code INTEGER, \
                 response_body TEXT, \
                 duration_ms INTEGER, \
                 error_type TEXT CHECK (error_type IN ('timeout', 'connection_error', 'blocked_address', 'http_status')), \
                 error_message TEXT, \
                 delivered_at {ts}, \
                 claimed_at {ts}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "webhook_deliveries",
            "webhook_deliveries_event",
            "store_id, webhook_endpoint_id, event_id",
            Some("event_id IS NOT NULL"),
        )
        .await?;
        for (name, cols) in [
            ("webhook_deliveries_endpoint_idx", "store_id, webhook_endpoint_id, created_at DESC"),
            ("webhook_deliveries_status_idx", "store_id, webhook_endpoint_id, status"),
            ("webhook_deliveries_name_idx", "store_id, event_name"),
            ("webhook_deliveries_created_idx", "store_id, created_at"),
        ] {
            exec(manager, &format!("CREATE INDEX {name} ON webhook_deliveries ({cols})")).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS webhook_deliveries").await?;
        exec(manager, "DROP TABLE IF EXISTS webhook_endpoints").await
    }
}
