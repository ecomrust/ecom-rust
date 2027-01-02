use std::fmt;
use std::io::Write;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ecom_api::ServerSettings;
use ecom_identity::AuthKeys;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::config::{AuthConfig, Config, KeyEntry, SecretsConfig};

/// Keys and server settings shared by the server and the operator commands.
pub struct ResolvedSecrets {
    pub keys: AuthKeys,
    pub settings: ServerSettings,
}

impl fmt::Debug for ResolvedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSecrets")
            .field("public_url", &self.settings.public_url)
            .field("development", &self.settings.development)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct DevSecrets {
    auth: AuthConfig,
    secrets: SecretsConfig,
}

fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn listed(value: &[KeyEntry]) -> Option<&[KeyEntry]> {
    (!value.is_empty()).then_some(value)
}

/// Loads the auth and secrets keys. Production requires all of them; development
/// keeps missing ones in `dir/.ecom/dev-secrets.toml`.
pub fn resolve_secrets(config: &Config, dir: &Path) -> Result<ResolvedSecrets, String> {
    let development = config.mode == "development";
    let public_url = present(&config.server.public_url);
    let jwt_keys = listed(&config.auth.jwt_keys);
    let pepper = present(&config.auth.token_pepper);
    let secret_keys = listed(&config.secrets.keys);
    let signing_key = present(&config.secrets.signing_key);

    let dev;
    let (public_url, jwt_keys, pepper, secret_keys, signing_key) = if development {
        let public_url = match public_url {
            Some(url) => url.to_string(),
            None => {
                let port = config
                    .server
                    .bind
                    .rsplit_once(':')
                    .and_then(|(_, port)| port.parse::<u16>().ok())
                    .ok_or("server.bind needs a port")?;
                format!("http://localhost:{port}")
            }
        };
        if let (Some(j), Some(p), Some(s), Some(k)) = (jwt_keys, pepper, secret_keys, signing_key) {
            (public_url, j, p, s, k)
        } else {
            dev = load_or_create(dir)?;
            (
                public_url,
                jwt_keys.unwrap_or(&dev.auth.jwt_keys),
                pepper
                    .or(dev.auth.token_pepper.as_deref())
                    .unwrap_or_default(),
                secret_keys.unwrap_or(&dev.secrets.keys),
                signing_key
                    .or(dev.secrets.signing_key.as_deref())
                    .unwrap_or_default(),
            )
        }
    } else if let (Some(u), Some(j), Some(p), Some(s), Some(k)) =
        (public_url, jwt_keys, pepper, secret_keys, signing_key)
    {
        (u.to_string(), j, p, s, k)
    } else {
        let missing: Vec<&str> = [
            ("server.public_url", public_url.is_none()),
            ("auth.jwt_keys", jwt_keys.is_none()),
            ("auth.token_pepper", pepper.is_none()),
            ("secrets.keys", secret_keys.is_none()),
            ("secrets.signing_key", signing_key.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, absent)| absent.then_some(name))
        .collect();
        return Err(format!("production requires {}", missing.join(", ")));
    };

    let public_url = normalize_public_url(&public_url)?;

    let keys = AuthKeys::from_config(
        decode_list("auth.jwt_keys", jwt_keys)?,
        decode_key("auth.token_pepper", pepper)?,
    )?;
    let secret_keys: Vec<[u8; 32]> = decode_list("secrets.keys", secret_keys)?
        .into_iter()
        .map(|(_, key)| key)
        .collect();
    let secrets = ecom_kernel::SecretBox::new(secret_keys.clone())
        .map_err(|_| "secrets.keys must contain at least one key".to_string())?;
    let settings = ServerSettings {
        public_url,
        development,
        sandbox_origin: None,
        marketplace: false,
        trusted_proxies: crate::config::trusted_proxies(&config.server)
            .map_err(|e| e.to_string())?,
        secret_keys,
        signing_key: decode_key("secrets.signing_key", signing_key)?,
        secrets,
    };
    Ok(ResolvedSecrets { keys, settings })
}

fn normalize_public_url(raw: &str) -> Result<String, String> {
    let url = raw.trim_end_matches('/');
    let uri: axum::http::Uri = url
        .parse()
        .map_err(|_| "server.public_url must be an http or https URL")?;
    let (Some(scheme @ ("http" | "https")), Some(authority)) = (uri.scheme_str(), uri.authority())
    else {
        return Err("server.public_url must be an http or https URL".into());
    };
    // Browsers omit default ports from Origin, which is compared with this URL.
    let default_port = matches!(
        (scheme, authority.port_u16()),
        ("https", Some(443)) | ("http", Some(80))
    );
    let Some((head, rest)) = url.split_once("://").filter(|_| default_port) else {
        return Ok(url.to_string());
    };
    let tail = &rest[authority.as_str().len()..];
    let host = authority
        .as_str()
        .rsplit_once(':')
        .map_or(authority.as_str(), |(host, _)| host);
    Ok(format!("{head}://{host}{tail}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn public_url_drops_default_ports() {
        for (raw, want) in [
            ("https://shop.example:443/", "https://shop.example"),
            ("http://[::1]:80/base", "http://[::1]/base"),
            ("http://shop.example:443", "http://shop.example:443"),
            ("https://shop.example:8443", "https://shop.example:8443"),
        ] {
            assert_eq!(super::normalize_public_url(raw).unwrap(), want);
        }
    }
}

fn decode_key(name: &str, raw: &str) -> Result<[u8; 32], String> {
    STANDARD
        .decode(raw.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("{name} must be 32 bytes of standard base64"))
}

fn decode_list(name: &str, list: &[KeyEntry]) -> Result<Vec<(String, [u8; 32])>, String> {
    if list.is_empty() {
        return Err(format!("{name} needs at least one key"));
    }
    let mut out: Vec<(String, [u8; 32])> = Vec::with_capacity(list.len());
    for entry in list {
        let id = entry.id.trim();
        if id.is_empty() || out.iter().any(|(seen, _)| seen == id) {
            return Err(format!("{name} needs unique, non-empty key ids"));
        }
        out.push((id.to_string(), decode_key(name, &entry.key)?));
    }
    Ok(out)
}

fn random_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    STANDARD.encode(bytes)
}

fn read_dev(path: &Path) -> Result<DevSecrets, String> {
    let malformed = |why: &str| format!("{} is malformed: {why}", path.display());
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // The parser's own message quotes the offending line, which may hold a key.
    let dev: DevSecrets = toml::from_str(&raw).map_err(|_| malformed("invalid TOML"))?;
    let check = || -> Result<(), String> {
        decode_list("auth.jwt_keys", &dev.auth.jwt_keys)?;
        decode_key(
            "auth.token_pepper",
            dev.auth.token_pepper.as_deref().unwrap_or_default(),
        )?;
        decode_list("secrets.keys", &dev.secrets.keys)?;
        decode_key(
            "secrets.signing_key",
            dev.secrets.signing_key.as_deref().unwrap_or_default(),
        )?;
        Ok(())
    };
    check().map_err(|e| malformed(&e))?;
    Ok(dev)
}

fn load_or_create(dir: &Path) -> Result<DevSecrets, String> {
    let folder = dir.join(".ecom");
    let path = folder.join("dev-secrets.toml");
    if path.try_exists().map_err(|e| e.to_string())? {
        return read_dev(&path);
    }
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let entry = || {
        vec![KeyEntry {
            id: "dev".into(),
            key: random_key(),
        }]
    };
    let fresh = DevSecrets {
        auth: AuthConfig {
            jwt_keys: entry(),
            token_pepper: Some(random_key()),
        },
        secrets: SecretsConfig {
            keys: entry(),
            signing_key: Some(random_key()),
        },
    };
    let body = toml::to_string(&fresh).map_err(|e| e.to_string())?;
    let temp = folder.join(format!(".dev-secrets.{:016x}.tmp", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&temp)
        .map_err(|e| format!("{}: {e}", temp.display()))?;
    let published = file
        .write_all(body.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::hard_link(&temp, &path));
    drop(file);
    let _ = std::fs::remove_file(&temp);
    match published {
        Ok(()) => Ok(fresh),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => read_dev(&path),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}
