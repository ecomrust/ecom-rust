pub mod channels;
mod ports;
mod sql;

pub use channels::{resolve_channel, ChannelError, ChannelRef};
pub use ports::Stores;

use ecom_db::Dialect;
use ecom_kernel::Tx;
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
        return Err(StoreError("store id must match the tenant transaction".into()));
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

    tx.emit("store.created", &format!("{{\"store_id\":\"{}\"}}", input.id))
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

fn default_currency(country: &str) -> &'static str {
    match country {
        "US" => "USD",
        "GB" => "GBP",
        "CA" => "CAD",
        "AU" => "AUD",
        "JP" => "JPY",
        _ => "EUR",
    }
}

fn default_locale(country: &str) -> &'static str {
    match country {
        "US" | "GB" | "CA" | "AU" => "en",
        "JP" => "ja",
        "DE" => "de",
        "FR" => "fr",
        _ => "en",
    }
}

fn country_name(country: &str) -> String {
    match country {
        "US" => "United States".into(),
        "GB" => "United Kingdom".into(),
        _ => country.to_string(),
    }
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
