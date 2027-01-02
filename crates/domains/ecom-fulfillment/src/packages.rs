use ecom_kernel::Tx;
use ecom_kernel::ports::dto::PackageTypeInfo;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::sql::{self, Result};

fn positive(value: Option<Decimal>) -> bool {
    value.is_some_and(|n| n > Decimal::ZERO)
}

fn measure(tx: &Tx, row: &sea_orm::QueryResult, col: &str) -> Result<Option<Decimal>> {
    if let Ok(value) = row.try_get::<Option<Decimal>>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<Option<f64>>("", col) {
        return Ok(value.and_then(|n| Decimal::try_from(n).ok()));
    }
    if let Ok(value) = row.try_get::<Option<i64>>("", col) {
        return Ok(value.map(Decimal::from));
    }
    if let Ok(value) = row.try_get::<Option<i32>>("", col) {
        return Ok(value.map(Decimal::from));
    }
    if let Ok(value) = row.try_get::<Option<String>>("", col) {
        return Ok(value.and_then(|raw| raw.parse().ok()));
    }
    let _ = tx;
    Ok(None)
}

pub async fn default_package_type(
    tx: &Tx,
    seller: Option<Uuid>,
) -> Result<Option<PackageTypeInfo>> {
    let row = match seller {
        Some(seller) => {
            sql::one(
                tx,
                "SELECT id, seller_id, name, is_default, length, width, height, weight FROM package_types WHERE store_id = $1 AND seller_id = $2 AND is_default = $3 LIMIT 1",
                vec![seller.into(), true.into()],
            )
            .await?
        }
        None => {
            sql::one(
                tx,
                "SELECT id, seller_id, name, is_default, length, width, height, weight FROM package_types WHERE store_id = $1 AND seller_id IS NULL AND is_default = $2 LIMIT 1",
                vec![true.into()],
            )
            .await?
        }
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let ready = positive(measure(tx, &row, "length")?)
        && positive(measure(tx, &row, "width")?)
        && positive(measure(tx, &row, "height")?)
        && positive(measure(tx, &row, "weight")?);
    if !ready {
        return Ok(None);
    }
    Ok(Some(PackageTypeInfo {
        id: sql::id(&row, "id")?,
        seller_id: sql::opt_id(&row, "seller_id")?,
        name: sql::text(&row, "name")?,
        is_default: sql::flag(&row, "is_default")?,
    }))
}

pub async fn ensure_default_package(tx: &mut Tx, seller: Option<Uuid>) -> Result<()> {
    if default_package_type(tx, seller).await?.is_some() {
        return Ok(());
    }
    let existing = match seller {
        Some(seller) => {
            sql::one(
                tx,
                "SELECT id FROM package_types WHERE store_id = $1 AND seller_id = $2 AND is_default = $3 LIMIT 1",
                vec![seller.into(), true.into()],
            )
            .await?
        }
        None => {
            sql::one(
                tx,
                "SELECT id FROM package_types WHERE store_id = $1 AND seller_id IS NULL AND is_default = $2 LIMIT 1",
                vec![true.into()],
            )
            .await?
        }
    };
    if existing.is_some() {
        return Ok(());
    }
    let name = match seller {
        Some(_) => "Seller default",
        None => "Default",
    };
    sql::exec(
        tx,
        "INSERT INTO package_types (id, store_id, seller_id, name, kind, length, width, height, dimensions_unit, weight, weight_unit, is_default, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'box', CAST($5 AS numeric), CAST($5 AS numeric), CAST($5 AS numeric), 'cm', CAST($6 AS numeric), 'kg', $7, '{}', now(), now())",
        vec![
            Uuid::now_v7().into(),
            seller.into(),
            name.into(),
            "10".into(),
            "1".into(),
            true.into(),
        ],
    )
    .await?;
    Ok(())
}
