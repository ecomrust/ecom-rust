//! Channel storefront access and trade membership.

use ecom_db::Dialect;
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorefrontAccess {
    Public,
    PricesHidden,
    LoginRequired,
}

impl StorefrontAccess {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "prices_hidden" => Self::PricesHidden,
            "login_required" => Self::LoginRequired,
            _ => Self::Public,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::PricesHidden => "prices_hidden",
            Self::LoginRequired => "login_required",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChannelGate {
    pub kind: String,
    pub access: StorefrontAccess,
}

pub async fn load_gate(tx: &Tx, channel: Uuid) -> Result<ChannelGate, String> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT c.kind, c.settings::text AS settings, s.settings::text AS store_settings \
             FROM channels c JOIN stores s ON s.id = c.store_id \
             WHERE c.store_id = $1::uuid AND c.id = $2::uuid AND c.deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT c.kind, c.settings AS settings, s.settings AS store_settings \
             FROM channels c JOIN stores s ON s.id = c.store_id \
             WHERE c.store_id = ? AND c.id = ? AND c.deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), channel)],
        ))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "channel was not found".to_string())?;
    let kind: String = row.try_get("", "kind").map_err(|e| e.to_string())?;
    let channel_settings = json_text(&row, "settings")?;
    let store_settings = json_text(&row, "store_settings")?;
    let access = access_of(&channel_settings).unwrap_or_else(|| {
        access_of(&store_settings).unwrap_or(StorefrontAccess::Public)
    });
    Ok(ChannelGate { kind, access })
}

/// True when the customer has a company membership or belongs to a trade group on the channel.
pub async fn trade_access(tx: &Tx, channel: Uuid, customer: Uuid) -> Result<bool, String> {
    if exists(
        tx,
        match tx.dialect() {
            Dialect::Postgres => {
                "SELECT 1 AS hit FROM role_assignments \
                 WHERE store_id = $1::uuid AND customer_id = $2::uuid AND company_id IS NOT NULL LIMIT 1"
            }
            Dialect::Sqlite => {
                "SELECT 1 AS hit FROM role_assignments \
                 WHERE store_id = ? AND customer_id = ? AND company_id IS NOT NULL LIMIT 1"
            }
        },
        &[uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), customer)],
    )
    .await?
    {
        return Ok(true);
    }
    exists(
        tx,
        match tx.dialect() {
            Dialect::Postgres => {
                "SELECT 1 AS hit FROM channel_customer_groups g \
                 JOIN customer_group_members m \
                   ON m.store_id = g.store_id AND m.customer_group_id = g.customer_group_id \
                 WHERE g.store_id = $1::uuid AND g.channel_id = $2::uuid AND m.customer_id = $3::uuid \
                 LIMIT 1"
            }
            Dialect::Sqlite => {
                "SELECT 1 AS hit FROM channel_customer_groups g \
                 JOIN customer_group_members m \
                   ON m.store_id = g.store_id AND m.customer_group_id = g.customer_group_id \
                 WHERE g.store_id = ? AND g.channel_id = ? AND m.customer_id = ? \
                 LIMIT 1"
            }
        },
        &[
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), channel),
            uuid_val(tx.dialect(), customer),
        ],
    )
    .await
}

fn access_of(raw: &str) -> Option<StorefrontAccess> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("storefront_access")
        .and_then(|item| item.as_str())
        .map(StorefrontAccess::parse)
}

async fn exists(tx: &Tx, sql: &str, args: &[sea_orm::Value]) -> Result<bool, String> {
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            args.to_vec(),
        ))
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.is_some())
}

fn json_text(row: &sea_orm::QueryResult, col: &str) -> Result<String, String> {
    if let Ok(text) = row.try_get::<String>("", col) {
        return Ok(text);
    }
    row.try_get::<serde_json::Value>("", col)
        .map(|value| value.to_string())
        .map_err(|e| e.to_string())
}

fn backend(dialect: Dialect) -> DatabaseBackend {
    match dialect {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        Dialect::Postgres => id.to_string().into(),
        Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}
