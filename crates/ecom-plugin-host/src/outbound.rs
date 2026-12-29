//! Outbound HTTP and SMTP performed by the host for guests.

use crate::imports::bindings::ecom::plugin::core_services::SmtpMessage;
use crate::imports::bindings::ecom::plugin::http::{Request, Response};
use crate::imports::bindings::ecom::plugin::types::{FieldError, HostError};
use lettre::address::Envelope;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

const MAX_BODY: usize = 5 * 1024 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_RECIPIENTS: usize = 50;

/// Installation settings for the host's outbound calls. The default is the production policy.
#[derive(Clone, Default)]
pub struct HostConfig {
    pub development: bool,
    /// Host to base URL rewrites, honored only in development.
    pub dev_http_overrides: BTreeMap<String, String>,
    pub smtp: Option<SmtpRelay>,
    pub mail_sink_dir: Option<PathBuf>,
}

#[derive(Clone)]
pub struct SmtpRelay {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// `starttls`, `tls`, or `none` in development.
    pub tls: String,
}

impl std::fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostConfig")
            .field("development", &self.development)
            .field("dev_http_overrides", &self.dev_http_overrides)
            .field("smtp", &self.smtp)
            .field("mail_sink_dir", &self.mail_sink_dir)
            .finish()
    }
}

impl std::fmt::Debug for SmtpRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpRelay")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("tls", &self.tls)
            .finish()
    }
}

pub(crate) fn denied(what: &str) -> HostError {
    HostError::Denied(what.to_string())
}

pub(crate) fn unavailable(what: &str) -> HostError {
    HostError::Unavailable(what.to_string())
}

pub(crate) fn invalid(field: &str, message: &str) -> HostError {
    HostError::Invalid(vec![FieldError {
        field: field.into(),
        code: "invalid".into(),
        message: message.into(),
    }])
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Whether `host` matches an allowlist entry, resolving `config:<key>` from the binding config.
pub(crate) fn host_allowed(allowlist: &[String], config: &serde_json::Value, host: &str) -> bool {
    let host = normalize_host(host);
    allowlist.iter().any(|entry| {
        if let Some(key) = entry.strip_prefix("config:") {
            // Stored config names one host and cannot widen to a wildcard.
            return config
                .get(key)
                .and_then(|value| value.as_str())
                .map(normalize_host)
                .is_some_and(|value| !value.is_empty() && !value.contains('*') && value == host);
        }
        let entry = normalize_host(entry);
        match entry.strip_prefix("*.") {
            Some(suffix) => host
                .strip_suffix(suffix)
                .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.')),
            None => !entry.is_empty() && entry == host,
        }
    })
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let s = ip.segments();
    // Only global unicast, minus protocol assignments, documentation, and 6to4.
    (s[0] & 0xe000) == 0x2000
        && !(s[0] == 0x2001 && s[1] < 0x0200)
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && s[0] != 0x2002
        && !(s[0] == 0x3fff && s[1] < 0x1000)
}

async fn resolve(
    host: &str,
    port: u16,
    allow_internal: bool,
) -> Result<Vec<SocketAddr>, HostError> {
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| unavailable("host could not be resolved"))?
            .collect(),
    };
    if !allow_internal && addrs.iter().any(|addr| !is_public(addr.ip())) {
        return Err(denied("address is not public"));
    }
    if addrs.is_empty() {
        return Err(unavailable("host could not be resolved"));
    }
    Ok(addrs)
}

fn url_host(url: &Url) -> Result<String, HostError> {
    url.host_str()
        .map(normalize_host)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| invalid("url", "url needs a host"))
}

/// Parses a development override target.
pub fn override_target(target: &str) -> Option<Url> {
    let url = Url::parse(target.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub(crate) async fn send_http(
    config: &HostConfig,
    allowlist: &[String],
    binding_config: &serde_json::Value,
    request: Request,
    remaining: Duration,
) -> Result<Response, HostError> {
    let mut url = Url::parse(&request.url).map_err(|_| invalid("url", "url is invalid"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("url", "url may not carry credentials"));
    }
    let host = url_host(&url)?;
    if !host_allowed(allowlist, binding_config, &host) {
        return Err(denied("http host is not allowed"));
    }
    let rewritten = config.development
        && match config
            .dev_http_overrides
            .iter()
            .find(|(from, _)| normalize_host(from) == host)
        {
            Some((_, target)) => {
                let target = override_target(target)
                    .ok_or_else(|| unavailable("development http override is invalid"))?;
                url.set_scheme(target.scheme())
                    .and_then(|()| url.set_host(target.host_str()).map_err(|_| ()))
                    .and_then(|()| url.set_port(target.port()))
                    .map_err(|()| unavailable("development http override is invalid"))?;
                true
            }
            None => false,
        };
    if !rewritten && url.scheme() != "https" {
        return Err(denied("https is required"));
    }
    let method = reqwest::Method::from_bytes(request.method.to_ascii_uppercase().as_bytes())
        .map_err(|_| invalid("method", "method is invalid"))?;
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(invalid("method", "method is not supported"));
    }
    let header_bytes: usize = request
        .headers
        .iter()
        .map(|(name, value)| name.len() + value.len())
        .sum();
    if request.headers.len() > MAX_HEADERS || header_bytes > MAX_HEADER_BYTES {
        return Err(HostError::LimitExceeded("too many request headers".into()));
    }
    let mut headers = HeaderMap::new();
    for (name, value) in request.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid("headers", "header name is invalid"))?;
        if matches!(
            name.as_str(),
            "host" | "content-length" | "transfer-encoding" | "connection" | "upgrade"
        ) {
            return Err(invalid("headers", "header is reserved"));
        }
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| invalid("headers", "header value is invalid"))?;
        value.set_sensitive(true);
        headers
            .try_append(name, value)
            .map_err(|_| HostError::LimitExceeded("too many request headers".into()))?;
    }
    if request
        .body
        .as_ref()
        .is_some_and(|body| body.len() > MAX_BODY)
    {
        return Err(HostError::LimitExceeded("request body is too large".into()));
    }
    let timeout = request
        .timeout_ms
        .map(|ms| remaining.min(Duration::from_millis(ms.into())))
        .unwrap_or(remaining);

    let exchange = async {
        let target = url_host(&url)?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| invalid("url", "url needs a port"))?;
        let addrs = resolve(&target, port, rewritten).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .https_only(!rewritten)
            .dns_resolver(NoLookup)
            .resolve_to_addrs(url.host_str().unwrap_or_default(), &addrs)
            .timeout(timeout)
            .build()
            .map_err(|_| unavailable("http client could not start"))?;
        let mut builder = client.request(method, url).headers(headers);
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let mut response = builder.send().await.map_err(transport_error)?;
        let status = response.status();
        if status.is_redirection() && status != reqwest::StatusCode::NOT_MODIFIED {
            return Err(denied("redirects are refused"));
        }
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
            })
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(HostError::LimitExceeded(
                    "response body is too large".into(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            status: status.as_u16(),
            headers,
            body,
        })
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| HostError::Timeout)?
}

/// Refuses any lookup other than the pinned address.
struct NoLookup;

impl reqwest::dns::Resolve for NoLookup {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("unpinned host".into()) })
    }
}

// reqwest errors carry the request URL, which may hold a secret.
fn transport_error(err: reqwest::Error) -> HostError {
    if err.is_timeout() {
        HostError::Timeout
    } else {
        unavailable("http request failed")
    }
}

pub(crate) enum Relay {
    Installation,
    Sink(PathBuf),
    Guest,
}

pub(crate) fn choose_relay(
    config: &HostConfig,
    allowlist: &[String],
    binding_config: &serde_json::Value,
    message: &SmtpMessage,
) -> Result<Relay, HostError> {
    if allowlist.is_empty() {
        return Err(denied("smtp-send"));
    }
    let host = normalize_host(&message.host);
    let installation = host.is_empty()
        || config
            .smtp
            .as_ref()
            .is_some_and(|relay| normalize_host(&relay.host) == host);
    if installation {
        if !allowlist.iter().any(|entry| entry == "mail.smtp") {
            return Err(denied("smtp relay is not allowed"));
        }
        return match (&config.smtp, config.development) {
            (Some(_), _) => Ok(Relay::Installation),
            (None, true) => Ok(Relay::Sink(
                config
                    .mail_sink_dir
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("var/mail")),
            )),
            (None, false) => Err(unavailable("mail.smtp is not configured")),
        };
    }
    if !host_allowed(allowlist, binding_config, &host) {
        return Err(denied("smtp relay is not allowed"));
    }
    Ok(Relay::Guest)
}

pub(crate) async fn send_smtp(
    config: &HostConfig,
    relay: Relay,
    message: SmtpMessage,
    guest_password: Option<String>,
    remaining: Duration,
) -> Result<String, HostError> {
    if message.mime.len() > MAX_BODY {
        return Err(HostError::LimitExceeded("message is too large".into()));
    }
    if message.to.len() > MAX_RECIPIENTS {
        return Err(HostError::LimitExceeded("too many recipients".into()));
    }
    let from: Address = message
        .from
        .parse()
        .map_err(|_| invalid("from", "address is invalid"))?;
    let to = message
        .to
        .iter()
        .map(|addr| addr.parse::<Address>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("to", "address is invalid"))?;
    let envelope =
        Envelope::new(Some(from), to).map_err(|_| invalid("to", "message needs a recipient"))?;

    let (relay, installation) = match relay {
        Relay::Sink(dir) => {
            let id = uuid::Uuid::now_v7().to_string();
            write_sink(&dir, &format!("{id}.eml"), &message.mime)
                .map_err(|_| unavailable("mail sink could not be written"))?;
            return Ok(id);
        }
        Relay::Installation => (
            config
                .smtp
                .clone()
                .ok_or_else(|| unavailable("mail.smtp is not configured"))?,
            true,
        ),
        Relay::Guest => (
            SmtpRelay {
                host: normalize_host(&message.host),
                port: message.port,
                username: message.username,
                password: guest_password,
                tls: if message.port == 465 {
                    "tls".into()
                } else {
                    "starttls".into()
                },
            },
            false,
        ),
    };
    let lenient = installation && config.development;
    if !lenient && !matches!(relay.port, 465 | 587 | 2525) {
        return Err(denied("smtp port is not allowed"));
    }
    let tls_params = || {
        TlsParameters::new(relay.host.clone()).map_err(|_| unavailable("smtp tls could not start"))
    };
    let tls = match relay.tls.as_str() {
        "starttls" => Tls::Required(tls_params()?),
        "tls" => Tls::Wrapper(tls_params()?),
        "none" if lenient => Tls::None,
        _ => return Err(denied("smtp requires tls")),
    };
    let delivery = async {
        let host = normalize_host(&relay.host);
        // The operator chose the installation relay; guest relays stay on public addresses.
        let addrs = resolve(&host, relay.port, installation).await?;
        let addr = reachable(&addrs, remaining).await?;
        let mut builder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(addr.ip().to_string())
                .port(relay.port)
                .tls(tls)
                .timeout(Some(remaining));
        if let (Some(username), Some(password)) = (relay.username, relay.password) {
            builder = builder.credentials(Credentials::new(username, password));
        }
        let transport: AsyncSmtpTransport<Tokio1Executor> = builder.build();
        let response = transport
            .send_raw(&envelope, &message.mime)
            .await
            .map_err(|_| unavailable("smtp delivery failed"))?;
        Ok(response.message().collect::<Vec<_>>().join(" "))
    };
    tokio::time::timeout(remaining, delivery)
        .await
        .map_err(|_| HostError::Timeout)?
}

/// Picks the first address that accepts a connection, before any mail is handed over.
async fn reachable(addrs: &[SocketAddr], remaining: Duration) -> Result<SocketAddr, HostError> {
    if let [only] = addrs {
        return Ok(*only);
    }
    let each = remaining / addrs.len() as u32;
    for addr in addrs {
        if let Ok(Ok(_)) = tokio::time::timeout(each, tokio::net::TcpStream::connect(addr)).await {
            return Ok(*addr);
        }
    }
    Err(unavailable("smtp relay could not be reached"))
}

fn write_sink(dir: &std::path::Path, name: &str, mime: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut folder = std::fs::DirBuilder::new();
    folder.recursive(true);
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    {
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    }
    folder.create(dir)?;
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    file.open(dir.join(name))?.write_all(mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_pass() {
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn allowlist_matches_hosts() {
        let list = vec![
            "api.stripe.com".into(),
            "*.example.com".into(),
            "config:host".into(),
        ];
        let config = serde_json::json!({"host": "relay.test"});
        assert!(host_allowed(&list, &config, "API.stripe.com"));
        assert!(host_allowed(&list, &config, "a.example.com"));
        assert!(host_allowed(&list, &config, "relay.test"));
        assert!(!host_allowed(&list, &config, "example.com"));
        assert!(!host_allowed(&list, &config, "badexample.com"));
        let wide = serde_json::json!({"host": "*.com"});
        assert!(!host_allowed(&list, &wide, "anything.com"));
    }

    #[test]
    fn relay_debug_hides_password() {
        let config = HostConfig {
            smtp: Some(SmtpRelay {
                host: "smtp.test".into(),
                port: 587,
                username: Some("user".into()),
                password: Some("hunter2".into()),
                tls: "starttls".into(),
            }),
            ..Default::default()
        };
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[tokio::test]
    async fn tls_clients_start_and_guest_relays_stay_public() {
        let message = || SmtpMessage {
            host: "127.0.0.1".into(),
            port: 587,
            username: None,
            password_secret: None,
            from: "a@example.com".into(),
            to: vec!["b@example.com".into()],
            mime: b"hi".to_vec(),
        };
        let config = HostConfig::default();
        let err = send_smtp(
            &config,
            Relay::Guest,
            message(),
            None,
            Duration::from_secs(1),
        )
        .await
        .expect_err("loopback relay");
        assert!(matches!(err, HostError::Denied(_)), "{err:?}");
        let production = HostConfig {
            dev_http_overrides: [("127.0.0.1".into(), "http://127.0.0.1:9".into())].into(),
            ..Default::default()
        };
        let request = Request {
            method: "GET".into(),
            url: "https://127.0.0.1/".into(),
            headers: vec![],
            body: None,
            timeout_ms: None,
        };
        let err = send_http(
            &production,
            &["127.0.0.1".into()],
            &serde_json::Value::Null,
            request,
            Duration::from_secs(1),
        )
        .await
        .expect_err("production ignores overrides");
        assert!(matches!(err, HostError::Denied(_)), "{err:?}");
        reqwest::Client::builder().build().expect("tls client");
    }

    #[tokio::test]
    async fn oversized_headers_and_recipients_are_limited() {
        let config = HostConfig::default();
        let request = Request {
            method: "GET".into(),
            url: "https://api.stripe.com/".into(),
            headers: (0..30_000)
                .map(|i| (format!("x-{i}"), "1".into()))
                .collect(),
            body: None,
            timeout_ms: None,
        };
        let err = send_http(
            &config,
            &["api.stripe.com".into()],
            &serde_json::Value::Null,
            request,
            Duration::from_secs(1),
        )
        .await
        .expect_err("too many headers");
        assert!(matches!(err, HostError::LimitExceeded(_)), "{err:?}");
        let message = SmtpMessage {
            host: String::new(),
            port: 0,
            username: None,
            password_secret: None,
            from: "a@example.com".into(),
            to: vec!["b@example.com".into(); MAX_RECIPIENTS + 1],
            mime: b"hi".to_vec(),
        };
        let err = send_smtp(&config, Relay::Guest, message, None, Duration::from_secs(1))
            .await
            .expect_err("too many recipients");
        assert!(matches!(err, HostError::LimitExceeded(_)), "{err:?}");
    }

    #[tokio::test]
    async fn smtp_falls_back_to_a_later_address() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = closed.local_addr().unwrap();
        drop(closed);
        let open = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = open.local_addr().unwrap();
        let found = reachable(&[dead, live], Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(found, live);
    }
}
