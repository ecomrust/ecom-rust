use crate::dialect::{Dialect, money_amount_column, money_currency_column, rate_column};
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
        let (uuid, json, no, yes, max_rate) = match d {
            Dialect::Postgres => ("uuid", "jsonb", "FALSE", "TRUE", "999.99999"),
            Dialect::Sqlite => ("BLOB", "TEXT", "0", "1", "99999999"),
        };
        let flag = bool_ty(d);
        let money = money_amount_column(d);
        let currency = money_currency_column(d);
        let rate = format!(
            "rate {} NOT NULL CHECK (rate >= 0 AND rate <= {max_rate})",
            rate_column(d)
        );

        tenant_table(
            manager,
            "tax_categories",
            TenantOpts {
                deleted_at: true,
                metadata: false,
            },
            &format!(
                "name TEXT NOT NULL, \
                 description TEXT, \
                 tax_code TEXT, \
                 is_default {flag} NOT NULL DEFAULT {no}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "tax_categories",
            "tax_categories_name",
            "store_id, lower(name)",
            Some("deleted_at IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "tax_categories",
            "tax_categories_default",
            "store_id",
            Some(&format!("is_default = {yes} AND deleted_at IS NULL")),
        )
        .await?;

        tenant_table(
            manager,
            "tax_rates",
            TenantOpts {
                deleted_at: true,
                metadata: true,
            },
            &format!(
                "tax_category_id {uuid} NOT NULL, \
                 name TEXT NOT NULL, \
                 {rate}, \
                 country_code TEXT CHECK (length(country_code) = 2), \
                 state_code TEXT, \
                 show_rate_in_label {flag} NOT NULL DEFAULT {yes}, \
                 CHECK (state_code IS NULL OR country_code IS NOT NULL)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "tax_rates",
            "tax_rates_name",
            "store_id, lower(name)",
            Some("deleted_at IS NULL"),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX tax_rates_category_idx ON tax_rates (store_id, tax_category_id, country_code, state_code) WHERE deleted_at IS NULL",
        )
        .await?;

        tenant_table(
            manager,
            "tax_lines",
            TenantOpts { deleted_at: false, metadata: true },
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 target_type TEXT NOT NULL CHECK (target_type IN ('line_item', 'fulfillment', 'fee', 'return_line_item')), \
                 line_item_id {uuid}, \
                 fulfillment_id {uuid}, \
                 fee_id {uuid}, \
                 return_line_item_id {uuid}, \
                 tax_rate_id {uuid}, \
                 original_tax_line_id {uuid}, \
                 post_sale_id {uuid}, \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount >= 0), \
                 {rate}, \
                 label TEXT NOT NULL, \
                 included {flag} NOT NULL DEFAULT {no}, \
                 credit {flag} NOT NULL DEFAULT {no}, \
                 taxability_reason TEXT NOT NULL DEFAULT 'standard_rated', \
                 country_code TEXT CHECK (length(country_code) = 2), \
                 state_code TEXT, \
                 provider TEXT NOT NULL, \
                 data {json} NOT NULL DEFAULT '{{}}', \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL)), \
                 CHECK ((target_type = 'line_item') = (line_item_id IS NOT NULL)), \
                 CHECK ((target_type = 'fulfillment') = (fulfillment_id IS NOT NULL)), \
                 CHECK ((target_type = 'fee') = (fee_id IS NOT NULL)), \
                 CHECK ((target_type = 'return_line_item') = (return_line_item_id IS NOT NULL)), \
                 CHECK (target_type <> 'return_line_item' OR (order_id IS NOT NULL AND post_sale_id IS NOT NULL))"
            ),
        )
        .await?;
        for (column, target) in [
            ("cart_id", "carts"),
            ("order_id", "orders"),
            ("line_item_id", "line_items"),
            ("fulfillment_id", "fulfillments"),
            ("fee_id", "fees"),
            ("tax_rate_id", "tax_rates"),
        ] {
            tenant_fk(manager, "tax_lines", column, target).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["tax_lines", "tax_rates", "tax_categories"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
