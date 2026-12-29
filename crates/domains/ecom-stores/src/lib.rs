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

#[derive(Debug, Clone)]
pub struct StoreContext {
    pub name: String,
    pub content_locale: String,
    pub default_currency: String,
    pub default_country: String,
    pub currencies: Vec<String>,
    pub locales: Vec<String>,
}

/// The store's identity and the currencies and locales its markets offer.
pub async fn store_context(tx: &Tx) -> Result<Option<StoreContext>, StoreError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT s.name, s.content_locale, m.currency::text AS currency, m.default_locale, \
             m.default_country_code FROM stores s JOIN markets m ON m.store_id = s.id \
             WHERE s.id = $1::uuid AND s.deleted_at IS NULL AND m.deleted_at IS NULL \
             ORDER BY m.is_default DESC, m.position"
        }
        Dialect::Sqlite => {
            "SELECT s.name, s.content_locale, m.currency, m.default_locale, \
             m.default_country_code FROM stores s JOIN markets m ON m.store_id = s.id \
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
