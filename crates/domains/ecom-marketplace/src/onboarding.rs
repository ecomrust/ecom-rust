use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::requirements::{Requirement, list_requirements};
use crate::sellers::{Seller, get};
use crate::sql::{self, Res, args, get as col, one};
use crate::submissions::{Submission, latest_submission};

#[derive(Clone, Debug, Serialize)]
pub struct RequirementStatus {
    pub id: Uuid,
    pub kind: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub position: i32,
    pub status: String,
    pub blocking: bool,
    pub submission: Option<Submission>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Onboarding {
    pub status: String,
    pub done: u32,
    pub total: u32,
    pub requirements: Vec<RequirementStatus>,
}

pub fn blocking(onboarding: &Onboarding) -> bool {
    onboarding.requirements.iter().any(|row| row.blocking)
}

fn flag(config: &Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(Value::as_bool).unwrap_or(default)
}

async fn met(tx: &Tx, ports: &Ports, seller: &Seller, req: &Requirement) -> Res<bool> {
    match req.kind.as_str() {
        "accept_terms" => Ok(seller.terms_accepted_at.is_some()),
        "complete_profile" => {
            let about = !flag(&req.config, "require_about", true)
                || seller.about.as_deref().is_some_and(|v| !v.is_empty());
            let logo = !flag(&req.config, "require_logo", true) || seller.logo_file_id.is_some();
            let cover = !flag(&req.config, "require_cover_photo", false)
                || seller.cover_photo_file_id.is_some();
            let email = !flag(&req.config, "require_contact_email", false)
                || seller.contact_email.is_some();
            Ok(!seller.name.is_empty() && about && logo && cover && email)
        }
        "billing_address" => Ok(seller.billing_address_id.is_some()),
        "returns_address" => {
            let rows = sql::all(
                tx,
                "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id = $2 AND deleted_at IS NULL AND active = $3 ORDER BY is_default DESC, id",
                args![seller.id, true],
            )
            .await?;
            let ids: Vec<Uuid> = rows
                .iter()
                .map(|row| sql::id(tx, row, "id"))
                .collect::<Res<_>>()?;
            let locations = ports.inventory.locations(tx, &ids).await?;
            let chosen = ids
                .iter()
                .find_map(|id| {
                    locations
                        .get(id)
                        .filter(|loc| loc.returns_enabled || loc.is_default)
                })
                .or_else(|| ids.first().and_then(|id| locations.get(id)));
            Ok(chosen.is_some_and(|loc| {
                loc.address
                    .address1
                    .as_deref()
                    .is_some_and(|v| !v.is_empty())
                    && loc.address.city.as_deref().is_some_and(|v| !v.is_empty())
                    && loc
                        .address
                        .country_code
                        .as_deref()
                        .is_some_and(|v| !v.is_empty())
            }))
        }
        "delivery_method" => ports.fulfillment.seller_has_delivery(tx, seller.id).await,
        "package_type" => Ok(ports
            .fulfillment
            .default_package_type(tx, Some(seller.id))
            .await?
            .is_some()),
        "minimum_products" => {
            let minimum = req
                .config
                .get("minimum_count")
                .and_then(Value::as_u64)
                .unwrap_or(1) as i64;
            let counts = ports
                .catalog_domain
                .seller_product_counts(tx, &[seller.id])
                .await?;
            let total = counts
                .get(&seller.id)
                .map(|by| by.values().sum::<i64>())
                .unwrap_or(0);
            Ok(total >= minimum)
        }
        "payout_account" => {
            let row = one(
                tx,
                "SELECT payouts_enabled_at FROM sellers WHERE store_id = $1 AND id = $2",
                args![seller.id],
            )
            .await?;
            Ok(row
                .map(|row| col::<Option<String>>(&row, "payouts_enabled_at"))
                .transpose()?
                .flatten()
                .is_some())
        }
        "required_custom_fields" => {
            let links = sql::all(
                tx,
                "SELECT custom_field_definition_id FROM seller_requirement_custom_fields WHERE store_id = $1 AND seller_requirement_id = $2",
                args![req.id],
            )
            .await?;
            for row in links {
                let def = sql::id(tx, &row, "custom_field_definition_id")?;
                let value = one(
                    tx,
                    "SELECT id FROM custom_fields WHERE store_id = $1 AND definition_id = $2 AND resource_id = $3 AND resource_type = 'seller'",
                    args![def, seller.id],
                )
                .await?;
                if value.is_none() {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "policy" => {
            let name = req.name.as_deref().unwrap_or("");
            let row = one(
                tx,
                "SELECT id FROM policies WHERE store_id = $1 AND seller_id = $2 AND lower(name) = lower($3) AND body IS NOT NULL AND body <> ''",
                args![seller.id, name],
            )
            .await;
            Ok(row.ok().flatten().is_some())
        }
        "attestation" | "operator_review" | "document" => {
            let latest = latest_submission(tx, seller.id, req.id).await?;
            Ok(latest.is_some_and(|sub| sub.status == "accepted"))
        }
        _ => Ok(false),
    }
}

pub async fn evaluate(tx: &Tx, ports: &Ports, seller_id: Uuid) -> Res<Onboarding> {
    let seller = get(tx, seller_id, false).await?;
    let requirements = list_requirements(tx).await?;
    let mut lines = Vec::new();
    let mut done = 0;
    let mut total = 0;
    for req in requirements.into_iter().filter(|req| req.active) {
        total += 1;
        let latest = latest_submission(tx, seller_id, req.id).await?;
        let complete = latest.as_ref().is_some_and(|sub| sub.status == "waived")
            || met(tx, ports, &seller, &req).await?;
        let status = if complete {
            "complete"
        } else if let Some(sub) = &latest {
            if sub.status == "pending" || sub.status == "rejected" {
                sub.status.as_str()
            } else {
                "incomplete"
            }
        } else {
            "incomplete"
        };
        if status == "complete" {
            done += 1;
        }
        let blocking = req.required && status != "complete";
        lines.push(RequirementStatus {
            id: req.id,
            kind: req.kind,
            name: req.name,
            description: req.description,
            required: req.required,
            position: req.position,
            status: status.to_string(),
            blocking,
            submission: latest,
        });
    }
    Ok(Onboarding {
        status: seller.status,
        done,
        total,
        requirements: lines,
    })
}
