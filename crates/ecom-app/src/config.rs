use std::collections::BTreeMap;
use std::fmt;

use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub mode: String,
    pub server: ServerConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub secrets: SecretsConfig,
    #[serde(default)]
    pub plugins: PluginsConfig,
    #[serde(default)]
    pub portals: PortalsConfig,
    #[serde(default)]
    pub jobs: JobsConfig,
    #[serde(default)]
    pub mail: MailConfig,
    #[serde(default)]
    pub webhooks: WebhooksConfig,
    #[serde(default)]
    pub features: FeaturesConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeaturesConfig {
    #[serde(default)]
    pub marketplace: bool,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("mode", &self.mode)
            .field("server", &self.server)
            .field("database", &self.database)
            .field("auth", &self.auth)
            .field("secrets", &self.secrets)
            .field("plugins", &self.plugins)
            .field("portals", &self.portals)
            .field("jobs", &self.jobs)
            .field("mail", &self.mail)
            .field("webhooks", &self.webhooks)
            .field("features", &self.features)
            .finish()
    }
}

fn redacted(set: bool) -> Option<&'static str> {
    set.then_some("[redacted]")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default, deserialize_with = "string_list")]
    pub trusted_proxies: Vec<String>,
}

/// Accepts a TOML list or a comma-separated environment string.
fn string_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(raw) => Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect()),
        other => serde_json::from_value(other)
            .map_err(|_| D::Error::custom("expected a list of strings")),
    }
}

pub(crate) fn trusted_proxies(
    server: &ServerConfig,
) -> Result<Vec<ecom_api::TrustedProxy>, figment::Error> {
    server
        .trusted_proxies
        .iter()
        .map(|raw| {
            raw.parse().map_err(|()| {
                figment::Error::from(
                    "invalid configuration at server.trusted_proxies: expected IP addresses or CIDR ranges",
                )
            })
        })
        .collect()
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DatabaseConfig {
    pub url: Option<String>,
    pub migration_url: Option<String>,
}

impl fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseConfig")
            .field("url", &redacted(self.url.is_some()))
            .field("migration_url", &redacted(self.migration_url.is_some()))
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AuthConfig {
    #[serde(default, deserialize_with = "key_list")]
    pub jwt_keys: Vec<KeyEntry>,
    pub token_pepper: Option<String>,
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("jwt_keys", &self.jwt_keys)
            .field("token_pepper", &redacted(self.token_pepper.is_some()))
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SecretsConfig {
    #[serde(default, deserialize_with = "key_list")]
    pub keys: Vec<KeyEntry>,
    pub signing_key: Option<String>,
}

impl fmt::Debug for SecretsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretsConfig")
            .field("keys", &self.keys)
            .field("signing_key", &redacted(self.signing_key.is_some()))
            .finish()
    }
}

/// One named key: `{kid, key}` for JWT signing, `{id, key}` for secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    #[serde(alias = "kid")]
    pub id: String,
    pub key: String,
}

impl fmt::Debug for KeyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyEntry")
            .field("id", &self.id)
            .field("key", &"[redacted]")
            .finish()
    }
}

/// Accepts a TOML list of tables or the environment form `id:base64,id2:base64`.
pub(crate) fn key_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<KeyEntry>, D::Error> {
    // figment wraps values; a Value round trip keeps serde untagged enums out of the provider path.
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (id, key) = part
                    .split_once(':')
                    .ok_or_else(|| D::Error::custom("key list must be id:base64,id:base64"))?;
                Ok(KeyEntry {
                    id: id.trim().to_string(),
                    key: key.trim().to_string(),
                })
            })
            .collect(),
        serde_json::Value::Array(items) => items
            .into_iter()
            .map(|item| {
                serde_json::from_value(item)
                    .map_err(|_| D::Error::custom("key entry needs an id or kid and a key"))
            })
            .collect(),
        _ => Err(D::Error::custom(
            "key list must be a list or id:base64 string",
        )),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginsConfig {
    #[serde(default)]
    pub allow_unsigned: bool,
    /// Development-only rewrites from a plugin HTTP host to a base URL,
    /// such as `{"api.stripe.com" = "http://127.0.0.1:12111"}`.
    #[serde(default, deserialize_with = "host_map")]
    pub dev_http_overrides: BTreeMap<String, String>,
    /// Publisher public keys loaded into `plugin_publisher_keys` at startup.
    #[serde(default, deserialize_with = "trusted_key_list")]
    pub trusted_keys: Vec<TrustedPublisherKey>,
    /// When set, verified archives are written under this path.
    #[serde(default)]
    pub cache_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPublisherKey {
    pub publisher: String,
    pub key_id: String,
    pub public_key: String,
}

/// Accepts a TOML list of tables or `publisher:key_id:base64,...`.
fn trusted_key_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<TrustedPublisherKey>, D::Error> {
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut bits = part.splitn(3, ':');
                let publisher = bits.next().unwrap_or("").trim();
                let key_id = bits.next().unwrap_or("").trim();
                let public_key = bits.next().unwrap_or("").trim();
                if publisher.is_empty() || key_id.is_empty() || public_key.is_empty() {
                    return Err(D::Error::custom(
                        "trusted key must be publisher:key_id:base64",
                    ));
                }
                Ok(TrustedPublisherKey {
                    publisher: publisher.to_string(),
                    key_id: key_id.to_string(),
                    public_key: public_key.to_string(),
                })
            })
            .collect(),
        other => serde_json::from_value(other)
            .map_err(|_| D::Error::custom("trusted keys must be a list of publisher keys")),
    }
}

/// Accepts a TOML table or the environment form `host=url,host2=url2`.
fn host_map<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    use serde::de::Error;
    let entries: Vec<(String, String)> = match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.split_once('=')
                    .map(|(host, url)| (host.to_owned(), url.to_owned()))
                    .ok_or_else(|| D::Error::custom("expected host=url pairs"))
            })
            .collect::<Result<_, _>>()?,
        other => serde_json::from_value::<BTreeMap<String, String>>(other)
            .map_err(|_| D::Error::custom("expected a table of host to url"))?
            .into_iter()
            .collect(),
    };
    Ok(entries
        .into_iter()
        .map(|(host, url)| (host.trim().to_ascii_lowercase(), url.trim().to_owned()))
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobsConfig {
    #[serde(default = "default_jobs_enabled")]
    pub enabled: bool,
    #[serde(default = "default_outbox_retention_days")]
    pub outbox_retention_days: u32,
}

fn default_jobs_enabled() -> bool {
    true
}

fn default_outbox_retention_days() -> u32 {
    7
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            enabled: default_jobs_enabled(),
            outbox_retention_days: default_outbox_retention_days(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MailConfig {
    #[serde(default)]
    pub smtp: Option<SmtpConfig>,
    /// Where development mail is written when `smtp` is unset. Defaults to `var/mail`.
    #[serde(default)]
    pub sink_dir: Option<String>,
    /// The sender address for stores without one of their own.
    #[serde(default)]
    pub from: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SmtpConfig {
    pub host: String,
    #[serde(default = "smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "smtp_tls")]
    pub tls: String,
}

fn smtp_port() -> u16 {
    587
}

fn smtp_tls() -> String {
    "starttls".into()
}

impl fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &redacted(self.password.is_some()))
            .field("tls", &self.tls)
            .finish()
    }
}

/// The plugin host settings for this configuration.
pub(crate) fn host_config(config: &Config) -> Result<ecom_plugin_host::HostConfig, figment::Error> {
    let development = config.mode == "development";
    let overrides = &config.plugins.dev_http_overrides;
    if !development && !overrides.is_empty() {
        return Err(figment::Error::from(
            "invalid configuration at plugins.dev_http_overrides: refused in production",
        ));
    }
    if overrides.iter().any(|(host, url)| {
        host.is_empty() || ecom_plugin_host::override_target(url).is_none()
    }) {
        return Err(figment::Error::from(
            "invalid configuration at plugins.dev_http_overrides: expected host to http(s) URL",
        ));
    }
    if let Some(from) = &config.mail.from {
        let from = from.trim();
        let valid = from
            .split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
            && !from
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ','));
        if !valid {
            return Err(figment::Error::from(
                "invalid configuration at mail.from: expected an email address",
            ));
        }
    }
    let smtp = match &config.mail.smtp {
        Some(_) if !development && config.mail.from.is_none() => {
            return Err(figment::Error::from(
                "invalid configuration at mail.from: required with mail.smtp in production",
            ));
        }
        Some(smtp) => {
            let host = smtp.host.trim().to_ascii_lowercase();
            let tls = smtp.tls.trim().to_ascii_lowercase();
            let secure = matches!(tls.as_str(), "starttls" | "tls");
            let valid = !host.is_empty()
                && smtp.port != 0
                && if development {
                    secure || tls == "none"
                } else {
                    secure && matches!(smtp.port, 465 | 587 | 2525)
                };
            if !valid {
                return Err(figment::Error::from(
                    "invalid configuration at mail.smtp: expected a host, a TLS mode, and a supported port",
                ));
            }
            Some(ecom_plugin_host::SmtpRelay {
                host,
                port: smtp.port,
                username: smtp.username.clone(),
                password: smtp.password.clone(),
                tls,
            })
        }
        None => None,
    };
    Ok(ecom_plugin_host::HostConfig {
        development,
        dev_http_overrides: overrides.clone(),
        smtp,
        mail_sink_dir: config.mail.sink_dir.as_ref().map(Into::into),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhooksConfig {
    #[serde(default = "default_jobs_enabled")]
    pub enabled: bool,
    /// Development-only hosts that may be internal and receive webhooks over HTTP.
    #[serde(default, deserialize_with = "string_list")]
    pub allowed_internal_hosts: Vec<String>,
    /// How long one delivery may take, such as `30s`.
    #[serde(default = "webhook_timeout", deserialize_with = "duration_text")]
    pub timeout: String,
}

/// Accepts `30s`, `500ms`, or a whole number of seconds.
fn duration_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    use serde::de::Error;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(raw) => Ok(raw),
        serde_json::Value::Number(n) if n.is_u64() => Ok(format!("{n}s")),
        _ => Err(D::Error::custom("expected a duration")),
    }
}

fn webhook_timeout() -> String {
    "30s".into()
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allowed_internal_hosts: Vec::new(),
            timeout: webhook_timeout(),
        }
    }
}

/// The outbound webhook policy for this configuration.
pub(crate) fn webhook_policy(
    config: &Config,
) -> Result<ecom_kernel::network::WebhookPolicy, figment::Error> {
    let webhooks = &config.webhooks;
    let hosts: Vec<String> = webhooks
        .allowed_internal_hosts
        .iter()
        .map(|h| {
            h.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.')
                .to_ascii_lowercase()
        })
        .collect();
    if config.mode != "development" && !hosts.is_empty() {
        return Err(figment::Error::from(
            "invalid configuration at webhooks.allowed_internal_hosts: refused in production",
        ));
    }
    if hosts
        .iter()
        .any(|h| h.is_empty() || h.contains(['/', '*', ' ']))
    {
        return Err(figment::Error::from(
            "invalid configuration at webhooks.allowed_internal_hosts: expected host names",
        ));
    }
    let raw = webhooks.timeout.trim();
    let timeout = match (raw.strip_suffix("ms"), raw.strip_suffix('s')) {
        (Some(ms), _) => ms.parse().ok().map(std::time::Duration::from_millis),
        (None, Some(s)) => s.parse().ok().map(std::time::Duration::from_secs),
        _ => raw.parse().ok().map(std::time::Duration::from_secs),
    }
    .filter(|t| !t.is_zero() && *t <= std::time::Duration::from_secs(120))
    .ok_or_else(|| {
        figment::Error::from(
            "invalid configuration at webhooks.timeout: expected a duration up to 120s",
        )
    })?;
    Ok(ecom_kernel::network::WebhookPolicy {
        enabled: webhooks.enabled,
        allowed_internal_hosts: hosts,
        timeout,
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortalsConfig {
    pub admin_dir: Option<String>,
    /// Origin that serves plugin screen bundles. Development defaults to sandbox.localhost.
    pub sandbox_origin: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "development".into(),
            server: ServerConfig {
                bind: "0.0.0.0:8080".into(),
                public_url: None,
                trusted_proxies: Vec::new(),
            },
            database: DatabaseConfig::default(),
            auth: AuthConfig::default(),
            secrets: SecretsConfig::default(),
            plugins: PluginsConfig::default(),
            portals: PortalsConfig::default(),
            jobs: JobsConfig::default(),
            mail: MailConfig::default(),
            webhooks: WebhooksConfig::default(),
            features: FeaturesConfig::default(),
        }
    }
}

pub fn load_config() -> Result<Config, figment::Error> {
    let mut figment = Figment::from(Serialized::defaults(Config::default()))
        .merge(Toml::file("ecom.toml"))
        .merge(Env::prefixed("ECOM_").split("__"));
    // Figment parses numeric-looking values, which would reject or alter credentials.
    for (name, raw) in std::env::vars_os() {
        let key = match name.to_string_lossy().to_ascii_uppercase().as_str() {
            "ECOM_MAIL__SMTP__USERNAME" => "mail.smtp.username",
            "ECOM_MAIL__SMTP__PASSWORD" => "mail.smtp.password",
            _ => continue,
        };
        if let Ok(raw) = raw.into_string() {
            figment = figment.merge(Serialized::default(key, raw));
        }
    }
    let mut config = extract_config(figment)?;
    if config.mode == "development" && config.portals.sandbox_origin.is_none() {
        let port = config
            .server
            .bind
            .rsplit_once(':')
            .map(|(_, port)| port)
            .unwrap_or("8080");
        config.portals.sandbox_origin = Some(format!("http://sandbox.localhost:{port}"));
    }
    validate_mode(&config.mode)?;
    trusted_proxies(&config.server)?;
    if config.jobs.outbox_retention_days == 0 {
        return Err(figment::Error::from(
            "invalid configuration at jobs.outbox_retention_days: must be at least 1",
        ));
    }
    host_config(&config)?;
    webhook_policy(&config)?;
    Ok(config)
}

fn extract_config(figment: Figment) -> Result<Config, figment::Error> {
    figment
        .extract()
        .map_err(|err| figment::Error::from(describe(&err)))
}

/// Where a config error is, without the value, which may be a secret.
fn describe(err: &figment::Error) -> String {
    let mut out = String::from("invalid configuration");
    if !err.path.is_empty() {
        out.push_str(&format!(" at {}", err.path.join(".")));
    }
    for origin in err.origins() {
        out.push_str(&format!(" in {}", origin.metadata.name));
        if let Some(source) = &origin.metadata.source {
            out.push_str(&format!(" {source}"));
        }
        if origin.profile.is_none()
            && let Some((line, column)) = toml_position(&err.kind.to_string())
        {
            out.push_str(&format!(" line {line}, column {column}"));
        }
    }
    out
}

fn toml_position(message: &str) -> Option<(u32, u32)> {
    let rest = message
        .lines()
        .next()?
        .strip_prefix("TOML parse error at line ")?;
    let (line, column) = rest.split_once(", column ")?;
    Some((line.parse().ok()?, column.trim().parse().ok()?))
}

pub fn validate_mode(mode: &str) -> Result<(), figment::Error> {
    if mode != "development" && mode != "production" {
        return Err(figment::Error::from(
            "invalid configuration at mode: mode must be development or production",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(figment: Figment) -> Config {
        Figment::from(Serialized::defaults(Config::default()))
            .merge(figment)
            .extract()
            .unwrap()
    }

    #[test]
    fn config_errors_name_the_place_without_the_value() {
        let load = |figment: Figment| {
            let err = extract_config(
                Figment::from(Serialized::defaults(Config::default())).merge(figment),
            )
            .unwrap_err();
            format!("{err} {err:?}")
        };
        let syntax = load(Figment::from(Toml::string(
            "[auth]\ntoken_pepper=hunter2secret\n",
        )));
        assert!(!syntax.contains("hunter2secret"), "{syntax}");
        assert!(syntax.contains("line 2, column"), "{syntax}");
        let typed = load(Figment::from(Toml::string("auth = \"hunter2secret\"\n")));
        assert!(!typed.contains("hunter2secret"), "{typed}");
        assert!(
            typed.contains("at auth") && typed.contains("TOML"),
            "{typed}"
        );
        let env = load(Figment::from(Serialized::default(
            "secrets",
            "hunter2secret",
        )));
        assert!(
            !env.contains("hunter2secret") && env.contains("at secrets"),
            "{env}"
        );
        let mode = validate_mode("hunter2secret").unwrap_err().to_string();
        assert!(!mode.contains("hunter2secret"));
    }

    #[test]
    fn trusted_proxies_accept_lists_and_strings() {
        assert!(Config::default().server.trusted_proxies.is_empty());
        let listed = extract(Figment::from(Toml::string(
            "[server]\ntrusted_proxies = [\"10.0.0.0/8\", \"::1\"]\n",
        )));
        assert_eq!(trusted_proxies(&listed.server).unwrap().len(), 2);
        let joined = extract(Figment::from(Serialized::default(
            "server.trusted_proxies",
            "10.0.0.0/8, 192.0.2.1",
        )));
        assert_eq!(trusted_proxies(&joined.server).unwrap().len(), 2);
        let bad = extract(Figment::from(Serialized::default(
            "server.trusted_proxies",
            "nope",
        )));
        assert!(trusted_proxies(&bad.server).is_err());
    }

    #[test]
    fn key_lists_accept_tables_and_strings() {
        let tables = extract(Figment::from(Toml::string(
            "[[auth.jwt_keys]]\nkid = \"a\"\nkey = \"one\"\n[[secrets.keys]]\nid = \"b\"\nkey = \"two\"\n",
        )));
        assert_eq!(tables.auth.jwt_keys[0].id, "a");
        assert_eq!(tables.secrets.keys[0].key, "two");

        let strings = extract(Figment::from(Serialized::default(
            "secrets.keys",
            "a:AbC=,b:dEf=",
        )));
        let ids: Vec<_> = strings.secrets.keys.iter().map(|k| k.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(strings.secrets.keys[1].key, "dEf=");
    }

    #[test]
    fn plugin_host_settings_guard_production() {
        let mut config = extract(Figment::from(Toml::string(
            "[plugins.dev_http_overrides]\n\"API.stripe.com\" = \"http://127.0.0.1:12111\"\n\
             [mail.smtp]\nhost = \"smtp.test\"\npassword = \"hunter2\"\n",
        )));
        let host = host_config(&config).unwrap();
        assert_eq!(
            host.dev_http_overrides["api.stripe.com"],
            "http://127.0.0.1:12111"
        );
        assert_eq!(host.smtp.as_ref().unwrap().port, 587);
        assert!(!format!("{config:?} {host:?}").contains("hunter2"));
        config.mode = "production".into();
        assert!(host_config(&config).is_err());
        config.plugins.dev_http_overrides.clear();
        let missing = host_config(&config).unwrap_err().to_string();
        assert!(missing.contains("mail.from"), "{missing}");
        config.mail.from = Some("shop@example.com".into());
        assert!(!host_config(&config).unwrap().development);
        config.mail.smtp.as_mut().unwrap().tls = "none".into();
        assert!(host_config(&config).is_err());

        let env = extract(Figment::from(Serialized::default(
            "plugins.dev_http_overrides",
            "api.stripe.com=http://127.0.0.1:12111",
        )));
        assert_eq!(env.plugins.dev_http_overrides.len(), 1);
    }

    #[test]
    fn webhook_settings_guard_production() {
        let policy = webhook_policy(&Config::default()).unwrap();
        assert!(policy.enabled && policy.timeout.as_secs() == 30);
        let mut config = extract(Figment::from(Serialized::default(
            "webhooks.allowed_internal_hosts",
            "LocalHost, 127.0.0.1",
        )));
        assert_eq!(
            webhook_policy(&config).unwrap().allowed_internal_hosts,
            ["localhost", "127.0.0.1"]
        );
        config.mode = "production".into();
        assert!(webhook_policy(&config).is_err());
        config.webhooks.allowed_internal_hosts.clear();
        for value in [serde_json::json!(45), serde_json::json!("45")] {
            let numbered = extract(Figment::from(Serialized::default(
                "webhooks.timeout",
                value,
            )));
            assert_eq!(webhook_policy(&numbered).unwrap().timeout.as_secs(), 45);
        }
        config.webhooks.timeout = "0s".into();
        assert!(webhook_policy(&config).is_err());
    }

    #[test]
    fn marketplace_feature_defaults_off() {
        assert!(!Config::default().features.marketplace);
        let loaded = extract(Figment::from(Toml::string(
            "[features]\nmarketplace = true\n",
        )));
        assert!(loaded.features.marketplace);
    }
}
