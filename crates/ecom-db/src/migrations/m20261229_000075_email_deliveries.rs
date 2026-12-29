use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT"),
        };
        tenant_table(
            manager,
            "email_deliveries",
            TenantOpts { deleted_at: false, metadata: false },
            &format!(
                "key TEXT NOT NULL, \
                 dedupe_key TEXT NOT NULL, \
                 subject_type TEXT, \
                 subject_id {uuid}, \
                 customer_id {uuid}, \
                 recipient TEXT, \
                 locale TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'sending' CHECK (status IN ('sending', 'sent', 'failed', 'skipped')), \
                 provider TEXT NOT NULL, \
                 message_id TEXT, \
                 attempts INTEGER NOT NULL DEFAULT 0, \
                 error_message TEXT, \
                 sent_at {ts}"
            ),
        )
        .await?;
        tenant_unique(manager, "email_deliveries", "email_deliveries_dedupe", "store_id, dedupe_key", None).await?;
        for (name, cols) in [
            ("email_deliveries_subject_idx", "store_id, subject_type, subject_id"),
            ("email_deliveries_customer_idx", "store_id, customer_id"),
            ("email_deliveries_recipient_idx", "store_id, recipient"),
            ("email_deliveries_created_idx", "store_id, created_at"),
        ] {
            exec(manager, &format!("CREATE INDEX {name} ON email_deliveries ({cols})")).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS email_deliveries").await
    }
}
