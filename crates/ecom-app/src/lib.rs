use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub mode: String,
    pub server: ServerConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "development".into(),
            server: ServerConfig {
                bind: "0.0.0.0:8080".into(),
            },
        }
    }
}

pub fn load_config() -> Result<Config, figment::Error> {
    Figment::from(Serialized::defaults(Config::default()))
        .merge(Toml::file("ecom.toml"))
        .merge(Env::prefixed("ECOM_").split("__"))
        .extract()
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    // shortcut: health-only listener, migrate and data-plane connect land later
    let app = axum::Router::new().route("/health/live", axum::routing::get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind(&config.server.bind).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_mode_and_bind() {
        let config: Config = Figment::from(Serialized::defaults(Config::default()))
            .extract()
            .unwrap();
        assert_eq!(config.mode, "development");
        assert_eq!(config.server.bind, "0.0.0.0:8080");
    }
}
