use std::collections::HashSet;

pub const BASE_PATH: &str = "/admin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
    Setup,
    Login,
    StorePicker,
    Products,
    NewProduct,
    Product,
    Categories,
    Options,
    Orders,
    Order,
}

impl Route {
    pub fn permission(self) -> Option<&'static str> {
        match self {
            Self::Setup | Self::Login | Self::StorePicker => None,
            Self::Products | Self::Product | Self::Options => Some("read_products"),
            Self::NewProduct => Some("write_products"),
            Self::Categories => Some("read_categories"),
            Self::Orders | Self::Order => Some("read_orders"),
        }
    }

    pub fn is_public(self) -> bool {
        matches!(self, Self::Setup | Self::Login)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matched {
    Page {
        route: Route,
        store: Option<String>,
        id: Option<String>,
    },
    /// `/admin/<store>` has no page of its own.
    StoreHome(String),
    NotFound,
}

pub fn match_path(path: &str) -> Matched {
    let Some(rest) = path.strip_prefix(BASE_PATH) else {
        return Matched::NotFound;
    };
    if !rest.is_empty() && !rest.starts_with('/') {
        return Matched::NotFound;
    }
    let parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
    let top = |route| Matched::Page {
        route,
        store: None,
        id: None,
    };
    match parts.as_slice() {
        [] => return top(Route::StorePicker),
        ["setup"] => return top(Route::Setup),
        ["login"] => return top(Route::Login),
        [store] => return Matched::StoreHome((*store).into()),
        _ => {}
    }
    let (route, id) = match &parts[1..] {
        ["products"] => (Route::Products, None),
        ["products", "new"] => (Route::NewProduct, None),
        ["products", "categories"] => (Route::Categories, None),
        ["products", "options"] => (Route::Options, None),
        ["products", id] => (Route::Product, Some(*id)),
        ["orders"] => (Route::Orders, None),
        ["orders", id] => (Route::Order, Some(*id)),
        _ => return Matched::NotFound,
    };
    Matched::Page {
        route,
        store: Some(parts[0].into()),
        id: id.map(Into::into),
    }
}

/// Where to send the user instead of `path`, or `None` to render it.
/// `search` is the raw query string without `?`.
pub fn guard(path: &str, search: &str, signed_in: bool, setup_required: bool) -> Option<String> {
    let home = format!("{BASE_PATH}/");
    match match_path(path) {
        Matched::Page {
            route: Route::Setup,
            ..
        } => (!setup_required).then_some(home),
        Matched::Page {
            route: Route::Login,
            ..
        } => signed_in.then(|| {
            query_param(search, "next")
                .and_then(|next| safe_next(&next))
                .unwrap_or(home)
        }),
        _ if signed_in => None,
        Matched::Page {
            route: Route::StorePicker,
            ..
        } => Some(format!("{BASE_PATH}/login")),
        _ => {
            let target = if search.is_empty() {
                path.to_owned()
            } else {
                format!("{path}?{search}")
            };
            Some(format!("{BASE_PATH}/login?next={}", encode(&target)))
        }
    }
}

/// Decodes a query value once, as `URLSearchParams` does.
fn query_param(search: &str, name: &str) -> Option<String> {
    search.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (decode(key) == name).then(|| decode(value))
    })
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if hex(i + 1).is_some() && hex(i + 2).is_some() => {
                out.push((hex(i + 1).unwrap() * 16 + hex(i + 2).unwrap()) as u8);
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Accepts only a same-origin path inside `/admin`.
pub fn safe_next(next: &str) -> Option<String> {
    let inside = next == BASE_PATH
        || next
            .strip_prefix(BASE_PATH)
            .is_some_and(|rest| rest.starts_with(['/', '?', '#']));
    if !inside || next.chars().any(|ch| ch.is_control() || ch == '\\') {
        return None;
    }
    let path = next
        .split(['?', '#'])
        .next()
        .unwrap_or(next)
        .to_ascii_lowercase();
    let path = path.replace("%2e", ".");
    let escapes = path.split('/').any(|part| part == "." || part == "..")
        || ["%2f", "%5c"].iter().any(|bad| path.contains(bad));
    let loops = matches!(
        match_path(&path),
        Matched::Page {
            route: Route::Login | Route::Setup,
            ..
        }
    );
    (!escapes && !loops).then(|| next.to_owned())
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

pub fn store_href(store: &str, path: &str) -> String {
    if path.is_empty() {
        format!("{BASE_PATH}/{store}")
    } else {
        format!("{BASE_PATH}/{store}/{path}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Permissions(HashSet<String>);

impl Permissions {
    pub fn new(keys: impl IntoIterator<Item = String>) -> Self {
        Self(keys.into_iter().collect())
    }

    /// Holding `write_x` also grants `read_x`.
    pub fn can(&self, key: &str) -> bool {
        self.0.contains(key)
            || key
                .strip_prefix("read_")
                .is_some_and(|rest| self.0.contains(&format!("write_{rest}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavEntry {
    pub key: &'static str,
    pub path: &'static str,
    pub children: Vec<NavEntry>,
}

pub fn navigation(permissions: &Permissions) -> Vec<NavEntry> {
    let entry = |key, path, permission| {
        permissions.can(permission).then(|| NavEntry {
            key,
            path,
            children: Vec::new(),
        })
    };
    let children: Vec<_> = [
        entry("categories", "products/categories", "read_categories"),
        entry("options", "products/options", "read_products"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let products = entry("products", "products", "read_products")
        .or_else(|| {
            children.first().map(|child| NavEntry {
                key: "products",
                path: child.path,
                children: Vec::new(),
            })
        })
        .map(|parent| NavEntry { children, ..parent });
    [products, entry("orders", "orders", "read_orders")]
        .into_iter()
        .flatten()
        .collect()
}
