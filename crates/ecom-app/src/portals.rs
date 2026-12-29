use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use crate::Config;

const CONFIG_MARKER: &str = "<!--ecom-config-->";

const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self'; style-src-attr 'unsafe-inline'; img-src 'self' data: blob:; \
media-src 'self' blob:; connect-src 'self'; \
frame-src https://www.youtube-nocookie.com https://player.vimeo.com; \
font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// The whole HTTP surface `serve()` runs.
pub fn router(
    config: &Config,
    api: Option<ecom_api::AppState>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    let admin = match config.portals.admin_dir.as_deref() {
        Some(dir) if !dir.is_empty() => Some(Arc::new(AdminPortal::load(Path::new(dir), config)?)),
        _ => None,
    };
    let portal = Router::new()
        .route("/admin", get(|| async { Redirect::permanent("/admin/") }))
        .route("/admin/", get(admin_page))
        .route("/admin/{*path}", get(admin_page))
        .layer(axum::middleware::map_response(security_headers))
        .with_state(admin);
    let mut app = Router::new()
        .route("/health/live", get(|| async { "ok" }))
        .merge(portal);
    if let Some(api) = api {
        app = app.merge(ecom_api::build_router(api));
    }
    Ok(app)
}

struct AdminPortal {
    index: Bytes,
    etag: HeaderValue,
    assets: HashMap<String, (&'static str, Bytes)>,
}

impl AdminPortal {
    fn load(dir: &Path, config: &Config) -> Result<Self, String> {
        let fail = |path: &Path, err: &dyn std::fmt::Display| {
            format!("portals.admin_dir {}: {err}", path.display())
        };
        let index_path = dir.join("index.html");
        let is_file = index_path
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file());
        if !is_file {
            return Err(fail(dir, &"index.html was not found"));
        }
        let index = std::fs::read_to_string(&index_path).map_err(|err| fail(&index_path, &err))?;
        if !index.contains(CONFIG_MARKER) {
            return Err(fail(
                &index_path,
                &format!("the {CONFIG_MARKER} marker is missing"),
            ));
        }
        let settings = serde_json::json!({
            "portal": "admin",
            "base_path": "/admin",
            "api_base": "/api/v1/admin",
            "version": env!("CARGO_PKG_VERSION"),
            "mode": config.mode,
        })
        .to_string()
        .replace('<', "\\u003c");
        let block =
            format!("<script type=\"application/json\" id=\"ecom-config\">{settings}</script>");
        let index = Bytes::from(index.replacen(CONFIG_MARKER, &block, 1));

        let mut hasher = DefaultHasher::new();
        index.hash(&mut hasher);
        let etag = HeaderValue::from_str(&format!("\"{:016x}\"", hasher.finish()))
            .map_err(|err| err.to_string())?;

        let mut assets = HashMap::new();
        let root = dir.join("assets");
        if !root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(fail(&root, &"assets directory was not found"));
        }
        collect(&root, "", &mut assets).map_err(|err| fail(&root, &err))?;
        Ok(Self {
            index,
            etag,
            assets,
        })
    }
}

/// Loads only regular files of known web types, so links cannot reach outside the build.
fn collect(
    dir: &Path,
    prefix: &str,
    assets: &mut HashMap<String, (&'static str, Bytes)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let key = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(&entry.path(), &format!("{key}/"), assets)?;
        } else if kind.is_file()
            && let Some(mime) = mime_type(&name)
        {
            assets.insert(key, (mime, std::fs::read(entry.path())?.into()));
        }
    }
    Ok(())
}

fn mime_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "wasm" => "application/wasm",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

async fn admin_page(
    State(portal): State<Option<Arc<AdminPortal>>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match portal {
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            "The admin portal is not installed.",
        )
            .into_response(),
        Some(portal) => portal.respond(uri.path(), &headers),
    }
}

async fn security_headers(mut response: Response) -> Response {
    let out = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-opener-policy", "same-origin"),
    ] {
        out.insert(name, HeaderValue::from_static(value));
    }
    response
}

impl AdminPortal {
    fn respond(&self, path: &str, headers: &HeaderMap) -> Response {
        let rest = path.strip_prefix("/admin/").unwrap_or_default();
        let lower = rest.to_ascii_lowercase();
        if rest.split('/').any(|part| part == "..")
            || ["%2e", "%2f", "%5c", "\\"]
                .iter()
                .any(|bad| lower.contains(bad))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        if rest == "assets" || rest.starts_with("assets/") {
            let asset = rest
                .strip_prefix("assets/")
                .and_then(|key| self.assets.get(key));
            return match asset {
                Some((mime, body)) => (
                    [
                        (header::CONTENT_TYPE, *mime),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    body.clone(),
                )
                    .into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
        let mut response = if headers.get(header::IF_NONE_MATCH) == Some(&self.etag) {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                self.index.clone(),
            )
                .into_response()
        };
        let out = response.headers_mut();
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        out.insert(header::ETAG, self.etag.clone());
        response
    }
}
