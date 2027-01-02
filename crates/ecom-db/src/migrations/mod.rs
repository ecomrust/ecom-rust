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
mod m20261231_000102_plugin_data;
mod m20261231_000103_plugin_failure_policy;
mod m20270101_000104_b2b;
mod m20270101_000105_company_memberships;
mod m20270101_000106_channel_customer_groups;
mod m20270102_000107_list_price_unique;
mod m20270102_000108_marketplace;
mod m20270102_000109_marketplace_links;
mod m20270102_000110_package_types;

use sea_orm_migration::prelude::*;
use sha2::{Digest, Sha256};

pub struct Migrator;

/// Compiled migration sources, in the same order as [`Migrator::migrations`].
/// `mod.rs` is first so a change to the registered set also changes the stamp.
const MIGRATION_SOURCES: &[&str] = &[
    include_str!("mod.rs"),
    include_str!("m20261228_000001_bootstrap.rs"),
    include_str!("m20261228_000002_tenant_stores.rs"),
    include_str!("m20261228_000003_money_probe.rs"),
    include_str!("m20261228_000004_outbox.rs"),
    include_str!("m20261228_000005_claim_outbox.rs"),
    include_str!("m20261228_000006_identity.rs"),
    include_str!("m20261228_000007_resolve_api_key.rs"),
    include_str!("m20261228_000008_carts_idempotency.rs"),
    include_str!("m20261228_000009_plugin_registry.rs"),
    include_str!("m20261228_000010_commerce_catalog.rs"),
    include_str!("m20261228_000011_commerce_purchase.rs"),
    include_str!("m20261229_000012_list_store_ids.rs"),
    include_str!("m20261229_000013_market_return_window.rs"),
    include_str!("m20261229_000014_lease_outbox.rs"),
    include_str!("m20261229_000030_stock_ledger.rs"),
    include_str!("m20261229_000035_delivery_rates.rs"),
    include_str!("m20261229_000040_stock_transfers.rs"),
    include_str!("m20261229_000045_fulfillments.rs"),
    include_str!("m20261229_000050_promotions.rs"),
    include_str!("m20261229_000055_payment_references.rs"),
    include_str!("m20261229_000056_payment_captures_refunds.rs"),
    include_str!("m20261229_000057_refund_attempts.rs"),
    include_str!("m20261229_000060_taxes.rs"),
    include_str!("m20261229_000061_discounts_and_fees.rs"),
    include_str!("m20261229_000065_payment_sessions.rs"),
    include_str!("m20261229_000066_store_plugins.rs"),
    include_str!("m20261229_000075_email_deliveries.rs"),
    include_str!("m20261229_000076_webhooks.rs"),
    include_str!("m20261229_000077_delivery_recovery.rs"),
    include_str!("m20261229_000078_delivery_parking.rs"),
    include_str!("m20261229_000080_customer_tokens.rs"),
    include_str!("m20261229_000081_customer_accounts.rs"),
    include_str!("m20261229_000082_customer_totals_backfill.rs"),
    include_str!("m20261229_000085_stored_value.rs"),
    include_str!("m20261229_000086_stored_value_guards.rs"),
    include_str!("m20261229_000090_digital_goods.rs"),
    include_str!("m20261229_000091_pickup_locations.rs"),
    include_str!("m20261229_000092_quoted_delivery_kind.rs"),
    include_str!("m20261229_000095_csv_imports_exports.rs"),
    include_str!("m20261229_000100_returns.rs"),
    include_str!("m20261231_000101_plugin_publisher_keys.rs"),
    include_str!("m20261231_000102_plugin_data.rs"),
    include_str!("m20261231_000103_plugin_failure_policy.rs"),
    include_str!("m20270101_000104_b2b.rs"),
    include_str!("m20270101_000105_company_memberships.rs"),
    include_str!("m20270101_000106_channel_customer_groups.rs"),
    include_str!("m20270102_000107_list_price_unique.rs"),
    include_str!("m20270102_000108_marketplace.rs"),
    include_str!("m20270102_000109_marketplace_links.rs"),
    include_str!("m20270102_000110_package_types.rs"),
];

/// Identifies the migration set a template database was built from.
///
/// The stamp is a SHA-256 of every compiled migration source, so an edited
/// body changes the stamp even when the count and names stay the same.
pub fn migration_stamp() -> String {
    debug_assert_eq!(
        MIGRATION_SOURCES.len(),
        Migrator::migrations().len() + 1,
        "every migration source must be included in the template stamp"
    );
    stamp_sources(MIGRATION_SOURCES)
}

fn stamp_sources(sources: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for source in sources {
        hasher.update((source.len() as u64).to_le_bytes());
        hasher.update(source.as_bytes());
    }
    format!("{:x}", hasher.finalize())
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
            Box::new(m20261231_000102_plugin_data::Migration),
            Box::new(m20261231_000103_plugin_failure_policy::Migration),
            Box::new(m20270101_000104_b2b::Migration),
            Box::new(m20270101_000105_company_memberships::Migration),
            Box::new(m20270101_000106_channel_customer_groups::Migration),
            Box::new(m20270102_000107_list_price_unique::Migration),
            Box::new(m20270102_000108_marketplace::Migration),
            Box::new(m20270102_000109_marketplace_links::Migration),
            Box::new(m20270102_000110_package_types::Migration),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{Migrator, MigratorTrait, migration_stamp, stamp_sources};

    #[test]
    fn migration_stamp_changes_when_a_body_changes() {
        let original = stamp_sources(&["fn up() { create table stores; }"]);
        let edited = stamp_sources(&["fn up() { create table stores; create table stale_probe; }"]);
        assert_ne!(original, edited);
        assert_eq!(original.len(), 64);
    }

    #[test]
    fn migration_stamp_is_not_only_count_and_names() {
        let migrations = Migrator::migrations();
        let last = migrations
            .last()
            .map(|migration| migration.name().to_string())
            .unwrap_or_default();
        let stamp = migration_stamp();
        assert_ne!(stamp, format!("{}-{last}", migrations.len()));
        assert_eq!(stamp.len(), 64);
        assert!(stamp.chars().all(|ch| ch.is_ascii_hexdigit()));
    }
}
