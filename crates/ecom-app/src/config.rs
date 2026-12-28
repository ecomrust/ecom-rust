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

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "development".into(),
            server: ServerConfig {
                bind: "0.0.0.0:8080".into(),
            },
            database: DatabaseConfig::default(),
        }
    }
}

pub fn load_config() -> Result<Config, figment::Error> {
    Figment::from(Serialized::defaults(Config::default()))
        .merge(Toml::file("ecom.toml"))
        .merge(Env::prefixed("ECOM_").split("__"))
        .extract()
}
