/// Development/test guard: tenant-table SQL must mention `store_id`.
pub fn tenant_sql_is_scoped(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    const TABLES: &[&str] = &[
        "stores",
        "channels",
        "markets",
        "foundation_money_probes",
        "outbox_events",
        "carts",
        "files",
        "products",
        "variants",
        "option_types",
        "option_values",
        "product_option_types",
        "variant_option_values",
        "categories",
        "category_paths",
        "product_categories",
        "media_items",
        "variant_media_items",
        "slug_histories",
        "product_publications",
        "category_publications",
        "search_documents",
        "search_documents_fts",
        "prices",
        "promotions",
        "promotion_rules",
        "promotion_rule_products",
        "promotion_actions",
        "calculators",
        "purchase_promotions",
        "promotion_redemptions",
        "order_surcharges",
        "fees",
        "discounts",
        "tax_lines",
        "tax_rates",
        "tax_categories",
        "stock_locations",
        "stock_levels",
        "stock_movements",
        "stock_transfers",
        "stock_transfer_items",
        "stock_receipts",
        "stock_receipt_items",
        "customers",
        "addresses",
        "delivery_methods",
        "delivery_profiles",
        "delivery_zones",
        "delivery_zone_members",
        "delivery_rates",
        "fulfillments",
        "fulfillment_items",
        "deliveries",
        "orders",
        "line_items",
        "stock_reservations",
        "payment_methods",
        "payments",
        "payment_captures",
        "refunds",
        "payment_sessions",
        "allowed_origins",
        "store_plugins",
        "store_plugin_secrets",
        "plugin_webhook_endpoints",
        "plugin_inbound_webhooks",
        "customer_credentials",
        "customer_sessions",
        "customer_refresh_tokens",
        "customer_password_reset_tokens",
        "number_sequences",
        "event_deliveries",
        "email_deliveries",
        "webhook_endpoints",
        "webhook_deliveries",
        "gift_cards",
        "gift_card_holds",
        "store_credits",
        "store_credit_events",
        "digital_assets",
        "digital_links",
        "delivery_method_stock_locations",
        "return_reasons",
        "returns",
        "return_line_items",
        "imports",
        "import_rows",
        "exports",
        "custom_field_definitions",
        "custom_field_choices",
        "custom_fields",
        "customer_groups",
        "customer_group_members",
        "companies",
        "company_paths",
        "invitations",
        "tax_identifiers",
        "tax_exemption_reasons",
        "tax_exemption_certificates",
        "catalogs",
        "catalog_products",
        "catalog_assignments",
        "catalog_quantity_rules",
        "price_lists",
        "channel_customer_groups",
        "sellers",
        "seller_translations",
        "seller_requirements",
        "seller_requirement_custom_fields",
        "seller_requirement_submissions",
        "commission_rates",
        "commission_rate_values",
        "commission_rules",
        "commission_rule_products",
        "commission_lines",
        "seller_transfers",
        "seller_payouts",
        "order_groups",
        "payment_splits",
        "product_submissions",
    ];
    let touches_tenant = TABLES.iter().any(|table| {
        lower.contains(&format!(" {table} "))
            || lower.contains(&format!(" {table}\n"))
            || lower.ends_with(&format!(" {table}"))
            || lower.contains(&format!("from {table}"))
            || lower.contains(&format!("into {table}"))
            || lower.contains(&format!("update {table}"))
            || lower.contains(&format!("join {table}"))
    });
    if !touches_tenant {
        return true;
    }
    lower.contains("store_id") || lower.contains("ecom_current_store")
}

pub fn assert_tenant_sql(sql: &str) -> Result<(), String> {
    if tenant_sql_is_scoped(sql) {
        Ok(())
    } else {
        Err(format!(
            "tenant query outside Tx must filter store_id: {sql}"
        ))
    }
}

pub fn development_guard_enabled() -> bool {
    match std::env::var("ECOM_MODE").ok().as_deref() {
        Some("production") => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::tenant_sql_is_scoped;

    #[test]
    fn new_tenant_tables_require_store_id() {
        assert!(!tenant_sql_is_scoped("SELECT id FROM products"));
        assert!(tenant_sql_is_scoped(
            "SELECT id FROM products WHERE store_id = $1"
        ));
        assert!(!tenant_sql_is_scoped("SELECT id FROM payments"));
        assert!(tenant_sql_is_scoped(
            "SELECT id FROM payments WHERE store_id = $1"
        ));
        assert!(!tenant_sql_is_scoped("SELECT id FROM carts"));
        assert!(tenant_sql_is_scoped(
            "SELECT id FROM carts WHERE store_id = $1"
        ));
    }
}
