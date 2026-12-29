use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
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
        let money = money_amount_column(d);
        let currency = money_currency_column(d);
        tenant_table(
            manager,
            "payment_sessions",
            TenantOpts { deleted_at: true, metadata: false },
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 payment_method_id {uuid} NOT NULL, \
                 customer_id {uuid}, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 currency {currency} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'pending' \
                    CHECK (status IN ('pending', 'processing', 'completed', 'failed', 'canceled', 'expired')), \
                 external_id TEXT, \
                 client_data {json} NOT NULL DEFAULT '{{}}', \
                 provider_data {json} NOT NULL DEFAULT '{{}}', \
                 capture_immediately {flag} NOT NULL, \
                 save_for_unattended {flag} NOT NULL DEFAULT {no}, \
                 return_url TEXT, \
                 expires_at {ts}, \
                 failure_kind TEXT CHECK (failure_kind IN ('declined', 'action_required', 'incorrect_details', \
                    'source_invalid', 'fraud_suspected', 'processing_error')), \
                 failure_code TEXT, \
                 failure_message TEXT, \
                 revision INTEGER NOT NULL DEFAULT 0, \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "payment_sessions",
            "payment_sessions_external",
            "store_id, payment_method_id, external_id",
            Some("external_id IS NOT NULL"),
        )
        .await?;
        for index in [
            "CREATE INDEX payment_sessions_cart_idx ON payment_sessions (store_id, cart_id, status)",
            "CREATE INDEX payment_sessions_order_idx ON payment_sessions (store_id, order_id, status)",
            "CREATE INDEX payment_sessions_expiry_idx ON payment_sessions (store_id, expires_at) \
             WHERE status IN ('pending', 'processing')",
        ] {
            exec(manager, index).await?;
        }
        tenant_fk(manager, "payment_sessions", "payment_method_id", "payment_methods").await?;
        exec(manager, &format!("ALTER TABLE payments ADD COLUMN needs_review {flag} NOT NULL DEFAULT {no}")).await?;
        exec(
            manager,
            "CREATE INDEX payments_operation_idx ON payments (store_id, operation_started_at) WHERE status = 'processing'",
        )
        .await?;
        tenant_table(manager, "allowed_origins", TenantOpts { deleted_at: false, metadata: false }, "origin TEXT NOT NULL")
            .await?;
        tenant_unique(manager, "allowed_origins", "allowed_origins_origin", "store_id, origin", None).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS allowed_origins").await?;
        exec(manager, "DROP INDEX payments_operation_idx").await?;
        exec(manager, "ALTER TABLE payments DROP COLUMN needs_review").await?;
        exec(manager, "DROP TABLE IF EXISTS payment_sessions").await
    }
}
