//! Customer rows of CSV imports and exports.

use ecom_kernel::Tx;
use ecom_kernel::ports::CustomerPort;
use ecom_kernel::ports::dto::{CsvRow, ExportPage, NewCustomer};
use uuid::Uuid;

use crate::addresses::{self, Address, AddressInput};
use crate::sql::Res;
use crate::{Customer, CustomerPatch, Customers, create, list, lock, normalize_email, update};

fn default_address<'a>(owner: &Customer, book: &'a [Address]) -> Option<&'a Address> {
    let wanted = owner.default_shipping_address_id.or(owner.default_billing_address_id);
    book.iter().find(|a| Some(a.id) == wanted).or(book.first())
}

pub(crate) async fn import(customers: &Customers, tx: &mut Tx, row: CsvRow) -> Res<Uuid> {
    let field = |k: &str| row.get(k).map(str::to_string);
    let set = |k: &str| field(k).map(Some);
    let email = normalize_email(row.require("email")?)?;
    crate::sql::begin_write(tx, "customers").await?;
    if tx.dialect() == ecom_db::Dialect::Postgres {
        // Two imports of one email take turns, so the second updates what the first created.
        crate::sql::exec(tx, "SELECT pg_advisory_xact_lock(hashtextextended('csv-customer:' || $1::text || ':' || $2, 0))", crate::sql::args![&email]).await?;
    }
    let id = match customers.find_by_email(tx, &email).await? {
        Some(found) => {
            let patch = CustomerPatch { email: None, first_name: set("first_name"), last_name: set("last_name"), phone: set("phone") };
            update(tx, found.id, patch).await?;
            found.id
        }
        None => {
            let new = NewCustomer { email, first_name: field("first_name"), last_name: field("last_name"), phone: field("phone") };
            create(tx, &*customers.stores, new).await?
        }
    };
    let keys = ["address1", "address2", "city", "state_code", "postal_code", "country_code"];
    if keys.iter().all(|k| row.get(k).is_none()) {
        return Ok(id);
    }
    let owner = lock(tx, id).await?;
    let book = addresses::list(tx, id).await?;
    let mut input = AddressInput {
        address1: set("address1"),
        address2: set("address2"),
        city: field("city"),
        state_code: set("state_code"),
        postal_code: set("postal_code"),
        country_code: field("country_code"),
        ..Default::default()
    };
    match default_address(&owner, &book) {
        Some(current) => {
            addresses::update(tx, id, current.id, input).await?;
        }
        None => {
            input.first_name = Some(owner.first_name.clone());
            input.last_name = Some(owner.last_name.clone());
            input.phone = Some(owner.phone.clone());
            input.is_default_billing = Some(true);
            input.is_default_shipping = Some(true);
            addresses::create(tx, id, input).await?;
        }
    }
    Ok(id)
}

pub(crate) async fn export(tx: &Tx, search: &str, after: Option<Uuid>) -> Res<ExportPage> {
    let (page, next) = list(tx, search, after, 200, None).await?;
    let ids: Vec<Uuid> = page.iter().map(|c| c.id).collect();
    let mut defaults = addresses::default_values(tx, &ids).await?;
    let mut rows = Vec::with_capacity(page.len());
    for c in &page {
        let mut row = CsvRow::default();
        let mut put = |k: &str, v: Option<String>| {
            if let Some(v) = v.filter(|s| !s.is_empty()) {
                row.fields.insert(k.into(), v);
            }
        };
        put("email", Some(c.email.clone()));
        put("first_name", c.first_name.clone());
        put("last_name", c.last_name.clone());
        put("phone", c.phone.clone());
        if let Some(a) = defaults.remove(&c.id) {
            put("address1", a.address1);
            put("address2", a.address2);
            put("city", Some(a.city));
            put("state_code", a.state_code);
            put("postal_code", a.postal_code);
            put("country_code", Some(a.country_code));
        }
        rows.push(row);
    }
    Ok(ExportPage { rows, next })
}
