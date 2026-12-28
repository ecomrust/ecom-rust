use crate::error::HostError;
use semver::{Version, VersionReq};
use serde::Deserialize;

pub const HOST_API_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub host_api: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub component: Option<String>,
    #[serde(default)]
    pub default_enabled: Option<bool>,
    #[serde(default)]
    pub providers: Vec<Provider>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub contract: String,
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
}

pub fn parse_manifest(toml_src: &str) -> Result<Manifest, HostError> {
    let manifest: Manifest =
        toml::from_str(toml_src).map_err(|e| HostError::new("invalid_manifest", e.to_string()))?;
    if manifest.id.is_empty() || manifest.version.is_empty() || manifest.host_api.is_empty() {
        return Err(HostError::new(
            "invalid_manifest",
            "missing required fields",
        ));
    }
    Version::parse(&manifest.version)
        .map_err(|e| HostError::new("invalid_manifest", format!("version: {e}")))?;
    Ok(manifest)
}

pub fn host_api_matches(requirement: &str) -> Result<(), HostError> {
    let req = VersionReq::parse(requirement).map_err(|e| {
        HostError::new(
            "incompatible_host_api",
            format!("host_api requirement is not SemVer: {e}"),
        )
    })?;
    let host = Version::parse(HOST_API_VERSION).expect("host api version");
    if req.matches(&host) {
        Ok(())
    } else {
        Err(HostError::new(
            "incompatible_host_api",
            format!("package requires host_api {requirement}, host is {HOST_API_VERSION}"),
        ))
    }
}
