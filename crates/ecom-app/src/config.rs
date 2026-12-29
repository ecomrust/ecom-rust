use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub mode: String,
    pub server: ServerConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub plugins: PluginsConfig,
    #[serde(default)]
    pub portals: PortalsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DatabaseConfig {
    pub url: Option<String>,
    pub migration_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginsConfig {
    #[serde(default)]
    pub allow_unsigned: bool,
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
            },
            database: DatabaseConfig::default(),
            plugins: PluginsConfig::default(),
            portals: PortalsConfig::default(),
        }
    }
}

pub fn load_config() -> Result<Config, figment::Error> {
    let config: Config = Figment::from(Serialized::defaults(Config::default()))
        .merge(Toml::file("ecom.toml"))
        .merge(Env::prefixed("ECOM_").split("__"))
        .extract()?;
    validate_mode(&config.mode)?;
    Ok(config)
}

pub fn validate_mode(mode: &str) -> Result<(), figment::Error> {
    if mode != "development" && mode != "production" {
        return Err(figment::Error::from(format!(
            "mode must be development or production, got {mode}"
        )));
    }
    Ok(())
}
