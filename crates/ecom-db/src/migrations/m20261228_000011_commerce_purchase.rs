use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::rls::{enable_force_rls_sql, tenant_predicate};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

struct Types {
    uuid: &'static str,
    ts: &'static str,
    bytes: &'static str,
    json: &'static str,
    bool_ty: &'static str,
    bool_true: &'static str,
    bool_false: &'static str,
    money: &'static str,
    currency: String,
    nonce_default: &'static str,
}

fn types(d: Dialect) -> Types {
    match d {
        Dialect::Postgres => Types {
            uuid: "uuid",
            ts: "timestamptz",
            bytes: "bytea",
            json: "jsonb",
            bool_ty: bool_ty(d),
            bool_true: "TRUE",
            bool_false: "FALSE",
            money: money_amount_column(d),
            currency: money_currency_column(d).to_string(),
            nonce_default: "decode('00000000000000000000000000000000', 'hex')",
        },
        Dialect::Sqlite => Types {
            uuid: "BLOB",
            ts: "TEXT",
            bytes: "BLOB",
            json: "TEXT",
            bool_ty: bool_ty(d),
            bool_true: "1",
            bool_false: "0",
            money: money_amount_column(d),
            currency: "TEXT CHECK (length(currency) = 3)".to_string(),
            nonce_default: "X'00000000000000000000000000000000'",
        },
    }
}

fn purchase_cols(t: &Types, currency_required: bool) -> String {
    let currency_null = if currency_required {
        "NOT NULL"
    } else {
        "NOT NULL DEFAULT 'USD'"
    };
    format!(
        "currency {currency} {currency_null}, \
         locale TEXT NOT NULL DEFAULT 'en', \
         customer_id {uuid}, \
         company_id {uuid}, \
         email TEXT, \
         ship_address_id {uuid}, \
         bill_address_id {uuid}, \
         preferred_stock_location_id {uuid}, \
         coupon_code TEXT, \
         gift_card_id {uuid}, \
         po_number TEXT, \
         po_document_file_id {uuid}, \
         customer_note TEXT, \
         accept_marketing {bool_ty} NOT NULL DEFAULT {bool_false}, \
         signup_for_an_account {bool_ty} NOT NULL DEFAULT {bool_false}, \
         last_ip_address TEXT, \
         token_nonce {bytes} NOT NULL DEFAULT {nonce}, \
         lock_version INTEGER NOT NULL DEFAULT 0, \
         totals_stale {bool_ty} NOT NULL DEFAULT {bool_false}, \
         total_quantity INTEGER NOT NULL DEFAULT 0, \
         item_total {money} NOT NULL DEFAULT 0, \
         delivery_total {money} NOT NULL DEFAULT 0, \
         discount_total {money} NOT NULL DEFAULT 0, \
         manual_discount_total {money} NOT NULL DEFAULT 0, \
         fee_total {money} NOT NULL DEFAULT 0, \
         included_tax_total {money} NOT NULL DEFAULT 0, \
         additional_tax_total {money} NOT NULL DEFAULT 0, \
         adjustment_total {money} NOT NULL DEFAULT 0, \
         total {money} NOT NULL DEFAULT 0, \
         payment_total {money} NOT NULL DEFAULT 0, \
         delivery_method_id {uuid}",
        currency = t.currency,
        uuid = t.uuid,
        bool_ty = t.bool_ty,
        bool_false = t.bool_false,
        bytes = t.bytes,
        nonce = t.nonce_default,
        money = t.money
    )
}

async fn table(
    manager: &SchemaManager<'_>,
    name: &str,
    deleted_at: bool,
    metadata: bool,
    extra: &str,
) -> Result<(), DbErr> {
    tenant_table(
        manager,
        name,
        TenantOpts {
            deleted_at,
            metadata,
        },
        extra,
    )
    .await
}

async fn add_column(manager: &SchemaManager<'_>, table: &str, col: &str) -> Result<(), DbErr> {
    exec(manager, &format!("ALTER TABLE {table} ADD COLUMN {col}")).await
}

async fn expand_carts_postgres(manager: &SchemaManager<'_>, t: &Types) -> Result<(), DbErr> {
    let cols = [
        format!("currency {} NOT NULL DEFAULT 'USD'", t.currency),
        "locale TEXT NOT NULL DEFAULT 'en'".into(),
        format!("customer_id {}", t.uuid),
        format!("company_id {}", t.uuid),
        "email TEXT".into(),
        format!("ship_address_id {}", t.uuid),
        format!("bill_address_id {}", t.uuid),
        format!("preferred_stock_location_id {}", t.uuid),
        "coupon_code TEXT".into(),
        format!("gift_card_id {}", t.uuid),
        "po_number TEXT".into(),
        format!("po_document_file_id {}", t.uuid),
        "customer_note TEXT".into(),
        format!(
            "accept_marketing {} NOT NULL DEFAULT {}",
            t.bool_ty, t.bool_false
        ),
        format!(
            "signup_for_an_account {} NOT NULL DEFAULT {}",
            t.bool_ty, t.bool_false
        ),
        "last_ip_address TEXT".into(),
        format!(
            "token_nonce {} NOT NULL DEFAULT {}",
            t.bytes, t.nonce_default
        ),
        "lock_version INTEGER NOT NULL DEFAULT 0".into(),
        format!(
            "totals_stale {} NOT NULL DEFAULT {}",
            t.bool_ty, t.bool_false
        ),
        "total_quantity INTEGER NOT NULL DEFAULT 0".into(),
        format!("item_total {} NOT NULL DEFAULT 0", t.money),
        format!("delivery_total {} NOT NULL DEFAULT 0", t.money),
        format!("discount_total {} NOT NULL DEFAULT 0", t.money),
        format!("manual_discount_total {} NOT NULL DEFAULT 0", t.money),
        format!("fee_total {} NOT NULL DEFAULT 0", t.money),
        format!("included_tax_total {} NOT NULL DEFAULT 0", t.money),
        format!("additional_tax_total {} NOT NULL DEFAULT 0", t.money),
        format!("adjustment_total {} NOT NULL DEFAULT 0", t.money),
        format!("total {} NOT NULL DEFAULT 0", t.money),
        format!("payment_total {} NOT NULL DEFAULT 0", t.money),
        format!("delivery_method_id {}", t.uuid),
        format!("completing_at {}", t.ts),
        format!("completion_run_id {}", t.uuid),
        format!("completed_at {}", t.ts),
    ];
    for col in cols {
        add_column(manager, "carts", &col).await?;
    }
    exec(
        manager,
        "ALTER TABLE carts ADD CONSTRAINT carts_complete_claim \
         CHECK (completed_at IS NULL OR completing_at IS NULL)",
    )
    .await?;
    Ok(())
}

async fn expand_carts_sqlite(manager: &SchemaManager<'_>, t: &Types) -> Result<(), DbErr> {
    exec(
        manager,
        &format!(
            "CREATE TABLE carts_expanded (\
                id BLOB NOT NULL CHECK (length(id) = 16), \
                store_id BLOB NOT NULL CHECK (length(store_id) = 16) REFERENCES stores(id), \
                created_at TEXT NOT NULL, \
                updated_at TEXT NOT NULL, \
                metadata TEXT NOT NULL DEFAULT '{{}}', \
                channel_id BLOB NOT NULL, \
                market_id BLOB NOT NULL, \
                token_hash BLOB NOT NULL, \
                {purchase}, \
                completing_at TEXT, \
                completion_run_id BLOB, \
                completed_at TEXT, \
                PRIMARY KEY (store_id, id), \
                CHECK (completed_at IS NULL OR completing_at IS NULL)\
            )",
            purchase = purchase_cols(t, false)
        ),
    )
    .await?;
    exec(
        manager,
        "INSERT INTO carts_expanded (\
            id, store_id, created_at, updated_at, metadata, channel_id, market_id, token_hash, \
            currency, locale, token_nonce\
         ) \
         SELECT id, store_id, created_at, updated_at, metadata, channel_id, market_id, token_hash, \
            'USD', 'en', X'00000000000000000000000000000000' \
         FROM carts",
    )
    .await?;
    exec(manager, "DROP TABLE carts").await?;
    exec(manager, "ALTER TABLE carts_expanded RENAME TO carts").await?;
    tenant_unique(
        manager,
        "carts",
        "carts_store_token_hash",
        "store_id, token_hash",
        None,
    )
    .await?;
    let _ = enable_force_rls_sql("carts", tenant_predicate());
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let t = types(d);

        table(
            manager,
            "customers",
            false,
            true,
            &format!(
                "email TEXT NOT NULL, \
                 first_name TEXT, \
                 last_name TEXT, \
                 phone TEXT, \
                 selected_locale TEXT, \
                 status TEXT NOT NULL DEFAULT 'active' \
                    CHECK (status IN ('active', 'anonymized')), \
                 accepts_email_marketing {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 total_spent {money} NOT NULL DEFAULT 0, \
                 total_spent_currency {spent_currency} NOT NULL DEFAULT 'USD', \
                 orders_count INTEGER NOT NULL DEFAULT 0, \
                 anonymized_at {ts}",
                bool_ty = t.bool_ty,
                bool_false = t.bool_false,
                money = t.money,
                spent_currency = match d {
                    Dialect::Postgres => "char(3)",
                    Dialect::Sqlite => "TEXT CHECK (length(total_spent_currency) = 3)",
                },
                ts = t.ts
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "customers",
            "customers_store_email",
            "store_id, email",
            None,
        )
        .await?;

        table(
            manager,
            "addresses",
            true,
            true,
            &format!(
                "owner_type TEXT NOT NULL DEFAULT 'none' \
                    CHECK (owner_type IN ('none', 'customer', 'company', 'seller')), \
                 customer_id {uuid}, \
                 company_id {uuid}, \
                 seller_id {uuid}, \
                 label TEXT, \
                 first_name TEXT, \
                 last_name TEXT, \
                 company TEXT, \
                 address1 TEXT, \
                 address2 TEXT, \
                 city TEXT NOT NULL, \
                 postal_code TEXT, \
                 country_code TEXT NOT NULL CHECK (length(country_code) = 2), \
                 state_code TEXT, \
                 state_name TEXT, \
                 phone TEXT, \
                 alternative_phone TEXT, \
                 quick_checkout {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 business {bool_ty} NOT NULL DEFAULT {bool_false}",
                uuid = t.uuid,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_fk(manager, "addresses", "customer_id", "customers").await?;

        match d {
            Dialect::Postgres => expand_carts_postgres(manager, &t).await?,
            Dialect::Sqlite => expand_carts_sqlite(manager, &t).await?,
        }

        table(
            manager,
            "delivery_methods",
            true,
            true,
            &format!(
                "name TEXT NOT NULL, \
                 code TEXT, \
                 active {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 storefront_visible {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 is_default {bool_ty} NOT NULL DEFAULT {bool_false}",
                bool_ty = t.bool_ty,
                bool_true = t.bool_true,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_methods",
            "delivery_methods_store_default",
            "store_id",
            Some("is_default AND deleted_at IS NULL"),
        )
        .await?;

        table(
            manager,
            "orders",
            false,
            true,
            &format!(
                "channel_id {uuid} NOT NULL, \
                 market_id {uuid} NOT NULL, \
                 token_hash {bytes} NOT NULL, \
                 {purchase}, \
                 number TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'draft' \
                    CHECK (status IN ('draft', 'placed', 'canceled')), \
                 payment_status TEXT NOT NULL DEFAULT 'none', \
                 cart_id {uuid}, \
                 order_group_id {uuid}, \
                 seller_id {uuid}, \
                 completed_at {ts}, \
                 canceled_at {ts}",
                uuid = t.uuid,
                bytes = t.bytes,
                purchase = purchase_cols(&t, true),
                ts = t.ts
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "orders",
            "orders_store_number",
            "store_id, number",
            None,
        )
        .await?;
        tenant_unique(
            manager,
            "orders",
            "orders_store_cart",
            "store_id, cart_id",
            Some("cart_id IS NOT NULL"),
        )
        .await?;
        tenant_fk(manager, "orders", "cart_id", "carts").await?;
        tenant_fk(manager, "orders", "delivery_method_id", "delivery_methods").await?;

        table(
            manager,
            "line_items",
            false,
            true,
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 source_line_item_id {uuid}, \
                 variant_id {uuid} NOT NULL, \
                 product_id {uuid} NOT NULL, \
                 seller_id {uuid}, \
                 quantity INTEGER NOT NULL, \
                 currency {currency} NOT NULL, \
                 price {money} NOT NULL, \
                 compare_at_price {money}, \
                 price_list_id {uuid}, \
                 price_source TEXT NOT NULL DEFAULT 'manual', \
                 tax_category_id {uuid}, \
                 name TEXT NOT NULL, \
                 sku TEXT, \
                 options_text TEXT, \
                 match_key {bytes} NOT NULL, \
                 discount_total {money} NOT NULL DEFAULT 0, \
                 manual_discount_total {money} NOT NULL DEFAULT 0, \
                 fee_total {money} NOT NULL DEFAULT 0, \
                 included_tax_total {money} NOT NULL DEFAULT 0, \
                 additional_tax_total {money} NOT NULL DEFAULT 0, \
                 adjustment_total {money} NOT NULL DEFAULT 0, \
                 pre_tax_amount {money} NOT NULL DEFAULT 0, \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))",
                uuid = t.uuid,
                currency = t.currency,
                money = t.money,
                bytes = t.bytes
            ),
        )
        .await?;
        tenant_fk(manager, "line_items", "cart_id", "carts").await?;
        tenant_fk(manager, "line_items", "order_id", "orders").await?;
        tenant_fk(manager, "line_items", "variant_id", "variants").await?;
        tenant_fk(manager, "line_items", "product_id", "products").await?;

        table(
            manager,
            "stock_reservations",
            false,
            false,
            &format!(
                "stock_level_id {uuid} NOT NULL, \
                 line_item_id {uuid} NOT NULL, \
                 cart_id {uuid}, \
                 order_id {uuid}, \
                 quantity INTEGER NOT NULL, \
                 expires_at {ts} NOT NULL, \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))",
                uuid = t.uuid,
                ts = t.ts
            ),
        )
        .await?;
        tenant_fk(
            manager,
            "stock_reservations",
            "stock_level_id",
            "stock_levels",
        )
        .await?;
        tenant_fk(manager, "stock_reservations", "line_item_id", "line_items").await?;
        tenant_unique(
            manager,
            "stock_reservations",
            "stock_reservations_store_level_line",
            "store_id, stock_level_id, line_item_id",
            None,
        )
        .await?;

        table(
            manager,
            "payment_methods",
            true,
            true,
            &format!(
                "name TEXT NOT NULL, \
                 description TEXT, \
                 provider TEXT NOT NULL, \
                 provider_config {json} NOT NULL DEFAULT '{{}}', \
                 active {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 storefront_visible {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 position INTEGER NOT NULL DEFAULT 0, \
                 capture_method TEXT",
                json = t.json,
                bool_ty = t.bool_ty,
                bool_true = t.bool_true
            ),
        )
        .await?;

        table(
            manager,
            "payments",
            false,
            true,
            &format!(
                "cart_id {uuid}, \
                 order_id {uuid}, \
                 order_group_id {uuid}, \
                 payment_method_id {uuid} NOT NULL, \
                 amount {money} NOT NULL, \
                 currency {currency} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'checkout' \
                    CHECK (status IN ('checkout', 'processing', 'pending', 'completed', 'failed', 'void')), \
                 operation TEXT, \
                 operation_id {uuid}, \
                 operation_started_at {ts}, \
                 operation_sent_at {ts}, \
                 previous_status TEXT, \
                 attempt INTEGER NOT NULL DEFAULT 0, \
                 outcome_unknown {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 wasm_provider_ms INTEGER, \
                 CHECK ( \
                    (cart_id IS NOT NULL AND order_id IS NULL AND order_group_id IS NULL) OR \
                    (cart_id IS NULL AND order_id IS NOT NULL AND order_group_id IS NULL) OR \
                    (cart_id IS NULL AND order_id IS NULL AND order_group_id IS NOT NULL) \
                 )",
                uuid = t.uuid,
                money = t.money,
                currency = t.currency,
                ts = t.ts,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_fk(manager, "payments", "cart_id", "carts").await?;
        tenant_fk(manager, "payments", "order_id", "orders").await?;
        tenant_fk(manager, "payments", "payment_method_id", "payment_methods").await?;

        table(
            manager,
            "customer_credentials",
            false,
            false,
            &format!(
                "customer_id {uuid} NOT NULL, \
                 password_hash TEXT, \
                 failed_attempts INTEGER NOT NULL DEFAULT 0, \
                 locked_until {ts}, \
                 password_changed_at {ts}, \
                 credential_version INTEGER NOT NULL DEFAULT 1, \
                 last_login_at {ts}",
                uuid = t.uuid,
                ts = t.ts
            ),
        )
        .await?;
        tenant_fk(manager, "customer_credentials", "customer_id", "customers").await?;
        tenant_unique(
            manager,
            "customer_credentials",
            "customer_credentials_store_customer",
            "store_id, customer_id",
            None,
        )
        .await?;

        table(
            manager,
            "customer_sessions",
            false,
            false,
            &format!(
                "customer_id {uuid} NOT NULL, \
                 provider TEXT NOT NULL DEFAULT 'password', \
                 credential_version INTEGER NOT NULL, \
                 transport TEXT NOT NULL CHECK (transport IN ('cookie', 'body')), \
                 ip_address TEXT, \
                 user_agent TEXT, \
                 last_used_at {ts} NOT NULL, \
                 expires_at {ts} NOT NULL, \
                 revoked_at {ts}, \
                 revoke_reason TEXT",
                uuid = t.uuid,
                ts = t.ts
            ),
        )
        .await?;
        tenant_fk(manager, "customer_sessions", "customer_id", "customers").await?;

        table(
            manager,
            "number_sequences",
            false,
            false,
            "key TEXT NOT NULL, \
             scope TEXT NOT NULL DEFAULT '', \
             period TEXT NOT NULL DEFAULT '', \
             value BIGINT NOT NULL",
        )
        .await?;
        tenant_unique(
            manager,
            "number_sequences",
            "number_sequences_store_key_scope_period",
            "store_id, key, scope, period",
            None,
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for name in [
            "number_sequences",
            "customer_sessions",
            "customer_credentials",
            "payments",
            "payment_methods",
            "stock_reservations",
            "line_items",
            "orders",
            "delivery_methods",
            "addresses",
            "customers",
        ] {
            exec(manager, &format!("DROP TABLE IF EXISTS {name}")).await?;
        }
        Ok(())
    }
}
