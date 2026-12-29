//! A stateful local stand-in for the Stripe Checkout API.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};

pub const SECRET_KEY: &str = "sk_test_local_mock";
pub const WEBHOOK_SECRET: &str = "whsec_local_mock";
pub const API_VERSION: &str = "2026-12-16.endive";

/// A request the mock received on its API.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub idempotency_key: Option<String>,
    pub form: BTreeMap<String, String>,
}

#[derive(Default)]
struct Inner {
    base: String,
    secret_key: String,
    webhook_secret: String,
    webhook_url: Option<String>,
    seq: u64,
    sessions: BTreeMap<String, Value>,
    intents: BTreeMap<String, Value>,
    refunds: BTreeMap<String, Value>,
    idempotent: HashMap<String, (String, Vec<u8>, u16, Value)>,
    requests: Vec<Recorded>,
    events: Vec<Value>,
    fail: Option<(u16, usize)>,
    lose: bool,
    delay: Duration,
    mismatch: Option<(i64, Option<String>)>,
}

#[derive(Clone)]
pub struct StripeMock {
    inner: Arc<Mutex<Inner>>,
    server: Option<Arc<tokio::task::JoinHandle<()>>>,
}

impl Drop for StripeMock {
    fn drop(&mut self) {
        if let Some(server) = &self.server
            && Arc::strong_count(server) == 1
        {
            server.abort();
        }
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A `Stripe-Signature` header value for `body`.
pub fn signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body);
    let hex: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
    format!("t={timestamp},v1={hex}")
}

impl StripeMock {
    /// Start a mock on a free local port.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let mut mock = Self::new(&format!("http://{}", listener.local_addr().expect("mock address")));
        let router = mock.router();
        mock.server = Some(Arc::new(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        })));
        mock
    }

    pub fn new(base: &str) -> Self {
        let inner = Inner {
            base: base.trim_end_matches('/').to_string(),
            secret_key: SECRET_KEY.into(),
            webhook_secret: WEBHOOK_SECRET.into(),
            ..Inner::default()
        };
        Self { inner: Arc::new(Mutex::new(inner)), server: None }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn url(&self) -> String {
        self.lock().base.clone()
    }

    pub fn set_keys(&self, secret_key: &str, webhook_secret: &str) {
        let mut inner = self.lock();
        inner.secret_key = secret_key.into();
        inner.webhook_secret = webhook_secret.into();
    }

    pub fn set_webhook_url(&self, url: Option<&str>) {
        self.lock().webhook_url = url.map(str::to_string);
    }

    /// Answer the next `count` API requests with `status`.
    pub fn fail_next(&self, status: u16, count: usize) {
        self.lock().fail = Some((status, count));
    }

    /// Carry out the next POST but answer 500, as when a response is lost.
    pub fn lose_next(&self) {
        self.lock().lose = true;
    }

    pub fn delay(&self, delay: Duration) {
        self.lock().delay = delay;
    }

    /// Report paid sessions with `delta` more minor units, and in `currency` when given.
    pub fn mismatch(&self, delta: i64, currency: Option<&str>) {
        self.lock().mismatch = Some((delta, currency.map(str::to_string)));
    }

    pub fn session(&self, id: &str) -> Option<Value> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn intent(&self, id: &str) -> Option<Value> {
        self.lock().intents.get(id).cloned()
    }

    pub fn refunds(&self) -> Vec<Value> {
        self.lock().refunds.values().cloned().collect()
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.lock().requests.clone()
    }

    /// Every event the mock produced, whether or not a webhook URL was set.
    pub fn events(&self) -> Vec<Value> {
        self.lock().events.clone()
    }

    /// The signed header and body of an event.
    pub fn signed(&self, event: &Value) -> (String, Vec<u8>) {
        let body = serde_json::to_vec(event).expect("event json");
        (signature(&self.lock().webhook_secret, now(), &body), body)
    }

    /// Build an event of `kind` about `object`.
    pub fn event(&self, kind: &str, object: Value) -> Value {
        let mut inner = self.lock();
        let event = inner.event(kind, object);
        inner.events.push(event.clone());
        event
    }

    pub fn router(&self) -> Router {
        let state = Self { inner: self.inner.clone(), server: None };
        Router::new()
            .route("/v1/checkout/sessions", post(api))
            .route("/v1/checkout/sessions/{id}", get(api))
            .route("/v1/checkout/sessions/{id}/expire", post(api))
            .route("/v1/payment_intents/{id}/capture", post(api))
            .route("/v1/payment_intents/{id}/cancel", post(api))
            .route("/v1/refunds", post(api))
            .route("/pay/{id}", get(page))
            .route("/pay/{id}/{action}", post(act))
            .route("/mock/webhook", post(configure_webhook))
            .with_state(state)
    }

    /// Press `pay`, `cancel`, or `pending` on a hosted page. Returns where the shopper is sent.
    pub async fn press(&self, page: &str, action: &str) -> String {
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().expect("client");
        let res = client.post(format!("{page}/{action}")).send().await.expect("press hosted button");
        assert_eq!(res.status(), 303, "hosted page redirects");
        res.headers()["location"].to_str().expect("location").to_string()
    }

    async fn send(&self, event: Value) {
        let (url, secret) = {
            let mut inner = self.lock();
            inner.events.push(event.clone());
            (inner.webhook_url.clone(), inner.webhook_secret.clone())
        };
        let Some(url) = url else { return };
        let body = serde_json::to_vec(&event).expect("event json");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .expect("mock client");
        let sent = client
            .post(url)
            .header("content-type", "application/json")
            .header("stripe-signature", signature(&secret, now(), &body))
            .body(body)
            .send()
            .await;
        if let Err(e) = sent {
            eprintln!("stripe mock webhook failed: {e}");
        }
    }
}

type Answer = Result<Value, (u16, Value)>;

fn error(status: u16, kind: &str, message: impl Into<String>) -> (u16, Value) {
    (status, json!({ "error": { "type": kind, "message": message.into() } }))
}

fn invalid(message: impl Into<String>) -> (u16, Value) {
    error(400, "invalid_request_error", message)
}

fn missing() -> (u16, Value) {
    error(404, "invalid_request_error", "No such object")
}

fn form(body: &[u8]) -> BTreeMap<String, String> {
    form_urlencoded::parse(body).into_owned().collect()
}

fn only(form: &BTreeMap<String, String>, allowed: &[&str]) -> Result<(), (u16, Value)> {
    match form.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("Received unknown parameter: {k}"))),
        None => Ok(()),
    }
}

fn need<'a>(form: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, (u16, Value)> {
    form.get(key).map(String::as_str).filter(|v| !v.is_empty()).ok_or_else(|| invalid(format!("Missing required param: {key}")))
}

fn units(form: &BTreeMap<String, String>, key: &str) -> Result<i64, (u16, Value)> {
    need(form, key)?.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| invalid(format!("Invalid integer: {key}")))
}

const CURRENCY: &str = "line_items[0][price_data][currency]";
const UNIT_AMOUNT: &str = "line_items[0][price_data][unit_amount]";
const PRODUCT: &str = "line_items[0][price_data][product_data][name]";
const QUANTITY: &str = "line_items[0][quantity]";
const CAPTURE: &str = "payment_intent_data[capture_method]";
const ADAPTIVE: &str = "adaptive_pricing[enabled]";

impl Inner {
    fn id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}_mock{}", self.seq)
    }

    fn event(&mut self, kind: &str, object: Value) -> Value {
        let id = self.id("evt");
        json!({ "id": id, "object": "event", "type": kind, "api_version": API_VERSION, "livemode": false,
                "created": now(), "data": { "object": object } })
    }

    fn handle(&mut self, method: &str, path: &str, query: &str, f: &BTreeMap<String, String>) -> Answer {
        let parts: Vec<&str> = path.trim_start_matches("/v1/").split('/').collect();
        match (method, parts.as_slice()) {
            ("POST", ["checkout", "sessions"]) => self.create(f),
            ("GET", ["checkout", "sessions", id]) => {
                let mut session = self.sessions.get(*id).cloned().ok_or_else(missing)?;
                let expand = form(query.as_bytes());
                only(&expand, &["expand[]", "expand[0]"])?;
                if expand.values().any(|v| v == "payment_intent")
                    && let Some(intent) = session["payment_intent"].as_str().and_then(|pi| self.intents.get(pi))
                {
                    session["payment_intent"] = intent.clone();
                }
                Ok(session)
            }
            ("POST", ["checkout", "sessions", id, "expire"]) => {
                only(f, &[])?;
                let session = self.sessions.get_mut(*id).ok_or_else(missing)?;
                if session["status"] != "open" {
                    return Err(invalid("Only Checkout Sessions with a status of open can be expired."));
                }
                session["status"] = json!("expired");
                session["url"] = Value::Null;
                Ok(session.clone())
            }
            ("POST", ["payment_intents", id, "capture"]) => {
                only(f, &["amount_to_capture"])?;
                let intent = self.intents.get_mut(*id).ok_or_else(missing)?;
                if intent["status"] != "requires_capture" {
                    return Err(invalid("This PaymentIntent could not be captured."));
                }
                let held = intent["amount_capturable"].as_i64().unwrap_or_default();
                let take = if f.contains_key("amount_to_capture") { units(f, "amount_to_capture")? } else { held };
                if take > held {
                    return Err(invalid("The amount to capture exceeds the capturable amount."));
                }
                intent["status"] = json!("succeeded");
                intent["amount_capturable"] = json!(0);
                intent["amount_received"] = json!(take);
                let out = intent.clone();
                for s in self.sessions.values_mut().filter(|s| s["payment_intent"] == *id) {
                    s["payment_status"] = json!("paid");
                }
                Ok(out)
            }
            ("POST", ["payment_intents", id, "cancel"]) => {
                only(f, &[])?;
                let intent = self.intents.get_mut(*id).ok_or_else(missing)?;
                if intent["status"] != "requires_capture" {
                    return Err(invalid("This PaymentIntent could not be canceled."));
                }
                intent["status"] = json!("canceled");
                intent["amount_capturable"] = json!(0);
                Ok(intent.clone())
            }
            ("POST", ["refunds"]) => {
                only(f, &["payment_intent", "amount"])?;
                let pi = need(f, "payment_intent")?;
                let amount = units(f, "amount")?;
                let intent = self.intents.get(pi).ok_or_else(missing)?;
                let received = intent["amount_received"].as_i64().unwrap_or_default();
                let refunded: i64 = self
                    .refunds
                    .values()
                    .filter(|r| r["payment_intent"] == pi)
                    .filter_map(|r| r["amount"].as_i64())
                    .sum();
                if refunded + amount > received {
                    return Err(invalid("Refund amount is greater than unrefunded amount on charge."));
                }
                let currency = intent["currency"].clone();
                let id = self.id("re");
                let refund = json!({ "id": id, "object": "refund", "amount": amount, "currency": currency,
                                     "payment_intent": pi, "status": "succeeded" });
                self.refunds.insert(id, refund.clone());
                Ok(refund)
            }
            _ => Err(missing()),
        }
    }

    fn create(&mut self, f: &BTreeMap<String, String>) -> Answer {
        only(f, &["mode", CURRENCY, UNIT_AMOUNT, PRODUCT, QUANTITY, "client_reference_id", CAPTURE, ADAPTIVE, "success_url", "cancel_url"])?;
        if need(f, "mode")? != "payment" || need(f, QUANTITY)? != "1" || need(f, ADAPTIVE)? != "false" {
            return Err(invalid("Unsupported checkout session parameters."));
        }
        let currency = need(f, CURRENCY)?;
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(invalid("Invalid currency."));
        }
        let amount = units(f, UNIT_AMOUNT)?;
        let capture = need(f, CAPTURE)?;
        if !matches!(capture, "automatic" | "manual") {
            return Err(invalid("Invalid capture method."));
        }
        let (success, cancel) = (need(f, "success_url")?, need(f, "cancel_url")?);
        if [success, cancel].iter().any(|u| !u.starts_with("http://") && !u.starts_with("https://")) {
            return Err(invalid("Not a valid URL."));
        }
        let (product, reference) = (need(f, PRODUCT)?, need(f, "client_reference_id")?);
        let id = self.id("cs");
        let session = json!({
            "id": id, "object": "checkout.session", "mode": "payment", "status": "open", "payment_status": "unpaid",
            "amount_total": amount, "currency": currency, "client_reference_id": reference,
            "success_url": success, "cancel_url": cancel, "payment_intent": null,
            "url": format!("{}/pay/{id}", self.base), "expires_at": now() + 24 * 3600, "livemode": false,
            "mock": { "capture_method": capture, "product": product },
        });
        self.sessions.insert(id, session.clone());
        Ok(session)
    }
}

async fn api(
    State(mock): State<StripeMock>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let delay = mock.lock().delay;
    tokio::time::sleep(delay).await;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let mut inner = mock.lock();
    let (status, out) = 'answer: {
        if header("authorization") != Some(format!("Bearer {}", inner.secret_key).as_str()) {
            break 'answer error(401, "invalid_request_error", "Invalid API Key provided.");
        }
        if header("stripe-version") != Some(API_VERSION) {
            break 'answer invalid("Invalid Stripe API version.");
        }
        let path = uri.path().to_string();
        let key = header("idempotency-key").map(str::to_string);
        let fields = form(&body);
        inner.requests.push(Recorded { method: method.to_string(), path: path.clone(), idempotency_key: key.clone(), form: fields.clone() });
        if let Some((status, left)) = inner.fail {
            inner.fail = (left > 1).then(|| (status, left - 1));
            break 'answer error(status, "api_error", "Injected failure.");
        }
        if method == axum::http::Method::POST {
            let Some(key) = key else { break 'answer invalid("Idempotency-Key is required.") };
            if !body.is_empty() && header("content-type") != Some("application/x-www-form-urlencoded") {
                break 'answer invalid("Expected a form body.");
            }
            if let Some((seen, sent, status, out)) = inner.idempotent.get(&key) {
                if *seen == path && sent.as_slice() == body.as_ref() {
                    break 'answer (*status, out.clone());
                }
                break 'answer error(400, "idempotency_error", "Keys for idempotent requests can only be used with the same parameters.");
            }
            let (status, out) = inner.handle("POST", &path, "", &fields).map_or_else(|e| e, |v| (200, v));
            inner.idempotent.insert(key, (path, body.to_vec(), status, out.clone()));
            if std::mem::take(&mut inner.lose) {
                break 'answer error(500, "api_error", "Injected lost response.");
            }
            (status, out)
        } else {
            inner.handle("GET", &path, query.as_deref().unwrap_or_default(), &fields).map_or_else(|e| e, |v| (200, v))
        }
    };
    (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), axum::Json(out)).into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

async fn page(State(mock): State<StripeMock>, Path(id): Path<String>) -> Response {
    let Some(s) = mock.session(&id) else { return StatusCode::NOT_FOUND.into_response() };
    if s["status"] != "open" {
        return (StatusCode::GONE, Html("<!doctype html><title>Checkout closed</title><p>This checkout is closed.</p>")).into_response();
    }
    let button = |action: &str, label: &str| {
        format!("<form method=\"post\" action=\"/pay/{id}/{action}\"><button type=\"submit\" id=\"{action}\">{label}</button></form>")
    };
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Mock checkout</title></head>\
         <body><main><h1>Mock checkout</h1><p>{}</p><p id=\"amount\">{} {} (minor units)</p>{}{}{}</main></body></html>",
        escape(s["mock"]["product"].as_str().unwrap_or_default()),
        s["amount_total"],
        escape(&s["currency"].as_str().unwrap_or_default().to_uppercase()),
        button("pay", "Pay"),
        button("cancel", "Cancel"),
        button("pending", "Pay with delayed method"),
    ))
    .into_response()
}

async fn act(State(mock): State<StripeMock>, Path((id, action)): Path<(String, String)>) -> Response {
    let (event, target) = {
        let mut inner = mock.lock();
        let Some(mut s) = inner.sessions.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response() };
        if s["status"] != "open" {
            return StatusCode::CONFLICT.into_response();
        }
        let (kind, back) = match action.as_str() {
            "cancel" => {
                s["status"] = json!("expired");
                ("checkout.session.expired", "cancel_url")
            }
            "pay" | "pending" => {
                if let Some((delta, currency)) = inner.mismatch.clone() {
                    s["amount_total"] = json!(s["amount_total"].as_i64().unwrap_or_default() + delta);
                    if let Some(currency) = currency {
                        s["currency"] = json!(currency.to_lowercase());
                    }
                }
                let amount = s["amount_total"].as_i64().unwrap_or_default();
                let manual = s["mock"]["capture_method"] == "manual";
                let (status, received, capturable) = match (action.as_str(), manual) {
                    ("pending", _) => ("processing", 0, 0),
                    (_, true) => ("requires_capture", 0, amount),
                    (_, false) => ("succeeded", amount, 0),
                };
                let pi = inner.id("pi");
                let charge = inner.id("ch");
                inner.intents.insert(
                    pi.clone(),
                    json!({ "id": pi, "object": "payment_intent", "status": status, "amount": amount,
                            "amount_received": received, "amount_capturable": capturable, "currency": s["currency"],
                            "capture_method": s["mock"]["capture_method"], "latest_charge": charge, "livemode": false }),
                );
                s["status"] = json!("complete");
                s["payment_intent"] = json!(pi);
                if status == "succeeded" {
                    s["payment_status"] = json!("paid");
                }
                ("checkout.session.completed", "success_url")
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        };
        s["url"] = Value::Null;
        let target = s[back].as_str().unwrap_or_default().to_string();
        inner.sessions.insert(id.clone(), s.clone());
        (inner.event(kind, s), target)
    };
    mock.send(event).await;
    (StatusCode::SEE_OTHER, [(header::LOCATION, target)]).into_response()
}

async fn configure_webhook(State(mock): State<StripeMock>, body: Bytes) -> StatusCode {
    let fields = form(&body);
    let url = fields.get("url").map(String::as_str).filter(|u| !u.is_empty());
    if url.is_some_and(|u| !u.starts_with("http://") && !u.starts_with("https://")) {
        return StatusCode::BAD_REQUEST;
    }
    mock.set_webhook_url(url);
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap()
    }

    fn checkout(amount: &str) -> String {
        form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("mode", "payment"),
                (CURRENCY, "usd"),
                (UNIT_AMOUNT, amount),
                (PRODUCT, "Order"),
                (QUANTITY, "1"),
                ("client_reference_id", "session-1"),
                (CAPTURE, "automatic"),
                (ADAPTIVE, "false"),
                ("success_url", "https://shop.example/back?session=1"),
                ("cancel_url", "https://shop.example/back?session=1"),
            ])
            .finish()
    }

    async fn call(mock: &StripeMock, path: &str, key: &str, body: String) -> (u16, Value) {
        let res = client()
            .post(format!("{}{path}", mock.url()))
            .bearer_auth(SECRET_KEY)
            .header("stripe-version", API_VERSION)
            .header("idempotency-key", key)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        (status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap())
    }

    #[tokio::test]
    async fn mock_idempotent_replay() {
        let mock = StripeMock::start().await;
        let path = "/v1/checkout/sessions";
        let (status, first) = call(&mock, path, "k1", checkout("1000")).await;
        assert_eq!(status, 200, "{first}");
        assert_eq!(call(&mock, path, "k1", checkout("1000")).await, (200, first.clone()));
        let (status, changed) = call(&mock, path, "k1", checkout("2000")).await;
        assert_eq!((status, &changed["error"]["type"]), (400, &json!("idempotency_error")));
        assert_eq!(call(&mock, path, "k2", format!("{}&extra=1", checkout("1"))).await.0, 400);

        let unauthorized = client().post(format!("{}{path}", mock.url())).send().await.unwrap();
        assert_eq!(unauthorized.status(), 401);
        let unversioned = client().post(format!("{}{path}", mock.url())).bearer_auth(SECRET_KEY).send().await.unwrap();
        assert_eq!(unversioned.status(), 400);

        mock.fail_next(500, 1);
        assert_eq!(call(&mock, path, "k3", checkout("1000")).await.0, 500);
        assert_eq!(call(&mock, path, "k3", checkout("1000")).await.0, 200);
    }

    #[tokio::test]
    async fn mock_hosted_pay_webhook() {
        let received = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let sink = received.clone();
        let hook = Router::new().route(
            "/hook",
            post(move |headers: HeaderMap, body: Bytes| {
                let sink = sink.clone();
                async move {
                    let sig = headers["stripe-signature"].to_str().unwrap().to_string();
                    sink.lock().unwrap().push((sig, body.to_vec()));
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hook_url = format!("http://{}/hook", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, hook).await.unwrap() });

        let mock = StripeMock::start().await;
        mock.set_webhook_url(Some(&hook_url));
        let (_, session) = call(&mock, "/v1/checkout/sessions", "k1", checkout("1000")).await;
        let id = session["id"].as_str().unwrap();
        let page = session["url"].as_str().unwrap();
        let html = client().get(page).send().await.unwrap().text().await.unwrap();
        assert!(html.contains(">Pay<") && html.contains(">Cancel<"));

        let res = client().post(format!("{page}/pay")).send().await.unwrap();
        assert_eq!(res.status(), 303);
        assert_eq!(res.headers()["location"], "https://shop.example/back?session=1");
        let (sig, body) = received.lock().unwrap()[0].clone();
        let t: i64 = sig[2..sig.find(',').unwrap()].parse().unwrap();
        assert_eq!(sig, signature(WEBHOOK_SECRET, t, &body));
        let event: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(event["type"], "checkout.session.completed");
        let paid = mock.session(id).unwrap();
        assert_eq!(paid["payment_status"], "paid");
        let pi = paid["payment_intent"].as_str().unwrap();
        assert_eq!(mock.intent(pi).unwrap()["amount_received"], 1000);
        assert_eq!(call(&mock, "/v1/refunds", "r1", format!("payment_intent={pi}&amount=400")).await.0, 200);
        assert_eq!(call(&mock, "/v1/refunds", "r2", format!("payment_intent={pi}&amount=700")).await.0, 400);

        let (_, other) = call(&mock, "/v1/checkout/sessions", "k2", checkout("500")).await;
        let res = client().post(format!("{}/cancel", other["url"].as_str().unwrap())).send().await.unwrap();
        assert_eq!(res.status(), 303);
        assert_eq!(mock.session(other["id"].as_str().unwrap()).unwrap()["status"], "expired");
        assert_eq!(mock.events()[1]["type"], "checkout.session.expired");
        assert_eq!(received.lock().unwrap().len(), 2);
        server.abort();
    }
}
