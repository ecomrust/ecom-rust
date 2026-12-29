use crate::dialect::Dialect;
use crate::schema::{bool_ty, dialect_of, exec, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, json, ts, no) = match d {
            Dialect::Postgres => ("uuid", "jsonb", "timestamptz", "FALSE"),
            Dialect::Sqlite => ("BLOB", "TEXT", "TEXT", "0"),
        };
        let flag = bool_ty(d);
        for column in [
            "provider_reference TEXT".to_string(),
            format!("provider_data {json} NOT NULL DEFAULT '{{}}'"),
            format!("payment_session_id {uuid}"),
            format!("store_credit_id {uuid}"),
            "failure_kind TEXT CHECK (failure_kind IN ('declined', 'action_required', 'incorrect_details', \
             'source_invalid', 'fraud_suspected', 'processing_error'))"
                .to_string(),
            "failure_code TEXT".to_string(),
            "failure_message TEXT".to_string(),
            format!("test {flag} NOT NULL DEFAULT {no}"),
            format!("unapplied_at {ts}"),
            format!("authorized_at {ts}"),
            format!("captured_at {ts}"),
            format!("voided_at {ts}"),
        ] {
            exec(manager, &format!("ALTER TABLE payments ADD COLUMN {column}")).await?;
        }
        tenant_unique(
            manager,
            "payments",
            "payments_store_session",
            "store_id, payment_session_id",
            Some("payment_session_id IS NOT NULL"),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX payments_provider_reference_idx ON payments (store_id, payment_method_id, provider_reference) \
             WHERE provider_reference IS NOT NULL",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP INDEX payments_provider_reference_idx").await?;
        exec(manager, "DROP INDEX payments_store_session").await?;
        for column in [
            "provider_reference",
            "provider_data",
            "payment_session_id",
            "store_credit_id",
            "failure_kind",
            "failure_code",
            "failure_message",
            "test",
            "unapplied_at",
            "authorized_at",
            "captured_at",
            "voided_at",
        ] {
            exec(manager, &format!("ALTER TABLE payments DROP COLUMN {column}")).await?;
        }
        Ok(())
    }
}
