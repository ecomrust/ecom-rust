//! Customer profiles and addresses.

pub mod addresses;
pub mod companies;
pub mod groups;
mod csv;
mod sql;

use std::sync::Arc;

use ecom_kernel::ports::dto::{CustomerInfo, NewCustomer, WorkflowError};
use ecom_kernel::ports::{CustomerPort, OrderPort, StorePort};
use ecom_kernel::Tx;
use sea_orm::QueryResult;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use sql::{Res, args, exec, get, one};

pub fn name() -> &'static str {
    "ecom-customers"
}

const TABLE: &str = "customers";

#[derive(Clone)]
pub struct Customers {
    pub stores: Arc<dyn StorePort>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "customer was not found")
}

fn email_taken() -> WorkflowError {
    WorkflowError::invalid("email", "is already used")
}

pub(crate) fn normalize_email(email: &str) -> Res<String> {
    let email = email.trim().to_ascii_lowercase();
    let shaped = email.split_once('@').is_some_and(|(user, host)| !user.is_empty() && !host.is_empty());
    if !shaped || email.len() > 254 || email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(WorkflowError::invalid("email", "is invalid"));
    }
    Ok(email)
}

/// A trimmed optional text, with blanks stored as null.
fn text(field: &'static str, raw: Option<String>) -> Res<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(WorkflowError::invalid(field, "must be at most 255 characters"));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

async fn emit(tx: &mut Tx, action: &str, id: Uuid) -> Res<()> {
    tx.emit(&format!("customer.{action}"), &json!({"customer_id": id}).to_string())
        .await
        .map_err(sql::internal)?;
    Ok(())
}

async fn info(tx: &Tx, id: Uuid) -> Res<CustomerInfo> {
    let row = one(tx, "SELECT email FROM customers WHERE store_id = $1 AND id = $2 AND status = 'active'", args![id])
        .await?
        .ok_or_else(missing)?;
    Ok(CustomerInfo { id, email: get(&row, "email")? })
}

async fn lock_row(tx: &Tx, id: Uuid) -> Res<()> {
    sql::begin_write(tx, TABLE).await?;
    one(tx, "SELECT id FROM customers WHERE store_id = $1 AND id = $2 AND status = 'active' FOR UPDATE", args![id])
        .await?
        .ok_or_else(missing)?;
    Ok(())
}

async fn create(tx: &mut Tx, stores: &dyn StorePort, input: NewCustomer) -> Res<Uuid> {
    let email = normalize_email(&input.email)?;
    let first = text("first_name", input.first_name)?;
    let last = text("last_name", input.last_name)?;
    let phone = text("phone", input.phone)?;
    sql::begin_write(tx, TABLE).await?;
    let markets = stores.markets(tx).await?;
    let currency = markets
        .iter()
        .find(|m| m.is_default)
        .or(markets.first())
        .map(|m| m.currency.clone())
        .ok_or_else(|| sql::internal("store has no market"))?;
    let id = Uuid::now_v7();
    let inserted = exec(
        tx,
        "INSERT INTO customers (id, store_id, email, first_name, last_name, phone, status, total_spent_currency, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, 'active', $7, now(), now()) ON CONFLICT (store_id, email) DO NOTHING",
        args![id, email, first, last, phone, currency],
    )
    .await?;
    if inserted == 0 {
        return Err(email_taken());
    }
    emit(tx, "created", id).await?;
    Ok(id)
}

#[async_trait::async_trait]
impl CustomerPort for Customers {
    async fn import_customer(&self, tx: &mut Tx, row: ecom_kernel::ports::dto::CustomerImportRow) -> Res<Uuid> {
        csv::import(self, tx, row).await
    }

    async fn export_customers(&self, tx: &Tx, search: &str, after: Option<Uuid>) -> Res<ecom_kernel::ports::dto::ExportPage> {
        csv::export(tx, search, after).await
    }

    async fn customer(&self, tx: &Tx, id: Uuid) -> Res<CustomerInfo> {
        info(tx, id).await
    }

    async fn find_by_email(&self, tx: &Tx, email: &str) -> Res<Option<CustomerInfo>> {
        let Ok(email) = normalize_email(email) else { return Ok(None) };
        let row = one(tx, "SELECT id FROM customers WHERE store_id = $1 AND email = $2 AND status = 'active'", args![&email]).await?;
        row.map(|r| Ok(CustomerInfo { id: sql::id(tx, &r, "id")?, email })).transpose()
    }

    async fn register(&self, tx: &mut Tx, input: NewCustomer) -> Res<Uuid> {
        create(tx, &*self.stores, input).await
    }

    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Res<CustomerInfo> {
        lock_row(tx, id).await?;
        info(tx, id).await
    }

    async fn snapshot_address(&self, tx: &mut Tx, customer: Uuid, id: Uuid) -> Res<Uuid> {
        addresses::snapshot(tx, customer, id).await
    }

    async fn save_address(
        &self,
        tx: &mut Tx,
        owner: ecom_kernel::ports::dto::AddressOwner,
        input: ecom_kernel::ports::dto::AddressInput,
    ) -> Res<Uuid> {
        addresses::save_owner(tx, owner, input).await
    }

    async fn refresh_metrics(&self, tx: &mut Tx, orders: &dyn OrderPort, order: Uuid) -> Res<()> {
        sql::begin_write(tx, TABLE).await?;
        let Some(id) = orders.customer_of(tx, order).await? else { return Ok(()) };
        let current = match lock(tx, id).await {
            Ok(c) => c,
            Err(err) if err.code == "not_found" => return Ok(()),
            Err(err) => return Err(err),
        };
        let totals = orders.customer_totals(tx, id, &current.currency).await?;
        let spent: rust_decimal::Decimal = totals.total_spent.parse().map_err(sql::internal)?;
        ecom_db::dialect::bound_money_amount(spent, &current.currency).map_err(sql::internal)?;
        exec(
            tx,
            "UPDATE customers SET orders_count = $3, total_spent = $4, last_order_completed_at = $5 WHERE store_id = $1 AND id = $2",
            vec![id.into(), totals.orders_count.into(), spent.normalize().into(), sql::Arg::Time(totals.last_order_completed_at)],
        )
        .await?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Customer {
    pub id: Uuid,
    pub email: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub full_name: Option<String>,
    pub phone: Option<String>,
    pub default_billing_address_id: Option<Uuid>,
    pub default_shipping_address_id: Option<Uuid>,
    pub orders_count: i32,
    pub total_spent: String,
    pub currency: String,
    pub last_order_completed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn full_name(first: &Option<String>, last: &Option<String>) -> Option<String> {
    let name = [first.as_deref(), last.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

fn customer_select(tx: &Tx) -> String {
    format!(
        "SELECT id, email, first_name, last_name, phone, default_billing_address_id, default_shipping_address_id, \
         orders_count, total_spent, total_spent_currency, {}, {}, {} FROM customers WHERE store_id = $1 AND status = 'active'",
        sql::stamp(tx, "last_order_completed_at"),
        sql::stamp(tx, "created_at"),
        sql::stamp(tx, "updated_at"),
    )
}

fn customer(tx: &Tx, row: &QueryResult) -> Res<Customer> {
    let first_name = get(row, "first_name")?;
    let last_name = get(row, "last_name")?;
    let currency: String = get(row, "total_spent_currency")?;
    let code = ecom_types::CurrencyCode::parse(&currency).map_err(sql::internal)?;
    let mut spent = sql::money(tx, row, "total_spent")?.normalize();
    spent.rescale(code.exponent());
    Ok(Customer {
        id: sql::id(tx, row, "id")?,
        email: get(row, "email")?,
        full_name: full_name(&first_name, &last_name),
        first_name,
        last_name,
        phone: get(row, "phone")?,
        default_billing_address_id: sql::opt_id(tx, row, "default_billing_address_id")?,
        default_shipping_address_id: sql::opt_id(tx, row, "default_shipping_address_id")?,
        orders_count: get(row, "orders_count")?,
        total_spent: spent.to_string(),
        currency,
        last_order_completed_at: get(row, "last_order_completed_at")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

pub async fn show(tx: &Tx, id: Uuid) -> Res<Customer> {
    let row = one(tx, &format!("{} AND id = $2", customer_select(tx)), args![id]).await?.ok_or_else(missing)?;
    customer(tx, &row)
}

pub async fn lock(tx: &Tx, id: Uuid) -> Res<Customer> {
    lock_row(tx, id).await?;
    show(tx, id).await
}

/// A change to a profile. `Some(None)` clears a field.
#[derive(Default)]
pub struct CustomerPatch {
    pub email: Option<String>,
    pub first_name: Option<Option<String>>,
    pub last_name: Option<Option<String>>,
    pub phone: Option<Option<String>>,
}

fn patched(field: &'static str, patch: Option<Option<String>>, current: &Option<String>) -> Res<Option<String>> {
    match patch {
        Some(value) => text(field, value),
        None => Ok(current.clone()),
    }
}

/// Apply `patch` and report whether the email changed.
pub async fn update(tx: &mut Tx, id: Uuid, patch: CustomerPatch) -> Res<(Customer, bool)> {
    let current = lock(tx, id).await?;
    let email = match &patch.email {
        Some(raw) => normalize_email(raw)?,
        None => current.email.clone(),
    };
    let first = patched("first_name", patch.first_name, &current.first_name)?;
    let last = patched("last_name", patch.last_name, &current.last_name)?;
    let phone = patched("phone", patch.phone, &current.phone)?;
    let moved = email != current.email;
    if moved && one(tx, "SELECT id FROM customers WHERE store_id = $1 AND email = $2", args![&email]).await?.is_some() {
        return Err(email_taken());
    }
    exec(
        tx,
        "UPDATE customers SET email = $3, first_name = $4, last_name = $5, phone = $6, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, email, first, last, phone],
    )
    .await
    .map_err(|err| if moved && err.message.to_lowercase().contains("unique") { email_taken() } else { err })?;
    emit(tx, "updated", id).await?;
    if moved {
        emit(tx, "email_changed", id).await?;
    }
    Ok((show(tx, id).await?, moved))
}

/// Customers newest first, matching `search` on email, name, or phone.
pub async fn list(
    tx: &Tx,
    search: &str,
    cursor: Option<Uuid>,
    limit: i32,
    group: Option<Uuid>,
) -> Res<(Vec<Customer>, Option<Uuid>)> {
    let search = search.trim();
    if search.chars().count() > 256 || search.contains('\0') {
        return Err(WorkflowError::invalid("search", "is longer than 256 characters"));
    }
    let mut select = customer_select(tx);
    let mut binds: Vec<sql::Arg> = Vec::new();
    if !search.is_empty() {
        let escaped = search.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        binds.push(format!("%{escaped}%").into());
        select.push_str(&format!(
            " AND (lower(email) LIKE lower(${}) ESCAPE '!' \
             OR lower(COALESCE(first_name, '') || ' ' || COALESCE(last_name, '')) LIKE lower(${}) ESCAPE '!' \
             OR lower(phone) LIKE lower(${}) ESCAPE '!')",
            binds.len() + 1,
            binds.len() + 1,
            binds.len() + 1
        ));
    }
    if let Some(group) = group {
        binds.push(group.into());
        select.push_str(&format!(
            " AND id IN (SELECT customer_id FROM customer_group_members WHERE store_id = $1 AND customer_group_id = ${})",
            binds.len() + 1
        ));
    }
    if let Some(cursor) = cursor {
        binds.push(cursor.into());
        select.push_str(&format!(" AND id < ${}", binds.len() + 1));
    }
    select.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
    let mut data = sql::all(tx, &select, binds).await?.iter().map(|r| customer(tx, r)).collect::<Res<Vec<_>>>()?;
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next = if more { data.last().map(|c| c.id) } else { None };
    Ok((data, next))
}

/// Delete a customer without orders. The caller erases the customer's identity rows in `tx`.
pub async fn delete(tx: &mut Tx, ports: &ecom_kernel::Ports, id: Uuid) -> Res<()> {
    sql::begin_write(tx, TABLE).await?;
    // Carts are locked before the customer, as checkout does.
    ports.cart.detach_customer(tx, id).await?;
    lock_row(tx, id).await?;
    // A cart attached while this waited for the customer lock needs another pass.
    if ports.cart.has_customer_carts(tx, id).await? {
        return Err(WorkflowError::new("conflict", "a cart was attached to this customer"));
    }
    if ports.order.has_customer_orders(tx, id).await? {
        return Err(WorkflowError::new("customer_has_orders", "customer has orders"));
    }
    ports.pricing.remove_customer_records(tx, id).await?;
    exec(tx, "DELETE FROM addresses WHERE store_id = $1 AND customer_id = $2", args![id]).await?;
    exec(tx, "DELETE FROM customers WHERE store_id = $1 AND id = $2", args![id]).await?;
    emit(tx, "deleted", id).await
}

/// The customers among `ids` that `delete` would refuse.
pub async fn undeletable(tx: &Tx, ports: &ecom_kernel::Ports, ids: &[Uuid]) -> Res<std::collections::HashSet<Uuid>> {
    let mut held = ports.order.customers_with_orders(tx, ids).await?;
    let rest: Vec<Uuid> = ids.iter().copied().filter(|id| !held.contains(id)).collect();
    held.extend(ports.cart.live_checkouts(tx, &rest).await?);
    Ok(held)
}
