use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, yes) = match d {
            Dialect::Postgres => ("uuid", "TRUE"),
            Dialect::Sqlite => ("BLOB", "1"),
        };
        let flag = bool_ty(d);
        let money = money_amount_column(d);
        let currency = money_currency_column(d);
        let owner = format!("cart_id {uuid}, order_id {uuid}");
        let one_owner = "CHECK ((cart_id IS NULL) <> (order_id IS NULL))";
        let opts = TenantOpts {
            deleted_at: false,
            metadata: true,
        };

        // Promotion ids are snapshots: replacing a promotion's actions leaves stored rows readable.
        tenant_table(
            manager,
            "discounts",
            opts,
            &format!(
                "{owner}, \
                 line_item_id {uuid}, \
                 fulfillment_id {uuid}, \
                 kind TEXT NOT NULL CHECK (kind IN ('promotion', 'manual')), \
                 scope TEXT NOT NULL CHECK (scope IN ('line_item', 'fulfillment', 'order')), \
                 promotion_id {uuid}, \
                 promotion_action_id {uuid}, \
                 label TEXT NOT NULL, \
                 code TEXT, \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount <= 0), \
                 value {money}, \
                 value_type TEXT, \
                 {one_owner}, \
                 CHECK ((line_item_id IS NULL) <> (fulfillment_id IS NULL)), \
                 CHECK (kind <> 'promotion' OR (promotion_id IS NOT NULL AND promotion_action_id IS NOT NULL))"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "discounts",
            "discounts_action_line",
            "store_id, promotion_action_id, line_item_id",
            Some("promotion_action_id IS NOT NULL AND line_item_id IS NOT NULL"),
        )
        .await?;
        // A cart and its draft share the fulfillment id, so the owner joins this key.
        for col in ["cart_id", "order_id"] {
            tenant_unique(
                manager,
                "discounts",
                &format!("discounts_{col}_action_fulfillment"),
                &format!("store_id, {col}, promotion_action_id, fulfillment_id"),
                Some(&format!("{col} IS NOT NULL AND promotion_action_id IS NOT NULL AND fulfillment_id IS NOT NULL")),
            )
            .await?;
        }

        tenant_table(
            manager,
            "fees",
            opts,
            &format!(
                "{owner}, \
                 line_item_id {uuid}, \
                 fulfillment_id {uuid}, \
                 kind TEXT NOT NULL DEFAULT 'surcharge', \
                 label TEXT NOT NULL, \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount >= 0), \
                 taxable {flag} NOT NULL DEFAULT {yes}, \
                 tax_category_id {uuid}, \
                 source_plugin TEXT, \
                 source_key TEXT, \
                 {one_owner}, \
                 CHECK (line_item_id IS NULL OR fulfillment_id IS NULL), \
                 CHECK ((source_plugin IS NULL) = (source_key IS NULL))"
            ),
        )
        .await?;
        for col in ["cart_id", "order_id"] {
            tenant_unique(
                manager,
                "fees",
                &format!("fees_{col}_source"),
                &format!("store_id, {col}, source_plugin, source_key"),
                Some(&format!("{col} IS NOT NULL AND source_plugin IS NOT NULL")),
            )
            .await?;
        }
        for table in ["discounts", "fees"] {
            for (column, target) in [
                ("cart_id", "carts"),
                ("order_id", "orders"),
                ("line_item_id", "line_items"),
                ("fulfillment_id", "fulfillments"),
            ] {
                tenant_fk(manager, table, column, target).await?;
            }
        }

        tenant_table(
            manager,
            "order_surcharges",
            TenantOpts { deleted_at: false, metadata: false },
            &format!("label TEXT NOT NULL, currency {currency} NOT NULL, amount {money} NOT NULL CHECK (amount > 0)"),
        )
        .await?;
        tenant_unique(
            manager,
            "order_surcharges",
            "order_surcharges_store",
            "store_id",
            None,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["order_surcharges", "fees", "discounts"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
