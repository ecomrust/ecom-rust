use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    Sqlite,
}

static PROCESS_DIALECT: OnceLock<Dialect> = OnceLock::new();

impl Dialect {
    pub fn from_url(url: &str) -> Result<Self, String> {
        let url = url.trim();
        if url.starts_with("sqlite:") {
            Ok(Self::Sqlite)
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Ok(Self::Postgres)
        } else {
            Err(format!("unsupported database URL dialect: {url}"))
        }
    }

    pub fn is_sqlite_url(url: &str) -> bool {
        matches!(Self::from_url(url), Ok(Self::Sqlite))
    }
}

pub fn lock_process_dialect(dialect: Dialect) -> Result<(), String> {
    match PROCESS_DIALECT.get() {
        Some(existing) if *existing != dialect => Err("one process uses one dialect".into()),
        Some(_) => Ok(()),
        None => {
            let _ = PROCESS_DIALECT.set(dialect);
            Ok(())
        }
    }
}

pub fn process_dialect() -> Option<Dialect> {
    PROCESS_DIALECT.get().copied()
}

pub const SQLITE_PRAGMAS: &[&str] = &[
    "PRAGMA journal_mode=WAL;",
    "PRAGMA foreign_keys=ON;",
    "PRAGMA busy_timeout=5000;",
    "PRAGMA synchronous=NORMAL;",
];

/// Bound a stored amount with [`Money`], not decimal scale alone.
/// Price writes still own their binds; the pricing slice should call this before store.
pub fn bound_money_amount(amount: Decimal, currency: &str) -> Result<Money, String> {
    let currency = CurrencyCode::parse(currency).map_err(|err| err.to_string())?;
    Money::new(amount, currency).map_err(|err| err.to_string())
}

#[cfg(test)]
mod money_bound_tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn bound_money_amount_rejects_overflow_and_unknown_currency() {
        let ok = bound_money_amount(Decimal::from_str("12.50").unwrap(), "USD").unwrap();
        assert_eq!(ok.amount, Decimal::from_str("12.50").unwrap());
        assert!(
            bound_money_amount(Decimal::from_str("922337203685477.5808").unwrap(), "USD").is_err()
        );
        assert!(bound_money_amount(Decimal::from_str("1.00").unwrap(), "ZZZ").is_err());
    }
}

/// Entity column type for scaled decimals. Scale 4 is money storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbDecimal<const SCALE: u32>(pub Decimal);

impl<const SCALE: u32> DbDecimal<SCALE> {
    pub fn new(value: Decimal) -> Result<Self, String> {
        if value.scale() > SCALE {
            return Err("too_many_decimals".into());
        }
        Ok(Self(value))
    }

    pub fn sqlite_integer(self) -> Result<i64, String> {
        let factor = Decimal::from(10i64.pow(SCALE));
        let scaled = (self.0 * factor).round();
        scaled
            .to_string()
            .parse::<i64>()
            .or_else(|_| {
                scaled
                    .trunc()
                    .to_string()
                    .parse::<i64>()
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| e.to_string())
    }

    pub fn from_sqlite_integer(value: i64) -> Self {
        Self(Decimal::new(value, SCALE))
    }
}

pub fn money_amount_column(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "numeric(19,4)",
        Dialect::Sqlite => "INTEGER",
    }
}

pub fn money_currency_column(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "char(3)",
        Dialect::Sqlite => "TEXT CHECK (length(currency) = 3)",
    }
}

/// SQL expression rendering a timestamp column as an RFC 3339 UTC string.
pub fn rfc3339_expr(dialect: Dialect, column: &str) -> String {
    match dialect {
        Dialect::Postgres => {
            format!("to_char({column} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')")
        }
        Dialect::Sqlite => format!("strftime('%Y-%m-%dT%H:%M:%fZ', {column})"),
    }
}

/// Column type for tax rate fractions stored as `DbDecimal<5>`.
pub fn rate_column(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "numeric(8,5)",
        Dialect::Sqlite => "INTEGER",
    }
}
