use ecom_plugin_sdk::ecom::plugin::types::Refusal;
use ecom_plugin_sdk::ecom::plugin::{config, context, crypto, http};
use ecom_plugin_sdk::exports::ecom::plugin::payment_provider::{
    AgentHandler, AgentRequirement, Failure, FailureKind, Guest as PaymentProvider,
    ModificationAction, ModificationEvent, PaymentEvent, PaymentResult, PaymentSource, Session,
    SessionAction, SessionEvent, SessionRequest, SessionState, SessionStatus, Settlement,
    SetupSession, WebhookBatch, WebhookResult,
};
use ecom_plugin_sdk::prelude::*;
use serde_json::{Value, json};

const API: &str = "https://api.stripe.com";
const VERSION: &str = "2026-12-16.endive";
const TOLERANCE_SECS: i64 = 300;

struct Stripe;

impl Plugin for Stripe {}

fn refused(code: &str, message: &str) -> PluginError {
    PluginError::Refused(Refusal { code: code.into(), message: message.into(), details: "{}".into() })
}

fn unsupported<T>() -> Result<T, PluginError> {
    Err(PluginError::Unsupported)
}

/// Stripe's number of decimals for `currency`, or `None` when this plugin does not take it.
fn exponent(currency: &str) -> Option<u32> {
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    match currency {
        "BIF" | "CLP" | "DJF" | "GNF" | "JPY" | "KMF" | "KRW" | "MGA" | "PYG" | "RWF" | "VND" | "VUV" | "XAF"
        | "XOF" | "XPF" => Some(0),
        // Stripe no longer documents how these three-decimal currencies scale.
        "BHD" | "JOD" | "KWD" | "OMR" | "TND" | "IQD" | "LYD" => None,
        _ => Some(2),
    }
}

/// The exact Stripe minor units of `money`. Amounts Stripe cannot express are refused.
fn minor_units(money: &Money) -> Result<i64, PluginError> {
    let currency = money.currency.as_str();
    let places = exponent(currency).ok_or_else(|| refused("unsupported_currency", "currency is not supported"))? as usize;
    let inexact = || refused("inexact_amount", "amount cannot be charged exactly");
    let (whole, fraction) = money.amount.split_once('.').unwrap_or((&money.amount, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        return Err(inexact());
    }
    let (kept, dropped) = fraction.split_at(fraction.len().min(places));
    if dropped.bytes().any(|b| b != b'0') {
        return Err(inexact());
    }
    let mut units: i64 = 0;
    for b in whole.bytes().chain(kept.bytes()).chain(std::iter::repeat_n(b'0', places - kept.len())) {
        units = units.checked_mul(10).and_then(|u| u.checked_add(i64::from(b - b'0'))).ok_or_else(inexact)?;
    }
    if units <= 0 || (matches!(currency, "ISK" | "UGX") && units % 100 != 0) {
        return Err(inexact());
    }
    Ok(units)
}

fn money(units: i64, currency: &str) -> Money {
    let currency = currency.to_ascii_uppercase();
    let amount = match exponent(&currency) {
        Some(0) => units.to_string(),
        Some(_) if units >= 0 => format!("{}.{:02}", units / 100, units % 100),
        // Unreadable amounts are flagged for review by the core.
        _ => "invalid".into(),
    };
    Money { amount, currency }
}

fn secret(key: &str) -> Result<String, PluginError> {
    match config::binding_secret(key) {
        Ok(Some(value)) if !value.is_empty() => Ok(value),
        Ok(_) => Err(refused("missing_secret", "Stripe is not configured")),
        Err(_) => Err(PluginError::Unavailable("Stripe secret is unavailable".into())),
    }
}

/// A Stripe object id that is safe in a URL path.
fn object_id(id: &str) -> Result<&str, PluginError> {
    if !id.is_empty() && id.len() <= 255 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(id)
    } else {
        Err(refused("invalid_reference", "Stripe reference is invalid"))
    }
}

enum CallError {
    /// Stripe answered with a client error.
    Rejected { status: u16, code: Option<String>, message: String },
    Other(PluginError),
}

impl From<PluginError> for CallError {
    fn from(e: PluginError) -> Self {
        Self::Other(e)
    }
}

impl From<CallError> for PluginError {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Rejected { code, message, .. } => refused(code.as_deref().unwrap_or("stripe_error"), &message),
            CallError::Other(e) => e,
        }
    }
}

fn call(method: &str, path: &str, key: Option<&str>, form: &[(&str, &str)]) -> Result<Value, CallError> {
    let token = secret("secret_key")?;
    let mut headers = vec![
        ("authorization".to_string(), format!("Bearer {token}")),
        ("stripe-version".to_string(), VERSION.to_string()),
    ];
    let body = match key {
        Some(key) => {
            if key.is_empty() {
                return Err(refused("missing_idempotency_key", "an idempotency key is required").into());
            }
            headers.push(("idempotency-key".into(), key.into()));
            headers.push(("content-type".into(), "application/x-www-form-urlencoded".into()));
            Some(form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish().into_bytes())
        }
        None => None,
    };
    let request = http::Request { method: method.into(), url: format!("{API}{path}"), headers, body, timeout_ms: None };
    let mut response = http::send(&request);
    // A conflict or rate limit did not act, so the same request is sent once more.
    if response.as_ref().is_ok_and(|r| matches!(r.status, 409 | 429)) {
        response = http::send(&request);
    }
    let response = response.map_err(|e| match e {
        HostError::Denied(_) | HostError::Invalid(_) if key.is_none() => PluginError::Unavailable("Stripe request was refused".into()),
        HostError::Invalid(_) => refused("invalid_request", "Stripe request is invalid"),
        _ => PluginError::Ambiguous("Stripe could not be reached".into()),
    })?;
    let parsed: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    match response.status {
        200..=299 if parsed.is_object() => Ok(parsed),
        409 => Err(PluginError::Unavailable("Stripe is handling the same request".into()).into()),
        429 => Err(PluginError::RateLimited(1).into()),
        400..=499 => {
            let error = &parsed["error"];
            Err(CallError::Rejected {
                status: response.status,
                code: error["code"].as_str().or(error["type"].as_str()).map(str::to_string),
                message: error["message"].as_str().unwrap_or("Stripe refused the request").chars().take(300).collect(),
            })
        }
        _ => Err(PluginError::Ambiguous("Stripe did not confirm the request".into()).into()),
    }
}

fn get(path: &str) -> Result<Value, CallError> {
    call("GET", path, None, &[])
}

fn post(ctx: &CallContext, path: &str, form: &[(&str, &str)]) -> Result<Value, CallError> {
    call("POST", path, Some(&ctx.idempotency_key), form)
}

fn checkout(id: &str) -> Result<Value, CallError> {
    let session = get(&format!("/v1/checkout/sessions/{}?expand[]=payment_intent", object_id(id)?))?;
    if session["id"] != id {
        return Err(PluginError::Ambiguous("Stripe returned another session".into()).into());
    }
    Ok(session)
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn failure(kind: FailureKind, code: Option<String>, message: &str) -> Failure {
    Failure { kind, reason_code: code, message: message.into() }
}

/// What became of a Checkout session retrieved with its payment intent.
fn settlement(session: &Value) -> Settlement {
    let intent = &session["payment_intent"];
    let intent_status = intent["status"].as_str().unwrap_or_default();
    let reference = text(&intent["id"]).or_else(|| text(intent));
    let total = money(session["amount_total"].as_i64().unwrap_or(-1), session["currency"].as_str().unwrap_or_default());
    let held = |field: &str| match (intent[field].as_i64(), intent["currency"].as_str()) {
        (Some(units), Some(currency)) => money(units, currency),
        _ => total.clone(),
    };
    let (status, captured, amount) = match session["status"].as_str() {
        Some("open") => (SessionStatus::Pending, false, total.clone()),
        Some("expired") => (SessionStatus::Expired, false, total.clone()),
        Some("complete") => match intent_status {
            "succeeded" if session["payment_status"] == "paid" => (SessionStatus::Completed, true, held("amount_received")),
            "requires_capture" => (SessionStatus::Completed, false, held("amount_capturable")),
            "canceled" => (SessionStatus::Canceled, false, total.clone()),
            _ => (SessionStatus::Processing, false, total.clone()),
        },
        _ => (SessionStatus::Processing, false, total.clone()),
    };
    let capture_reference = if captured { text(&intent["latest_charge"]).or_else(|| reference.clone()) } else { None };
    Settlement {
        status,
        reference,
        captured,
        amount: Some(amount),
        capture_reference,
        source: None,
        billing_address: None,
        failure: None,
        provider_data: "{}".into(),
    }
}

/// `url` with `session=<id>` added to its query.
fn returning(url: &str, id: &str) -> String {
    let (base, fragment) = url.split_once('#').map_or((url, None), |(b, f)| (b, Some(f)));
    let separator = match base.split_once('?') {
        None => "?",
        Some((_, "")) => "",
        Some(_) if base.ends_with('&') => "",
        Some(_) => "&",
    };
    let pair = form_urlencoded::Serializer::new(String::new()).append_pair("session", id).finish();
    match fragment {
        Some(f) => format!("{base}{separator}{pair}#{f}"),
        None => format!("{base}{separator}{pair}"),
    }
}

fn result(outcome: Outcome, reference: &str, operation: Option<String>, object: &Value) -> PaymentResult {
    PaymentResult {
        outcome,
        reference: Some(reference.into()),
        operation_reference: operation,
        failure: None,
        risk: None,
        source: None,
        test: object["livemode"] != true,
        provider_data: "{}".into(),
    }
}

/// Send a money-moving call. Unconfirmed answers become `unknown`.
fn modify(ctx: &CallContext, request: &ModifyRequest, path: &str, form: &[(&str, &str)]) -> Result<Result<Value, PaymentResult>, PluginError> {
    match post(ctx, path, form) {
        Ok(object) => Ok(Ok(object)),
        Err(CallError::Other(PluginError::Ambiguous(_))) => Ok(Err(result(Outcome::Unknown, &request.reference, None, &Value::Null))),
        Err(CallError::Rejected { status, code, message }) => {
            let kind = if status == 402 { FailureKind::Declined } else { FailureKind::ProcessingError };
            let mut failed = result(Outcome::Failed, &request.reference, None, &Value::Null);
            failed.failure = Some(failure(kind, code, &message));
            Ok(Err(failed))
        }
        Err(CallError::Other(e)) => Err(e),
    }
}

fn amount_of(request: &ModifyRequest) -> Result<String, PluginError> {
    let amount = request.amount.as_ref().ok_or_else(|| refused("missing_amount", "an amount is required"))?;
    minor_units(amount).map(|u| u.to_string())
}

fn verified(headers: &[(String, String)], body: &[u8], secret: &str) -> bool {
    let Some((_, header)) = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("stripe-signature")) else {
        return false;
    };
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for entry in header.split(',') {
        match entry.trim().split_once('=') {
            Some(("t", t)) if timestamp.is_none() => timestamp = Some(t),
            Some(("t", _)) => return false,
            Some(("v1", v)) => signatures.push(v),
            _ => {}
        }
    }
    let Some(t) = timestamp else { return false };
    let Some(at) = t.bytes().all(|b| b.is_ascii_digit()).then(|| t.parse::<i64>().ok()).flatten() else {
        return false;
    };
    if (context::now() / 1000).abs_diff(at) > TOLERANCE_SECS as u64 {
        return false;
    }
    let mut signed = Vec::with_capacity(t.len() + 1 + body.len());
    signed.extend_from_slice(t.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(body);
    let expected: String = crypto::hmac(crypto::Digest::Sha256, secret.as_bytes(), &signed)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    signatures.iter().fold(false, |found, s| crypto::constant_time_eq(s.as_bytes(), expected.as_bytes()) | found)
}

fn session_event(action: SessionAction, id: String, settlement: Settlement) -> PaymentEvent {
    PaymentEvent::Session(SessionEvent { action, session_external_id: id, settlement })
}

fn events(kind: &str, object: &Value) -> Result<Vec<PaymentEvent>, CallError> {
    let id = || text(&object["id"]).ok_or_else(|| refused("invalid_event", "event has no object"));
    Ok(match kind {
        "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
            let id = id()?;
            let settled = settlement(&checkout(&id)?);
            let action = match settled.status {
                SessionStatus::Completed if settled.captured => SessionAction::Captured,
                SessionStatus::Completed => SessionAction::Authorized,
                SessionStatus::Processing => SessionAction::Processing,
                SessionStatus::Canceled | SessionStatus::Expired => SessionAction::Canceled,
                SessionStatus::Failed => SessionAction::Failed,
                SessionStatus::Pending => return Ok(Vec::new()),
            };
            vec![session_event(action, id, settled)]
        }
        "checkout.session.async_payment_failed" => {
            let mut settled = settlement(object);
            settled.status = SessionStatus::Failed;
            settled.captured = false;
            settled.failure = Some(failure(FailureKind::Declined, None, "the payment failed"));
            vec![session_event(SessionAction::Failed, id()?, settled)]
        }
        "checkout.session.expired" => {
            let mut settled = settlement(object);
            settled.status = SessionStatus::Canceled;
            settled.captured = false;
            vec![session_event(SessionAction::Canceled, id()?, settled)]
        }
        "refund.created" | "refund.updated" | "refund.failed" | "charge.refund.updated" => {
            let action = match object["status"].as_str() {
                Some("succeeded") => ModificationAction::RefundSucceeded,
                Some("failed" | "canceled") => ModificationAction::RefundFailed,
                _ => return Ok(Vec::new()),
            };
            vec![PaymentEvent::Modification(ModificationEvent {
                action,
                reference: id()?,
                payment_reference: text(&object["payment_intent"]),
                provider_data: "{}".into(),
            })]
        }
        "payment_intent.succeeded" | "payment_intent.canceled" => {
            let pi = id()?;
            let (action, reference) = if kind == "payment_intent.succeeded" {
                (ModificationAction::CaptureSucceeded, text(&object["latest_charge"]).unwrap_or_else(|| pi.clone()))
            } else {
                (ModificationAction::VoidSucceeded, pi.clone())
            };
            vec![PaymentEvent::Modification(ModificationEvent {
                action,
                reference,
                payment_reference: Some(pi),
                provider_data: "{}".into(),
            })]
        }
        _ => Vec::new(),
    })
}

impl PaymentProvider for Stripe {
    fn available(_ctx: CallContext, _binding: Binding, purchase: Purchase) -> Result<bool, PluginError> {
        Ok(minor_units(&purchase.total).is_ok())
    }

    fn authorize(_: CallContext, _: Binding, _: ChargeRequest) -> Result<PaymentResult, PluginError> {
        unsupported()
    }

    fn charge(_: CallContext, _: Binding, _: ChargeRequest) -> Result<PaymentResult, PluginError> {
        unsupported()
    }

    fn capture(ctx: CallContext, _: Binding, request: ModifyRequest) -> Result<PaymentResult, PluginError> {
        let pi = object_id(&request.reference)?;
        let amount = amount_of(&request)?;
        let intent = match modify(&ctx, &request, &format!("/v1/payment_intents/{pi}/capture"), &[("amount_to_capture", &amount)])? {
            Ok(intent) => intent,
            Err(done) => return Ok(done),
        };
        let outcome = match intent["status"].as_str() {
            Some("succeeded") => Outcome::Succeeded,
            Some("processing") => Outcome::Requested,
            _ => Outcome::Unknown,
        };
        let operation = text(&intent["latest_charge"]).or_else(|| Some(pi.to_string()));
        Ok(result(outcome, pi, operation, &intent))
    }

    fn void(ctx: CallContext, _: Binding, request: ModifyRequest) -> Result<PaymentResult, PluginError> {
        let pi = object_id(&request.reference)?;
        let intent = match modify(&ctx, &request, &format!("/v1/payment_intents/{pi}/cancel"), &[])? {
            Ok(intent) => intent,
            Err(done) => return Ok(done),
        };
        let outcome = if intent["status"] == "canceled" { Outcome::Succeeded } else { Outcome::Unknown };
        Ok(result(outcome, pi, Some(pi.to_string()), &intent))
    }

    fn refund(ctx: CallContext, _: Binding, request: ModifyRequest) -> Result<PaymentResult, PluginError> {
        let pi = object_id(&request.reference)?;
        let amount = amount_of(&request)?;
        let refund = match modify(&ctx, &request, "/v1/refunds", &[("payment_intent", pi), ("amount", &amount)])? {
            Ok(refund) => refund,
            Err(done) => return Ok(done),
        };
        let outcome = match refund["status"].as_str() {
            Some("succeeded") => Outcome::Succeeded,
            Some("pending" | "requires_action") => Outcome::Requested,
            Some("failed" | "canceled") => Outcome::Failed,
            _ => Outcome::Unknown,
        };
        let mut out = result(outcome, pi, text(&refund["id"]), &refund);
        // Refund objects carry no livemode.
        out.test = secret("secret_key").is_ok_and(|k| !k.contains("_live_"));
        if outcome == Outcome::Failed {
            out.failure = Some(failure(FailureKind::ProcessingError, text(&refund["failure_reason"]), "the refund failed"));
        }
        Ok(out)
    }

    fn dashboard_url(_: CallContext, _: Binding, _: String) -> Option<String> {
        None
    }

    fn create_session(ctx: CallContext, _: Binding, request: SessionRequest) -> Result<SessionState, PluginError> {
        let units = minor_units(&request.amount)?.to_string();
        let currency = request.amount.currency.to_ascii_lowercase();
        let back = request.return_url.as_deref().ok_or_else(|| refused("missing_return_url", "a return URL is required"))?;
        let back = returning(back, &request.session_id);
        let capture = if request.capture_immediately { "automatic" } else { "manual" };
        let session = post(
            &ctx,
            "/v1/checkout/sessions",
            &[
                ("mode", "payment"),
                ("line_items[0][price_data][currency]", &currency),
                ("line_items[0][price_data][unit_amount]", &units),
                ("line_items[0][price_data][product_data][name]", "Order total"),
                ("line_items[0][quantity]", "1"),
                ("client_reference_id", &request.session_id),
                ("payment_intent_data[capture_method]", capture),
                ("adaptive_pricing[enabled]", "false"),
                ("success_url", &back),
                ("cancel_url", &back),
            ],
        )?;
        let external_id = text(&session["id"]).ok_or_else(|| PluginError::Ambiguous("Stripe returned no session".into()))?;
        let status = match session["status"].as_str() {
            Some("expired") => SessionStatus::Expired,
            _ => SessionStatus::Pending,
        };
        let client_data = match text(&session["url"]) {
            Some(url) => json!({ "redirect_url": url }),
            None if status == SessionStatus::Expired => json!({}),
            None => return Err(PluginError::Ambiguous("Stripe returned no checkout page".into())),
        };
        Ok(SessionState {
            external_id,
            status,
            client_data: client_data.to_string(),
            provider_data: "{}".into(),
            expires_at: session["expires_at"].as_i64().and_then(|s| s.checked_mul(1000)),
        })
    }

    fn update_session(_: CallContext, _: Binding, _: Session, _: SessionRequest) -> Result<SessionState, PluginError> {
        unsupported()
    }

    fn complete_session(_: CallContext, _: Binding, session: Session, _client_data: String) -> Result<Settlement, PluginError> {
        let id = session.external_id.as_deref().ok_or_else(|| refused("invalid_reference", "session has no Stripe id"))?;
        let found = checkout(id)?;
        if found["client_reference_id"] != session.id.as_str() {
            return Err(refused("invalid_reference", "Stripe session belongs to another payment"));
        }
        Ok(settlement(&found))
    }

    fn cancel_session(ctx: CallContext, _: Binding, session: Session) -> Result<bool, PluginError> {
        let Some(id) = session.external_id.as_deref() else { return Ok(true) };
        match post(&ctx, &format!("/v1/checkout/sessions/{}/expire", object_id(id)?), &[]) {
            Ok(_) => Ok(true),
            Err(CallError::Rejected { status: 400, .. }) => Ok(checkout(id)?["status"] == "expired"),
            Err(e) => Err(e.into()),
        }
    }

    fn create_setup_session(_: CallContext, _: Binding, _: SetupSession, _: String) -> Result<SessionState, PluginError> {
        unsupported()
    }

    fn complete_setup_session(_: CallContext, _: Binding, _: SetupSession, _: String) -> Result<PaymentSource, PluginError> {
        unsupported()
    }

    fn remove_source(_: CallContext, _: Binding, _: PaymentSource) -> Result<(), PluginError> {
        unsupported()
    }

    fn parse_webhook(_: CallContext, _: Binding, headers: Vec<(String, String)>, body: Vec<u8>) -> Result<WebhookResult, PluginError> {
        let secret = match config::binding_secret("webhook_secret") {
            Ok(Some(secret)) if !secret.is_empty() => secret,
            Ok(_) => return Ok(WebhookResult::BadSignature),
            Err(_) => return Ok(WebhookResult::RetryLater),
        };
        if !verified(&headers, &body, &secret) {
            return Ok(WebhookResult::BadSignature);
        }
        let event: Value = serde_json::from_slice(&body).map_err(|_| refused("invalid_event", "event is not JSON"))?;
        let event_id = text(&event["id"]).ok_or_else(|| refused("invalid_event", "event has no id"))?;
        let kind = event["type"].as_str().unwrap_or_default();
        match events(kind, &event["data"]["object"]) {
            Ok(events) if events.is_empty() => Ok(WebhookResult::Ignored),
            Ok(events) => Ok(WebhookResult::Accepted(WebhookBatch { event_id, events })),
            Err(CallError::Other(PluginError::Refused(r))) if r.code == "invalid_event" || r.code == "invalid_reference" => {
                Err(PluginError::Refused(r))
            }
            Err(_) => Ok(WebhookResult::RetryLater),
        }
    }

    fn agent_handlers(_: CallContext, _: Binding) -> Result<Vec<AgentHandler>, PluginError> {
        Ok(Vec::new())
    }

    fn agent_requirements(_: CallContext, _: Binding) -> Result<Vec<AgentRequirement>, PluginError> {
        Ok(Vec::new())
    }
}

ecom_plugin_sdk::export_plugin!(Stripe);
