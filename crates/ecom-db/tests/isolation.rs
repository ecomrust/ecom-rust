use ecom_db::Dialect;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use uuid::Uuid;

const TENANT_TABLES: [&str; 121] = [
    "channels",
    "markets",
    "outbox_events",
    "carts",
    "idempotency_keys",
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
    "plugin_circuit_breakers",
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
    "seller_payouts",
    "seller_transfers",
    "order_groups",
    "payment_splits",
    "product_submissions",
    "package_types",
];

fn require_postgres_isolation() {
    assert_eq!(
        test_dialect(),
        Dialect::Postgres,
        "isolation tests require PostgreSQL and refuse SQLite"
    );
}

async fn count_sql(conn: &impl ConnectionTrait, sql: &str, store: Option<Uuid>) -> i64 {
    let stmt = match store {
        Some(store) => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            [store.to_string().into()],
        ),
        None => Statement::from_string(DatabaseBackend::Postgres, sql),
    };
    conn.query_one_raw(stmt)
        .await
        .expect("count query")
        .expect("count row")
        .try_get("", "n")
        .expect("n")
}

async fn seed_store_rows(db: &TestDb, store_id: Uuid, tag: &str) {
    let txn = db.db().conn().begin().await.expect("begin seed");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [store_id.to_string().into()],
    ))
    .await
    .expect("set store for seed");

    let channel_id: Uuid = txn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM channels WHERE store_id = $1::uuid",
            [store_id.to_string().into()],
        ))
        .await
        .expect("channel lookup")
        .expect("seeded channel")
        .try_get("", "id")
        .expect("channel id");

    let market_id = Uuid::now_v7();
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, \
         tax_inclusive, is_default, position, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3, 'USD', 'en', 'US', false, true, 0, now(), now())",
        [
            market_id.to_string().into(),
            store_id.to_string().into(),
            format!("Market {tag}").into(),
        ],
    ))
    .await
    .expect("insert market");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO outbox_events (store_id, id, name, payload, actor) \
         VALUES ($1::uuid, $2::uuid, 'isolation.probe', '{}'::jsonb, '{}'::jsonb)",
        [
            store_id.to_string().into(),
            Uuid::now_v7().to_string().into(),
        ],
    ))
    .await
    .expect("insert outbox event");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO event_deliveries (store_id, id, event_id, subscriber, completed_at, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3::uuid, 'isolation.probe', now(), now(), now())",
        [
            store_id.to_string().into(),
            Uuid::now_v7().to_string().into(),
            Uuid::now_v7().to_string().into(),
        ],
    ))
    .await
    .expect("insert event delivery");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, decode($5, 'hex'), now(), now())",
        [
            Uuid::now_v7().to_string().into(),
            store_id.to_string().into(),
            channel_id.to_string().into(),
            market_id.to_string().into(),
            format!("{tag}{tag}").into(),
        ],
    ))
    .await
    .expect("insert cart");

    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO idempotency_keys (id, store_id, surface, caller_hash, key, fingerprint, \
         lease_expires_at, expires_at, created_at, updated_at) \
         VALUES ($1::uuid, $2::uuid, 'store', decode('aa', 'hex'), $3, decode('bb', 'hex'), \
         now() + interval '1 hour', now() + interval '1 day', now(), now())",
        [
            Uuid::now_v7().to_string().into(),
            store_id.to_string().into(),
            format!("idem-{tag}").into(),
        ],
    ))
    .await
    .expect("insert idempotency key");

    seed_commerce_rows(&txn, store_id, channel_id, market_id, tag).await;

    txn.commit().await.expect("commit seed");
}

async fn seed_commerce_rows(
    txn: &impl ConnectionTrait,
    store_id: Uuid,
    channel_id: Uuid,
    market_id: Uuid,
    tag: &str,
) {
    let product_id = Uuid::now_v7();
    let variant_id = Uuid::now_v7();
    let option_type_id = Uuid::now_v7();
    let option_value_id = Uuid::now_v7();
    let category_id = Uuid::now_v7();
    let file_id = Uuid::now_v7();
    let media_id = Uuid::now_v7();
    let location_id = Uuid::now_v7();
    let level_id = Uuid::now_v7();
    let customer_id = Uuid::now_v7();
    let address_id = Uuid::now_v7();
    let method_id = Uuid::now_v7();
    let cart_id = Uuid::now_v7();
    let order_id = Uuid::now_v7();
    let line_id = Uuid::now_v7();
    let payment_method_id = Uuid::now_v7();
    let payment_id = Uuid::now_v7();
    let seller_id = Uuid::now_v7();
    let seller_requirement_id = Uuid::now_v7();
    let seller_requirement_submission_id = Uuid::now_v7();
    let seller_custom_field_id = Uuid::now_v7();
    let commission_rate_id = Uuid::now_v7();
    let commission_rule_id = Uuid::now_v7();
    let seller_payout_id = Uuid::now_v7();
    let order_group_id = Uuid::now_v7();
    let store = store_id.to_string();

    let inserts = [
        format!(
            "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
             byte_size, status, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, 'public', '{tag}/file', 'a.jpg', \
             'image/jpeg', 12, 'ready', now(), now())"
        ),
        format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ('{product_id}'::uuid, '{store}'::uuid, 'Tee {tag}', 'tee-{tag}', 'active', now(), now())"
        ),
        format!(
            "INSERT INTO variants (id, store_id, product_id, sku, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{product_id}'::uuid, 'SKU-{tag}', now(), now())"
        ),
        format!(
            "INSERT INTO option_types (id, store_id, name, label, created_at, updated_at) \
             VALUES ('{option_type_id}'::uuid, '{store}'::uuid, 'size-{tag}', 'Size', now(), now())"
        ),
        format!(
            "INSERT INTO option_values (id, store_id, option_type_id, name, label, created_at, updated_at) \
             VALUES ('{option_value_id}'::uuid, '{store}'::uuid, '{option_type_id}'::uuid, 'm', 'M', now(), now())"
        ),
        format!(
            "INSERT INTO product_option_types (id, store_id, product_id, option_type_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{product_id}'::uuid, '{option_type_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO variant_option_values (id, store_id, variant_id, option_type_id, option_value_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, '{option_type_id}'::uuid, '{option_value_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO categories (id, store_id, name, pretty_name, permalink, created_at, updated_at) \
             VALUES ('{category_id}'::uuid, '{store}'::uuid, 'Shirts', 'Shirts', 'shirts-{tag}', now(), now())"
        ),
        format!(
            "INSERT INTO category_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{category_id}'::uuid, '{category_id}'::uuid, 0, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO product_categories (id, store_id, product_id, category_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{product_id}'::uuid, '{category_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO media_items (id, store_id, product_id, file_id, alt, created_at, updated_at) \
             VALUES ('{media_id}'::uuid, '{store}'::uuid, '{product_id}'::uuid, '{file_id}'::uuid, 'front', now(), now())"
        ),
        format!(
            "INSERT INTO variant_media_items (id, store_id, variant_id, media_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, '{media_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO slug_histories (id, store_id, resource_type, resource_id, slug, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, 'product', '{product_id}'::uuid, 'old-{tag}', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO product_publications (id, store_id, product_id, channel_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{product_id}'::uuid, '{channel_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO category_publications (id, store_id, category_id, channel_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{category_id}'::uuid, '{channel_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO search_documents (id, store_id, product_id, locale, title, body, version, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{product_id}'::uuid, 'en', 'Tee', 'cotton', 1, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO prices (id, store_id, variant_id, currency, amount, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'USD', 10.0000, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO tax_categories (id, store_id, name, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, 'Default', now(), now())"
        ),
        format!(
            "INSERT INTO tax_rates (id, store_id, tax_category_id, name, rate, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'Sales', 0.1, now(), now())"
        ),
        format!(
            "INSERT INTO tax_lines (id, store_id, cart_id, target_type, line_item_id, currency, amount, rate, label, provider, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, 'line_item', '{variant_id}'::uuid, 'USD', 1, 0.1, 'Sales', 'ecom.tax:internal', now(), now())"
        ),
        format!(
            "INSERT INTO discounts (id, store_id, cart_id, line_item_id, kind, scope, label, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{variant_id}'::uuid, 'manual', 'line_item', 'Off', 'USD', -1, now(), now())"
        ),
        format!(
            "INSERT INTO fees (id, store_id, cart_id, label, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, 'Fee', 'USD', 1, now(), now())"
        ),
        format!(
            "INSERT INTO order_surcharges (id, store_id, label, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, 'Fee', 'USD', 1, now(), now())"
        ),
        format!(
            "INSERT INTO promotions (id, store_id, name, kind, starts_at, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, 'Sale', 'automatic', now(), now(), now())"
        ),
        format!(
            "INSERT INTO promotion_rules (id, store_id, promotion_id, kind, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'product', now(), now())"
        ),
        format!(
            "INSERT INTO promotion_rule_products (id, store_id, promotion_rule_id, product_id, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, '{product_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO promotion_actions (id, store_id, promotion_id, kind, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'order_discount', now(), now())"
        ),
        format!(
            "INSERT INTO calculators (id, store_id, promotion_action_id, scope, kind, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'promotion', 'flat_rate', now(), now())"
        ),
        format!(
            "INSERT INTO purchase_promotions (id, store_id, cart_id, promotion_id, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{variant_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO promotion_redemptions (id, store_id, promotion_id, order_id, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, '{order_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO stock_locations (id, store_id, name, is_default, created_at, updated_at) \
             VALUES ('{location_id}'::uuid, '{store}'::uuid, 'Default {tag}', true, now(), now())"
        ),
        format!(
            "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, created_at, updated_at) \
             VALUES ('{level_id}'::uuid, '{store}'::uuid, '{location_id}'::uuid, '{variant_id}'::uuid, 3, now(), now())"
        ),
        format!(
            "INSERT INTO stock_movements (id, store_id, stock_level_id, kind, quantity, reason, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{level_id}'::uuid, 'adjusted', 3, 'count', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO stock_transfers (id, store_id, number, source_location_id, destination_location_id, created_at, updated_at) \
             VALUES ('{location_id}'::uuid, '{store}'::uuid, 'T1', '{location_id}'::uuid, '{}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO stock_transfer_items (id, store_id, stock_transfer_id, variant_id, quantity_shipped, created_at, updated_at) \
             VALUES ('{level_id}'::uuid, '{store}'::uuid, '{location_id}'::uuid, '{variant_id}'::uuid, 1, now(), now())"
        ),
        format!(
            "INSERT INTO stock_receipts (id, store_id, number, stock_transfer_id, received_at, created_at, updated_at) \
             VALUES ('{level_id}'::uuid, '{store}'::uuid, 'SR1', '{location_id}'::uuid, now(), now(), now())"
        ),
        format!(
            "INSERT INTO stock_receipt_items (id, store_id, stock_receipt_id, stock_transfer_item_id, quantity_accepted, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{level_id}'::uuid, '{level_id}'::uuid, 1, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO customers (id, store_id, email, created_at, updated_at) \
             VALUES ('{customer_id}'::uuid, '{store}'::uuid, '{tag}@example.test', now(), now())"
        ),
        format!(
            "INSERT INTO addresses (id, store_id, owner_type, customer_id, city, country_code, created_at, updated_at) \
             VALUES ('{address_id}'::uuid, '{store}'::uuid, 'customer', '{customer_id}'::uuid, 'Austin', 'US', now(), now())"
        ),
        format!(
            "INSERT INTO delivery_methods (id, store_id, name, is_default, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, 'Standard', true, now(), now())"
        ),
        format!(
            "INSERT INTO delivery_profiles (id, store_id, name, is_default, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, 'Shipping', true, now(), now())"
        ),
        format!(
            "INSERT INTO delivery_zones (id, store_id, delivery_profile_id, name, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, 'Zone {tag}', now(), now())"
        ),
        format!(
            "INSERT INTO delivery_zone_members (id, store_id, delivery_zone_id, country_code, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, 'US', now(), now())"
        ),
        format!(
            "INSERT INTO delivery_rates (id, store_id, cart_id, fulfillment_id, delivery_method_id, name, currency, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{method_id}'::uuid, '{method_id}'::uuid, 'Standard', 'USD', now(), now())"
        ),
        format!(
            "INSERT INTO fulfillments (id, store_id, order_id, sequence, number, stock_location_id, currency, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 1, 'R{tag}-F1', '{order_id}'::uuid, 'USD', now(), now())"
        ),
        format!(
            "INSERT INTO fulfillment_items (id, store_id, fulfillment_id, line_item_id, variant_id, order_id, quantity, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{line_id}'::uuid, '{variant_id}'::uuid, '{order_id}'::uuid, 1, now(), now())"
        ),
        format!(
            "INSERT INTO deliveries (id, store_id, fulfillment_id, tracking_number, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'TRACK{tag}', now(), now())"
        ),
        format!(
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
             VALUES ('{cart_id}'::uuid, '{store}'::uuid, '{channel_id}'::uuid, '{market_id}'::uuid, decode('{tag}{tag}99', 'hex'), now(), now())"
        ),
        format!(
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, cart_id, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{channel_id}'::uuid, '{market_id}'::uuid, decode('{tag}{tag}88', 'hex'), 'USD', 'R{tag}', '{cart_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO line_items (id, store_id, cart_id, variant_id, product_id, quantity, currency, price, name, match_key, created_at, updated_at) \
             VALUES ('{line_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{variant_id}'::uuid, '{product_id}'::uuid, 1, 'USD', 10.0000, 'Tee', decode('cc', 'hex'), now(), now())"
        ),
        format!(
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, cart_id, quantity, expires_at, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{level_id}'::uuid, '{line_id}'::uuid, '{cart_id}'::uuid, 1, now() + interval '1 hour', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) \
             VALUES ('{payment_method_id}'::uuid, '{store}'::uuid, 'Offline', 'payment:offline', now(), now())"
        ),
        format!(
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, amount, currency, created_at, updated_at) \
             VALUES ('{payment_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{payment_method_id}'::uuid, 10.0000, 'USD', now(), now())"
        ),
        format!(
            "INSERT INTO payment_captures (id, store_id, payment_id, amount, currency, status, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 10.0000, 'USD', 'completed', now(), now())"
        ),
        format!(
            "INSERT INTO refunds (id, store_id, payment_id, order_id, amount, currency, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, 5.0000, 'USD', now(), now())"
        ),
        format!(
            "INSERT INTO payment_sessions (id, store_id, cart_id, payment_method_id, amount, currency, capture_immediately, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{payment_method_id}'::uuid, 10.0000, 'USD', true, now(), now())"
        ),
        format!(
            "INSERT INTO allowed_origins (id, store_id, origin, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, 'https://shop.example', now(), now())"
        ),
        format!(
            "INSERT INTO store_plugins (id, store_id, plugin_id, config_version, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '1.0.0', now(), now())"
        ),
        format!(
            "INSERT INTO plugin_circuit_breakers (id, store_id, store_plugin_id, status, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'closed', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, key, ciphertext, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'secret_key', decode('aa', 'hex'), now(), now())"
        ),
        format!(
            "INSERT INTO plugin_webhook_endpoints (id, store_id, store_plugin_id, webhook, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'payments', now(), now())"
        ),
        format!(
            "INSERT INTO plugin_inbound_webhooks (id, store_id, store_plugin_id, webhook, external_event_id, outcome, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'payments',  'evt_1', '{{}}', now(), now())"
        ),
        format!(
            "INSERT INTO email_deliveries (id, store_id, key, dedupe_key, locale, provider, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, 'order.confirm', 'd1', 'en', 'ecom.email:smtp', now(), now())"
        ),
        format!(
            "INSERT INTO webhook_endpoints (id, store_id, url, secret, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, 'https://example.com/hook', decode('aa', 'hex'), now(), now())"
        ),
        format!(
            "INSERT INTO webhook_deliveries (id, store_id, webhook_endpoint_id, event_name, payload, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, 'order.placed', '{{}}', now(), now())"
        ),
        format!(
            "INSERT INTO customer_credentials (id, store_id, customer_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{customer_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO customer_sessions (id, store_id, customer_id, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{customer_id}'::uuid, 1, 'cookie', now(), now() + interval '1 day', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO customer_refresh_tokens (id, store_id, session_id, token_digest, expires_at, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{}'::uuid, decode('00', 'hex'), now() + interval '1 day', now(), now())",
            Uuid::now_v7(),
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO customer_password_reset_tokens (id, store_id, customer_id, request_id, token_digest, expires_at, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{customer_id}'::uuid, '{}'::uuid, decode('00', 'hex'), now() + interval '15 minutes', now(), now())",
            Uuid::now_v7(),
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO gift_cards (id, store_id, code, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, 'gift', 'USD', 10, now(), now())"
        ),
        format!(
            "INSERT INTO store_credits (id, store_id, customer_id, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{customer_id}'::uuid, 'USD', 10, now(), now())"
        ),
        format!(
            "INSERT INTO gift_card_holds (id, store_id, cart_id, gift_card_id, store_credit_id, currency, amount, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{cart_id}'::uuid, '{variant_id}'::uuid, '{variant_id}'::uuid, 'USD', 5, now(), now())"
        ),
        format!(
            "INSERT INTO store_credit_events (id, store_id, store_credit_id, action, currency, amount, authorization_code, created_at, updated_at) VALUES ('{variant_id}'::uuid, '{store}'::uuid, '{variant_id}'::uuid, 'allocation', 'USD', 10, 'a', now(), now())"
        ),
        format!(
            "INSERT INTO digital_assets (id, store_id, variant_id, file_id, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO digital_links (id, store_id, digital_asset_id, order_id, line_item_id, token_nonce, issued_at, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, 'nonce', now(), now(), now())"
        ),
        format!(
            "INSERT INTO delivery_method_stock_locations (id, store_id, delivery_method_id, stock_location_id, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, '{method_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO imports (id, store_id, number, kind, file_id, headers, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, 'I1', 'products', '{file_id}'::uuid, '[]', now(), now())"
        ),
        format!(
            "INSERT INTO import_rows (id, store_id, import_id, row_number, data, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, '{file_id}'::uuid, 1, '{{}}', now(), now())"
        ),
        format!(
            "INSERT INTO exports (id, store_id, number, kind, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, 'E1', 'products', now(), now())"
        ),
        format!(
            "INSERT INTO number_sequences (id, store_id, key, value, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, 'order', 1001, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO return_reasons (id, store_id, name, created_at, updated_at) \
             VALUES ('{variant_id}'::uuid, '{store}'::uuid, 'Damaged', now(), now())"
        ),
        format!(
            "INSERT INTO returns (id, store_id, number, order_id, stock_location_id, currency, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, 'RET{tag}', '{order_id}'::uuid, '{order_id}'::uuid, 'USD', now(), now())"
        ),
        format!(
            "INSERT INTO return_line_items (id, store_id, return_id, fulfillment_item_id, line_item_id, variant_id, quantity, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, '{order_id}'::uuid, '{variant_id}'::uuid, 1, now(), now())"
        ),
        format!(
            "INSERT INTO custom_field_definitions (id, store_id, resource_type, namespace, key, label, field_type, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, 'product', 'custom', 'note_{tag}', 'Note', 'short_text', now(), now())"
        ),
        format!(
            "INSERT INTO custom_field_choices (id, store_id, definition_id, value, label, position, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, '{file_id}'::uuid, 'a', 'A', 0, now(), now())"
        ),
        format!(
            "INSERT INTO custom_fields (id, store_id, definition_id, resource_type, resource_id, value, created_at, updated_at) \
             VALUES ('{product_id}'::uuid, '{store}'::uuid, '{file_id}'::uuid, 'product', '{product_id}'::uuid, '\"soft\"'::jsonb, now(), now())"
        ),
        format!(
            "INSERT INTO customer_groups (id, store_id, name, created_at, updated_at) \
             VALUES ('{customer_id}'::uuid, '{store}'::uuid, 'Wholesale {tag}', now(), now())"
        ),
        format!(
            "INSERT INTO customer_group_members (id, store_id, customer_group_id, customer_id, created_at, updated_at) \
             VALUES ('{address_id}'::uuid, '{store}'::uuid, '{customer_id}'::uuid, '{customer_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO channel_customer_groups (id, store_id, channel_id, customer_group_id, created_at, updated_at) \
             VALUES ('{cart_id}'::uuid, '{store}'::uuid, '{channel_id}'::uuid, '{customer_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, created_at, updated_at) \
             VALUES ('{location_id}'::uuid, '{store}'::uuid, NULL, '{location_id}'::uuid, 1, 'Acme {tag}', 'company', false, now(), now())"
        ),
        format!(
            "INSERT INTO company_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
             VALUES ('{location_id}'::uuid, '{store}'::uuid, '{location_id}'::uuid, '{location_id}'::uuid, 0, now(), now())"
        ),
        format!(
            "INSERT INTO tax_exemption_reasons (id, store_id, name, code, active, metadata, created_at, updated_at) \
             VALUES ('{file_id}'::uuid, '{store}'::uuid, 'Resale {tag}', 'RESALE{tag}', true, '{{}}'::jsonb, now(), now())"
        ),
        format!(
            "INSERT INTO tax_identifiers (id, store_id, owner_type, company_id, kind, value, created_at, updated_at) \
             VALUES ('{address_id}'::uuid, '{store}'::uuid, 'company', '{location_id}'::uuid, 'eu_vat', 'DE123', now(), now())"
        ),
        format!(
            "INSERT INTO tax_exemption_certificates (id, store_id, company_id, tax_exemption_reason_id, certificate_number, status, metadata, created_at, updated_at) \
             VALUES ('{cart_id}'::uuid, '{store}'::uuid, '{location_id}'::uuid, '{file_id}'::uuid, 'CERT-{tag}', 'pending', '{{}}'::jsonb, now(), now())"
        ),
        format!(
            "INSERT INTO roles (id, store_id, audience, company_id, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES ('{order_id}'::uuid, '{store}'::uuid, 'company', '{location_id}'::uuid, 'buyer', '[]'::jsonb, false, false, now(), now())"
        ),
        format!(
            "INSERT INTO invitations (id, store_id, audience, company_id, role_id, email, token_digest, status, expires_at, inviter_type, send_count, created_at, updated_at) \
             VALUES ('{line_id}'::uuid, '{store}'::uuid, 'company', '{location_id}'::uuid, '{order_id}'::uuid, 'invite-{tag}@example.com', '\\x00', 'pending', now() + interval '30 days', 'system', 1, now(), now())"
        ),
        format!(
            "INSERT INTO catalogs (id, store_id, name, created_at, updated_at) \
             VALUES ('{method_id}'::uuid, '{store}'::uuid, 'Trade {tag}', now(), now())"
        ),
        format!(
            "INSERT INTO catalog_products (id, store_id, catalog_id, product_id, created_at, updated_at) \
             VALUES ('{media_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, '{product_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, company_id, created_at, updated_at) \
             VALUES ('{level_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, 'customer_group', '{customer_id}'::uuid, NULL, now(), now())"
        ),
        format!(
            "INSERT INTO catalog_quantity_rules (id, store_id, catalog_id, variant_id, minimum_order_quantity, created_at, updated_at) \
             VALUES ('{option_value_id}'::uuid, '{store}'::uuid, '{method_id}'::uuid, '{variant_id}'::uuid, 2, now(), now())"
        ),
        format!(
            "INSERT INTO price_lists (id, store_id, name, catalog_id, created_at, updated_at) \
             VALUES ('{category_id}'::uuid, '{store}'::uuid, 'List {tag}', '{method_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES ('{seller_id}'::uuid, '{store}'::uuid, 'Seller {tag}', 'seller-{tag}', now(), now())"
        ),
        format!(
            "INSERT INTO seller_translations (id, store_id, seller_id, locale, name, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{seller_id}'::uuid, 'fr', 'Vendeur {tag}', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO seller_requirements (id, store_id, kind, created_at, updated_at) \
             VALUES ('{seller_requirement_id}'::uuid, '{store}'::uuid, 'required_custom_fields', now(), now())"
        ),
        format!(
            "INSERT INTO custom_field_definitions (id, store_id, resource_type, namespace, key, label, field_type, created_at, updated_at) \
             VALUES ('{seller_custom_field_id}'::uuid, '{store}'::uuid, 'seller', 'custom', 'vat_{tag}', 'VAT', 'short_text', now(), now())"
        ),
        format!(
            "INSERT INTO seller_requirement_custom_fields (id, store_id, seller_requirement_id, custom_field_definition_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{seller_requirement_id}'::uuid, '{seller_custom_field_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO seller_requirement_submissions (id, store_id, seller_id, seller_requirement_id, created_at, updated_at) \
             VALUES ('{seller_requirement_submission_id}'::uuid, '{store}'::uuid, '{seller_id}'::uuid, '{seller_requirement_id}'::uuid, now(), now())"
        ),
        format!(
            "INSERT INTO commission_rates (id, store_id, name, kind, created_at, updated_at) \
             VALUES ('{commission_rate_id}'::uuid, '{store}'::uuid, 'Default {tag}', 'percentage', now(), now())"
        ),
        format!(
            "INSERT INTO commission_rate_values (id, store_id, commission_rate_id, currency, min_amount, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{commission_rate_id}'::uuid, 'USD', 0, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO commission_rules (id, store_id, commission_rate_id, kind, created_at, updated_at) \
             VALUES ('{commission_rule_id}'::uuid, '{store}'::uuid, '{commission_rate_id}'::uuid, 'product', now(), now())"
        ),
        format!(
            "INSERT INTO commission_rule_products (id, store_id, commission_rule_id, product_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{commission_rule_id}'::uuid, '{product_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO order_groups (id, store_id, number, currency, token_nonce, token_hash, created_at, updated_at) \
             VALUES ('{order_group_id}'::uuid, '{store}'::uuid, 'G{tag}', 'USD', decode('aa', 'hex'), decode('{tag}{tag}77', 'hex'), now(), now())"
        ),
        format!(
            "INSERT INTO payment_splits (id, store_id, payment_id, order_id, currency, authorized_amount, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{payment_id}'::uuid, '{order_id}'::uuid, 'USD', 10.0000, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO product_submissions (id, store_id, product_id, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{product_id}'::uuid, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO package_types (id, store_id, name, kind, length, width, height, weight, is_default, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, 'Box {tag}', 'box', 10, 10, 10, 1, false, now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO commission_lines (id, store_id, order_id, seller_id, target_type, line_item_id, kind, rate, basis, amount, total, currency, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{order_id}'::uuid, '{seller_id}'::uuid, 'line_item', '{line_id}'::uuid, 'percentage', 0, 10.0000, 1.0000, 1.0000, 'USD', now(), now())",
            Uuid::now_v7()
        ),
        format!(
            "INSERT INTO seller_payouts (id, store_id, seller_id, amount, currency, period_start, period_end, provider, transfers_count, created_at, updated_at) \
             VALUES ('{seller_payout_id}'::uuid, '{store}'::uuid, '{seller_id}'::uuid, 5.0000, 'USD', now(), now(), 'ecom.payouts:system', 1, now(), now())"
        ),
        format!(
            "INSERT INTO seller_transfers (id, store_id, seller_id, order_id, kind, amount, currency, settled_amount, settled_currency, provider, created_at, updated_at) \
             VALUES ('{}'::uuid, '{store}'::uuid, '{seller_id}'::uuid, '{order_id}'::uuid, 'earning', 5.0000, 'USD', 5.0000, 'USD', 'ecom.payouts:system', now(), now())",
            Uuid::now_v7()
        ),
    ];

    for sql in inserts {
        txn.execute_raw(Statement::from_string(DatabaseBackend::Postgres, sql.clone()))
            .await
            .unwrap_or_else(|err| panic!("seed commerce row failed: {err}\n{sql}"));
    }
}

#[tokio::test]
async fn cross_store_raw_sql_returns_zero() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");

    let version: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW server_version",
        ))
        .await
        .expect("server version")
        .expect("version row")
        .try_get("", "server_version")
        .expect("server_version");
    assert!(
        version.starts_with("18"),
        "isolation requires PostgreSQL 18, got {version}"
    );

    let current_user: String = db
        .db()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT current_user AS current_user",
        ))
        .await
        .expect("current user")
        .expect("user row")
        .try_get("", "current_user")
        .expect("current_user");
    assert_eq!(current_user, "ecom_app");

    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    for table in TENANT_TABLES {
        let missing = count_sql(
            db.db().conn(),
            &format!("SELECT count(*)::bigint AS n FROM {table}"),
            None,
        )
        .await;
        assert_eq!(
            missing, 0,
            "missing app.store_id must return no {table} rows"
        );
    }

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");

    for table in TENANT_TABLES {
        let own = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_a),
        )
        .await;
        assert!(own >= 1, "store A must see its own {table} rows");

        let foreign = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_b),
        )
        .await;
        assert_eq!(
            foreign, 0,
            "store A raw SQL must not read store B {table} rows"
        );

        let visible = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table}"),
            None,
        )
        .await;
        assert_eq!(visible, own, "store A must see only its own {table} rows");
    }

    txn.commit().await.expect("commit isolation");
}

#[tokio::test]
async fn force_rls_on_products_and_payments() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    for table in ["products", "payments", "payment_captures", "refunds", "payment_sessions", "allowed_origins", "store_plugins", "store_plugin_secrets", "plugin_webhook_endpoints", "plugin_inbound_webhooks", "plugin_circuit_breakers", "email_deliveries", "webhook_endpoints", "webhook_deliveries", "customers", "addresses", "customer_refresh_tokens", "customer_password_reset_tokens", "gift_cards", "gift_card_holds", "store_credits", "store_credit_events", "digital_assets", "digital_links", "delivery_method_stock_locations", "return_reasons", "returns", "return_line_items", "imports", "import_rows", "exports", "customer_groups", "customer_group_members", "channel_customer_groups", "companies", "company_paths", "invitations", "tax_identifiers", "tax_exemption_reasons", "tax_exemption_certificates", "catalogs", "catalog_products", "catalog_assignments", "catalog_quantity_rules", "price_lists"] {
        let row = db
            .db()
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT c.relrowsecurity, c.relforcerowsecurity \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = $1",
                [table.into()],
            ))
            .await
            .expect("catalog query")
            .unwrap_or_else(|| panic!("{table} table exists"));
        let enabled: bool = row.try_get("", "relrowsecurity").expect("relrowsecurity");
        let forced: bool = row
            .try_get("", "relforcerowsecurity")
            .expect("relforcerowsecurity");
        assert!(enabled, "{table} must ENABLE ROW LEVEL SECURITY");
        assert!(forced, "{table} must FORCE ROW LEVEL SECURITY");
    }
}

#[tokio::test]
async fn carts_and_line_items_stay_in_store() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");

    for table in ["carts", "line_items"] {
        let foreign = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_b),
        )
        .await;
        assert_eq!(foreign, 0, "store A must not read store B {table}");
        let own = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_a),
        )
        .await;
        assert!(own >= 1, "store A must see its own {table}");
    }
    txn.commit().await.expect("commit isolation");
}

#[tokio::test]
async fn orders_and_payments_stay_in_store() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");

    for table in ["orders", "payments", "payment_captures", "refunds", "payment_sessions", "allowed_origins", "store_plugins", "store_plugin_secrets", "plugin_webhook_endpoints", "plugin_inbound_webhooks", "plugin_circuit_breakers", "email_deliveries", "webhook_endpoints", "webhook_deliveries", "customers", "addresses", "customer_refresh_tokens", "customer_password_reset_tokens", "gift_cards", "gift_card_holds", "store_credits", "store_credit_events", "digital_assets", "digital_links", "delivery_method_stock_locations", "return_reasons", "returns", "return_line_items", "imports", "import_rows", "exports", "customer_groups", "customer_group_members", "channel_customer_groups", "companies", "company_paths", "invitations", "tax_identifiers", "tax_exemption_reasons", "tax_exemption_certificates", "catalogs", "catalog_products", "catalog_assignments", "catalog_quantity_rules", "price_lists"] {
        let foreign = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_b),
        )
        .await;
        assert_eq!(foreign, 0, "store A must not read store B {table}");
        let own = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_a),
        )
        .await;
        assert!(own >= 1, "store A must see its own {table}");
    }
    txn.commit().await.expect("commit isolation");
}

#[tokio::test]
async fn search_documents_and_categories_stay_in_store() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");

    for table in ["search_documents", "categories"] {
        let foreign = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_b),
        )
        .await;
        assert_eq!(foreign, 0, "store A must not read store B {table}");
        let own = count_sql(
            &txn,
            &format!("SELECT count(*)::bigint AS n FROM {table} WHERE store_id = $1::uuid"),
            Some(seeded.store_a),
        )
        .await;
        assert!(own >= 1, "store A must see its own {table}");
    }
    txn.commit().await.expect("commit isolation");
}

#[tokio::test]
async fn stock_movements_isolated() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");
    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    seed_store_rows(&db, seeded.store_a, "a").await;
    seed_store_rows(&db, seeded.store_b, "b").await;

    let a = db.db().begin_tenant(seeded.store_a, "test", false).await.unwrap();
    a.conn()
        .execute_unprepared("UPDATE stock_locations SET city = 'Austin', pickup_enabled = true")
        .await
        .unwrap();
    a.commit().await.unwrap();

    let b = db.db().begin_tenant(seeded.store_b, "test", false).await.unwrap();
    let foreign = count_sql(
        b.conn(),
        "SELECT count(*)::bigint AS n FROM stock_movements WHERE store_id = $1::uuid",
        Some(seeded.store_a),
    )
    .await;
    assert_eq!(foreign, 0, "store B must not read store A movements");
    let own = count_sql(b.conn(), "SELECT count(*)::bigint AS n FROM stock_movements", None).await;
    assert_eq!(own, 1);
    let cities = count_sql(
        b.conn(),
        "SELECT count(*)::bigint AS n FROM stock_locations WHERE city IS NOT NULL OR pickup_enabled",
        None,
    )
    .await;
    assert_eq!(cities, 0, "store B must not read store A location fields");
    let forged = b
        .conn()
        .execute_unprepared(&format!(
            "INSERT INTO stock_movements (id, store_id, stock_level_id, kind, quantity, reason, created_at, updated_at) \
             VALUES ('{}'::uuid, '{}'::uuid, '{}'::uuid, 'adjusted', 1, 'count', now(), now())",
            Uuid::now_v7(),
            seeded.store_a,
            Uuid::now_v7()
        ))
        .await;
    assert!(forged.is_err(), "store B must not write store A movements");
    b.rollback().await.unwrap();
}

#[tokio::test]
async fn plugin_tables_and_custom_fields_force_rls() {
    require_postgres_isolation();
    let db = TestDb::new().await;
    ecom_db::assert_app_role(db.db())
        .await
        .expect("isolation connects as ecom_app");
    let owner = ecom_db::connect(db.owner_url())
        .await
        .expect("owner connect");
    let sql = ecom_db::schema::declarative::render(
        Dialect::Postgres,
        "p_acme_reviews",
        &[ecom_db::schema::declarative::Operation::CreateTable {
            table: "reviews".into(),
            columns: vec![ecom_db::schema::declarative::ColumnDef {
                name: "body".into(),
                ty: "text".into(),
                nullable: false,
                max_length: None,
                values: vec![],
                default: None,
                check_min: None,
                check_max: None,
                resource: None,
            }],
            indexes: vec![],
            soft_delete: false,
        }],
    )
    .expect("render plugin table");
    for stmt in sql {
        owner
            .conn()
            .execute_unprepared(&stmt)
            .await
            .unwrap_or_else(|err| panic!("{stmt}: {err}"));
    }
    let physical = "plg_p_acme_reviews__reviews";
    for table in [
        physical,
        "custom_field_definitions",
        "custom_field_choices",
        "custom_fields",
    ] {
        let row = db
            .db()
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT c.relrowsecurity, c.relforcerowsecurity \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = $1",
                [table.into()],
            ))
            .await
            .expect("catalog query")
            .unwrap_or_else(|| panic!("{table} table exists"));
        let enabled: bool = row.try_get("", "relrowsecurity").expect("relrowsecurity");
        let forced: bool = row
            .try_get("", "relforcerowsecurity")
            .expect("relforcerowsecurity");
        assert!(enabled, "{table} must ENABLE ROW LEVEL SECURITY");
        assert!(forced, "{table} must FORCE ROW LEVEL SECURITY");
    }

    let seeded = seed_two_stores(db.db()).await.expect("seed two stores");
    let txn = owner.conn().begin().await.expect("owner seed");
    for (store, tag) in [(seeded.store_a, "a"), (seeded.store_b, "b")] {
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT set_config('app.store_id', $1, true)",
            [store.to_string().into()],
        ))
        .await
        .expect("set store for plugin seed");
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            &format!(
                "INSERT INTO {physical} (id, store_id, body, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3, now(), now())"
            ),
            [
                Uuid::now_v7().to_string().into(),
                store.to_string().into(),
                format!("review-{tag}").into(),
            ],
        ))
        .await
        .expect("seed plugin row");
    }
    txn.commit().await.expect("commit plugin seed");

    let missing = count_sql(
        db.db().conn(),
        &format!("SELECT count(*)::bigint AS n FROM {physical}"),
        None,
    )
    .await;
    assert_eq!(missing, 0, "missing app.store_id must return no plugin rows");

    let txn = db.db().conn().begin().await.expect("begin isolation");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT set_config('app.store_id', $1, true)",
        [seeded.store_a.to_string().into()],
    ))
    .await
    .expect("set store A");
    let own = count_sql(
        &txn,
        &format!("SELECT count(*)::bigint AS n FROM {physical} WHERE store_id = $1::uuid"),
        Some(seeded.store_a),
    )
    .await;
    assert_eq!(own, 1);
    let foreign = count_sql(
        &txn,
        &format!("SELECT count(*)::bigint AS n FROM {physical} WHERE store_id = $1::uuid"),
        Some(seeded.store_b),
    )
    .await;
    assert_eq!(foreign, 0, "store A must not read store B plugin rows");
    txn.commit().await.expect("commit isolation");
}
