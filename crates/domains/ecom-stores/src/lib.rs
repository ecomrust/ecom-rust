pub mod catalogs;
pub mod channels;
mod gating;
mod ports;
mod sql;

pub use channels::{ChannelError, ChannelRef, resolve_channel};
pub use gating::{ChannelGate, StorefrontAccess, load_gate, trade_access};
pub use ports::Stores;

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::StorePort;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use uuid::Uuid;

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

#[derive(Clone, Debug)]
pub struct NewStore {
    pub id: Uuid,
    pub name: String,
    pub country_code: String,
    pub currency: Option<String>,
    pub locale: Option<String>,
}

pub struct CreatedStore {
    pub store_id: Uuid,
    pub channel_id: Uuid,
    pub market_id: Uuid,
}

/// Create the tenant store, default channel, and default market in the caller transaction.
pub async fn create_store(tx: &mut Tx, input: NewStore) -> Result<CreatedStore, StoreError> {
    if tx.store_id() != input.id {
        return Err(StoreError(
            "store id must match the tenant transaction".into(),
        ));
    }
    let name = input.name.trim();
    if name.is_empty() {
        return Err(StoreError("store name is required".into()));
    }
    let country = input.country_code.trim().to_ascii_uppercase();
    if country.len() != 2 {
        return Err(StoreError("unknown_country".into()));
    }
    let currency = input
        .currency
        .unwrap_or_else(|| default_currency(&country).to_string());
    let locale = input
        .locale
        .unwrap_or_else(|| default_locale(&country).to_string());
    let code = store_code(name);
    let channel_id = Uuid::now_v7();
    let market_id = Uuid::now_v7();
    let market_name = country_name(&country);

    match tx.dialect() {
        Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                     VALUES ($1::uuid, $2, $3, $4, '{}'::jsonb, 0, now(), now())",
                    [
                        input.id.to_string().into(),
                        name.to_string().into(),
                        code.clone().into(),
                        locale.clone().into(),
                    ],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, 'Online Store', 'online', 'retail', true, true, '{}'::jsonb, now(), now())",
                    [channel_id.to_string().into(), input.id.to_string().into()],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, tax_inclusive, is_default, position, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3, $4, $5, $6, false, true, 0, now(), now())",
                    [
                        market_id.to_string().into(),
                        input.id.to_string().into(),
                        market_name.into(),
                        currency.into(),
                        locale.into(),
                        country.into(),
                    ],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
        }
        Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO stores (id, name, code, content_locale, settings, lock_version, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, '{}', 0, datetime('now'), datetime('now'))",
                    [
                        input.id.as_bytes().to_vec().into(),
                        name.to_string().into(),
                        code.into(),
                        locale.clone().into(),
                    ],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO channels (id, store_id, name, code, kind, active, is_default, settings, created_at, updated_at) \
                     VALUES (?, ?, 'Online Store', 'online', 'retail', 1, 1, '{}', datetime('now'), datetime('now'))",
                    [
                        channel_id.as_bytes().to_vec().into(),
                        input.id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, tax_inclusive, is_default, position, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, ?, ?, 0, 1, 0, datetime('now'), datetime('now'))",
                    [
                        market_id.as_bytes().to_vec().into(),
                        input.id.as_bytes().to_vec().into(),
                        market_name.into(),
                        currency.into(),
                        locale.into(),
                        country.into(),
                    ],
                ))
                .await
                .map_err(|e| StoreError(e.to_string()))?;
        }
    }

    tx.emit(
        "store.created",
        &format!("{{\"store_id\":\"{}\"}}", input.id),
    )
    .await
    .map_err(|e| StoreError(e.to_string()))?;

    Ok(CreatedStore {
        store_id: input.id,
        channel_id,
        market_id,
    })
}

/// The name of the transaction's store, or `None` when it is gone.
pub async fn store_name(tx: &Tx) -> Result<Option<String>, StoreError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT name FROM stores WHERE id = $1::uuid AND deleted_at IS NULL",
        Dialect::Sqlite => "SELECT name FROM stores WHERE id = ? AND deleted_at IS NULL",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            sql::backend(tx.dialect()),
            sql,
            [sql::uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(|e| StoreError(e.to_string()))?;
    row.map(|row| row.try_get("", "name"))
        .transpose()
        .map_err(|e| StoreError(e.to_string()))
}

#[derive(Debug, Clone)]
pub struct StoreContext {
    pub name: String,
    pub content_locale: String,
    pub default_currency: String,
    pub default_country: String,
    pub currencies: Vec<String>,
    pub locales: Vec<String>,
    pub tax_inclusive: bool,
}

/// The store's identity and the currencies and locales its markets offer.
pub async fn store_context(tx: &Tx) -> Result<Option<StoreContext>, StoreError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT s.name, s.content_locale, m.currency::text AS currency, m.default_locale, \
             m.default_country_code, m.tax_inclusive FROM stores s JOIN markets m ON m.store_id = s.id \
             WHERE s.id = $1::uuid AND s.deleted_at IS NULL AND m.deleted_at IS NULL \
             ORDER BY m.is_default DESC, m.position"
        }
        Dialect::Sqlite => {
            "SELECT s.name, s.content_locale, m.currency, m.default_locale, \
             m.default_country_code, m.tax_inclusive FROM stores s JOIN markets m ON m.store_id = s.id \
             WHERE s.id = ? AND s.deleted_at IS NULL AND m.deleted_at IS NULL \
             ORDER BY m.is_default DESC, m.position"
        }
    };
    let db = |e: sea_orm::DbErr| StoreError(e.to_string());
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            sql::backend(tx.dialect()),
            sql,
            [sql::uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db)?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let text = |row: &sea_orm::QueryResult, col: &str| row.try_get::<String>("", col).map_err(db);
    let content_locale = text(first, "content_locale")?;
    let mut context = StoreContext {
        name: text(first, "name")?,
        default_currency: text(first, "currency")?,
        default_country: text(first, "default_country_code")?,
        currencies: Vec::new(),
        locales: vec![content_locale.clone()],
        content_locale,
        tax_inclusive: market_flag(tx.dialect(), first, "tax_inclusive")?,
    };
    for row in &rows {
        let currency = text(row, "currency")?;
        if !context.currencies.contains(&currency) {
            context.currencies.push(currency);
        }
        let locale = text(row, "default_locale")?;
        if !context.locales.contains(&locale) {
            context.locales.push(locale);
        }
    }
    Ok(Some(context))
}

fn default_currency(country: &str) -> &'static str {
    ecom_types::geo::find_country(country).map_or("EUR", |c| c.currency)
}

fn default_locale(country: &str) -> &'static str {
    ecom_types::geo::find_country(country).map_or("en", |c| c.locale)
}

fn country_name(country: &str) -> String {
    ecom_types::geo::find_country(country)
        .map_or(country, |c| c.name)
        .to_string()
}

fn store_code(name: &str) -> String {
    let mut code: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while code.contains("--") {
        code = code.replace("--", "-");
    }
    let code = code.trim_matches('-');
    if code.is_empty() {
        "store".into()
    } else {
        code.chars().take(63).collect()
    }
}

fn valid_timezone(name: &str) -> bool {
    name.parse::<chrono_tz::Tz>().is_ok()
}

fn valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !value.bytes().any(|b| b.is_ascii_whitespace())
        && value.matches('@').count() == 1
}

fn market_flag(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<bool, StoreError> {
    match dialect {
        Dialect::Postgres => row.try_get("", col).map_err(|e| StoreError(e.to_string())),
        Dialect::Sqlite => {
            let value: i64 = row
                .try_get("", col)
                .map_err(|e| StoreError(e.to_string()))?;
            Ok(value != 0)
        }
    }
}

#[derive(Clone, Debug)]
pub struct AdminStoreSettings {
    pub name: String,
    pub timezone: String,
    pub storefront_url: Option<String>,
    pub sender_email: Option<String>,
    pub support_email: Option<String>,
    pub send_customer_emails: bool,
    pub reservation_hold_minutes: i32,
    pub lock_version: i32,
    pub tax_inclusive: bool,
    pub return_window_days: Option<i32>,
    pub marketplace: MarketplaceSettings,
}

#[derive(Clone, Debug)]
pub struct MarketplaceSettings {
    pub auto_approve_sellers: bool,
    pub auto_approve_seller_products: bool,
    pub default_commission_tax_rate: String,
    pub default_payouts_schedule_interval: String,
    pub default_minimum_payout_amount: String,
    pub seller_digital_assets_enabled: bool,
    pub seller_digital_asset_content_types: Vec<String>,
    pub review_seller_digital_asset_changes: bool,
    pub seller_option_additions: String,
}

impl Default for MarketplaceSettings {
    fn default() -> Self {
        Self {
            auto_approve_sellers: false,
            auto_approve_seller_products: false,
            default_commission_tax_rate: "0".into(),
            default_payouts_schedule_interval: "monthly".into(),
            default_minimum_payout_amount: "0".into(),
            seller_digital_assets_enabled: false,
            seller_digital_asset_content_types: default_seller_digital_types(),
            review_seller_digital_asset_changes: true,
            seller_option_additions: "none".into(),
        }
    }
}

pub const MARKETPLACE_SETTING_KEYS: &[&str] = &[
    "auto_approve_sellers",
    "auto_approve_seller_products",
    "default_commission_tax_rate",
    "default_payouts_schedule_interval",
    "default_minimum_payout_amount",
    "seller_digital_assets_enabled",
    "seller_digital_asset_content_types",
    "review_seller_digital_asset_changes",
    "seller_option_additions",
];

fn default_seller_digital_types() -> Vec<String> {
    [
        "application/pdf",
        "application/zip",
        "audio/*",
        "video/*",
        "image/jpeg",
        "image/png",
        "image/webp",
        "image/gif",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn marketplace_from(settings: &serde_json::Value) -> MarketplaceSettings {
    let defaults = MarketplaceSettings::default();
    MarketplaceSettings {
        auto_approve_sellers: settings
            .get("auto_approve_sellers")
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.auto_approve_sellers),
        auto_approve_seller_products: settings
            .get("auto_approve_seller_products")
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.auto_approve_seller_products),
        default_commission_tax_rate: settings
            .get("default_commission_tax_rate")
            .map(json_decimal)
            .unwrap_or(defaults.default_commission_tax_rate),
        default_payouts_schedule_interval: json_str(settings, "default_payouts_schedule_interval")
            .unwrap_or(defaults.default_payouts_schedule_interval),
        default_minimum_payout_amount: settings
            .get("default_minimum_payout_amount")
            .map(json_decimal)
            .unwrap_or(defaults.default_minimum_payout_amount),
        seller_digital_assets_enabled: settings
            .get("seller_digital_assets_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.seller_digital_assets_enabled),
        seller_digital_asset_content_types: settings
            .get("seller_digital_asset_content_types")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or(defaults.seller_digital_asset_content_types),
        review_seller_digital_asset_changes: settings
            .get("review_seller_digital_asset_changes")
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.review_seller_digital_asset_changes),
        seller_option_additions: json_str(settings, "seller_option_additions")
            .unwrap_or(defaults.seller_option_additions),
    }
}

fn json_decimal(value: &serde_json::Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    value.to_string()
}

#[derive(Clone, Debug, Default)]
pub struct AdminStorePatch {
    pub name: Option<String>,
    pub timezone: Option<String>,
    pub storefront_url: Option<Option<String>>,
    pub sender_email: Option<Option<String>>,
    pub support_email: Option<Option<String>>,
    pub send_customer_emails: Option<bool>,
    pub reservation_hold_minutes: Option<i32>,
    pub return_window_days: Option<Option<i32>>,
    pub marketplace: Option<MarketplacePatch>,
    pub lock_version: i32,
}

#[derive(Clone, Debug, Default)]
pub struct MarketplacePatch {
    pub auto_approve_sellers: Option<bool>,
    pub auto_approve_seller_products: Option<bool>,
    pub default_commission_tax_rate: Option<String>,
    pub default_payouts_schedule_interval: Option<String>,
    pub default_minimum_payout_amount: Option<String>,
    pub seller_digital_assets_enabled: Option<bool>,
    pub seller_digital_asset_content_types: Option<Vec<String>>,
    pub review_seller_digital_asset_changes: Option<bool>,
    pub seller_option_additions: Option<String>,
}

fn workflow(
    code: &'static str,
    message: impl Into<String>,
) -> ecom_kernel::ports::dto::WorkflowError {
    ecom_kernel::ports::dto::WorkflowError::new(code, message)
}

fn settings_text(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
) -> Result<String, ecom_kernel::ports::dto::WorkflowError> {
    match dialect {
        Dialect::Postgres => row
            .try_get::<String>("", "settings")
            .or_else(|_| {
                row.try_get::<serde_json::Value>("", "settings")
                    .map(|v| v.to_string())
            })
            .map_err(|e| workflow("internal_error", e.to_string())),
        Dialect::Sqlite => row
            .try_get("", "settings")
            .map_err(|e| workflow("internal_error", e.to_string())),
    }
}

fn json_str(settings: &serde_json::Value, key: &str) -> Option<String> {
    settings
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub async fn load_admin_store(
    tx: &Tx,
) -> Result<AdminStoreSettings, ecom_kernel::ports::dto::WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT s.name, s.settings::text AS settings, s.lock_version, m.tax_inclusive, m.return_window_days \
             FROM stores s JOIN markets m ON m.store_id = s.id \
             WHERE s.id = $1::uuid AND s.deleted_at IS NULL AND m.deleted_at IS NULL \
             ORDER BY m.is_default DESC, m.position LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT s.name, s.settings, s.lock_version, m.tax_inclusive, m.return_window_days \
             FROM stores s JOIN markets m ON m.store_id = s.id \
             WHERE s.id = ? AND s.deleted_at IS NULL AND m.deleted_at IS NULL \
             ORDER BY m.is_default DESC, m.position LIMIT 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            sql::backend(tx.dialect()),
            sql,
            [sql::uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(|e| workflow("internal_error", e.to_string()))?
        .ok_or_else(|| workflow("not_found", "store was not found"))?;
    let settings: serde_json::Value =
        serde_json::from_str(&settings_text(tx.dialect(), &row)?).unwrap_or(serde_json::json!({}));
    let tax_inclusive = match tx.dialect() {
        Dialect::Postgres => row
            .try_get("", "tax_inclusive")
            .map_err(|e| workflow("internal_error", e.to_string()))?,
        Dialect::Sqlite => {
            let n: i64 = row
                .try_get("", "tax_inclusive")
                .map_err(|e| workflow("internal_error", e.to_string()))?;
            n != 0
        }
    };
    Ok(AdminStoreSettings {
        name: row
            .try_get("", "name")
            .map_err(|e| workflow("internal_error", e.to_string()))?,
        timezone: json_str(&settings, "timezone").unwrap_or_else(|| "UTC".into()),
        storefront_url: json_str(&settings, "storefront_url"),
        sender_email: json_str(&settings, "sender_email"),
        support_email: json_str(&settings, "support_email"),
        send_customer_emails: settings
            .get("send_customer_emails")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        reservation_hold_minutes: settings
            .get("reservation_hold_minutes")
            .and_then(|v| v.as_i64())
            .unwrap_or(10) as i32,
        lock_version: row
            .try_get("", "lock_version")
            .map_err(|e| workflow("internal_error", e.to_string()))?,
        tax_inclusive,
        return_window_days: row.try_get("", "return_window_days").ok().flatten(),
        marketplace: marketplace_from(&settings),
    })
}

/// A normalized absolute http(s) address without credentials.
fn storefront_address(raw: &str) -> Option<String> {
    if raw.len() > 2048
        || !raw.contains("://")
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    if parsed.path() == "/" && parsed.query().is_none() && parsed.fragment().is_none() {
        return Some(parsed.origin().ascii_serialization());
    }
    Some(parsed.into())
}

pub async fn save_admin_store(
    tx: &mut Tx,
    mut patch: AdminStorePatch,
) -> Result<AdminStoreSettings, ecom_kernel::ports::dto::WorkflowError> {
    let current = load_admin_store(tx).await?;
    if current.lock_version != patch.lock_version {
        return Err(workflow("stale_object", "store was changed"));
    }
    for value in [
        patch.name.as_mut(),
        patch.timezone.as_mut(),
        patch.storefront_url.as_mut().and_then(Option::as_mut),
        patch.sender_email.as_mut().and_then(Option::as_mut),
        patch.support_email.as_mut().and_then(Option::as_mut),
    ]
    .into_iter()
    .flatten()
    {
        *value = value.trim().to_string();
    }
    let name = patch.name.unwrap_or(current.name);
    if name.is_empty() {
        return Err(workflow("validation_error", "name is required"));
    }
    let hold = patch
        .reservation_hold_minutes
        .unwrap_or(current.reservation_hold_minutes);
    if !(1..=1440).contains(&hold) {
        return Err(workflow(
            "validation_error",
            "reservation_hold_minutes must be 1 to 1440",
        ));
    }
    if let Some(Some(days)) = patch.return_window_days {
        if days <= 0 {
            return Err(workflow(
                "validation_error",
                "return_window_days must be greater than 0",
            ));
        }
    }
    if let Some(timezone) = patch.timezone.as_deref() {
        if timezone.is_empty() {
            return Err(workflow("validation_error", "timezone is required"));
        }
        if !valid_timezone(timezone) {
            return Err(workflow("invalid_timezone", "timezone is not a known zone"));
        }
    }
    let timezone = patch.timezone.unwrap_or(current.timezone);
    if let Some(Some(email)) = patch.sender_email.as_ref() {
        if !email.is_empty() && !valid_email(email) {
            return Err(workflow(
                "invalid_sender_email",
                "sender_email is not an email",
            ));
        }
    }
    if let Some(Some(email)) = patch.support_email.as_ref() {
        if !email.is_empty() && !valid_email(email) {
            return Err(workflow(
                "invalid_support_email",
                "support_email is not an email",
            ));
        }
    }
    let storefront_url = match patch.storefront_url {
        // A value stored before validation stays until it is changed.
        Some(Some(raw)) if Some(&raw) != current.storefront_url.as_ref() && !raw.is_empty() => {
            Some(storefront_address(&raw).ok_or_else(|| {
                ecom_kernel::ports::dto::WorkflowError::invalid(
                    "storefront_url",
                    "storefront_url must be an absolute http or https URL",
                )
            })?)
        }
        Some(value) => value,
        None => current.storefront_url,
    };
    let mut settings = serde_json::json!({
        "timezone": timezone,
        "storefront_url": storefront_url,
        "sender_email": patch.sender_email.unwrap_or(current.sender_email),
        "support_email": patch.support_email.unwrap_or(current.support_email),
        "send_customer_emails": patch.send_customer_emails.unwrap_or(current.send_customer_emails),
        "reservation_hold_minutes": hold,
    });
    if let Some(market) = patch.marketplace.as_ref() {
        apply_marketplace_patch(&mut settings, &current.marketplace, market)?;
    }
    // Keep unknown keys already stored on the row.
    let existing_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT settings::text AS settings FROM stores WHERE id = $1::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => "SELECT settings FROM stores WHERE id = ? AND deleted_at IS NULL",
    };
    if let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            sql::backend(tx.dialect()),
            existing_sql,
            [sql::uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(|e| workflow("internal_error", e.to_string()))?
    {
        if let Ok(raw) = settings_text(tx.dialect(), &row) {
            if let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(&raw) {
                if let serde_json::Value::Object(new_map) = settings {
                    for (k, v) in new_map {
                        map.insert(k, v);
                    }
                }
                settings = serde_json::Value::Object(map);
            }
        }
    }
    let settings_text_value = settings.to_string();
    let updated = match tx.dialect() {
        Dialect::Postgres => tx
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                "UPDATE stores SET name = $1, settings = $2::jsonb, lock_version = lock_version + 1, \
                 updated_at = now() WHERE id = $3::uuid AND lock_version = $4 AND deleted_at IS NULL",
                [
                    name.into(),
                    settings_text_value.into(),
                    tx.store_id().to_string().into(),
                    patch.lock_version.into(),
                ],
            ))
            .await
            .map_err(|e| workflow("internal_error", e.to_string()))?,
        Dialect::Sqlite => tx
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                "UPDATE stores SET name = ?, settings = ?, lock_version = lock_version + 1, \
                 updated_at = datetime('now') WHERE id = ? AND lock_version = ? AND deleted_at IS NULL",
                [
                    name.into(),
                    settings_text_value.into(),
                    tx.store_id().as_bytes().to_vec().into(),
                    patch.lock_version.into(),
                ],
            ))
            .await
            .map_err(|e| workflow("internal_error", e.to_string()))?,
    };
    if updated.rows_affected() != 1 {
        return Err(workflow("stale_object", "store was changed"));
    }
    if let Some(days) = patch.return_window_days {
        patch_default_market_window(tx, days).await?;
    }
    load_admin_store(tx).await
}

fn apply_marketplace_patch(
    settings: &mut serde_json::Value,
    current: &MarketplaceSettings,
    patch: &MarketplacePatch,
) -> Result<(), ecom_kernel::ports::dto::WorkflowError> {
    let mut next = current.clone();
    if let Some(value) = patch.auto_approve_sellers {
        next.auto_approve_sellers = value;
    }
    if let Some(value) = patch.auto_approve_seller_products {
        next.auto_approve_seller_products = value;
    }
    if let Some(value) = patch.default_commission_tax_rate.as_deref() {
        let rate: rust_decimal::Decimal = value
            .parse()
            .map_err(|_| workflow("validation_error", "default_commission_tax_rate is invalid"))?;
        if rate < rust_decimal::Decimal::ZERO || rate > rust_decimal::Decimal::ONE {
            return Err(workflow(
                "validation_error",
                "default_commission_tax_rate must be 0 to 1",
            ));
        }
        next.default_commission_tax_rate = rate.normalize().to_string();
    }
    if let Some(value) = patch.default_payouts_schedule_interval.as_deref() {
        if !matches!(
            value,
            "daily" | "weekly" | "biweekly" | "monthly" | "manual"
        ) {
            return Err(workflow(
                "validation_error",
                "default_payouts_schedule_interval is invalid",
            ));
        }
        next.default_payouts_schedule_interval = value.to_string();
    }
    if let Some(value) = patch.default_minimum_payout_amount.as_deref() {
        let amount: rust_decimal::Decimal = value.parse().map_err(|_| {
            workflow(
                "validation_error",
                "default_minimum_payout_amount is invalid",
            )
        })?;
        if amount < rust_decimal::Decimal::ZERO {
            return Err(workflow(
                "validation_error",
                "default_minimum_payout_amount must be at least 0",
            ));
        }
        next.default_minimum_payout_amount = amount.normalize().to_string();
    }
    if let Some(value) = patch.seller_digital_assets_enabled {
        next.seller_digital_assets_enabled = value;
    }
    if let Some(value) = patch.seller_digital_asset_content_types.clone() {
        if value.iter().any(|item| !is_content_type(item)) {
            return Err(workflow(
                "validation_error",
                "seller_digital_asset_content_types is invalid",
            ));
        }
        next.seller_digital_asset_content_types = value;
    }
    if let Some(value) = patch.review_seller_digital_asset_changes {
        next.review_seller_digital_asset_changes = value;
    }
    if let Some(value) = patch.seller_option_additions.as_deref() {
        if !matches!(value, "none" | "product" | "variant") {
            return Err(workflow(
                "validation_error",
                "seller_option_additions is invalid",
            ));
        }
        next.seller_option_additions = value.to_string();
    }
    if let serde_json::Value::Object(map) = settings {
        map.insert(
            "auto_approve_sellers".into(),
            next.auto_approve_sellers.into(),
        );
        map.insert(
            "auto_approve_seller_products".into(),
            next.auto_approve_seller_products.into(),
        );
        map.insert(
            "default_commission_tax_rate".into(),
            next.default_commission_tax_rate.into(),
        );
        map.insert(
            "default_payouts_schedule_interval".into(),
            next.default_payouts_schedule_interval.into(),
        );
        map.insert(
            "default_minimum_payout_amount".into(),
            next.default_minimum_payout_amount.into(),
        );
        map.insert(
            "seller_digital_assets_enabled".into(),
            next.seller_digital_assets_enabled.into(),
        );
        map.insert(
            "seller_digital_asset_content_types".into(),
            next.seller_digital_asset_content_types.into(),
        );
        map.insert(
            "review_seller_digital_asset_changes".into(),
            next.review_seller_digital_asset_changes.into(),
        );
        map.insert(
            "seller_option_additions".into(),
            next.seller_option_additions.into(),
        );
    }
    Ok(())
}

async fn patch_default_market_window(
    tx: &mut Tx,
    days: Option<i32>,
) -> Result<(), ecom_kernel::ports::dto::WorkflowError> {
    match tx.dialect() {
        Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "UPDATE markets SET return_window_days = $1, updated_at = now() \
                     WHERE store_id = $2::uuid AND is_default AND deleted_at IS NULL",
                    [days.into(), tx.store_id().to_string().into()],
                ))
                .await
                .map_err(|e| workflow("internal_error", e.to_string()))?;
        }
        Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "UPDATE markets SET return_window_days = ?, updated_at = datetime('now') \
                     WHERE store_id = ? AND is_default = 1 AND deleted_at IS NULL",
                    [days.into(), tx.store_id().as_bytes().to_vec().into()],
                ))
                .await
                .map_err(|e| workflow("internal_error", e.to_string()))?;
        }
    }
    Ok(())
}

pub async fn patch_market(
    tx: &mut Tx,
    id: Uuid,
    tax_inclusive: Option<bool>,
    return_window_days: Option<Option<i32>>,
) -> Result<ecom_kernel::ports::dto::MarketInfo, ecom_kernel::ports::dto::WorkflowError> {
    let current = ports::Stores.market(tx, id).await?;
    if let Some(Some(days)) = return_window_days {
        if days <= 0 {
            return Err(workflow(
                "validation_error",
                "return_window_days must be greater than 0",
            ));
        }
    }
    let tax = tax_inclusive.unwrap_or(current.tax_inclusive);
    let days = return_window_days.unwrap_or(current.return_window_days);
    match tx.dialect() {
        Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "UPDATE markets SET tax_inclusive = $1, return_window_days = $2, updated_at = now() \
                     WHERE store_id = $3::uuid AND id = $4::uuid AND deleted_at IS NULL",
                    [
                        tax.into(),
                        days.into(),
                        tx.store_id().to_string().into(),
                        id.to_string().into(),
                    ],
                ))
                .await
                .map_err(|e| workflow("internal_error", e.to_string()))?;
        }
        Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "UPDATE markets SET tax_inclusive = ?, return_window_days = ?, updated_at = datetime('now') \
                     WHERE store_id = ? AND id = ? AND deleted_at IS NULL",
                    [
                        (if tax { 1i64 } else { 0i64 }).into(),
                        days.into(),
                        tx.store_id().as_bytes().to_vec().into(),
                        id.as_bytes().to_vec().into(),
                    ],
                ))
                .await
                .map_err(|e| workflow("internal_error", e.to_string()))?;
        }
    }
    ports::Stores.market(tx, id).await
}

/// `type/subtype` or `family/*`, with no blank side and a single slash.
fn is_content_type(item: &str) -> bool {
    let item = item.trim();
    let Some((family, subtype)) = item.split_once('/') else {
        return false;
    };
    if family.is_empty() || subtype.is_empty() || subtype.contains('/') {
        return false;
    }
    let token = |part: &str| {
        part.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-' | b'_'))
    };
    token(family) && (subtype == "*" || token(subtype))
}
