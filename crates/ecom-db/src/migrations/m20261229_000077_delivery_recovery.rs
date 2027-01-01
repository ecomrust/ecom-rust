use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (json, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("jsonb", "timestamptz"),
            Dialect::Sqlite => ("TEXT", "TEXT"),
        };
        for sql in [
            format!("ALTER TABLE webhook_deliveries ADD COLUMN next_attempt_at {ts}"),
            "ALTER TABLE webhook_deliveries ADD COLUMN schedule INTEGER NOT NULL DEFAULT 0".into(),
            format!("ALTER TABLE email_deliveries ADD COLUMN next_attempt_at {ts}"),
            "ALTER TABLE email_deliveries ADD COLUMN schedule INTEGER NOT NULL DEFAULT 0".into(),
            format!("ALTER TABLE email_deliveries ADD COLUMN retry {json}"),
            "CREATE INDEX webhook_deliveries_delivered_idx ON webhook_deliveries (store_id, webhook_endpoint_id, delivered_at)".into(),
            "CREATE INDEX webhook_deliveries_due_idx ON webhook_deliveries (store_id, next_attempt_at) \
             WHERE status IN ('pending', 'retrying')".into(),
            "CREATE INDEX email_deliveries_due_idx ON email_deliveries (store_id, next_attempt_at) \
             WHERE status IN ('sending', 'failed')".into(),
        ] {
            exec(manager, &sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for index in ["webhook_deliveries_delivered_idx", "webhook_deliveries_due_idx", "email_deliveries_due_idx"] {
            exec(manager, &format!("DROP INDEX IF EXISTS {index}")).await?;
        }
        for (table, col) in [
            ("webhook_deliveries", "next_attempt_at"),
            ("webhook_deliveries", "schedule"),
            ("email_deliveries", "next_attempt_at"),
            ("email_deliveries", "schedule"),
            ("email_deliveries", "retry"),
        ] {
            exec(manager, &format!("ALTER TABLE {table} DROP COLUMN {col}")).await?;
        }
        Ok(())
    }
}
