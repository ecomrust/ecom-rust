//! Staff-managed promotions with their rules and actions.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, Utc};
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_types::{CurrencyCode, Money, parse_canonical_amount};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::sql::{
    Arg, Page, Paging, Query, Result, all, args, begin_write, contains, count, db_err, exec,
    for_update, get, id, one,
};
use crate::{MoneyInput, store_currency};

pub(crate) fn nullable<'de, D, T>(d: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Create or patch a promotion. Omitted fields keep their value; null clears optional ones.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromotionInput {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub description: Option<Option<String>>,
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub code: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub starts_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub expires_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub usage_limit: Option<Option<i32>>,
    pub match_policy: Option<String>,
    pub rules: Option<Vec<RuleInput>>,
    pub actions: Option<Vec<ActionInput>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RuleInput {
    pub kind: String,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub product_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ActionInput {
    pub kind: String,
    pub calculator: Option<CalculatorInput>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CalculatorInput {
    pub kind: String,
    pub config: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct Promotion {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub kind: String,
    pub code: Option<String>,
    /// `scheduled`, `active`, or `expired`.
    pub state: &'static str,
    pub starts_at: String,
    pub expires_at: Option<String>,
    pub usage_limit: Option<i32>,
    pub usage_count: i64,
    pub match_policy: String,
    pub can_be_deleted: bool,
    pub rules: Vec<Rule>,
    pub actions: Vec<Action>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Rule {
    pub id: Uuid,
    pub kind: &'static str,
    pub config: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub product_ids: Vec<Uuid>,
    #[serde(skip)]
    pub(crate) spec: RuleSpec,
}

#[derive(Clone, Debug, Serialize)]
pub struct Action {
    pub id: Uuid,
    pub kind: &'static str,
    pub position: i32,
    pub calculator: Option<Calculator>,
    #[serde(skip)]
    pub(crate) spec: ActionSpec,
}

#[derive(Clone, Debug, Serialize)]
pub struct Calculator {
    pub kind: &'static str,
    pub config: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    Gt,
    Gte,
    Lt,
    Lte,
}

impl Bound {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "gt" => Self::Gt,
            "gte" => Self::Gte,
            "lt" => Self::Lt,
            "lte" => Self::Lte,
            _ => return None,
        })
    }
    fn as_str(self) -> &'static str {
        match self {
            Self::Gt => "gt",
            Self::Gte => "gte",
            Self::Lt => "lt",
            Self::Lte => "lte",
        }
    }
    pub fn holds(self, value: Decimal, limit: Decimal) -> bool {
        match self {
            Self::Gt => value > limit,
            Self::Gte => value >= limit,
            Self::Lt => value < limit,
            Self::Lte => value <= limit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Targets {
    Any,
    All,
    None,
}

impl Targets {
    fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::All => "all",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RuleSpec {
    Currency(CurrencyCode),
    ItemTotal {
        min: (Bound, Decimal),
        max: Option<(Bound, Decimal)>,
    },
    Product(Targets),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Calc {
    FlatRate(Money),
    Percent(Decimal),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ActionSpec {
    Order(Calc),
    LineItem(Calc),
    FreeShipping,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrencyConfig {
    currency: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemTotalConfig {
    amount_min: String,
    operator_min: Option<String>,
    amount_max: Option<String>,
    operator_max: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProductConfig {
    match_policy: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatConfig {
    amount: MoneyInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PercentConfig {
    percent: String,
}

fn config<T: serde::de::DeserializeOwned>(field: &'static str, value: &Value) -> Result<T> {
    let value = if value.is_null() {
        json!({})
    } else {
        value.clone()
    };
    serde_json::from_value(value).map_err(|e| WorkflowError::invalid(field, e.to_string()))
}

fn currency(field: &'static str, raw: &str) -> Result<CurrencyCode> {
    CurrencyCode::parse(&raw.trim().to_ascii_uppercase())
        .map_err(|_| WorkflowError::invalid(field, "currency is unknown"))
}

fn money(field: &'static str, raw: &str, code: CurrencyCode) -> Result<Money> {
    crate::parse_money(raw, code)
        .ok()
        .filter(|m| !m.amount.is_sign_negative() || m.amount.is_zero())
        .ok_or_else(|| WorkflowError::invalid(field, "amount is invalid"))
}

fn rule(input: &RuleInput, store: CurrencyCode) -> Result<Rule> {
    let kind = input.kind.trim();
    if kind != "product" && !input.product_ids.is_empty() {
        return Err(WorkflowError::invalid(
            "rules",
            "only product rules take product_ids",
        ));
    }
    let (kind, spec, wire) = match kind {
        "currency" => {
            let c: CurrencyConfig = config("rules", &input.config)?;
            let code = currency("rules", &c.currency)?;
            (
                "currency",
                RuleSpec::Currency(code),
                json!({"currency": code}),
            )
        }
        "item_total" => {
            let c: ItemTotalConfig = config("rules", &input.config)?;
            let bound = |raw: Option<String>, default: Bound| match raw {
                Some(raw) => Bound::parse(raw.trim())
                    .ok_or_else(|| WorkflowError::invalid("rules", "operator is unknown")),
                None => Ok(default),
            };
            let min_op = bound(c.operator_min, Bound::Gte)?;
            let max_op = bound(c.operator_max, Bound::Lte)?;
            if !matches!(min_op, Bound::Gt | Bound::Gte)
                || !matches!(max_op, Bound::Lt | Bound::Lte)
            {
                return Err(WorkflowError::invalid(
                    "rules",
                    "operator points the wrong way",
                ));
            }
            let min = money("rules", &c.amount_min, store)?;
            let max = c
                .amount_max
                .map(|raw| money("rules", &raw, store))
                .transpose()?;
            if max.is_some_and(|max| max.amount < min.amount) {
                return Err(WorkflowError::invalid(
                    "rules",
                    "amount_max is below amount_min",
                ));
            }
            let mut wire =
                json!({"amount_min": crate::sql::amount(min), "operator_min": min_op.as_str()});
            if let Some(max) = max {
                wire["amount_max"] = json!(crate::sql::amount(max));
                wire["operator_max"] = json!(max_op.as_str());
            }
            let spec = RuleSpec::ItemTotal {
                min: (min_op, min.amount),
                max: max.map(|m| (max_op, m.amount)),
            };
            ("item_total", spec, wire)
        }
        "product" => {
            let c: ProductConfig = config("rules", &input.config)?;
            let policy = match c.match_policy.as_deref().map(str::trim).unwrap_or("any") {
                "any" => Targets::Any,
                "all" => Targets::All,
                "none" => Targets::None,
                _ => return Err(WorkflowError::invalid("rules", "match_policy is unknown")),
            };
            (
                "product",
                RuleSpec::Product(policy),
                json!({"match_policy": policy.as_str()}),
            )
        }
        _ => {
            return Err(WorkflowError::new(
                "unknown_kind",
                "promotion rule kind is unknown",
            ));
        }
    };
    let mut product_ids = input.product_ids.clone();
    product_ids.sort();
    product_ids.dedup();
    Ok(Rule {
        id: Uuid::now_v7(),
        kind,
        config: wire,
        product_ids,
        spec,
    })
}

fn action(input: &ActionInput, position: i32, store: CurrencyCode) -> Result<Action> {
    let (kind, line) = match input.kind.trim() {
        "order_discount" => ("order_discount", false),
        "line_item_discount" => ("line_item_discount", true),
        "free_shipping" => {
            if input.calculator.is_some() {
                return Err(WorkflowError::new(
                    "calculator_not_allowed",
                    "free_shipping takes no calculator",
                ));
            }
            return Ok(Action {
                id: Uuid::now_v7(),
                kind: "free_shipping",
                position,
                calculator: None,
                spec: ActionSpec::FreeShipping,
            });
        }
        _ => {
            return Err(WorkflowError::new(
                "unknown_kind",
                "promotion action kind is unknown",
            ));
        }
    };
    let calc = input
        .calculator
        .as_ref()
        .ok_or_else(|| WorkflowError::invalid("actions", "a discount needs a calculator"))?;
    let (calc_kind, spec, wire) = match calc.kind.trim() {
        "flat_rate" => {
            let c: FlatConfig = config("actions", &calc.config)?;
            let code = match &c.amount.currency {
                Some(raw) => currency("actions", raw)?,
                None => store,
            };
            let amount = money("actions", &c.amount.amount, code)?;
            if amount.amount.is_zero() {
                return Err(WorkflowError::invalid(
                    "actions",
                    "amount must be above zero",
                ));
            }
            (
                "flat_rate",
                Calc::FlatRate(amount),
                json!({"amount": amount}),
            )
        }
        name @ ("flat_percent_item_total" | "percent_on_line_item") => {
            let expected = if line {
                "percent_on_line_item"
            } else {
                "flat_percent_item_total"
            };
            if name != expected {
                return Err(WorkflowError::new(
                    "calculator_not_allowed",
                    format!("{kind} uses {expected}"),
                ));
            }
            let c: PercentConfig = config("actions", &calc.config)?;
            let percent = parse_canonical_amount(c.percent.trim())
                .ok()
                .filter(|p| *p > Decimal::ZERO && *p <= Decimal::ONE_HUNDRED)
                .ok_or_else(|| {
                    WorkflowError::invalid("actions", "percent must be above 0 and at most 100")
                })?
                .normalize();
            (
                expected,
                Calc::Percent(percent),
                json!({"percent": percent.to_string()}),
            )
        }
        _ => {
            return Err(WorkflowError::new(
                "unknown_kind",
                "calculator kind is unknown",
            ));
        }
    };
    Ok(Action {
        id: Uuid::now_v7(),
        kind,
        position,
        calculator: Some(Calculator {
            kind: calc_kind,
            config: wire,
        }),
        spec: if line {
            ActionSpec::LineItem(spec)
        } else {
            ActionSpec::Order(spec)
        },
    })
}

pub(crate) fn text(field: &'static str, raw: &str, max: usize) -> Result<Option<String>> {
    let value = raw.trim();
    if value.chars().count() > max || value.contains('\0') {
        return Err(WorkflowError::invalid(
            field,
            format!("must be at most {max} characters"),
        ));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

/// Coupon codes are stored trimmed and lowercased.
pub(crate) fn normalize_code(raw: &str) -> String {
    raw.trim().to_lowercase()
}

pub(crate) fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn time(field: &'static str, raw: &str) -> Result<String> {
    let at = DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|_| WorkflowError::invalid(field, "must be an RFC 3339 timestamp"))?
        .with_timezone(&Utc);
    let out = stamp(at);
    if out.len() != 24 || chrono::Datelike::year(&at) < 1 {
        return Err(WorkflowError::invalid(field, "is out of range"));
    }
    Ok(out)
}

pub(crate) fn now() -> String {
    stamp(Utc::now())
}

fn state(starts_at: &str, expires_at: Option<&str>, now: &str) -> &'static str {
    if now < starts_at {
        "scheduled"
    } else if expires_at.is_some_and(|end| now > end) {
        "expired"
    } else {
        "active"
    }
}

fn columns(tx: &Tx) -> String {
    format!(
        "id, name, description, kind, code, {}, {}, usage_limit, match_policy, {}, {}, \
         (SELECT COUNT(*) FROM promotion_redemptions r WHERE r.store_id = promotions.store_id AND r.promotion_id = promotions.id) AS usage_count, \
         (SELECT COUNT(*) FROM purchase_promotions p WHERE p.store_id = promotions.store_id AND p.promotion_id = promotions.id AND p.order_id IS NOT NULL) AS order_count",
        crate::sql::ts(tx, "starts_at"),
        crate::sql::ts(tx, "expires_at"),
        crate::sql::ts(tx, "created_at"),
        crate::sql::ts(tx, "updated_at"),
    )
}

fn read(row: &QueryResult, now: &str) -> Result<Promotion> {
    let starts_at: String = get(row, "starts_at")?;
    let expires_at: Option<String> = get(row, "expires_at")?;
    let usage_count = count(row, "usage_count")?;
    Ok(Promotion {
        id: id(row, "id")?,
        name: get(row, "name")?,
        description: get(row, "description")?,
        kind: get(row, "kind")?,
        code: get(row, "code")?,
        state: state(&starts_at, expires_at.as_deref(), now),
        starts_at,
        expires_at,
        usage_limit: get(row, "usage_limit")?,
        usage_count,
        match_policy: get(row, "match_policy")?,
        can_be_deleted: usage_count == 0 && count(row, "order_count")? == 0,
        rules: Vec::new(),
        actions: Vec::new(),
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

fn stored<T>(value: Result<T>) -> Result<T> {
    value.map_err(|e| db_err(e.message))
}

/// Fill in the rules and actions of `promotions`.
pub(crate) async fn load_children(tx: &Tx, promotions: &mut [Promotion]) -> Result<()> {
    if promotions.is_empty() {
        return Ok(());
    }
    let store = store_currency(tx).await?;
    let ids: Vec<Uuid> = promotions.iter().map(|p| p.id).collect();
    let index: HashMap<Uuid, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();

    let mut q = Query::new(
        "SELECT id, promotion_id, kind, config::text AS config FROM promotion_rules WHERE store_id = $1",
    );
    let list = q.ids(&ids);
    q.sql
        .push_str(&format!(" AND promotion_id IN ({list}) ORDER BY kind"));
    let mut targets: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let rows = all(tx, &q.sql, q.args).await?;
    let rule_ids = rows
        .iter()
        .map(|r| id(r, "id"))
        .collect::<Result<Vec<_>>>()?;
    for chunk in rule_ids.chunks(500) {
        let mut q = Query::new(
            "SELECT promotion_rule_id, product_id FROM promotion_rule_products WHERE store_id = $1",
        );
        let list = q.ids(chunk);
        q.sql
            .push_str(&format!(" AND promotion_rule_id IN ({list})"));
        for row in all(tx, &q.sql, q.args).await? {
            targets
                .entry(id(&row, "promotion_rule_id")?)
                .or_default()
                .push(id(&row, "product_id")?);
        }
    }
    for (row, rule_id) in rows.iter().zip(rule_ids) {
        let input = RuleInput {
            kind: get(row, "kind")?,
            config: crate::sql::json(row, "config")?,
            product_ids: targets.remove(&rule_id).unwrap_or_default(),
        };
        let promotion = &mut promotions[index[&id(row, "promotion_id")?]];
        // Rules load in kind order, so a currency rule precedes item_total.
        let code = match promotion.rules.first().map(|r| &r.spec) {
            Some(RuleSpec::Currency(code)) => *code,
            _ => store,
        };
        let mut loaded = stored(rule(&input, code))?;
        loaded.id = rule_id;
        promotion.rules.push(loaded);
    }

    let mut q = Query::new(
        "SELECT a.id, a.promotion_id, a.kind, a.position, c.kind AS calc_kind, c.config::text AS calc_config \
         FROM promotion_actions a LEFT JOIN calculators c ON c.store_id = a.store_id AND c.promotion_action_id = a.id \
         WHERE a.store_id = $1",
    );
    let list = q.ids(&ids);
    q.sql.push_str(&format!(
        " AND a.promotion_id IN ({list}) ORDER BY a.position, a.id"
    ));
    for row in all(tx, &q.sql, q.args).await? {
        let calculator = match get::<Option<String>>(&row, "calc_kind")? {
            Some(kind) => Some(CalculatorInput {
                kind,
                config: crate::sql::json(&row, "calc_config")?,
            }),
            None => None,
        };
        let input = ActionInput {
            kind: get(&row, "kind")?,
            calculator,
        };
        let mut loaded = stored(action(&input, get(&row, "position")?, store))?;
        loaded.id = id(&row, "id")?;
        promotions[index[&id(&row, "promotion_id")?]]
            .actions
            .push(loaded);
    }
    Ok(())
}

/// Promotions matching `filter`, a condition on `promotions` whose binds follow `$1`.
pub(crate) async fn select(tx: &Tx, filter: &str, binds: Vec<Arg>) -> Result<Vec<Promotion>> {
    let now = now();
    let sql = format!(
        "SELECT {} FROM promotions WHERE store_id = $1 AND {filter} ORDER BY id",
        columns(tx)
    );
    all(tx, &sql, binds)
        .await?
        .iter()
        .map(|row| read(row, &now))
        .collect()
}

pub async fn list_promotions(tx: &Tx, search: &str, paging: Paging) -> Result<Page<Promotion>> {
    let mut q = Query::new(format!(
        "SELECT {} FROM promotions WHERE store_id = $1",
        columns(tx)
    ));
    if let Some(pattern) = contains(search)? {
        let n = q.bind(pattern);
        q.sql.push_str(&format!(
            " AND (lower(name) LIKE lower({n}) ESCAPE '!' OR lower(code) LIKE lower({n}) ESCAPE '!')"
        ));
    }
    let now = now();
    let mut page = crate::sql::page(tx, q, paging, |row| {
        let p = read(row, &now)?;
        Ok((p.id, p))
    })
    .await?;
    load_children(tx, &mut page.data).await?;
    Ok(page)
}

pub async fn get_promotion(tx: &Tx, promotion: Uuid) -> Result<Promotion> {
    let mut found = select(tx, "id = $2", args![promotion]).await?;
    load_children(tx, &mut found).await?;
    found.pop().ok_or_else(not_found)
}

fn not_found() -> WorkflowError {
    WorkflowError::new("not_found", "promotion was not found")
}

/// Lock a promotion row and return its usage limit.
pub(crate) async fn lock(tx: &Tx, promotion: Uuid) -> Result<Option<i32>> {
    let row = one(
        tx,
        &format!(
            "SELECT usage_limit FROM promotions WHERE store_id = $1 AND id = $2{}",
            for_update(tx)
        ),
        args![promotion],
    )
    .await?
    .ok_or_else(not_found)?;
    get(&row, "usage_limit")
}

async fn rules(tx: &Tx, ports: &Ports, inputs: &[RuleInput]) -> Result<Vec<Rule>> {
    let mut store = store_currency(tx).await?;
    for input in inputs.iter().filter(|r| r.kind.trim() == "currency") {
        if let RuleSpec::Currency(code) = rule(input, store)?.spec {
            store = code;
        }
    }
    let mut kinds = HashSet::new();
    let mut out = Vec::with_capacity(inputs.len());
    for input in inputs {
        let parsed = rule(input, store)?;
        if !kinds.insert(parsed.kind) {
            return Err(WorkflowError::new(
                "duplicate_rule",
                "each rule kind appears once",
            ));
        }
        if parsed.product_ids.len() > 1000 {
            return Err(WorkflowError::invalid("rules", "at most 1000 products"));
        }
        if !parsed.product_ids.is_empty() {
            let live = ports
                .catalog_domain
                .live_products(tx, &parsed.product_ids)
                .await?;
            if parsed.product_ids.iter().any(|p| !live.contains(p)) {
                return Err(WorkflowError::invalid(
                    "rules",
                    "product_ids names an unknown product",
                ));
            }
        }
        out.push(parsed);
    }
    Ok(out)
}

async fn actions(tx: &Tx, inputs: &[ActionInput]) -> Result<Vec<Action>> {
    if inputs.len() > 20 {
        return Err(WorkflowError::invalid("actions", "at most 20 actions"));
    }
    let store = store_currency(tx).await?;
    inputs
        .iter()
        .zip(0..)
        .map(|(input, n)| action(input, n, store))
        .collect()
}

async fn clear_rules(tx: &Tx, promotion: Uuid) -> Result<()> {
    exec(
        tx,
        "DELETE FROM promotion_rule_products WHERE store_id = $1 AND promotion_rule_id IN \
         (SELECT id FROM promotion_rules WHERE store_id = $1 AND promotion_id = $2)",
        args![promotion],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM promotion_rules WHERE store_id = $1 AND promotion_id = $2",
        args![promotion],
    )
    .await?;
    Ok(())
}

async fn clear_actions(tx: &Tx, promotion: Uuid) -> Result<()> {
    exec(
        tx,
        "DELETE FROM calculators WHERE store_id = $1 AND promotion_action_id IN \
         (SELECT id FROM promotion_actions WHERE store_id = $1 AND promotion_id = $2)",
        args![promotion],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM promotion_actions WHERE store_id = $1 AND promotion_id = $2",
        args![promotion],
    )
    .await?;
    Ok(())
}

async fn write_rules(tx: &Tx, promotion: Uuid, rules: &[Rule]) -> Result<()> {
    for rule in rules {
        exec(
            tx,
            "INSERT INTO promotion_rules (id, store_id, promotion_id, kind, config, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, now(), now())",
            args![rule.id, promotion, rule.kind, &rule.config],
        )
        .await?;
        for chunk in rule.product_ids.chunks(300) {
            let mut q = Query::new(
                "INSERT INTO promotion_rule_products (id, store_id, promotion_rule_id, product_id, created_at, updated_at) VALUES ",
            );
            let r = q.bind(rule.id);
            let values: Vec<String> = chunk
                .iter()
                .map(|product| {
                    format!(
                        "({}, $1, {r}, {}, now(), now())",
                        q.bind(Uuid::now_v7()),
                        q.bind(*product)
                    )
                })
                .collect();
            q.sql.push_str(&values.join(", "));
            exec(tx, &q.sql, q.args).await?;
        }
    }
    Ok(())
}

async fn write_actions(tx: &Tx, promotion: Uuid, actions: &[Action]) -> Result<()> {
    for action in actions {
        exec(
            tx,
            "INSERT INTO promotion_actions (id, store_id, promotion_id, kind, position, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, now(), now())",
            args![action.id, promotion, action.kind, action.position],
        )
        .await?;
        if let Some(calc) = &action.calculator {
            let scope = if action.kind == "line_item_discount" {
                "line_item"
            } else {
                "promotion"
            };
            exec(
                tx,
                "INSERT INTO calculators (id, store_id, promotion_action_id, scope, kind, config, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, $6, now(), now())",
                args![Uuid::now_v7(), action.id, scope, calc.kind, &calc.config],
            )
            .await?;
        }
    }
    Ok(())
}

fn code_taken() -> WorkflowError {
    WorkflowError::new("code_taken", "code is already used")
}

/// Apply `input` over `current`.
fn merge(mut current: Promotion, input: &PromotionInput) -> Result<Promotion> {
    if let Some(name) = &input.name {
        let squished = name.split_whitespace().collect::<Vec<_>>().join(" ");
        current.name = text("name", &squished, 255)?
            .ok_or_else(|| WorkflowError::invalid("name", "is required"))?;
    }
    if current.name.is_empty() {
        return Err(WorkflowError::invalid("name", "is required"));
    }
    if let Some(description) = &input.description {
        current.description = match description {
            Some(raw) => text("description", raw, 255)?,
            None => None,
        };
    }
    if let Some(kind) = &input.kind {
        let kind = kind.trim();
        if !matches!(kind, "automatic" | "coupon_code") {
            return Err(WorkflowError::invalid(
                "kind",
                "must be automatic or coupon_code",
            ));
        }
        if kind == "automatic" && input.code.is_none() {
            current.code = None;
        }
        current.kind = kind.into();
    }
    if let Some(code) = &input.code {
        current.code = match code {
            Some(raw) => text("code", &normalize_code(raw), 64)?,
            None => None,
        };
    }
    match (current.kind.as_str(), &current.code) {
        ("coupon_code", None) => return Err(WorkflowError::invalid("code", "is required")),
        ("automatic", Some(_)) => {
            return Err(WorkflowError::invalid(
                "code",
                "automatic promotions take no code",
            ));
        }
        _ => {}
    }
    match &input.starts_at {
        Some(Some(raw)) => current.starts_at = time("starts_at", raw)?,
        Some(None) => current.starts_at = now(),
        None => {}
    }
    if let Some(expires) = &input.expires_at {
        current.expires_at = expires
            .as_deref()
            .map(|raw| time("expires_at", raw))
            .transpose()?;
    }
    if current
        .expires_at
        .as_ref()
        .is_some_and(|end| *end < current.starts_at)
    {
        return Err(WorkflowError::invalid(
            "expires_at",
            "must not be before starts_at",
        ));
    }
    if let Some(limit) = input.usage_limit {
        if limit.is_some_and(|n| n <= 0) {
            return Err(WorkflowError::invalid("usage_limit", "must be above zero"));
        }
        current.usage_limit = limit;
    }
    if let Some(policy) = &input.match_policy {
        let policy = policy.trim();
        if !matches!(policy, "all" | "any") {
            return Err(WorkflowError::invalid("match_policy", "must be all or any"));
        }
        current.match_policy = policy.into();
    }
    Ok(current)
}

fn fields(p: &Promotion) -> Vec<Arg> {
    args![
        p.id,
        p.name.clone(),
        &p.description,
        p.kind.clone(),
        &p.code,
        Arg::Time(Some(p.starts_at.clone())),
        Arg::Time(p.expires_at.clone()),
        p.usage_limit,
        p.match_policy.clone(),
    ]
}

pub async fn create_promotion(
    tx: &mut Tx,
    ports: &Ports,
    input: PromotionInput,
) -> Result<Promotion> {
    begin_write(tx).await?;
    let blank = Promotion {
        id: Uuid::now_v7(),
        name: String::new(),
        description: None,
        kind: "coupon_code".into(),
        code: None,
        state: "active",
        starts_at: now(),
        expires_at: None,
        usage_limit: None,
        usage_count: 0,
        match_policy: "all".into(),
        can_be_deleted: true,
        rules: Vec::new(),
        actions: Vec::new(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let p = merge(blank, &input)?;
    let rules = rules(tx, ports, input.rules.as_deref().unwrap_or_default()).await?;
    let actions = actions(tx, input.actions.as_deref().unwrap_or_default()).await?;
    if let Some(code) = &p.code
        && crate::stored_value::gift_card_uses(tx, code).await?
    {
        return Err(code_taken());
    }
    let inserted = exec(
        tx,
        "INSERT INTO promotions (id, store_id, name, description, kind, code, starts_at, expires_at, usage_limit, match_policy, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, now(), now()) \
         ON CONFLICT (store_id, code) WHERE code IS NOT NULL DO NOTHING",
        fields(&p),
    )
    .await?;
    if inserted == 0 {
        return Err(code_taken());
    }
    write_rules(tx, p.id, &rules).await?;
    write_actions(tx, p.id, &actions).await?;
    get_promotion(tx, p.id).await
}

pub async fn update_promotion(
    tx: &mut Tx,
    ports: &Ports,
    promotion: Uuid,
    input: PromotionInput,
) -> Result<Promotion> {
    begin_write(tx).await?;
    lock(tx, promotion).await?;
    let p = merge(get_promotion(tx, promotion).await?, &input)?;
    let new_rules = match &input.rules {
        Some(inputs) => Some(rules(tx, ports, inputs).await?),
        None => None,
    };
    let new_actions = match &input.actions {
        Some(inputs) => Some(actions(tx, inputs).await?),
        None => None,
    };
    if let Some(code) = &p.code {
        let taken = one(
            tx,
            "SELECT id FROM promotions WHERE store_id = $1 AND code = $2 AND id <> $3",
            args![code.clone(), promotion],
        )
        .await?;
        if taken.is_some() || crate::stored_value::gift_card_uses(tx, code).await? {
            return Err(code_taken());
        }
    }
    exec(
        tx,
        "UPDATE promotions SET name = $3, description = $4, kind = $5, code = $6, starts_at = $7, \
         expires_at = $8, usage_limit = $9, match_policy = $10, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        fields(&p),
    )
    .await
    .map_err(|e| {
        // A concurrent write can claim the code between the check and the update.
        if e.message.contains("promotions_store_code") || e.message.contains("promotions.code") {
            code_taken()
        } else {
            e
        }
    })?;
    if let Some(rules) = new_rules {
        clear_rules(tx, promotion).await?;
        write_rules(tx, promotion, &rules).await?;
    }
    if let Some(actions) = new_actions {
        clear_actions(tx, promotion).await?;
        write_actions(tx, promotion, &actions).await?;
    }
    get_promotion(tx, promotion).await
}

pub async fn destroy_promotion(tx: &mut Tx, promotion: Uuid) -> Result<()> {
    begin_write(tx).await?;
    lock(tx, promotion).await?;
    let found = select(tx, "id = $2", args![promotion]).await?;
    if found.iter().any(|p| !p.can_be_deleted) {
        return Err(WorkflowError::new(
            "promotion_already_used",
            "promotion has been used on an order",
        ));
    }
    exec(
        tx,
        "DELETE FROM purchase_promotions WHERE store_id = $1 AND promotion_id = $2",
        args![promotion],
    )
    .await?;
    clear_rules(tx, promotion).await?;
    clear_actions(tx, promotion).await?;
    exec(
        tx,
        "DELETE FROM promotions WHERE store_id = $1 AND id = $2",
        args![promotion],
    )
    .await?;
    Ok(())
}
