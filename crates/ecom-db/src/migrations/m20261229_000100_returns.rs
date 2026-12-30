use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, ts) = match d {
            Dialect::Postgres => ("uuid", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT"),
        };
        let money = money_amount_column(d);
        let currency = money_currency_column(d);
        let flag = bool_ty(d);
        let yes = match d {
            Dialect::Postgres => "TRUE",
            Dialect::Sqlite => "1",
        };
        let plain = TenantOpts { deleted_at: false, metadata: false };

        tenant_table(
            manager,
            "return_reasons",
            TenantOpts { deleted_at: false, metadata: true },
            &format!("name TEXT NOT NULL, active {flag} NOT NULL DEFAULT {yes}"),
        )
        .await?;
        tenant_unique(manager, "return_reasons", "return_reasons_store_name", "store_id, lower(name)", None).await?;

        tenant_table(
            manager,
            "returns",
            TenantOpts { deleted_at: false, metadata: true },
            &format!(
                "number TEXT NOT NULL, \
                 order_id {uuid} NOT NULL, \
                 stock_location_id {uuid} NOT NULL, \
                 reason_id {uuid}, \
                 status TEXT NOT NULL DEFAULT 'requested' \
                   CHECK (status IN ('requested', 'approved', 'received', 'refunded', 'canceled')), \
                 currency {currency} NOT NULL, \
                 memo TEXT, \
                 cancel_reason TEXT, \
                 refund_method TEXT CHECK (refund_method IN ('original_payment', 'store_credit')), \
                 settlement_amount {money}, \
                 settlement_status TEXT CHECK (settlement_status IN ('pending', 'completed', 'failed')), \
                 created_by_type TEXT, created_by_id {uuid}, \
                 approved_by_type TEXT, approved_by_id {uuid}, \
                 approved_at {ts}, received_at {ts}, refunded_at {ts}, canceled_at {ts}"
            ),
        )
        .await?;
        tenant_unique(manager, "returns", "returns_store_number", "store_id, number", None).await?;
        tenant_fk(manager, "returns", "order_id", "orders").await?;
        tenant_fk(manager, "returns", "stock_location_id", "stock_locations").await?;
        tenant_fk(manager, "returns", "reason_id", "return_reasons").await?;
        exec(manager, "CREATE INDEX returns_store_status_idx ON returns (store_id, status, created_at)").await?;

        tenant_table(
            manager,
            "return_line_items",
            plain,
            &format!(
                "return_id {uuid} NOT NULL, \
                 fulfillment_item_id {uuid} NOT NULL, \
                 line_item_id {uuid} NOT NULL, \
                 variant_id {uuid} NOT NULL, \
                 quantity INTEGER NOT NULL CHECK (quantity > 0), \
                 received_quantity INTEGER NOT NULL DEFAULT 0 CHECK (received_quantity >= 0 AND received_quantity <= quantity), \
                 resellable_quantity INTEGER NOT NULL DEFAULT 0 CHECK (resellable_quantity >= 0 AND resellable_quantity <= received_quantity), \
                 pre_tax_amount {money} NOT NULL DEFAULT 0, \
                 included_tax_total {money} NOT NULL DEFAULT 0, \
                 additional_tax_total {money} NOT NULL DEFAULT 0"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "return_line_items",
            "return_line_items_return_fulfillment",
            "store_id, return_id, fulfillment_item_id",
            None,
        )
        .await?;
        tenant_fk(manager, "return_line_items", "return_id", "returns").await?;
        tenant_fk(manager, "return_line_items", "fulfillment_item_id", "fulfillment_items").await?;
        tenant_fk(manager, "return_line_items", "line_item_id", "line_items").await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS return_line_items").await?;
        exec(manager, "DROP TABLE IF EXISTS returns").await?;
        exec(manager, "DROP TABLE IF EXISTS return_reasons").await
    }
}
