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
    #[serde(default)]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub custom_fields: Vec<CustomFieldDecl>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CustomFieldDecl {
    pub resource: String,
    pub key: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub storefront_visible: bool,
    #[serde(default)]
    pub storefront_writable: bool,
    #[serde(default)]
    pub seller_writable: bool,
    #[serde(default)]
    pub searchable: bool,
    #[serde(default)]
    pub sortable: bool,
    #[serde(default)]
    pub readonly: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    #[serde(default)]
    pub data: Vec<String>,
    /// Outbound HTTPS hosts: exact, `*.example.com`, or `config:<key>`.
    #[serde(default)]
    pub http: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub storage: bool,
    #[serde(default)]
    pub jobs: bool,
    #[serde(default)]
    pub custom_fields: bool,
    #[serde(default)]
    pub external_references: bool,
    #[serde(default)]
    pub cache: bool,
    #[serde(default)]
    pub files: bool,
    /// SMTP relays. `mail.smtp` names the installation relay.
    #[serde(default)]
    pub smtp: Vec<String>,
    #[serde(default)]
    pub core_services: Vec<String>,
    #[serde(default)]
    pub publish_events: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub contract: String,
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub storefront_adapter: Option<String>,
    #[serde(default)]
    pub schema: Option<String>,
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

/// One grantable row per declared capability. Boolean flags use an empty value.
pub fn declared_capabilities(capabilities: &Capabilities) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let lists = [
        ("data", capabilities.data.as_slice()),
        ("http", capabilities.http.as_slice()),
        ("events", capabilities.events.as_slice()),
        ("smtp", capabilities.smtp.as_slice()),
        ("core_services", capabilities.core_services.as_slice()),
    ];
    for (kind, values) in lists {
        for value in values {
            rows.push((kind.to_string(), value.clone()));
        }
    }
    let flags = [
        ("storage", capabilities.storage),
        ("jobs", capabilities.jobs),
        ("custom_fields", capabilities.custom_fields),
        ("external_references", capabilities.external_references),
        ("cache", capabilities.cache),
        ("files", capabilities.files),
        ("publish_events", capabilities.publish_events),
    ];
    for (kind, on) in flags {
        if on {
            rows.push((kind.to_string(), String::new()));
        }
    }
    rows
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
