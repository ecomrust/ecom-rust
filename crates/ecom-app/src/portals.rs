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

fn sandbox_csp(portal_origin: &str) -> String {
    let files = portal_origin.trim_end_matches('/');
    let img = if files.is_empty() {
        "img-src 'self' data: blob:".to_string()
    } else {
        format!("img-src 'self' data: blob: {files}")
    };
    format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; \
style-src-attr 'unsafe-inline'; {img}; connect-src 'self'; frame-ancestors {portal_origin}; \
base-uri 'none'; form-action 'none'"
    )
}

fn portal_csp(sandbox_origin: Option<&str>) -> String {
    let mut frame =
        String::from("frame-src https://www.youtube-nocookie.com https://player.vimeo.com");
    if let Some(origin) = sandbox_origin {
        frame.push(' ');
        frame.push_str(origin);
        if let Some((_, host)) = origin.split_once("://") {
            frame.push_str(&format!(" http://*.{host} https://*.{host}"));
        }
    }
    format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self'; style-src-attr 'unsafe-inline'; img-src 'self' data: blob:; \
media-src 'self' blob:; connect-src 'self'; {frame}; \
font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

/// The whole HTTP surface `serve()` runs.
pub fn router(
    config: &Config,
    api: Option<ecom_api::AppState>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    let csp = portal_csp(config.portals.sandbox_origin.as_deref());
    let admin = match config.portals.admin_dir.as_deref() {
        Some(dir) if !dir.is_empty() => {
            let mut portal = AdminPortal::load(Path::new(dir), config)?;
            portal.csp = csp.clone();
            Some(Arc::new(portal))
        }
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
    if let Some(api) = api.clone() {
        app = app.merge(ecom_api::build_router(api));
    }
    if let (Some(origin), Some(api)) = (config.portals.sandbox_origin.clone(), api) {
        app = app.layer(axum::middleware::from_fn_with_state(
            (origin, api),
            sandbox_gate,
        ));
    }
    Ok(app)
}

async fn sandbox_gate(
    State((origin, api)): State<(String, ecom_api::AppState)>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let sandbox_host = origin.split_once("://").map(|(_, host)| host).unwrap_or("");
    let host_only = host.split(':').next().unwrap_or(host);
    let sandbox_only = sandbox_host.split(':').next().unwrap_or(sandbox_host);
    let under = host_only == sandbox_only
        || host_only
            .strip_suffix(sandbox_only)
            .is_some_and(|prefix| prefix.ends_with('.'));
    if !under {
        return next.run(request).await;
    }
    let path = request.uri().path().trim_start_matches('/');
    let mut parts = path.split('/');
    let digest = parts.next().unwrap_or("");
    let rest = parts.collect::<Vec<_>>().join("/");
    let label = host_only
        .strip_suffix(sandbox_only)
        .unwrap_or("")
        .trim_end_matches('.');
    if label.is_empty() || digest.is_empty() || rest.is_empty() || rest.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match api
        .kernel
        .plugins
        .plugin_screen_file(label, digest, &rest)
        .await
    {
        Some((mime, bytes)) => (
            [
                (header::CONTENT_TYPE, mime),
                (
                    header::CONTENT_SECURITY_POLICY,
                    sandbox_csp(&api.settings.public_url),
                ),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct AdminPortal {
    index: Bytes,
    etag: HeaderValue,
    assets: HashMap<String, (&'static str, Bytes)>,
    csp: String,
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
            csp: portal_csp(None),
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
        Some(portal) => {
            let mut response = portal.respond(uri.path(), &headers);
            if let Ok(value) = HeaderValue::from_str(&portal.csp) {
                response
                    .headers_mut()
                    .insert("content-security-policy", value);
            }
            response
        }
    }
}

async fn security_headers(mut response: Response) -> Response {
    let out = response.headers_mut();
    if !out.contains_key("content-security-policy")
        && let Ok(value) = HeaderValue::from_str(&portal_csp(None))
    {
        out.insert("content-security-policy", value);
    }
    for (name, value) in [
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
