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
    deny! {
        get(resource_type: String, id: String) -> String;
        get_many(resource_type: String, ids: Vec<String>) -> Vec<String>;
        list(resource_type: String, query: data::Query) -> data::Page;
        create(resource_type: String, body: String) -> String;
        update(resource_type: String, id: String, patch: String) -> String;
        delete(resource_type: String, id: String) -> ();
        invoke(workflow: String, input: String) -> String;
        get_custom_fields(resource_type: String, ids: Vec<String>) -> Vec<(String, String)>;
        set_custom_field(resource_type: String, id: String, key: String, value: Option<String>) -> ();
        get_external_ref(resource_type: String, id: String) -> Option<String>;
        find_by_external_ref(resource_type: String, external_id: String) -> Option<String>;
        set_external_ref(resource_type: String, id: String, external_id: Option<String>) -> ();
    }
}

impl storage::Host for CallState {
    deny! {
        select(query: storage::SelectQuery) -> storage::SelectResult;
        aggregate_rows(query: storage::AggregateQuery) -> Vec<storage::Row>;
        insert(table: String, rows: Vec<storage::Row>) -> Vec<storage::Row>;
        upsert(query: storage::UpsertQuery) -> Vec<storage::Row>;
        update(query: storage::UpdateQuery) -> u64;
        delete(table: String, filter: storage::Predicate, limit: u32) -> u64;
        batch(statements: Vec<storage::Statement>) -> Vec<u64>;
    }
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
