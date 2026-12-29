use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const fn opts(deleted_at: bool, metadata: bool) -> TenantOpts {
    TenantOpts {
        deleted_at,
        metadata,
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, json, no) = match d {
            Dialect::Postgres => ("uuid", "jsonb", "FALSE"),
            Dialect::Sqlite => ("BLOB", "TEXT", "0"),
        };
        let flag = bool_ty(d);
        let money = money_amount_column(d);
        let currency = money_currency_column(d);

        tenant_table(
            manager,
            "delivery_profiles",
            opts(true, false),
            &format!(
                "name TEXT NOT NULL, \
                 kind TEXT NOT NULL DEFAULT 'shipping' CHECK (kind IN ('shipping', 'digital')), \
                 is_default {flag} NOT NULL DEFAULT {no}, \
                 position INTEGER NOT NULL DEFAULT 0"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_profiles",
            "delivery_profiles_store_kind",
            "store_id, kind",
            Some("deleted_at IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_profiles",
            "delivery_profiles_store_default",
            "store_id",
            Some("is_default AND deleted_at IS NULL"),
        )
        .await?;

        tenant_table(
            manager,
            "delivery_zones",
            opts(true, true),
            &format!("delivery_profile_id {uuid} NOT NULL, name TEXT NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_zones",
            "delivery_zones_store_name",
            "store_id, lower(name)",
            Some("deleted_at IS NULL"),
        )
        .await?;
        tenant_fk(
            manager,
            "delivery_zones",
            "delivery_profile_id",
            "delivery_profiles",
        )
        .await?;

        tenant_table(
            manager,
            "delivery_zone_members",
            opts(false, false),
            &format!(
                "delivery_zone_id {uuid} NOT NULL, \
                 member_type TEXT NOT NULL DEFAULT 'country' CHECK (member_type IN ('country')), \
                 country_code TEXT NOT NULL CHECK (length(country_code) = 2)"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_zone_members",
            "delivery_zone_members_zone_country",
            "store_id, delivery_zone_id, country_code",
            None,
        )
        .await?;

        for col in [
            format!("delivery_profile_id {uuid}"),
            format!("delivery_zone_id {uuid}"),
            "fulfillment_type TEXT NOT NULL DEFAULT 'shipping' \
             CHECK (fulfillment_type IN ('shipping', 'digital', 'pickup'))"
                .into(),
            "calculator_kind TEXT NOT NULL DEFAULT 'flat_rate'".into(),
            format!("calculator_config {json} NOT NULL DEFAULT '{{}}'"),
            "estimated_transit_business_days_min INTEGER".into(),
            "estimated_transit_business_days_max INTEGER".into(),
        ] {
            exec(
                manager,
                &format!("ALTER TABLE delivery_methods ADD COLUMN {col}"),
            )
            .await?;
        }
        tenant_fk(
            manager,
            "delivery_methods",
            "delivery_profile_id",
            "delivery_profiles",
        )
        .await?;
        tenant_fk(
            manager,
            "delivery_methods",
            "delivery_zone_id",
            "delivery_zones",
        )
        .await?;

        // shortcut: rates carry their cart or order owner until fulfillment records exist.
        tenant_table(
            manager,
            "delivery_rates",
            opts(false, true),
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 fulfillment_id {uuid} NOT NULL, \
                 stock_location_id {uuid}, \
                 delivery_profile_id {uuid}, \
                 delivery_method_id {uuid} NOT NULL, \
                 name TEXT NOT NULL, \
                 cost {money} NOT NULL DEFAULT 0 CHECK (cost >= 0), \
                 currency {currency} NOT NULL, \
                 selected {flag} NOT NULL DEFAULT {no}, \
                 estimated_delivery_date TEXT, \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_rates",
            "delivery_rates_one_selected",
            "store_id, fulfillment_id",
            Some("selected"),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_rates",
            "delivery_rates_fulfillment_method",
            "store_id, fulfillment_id, delivery_method_id",
            None,
        )
        .await?;
        tenant_fk(manager, "delivery_rates", "cart_id", "carts").await?;
        tenant_fk(manager, "delivery_rates", "order_id", "orders").await?;
        tenant_fk(
            manager,
            "delivery_rates",
            "delivery_method_id",
            "delivery_methods",
        )
        .await?;

        exec(
            manager,
            "ALTER TABLE carts ADD COLUMN delivery_quote_fingerprint TEXT",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(
            manager,
            "ALTER TABLE carts DROP COLUMN delivery_quote_fingerprint",
        )
        .await?;
        exec(
            manager,
            "DROP INDEX delivery_methods_delivery_profile_id_idx",
        )
        .await?;
        exec(manager, "DROP INDEX delivery_methods_delivery_zone_id_idx").await?;
        for col in [
            "delivery_profile_id",
            "delivery_zone_id",
            "fulfillment_type",
            "calculator_kind",
            "calculator_config",
            "estimated_transit_business_days_min",
            "estimated_transit_business_days_max",
        ] {
            exec(
                manager,
                &format!("ALTER TABLE delivery_methods DROP COLUMN {col}"),
            )
            .await?;
        }
        for table in [
            "delivery_rates",
            "delivery_zone_members",
            "delivery_zones",
            "delivery_profiles",
        ] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
