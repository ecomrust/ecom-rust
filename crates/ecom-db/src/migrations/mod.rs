mod m20261228_000001_bootstrap;
mod m20261228_000002_tenant_stores;
mod m20261228_000003_money_probe;
mod m20261228_000004_outbox;
mod m20261228_000005_claim_outbox;
mod m20261228_000006_identity;
mod m20261228_000007_resolve_api_key;
mod m20261228_000008_carts_idempotency;
mod m20261228_000009_plugin_registry;
mod m20261228_000010_commerce_catalog;
mod m20261228_000011_commerce_purchase;
mod m20261229_000012_list_store_ids;
mod m20261229_000013_market_return_window;
mod m20261229_000014_lease_outbox;
mod m20261229_000030_stock_ledger;
mod m20261229_000035_delivery_rates;
mod m20261229_000040_stock_transfers;
mod m20261229_000045_fulfillments;
mod m20261229_000050_promotions;
mod m20261229_000055_payment_references;
mod m20261229_000056_payment_captures_refunds;
mod m20261229_000057_refund_attempts;
mod m20261229_000060_taxes;
mod m20261229_000061_discounts_and_fees;
mod m20261229_000065_payment_sessions;
mod m20261229_000066_store_plugins;
mod m20261229_000075_email_deliveries;
mod m20261229_000076_webhooks;
mod m20261229_000077_delivery_recovery;
mod m20261229_000078_delivery_parking;
mod m20261229_000080_customer_tokens;
mod m20261229_000081_customer_accounts;
mod m20261229_000082_customer_totals_backfill;
mod m20261229_000085_stored_value;
mod m20261229_000086_stored_value_guards;
mod m20261229_000090_digital_goods;
mod m20261229_000091_pickup_locations;
mod m20261229_000092_quoted_delivery_kind;
mod m20261229_000095_csv_imports_exports;
mod m20261229_000100_returns;
mod m20261231_000101_plugin_publisher_keys;

use sea_orm_migration::prelude::*;

pub struct Migrator;

/// Identifies the migration set a template database was built from.
pub fn migration_stamp() -> String {
    let migrations = Migrator::migrations();
    let last = migrations
        .last()
        .map(|migration| migration.name().to_string())
        .unwrap_or_default();
    format!("{}-{last}", migrations.len())
}

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261228_000001_bootstrap::Migration),
            Box::new(m20261228_000002_tenant_stores::Migration),
            Box::new(m20261228_000003_money_probe::Migration),
            Box::new(m20261228_000004_outbox::Migration),
            Box::new(m20261228_000005_claim_outbox::Migration),
            Box::new(m20261228_000006_identity::Migration),
            Box::new(m20261228_000007_resolve_api_key::Migration),
            Box::new(m20261228_000008_carts_idempotency::Migration),
            Box::new(m20261228_000009_plugin_registry::Migration),
            Box::new(m20261228_000010_commerce_catalog::Migration),
            Box::new(m20261228_000011_commerce_purchase::Migration),
            Box::new(m20261229_000012_list_store_ids::Migration),
            Box::new(m20261229_000013_market_return_window::Migration),
            Box::new(m20261229_000014_lease_outbox::Migration),
            Box::new(m20261229_000030_stock_ledger::Migration),
            Box::new(m20261229_000035_delivery_rates::Migration),
            Box::new(m20261229_000040_stock_transfers::Migration),
            Box::new(m20261229_000045_fulfillments::Migration),
            Box::new(m20261229_000050_promotions::Migration),
            Box::new(m20261229_000055_payment_references::Migration),
            Box::new(m20261229_000056_payment_captures_refunds::Migration),
            Box::new(m20261229_000057_refund_attempts::Migration),
            Box::new(m20261229_000060_taxes::Migration),
            Box::new(m20261229_000061_discounts_and_fees::Migration),
            Box::new(m20261229_000065_payment_sessions::Migration),
            Box::new(m20261229_000066_store_plugins::Migration),
            Box::new(m20261229_000075_email_deliveries::Migration),
            Box::new(m20261229_000076_webhooks::Migration),
            Box::new(m20261229_000077_delivery_recovery::Migration),
            Box::new(m20261229_000078_delivery_parking::Migration),
            Box::new(m20261229_000080_customer_tokens::Migration),
            Box::new(m20261229_000081_customer_accounts::Migration),
            Box::new(m20261229_000082_customer_totals_backfill::Migration),
            Box::new(m20261229_000085_stored_value::Migration),
            Box::new(m20261229_000086_stored_value_guards::Migration),
            Box::new(m20261229_000090_digital_goods::Migration),
            Box::new(m20261229_000091_pickup_locations::Migration),
            Box::new(m20261229_000092_quoted_delivery_kind::Migration),
            Box::new(m20261229_000095_csv_imports_exports::Migration),
            Box::new(m20261229_000100_returns::Migration),
            Box::new(m20261231_000101_plugin_publisher_keys::Migration),
        ]
    }
}
