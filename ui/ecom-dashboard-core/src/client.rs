use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, Shared};
use leptos::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const API_BASE: &str = "/api/v1/admin";

#[derive(Clone)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Vec<u8>>,
    /// `true` sends cookies (`credentials: "include"`); only auth calls set it.
    pub include_credentials: bool,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn set_header(&mut self, name: &'static str, value: String) {
        self.headers.retain(|(key, _)| *key != name);
        self.headers.push((name, value));
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait Transport {
    /// Fails only when no response arrived.
    fn send(&self, request: Request) -> LocalBoxFuture<'static, Result<Response, ClientError>>;

    /// Pauses before a retried refresh. The default returns at once for fakes.
    fn sleep(&self, _duration: Duration) -> LocalBoxFuture<'static, ()> {
        async {}.boxed_local()
    }

    /// Serializes refresh across tabs until the returned guard drops.
    fn refresh_lock(&self) -> LocalBoxFuture<'static, Option<Box<dyn std::any::Any>>> {
        async { None }.boxed_local()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    Network(String),
    Decode(String),
    Api {
        status: u16,
        code: String,
        message: String,
        fields: BTreeMap<String, Vec<String>>,
        details: Value,
    },
}

impl ClientError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Network(_) => "network_error",
            Self::Decode(_) => "decode_error",
            Self::Api { code, .. } => code,
        }
    }

    fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Api { status, .. } => *status >= 500 || *status == 429 || *status == 409,
            Self::Decode(_) => false,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(message) | Self::Decode(message) | Self::Api { message, .. } => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Store {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Deserialize)]
struct AuthResponse {
    access_token: String,
    expires_in: u64,
    user: User,
    stores: Vec<Store>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MeResponse {
    pub user: User,
    pub stores: Vec<Store>,
    /// The selected store, or `None` without a store header.
    pub current: Option<Store>,
    pub permissions: Vec<String>,
}

#[derive(Clone, Default, Serialize)]
pub struct SetupRequest {
    pub setup_token: String,
    pub email: String,
    pub password: String,
    pub first_name: String,
    pub last_name: String,
    pub store_name: String,
    pub country_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Country {
    pub code: String,
    pub name: String,
    pub currency: String,
    pub locale: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub user: User,
    pub stores: Vec<Store>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Restoring,
    /// Restore could not reach the server; call `restore` again.
    Retry,
    SignedOut,
    SignedIn(std::sync::Arc<SessionInfo>),
}

type SharedRefresh = Shared<LocalBoxFuture<'static, Result<(), ClientError>>>;

/// Admin API client and the tab's session. The access token lives only here.
#[derive(Clone)]
pub struct AdminClient(send_wrapper::SendWrapper<Rc<Inner>>);

struct Inner {
    transport: Rc<dyn Transport>,
    token: RefCell<Option<String>>,
    state: ArcRwSignal<SessionState>,
    setup_required: Cell<bool>,
    booted: Cell<bool>,
    refresh: RefCell<Option<SharedRefresh>>,
    logout: RefCell<Option<Shared<LocalBoxFuture<'static, ()>>>>,
    generation: Cell<u64>,
    expires_in: Cell<u64>,
    refreshes: Cell<u64>,
}

impl AdminClient {
    pub fn new(transport: Rc<dyn Transport>) -> Self {
        Self(send_wrapper::SendWrapper::new(Rc::new(Inner {
            transport,
            token: RefCell::new(None),
            state: ArcRwSignal::new(SessionState::Restoring),
            setup_required: Cell::new(false),
            booted: Cell::new(false),
            refresh: RefCell::new(None),
            logout: RefCell::new(None),
            generation: Cell::new(0),
            expires_in: Cell::new(0),
            refreshes: Cell::new(0),
        })))
    }

    pub fn browser() -> Self {
        Self::new(Rc::new(FetchTransport))
    }

    /// Reactive inside an effect or view.
    pub fn state(&self) -> SessionState {
        self.0.state.get()
    }

    pub fn is_signed_in(&self) -> bool {
        self.0.token.borrow().is_some()
    }

    pub fn setup_required(&self) -> bool {
        self.0.setup_required.get()
    }

    pub(crate) fn expires_in(&self) -> u64 {
        self.0.expires_in.get()
    }

    pub(crate) fn token_generation(&self) -> u64 {
        self.0.refreshes.get()
    }

    /// Restores the session from the refresh cookie once per page load, or again after `Retry`.
    pub async fn restore(&self) {
        let retrying = self.0.state.get_untracked() == SessionState::Retry;
        if self.0.booted.replace(true) && !retrying {
            return;
        }
        self.0.state.set(SessionState::Restoring);

        #[derive(Deserialize)]
        struct Setup {
            setup_required: bool,
        }
        let setup = match self.auth::<Setup>("GET", "/auth/setup", None).await {
            Ok(setup) => setup.setup_required,
            Err(err) if err.is_transient() => return self.0.state.set(SessionState::Retry),
            Err(_) => false,
        };
        self.0.setup_required.set(setup);

        if let Err(err) = self.refresh().await {
            if err.is_transient() {
                self.0.state.set(SessionState::Retry);
            } else {
                self.clear();
            }
        }
    }

    pub async fn login(&self, email: &str, password: &str) -> Result<(), ClientError> {
        let body = json!({ "email": email, "password": password });
        let generation = self.0.generation.get();
        self.finish_logout().await;
        let auth = self.auth("POST", "/auth/login", Some(body)).await?;
        self.install_if_current(auth, generation)
    }

    pub async fn setup_countries(&self) -> Result<Vec<Country>, ClientError> {
        #[derive(Deserialize)]
        struct List {
            data: Vec<Country>,
        }
        let list: List = self.auth("GET", "/auth/setup/countries", None).await?;
        Ok(list.data)
    }

    pub async fn setup(&self, request: &SetupRequest) -> Result<(), ClientError> {
        let body = serde_json::to_value(request).map_err(decode)?;
        let generation = self.0.generation.get();
        self.finish_logout().await;
        let auth = self.auth("POST", "/auth/setup", Some(body)).await?;
        self.0.setup_required.set(false);
        self.install_if_current(auth, generation)
    }

    /// Clears the session now; awaiting the returned future ends it on the server.
    pub fn logout(&self) -> impl Future<Output = ()> + 'static {
        self.clear();
        let client = self.clone();
        let pending = self.0.refresh.take();
        let previous = self.0.logout.take();
        let logout = async move {
            if let Some(previous) = previous {
                previous.await;
            }
            if let Some(pending) = pending {
                let _ = pending.await;
            }
            let _ = client.auth::<Value>("POST", "/auth/logout", None).await;
        }
        .boxed_local()
        .shared();
        self.0.logout.replace(Some(logout));
        let client = self.clone();
        async move { client.finish_logout().await }
    }

    /// A login sent before logout lands would lose its fresh cookie.
    async fn finish_logout(&self) {
        loop {
            let pending = self.0.logout.borrow().clone();
            let Some(pending) = pending else { return };
            pending.clone().await;
            let mut slot = self.0.logout.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|current| current.ptr_eq(&pending))
            {
                *slot = None;
            }
        }
    }

    /// Shares one in-flight refresh between concurrent callers in this tab.
    pub async fn refresh(&self) -> Result<(), ClientError> {
        let shared = self
            .0
            .refresh
            .borrow_mut()
            .get_or_insert_with(|| {
                let client = self.clone();
                let generation = self.0.generation.get();
                async move {
                    let transport = &client.0.transport;
                    let lock = transport.refresh_lock().await;
                    if client.0.generation.get() != generation {
                        return Err(signed_out());
                    }
                    let mut result = client.auth("POST", "/auth/refresh", None).await;
                    if matches!(&result, Err(err) if err.status() == Some(409)) {
                        transport.sleep(Duration::from_millis(500)).await;
                        result = client.auth("POST", "/auth/refresh", None).await;
                    }
                    drop(lock);
                    match result {
                        Ok(auth) => client.install_if_current(auth, generation)?,
                        Err(err) => {
                            if !err.is_transient() && client.0.generation.get() == generation {
                                client.clear();
                            }
                            return Err(err);
                        }
                    }
                    Ok(())
                }
                .boxed_local()
                .shared()
            })
            .clone();
        let result = shared.clone().await;
        let mut slot = self.0.refresh.borrow_mut();
        if slot.as_ref().is_some_and(|current| current.ptr_eq(&shared)) {
            *slot = None;
        }
        result
    }

    pub async fn me(&self) -> Result<MeResponse, ClientError> {
        self.authorized(Request {
            method: "GET",
            url: format!("{API_BASE}/me"),
            headers: Vec::new(),
            body: None,
            include_credentials: false,
        })
        .await
    }

    pub fn store(&self, store_id: impl Into<String>) -> StoreClient {
        StoreClient {
            client: self.clone(),
            store_id: store_id.into(),
        }
    }

    fn clear(&self) {
        self.0.generation.set(self.0.generation.get() + 1);
        self.0.token.replace(None);
        self.0.expires_in.set(0);
        if self.0.state.get_untracked() != SessionState::SignedOut {
            self.0.state.set(SessionState::SignedOut);
        }
    }

    fn install_if_current(&self, auth: AuthResponse, generation: u64) -> Result<(), ClientError> {
        if self.0.generation.get() != generation {
            return Err(signed_out());
        }
        self.0.token.replace(Some(auth.access_token));
        self.0.expires_in.set(auth.expires_in);
        self.0.refreshes.set(self.0.refreshes.get() + 1);
        let next = SessionState::SignedIn(std::sync::Arc::new(SessionInfo {
            user: auth.user,
            stores: auth.stores,
        }));
        if self.0.state.get_untracked() != next {
            self.0.state.set(next);
        }
        Ok(())
    }

    async fn auth<T: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, ClientError> {
        let mut request = Request {
            method,
            url: format!("{API_BASE}{path}"),
            headers: vec![("Accept", "application/json".into())],
            body: None,
            include_credentials: true,
        };
        if let Some(body) = body {
            json_body(&mut request, &body)?;
        }
        parse(self.0.transport.send(request).await?)
    }

    async fn authorized<T: DeserializeOwned>(
        &self,
        mut request: Request,
    ) -> Result<T, ClientError> {
        let generation = self.0.generation.get();
        let used = self.0.refreshes.get();
        self.sign(&mut request)?;
        let response = self.0.transport.send(request.clone()).await?;
        if self.0.generation.get() != generation {
            return Err(signed_out());
        }
        // The server reports expired tokens as invalid_token too, so any 401 refreshes.
        if response.status != 401 {
            return parse(response);
        }
        if self.0.refreshes.get() == used {
            self.refresh().await?;
        }
        if self.0.generation.get() != generation {
            return Err(signed_out());
        }
        self.sign(&mut request)?;
        let response = self.0.transport.send(request).await?;
        if self.0.generation.get() != generation {
            return Err(signed_out());
        }
        parse(response)
    }

    fn sign(&self, request: &mut Request) -> Result<(), ClientError> {
        let token = self.0.token.borrow().clone().ok_or_else(signed_out)?;
        request.include_credentials = false;
        request.set_header("Authorization", format!("Bearer {token}"));
        request.set_header("Accept", "application/json".into());
        Ok(())
    }
}

/// Requests bound to one store, so a store switch cannot redirect them.
#[derive(Clone)]
pub struct StoreClient {
    client: AdminClient,
    store_id: String,
}

impl StoreClient {
    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    pub async fn me(&self) -> Result<MeResponse, ClientError> {
        self.get("/me").await
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        self.request("GET", path, None).await
    }

    /// `path` is relative to `/api/v1/admin`, such as `/products?limit=25`.
    pub async fn request<T: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, ClientError> {
        self.request_with_key(method, path, body, &new_idempotency_key())
            .await
    }

    /// Like `request`, sending `key` as the `Idempotency-Key` of a write.
    /// Reuse a key from `new_idempotency_key` only to retry the same request.
    pub async fn request_with_key<T: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        key: &str,
    ) -> Result<T, ClientError> {
        let route = store_route(path)?;
        let mut request = self.base(method, path);
        if let Some(body) = body {
            json_body(&mut request, &body)?;
        }
        if matches!(method, "POST" | "PUT" | "PATCH" | "DELETE") && route != "/files" {
            check_idempotency_key(key)?;
            request.headers.push(("Idempotency-Key", key.to_owned()));
        }
        self.client.authorized(request).await
    }

    /// Uploads one public media file as multipart to `/files`, without an `Idempotency-Key`.
    pub async fn upload<T: DeserializeOwned>(
        &self,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<T, ClientError> {
        self.upload_to("/files", filename, content_type, bytes)
            .await
    }

    /// Uploads one file to `/files` with an explicit visibility.
    pub async fn upload_with_visibility<T: DeserializeOwned>(
        &self,
        visibility: Visibility,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<T, ClientError> {
        let path = match visibility {
            Visibility::Public => "/files",
            Visibility::Private => "/files?visibility=private",
        };
        self.upload_to(path, filename, content_type, bytes).await
    }

    /// Uploads one file as the multipart part `file` to a store route such as `/imports/upload`.
    pub async fn upload_to<T: DeserializeOwned>(
        &self,
        path: &str,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<T, ClientError> {
        self.upload_to_with_key(path, filename, content_type, bytes, &new_idempotency_key())
            .await
    }

    /// Like `upload_to`, sending `key` as the `Idempotency-Key` of the upload.
    /// Reuse a key from `new_idempotency_key` only to retry the same file.
    pub async fn upload_to_with_key<T: DeserializeOwned>(
        &self,
        path: &str,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
        key: &str,
    ) -> Result<T, ClientError> {
        let route = store_route(path)?;
        if route != "/files" {
            check_idempotency_key(key)?;
        }
        // The kernel fingerprints the raw multipart bytes, so a held-key retry
        // must rebuild the same boundary. `ecom-` plus a 16-hex digest stays
        // inside the kernel's 200-character boundary limit.
        let boundary = if route == "/files" {
            format!("ecom-{}", new_idempotency_key())
        } else {
            upload_boundary(key)
        };
        let clean = |value: &str| value.replace(['\r', '\n', '"', '\\'], "_");
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            clean(filename),
            clean(content_type),
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut request = self.base("POST", path);
        request.headers.push((
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        ));
        if route != "/files" {
            request.headers.push(("Idempotency-Key", key.to_owned()));
        }
        request.body = Some(body);
        self.client.authorized(request).await
    }

    /// Requests the signed URL and expiry of a file. The file itself is never fetched here.
    pub async fn download(&self, path: &str) -> Result<Download, ClientError> {
        let download: Download = self.get(path).await?;
        let url = download.url.as_str();
        let local = url.starts_with('/') && !url.starts_with("//");
        let web = url.starts_with("https://") || url.starts_with("http://");
        if !(local || web) || url.chars().any(|ch| ch.is_control() || ch == '\\') {
            return Err(ClientError::Decode("unsupported download url".into()));
        }
        Ok(download)
    }

    fn base(&self, method: &'static str, path: &str) -> Request {
        Request {
            method,
            url: format!("{API_BASE}{path}"),
            headers: vec![("X-Ecom-Store-Id", self.store_id.clone())],
            body: None,
            include_credentials: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
}

/// A short-lived link to a private file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Download {
    pub url: String,
    pub expires_at: String,
}

fn store_route(path: &str) -> Result<&str, ClientError> {
    let route = path.split('?').next().unwrap_or(path);
    if !path.starts_with('/') || route == "/auth" || route.starts_with("/auth/") {
        return Err(ClientError::Decode(format!("not a store route: {route}")));
    }
    Ok(route)
}

fn json_body(request: &mut Request, body: &Value) -> Result<(), ClientError> {
    request.body = Some(serde_json::to_vec(body).map_err(decode)?);
    request
        .headers
        .push(("Content-Type", "application/json".into()));
    Ok(())
}

fn parse<T: DeserializeOwned>(response: Response) -> Result<T, ClientError> {
    if (200..300).contains(&response.status) {
        let body = if response.body.is_empty() {
            &b"null"[..]
        } else {
            &response.body[..]
        };
        return serde_json::from_slice(body).map_err(decode);
    }
    let envelope: Value = serde_json::from_slice(&response.body).unwrap_or_default();
    let error = &envelope["error"];
    let text = |key: &str| error[key].as_str().map(str::to_owned);
    Err(ClientError::Api {
        status: response.status,
        code: text("code").unwrap_or_else(|| "http_error".into()),
        message: text("message")
            .unwrap_or_else(|| format!("Request failed with status {}", response.status)),
        fields: serde_json::from_value(error["fields"].clone()).unwrap_or_default(),
        details: error["details"].clone(),
    })
}

fn decode(err: serde_json::Error) -> ClientError {
    ClientError::Decode(err.to_string())
}

fn signed_out() -> ClientError {
    ClientError::Api {
        status: 401,
        code: "authentication_required".into(),
        message: "Signed out".into(),
        fields: BTreeMap::new(),
        details: Value::Null,
    }
}

fn check_idempotency_key(key: &str) -> Result<(), ClientError> {
    // The server ignores a non-ASCII key, which would leave the write unkeyed.
    if key.is_empty() || key.len() > 255 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ClientError::Api {
            status: 400,
            code: "invalid_idempotency_key".into(),
            message: "Idempotency-Key is invalid".into(),
            fields: BTreeMap::new(),
            details: Value::Null,
        });
    }
    Ok(())
}

fn upload_boundary(key: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("ecom-{hash:016x}")
}

/// A fresh key for `StoreClient::request_with_key`, from browser crypto on wasm32.
pub fn new_idempotency_key() -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let mut bytes = [0u8; 16];
        web_sys::window()
            .and_then(|window| window.crypto().ok())
            .expect("browser crypto")
            .get_random_values_with_u8_array(&mut bytes)
            .expect("random bytes");
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        format!("native-{}", NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

struct FetchTransport;

impl Transport for FetchTransport {
    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()> {
        let (tx, rx) = futures_channel::oneshot::channel();
        set_timeout(
            move || {
                let _ = tx.send(());
            },
            duration,
        );
        rx.map(|_| ()).boxed_local()
    }

    fn refresh_lock(&self) -> LocalBoxFuture<'static, Option<Box<dyn std::any::Any>>> {
        async move {
            web_lock("ecom-admin-refresh")
                .await
                .map(|guard| Box::new(guard) as _)
        }
        .boxed_local()
    }

    fn send(&self, mut request: Request) -> LocalBoxFuture<'static, Result<Response, ClientError>> {
        use leptos::wasm_bindgen::JsCast;
        use wasm_bindgen_futures::JsFuture;
        use web_sys::{Headers, RequestCredentials, RequestInit};

        async move {
            let fail = |err: leptos::wasm_bindgen::JsValue| {
                ClientError::Network(format!("Network request failed: {err:?}"))
            };
            let headers = Headers::new().map_err(fail)?;
            for (name, value) in &request.headers {
                headers.set(name, value).map_err(fail)?;
            }
            let init = RequestInit::new();
            init.set_method(request.method);
            init.set_headers_headers(&headers);
            init.set_credentials(if request.include_credentials {
                RequestCredentials::Include
            } else {
                RequestCredentials::Omit
            });
            if let Some(body) = request.body.as_mut() {
                init.set_body_opt_u8_slice(Some(body.as_mut_slice()));
            }
            let window = web_sys::window().expect("browser window");
            let response: web_sys::Response =
                JsFuture::from(window.fetch_with_str_and_init(&request.url, &init))
                    .await
                    .map_err(fail)?
                    .unchecked_into();
            let text = JsFuture::from(response.text().map_err(fail)?)
                .await
                .map_err(fail)?;
            Ok(Response {
                status: response.status(),
                body: text.as_string().unwrap_or_default().into_bytes(),
            })
        }
        .boxed_local()
    }
}

/// Holds a Web Lock until the returned sender drops. web-sys gates LockManager
/// behind unstable APIs, and insecure origins have none, so it is looked up dynamically.
async fn web_lock(name: &str) -> Option<futures_channel::oneshot::Sender<()>> {
    use futures_channel::oneshot::channel;
    use leptos::wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use wasm_bindgen_futures::{JsFuture, future_to_promise};
    use web_sys::js_sys::{Function, Promise, Reflect};

    let navigator = web_sys::window()?.navigator();
    let locks = Reflect::get(&navigator, &"locks".into())
        .ok()
        .filter(JsValue::is_object)?;
    let request: Function = Reflect::get(&locks, &"request".into())
        .ok()?
        .dyn_into()
        .ok()?;
    let (granted_tx, granted) = channel();
    let (release, released) = channel::<()>();
    let callback = Closure::once_into_js(move || -> Promise {
        let _ = granted_tx.send(());
        future_to_promise(async move {
            let _ = released.await;
            Ok(JsValue::UNDEFINED)
        })
    });
    let done: Promise = request
        .call2(&locks, &name.into(), &callback)
        .ok()?
        .dyn_into()
        .ok()?;
    let held = futures_util::future::select(granted, JsFuture::from(done)).await;
    matches!(held, futures_util::future::Either::Left((Ok(()), _))).then_some(release)
}
