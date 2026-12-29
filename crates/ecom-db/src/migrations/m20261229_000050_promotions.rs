use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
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
        let (uuid, json, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "jsonb", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT", "TEXT"),
        };
        let config = format!("config {json} NOT NULL DEFAULT '{{}}'");

        tenant_table(
            manager,
            "promotions",
            opts(true),
            &format!(
                "name TEXT NOT NULL, \
                 description TEXT, \
                 kind TEXT NOT NULL DEFAULT 'coupon_code' CHECK (kind IN ('coupon_code', 'automatic')), \
                 code TEXT, \
                 starts_at {ts} NOT NULL, \
                 expires_at {ts}, \
                 usage_limit INTEGER CHECK (usage_limit > 0), \
                 match_policy TEXT NOT NULL DEFAULT 'all' CHECK (match_policy IN ('all', 'any')), \
                 CHECK ((kind = 'coupon_code') = (code IS NOT NULL)), \
                 CHECK (expires_at IS NULL OR expires_at >= starts_at)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "promotions",
            "promotions_store_code",
            "store_id, code",
            Some("code IS NOT NULL"),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX promotions_kind_window_idx ON promotions (store_id, kind, starts_at, expires_at)",
        )
        .await?;

        tenant_table(
            manager,
            "promotion_rules",
            opts(false),
            &format!(
                "promotion_id {uuid} NOT NULL, \
                 kind TEXT NOT NULL CHECK (kind IN ('currency', 'item_total', 'product')), \
                 {config}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "promotion_rules",
            "promotion_rules_promotion_kind",
            "store_id, promotion_id, kind",
            None,
        )
        .await?;

        tenant_table(
            manager,
            "promotion_rule_products",
            opts(false),
            &format!("promotion_rule_id {uuid} NOT NULL, product_id {uuid} NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "promotion_rule_products",
            "promotion_rule_products_rule_product",
            "store_id, promotion_rule_id, product_id",
            None,
        )
        .await?;
        tenant_fk(manager, "promotion_rule_products", "product_id", "products").await?;

        tenant_table(
            manager,
            "promotion_actions",
            opts(false),
            &format!(
                "promotion_id {uuid} NOT NULL, \
                 kind TEXT NOT NULL CHECK (kind IN ('order_discount', 'line_item_discount', 'free_shipping')), \
                 {config}, \
                 position INTEGER NOT NULL DEFAULT 0"
            ),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX promotion_actions_promotion_idx ON promotion_actions (store_id, promotion_id, position)",
        )
        .await?;

        tenant_table(
            manager,
            "calculators",
            opts(false),
            &format!(
                "promotion_action_id {uuid} NOT NULL, \
                 scope TEXT NOT NULL CHECK (scope IN ('promotion', 'line_item')), \
                 kind TEXT NOT NULL CHECK (kind IN ('flat_rate', 'flat_percent_item_total', 'percent_on_line_item')), \
                 {config}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "calculators",
            "calculators_promotion_action",
            "store_id, promotion_action_id",
            None,
        )
        .await?;

        tenant_table(
            manager,
            "purchase_promotions",
            opts(false),
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 promotion_id {uuid} NOT NULL, \
                 code TEXT, \
                 status TEXT NOT NULL DEFAULT 'applied' CHECK (status IN ('pending', 'applied')), \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))"
            ),
        )
        .await?;
        for owner in ["cart_id", "order_id"] {
            tenant_unique(
                manager,
                "purchase_promotions",
                &format!("purchase_promotions_{owner}_promotion"),
                &format!("store_id, {owner}, promotion_id"),
                Some(&format!("{owner} IS NOT NULL")),
            )
            .await?;
        }
        tenant_fk(manager, "purchase_promotions", "promotion_id", "promotions").await?;

        tenant_table(
            manager,
            "promotion_redemptions",
            opts(false),
            &format!(
                "promotion_id {uuid} NOT NULL, \
                 order_id {uuid} NOT NULL, \
                 customer_id {uuid}, \
                 status TEXT NOT NULL DEFAULT 'reserved' CHECK (status IN ('reserved', 'consumed'))"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "promotion_redemptions",
            "promotion_redemptions_promotion_order",
            "store_id, promotion_id, order_id",
            None,
        )
        .await?;
        tenant_fk(manager, "promotion_redemptions", "order_id", "orders").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            "promotion_redemptions",
            "purchase_promotions",
            "calculators",
            "promotion_actions",
            "promotion_rule_products",
            "promotion_rules",
            "promotions",
        ] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
