use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const fn opts(metadata: bool) -> TenantOpts {
    TenantOpts {
        deleted_at: false,
        metadata,
    }
}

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
            "fulfillments",
            opts(true),
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 sequence INTEGER, \
                 number TEXT, \
                 stock_location_id {uuid} NOT NULL, \
                 address_id {uuid}, \
                 delivery_profile_id {uuid}, \
                 status TEXT NOT NULL DEFAULT 'unfulfilled' \
                   CHECK (status IN ('unfulfilled', 'fulfilled', 'delivered', 'canceled')), \
                 fulfillment_type TEXT NOT NULL DEFAULT 'shipping' \
                   CHECK (fulfillment_type IN ('shipping', 'digital', 'pickup')), \
                 currency {currency} NOT NULL, \
                 cost {money} NOT NULL DEFAULT 0 CHECK (cost >= 0), \
                 discount_total {money} NOT NULL DEFAULT 0, \
                 fee_total {money} NOT NULL DEFAULT 0, \
                 pre_tax_amount {money} NOT NULL DEFAULT 0, \
                 included_tax_total {money} NOT NULL DEFAULT 0, \
                 additional_tax_total {money} NOT NULL DEFAULT 0, \
                 dispatch_claimed_at {ts}, \
                 fulfilled_at {ts}, \
                 delivered_at {ts}, \
                 canceled_at {ts}, \
                 lock_version INTEGER NOT NULL DEFAULT 0, \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL)), \
                 CHECK ((order_id IS NULL) = (sequence IS NULL) AND (sequence IS NULL) = (number IS NULL))"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "fulfillments",
            "fulfillments_store_number",
            "store_id, number",
            Some("number IS NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "fulfillments",
            "fulfillments_order_sequence",
            "store_id, order_id, sequence",
            Some("order_id IS NOT NULL"),
        )
        .await?;
        tenant_fk(manager, "fulfillments", "cart_id", "carts").await?;
        tenant_fk(
            manager,
            "fulfillments",
            "stock_location_id",
            "stock_locations",
        )
        .await?;

        tenant_table(
            manager,
            "fulfillment_items",
            opts(false),
            &format!(
                "fulfillment_id {uuid} NOT NULL, \
                 line_item_id {uuid} NOT NULL, \
                 variant_id {uuid} NOT NULL, \
                 order_id {uuid}, \
                 quantity INTEGER NOT NULL CHECK (quantity > 0), \
                 status TEXT NOT NULL DEFAULT 'on_hand' \
                   CHECK (status IN ('on_hand', 'backordered', 'shipped', 'returned')), \
                 finalized {flag} NOT NULL DEFAULT {no}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "fulfillment_items",
            "fulfillment_items_line_status",
            "store_id, fulfillment_id, line_item_id, variant_id, status",
            None,
        )
        .await?;
        tenant_fk(manager, "fulfillment_items", "line_item_id", "line_items").await?;
        tenant_fk(manager, "fulfillment_items", "order_id", "orders").await?;

        tenant_table(
            manager,
            "deliveries",
            opts(false),
            &format!(
                "owner_type TEXT NOT NULL DEFAULT 'fulfillment' CHECK (owner_type IN ('fulfillment')), \
                 fulfillment_id {uuid} NOT NULL, \
                 tracking_number TEXT NOT NULL, \
                 carrier TEXT, \
                 status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'pre_transit', \
                   'in_transit', 'out_for_delivery', 'available_for_pickup', 'delivered', \
                   'return_to_sender', 'failure', 'unknown')), \
                 delivered_at {ts}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "deliveries",
            "deliveries_fulfillment_tracking",
            "store_id, fulfillment_id, tracking_number",
            None,
        )
        .await?;

        exec(
            manager,
            "ALTER TABLE orders ADD COLUMN fulfillment_status TEXT CHECK (fulfillment_status IN \
             ('unfulfilled', 'backorder', 'partial', 'fulfilled', 'delivered', 'canceled'))",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "ALTER TABLE orders DROP COLUMN fulfillment_status").await?;
        for table in ["deliveries", "fulfillment_items", "fulfillments"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
