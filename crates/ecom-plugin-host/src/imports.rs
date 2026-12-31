//! The `host` world's imports. Anything not implemented here is denied.

pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/v1",
        world: "host",
        imports: {
            "ecom:plugin/context.new-uuid": trappable,
            "ecom:plugin/context.has-permission": trappable,
            "ecom:plugin/config.get": trappable,
            "ecom:plugin/cache.request-get": trappable,
            "ecom:plugin/crypto.hash": trappable,
            "ecom:plugin/telemetry.log": trappable,
            "ecom:plugin/telemetry.counter": trappable,
            "ecom:plugin/telemetry.histogram": trappable,
            "ecom:plugin/config.binding-secret": async,
            "ecom:plugin/http.send": async,
            "ecom:plugin/core-services.tax-rates": async,
            "ecom:plugin/core-services.smtp-send": async,
            "ecom:plugin/storage.select": async,
            "ecom:plugin/storage.aggregate-rows": async,
            "ecom:plugin/storage.insert": async,
            "ecom:plugin/storage.upsert": async,
            "ecom:plugin/storage.update": async,
            "ecom:plugin/storage.delete": async,
            "ecom:plugin/storage.batch": async,
            "ecom:plugin/data.get-custom-fields": async,
            "ecom:plugin/data.set-custom-field": async,
        },
    });
}

use crate::manifest::Manifest;
use crate::outbound::{Relay, choose_relay, denied, invalid, send_http, send_smtp, unavailable};
use crate::runtime::{CallState, Services};
use bindings::ecom::plugin::types::{
    Actor, ActorKind, Address, CallContext, HostError, Kv, Surface,
};
use bindings::ecom::plugin::{
    cache, config, context, core_services, crypto, data, events, files, http, jobs, storage,
    telemetry, types,
};
use ecom_kernel::TenantContext;
use sea_orm::ConnectionTrait;
use ecom_kernel::ports::dto::{ProviderRef, TaxDestination};
use hmac::{Hmac, Mac};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_HTTP_REQUESTS: u32 = 10;
const MAX_SMTP_SENDS: u32 = 3;

/// The provider call a store is running.
pub(crate) struct Call {
    pub tenant: TenantContext,
    pub manifest: Arc<Manifest>,
    pub grants: Arc<Vec<(String, String)>>,
    pub contract: &'static str,
    pub provider: String,
    pub owner_id: Option<String>,
    pub config: serde_json::Value,
    pub context: CallContext,
    pub deadline: Instant,
    pub services: Services,
    pub http_requests: u32,
    pub smtp_sends: u32,
    pub secrets_seen: Vec<String>,
    pub pool: ecom_db::Pool,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

pub(crate) fn call_context(
    store_id: &str,
    currency: &str,
    trace_id: &str,
    idempotency_key: &str,
    deadline: i64,
) -> CallContext {
    CallContext {
        store_id: store_id.into(),
        surface: Surface::Store,
        actor: Actor {
            kind: ActorKind::Guest,
            id: None,
            seller_id: None,
            company_id: None,
        },
        locale: "en".into(),
        currency: currency.into(),
        channel_id: None,
        market_id: None,
        trace_id: trace_id.into(),
        idempotency_key: idempotency_key.into(),
        deadline,
        attempt: 1,
    }
}

impl Call {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn granted(&self, kind: &str, value: &str) -> bool {
        self.grants
            .iter()
            .any(|(granted_kind, granted_value)| granted_kind == kind && granted_value == value)
    }

    fn granted_values(&self, kind: &str) -> Vec<String> {
        self.grants
            .iter()
            .filter(|(granted_kind, _)| granted_kind == kind)
            .map(|(_, value)| value.clone())
            .collect()
    }

    fn has_core_service(&self, name: &str) -> bool {
        self.granted("core_services", name)
    }

    async fn secret(&mut self, key: &str) -> Result<Option<String>, HostError> {
        let declared = self.manifest.providers.iter().any(|provider| {
            provider.key == self.provider
                && crate::runtime::contract_name(&provider.contract) == Some(self.contract)
                && provider.secrets.iter().any(|secret| secret == key)
        });
        if !declared {
            return Err(denied("secret is not declared"));
        }
        let Some(services) = self.services.core() else {
            return Ok(None);
        };
        let provider = ProviderRef {
            plugin_id: self.manifest.id.clone(),
            provider: self.provider.clone(),
        };
        let secret = services
            .binding_secret(&self.tenant, &provider, self.owner_id.as_deref(), key)
            .await
            .map_err(|_| unavailable("secret could not be read"))?;
        if let Some(value) = secret.as_ref().filter(|value| !value.is_empty()) {
            self.secrets_seen.push(value.clone());
        }
        Ok(secret)
    }

    pub fn redact(&self, mut message: String) -> String {
        for secret in &self.secrets_seen {
            message = message.replace(secret.as_str(), "[redacted]");
        }
        message
    }
}

impl CallState {
    fn call(&mut self) -> Result<&mut Call, HostError> {
        self.call
            .as_mut()
            .ok_or_else(|| denied("no provider call is running"))
    }
}

macro_rules! deny {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $out:ty;)*) => {
        $(fn $name(&mut self, $($arg: $ty),*) -> Result<$out, HostError> {
            $(let _ = $arg;)*
            Err(denied(stringify!($name)))
        })*
    };
}

fn refuse<T>(name: &str) -> wasmtime::Result<T> {
    Err(wasmtime::format_err!("host import {name} is denied"))
}

impl types::Host for CallState {}

impl context::Host for CallState {
    fn current(&mut self) -> CallContext {
        match &self.call {
            Some(call) => call.context.clone(),
            None => call_context("", "", "self-test", "", 0),
        }
    }

    fn now(&mut self) -> i64 {
        now_ms()
    }

    fn new_uuid(&mut self) -> wasmtime::Result<String> {
        refuse("new-uuid")
    }

    fn has_permission(&mut self, _key: String) -> wasmtime::Result<bool> {
        refuse("has-permission")
    }
}

impl config::Host for CallState {
    fn get(&mut self) -> wasmtime::Result<String> {
        refuse("config.get")
    }

    async fn binding_secret(&mut self, key: String) -> Result<Option<String>, HostError> {
        self.call()?.secret(&key).await
    }

    deny! {
        secret(key: String) -> Option<String>;
        set_internal(key: String, value: String) -> ();
        set_secret(key: String, value: String) -> ();
        webhook_url(name: String) -> String;
    }
}

impl http::Host for CallState {
    async fn send(&mut self, request: http::Request) -> Result<http::Response, HostError> {
        let call = self.call()?;
        let allowlist = call.granted_values("http");
        if allowlist.is_empty() {
            return Err(denied("http.send"));
        }
        if call.http_requests >= MAX_HTTP_REQUESTS {
            return Err(HostError::LimitExceeded("too many http requests".into()));
        }
        call.http_requests += 1;
        let config = call.services.config();
        send_http(&config, &allowlist, &call.config, request, call.remaining()).await
    }

    fn send_all(&mut self, requests: Vec<http::Request>) -> Vec<Result<http::Response, HostError>> {
        requests
            .iter()
            .map(|_| Err(denied("http.send-all")))
            .collect()
    }
}

impl crypto::Host for CallState {
    fn hash(&mut self, _alg: crypto::Digest, _data: Vec<u8>) -> wasmtime::Result<Vec<u8>> {
        refuse("crypto.hash")
    }

    fn hmac(&mut self, alg: crypto::Digest, key: Vec<u8>, data: Vec<u8>) -> Vec<u8> {
        match alg {
            crypto::Digest::Sha256 => {
                let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key).expect("any key length");
                mac.update(&data);
                mac.finalize().into_bytes().to_vec()
            }
            crypto::Digest::Sha512 => {
                let mut mac = Hmac::<sha2::Sha512>::new_from_slice(&key).expect("any key length");
                mac.update(&data);
                mac.finalize().into_bytes().to_vec()
            }
        }
    }

    fn constant_time_eq(&mut self, a: Vec<u8>, b: Vec<u8>) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(&b)
                .fold(0u8, |diff, (x, y)| std::hint::black_box(diff | (x ^ y)))
                == 0
    }

    deny! {
        hmac_with_secret(alg: crypto::Digest, secret_key: String, data: Vec<u8>) -> Vec<u8>;
        random_bytes(len: u32) -> Vec<u8>;
    }
}

impl core_services::Host for CallState {
    async fn tax_rates(
        &mut self,
        destination: Address,
        category_ids: Vec<String>,
    ) -> Result<Vec<core_services::TaxRateRow>, HostError> {
        let call = self.call()?;
        if !call.has_core_service("tax") {
            return Err(denied("tax-rates"));
        }
        let categories = category_ids
            .iter()
            .map(|id| id.parse::<uuid::Uuid>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid("category_ids", "category id is invalid"))?;
        let dest = TaxDestination {
            country_code: destination.country,
            state_code: destination.region,
            city: destination.city,
            postal_code: destination.postal_code,
        };
        let services = call
            .services
            .core()
            .ok_or_else(|| unavailable("core services are not attached"))?;
        let rates = services
            .tax_rates(&call.tenant, &dest, &categories)
            .await
            .map_err(|_| unavailable("tax rates could not be read"))?;
        Ok(rates
            .into_iter()
            .map(|rate| core_services::TaxRateRow {
                id: rate.id.to_string(),
                name: rate.name,
                rate: rate.rate,
                tax_category_id: rate.tax_category_id.map(|id| id.to_string()),
                included_in_price: rate.included_in_price,
                country: rate.country_code,
                region: rate.state_code,
            })
            .collect())
    }

    async fn smtp_send(
        &mut self,
        message: core_services::SmtpMessage,
    ) -> Result<String, HostError> {
        let call = self.call()?;
        if call.contract != "email-delivery" {
            return Err(denied("smtp-send"));
        }
        if call.smtp_sends >= MAX_SMTP_SENDS {
            return Err(HostError::LimitExceeded("too many smtp sends".into()));
        }
        call.smtp_sends += 1;
        let allowlist = call.granted_values("smtp");
        let config = call.services.config();
        let relay = choose_relay(&config, &allowlist, &call.config, &message)?;
        let password = match (&relay, message.password_secret.clone()) {
            (Relay::Guest, Some(key)) => Some(call.secret(&key).await?.ok_or(HostError::NotFound)?),
            _ => None,
        };
        send_smtp(&config, relay, message, password, call.remaining()).await
    }

    deny! {
        search_products(request: String) -> String;
        search_facets(request: String) -> String;
        resolve_prices(context: String, items: Vec<core_services::PriceLookup>) -> Vec<core_services::PriceRow>;
        stock_levels(variant_ids: Vec<String>, location: Option<String>) -> Vec<core_services::StockRow>;
        file_url(file_id: String, expires_in_seconds: u32) -> String;
        verify_password(email: String, password: String) -> Option<String>;
    }
}

impl data::Host for CallState {
    async fn get_custom_fields(
        &mut self,
        resource_type: String,
        ids: Vec<String>,
    ) -> Result<Vec<(String, String)>, HostError> {
        let call = self.call()?;
        if !call.granted("custom_fields", "") && !call.granted("data", &resource_type) {
            // Reads of namespaced values follow the custom_fields grant.
        }
        if !call.granted("custom_fields", "") {
            return Err(denied("get-custom-fields"));
        }
        let db = ecom_kernel::Db::new(call.pool.clone());
        let tx = db
            .begin_read(&call.tenant)
            .await
            .map_err(|_| unavailable("custom fields could not be read"))?;
        let mut out = Vec::new();
        for id in ids {
            let uuid = id
                .parse::<uuid::Uuid>()
                .map_err(|_| invalid("id", "record id is invalid"))?;
            let extensions = ecom_kernel::custom_fields::load_extensions(&tx, &resource_type, uuid)
                .await
                .map_err(|_| unavailable("custom fields could not be read"))?;
            out.push((id, extensions.to_string()));
        }
        tx.commit()
            .await
            .map_err(|_| unavailable("custom fields could not be read"))?;
        Ok(out)
    }

    async fn set_custom_field(
        &mut self,
        resource_type: String,
        id: String,
        key: String,
        value: Option<String>,
    ) -> Result<(), HostError> {
        let call = self.call()?;
        if !call.granted("custom_fields", "") {
            return Err(denied("set-custom-field"));
        }
        let uuid = id
            .parse::<uuid::Uuid>()
            .map_err(|_| invalid("id", "record id is invalid"))?;
        let parsed = match value {
            Some(text) => Some(
                serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
            ),
            None => None,
        };
        let db = ecom_kernel::Db::new(call.pool.clone());
        let tx = db
            .begin(&call.tenant)
            .await
            .map_err(|_| unavailable("custom field could not be written"))?;
        ecom_kernel::custom_fields::write_value(
            &tx,
            &call.manifest.id,
            &resource_type,
            uuid,
            &key,
            parsed.as_ref(),
        )
        .await
        .map_err(|message| invalid("key", &message))?;
        tx.commit()
            .await
            .map_err(|_| unavailable("custom field could not be written"))?;
        Ok(())
    }

    deny! {
        get(resource_type: String, id: String) -> String;
        get_many(resource_type: String, ids: Vec<String>) -> Vec<String>;
        list(resource_type: String, query: data::Query) -> data::Page;
        create(resource_type: String, body: String) -> String;
        update(resource_type: String, id: String, patch: String) -> String;
        delete(resource_type: String, id: String) -> ();
        invoke(workflow: String, input: String) -> String;
        get_external_ref(resource_type: String, id: String) -> Option<String>;
        find_by_external_ref(resource_type: String, external_id: String) -> Option<String>;
        set_external_ref(resource_type: String, id: String, external_id: Option<String>) -> ();
    }
}

impl storage::Host for CallState {
    async fn select(
        &mut self,
        query: storage::SelectQuery,
    ) -> Result<storage::SelectResult, HostError> {
        storage_select(self, query).await
    }

    async fn aggregate_rows(
        &mut self,
        query: storage::AggregateQuery,
    ) -> Result<Vec<storage::Row>, HostError> {
        storage_aggregate(self, query).await
    }

    async fn insert(
        &mut self,
        table: String,
        rows: Vec<storage::Row>,
    ) -> Result<Vec<storage::Row>, HostError> {
        storage_insert(self, table, rows).await
    }

    async fn upsert(&mut self, query: storage::UpsertQuery) -> Result<Vec<storage::Row>, HostError> {
        storage_upsert(self, query).await
    }

    async fn update(&mut self, query: storage::UpdateQuery) -> Result<u64, HostError> {
        storage_update(self, query).await
    }

    async fn delete(
        &mut self,
        table: String,
        filter: storage::Predicate,
        limit: u32,
    ) -> Result<u64, HostError> {
        storage_delete(self, table, filter, limit).await
    }

    async fn batch(
        &mut self,
        statements: Vec<storage::Statement>,
    ) -> Result<Vec<u64>, HostError> {
        storage_batch(self, statements).await
    }
}

async fn storage_table(
    state: &mut CallState,
    logical: &str,
) -> Result<(crate::plugin_data::TableSchema, ecom_db::Pool, ecom_kernel::TenantContext), HostError>
{
    let call = state.call()?;
    if !call.granted("storage", "") {
        return Err(denied("storage"));
    }
    let schema = crate::plugin_data::plugin_schema(&call.pool, &call.manifest.id)
        .await
        .map_err(|err| unavailable(&err.message))?;
    let table = crate::plugin_data::resolve_table(&schema, logical)
        .map_err(|_| denied("table is not in this plugin schema"))?
        .clone();
    Ok((table, call.pool.clone(), call.tenant.clone()))
}

async fn storage_select(
    state: &mut CallState,
    query: storage::SelectQuery,
) -> Result<storage::SelectResult, HostError> {
    let (table, pool, tenant) = storage_table(state, &query.table).await?;
    let dialect = pool.dialect();
    let columns = if query.columns.is_empty() {
        table.columns.keys().cloned().collect::<Vec<_>>()
    } else {
        for column in &query.columns {
            if !table.columns.contains_key(column) {
                return Err(invalid("columns", "unknown column"));
            }
        }
        query.columns.clone()
    };
    let mut binds = vec![crate::plugin_data::uuid_val(dialect, tenant.store_id())];
    let id_select = if dialect == ecom_db::Dialect::Postgres {
        "id::text AS id"
    } else {
        "id"
    };
    let mut selected = vec![id_select.to_string()];
    for column in &columns {
        if column != "id" {
            selected.push(column.clone());
        }
    }
    let mut sql = format!(
        "SELECT {} FROM {} WHERE store_id = {}{}",
        selected.join(", "),
        table.physical,
        crate::plugin_data::placeholder(dialect, 1),
        if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" }
    );
    let filter = crate::plugin_data::predicate_sql(dialect, &table, &query.filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    if !filter.is_empty() {
        sql.push_str(" AND (");
        sql.push_str(&filter);
        sql.push(')');
    }
    if let Some(cursor) = &query.cursor {
        let id = uuid::Uuid::parse_str(cursor).map_err(|_| invalid("cursor", "cursor is invalid"))?;
        binds.push(crate::plugin_data::uuid_val(dialect, id));
        sql.push_str(" AND id > ");
        sql.push_str(&crate::plugin_data::placeholder(dialect, binds.len()));
        if dialect == ecom_db::Dialect::Postgres {
            sql.push_str("::uuid");
        }
    }
    sql.push_str(" ORDER BY id");
    let limit = if query.limit == 0 { 50 } else { query.limit.min(200) };
    sql.push_str(&format!(" LIMIT {}", limit + 1));
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin_read(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be read"))?;
    let rows = tx
        .conn()
        .query_all_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|_| unavailable("plugin table could not be read"))?;
    tx.commit()
        .await
        .map_err(|e| unavailable(&e.to_string()))?;
    let mut out = Vec::new();
    let mut ids = Vec::new();
    for row in rows {
        let id = crate::plugin_data::read_uuid(dialect, &row, "id")
            .map_err(|_| unavailable("plugin table could not be read"))?;
        ids.push(id);
        let mut cells = Vec::new();
        for column in &columns {
            if column == "id" {
                cells.push((column.clone(), storage::Value::Id(id.to_string())));
            } else {
                cells.push((
                    column.clone(),
                    read_cell(
                        dialect,
                        &row,
                        column,
                        table.columns.get(column).map(String::as_str).unwrap_or("text"),
                    ),
                ));
            }
        }
        out.push(cells);
    }
    let next_cursor = if out.len() as u32 > limit {
        out.pop();
        ids.pop();
        ids.last().map(ToString::to_string)
    } else {
        None
    };
    Ok(storage::SelectResult {
        rows: out,
        next_cursor,
    })
}

async fn storage_insert(
    state: &mut CallState,
    table_name: String,
    rows: Vec<storage::Row>,
) -> Result<Vec<storage::Row>, HostError> {
    let (table, pool, tenant) = storage_table(state, &table_name).await?;
    let dialect = pool.dialect();
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    let written = insert_rows(&tx, dialect, &tenant, &table, rows).await?;
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    Ok(written)
}

async fn insert_rows(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    table: &crate::plugin_data::TableSchema,
    rows: Vec<storage::Row>,
) -> Result<Vec<storage::Row>, HostError> {
    let mut written = Vec::new();
    for row in rows {
        let id = uuid::Uuid::now_v7();
        let mut columns = vec!["id".to_string(), "store_id".to_string(), "created_at".to_string(), "updated_at".to_string()];
        let mut binds = vec![
            crate::plugin_data::uuid_val(dialect, id),
            crate::plugin_data::uuid_val(dialect, tenant.store_id()),
        ];
        let now = match dialect {
            ecom_db::Dialect::Postgres => "now()",
            ecom_db::Dialect::Sqlite => "datetime('now')",
        };
        for (column, value) in &row {
            if matches!(column.as_str(), "id" | "store_id" | "created_at" | "updated_at") {
                return Err(invalid("row", "reserved column"));
            }
            if !table.columns.contains_key(column) {
                return Err(invalid("row", "unknown column"));
            }
            columns.push(column.clone());
            binds.push(
                crate::plugin_data::bind_value(dialect, value)
                    .map_err(|_| invalid("row", "value is invalid"))?,
            );
        }
        let marks = (1..=binds.len())
            .map(|i| crate::plugin_data::placeholder(dialect, i))
            .collect::<Vec<_>>();
        // timestamps are SQL literals, values after store_id are bound; rebuild simply
        let mut sql = format!(
            "INSERT INTO {} (id, store_id, created_at, updated_at",
            table.physical
        );
        for column in columns.iter().skip(4) {
            sql.push_str(", ");
            sql.push_str(column);
        }
        sql.push_str(") VALUES (");
        sql.push_str(&crate::plugin_data::placeholder(dialect, 1));
        if dialect == ecom_db::Dialect::Postgres {
            sql.push_str("::uuid");
        }
        sql.push_str(", ");
        sql.push_str(&crate::plugin_data::placeholder(dialect, 2));
        if dialect == ecom_db::Dialect::Postgres {
            sql.push_str("::uuid");
        }
        sql.push_str(", ");
        sql.push_str(now);
        sql.push_str(", ");
        sql.push_str(now);
        for i in 3..=binds.len() {
            sql.push_str(", ");
            sql.push_str(&crate::plugin_data::placeholder(dialect, i));
        }
        sql.push(')');
        let _ = marks;
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                crate::plugin_data::backend(dialect),
                sql,
                binds,
            ))
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        let mut out = row;
        out.push(("id".into(), storage::Value::Id(id.to_string())));
        written.push(out);
    }
    Ok(written)
}

async fn storage_update(
    state: &mut CallState,
    query: storage::UpdateQuery,
) -> Result<u64, HostError> {
    if query.filter.is_empty() {
        return Err(invalid("filter", "update requires a predicate"));
    }
    let (table, pool, tenant) = storage_table(state, &query.table).await?;
    let dialect = pool.dialect();
    let mut sets = Vec::new();
    let mut binds = Vec::new();
    for assignment in &query.set {
        if !table.columns.contains_key(&assignment.column) {
            return Err(invalid("set", "unknown column"));
        }
        binds.push(
            crate::plugin_data::bind_value(dialect, &assignment.value)
                .map_err(|_| invalid("set", "value is invalid"))?,
        );
        sets.push(format!(
            "{} = {}",
            assignment.column,
            crate::plugin_data::placeholder(dialect, binds.len())
        ));
    }
    for increment in &query.add {
        if !table.columns.contains_key(&increment.column) {
            return Err(invalid("add", "unknown column"));
        }
        binds.push(
            crate::plugin_data::bind_value(dialect, &increment.by)
                .map_err(|_| invalid("add", "value is invalid"))?,
        );
        sets.push(format!(
            "{0} = {0} + {1}",
            increment.column,
            crate::plugin_data::placeholder(dialect, binds.len())
        ));
    }
    if sets.is_empty() {
        return Err(invalid("set", "update needs a value"));
    }
    binds.push(crate::plugin_data::uuid_val(dialect, tenant.store_id()));
    let store_mark = crate::plugin_data::placeholder(dialect, binds.len());
    binds.push(crate::plugin_data::uuid_val(dialect, tenant.store_id()));
    let store_mark_inner = crate::plugin_data::placeholder(dialect, binds.len());
    let filter = crate::plugin_data::predicate_sql(dialect, &table, &query.filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    let limit = if query.limit == 0 { 1 } else { query.limit };
    let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
    let sql = format!(
        "UPDATE {physical} SET {} WHERE store_id = {store_mark}{cast} AND id IN (\
         SELECT id FROM {physical} WHERE store_id = {store_mark_inner}{cast} AND ({filter}) LIMIT {limit})",
        sets.join(", "),
        physical = table.physical,
    );
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    let result = tx
        .conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    Ok(result.rows_affected())
}

async fn storage_delete(
    state: &mut CallState,
    table_name: String,
    filter: storage::Predicate,
    limit: u32,
) -> Result<u64, HostError> {
    if filter.is_empty() {
        return Err(invalid("filter", "delete requires a predicate"));
    }
    let (table, pool, tenant) = storage_table(state, &table_name).await?;
    let dialect = pool.dialect();
    let mut binds = vec![
        crate::plugin_data::uuid_val(dialect, tenant.store_id()),
        crate::plugin_data::uuid_val(dialect, tenant.store_id()),
    ];
    let pred = crate::plugin_data::predicate_sql(dialect, &table, &filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    let limit = if limit == 0 { 1 } else { limit };
    let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
    let sql = format!(
        "DELETE FROM {physical} WHERE store_id = {}{cast} AND id IN (\
         SELECT id FROM {physical} WHERE store_id = {}{cast} AND ({pred}) LIMIT {limit})",
        crate::plugin_data::placeholder(dialect, 1),
        crate::plugin_data::placeholder(dialect, 2),
        physical = table.physical,
    );
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    let result = tx
        .conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    Ok(result.rows_affected())
}

fn read_cell(
    dialect: ecom_db::Dialect,
    row: &sea_orm::QueryResult,
    column: &str,
    ty: &str,
) -> storage::Value {
    match ty {
        "integer" => row
            .try_get::<i64>("", column)
            .map(storage::Value::Integer)
            .unwrap_or(storage::Value::Null),
        "boolean" => {
            let flag = if dialect == ecom_db::Dialect::Postgres {
                row.try_get::<bool>("", column).unwrap_or(false)
            } else {
                row.try_get::<i32>("", column).unwrap_or(0) != 0
            };
            storage::Value::Boolean(flag)
        }
        "uuid" | "ref" | "foreign" => {
            let id = match dialect {
                ecom_db::Dialect::Postgres => row.try_get::<String>("", column).ok(),
                ecom_db::Dialect::Sqlite => row
                    .try_get::<Vec<u8>>("", column)
                    .ok()
                    .and_then(|bytes| uuid::Uuid::from_slice(&bytes).ok())
                    .map(|id| id.to_string()),
            };
            id.map(storage::Value::Id).unwrap_or(storage::Value::Null)
        }
        _ => row
            .try_get::<String>("", column)
            .map(storage::Value::Text)
            .unwrap_or(storage::Value::Null),
    }
}

async fn storage_upsert(
    state: &mut CallState,
    query: storage::UpsertQuery,
) -> Result<Vec<storage::Row>, HostError> {
    if query.conflict.is_empty() {
        return Err(invalid("conflict", "upsert needs conflict columns"));
    }
    let (table, pool, tenant) = storage_table(state, &query.table).await?;
    for column in query.conflict.iter().chain(query.update.iter()) {
        if !table.columns.contains_key(column) {
            return Err(invalid("conflict", "unknown column"));
        }
    }
    let dialect = pool.dialect();
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    let mut written = Vec::new();
    for row in &query.rows {
        let id = uuid::Uuid::now_v7();
        let mut columns = vec!["id".to_string(), "store_id".to_string()];
        let mut binds = vec![
            crate::plugin_data::uuid_val(dialect, id),
            crate::plugin_data::uuid_val(dialect, tenant.store_id()),
        ];
        for (column, value) in row {
            if matches!(column.as_str(), "id" | "store_id" | "created_at" | "updated_at") {
                return Err(invalid("row", "reserved column"));
            }
            if !table.columns.contains_key(column) {
                return Err(invalid("row", "unknown column"));
            }
            columns.push(column.clone());
            binds.push(
                crate::plugin_data::bind_value(dialect, value)
                    .map_err(|_| invalid("row", "value is invalid"))?,
            );
        }
        let now = match dialect {
            ecom_db::Dialect::Postgres => "now()",
            ecom_db::Dialect::Sqlite => "datetime('now')",
        };
        let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
        let mut sql = format!(
            "INSERT INTO {} (id, store_id, created_at, updated_at",
            table.physical
        );
        for column in columns.iter().skip(2) {
            sql.push_str(", ");
            sql.push_str(column);
        }
        sql.push_str(&format!(
            ") VALUES ({}{cast}, {}{cast}, {now}, {now}",
            crate::plugin_data::placeholder(dialect, 1),
            crate::plugin_data::placeholder(dialect, 2)
        ));
        for i in 3..=binds.len() {
            sql.push_str(", ");
            sql.push_str(&crate::plugin_data::placeholder(dialect, i));
        }
        sql.push(')');
        let mut conflict = vec!["store_id".to_string()];
        conflict.extend(query.conflict.iter().cloned());
        sql.push_str(&format!(" ON CONFLICT ({}) DO UPDATE SET ", conflict.join(", ")));
        let updates = if query.update.is_empty() {
            query.conflict.clone()
        } else {
            query.update.clone()
        };
        let sets = updates
            .iter()
            .map(|column| format!("{column} = excluded.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&sets);
        sql.push_str(", updated_at = ");
        sql.push_str(now);
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                crate::plugin_data::backend(dialect),
                sql,
                binds,
            ))
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        written.push(row.clone());
    }
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    Ok(written)
}

async fn storage_aggregate(
    state: &mut CallState,
    query: storage::AggregateQuery,
) -> Result<Vec<storage::Row>, HostError> {
    let (table, pool, tenant) = storage_table(state, &query.table).await?;
    if query.aggregates.is_empty() {
        return Err(invalid("aggregates", "aggregate needs a function"));
    }
    let dialect = pool.dialect();
    let mut select = Vec::new();
    for column in &query.group_by {
        if !table.columns.contains_key(column) {
            return Err(invalid("group", "unknown column"));
        }
        select.push(column.clone());
    }
    for aggregate in &query.aggregates {
        let func = match aggregate.function {
            storage::AggregateFn::Count => "COUNT",
            storage::AggregateFn::Sum => "SUM",
            storage::AggregateFn::Min => "MIN",
            storage::AggregateFn::Max => "MAX",
            storage::AggregateFn::Avg => "AVG",
        };
        let expr = match &aggregate.column {
            Some(column) if table.columns.contains_key(column) => format!("{func}({column})"),
            Some(_) => return Err(invalid("aggregates", "unknown column")),
            None if aggregate.function == storage::AggregateFn::Count => "COUNT(*)".into(),
            None => return Err(invalid("aggregates", "aggregate needs a column")),
        };
        if !ecom_db::schema::declarative::logical_name_ok(&aggregate.alias) {
            return Err(invalid("alias", "alias is invalid"));
        }
        select.push(format!("{expr} AS {}", aggregate.alias));
    }
    let mut binds = vec![crate::plugin_data::uuid_val(dialect, tenant.store_id())];
    let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
    let mut sql = format!(
        "SELECT {} FROM {} WHERE store_id = {}{cast}",
        select.join(", "),
        table.physical,
        crate::plugin_data::placeholder(dialect, 1)
    );
    let filter = crate::plugin_data::predicate_sql(dialect, &table, &query.filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    if !filter.is_empty() {
        sql.push_str(" AND (");
        sql.push_str(&filter);
        sql.push(')');
    }
    if !query.group_by.is_empty() {
        sql.push_str(" GROUP BY ");
        sql.push_str(&query.group_by.join(", "));
    }
    let limit = if query.limit == 0 { 50 } else { query.limit.min(200) };
    sql.push_str(&format!(" LIMIT {limit}"));
    let db = ecom_kernel::Db::new(pool);
    let tx = db
        .begin_read(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be read"))?;
    let rows = tx
        .conn()
        .query_all_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|e| unavailable(&e.to_string()))?;
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be read"))?;
    let mut out = Vec::new();
    for row in rows {
        let mut cells = Vec::new();
        for column in &query.group_by {
            cells.push((
                column.clone(),
                read_cell(
                    dialect,
                    &row,
                    column,
                    table.columns.get(column).map(String::as_str).unwrap_or("text"),
                ),
            ));
        }
        for aggregate in &query.aggregates {
            let value = if aggregate.function == storage::AggregateFn::Count {
                row.try_get::<i64>("", aggregate.alias.as_str())
                    .map(storage::Value::Integer)
                    .unwrap_or(storage::Value::Null)
            } else {
                row.try_get::<i64>("", aggregate.alias.as_str())
                    .map(storage::Value::Integer)
                    .or_else(|_| {
                        row.try_get::<String>("", aggregate.alias.as_str())
                            .map(storage::Value::Text)
                    })
                    .unwrap_or(storage::Value::Null)
            };
            cells.push((aggregate.alias.clone(), value));
        }
        out.push(cells);
    }
    Ok(out)
}

async fn storage_batch(
    state: &mut CallState,
    statements: Vec<storage::Statement>,
) -> Result<Vec<u64>, HostError> {
    let call = state.call()?;
    if !call.granted("storage", "") {
        return Err(denied("storage"));
    }
    let tenant = call.tenant.clone();
    let pool = call.pool.clone();
    let plugin = call.manifest.id.clone();
    let schema = crate::plugin_data::plugin_schema(&pool, &plugin)
        .await
        .map_err(|err| unavailable(&err.message))?;
    let db = ecom_kernel::Db::new(pool.clone());
    let tx = db
        .begin(&tenant)
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    let mut out = Vec::new();
    for statement in statements {
        let result = batch_statement(&tx, pool.dialect(), &tenant, &schema, statement).await;
        match result {
            Ok(count) => out.push(count),
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(err);
            }
        }
    }
    tx.commit()
        .await
        .map_err(|_| unavailable("plugin table could not be written"))?;
    Ok(out)
}

async fn batch_statement(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    schema: &[crate::plugin_data::TableSchema],
    statement: storage::Statement,
) -> Result<u64, HostError> {
    match statement {
        storage::Statement::Insert((table, rows)) => {
            let table = crate::plugin_data::resolve_table(schema, &table)
                .map_err(|_| denied("table is not in this plugin schema"))?
                .clone();
            Ok(insert_rows(tx, dialect, tenant, &table, rows).await?.len() as u64)
        }
        storage::Statement::Update(query) => {
            if query.filter.is_empty() {
                return Err(invalid("filter", "update requires a predicate"));
            }
            run_update(tx, dialect, tenant, schema, query).await
        }
        storage::Statement::Delete((table, filter, limit)) => {
            run_delete(tx, dialect, tenant, schema, table, filter, limit).await
        }
        storage::Statement::Upsert(query) => {
            run_upsert(tx, dialect, tenant, schema, query).await
        }
    }
}

async fn run_update(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    schema: &[crate::plugin_data::TableSchema],
    query: storage::UpdateQuery,
) -> Result<u64, HostError> {
    let table = crate::plugin_data::resolve_table(schema, &query.table)
        .map_err(|_| denied("table is not in this plugin schema"))?;
    let mut sets = Vec::new();
    let mut binds = Vec::new();
    for assignment in &query.set {
        if !table.columns.contains_key(&assignment.column) {
            return Err(invalid("set", "unknown column"));
        }
        binds.push(
            crate::plugin_data::bind_value(dialect, &assignment.value)
                .map_err(|_| invalid("set", "value is invalid"))?,
        );
        sets.push(format!(
            "{} = {}",
            assignment.column,
            crate::plugin_data::placeholder(dialect, binds.len())
        ));
    }
    for increment in &query.add {
        if !table.columns.contains_key(&increment.column) {
            return Err(invalid("add", "unknown column"));
        }
        binds.push(
            crate::plugin_data::bind_value(dialect, &increment.by)
                .map_err(|_| invalid("add", "value is invalid"))?,
        );
        sets.push(format!(
            "{0} = {0} + {1}",
            increment.column,
            crate::plugin_data::placeholder(dialect, binds.len())
        ));
    }
    if sets.is_empty() {
        return Err(invalid("set", "update needs a value"));
    }
    binds.push(crate::plugin_data::uuid_val(dialect, tenant.store_id()));
    let store_mark = crate::plugin_data::placeholder(dialect, binds.len());
    binds.push(crate::plugin_data::uuid_val(dialect, tenant.store_id()));
    let store_mark_inner = crate::plugin_data::placeholder(dialect, binds.len());
    let filter = crate::plugin_data::predicate_sql(dialect, table, &query.filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    let limit = if query.limit == 0 { 1 } else { query.limit };
    let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
    let sql = format!(
        "UPDATE {physical} SET {} WHERE store_id = {store_mark}{cast} AND id IN (\
         SELECT id FROM {physical} WHERE store_id = {store_mark_inner}{cast} AND ({filter}) LIMIT {limit})",
        sets.join(", "),
        physical = table.physical,
    );
    let result = tx
        .conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|e| unavailable(&e.to_string()))?;
    Ok(result.rows_affected())
}

async fn run_delete(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    schema: &[crate::plugin_data::TableSchema],
    table_name: String,
    filter: storage::Predicate,
    limit: u32,
) -> Result<u64, HostError> {
    if filter.is_empty() {
        return Err(invalid("filter", "delete requires a predicate"));
    }
    let table = crate::plugin_data::resolve_table(schema, &table_name)
        .map_err(|_| denied("table is not in this plugin schema"))?;
    let mut binds = vec![
        crate::plugin_data::uuid_val(dialect, tenant.store_id()),
        crate::plugin_data::uuid_val(dialect, tenant.store_id()),
    ];
    let pred = crate::plugin_data::predicate_sql(dialect, table, &filter, &mut binds)
        .map_err(|_| invalid("filter", "predicate is invalid"))?;
    let limit = if limit == 0 { 1 } else { limit };
    let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
    let sql = format!(
        "DELETE FROM {physical} WHERE store_id = {}{cast} AND id IN (\
         SELECT id FROM {physical} WHERE store_id = {}{cast} AND ({pred}) LIMIT {limit})",
        crate::plugin_data::placeholder(dialect, 1),
        crate::plugin_data::placeholder(dialect, 2),
        physical = table.physical,
    );
    let result = tx
        .conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::plugin_data::backend(dialect),
            sql,
            binds,
        ))
        .await
        .map_err(|e| unavailable(&e.to_string()))?;
    Ok(result.rows_affected())
}

async fn run_upsert(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    schema: &[crate::plugin_data::TableSchema],
    query: storage::UpsertQuery,
) -> Result<u64, HostError> {
    let table = crate::plugin_data::resolve_table(schema, &query.table)
        .map_err(|_| denied("table is not in this plugin schema"))?
        .clone();
    let db_rows = storage_upsert_rows(tx, dialect, tenant, &table, query).await?;
    Ok(db_rows)
}

async fn storage_upsert_rows(
    tx: &ecom_kernel::Tx,
    dialect: ecom_db::Dialect,
    tenant: &ecom_kernel::TenantContext,
    table: &crate::plugin_data::TableSchema,
    query: storage::UpsertQuery,
) -> Result<u64, HostError> {
    let mut count = 0;
    for row in &query.rows {
        let id = uuid::Uuid::now_v7();
        let mut columns = vec!["id".to_string(), "store_id".to_string()];
        let mut binds = vec![
            crate::plugin_data::uuid_val(dialect, id),
            crate::plugin_data::uuid_val(dialect, tenant.store_id()),
        ];
        for (column, value) in row {
            columns.push(column.clone());
            binds.push(
                crate::plugin_data::bind_value(dialect, value)
                    .map_err(|_| invalid("row", "value is invalid"))?,
            );
        }
        let now = match dialect {
            ecom_db::Dialect::Postgres => "now()",
            ecom_db::Dialect::Sqlite => "datetime('now')",
        };
        let cast = if dialect == ecom_db::Dialect::Postgres { "::uuid" } else { "" };
        let mut sql = format!(
            "INSERT INTO {} (id, store_id, created_at, updated_at",
            table.physical
        );
        for column in columns.iter().skip(2) {
            sql.push_str(", ");
            sql.push_str(column);
        }
        sql.push_str(&format!(
            ") VALUES ({}{cast}, {}{cast}, {now}, {now}",
            crate::plugin_data::placeholder(dialect, 1),
            crate::plugin_data::placeholder(dialect, 2)
        ));
        for i in 3..=binds.len() {
            sql.push_str(", ");
            sql.push_str(&crate::plugin_data::placeholder(dialect, i));
        }
        sql.push(')');
        let mut conflict = vec!["store_id".to_string()];
        conflict.extend(query.conflict.iter().cloned());
        let updates = if query.update.is_empty() {
            query.conflict.clone()
        } else {
            query.update.clone()
        };
        let sets = updates
            .iter()
            .map(|column| format!("{column} = excluded.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(
            " ON CONFLICT ({}) DO UPDATE SET {sets}, updated_at = {now}",
            conflict.join(", ")
        ));
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                crate::plugin_data::backend(dialect),
                sql,
                binds,
            ))
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        count += 1;
    }
    Ok(count)
}

impl events::Host for CallState {
    deny! {
        publish(name: String, subject: Option<String>, payload: String) -> String;
    }
}

impl jobs::Host for CallState {
    deny! {
        enqueue(request: jobs::EnqueueRequest) -> String;
        cancel(id: String) -> bool;
        checkpoint(value: String) -> ();
    }
}

impl cache::Host for CallState {
    fn request_get(&mut self, _key: String) -> wasmtime::Result<Option<Vec<u8>>> {
        refuse("cache.request-get")
    }

    deny! {
        get(key: String) -> Option<Vec<u8>>;
        set(key: String, value: Vec<u8>, ttl_seconds: u32) -> ();
        delete(key: String) -> ();
        request_set(key: String, value: Vec<u8>) -> ();
    }
}

impl files::Host for CallState {
    deny! {
        put(filename: String, content_type: String, body: Vec<u8>) -> files::StoredFile;
        get(id: String) -> Vec<u8>;
        delete(id: String) -> ();
        signed_url(id: String, expires_in_seconds: u32) -> String;
    }
}

impl telemetry::Host for CallState {
    fn log(&mut self, _: telemetry::Level, _: String, _: Kv) -> wasmtime::Result<()> {
        refuse("telemetry.log")
    }

    fn counter(&mut self, _: String, _: u64, _: Kv) -> wasmtime::Result<()> {
        refuse("telemetry.counter")
    }

    fn histogram(&mut self, _: String, _: f64, _: Kv) -> wasmtime::Result<()> {
        refuse("telemetry.histogram")
    }
}
