//! A customer's saved addresses.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use sea_orm::QueryResult;
use serde::Serialize;
use uuid::Uuid;

use crate::sql::{self, Arg, Res, all, args, exec, get, one};
use crate::{Customer, lock, show, text};

/// Saved addresses one customer may keep.
const MAX_ADDRESSES: usize = 100;

const FIELDS: &str = "label, first_name, last_name, company, address1, address2, city, postal_code, country_code, state_code, state_name, phone";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AddressValue {
    pub label: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub company: Option<String>,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: String,
    pub postal_code: Option<String>,
    pub country_code: String,
    pub state_code: Option<String>,
    pub state_name: Option<String>,
    pub phone: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Address {
    pub id: Uuid,
    #[serde(flatten)]
    pub value: AddressValue,
    pub is_default_billing: bool,
    pub is_default_shipping: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Address fields to set. `Some(None)` clears an optional field.
#[derive(Default)]
pub struct AddressInput {
    pub label: Option<Option<String>>,
    pub first_name: Option<Option<String>>,
    pub last_name: Option<Option<String>>,
    pub company: Option<Option<String>>,
    pub address1: Option<Option<String>>,
    pub address2: Option<Option<String>>,
    pub city: Option<String>,
    pub postal_code: Option<Option<String>>,
    pub country_code: Option<String>,
    pub state_code: Option<Option<String>>,
    pub state_name: Option<Option<String>>,
    pub phone: Option<Option<String>>,
    pub is_default_billing: Option<bool>,
    pub is_default_shipping: Option<bool>,
}

/// The default address of each customer, preferring the default shipping address.
pub async fn default_values(
    tx: &Tx,
    customers: &[Uuid],
) -> Res<std::collections::HashMap<Uuid, AddressValue>> {
    let mut out = std::collections::HashMap::new();
    for chunk in customers.chunks(500) {
        let list = (2..chunk.len() + 2)
            .map(|n| format!("${n}"))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = all(
            tx,
            &format!(
                "SELECT a.customer_id, c.default_shipping_address_id, c.default_billing_address_id, a.id, a.label, a.first_name, a.last_name, a.company, a.address1, a.address2, a.city, a.postal_code, a.country_code, a.state_code, a.state_name, a.phone FROM addresses a \
                 JOIN customers c ON c.store_id = a.store_id AND c.id = a.customer_id \
                 WHERE a.store_id = $1 AND a.owner_type = 'customer' AND a.deleted_at IS NULL AND a.customer_id IN ({list}) \
                 ORDER BY a.id DESC"
            ),
            chunk.iter().map(|id| Arg::from(*id)).collect(),
        )
        .await?;
        let mut rank = std::collections::HashMap::new();
        for row in &rows {
            let customer = sql::id(tx, row, "customer_id")?;
            let id = sql::id(tx, row, "id")?;
            let wanted = sql::opt_id(tx, row, "default_shipping_address_id")?.or(sql::opt_id(
                tx,
                row,
                "default_billing_address_id",
            )?);
            // Rows come newest first, so the first row kept is the newest address.
            let score = if Some(id) == wanted { 0 } else { 1 };
            if rank.get(&customer).is_none_or(|kept| score < *kept) {
                rank.insert(customer, score);
                out.insert(customer, value(row)?);
            }
        }
    }
    Ok(out)
}

fn value(row: &QueryResult) -> Res<AddressValue> {
    Ok(AddressValue {
        label: get(row, "label")?,
        first_name: get(row, "first_name")?,
        last_name: get(row, "last_name")?,
        company: get(row, "company")?,
        address1: get(row, "address1")?,
        address2: get(row, "address2")?,
        city: get(row, "city")?,
        postal_code: get(row, "postal_code")?,
        country_code: get(row, "country_code")?,
        state_code: get(row, "state_code")?,
        state_name: get(row, "state_name")?,
        phone: get(row, "phone")?,
    })
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "address was not found")
}

fn select(tx: &Tx) -> String {
    format!(
        "SELECT id, {FIELDS}, {}, {} FROM addresses WHERE store_id = $1 AND owner_type = 'customer' \
         AND customer_id = $2 AND deleted_at IS NULL",
        sql::stamp(tx, "created_at"),
        sql::stamp(tx, "updated_at"),
    )
}

fn read(tx: &Tx, owner: &Customer, row: &QueryResult) -> Res<Address> {
    let id = sql::id(tx, row, "id")?;
    Ok(Address {
        id,
        value: AddressValue {
            label: get(row, "label")?,
            first_name: get(row, "first_name")?,
            last_name: get(row, "last_name")?,
            company: get(row, "company")?,
            address1: get(row, "address1")?,
            address2: get(row, "address2")?,
            city: get(row, "city")?,
            postal_code: get(row, "postal_code")?,
            country_code: get(row, "country_code")?,
            state_code: get(row, "state_code")?,
            state_name: get(row, "state_name")?,
            phone: get(row, "phone")?,
        },
        is_default_billing: owner.default_billing_address_id == Some(id),
        is_default_shipping: owner.default_shipping_address_id == Some(id),
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

async fn book(tx: &Tx, owner: &Customer) -> Res<Vec<Address>> {
    all(
        tx,
        &format!("{} ORDER BY id DESC", select(tx)),
        args![owner.id],
    )
    .await?
    .iter()
    .map(|r| read(tx, owner, r))
    .collect()
}

async fn entry(tx: &Tx, owner: &Customer, id: Uuid) -> Res<Address> {
    let row = one(
        tx,
        &format!("{} AND id = $3", select(tx)),
        args![owner.id, id],
    )
    .await?
    .ok_or_else(missing)?;
    read(tx, owner, &row)
}

pub async fn list(tx: &Tx, customer: Uuid) -> Res<Vec<Address>> {
    book(tx, &show(tx, customer).await?).await
}

pub async fn get_one(tx: &Tx, customer: Uuid, id: Uuid) -> Res<Address> {
    entry(tx, &show(tx, customer).await?, id).await
}

fn merged(mut v: AddressValue, input: &AddressInput) -> Res<AddressValue> {
    let set = |field, slot: &mut Option<String>, value: &Option<Option<String>>| -> Res<()> {
        if let Some(value) = value {
            *slot = text(field, value.clone())?;
        }
        Ok(())
    };
    if let Some(country) = &input.country_code {
        let country = country.trim().to_ascii_uppercase();
        if country != v.country_code {
            v.state_code = None;
            v.state_name = None;
        }
        v.country_code = country;
    }
    set("label", &mut v.label, &input.label)?;
    set("first_name", &mut v.first_name, &input.first_name)?;
    set("last_name", &mut v.last_name, &input.last_name)?;
    set("company", &mut v.company, &input.company)?;
    set("address1", &mut v.address1, &input.address1)?;
    set("address2", &mut v.address2, &input.address2)?;
    set("postal_code", &mut v.postal_code, &input.postal_code)?;
    set("state_code", &mut v.state_code, &input.state_code)?;
    set("state_name", &mut v.state_name, &input.state_name)?;
    set("phone", &mut v.phone, &input.phone)?;
    if let Some(city) = &input.city {
        v.city = text("city", Some(city.clone()))?.unwrap_or_default();
    }
    for (field, value) in [
        ("first_name", &v.first_name),
        ("last_name", &v.last_name),
        ("address1", &v.address1),
    ] {
        if value.is_none() {
            return Err(WorkflowError::invalid(field, "is required"));
        }
    }
    if v.city.is_empty() {
        return Err(WorkflowError::invalid("city", "is required"));
    }
    if v.country_code.len() != 2 || !v.country_code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(WorkflowError::invalid(
            "country_code",
            "must be a two-letter country code",
        ));
    }
    Ok(v)
}

fn binds(id: Uuid, v: &AddressValue) -> Vec<Arg> {
    args![
        id,
        &v.label,
        &v.first_name,
        &v.last_name,
        &v.company,
        &v.address1,
        &v.address2,
        &v.city,
        &v.postal_code,
        &v.country_code,
        &v.state_code,
        &v.state_name,
        &v.phone,
    ]
}

fn check_label(book: &[Address], id: Option<Uuid>, v: &AddressValue) -> Res<()> {
    let Some(label) = v.label.as_ref().map(|l| l.to_lowercase()) else {
        return Ok(());
    };
    let taken = book.iter().any(|a| {
        Some(a.id) != id
            && a.value
                .label
                .as_ref()
                .is_some_and(|l| l.to_lowercase() == label)
    });
    if taken {
        Err(WorkflowError::new(
            "label_taken",
            "another address uses this label",
        ))
    } else {
        Ok(())
    }
}

async fn defaults(
    tx: &Tx,
    owner: &Customer,
    id: Uuid,
    billing: Option<bool>,
    shipping: Option<bool>,
) -> Res<()> {
    let slot = |current: Option<Uuid>, flag: Option<bool>| match flag {
        Some(true) => Some(id),
        Some(false) if current == Some(id) => None,
        _ => current,
    };
    let billing = slot(owner.default_billing_address_id, billing);
    let shipping = slot(owner.default_shipping_address_id, shipping);
    if (billing, shipping)
        != (
            owner.default_billing_address_id,
            owner.default_shipping_address_id,
        )
    {
        set_defaults(tx, owner.id, billing, shipping).await?;
    }
    Ok(())
}

async fn set_defaults(
    tx: &Tx,
    customer: Uuid,
    billing: Option<Uuid>,
    shipping: Option<Uuid>,
) -> Res<()> {
    exec(
        tx,
        "UPDATE customers SET default_billing_address_id = $3, default_shipping_address_id = $4, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![customer, billing, shipping],
    )
    .await?;
    Ok(())
}

pub async fn create(tx: &mut Tx, customer: Uuid, input: AddressInput) -> Res<Address> {
    let owner = lock(tx, customer).await?;
    let value = merged(AddressValue::default(), &input)?;
    let book = book(tx, &owner).await?;
    if let Some(same) = book.iter().find(|a| a.value == value) {
        defaults(
            tx,
            &owner,
            same.id,
            input.is_default_billing,
            input.is_default_shipping,
        )
        .await?;
        return get_one(tx, customer, same.id).await;
    }
    check_label(&book, None, &value)?;
    if book.len() >= MAX_ADDRESSES {
        return Err(WorkflowError::invalid(
            "addresses",
            "too many saved addresses",
        ));
    }
    let id = Uuid::now_v7();
    let mut values = binds(id, &value);
    values.push(customer.into());
    exec(
        tx,
        &format!(
            "INSERT INTO addresses (id, store_id, owner_type, customer_id, {FIELDS}, created_at, updated_at) \
             VALUES ($2, $1, 'customer', $15, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, now(), now())"
        ),
        values,
    )
    .await?;
    let first = book.is_empty().then_some(true);
    defaults(
        tx,
        &owner,
        id,
        first.or(input.is_default_billing),
        first.or(input.is_default_shipping),
    )
    .await?;
    get_one(tx, customer, id).await
}

pub async fn update(tx: &mut Tx, customer: Uuid, id: Uuid, input: AddressInput) -> Res<Address> {
    let owner = lock(tx, customer).await?;
    let book = book(tx, &owner).await?;
    let current = book.iter().find(|a| a.id == id).ok_or_else(missing)?;
    let value = merged(current.value.clone(), &input)?;
    check_label(&book, Some(id), &value)?;
    let sets: Vec<String> = FIELDS
        .split(", ")
        .enumerate()
        .map(|(i, f)| format!("{f} = ${}", i + 3))
        .collect();
    // Purchases hold snapshots, so a saved address is edited in place.
    exec(
        tx,
        &format!(
            "UPDATE addresses SET {}, updated_at = now() WHERE store_id = $1 AND id = $2",
            sets.join(", ")
        ),
        binds(id, &value),
    )
    .await?;
    defaults(
        tx,
        &owner,
        id,
        input.is_default_billing,
        input.is_default_shipping,
    )
    .await?;
    get_one(tx, customer, id).await
}

pub async fn delete(tx: &mut Tx, customer: Uuid, id: Uuid) -> Res<()> {
    let owner = lock(tx, customer).await?;
    let book = book(tx, &owner).await?;
    if !book.iter().any(|a| a.id == id) {
        return Err(missing());
    }
    exec(tx, "UPDATE addresses SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    let next = book.iter().find(|a| a.id != id).map(|a| a.id);
    let slot = |current: Option<Uuid>| if current == Some(id) { next } else { current };
    let (billing, shipping) = (
        slot(owner.default_billing_address_id),
        slot(owner.default_shipping_address_id),
    );
    if (billing, shipping)
        != (
            owner.default_billing_address_id,
            owner.default_shipping_address_id,
        )
    {
        set_defaults(tx, customer, billing, shipping).await?;
    }
    Ok(())
}

pub(crate) async fn snapshot(tx: &mut Tx, customer: Uuid, id: Uuid) -> Res<Uuid> {
    let copy = Uuid::now_v7();
    let cols = "first_name, last_name, company, address1, address2, city, postal_code, country_code, state_code, state_name, phone, alternative_phone";
    let copied = exec(
        tx,
        &format!(
            "INSERT INTO addresses (id, store_id, owner_type, {cols}, created_at, updated_at) \
             SELECT $4, store_id, 'none', {cols}, now(), now() FROM addresses \
             WHERE store_id = $1 AND customer_id = $2 AND id = $3 AND owner_type = 'customer' AND deleted_at IS NULL"
        ),
        args![customer, id, copy],
    )
    .await?;
    if copied == 0 {
        return Err(missing());
    }
    Ok(copy)
}

/// Save a billing address owned by a seller.
pub async fn save_owner(
    tx: &mut Tx,
    owner: ecom_kernel::ports::dto::AddressOwner,
    input: ecom_kernel::ports::dto::AddressInput,
) -> Res<Uuid> {
    let ecom_kernel::ports::dto::AddressOwner::Seller(seller) = owner else {
        return Err(WorkflowError::invalid(
            "owner",
            "only seller addresses are saved here",
        ));
    };
    sql::begin_write(tx, "addresses").await?;
    let city = input.city.trim().to_string();
    let country = input.country_code.trim().to_ascii_uppercase();
    if city.is_empty() {
        return Err(WorkflowError::invalid("city", "is required"));
    }
    if country.len() != 2 {
        return Err(WorkflowError::invalid(
            "country_code",
            "must be a two-letter country code",
        ));
    }
    let existing = one(
        tx,
        "SELECT id FROM addresses WHERE store_id = $1 AND owner_type = 'seller' AND seller_id = $2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
        args![seller],
    )
    .await?;
    if let Some(row) = existing {
        let id = sql::id(tx, &row, "id")?;
        exec(
            tx,
            "UPDATE addresses SET label = $3, first_name = $4, last_name = $5, company = $6, address1 = $7, address2 = $8, city = $9, postal_code = $10, country_code = $11, state_code = $12, state_name = $13, phone = $14, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![
                id,
                input.label,
                input.first_name,
                input.last_name,
                input.company,
                input.address1,
                input.address2,
                city,
                input.postal_code,
                country,
                input.state_code,
                input.state_name,
                input.phone,
            ],
        )
        .await?;
        return Ok(id);
    }
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO addresses (id, store_id, owner_type, seller_id, label, first_name, last_name, company, address1, address2, city, postal_code, country_code, state_code, state_name, phone, created_at, updated_at) \
         VALUES ($2, $1, 'seller', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, now(), now())",
        args![
            id,
            seller,
            input.label,
            input.first_name,
            input.last_name,
            input.company,
            input.address1,
            input.address2,
            city,
            input.postal_code,
            country,
            input.state_code,
            input.state_name,
            input.phone,
        ],
    )
    .await?;
    Ok(id)
}
