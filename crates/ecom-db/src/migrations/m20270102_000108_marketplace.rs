use crate::dialect::{Dialect, money_amount_column, money_currency_column, rate_column};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLES: &[&str] = &[
    "product_submissions",
    "payment_splits",
    "seller_transfers",
    "seller_payouts",
    "commission_lines",
    "commission_rule_products",
    "commission_rules",
    "commission_rate_values",
    "commission_rates",
    "seller_requirement_submissions",
    "seller_requirement_custom_fields",
    "seller_requirements",
    "seller_translations",
    "order_groups",
    "sellers",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        create_sellers(manager).await?;
        create_order_groups(manager).await?;
        create_seller_translations(manager).await?;
        create_seller_requirements(manager).await?;
        create_commissions(manager).await?;
        create_payouts(manager).await?;
        create_payment_splits(manager).await?;
        create_product_submissions(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in TABLES {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}

struct Types {
    uuid: &'static str,
    ts: &'static str,
    bytes: &'static str,
    json: &'static str,
    flag: &'static str,
    yes: &'static str,
    no: &'static str,
    money: &'static str,
    currency: String,
    rate: &'static str,
    rate20: &'static str,
}

fn types(d: Dialect) -> Types {
    match d {
        Dialect::Postgres => Types {
            uuid: "uuid",
            ts: "timestamptz",
            bytes: "bytea",
            json: "jsonb",
            flag: bool_ty(d),
            yes: "TRUE",
            no: "FALSE",
            money: money_amount_column(d),
            currency: money_currency_column(d).to_string(),
            rate: rate_column(d),
            rate20: "numeric(20,5)",
        },
        Dialect::Sqlite => Types {
            uuid: "BLOB",
            ts: "TEXT",
            bytes: "BLOB",
            json: "TEXT",
            flag: bool_ty(d),
            yes: "1",
            no: "0",
            money: money_amount_column(d),
            currency: "TEXT CHECK (length(currency) = 3)".to_string(),
            rate: rate_column(d),
            rate20: "INTEGER",
        },
    }
}

async fn create_sellers(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "sellers",
        TenantOpts {
            deleted_at: true,
            metadata: true,
        },
        &format!(
            "name TEXT NOT NULL, \
             slug TEXT NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (\
               'pending', 'invited', 'onboarding', 'ready_for_review', 'approved', 'rejected', 'suspended'\
             )), \
             status_note TEXT, \
             legal_name TEXT, \
             registration_number TEXT, \
             contact_email TEXT, \
             billing_email TEXT, \
             about TEXT, \
             billing_address_id {uuid}, \
             logo_file_id {uuid}, \
             square_logo_file_id {uuid}, \
             cover_photo_file_id {uuid}, \
             terms_accepted_at {ts}, \
             holiday_mode_until {ts}, \
             holiday_ended_announced {flag} NOT NULL DEFAULT {yes}, \
             tax_remittance TEXT NOT NULL DEFAULT 'seller' CHECK (tax_remittance IN ('seller', 'platform')), \
             payouts_schedule_interval TEXT CHECK (\
               payouts_schedule_interval IS NULL OR payouts_schedule_interval IN (\
                 'daily', 'weekly', 'biweekly', 'monthly', 'manual'\
               )\
             ), \
             minimum_payout_amount {money} CHECK (minimum_payout_amount IS NULL OR minimum_payout_amount >= 0), \
             minimum_payout_amount_currency {currency_ty}, \
             payout_provider TEXT, \
             payout_account_state TEXT NOT NULL DEFAULT 'not_started' CHECK (payout_account_state IN (\
               'not_started', 'action_required', 'pending', 'rejected', 'complete'\
             )), \
             payout_account_message TEXT, \
             payouts_enabled_at {ts}, \
             approved_at {ts}, \
             lock_version INTEGER NOT NULL DEFAULT 0, \
             stage TEXT, \
             FOREIGN KEY (store_id, billing_address_id) REFERENCES addresses(store_id, id), \
             FOREIGN KEY (store_id, logo_file_id) REFERENCES files(store_id, id), \
             FOREIGN KEY (store_id, square_logo_file_id) REFERENCES files(store_id, id), \
             FOREIGN KEY (store_id, cover_photo_file_id) REFERENCES files(store_id, id), \
             CHECK ((minimum_payout_amount IS NULL) = (minimum_payout_amount_currency IS NULL)), \
             CHECK ((payout_account_state = 'complete') = (payouts_enabled_at IS NOT NULL))",
            uuid = t.uuid,
            ts = t.ts,
            flag = t.flag,
            yes = t.yes,
            money = t.money,
            currency_ty = currency_ty(dialect_of(manager)),
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "sellers",
        "sellers_store_slug_live",
        "store_id, slug",
        Some("deleted_at IS NULL"),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX sellers_store_status_live_idx ON sellers (store_id, status, id DESC) WHERE deleted_at IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX sellers_store_name_live_idx ON sellers (store_id, lower(name)) WHERE deleted_at IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX sellers_store_email_live_idx ON sellers (store_id, contact_email) WHERE deleted_at IS NULL",
    )
    .await?;
    let holiday_pred = match dialect_of(manager) {
        Dialect::Postgres => "NOT holiday_ended_announced",
        Dialect::Sqlite => "holiday_ended_announced = 0",
    };
    exec(
        manager,
        &format!(
            "CREATE INDEX sellers_store_holiday_idx ON sellers (store_id, holiday_mode_until) WHERE {holiday_pred}"
        ),
    )
    .await?;
    tenant_fk(manager, "sellers", "billing_address_id", "addresses").await?;
    tenant_fk(manager, "sellers", "logo_file_id", "files").await?;
    tenant_fk(manager, "sellers", "square_logo_file_id", "files").await?;
    tenant_fk(manager, "sellers", "cover_photo_file_id", "files").await
}

fn currency_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "char(3)",
        Dialect::Sqlite => {
            "TEXT CHECK (minimum_payout_amount_currency IS NULL OR length(minimum_payout_amount_currency) = 3)"
        }
    }
}

async fn create_order_groups(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "order_groups",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "number TEXT NOT NULL, \
             cart_id {uuid}, \
             customer_id {uuid}, \
             email TEXT, \
             currency {currency} NOT NULL, \
             ship_address_id {uuid}, \
             bill_address_id {uuid}, \
             token_nonce {bytes} NOT NULL, \
             token_hash {bytes} NOT NULL, \
             guest_access {flag} NOT NULL DEFAULT {no}, \
             completed_at {ts}, \
             confirmation_delivered {flag} NOT NULL DEFAULT {no}, \
             store_owner_notification_delivered {flag} NOT NULL DEFAULT {no}, \
             FOREIGN KEY (store_id, cart_id) REFERENCES carts(store_id, id), \
             FOREIGN KEY (store_id, customer_id) REFERENCES customers(store_id, id), \
             FOREIGN KEY (store_id, ship_address_id) REFERENCES addresses(store_id, id), \
             FOREIGN KEY (store_id, bill_address_id) REFERENCES addresses(store_id, id)",
            uuid = t.uuid,
            currency = t.currency,
            bytes = t.bytes,
            flag = t.flag,
            no = t.no,
            ts = t.ts,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "order_groups",
        "order_groups_store_number",
        "store_id, number",
        None,
    )
    .await?;
    tenant_unique(
        manager,
        "order_groups",
        "order_groups_store_cart",
        "store_id, cart_id",
        Some("cart_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(manager, "order_groups", "customer_id", "customers").await?;
    exec(
        manager,
        "CREATE INDEX order_groups_store_created_idx ON order_groups (store_id, created_at DESC)",
    )
    .await
}

async fn create_seller_translations(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let uuid = types(dialect_of(manager)).uuid;
    tenant_table(
        manager,
        "seller_translations",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "seller_id {uuid} NOT NULL, \
             locale TEXT NOT NULL, \
             name TEXT, \
             about TEXT, \
             FOREIGN KEY (store_id, seller_id) REFERENCES sellers(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_translations",
        "seller_translations_store_seller_locale",
        "store_id, seller_id, locale",
        None,
    )
    .await?;
    tenant_fk(manager, "seller_translations", "seller_id", "sellers").await
}

async fn create_seller_requirements(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "seller_requirements",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "kind TEXT NOT NULL CHECK (\
               kind IN (\
                 'accept_terms', 'complete_profile', 'billing_address', 'returns_address', \
                 'delivery_method', 'package_type', 'minimum_products', 'payout_account', \
                 'required_custom_fields', 'policy', 'attestation', 'operator_review', 'document'\
               ) OR kind LIKE '%:%'\
             ), \
             config {json} NOT NULL DEFAULT '{{}}', \
             name TEXT, \
             description TEXT, \
             position INTEGER NOT NULL DEFAULT 0, \
             active {flag} NOT NULL DEFAULT {yes}, \
             required {flag} NOT NULL DEFAULT {yes}",
            json = t.json,
            flag = t.flag,
            yes = t.yes,
        ),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_requirements_store_position_idx ON seller_requirements (store_id, position, id)",
    )
    .await?;
    tenant_unique(
        manager,
        "seller_requirements",
        "seller_requirements_store_kind_once",
        "store_id, kind",
        Some(
            "kind IN ('accept_terms','complete_profile','billing_address','returns_address','delivery_method','package_type','minimum_products','payout_account','required_custom_fields')",
        ),
    )
    .await?;

    tenant_table(
        manager,
        "seller_requirement_custom_fields",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "seller_requirement_id {uuid} NOT NULL, \
             custom_field_definition_id {uuid} NOT NULL, \
             FOREIGN KEY (store_id, seller_requirement_id) REFERENCES seller_requirements(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, custom_field_definition_id) REFERENCES custom_field_definitions(store_id, id) ON DELETE CASCADE",
            uuid = t.uuid,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_requirement_custom_fields",
        "seller_requirement_custom_fields_pair",
        "store_id, seller_requirement_id, custom_field_definition_id",
        None,
    )
    .await?;
    tenant_fk(
        manager,
        "seller_requirement_custom_fields",
        "custom_field_definition_id",
        "custom_field_definitions",
    )
    .await?;

    tenant_table(
        manager,
        "seller_requirement_submissions",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "seller_id {uuid} NOT NULL, \
             seller_requirement_id {uuid} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'rejected', 'waived')), \
             note TEXT, \
             review_note TEXT, \
             reference TEXT, \
             file_id {uuid}, \
             submitted_by_type TEXT, \
             submitted_by_id {uuid}, \
             reviewed_by_type TEXT, \
             reviewed_by_id {uuid}, \
             reviewed_at {ts}, \
             FOREIGN KEY (store_id, seller_id) REFERENCES sellers(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, seller_requirement_id) REFERENCES seller_requirements(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, file_id) REFERENCES files(store_id, id)",
            uuid = t.uuid,
            ts = t.ts,
        ),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_requirement_submissions_latest_idx ON seller_requirement_submissions \
         (store_id, seller_id, seller_requirement_id, id DESC)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_requirement_submissions_status_idx ON seller_requirement_submissions (store_id, status, created_at)",
    )
    .await?;
    tenant_fk(
        manager,
        "seller_requirement_submissions",
        "seller_requirement_id",
        "seller_requirements",
    )
    .await?;
    tenant_fk(
        manager,
        "seller_requirement_submissions",
        "file_id",
        "files",
    )
    .await
}

async fn create_commissions(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "commission_rates",
        TenantOpts {
            deleted_at: true,
            metadata: true,
        },
        &format!(
            "name TEXT NOT NULL, \
             code TEXT, \
             enabled {flag} NOT NULL DEFAULT {yes}, \
             position INTEGER NOT NULL DEFAULT 0, \
             kind TEXT NOT NULL CHECK (kind IN ('percentage', 'fixed')), \
             value {rate} NOT NULL DEFAULT 0, \
             tax_inclusive {flag} NOT NULL DEFAULT {no}, \
             include_shipping {flag} NOT NULL DEFAULT {no}, \
             commission_tax_rate {rate}, \
             CHECK (kind = 'percentage' OR (value = 0 AND include_shipping = {no})), \
             CHECK (value >= 0 AND (kind = 'fixed' OR value <= {pct_max})), \
             CHECK (commission_tax_rate IS NULL OR (commission_tax_rate >= 0 AND commission_tax_rate <= {rate_max}))",
            flag = t.flag,
            yes = t.yes,
            no = t.no,
            rate = t.rate,
            pct_max = pct_max(dialect_of(manager)),
            rate_max = rate_max(dialect_of(manager)),
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_rates",
        "commission_rates_store_code_live",
        "store_id, code",
        Some("code IS NOT NULL AND deleted_at IS NULL"),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX commission_rates_store_enabled_idx ON commission_rates (store_id, enabled, position, id) WHERE deleted_at IS NULL",
    )
    .await?;

    tenant_table(
        manager,
        "commission_rate_values",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "commission_rate_id {uuid} NOT NULL, \
             currency {currency} NOT NULL, \
             amount {money} CHECK (amount IS NULL OR amount > 0), \
             min_amount {money} CHECK (min_amount IS NULL OR min_amount >= 0), \
             max_amount {money} CHECK (max_amount IS NULL OR max_amount >= 0), \
             FOREIGN KEY (store_id, commission_rate_id) REFERENCES commission_rates(store_id, id) ON DELETE CASCADE, \
             CHECK (amount IS NOT NULL OR min_amount IS NOT NULL OR max_amount IS NOT NULL), \
             CHECK (min_amount IS NULL OR max_amount IS NULL OR min_amount <= max_amount)",
            uuid = t.uuid,
            currency = t.currency,
            money = t.money,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_rate_values",
        "commission_rate_values_store_rate_currency",
        "store_id, commission_rate_id, currency",
        None,
    )
    .await?;

    tenant_table(
        manager,
        "commission_rules",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "commission_rate_id {uuid} NOT NULL, \
             kind TEXT NOT NULL CHECK (kind IN ('seller', 'category', 'product', 'item_total') OR kind LIKE '%:%'), \
             config {json} NOT NULL DEFAULT '{{}}', \
             FOREIGN KEY (store_id, commission_rate_id) REFERENCES commission_rates(store_id, id) ON DELETE CASCADE",
            uuid = t.uuid,
            json = t.json,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_rules",
        "commission_rules_store_rate_kind",
        "store_id, commission_rate_id, kind",
        None,
    )
    .await?;

    tenant_table(
        manager,
        "commission_rule_products",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "commission_rule_id {uuid} NOT NULL, \
             product_id {uuid} NOT NULL, \
             FOREIGN KEY (store_id, commission_rule_id) REFERENCES commission_rules(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, product_id) REFERENCES products(store_id, id) ON DELETE CASCADE",
            uuid = t.uuid,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_rule_products",
        "commission_rule_products_pair",
        "store_id, commission_rule_id, product_id",
        None,
    )
    .await?;
    tenant_fk(
        manager,
        "commission_rule_products",
        "product_id",
        "products",
    )
    .await?;

    tenant_table(
        manager,
        "commission_lines",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "order_id {uuid} NOT NULL, \
             seller_id {uuid} NOT NULL, \
             target_type TEXT NOT NULL CHECK (target_type IN ('line_item', 'fulfillment')), \
             line_item_id {uuid}, \
             fulfillment_id {uuid}, \
             commission_rate_id {uuid}, \
             kind TEXT NOT NULL CHECK (kind IN ('percentage', 'fixed')), \
             rate {rate20} NOT NULL, \
             basis {money} NOT NULL CHECK (basis >= 0), \
             amount {money} NOT NULL CHECK (amount >= 0), \
             tax_rate {rate} NOT NULL DEFAULT 0, \
             tax_amount {money} NOT NULL DEFAULT 0 CHECK (tax_amount >= 0), \
             total {money} NOT NULL, \
             currency {currency} NOT NULL, \
             taxability_reason TEXT CHECK (\
               taxability_reason IS NULL OR taxability_reason IN (\
                 'standard_rated', 'reduced_rated', 'zero_rated', 'reverse_charge', \
                 'intra_community_supply', 'export', 'customer_exempt', 'product_exempt', \
                 'not_collecting', 'not_subject_to_tax'\
               )\
             ), \
             country_code {country}, \
             state_code TEXT, \
             FOREIGN KEY (store_id, order_id) REFERENCES orders(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, seller_id) REFERENCES sellers(store_id, id), \
             FOREIGN KEY (store_id, commission_rate_id) REFERENCES commission_rates(store_id, id), \
             CHECK (\
               (target_type = 'line_item' AND line_item_id IS NOT NULL AND fulfillment_id IS NULL) OR \
               (target_type = 'fulfillment' AND fulfillment_id IS NOT NULL AND line_item_id IS NULL)\
             ), \
             CHECK (total = amount + tax_amount)",
            uuid = t.uuid,
            rate20 = t.rate20,
            money = t.money,
            rate = t.rate,
            currency = t.currency,
            country = country_ty(dialect_of(manager)),
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_lines",
        "commission_lines_store_line_item",
        "store_id, line_item_id",
        Some("line_item_id IS NOT NULL"),
    )
    .await?;
    tenant_unique(
        manager,
        "commission_lines",
        "commission_lines_store_fulfillment",
        "store_id, fulfillment_id",
        Some("fulfillment_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(manager, "commission_lines", "order_id", "orders").await?;
    exec(
        manager,
        "CREATE INDEX commission_lines_store_seller_idx ON commission_lines (store_id, seller_id, created_at DESC)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX commission_lines_store_place_idx ON commission_lines (store_id, country_code, state_code)",
    )
    .await
}

fn pct_max(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "100",
        Dialect::Sqlite => "10000000",
    }
}

fn rate_max(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "1",
        Dialect::Sqlite => "100000",
    }
}

fn country_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "char(2)",
        Dialect::Sqlite => "TEXT CHECK (country_code IS NULL OR length(country_code) = 2)",
    }
}

async fn create_payouts(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "seller_payouts",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "seller_id {uuid} NOT NULL, \
             amount {money} NOT NULL CHECK (amount > 0), \
             currency {currency} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (\
               'pending', 'processing', 'completed', 'failed', 'unresolved'\
             )), \
             period_start {ts} NOT NULL, \
             period_end {ts} NOT NULL, \
             provider TEXT NOT NULL, \
             reference TEXT, \
             provider_data {json} NOT NULL DEFAULT '{{}}', \
             transfers_count INTEGER NOT NULL, \
             sent_at {ts}, \
             failure_message TEXT, \
             completed_at {ts}, \
             completed_by_type TEXT, \
             completed_by_id {uuid}, \
             stage TEXT, \
             FOREIGN KEY (store_id, seller_id) REFERENCES sellers(store_id, id)",
            uuid = t.uuid,
            money = t.money,
            currency = t.currency,
            ts = t.ts,
            json = t.json,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_payouts",
        "seller_payouts_store_provider_reference",
        "store_id, provider, reference",
        Some("reference IS NOT NULL"),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_payouts_store_seller_idx ON seller_payouts (store_id, seller_id, currency, created_at DESC)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_payouts_store_status_idx ON seller_payouts (store_id, status, created_at DESC)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_payouts_store_created_idx ON seller_payouts (store_id, created_at DESC)",
    )
    .await?;
    tenant_fk(manager, "seller_payouts", "seller_id", "sellers").await?;

    tenant_table(
        manager,
        "seller_transfers",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "seller_id {uuid} NOT NULL, \
             order_id {uuid} NOT NULL, \
             payout_id {uuid}, \
             kind TEXT NOT NULL CHECK (kind IN ('earning', 'refund_reversal')), \
             reversed_from_id {uuid}, \
             refund_id {uuid}, \
             amount {money} NOT NULL, \
             currency {currency} NOT NULL, \
             settled_amount {money} NOT NULL, \
             settled_currency {currency} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (\
               'pending', 'processing', 'completed', 'unresolved'\
             )), \
             provider TEXT NOT NULL, \
             reference TEXT, \
             provider_data {json} NOT NULL DEFAULT '{{}}', \
             attempts INTEGER NOT NULL DEFAULT 0, \
             sent_at {ts}, \
             last_error TEXT, \
             completed_at {ts}, \
             stage TEXT, \
             FOREIGN KEY (store_id, seller_id) REFERENCES sellers(store_id, id), \
             FOREIGN KEY (store_id, order_id) REFERENCES orders(store_id, id), \
             FOREIGN KEY (store_id, payout_id) REFERENCES seller_payouts(store_id, id), \
             FOREIGN KEY (store_id, reversed_from_id) REFERENCES seller_transfers(store_id, id), \
             FOREIGN KEY (store_id, refund_id) REFERENCES refunds(store_id, id), \
             CHECK ((kind = 'refund_reversal') = (reversed_from_id IS NOT NULL AND refund_id IS NOT NULL)), \
             CHECK ((kind = 'earning' AND amount >= 0) OR (kind = 'refund_reversal' AND amount < 0)), \
             CHECK (payout_id IS NULL OR status = 'completed')",
            uuid = t.uuid,
            money = t.money,
            currency = t.currency,
            json = t.json,
            ts = t.ts,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_transfers",
        "seller_transfers_store_earning_order",
        "store_id, order_id",
        Some("kind = 'earning'"),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_transfers",
        "seller_transfers_store_refund",
        "store_id, refund_id",
        Some("refund_id IS NOT NULL"),
    )
    .await?;
    tenant_unique(
        manager,
        "seller_transfers",
        "seller_transfers_store_provider_reference",
        "store_id, provider, reference",
        Some("reference IS NOT NULL"),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_transfers_payable_idx ON seller_transfers \
         (store_id, seller_id, settled_currency, created_at, id) \
         WHERE status = 'completed' AND payout_id IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_transfers_balance_idx ON seller_transfers \
         (store_id, seller_id, currency, settled_currency, status)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_transfers_store_seller_created_idx ON seller_transfers (store_id, seller_id, created_at DESC)",
    )
    .await?;
    tenant_fk(manager, "seller_transfers", "order_id", "orders").await?;
    tenant_fk(manager, "seller_transfers", "payout_id", "seller_payouts").await?;
    tenant_fk(
        manager,
        "seller_transfers",
        "reversed_from_id",
        "seller_transfers",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX seller_transfers_waiting_idx ON seller_transfers (store_id, seller_id) \
         WHERE status IN ('pending', 'processing')",
    )
    .await
}

async fn create_payment_splits(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "payment_splits",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "payment_id {uuid} NOT NULL, \
             order_id {uuid} NOT NULL, \
             currency {currency} NOT NULL, \
             authorized_amount {money} NOT NULL DEFAULT 0 CHECK (authorized_amount >= 0), \
             captured_amount {money} NOT NULL DEFAULT 0 CHECK (captured_amount >= 0), \
             refunded_amount {money} NOT NULL DEFAULT 0 CHECK (refunded_amount >= 0), \
             claimed_amount {money} NOT NULL DEFAULT 0 CHECK (claimed_amount >= 0), \
             FOREIGN KEY (store_id, payment_id) REFERENCES payments(store_id, id), \
             FOREIGN KEY (store_id, order_id) REFERENCES orders(store_id, id), \
             CHECK (captured_amount + claimed_amount <= authorized_amount)",
            uuid = t.uuid,
            currency = t.currency,
            money = t.money,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "payment_splits",
        "payment_splits_store_payment_order",
        "store_id, payment_id, order_id",
        None,
    )
    .await?;
    tenant_fk(manager, "payment_splits", "order_id", "orders").await
}

async fn create_product_submissions(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let t = types(dialect_of(manager));
    tenant_table(
        manager,
        "product_submissions",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "product_id {uuid} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected', 'withdrawn')), \
             reason TEXT, \
             submitted_by_type TEXT, \
             submitted_by_id {uuid}, \
             reviewed_by_type TEXT, \
             reviewed_by_id {uuid}, \
             reviewed_at {ts}, \
             review_note TEXT, \
             auto_approved {flag} NOT NULL DEFAULT {no}, \
             FOREIGN KEY (store_id, product_id) REFERENCES products(store_id, id)",
            uuid = t.uuid,
            ts = t.ts,
            flag = t.flag,
            no = t.no,
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "product_submissions",
        "product_submissions_store_product_pending",
        "store_id, product_id",
        Some("status = 'pending'"),
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX product_submissions_store_product_created_idx ON product_submissions (store_id, product_id, created_at DESC)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX product_submissions_store_status_idx ON product_submissions (store_id, status)",
    )
    .await
}
