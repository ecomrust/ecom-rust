use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const STATUS: &str =
    "status TEXT NOT NULL DEFAULT 'requested' CHECK (status IN ('requested', 'completed', 'failed'))";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, ts, no) = match d {
            Dialect::Postgres => ("uuid", "timestamptz", "FALSE"),
            Dialect::Sqlite => ("BLOB", "TEXT", "0"),
        };
        let flag = bool_ty(d);
        let money = money_amount_column(d);
        let currency = money_currency_column(d);

        tenant_table(
            manager,
            "payment_captures",
            TenantOpts { deleted_at: false, metadata: false },
            &format!(
                "payment_id {uuid} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 currency {currency} NOT NULL, \
                 {STATUS}, \
                 provider_reference TEXT, \
                 order_id {uuid}, \
                 fulfillment_id {uuid}, \
                 failure_message TEXT"
            ),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX payment_captures_payment_idx ON payment_captures (store_id, payment_id, created_at)",
        )
        .await?;
        tenant_unique(
            manager,
            "payment_captures",
            "payment_captures_payment_reference",
            "store_id, payment_id, provider_reference",
            Some("provider_reference IS NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "payment_captures",
            "payment_captures_one_requested",
            "store_id, payment_id",
            Some("status = 'requested'"),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX payment_captures_fulfillment_idx ON payment_captures (store_id, fulfillment_id) \
             WHERE fulfillment_id IS NOT NULL",
        )
        .await?;

        tenant_table(
            manager,
            "refunds",
            TenantOpts { deleted_at: false, metadata: true },
            &format!(
                "payment_id {uuid} NOT NULL, \
                 order_id {uuid}, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 tax_amount {money} NOT NULL DEFAULT 0 CHECK (tax_amount >= 0 AND tax_amount <= amount), \
                 currency {currency} NOT NULL, \
                 {STATUS}, \
                 refund_reason_id {uuid}, \
                 provider_reference TEXT, \
                 failure_message TEXT, \
                 submitted_at {ts}, \
                 outcome_unknown {flag} NOT NULL DEFAULT {no}, \
                 originator_type TEXT CHECK (originator_type IN ('return')), \
                 return_id {uuid}, \
                 refunder_type TEXT, \
                 refunder_id {uuid}, \
                 CHECK ((originator_type IS NULL) = (return_id IS NULL))"
            ),
        )
        .await?;
        for index in [
            "CREATE INDEX refunds_payment_idx ON refunds (store_id, payment_id, status)",
            "CREATE INDEX refunds_order_idx ON refunds (store_id, order_id, created_at)",
            "CREATE INDEX refunds_reference_idx ON refunds (store_id, provider_reference) WHERE provider_reference IS NOT NULL",
            "CREATE INDEX refunds_requested_idx ON refunds (store_id, created_at) WHERE status = 'requested'",
        ] {
            exec(manager, index).await?;
        }
        tenant_fk(manager, "refunds", "return_id", "returns").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS refunds").await?;
        exec(manager, "DROP TABLE IF EXISTS payment_captures").await
    }
}
