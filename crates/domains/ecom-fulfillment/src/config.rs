//! Delivery profiles, zones, and methods.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_types::{CurrencyCode, Money};
use sea_orm::QueryResult;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::sql::{self, Result, all, exec, one};

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub is_default: bool,
}

#[derive(Clone, Debug)]
pub struct Zone {
    pub id: Uuid,
    pub delivery_profile_id: Uuid,
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ZoneInput {
    pub name: Option<String>,
    pub members: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct Method {
    pub id: Uuid,
    pub name: String,
    pub code: Option<String>,
    pub is_default: bool,
    pub active: bool,
    pub storefront_visible: bool,
    pub fulfillment_type: String,
    pub delivery_profile_id: Option<Uuid>,
    pub delivery_zone_id: Option<Uuid>,
    pub calculator_kind: String,
    pub calculator_config: Value,
    pub transit_min: Option<i32>,
    pub transit_max: Option<i32>,
    /// Where shoppers may pick up orders of a pickup method.
    pub stock_location_ids: Vec<Uuid>,
}

impl Method {
    /// The configured amount in `currency`; an empty config costs nothing.
    pub fn amount_in(&self, currency: &str) -> Option<String> {
        let code = CurrencyCode::parse(currency).ok()?;
        if self
            .calculator_config
            .as_object()
            .is_some_and(|c| c.is_empty())
        {
            return Some(sql::money_amount(Money::zero(code)));
        }
        let raw = self.calculator_config["amounts"][currency].as_str()?;
        crate::calculator::parse(raw, code).map(sql::money_amount)
    }

    pub fn editable(&self) -> bool {
        self.fulfillment_type != "digital"
    }
}

#[derive(Clone, Debug)]
pub struct CalculatorInput {
    pub kind: String,
    pub amount: String,
    pub currency: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct MethodInput {
    pub name: Option<String>,
    pub fulfillment_type: Option<String>,
    pub delivery_zone_id: Option<Option<Uuid>>,
    pub calculator: Option<CalculatorInput>,
    pub transit_min: Option<Option<i32>>,
    pub transit_max: Option<Option<i32>>,
    pub storefront_visible: Option<bool>,
    pub stock_location_ids: Option<Vec<Uuid>>,
}

fn not_found(what: &str) -> WorkflowError {
    WorkflowError::new("not_found", format!("{what} was not found"))
}

fn name_taken() -> WorkflowError {
    WorkflowError::new("name_taken", "name is already used")
}

fn clean_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(WorkflowError::invalid(
            "name",
            "must be 1 to 255 characters",
        ));
    }
    Ok(name.to_string())
}

async fn emit(tx: &mut Tx, event: &str, id: Uuid) -> Result<()> {
    tx.emit(event, &json!({ "id": id }).to_string())
        .await
        .map_err(sql::db_err)?;
    Ok(())
}

pub(crate) async fn read_profiles(tx: &Tx) -> Result<Vec<Profile>> {
    all(
        tx,
        "SELECT id, name, kind, is_default FROM delivery_profiles \
         WHERE store_id = $1 AND deleted_at IS NULL ORDER BY is_default DESC, position, id",
        vec![],
    )
    .await?
    .iter()
    .map(|row| {
        Ok(Profile {
            id: sql::id(row, "id")?,
            name: sql::text(row, "name")?,
            kind: sql::text(row, "kind")?,
            is_default: sql::flag(row, "is_default")?,
        })
    })
    .collect()
}

pub(crate) async fn shipping_profile(tx: &Tx) -> Result<Option<Uuid>> {
    Ok(read_profiles(tx)
        .await?
        .into_iter()
        .find(|p| p.kind == "shipping")
        .map(|p| p.id))
}

pub(crate) async fn digital_profile(tx: &Tx) -> Result<Option<Uuid>> {
    Ok(read_profiles(tx).await?.into_iter().find(|p| p.kind == "digital").map(|p| p.id))
}

/// The store's profiles, seeding shipping and digital on first use.
pub async fn profiles(tx: &mut Tx) -> Result<Vec<Profile>> {
    let found = read_profiles(tx).await?;
    if found.len() >= 2 {
        return Ok(found);
    }
    let seed = "INSERT INTO delivery_profiles (id, store_id, name, kind, is_default, position, created_at, updated_at) \
                VALUES ($2, $1, $3, $4, $5, $6, now(), now()) ON CONFLICT DO NOTHING";
    exec(
        tx,
        seed,
        vec![
            Uuid::now_v7().into(),
            "Shipping".into(),
            "shipping".into(),
            true.into(),
            0.into(),
        ],
    )
    .await?;
    let digital = Uuid::now_v7();
    let seeded = exec(
        tx,
        seed,
        vec![
            digital.into(),
            "Digital".into(),
            "digital".into(),
            false.into(),
            1.into(),
        ],
    )
    .await?;
    if seeded == 1 {
        exec(
            tx,
            "INSERT INTO delivery_methods (id, store_id, name, code, delivery_profile_id, fulfillment_type, calculator_kind, created_at, updated_at) \
             VALUES ($2, $1, 'Digital delivery', 'digital', $3, 'digital', 'digital_delivery', now(), now())",
            vec![Uuid::now_v7().into(), digital.into()],
        )
        .await?;
    }
    read_profiles(tx).await
}

/// Serializes delivery setup writes of one store and returns its shipping profile.
async fn lock_setup(tx: &mut Tx) -> Result<Uuid> {
    let shipping = profiles(tx)
        .await?
        .into_iter()
        .find(|p| p.kind == "shipping")
        .ok_or_else(|| not_found("delivery profile"))?
        .id;
    exec(
        tx,
        "UPDATE delivery_profiles SET updated_at = updated_at WHERE store_id = $1 AND id = $2",
        vec![shipping.into()],
    )
    .await?;
    Ok(shipping)
}

pub async fn store_currency(tx: &Tx) -> Result<String> {
    match one(
        tx,
        "SELECT currency FROM markets WHERE store_id = $1 ORDER BY is_default DESC, position, id LIMIT 1",
        vec![],
    )
    .await?
    {
        Some(row) => sql::text(&row, "currency"),
        None => Ok("USD".into()),
    }
}

pub async fn zones(tx: &Tx) -> Result<Vec<Zone>> {
    let members = all(
        tx,
        "SELECT delivery_zone_id, country_code FROM delivery_zone_members \
         WHERE store_id = $1 ORDER BY country_code",
        vec![],
    )
    .await?
    .iter()
    .map(|row| {
        Ok((
            sql::id(row, "delivery_zone_id")?,
            sql::text(row, "country_code")?,
        ))
    })
    .collect::<Result<Vec<_>>>()?;
    all(
        tx,
        "SELECT id, delivery_profile_id, name FROM delivery_zones \
         WHERE store_id = $1 AND deleted_at IS NULL ORDER BY lower(name), id",
        vec![],
    )
    .await?
    .iter()
    .map(|row| {
        let id = sql::id(row, "id")?;
        Ok(Zone {
            id,
            delivery_profile_id: sql::id(row, "delivery_profile_id")?,
            name: sql::text(row, "name")?,
            members: members
                .iter()
                .filter(|(zone, _)| *zone == id)
                .map(|(_, code)| code.clone())
                .collect(),
        })
    })
    .collect()
}

pub async fn zone(tx: &Tx, id: Uuid) -> Result<Zone> {
    zones(tx)
        .await?
        .into_iter()
        .find(|zone| zone.id == id)
        .ok_or_else(|| not_found("delivery zone"))
}

fn clean_members(raw: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for code in raw {
        let code = code.trim().to_ascii_uppercase();
        if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(WorkflowError::invalid(
                "members",
                "must be two-letter country codes",
            ));
        }
        if !out.contains(&code) {
            out.push(code);
        }
    }
    if out.is_empty() || out.len() > 300 {
        return Err(WorkflowError::invalid(
            "members",
            "must list 1 to 300 country codes",
        ));
    }
    Ok(out)
}

async fn replace_members(tx: &Tx, zone: Uuid, members: Vec<String>) -> Result<()> {
    exec(
        tx,
        "DELETE FROM delivery_zone_members WHERE store_id = $1 AND delivery_zone_id = $2",
        vec![zone.into()],
    )
    .await?;
    for code in members {
        exec(
            tx,
            "INSERT INTO delivery_zone_members (id, store_id, delivery_zone_id, country_code, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, now(), now())",
            vec![Uuid::now_v7().into(), zone.into(), code.into()],
        )
        .await?;
    }
    Ok(())
}

async fn zone_name_free(tx: &Tx, name: &str, except: Option<Uuid>) -> Result<()> {
    let taken = zones(tx)
        .await?
        .iter()
        .any(|z| Some(z.id) != except && z.name.to_lowercase() == name.to_lowercase());
    if taken { Err(name_taken()) } else { Ok(()) }
}

pub async fn create_zone(tx: &mut Tx, input: ZoneInput) -> Result<Zone> {
    let name = clean_name(input.name.as_deref().unwrap_or_default())?;
    let members = clean_members(&input.members.unwrap_or_default())?;
    let profile = lock_setup(tx).await?;
    zone_name_free(tx, &name, None).await?;
    let id = Uuid::now_v7();
    let inserted = exec(
        tx,
        "INSERT INTO delivery_zones (id, store_id, delivery_profile_id, name, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, now(), now()) ON CONFLICT DO NOTHING",
        vec![id.into(), profile.into(), name.into()],
    )
    .await?;
    if inserted == 0 {
        return Err(name_taken());
    }
    replace_members(tx, id, members).await?;
    emit(tx, "delivery_zone.created", id).await?;
    zone(tx, id).await
}

pub async fn update_zone(tx: &mut Tx, id: Uuid, input: ZoneInput) -> Result<Zone> {
    let name = input.name.as_deref().map(clean_name).transpose()?;
    let members = input.members.as_deref().map(clean_members).transpose()?;
    lock_setup(tx).await?;
    let current = zone(tx, id).await?;
    let name = name.unwrap_or(current.name);
    zone_name_free(tx, &name, Some(id)).await?;
    exec(
        tx,
        "UPDATE delivery_zones SET name = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![id.into(), name.into()],
    )
    .await?;
    if let Some(members) = members {
        replace_members(tx, id, members).await?;
    }
    emit(tx, "delivery_zone.updated", id).await?;
    zone(tx, id).await
}

/// Deletes the zone and every method in it.
pub async fn delete_zone(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock_setup(tx).await?;
    zone(tx, id).await?;
    exec(
        tx,
        "UPDATE delivery_methods SET deleted_at = now(), updated_at = now() \
         WHERE store_id = $1 AND delivery_zone_id = $2 AND deleted_at IS NULL",
        vec![id.into()],
    )
    .await?;
    exec(
        tx,
        "UPDATE delivery_zones SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    emit(tx, "delivery_zone.deleted", id).await
}

fn method_row(row: &QueryResult) -> Result<Method> {
    Ok(Method {
        id: sql::id(row, "id")?,
        name: sql::text(row, "name")?,
        code: sql::opt_text(row, "code")?,
        is_default: sql::flag(row, "is_default")?,
        active: sql::flag(row, "active")?,
        storefront_visible: sql::flag(row, "storefront_visible")?,
        fulfillment_type: sql::text(row, "fulfillment_type")?,
        delivery_profile_id: sql::opt_id(row, "delivery_profile_id")?,
        delivery_zone_id: sql::opt_id(row, "delivery_zone_id")?,
        calculator_kind: sql::text(row, "calculator_kind")?,
        calculator_config: sql::json(row, "calculator_config")?,
        transit_min: sql::opt_int(row, "estimated_transit_business_days_min")?,
        transit_max: sql::opt_int(row, "estimated_transit_business_days_max")?,
        stock_location_ids: Vec::new(),
    })
}

pub async fn methods(tx: &Tx) -> Result<Vec<Method>> {
    let mut methods = all(
        tx,
        "SELECT id, name, code, is_default, active, storefront_visible, fulfillment_type, \
         delivery_profile_id, delivery_zone_id, calculator_kind, calculator_config::text AS calculator_config, \
         estimated_transit_business_days_min, estimated_transit_business_days_max \
         FROM delivery_methods WHERE store_id = $1 AND deleted_at IS NULL \
         ORDER BY is_default DESC, name, id",
        vec![],
    )
    .await?
    .iter()
    .map(method_row)
    .collect::<Result<Vec<_>>>()?;
    if methods.iter().any(|m| m.fulfillment_type == "pickup") {
        for row in all(
            tx,
            "SELECT l.delivery_method_id, l.stock_location_id FROM delivery_method_stock_locations l \
             JOIN stock_locations s ON s.store_id = l.store_id AND s.id = l.stock_location_id \
             WHERE l.store_id = $1 AND s.deleted_at IS NULL ORDER BY l.stock_location_id",
            vec![],
        )
        .await?
        {
            let owner = sql::id(&row, "delivery_method_id")?;
            if let Some(m) = methods.iter_mut().find(|m| m.id == owner) {
                m.stock_location_ids.push(sql::id(&row, "stock_location_id")?);
            }
        }
    }
    Ok(methods)
}

async fn save_locations(tx: &Tx, method: Uuid, locations: &[Uuid]) -> Result<()> {
    exec(tx, "DELETE FROM delivery_method_stock_locations WHERE store_id = $1 AND delivery_method_id = $2", vec![method.into()]).await?;
    for &location in locations {
        exec(
            tx,
            "INSERT INTO delivery_method_stock_locations (id, store_id, delivery_method_id, stock_location_id, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, now(), now())",
            vec![Uuid::now_v7().into(), method.into(), location.into()],
        )
        .await?;
    }
    Ok(())
}

/// Methods shoppers may see. Without a filter, digital delivery is left out.
pub async fn storefront_methods(tx: &Tx, fulfillment_type: Option<&str>) -> Result<Vec<Method>> {
    if let Some(kind) = fulfillment_type
        && !matches!(kind, "shipping" | "digital" | "pickup")
    {
        return Err(WorkflowError::invalid(
            "filter[fulfillment_type][eq]",
            "is not a fulfillment type",
        ));
    }
    Ok(methods(tx)
        .await?
        .into_iter()
        .filter(|m| m.active && m.storefront_visible)
        .filter(|m| match fulfillment_type {
            Some(kind) => m.fulfillment_type == kind,
            None => m.fulfillment_type != "digital",
        })
        .collect())
}

pub async fn method(tx: &Tx, id: Uuid) -> Result<Method> {
    methods(tx)
        .await?
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| not_found("delivery method"))
}

async fn calculator(tx: &Tx, input: CalculatorInput) -> Result<(String, Value)> {
    let kind = input.kind.trim().to_string();
    if !matches!(kind.as_str(), "flat_rate" | "per_item") {
        return Err(WorkflowError::invalid(
            "calculator",
            "kind must be flat_rate or per_item",
        ));
    }
    let store = store_currency(tx).await?;
    let code = input
        .currency
        .map(|c| c.trim().to_ascii_uppercase())
        .unwrap_or_else(|| store.clone());
    if code != store {
        return Err(WorkflowError::invalid(
            "calculator",
            "currency must be the store currency",
        ));
    }
    let currency = CurrencyCode::parse(&code)
        .map_err(|_| WorkflowError::invalid("calculator", "currency is unknown"))?;
    let money = Money::parse(input.amount.trim(), currency)
        .ok()
        .filter(|m| !m.amount.is_sign_negative())
        .ok_or_else(|| {
            WorkflowError::invalid("calculator", "amount must be a non-negative decimal")
        })?;
    Ok((
        kind,
        json!({ "amounts": { code: sql::money_amount(money) } }),
    ))
}

fn check_transit(min: Option<i32>, max: Option<i32>) -> Result<()> {
    for (field, days) in [
        ("estimated_transit_business_days_min", min),
        ("estimated_transit_business_days_max", max),
    ] {
        if days.is_some_and(|d| !(1..=365).contains(&d)) {
            return Err(WorkflowError::invalid(field, "must be 1 to 365"));
        }
    }
    if let (Some(min), Some(max)) = (min, max)
        && max < min
    {
        return Err(WorkflowError::invalid(
            "estimated_transit_business_days_max",
            "must be at least the minimum",
        ));
    }
    Ok(())
}

async fn apply(tx: &Tx, current: &mut Method, input: MethodInput) -> Result<()> {
    if let Some(name) = input.name {
        current.name = clean_name(&name)?;
    }
    if let Some(kind) = input.fulfillment_type {
        let kind = kind.trim();
        if !matches!(kind, "shipping" | "pickup") {
            return Err(WorkflowError::invalid("fulfillment_type", "must be shipping or pickup"));
        }
        if kind != current.fulfillment_type {
            current.delivery_zone_id = None;
            current.stock_location_ids.clear();
        }
        current.fulfillment_type = kind.into();
    }
    if let Some(mut ids) = input.stock_location_ids {
        ids.sort();
        ids.dedup();
        if ids.len() > 100 {
            return Err(WorkflowError::invalid("stock_location_ids", "lists more than 100 locations"));
        }
        for &id in &ids {
            one(
                tx,
                "SELECT id FROM stock_locations WHERE store_id = $1 AND id = $2 AND seller_id IS NULL AND deleted_at IS NULL",
                vec![id.into()],
            )
            .await?
            .ok_or_else(|| WorkflowError::invalid("stock_location_ids", "names an unknown location"))?;
        }
        current.stock_location_ids = ids;
    }
    if let Some(zone_id) = input.delivery_zone_id {
        if let Some(zone_id) = zone_id {
            let found = zone(tx, zone_id).await.map_err(|err| match err.code {
                "not_found" => WorkflowError::invalid("delivery_zone_id", "was not found"),
                _ => err,
            })?;
            if current
                .delivery_profile_id
                .is_some_and(|p| p != found.delivery_profile_id)
            {
                return Err(WorkflowError::invalid(
                    "delivery_zone_id",
                    "belongs to another profile",
                ));
            }
        }
        current.delivery_zone_id = zone_id;
    }
    if let Some(input) = input.calculator {
        (current.calculator_kind, current.calculator_config) = calculator(tx, input).await?;
    }
    if let Some(days) = input.transit_min {
        current.transit_min = days;
    }
    if let Some(days) = input.transit_max {
        current.transit_max = days;
    }
    check_transit(current.transit_min, current.transit_max)?;
    if current.fulfillment_type == "pickup" {
        if current.delivery_zone_id.is_some() {
            return Err(WorkflowError::invalid("delivery_zone_id", "is only for shipping"));
        }
        if current.stock_location_ids.is_empty() {
            return Err(WorkflowError::invalid("stock_location_ids", "needs at least one pickup location"));
        }
    } else if !current.stock_location_ids.is_empty() {
        return Err(WorkflowError::invalid("stock_location_ids", "is only for pickup"));
    }
    if let Some(visible) = input.storefront_visible {
        current.storefront_visible = visible;
    }
    let lower = current.name.to_lowercase();
    if methods(tx)
        .await?
        .iter()
        .any(|m| m.id != current.id && m.name.to_lowercase() == lower)
    {
        return Err(name_taken());
    }
    Ok(())
}

pub async fn create_method(tx: &mut Tx, input: MethodInput) -> Result<Method> {
    if input.name.is_none() {
        return Err(WorkflowError::invalid("name", "is required"));
    }
    if input.calculator.is_none() {
        return Err(WorkflowError::invalid("calculator", "is required"));
    }
    let profile = lock_setup(tx).await?;
    let mut new = Method {
        id: Uuid::now_v7(),
        name: String::new(),
        code: None,
        is_default: false,
        active: true,
        storefront_visible: true,
        fulfillment_type: "shipping".into(),
        delivery_profile_id: Some(profile),
        delivery_zone_id: None,
        calculator_kind: "flat_rate".into(),
        calculator_config: json!({}),
        transit_min: None,
        transit_max: None,
        stock_location_ids: Vec::new(),
    };
    apply(tx, &mut new, input).await?;
    exec(
        tx,
        "INSERT INTO delivery_methods (id, store_id, name, storefront_visible, fulfillment_type, \
         delivery_profile_id, delivery_zone_id, calculator_kind, calculator_config, \
         estimated_transit_business_days_min, estimated_transit_business_days_max, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), now())",
        vec![
            new.id.into(),
            new.name.into(),
            new.storefront_visible.into(),
            new.fulfillment_type.into(),
            new.delivery_profile_id.into(),
            new.delivery_zone_id.into(),
            new.calculator_kind.into(),
            (&new.calculator_config).into(),
            new.transit_min.into(),
            new.transit_max.into(),
        ],
    )
    .await?;
    save_locations(tx, new.id, &new.stock_location_ids).await?;
    emit(tx, "delivery_method.created", new.id).await?;
    method(tx, new.id).await
}

async fn editable_method(tx: &Tx, id: Uuid) -> Result<Method> {
    let current = method(tx, id).await?;
    if !current.editable() {
        return Err(WorkflowError::new(
            "invalid_transition",
            "digital delivery cannot be changed",
        ));
    }
    Ok(current)
}

pub async fn update_method(tx: &mut Tx, id: Uuid, input: MethodInput) -> Result<Method> {
    lock_setup(tx).await?;
    let mut current = editable_method(tx, id).await?;
    apply(tx, &mut current, input).await?;
    exec(
        tx,
        "UPDATE delivery_methods SET name = $3, storefront_visible = $4, delivery_zone_id = $5, \
         calculator_kind = $6, calculator_config = $7, estimated_transit_business_days_min = $8, \
         estimated_transit_business_days_max = $9, fulfillment_type = $10, updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![
            id.into(),
            current.name.into(),
            current.storefront_visible.into(),
            current.delivery_zone_id.into(),
            current.calculator_kind.into(),
            (&current.calculator_config).into(),
            current.transit_min.into(),
            current.transit_max.into(),
            current.fulfillment_type.into(),
        ],
    )
    .await?;
    save_locations(tx, id, &current.stock_location_ids).await?;
    emit(tx, "delivery_method.updated", id).await?;
    method(tx, id).await
}

pub async fn delete_method(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock_setup(tx).await?;
    editable_method(tx, id).await?;
    exec(
        tx,
        "UPDATE delivery_methods SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    emit(tx, "delivery_method.deleted", id).await
}
