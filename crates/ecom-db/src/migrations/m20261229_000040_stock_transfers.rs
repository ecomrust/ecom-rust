use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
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
        let plain = TenantOpts {
            deleted_at: false,
            metadata: false,
        };
        tenant_table(
            manager,
            "stock_transfers",
            plain,
            &format!(
                "number TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN \
                   ('draft', 'in_transit', 'partially_received', 'received', 'over_received', 'canceled')), \
                 source_location_id {uuid} NOT NULL, \
                 destination_location_id {uuid} NOT NULL, \
                 reference TEXT, \
                 notes TEXT, \
                 shipped_at {ts}, \
                 received_at {ts}, \
                 closed_short_at {ts}, \
                 close_reason TEXT, \
                 created_by_type TEXT, \
                 created_by_id {uuid}, \
                 CHECK (source_location_id <> destination_location_id)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "stock_transfers",
            "stock_transfers_store_number",
            "store_id, number",
            None,
        )
        .await?;
        tenant_fk(
            manager,
            "stock_transfers",
            "source_location_id",
            "stock_locations",
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX stock_transfers_store_status_idx ON stock_transfers (store_id, status, id DESC)",
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX stock_transfers_destination_idx ON stock_transfers (store_id, destination_location_id, status)",
        )
        .await?;

        tenant_table(
            manager,
            "stock_transfer_items",
            plain,
            &format!(
                "stock_transfer_id {uuid} NOT NULL, \
                 variant_id {uuid} NOT NULL, \
                 quantity_shipped INTEGER NOT NULL CHECK (quantity_shipped > 0), \
                 quantity_received INTEGER NOT NULL DEFAULT 0 CHECK (quantity_received >= 0), \
                 quantity_rejected INTEGER NOT NULL DEFAULT 0 CHECK (quantity_rejected >= 0)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "stock_transfer_items",
            "stock_transfer_items_store_variant",
            "store_id, stock_transfer_id, variant_id",
            None,
        )
        .await?;
        tenant_fk(manager, "stock_transfer_items", "variant_id", "variants").await?;

        tenant_table(
            manager,
            "stock_receipts",
            plain,
            &format!(
                "number TEXT NOT NULL, \
                 receivable_type TEXT NOT NULL DEFAULT 'stock_transfer' CHECK (receivable_type = 'stock_transfer'), \
                 stock_transfer_id {uuid} NOT NULL, \
                 reference TEXT, \
                 notes TEXT, \
                 received_at {ts} NOT NULL, \
                 received_by_type TEXT, \
                 received_by_id {uuid}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "stock_receipts",
            "stock_receipts_store_number",
            "store_id, number",
            None,
        )
        .await?;
        tenant_fk(
            manager,
            "stock_receipts",
            "stock_transfer_id",
            "stock_transfers",
        )
        .await?;

        tenant_table(
            manager,
            "stock_receipt_items",
            plain,
            &format!(
                "stock_receipt_id {uuid} NOT NULL, \
                 line_type TEXT NOT NULL DEFAULT 'stock_transfer_item' CHECK (line_type = 'stock_transfer_item'), \
                 stock_transfer_item_id {uuid} NOT NULL, \
                 quantity_accepted INTEGER NOT NULL DEFAULT 0 CHECK (quantity_accepted >= 0), \
                 quantity_rejected INTEGER NOT NULL DEFAULT 0 CHECK (quantity_rejected >= 0), \
                 rejection_reason TEXT CHECK (rejection_reason IN ('damaged', 'wrong_item', 'expired', 'other')), \
                 notes TEXT, \
                 CHECK (quantity_accepted > 0 OR quantity_rejected > 0), \
                 CHECK (quantity_rejected = 0 OR rejection_reason IS NOT NULL)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "stock_receipt_items",
            "stock_receipt_items_store_line",
            "store_id, stock_receipt_id, stock_transfer_item_id",
            None,
        )
        .await?;
        tenant_fk(
            manager,
            "stock_receipt_items",
            "stock_transfer_item_id",
            "stock_transfer_items",
        )
        .await?;

        exec(
            manager,
            "CREATE INDEX stock_reservations_store_expires_idx ON stock_reservations (store_id, expires_at) \
             WHERE cart_id IS NOT NULL AND order_id IS NULL",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(
            manager,
            "DROP INDEX IF EXISTS stock_reservations_store_expires_idx",
        )
        .await?;
        for table in [
            "stock_receipt_items",
            "stock_receipts",
            "stock_transfer_items",
            "stock_transfers",
        ] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
