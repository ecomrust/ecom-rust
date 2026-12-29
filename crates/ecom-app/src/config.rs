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
    #[serde(default)]
    pub dev_http_overrides: bool,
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
pub struct MailConfig {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebhooksConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PortalsConfig {
    pub admin_dir: Option<String>,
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
        }
    }
}

pub fn load_config() -> Result<Config, figment::Error> {
    let config = extract_config(
        Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::file("ecom.toml"))
            .merge(Env::prefixed("ECOM_").split("__")),
    )?;
    validate_mode(&config.mode)?;
    trusted_proxies(&config.server)?;
    if config.jobs.outbox_retention_days == 0 {
        return Err(figment::Error::from(
            "invalid configuration at jobs.outbox_retention_days: must be at least 1",
        ));
    }
    if config.mode == "production" && config.plugins.dev_http_overrides {
        return Err(figment::Error::from(
            "invalid configuration at plugins.dev_http_overrides: refused in production",
        ));
    }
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
    let rest = message.lines().next()?.strip_prefix("TOML parse error at line ")?;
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
            let err = extract_config(Figment::from(Serialized::defaults(Config::default())).merge(figment))
                .unwrap_err();
            format!("{err} {err:?}")
        };
        let syntax = load(Figment::from(Toml::string("[auth]\ntoken_pepper=hunter2secret\n")));
        assert!(!syntax.contains("hunter2secret"), "{syntax}");
        assert!(syntax.contains("line 2, column"), "{syntax}");
        let typed = load(Figment::from(Toml::string("auth = \"hunter2secret\"\n")));
        assert!(!typed.contains("hunter2secret"), "{typed}");
        assert!(typed.contains("at auth") && typed.contains("TOML"), "{typed}");
        let env = load(Figment::from(Serialized::default("secrets", "hunter2secret")));
        assert!(!env.contains("hunter2secret") && env.contains("at secrets"), "{env}");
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
        let bad = extract(Figment::from(Serialized::default("server.trusted_proxies", "nope")));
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
}
