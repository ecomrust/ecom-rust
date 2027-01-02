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
    Catalogs,
    Catalog,
    PriceLists,
    PriceList,
    Categories,
    Options,
    Orders,
    Order,
    Inventory,
    Transfers,
    Transfer,
    Customers,
    Customer,
    CustomerGroups,
    CustomerGroup,
    Companies,
    Company,
    GiftCards,
    StoreCredits,
    Promotions,
    Promotion,
    Settings,
    StoreSettings,
    PaymentMethods,
    Taxes,
    Delivery,
    DeliveryMethod,
    StockLocations,
    Webhooks,
    Webhook,
    Imports,
    Plugins,
    Plugin,
    PluginPage,
}

/// The pages listed on the settings index.
const SETTINGS_PAGES: [Route; 8] = [
    Route::StoreSettings,
    Route::PaymentMethods,
    Route::Taxes,
    Route::Delivery,
    Route::StockLocations,
    Route::Webhooks,
    Route::Imports,
    Route::Plugins,
];

impl Route {
    /// The key reported when access is denied. Use [`Route::allowed`] to decide access,
    /// since some routes accept any of several keys.
    pub fn permission(self) -> Option<&'static str> {
        self.keys().first().copied()
    }

    pub fn allowed(self, permissions: &Permissions) -> bool {
        self.allowed_page(None, permissions)
    }

    /// Plugin pages use the plugin's own permission. The path carries the plugin id,
    /// so the shared route can refuse a caller who only holds `read_plugins`.
    pub fn allowed_page(self, plugin: Option<&str>, permissions: &Permissions) -> bool {
        if self == Self::PluginPage {
            return plugin.is_some_and(|plugin| permissions.can(&format!("read_{plugin}")));
        }
        let keys = self.keys();
        keys.is_empty() || keys.iter().any(|key| permissions.can(key))
    }

    pub fn page_permission(self, plugin: Option<&str>) -> Option<String> {
        if self == Self::PluginPage {
            return plugin.map(|plugin| format!("read_{plugin}"));
        }
        self.permission().map(str::to_string)
    }

    fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Setup | Self::Login | Self::StorePicker => &[],
            Self::Products
            | Self::Product
            | Self::Options
            | Self::Catalogs
            | Self::Catalog
            | Self::PriceLists
            | Self::PriceList => &["read_products"],
            Self::NewProduct => &["write_products"],
            Self::Categories => &["read_categories"],
            Self::Orders | Self::Order => &["read_orders"],
            Self::Inventory | Self::Transfers | Self::Transfer | Self::StockLocations => {
                &["read_stock"]
            }
            Self::Customers
            | Self::Customer
            | Self::CustomerGroups
            | Self::CustomerGroup
            | Self::Companies
            | Self::Company => &["read_customers"],
            Self::GiftCards => &["read_gift_cards"],
            Self::StoreCredits => &["read_store_credits"],
            Self::Promotions | Self::Promotion => &["read_promotions"],
            Self::Settings => &[
                "read_settings",
                "read_delivery_methods",
                "read_stock",
                "read_webhooks",
                "write_products",
                "write_customers",
                "read_plugins",
            ],
            Self::StoreSettings | Self::PaymentMethods | Self::Taxes => &["read_settings"],
            Self::Delivery => &["read_settings", "read_delivery_methods"],
            Self::DeliveryMethod => &["read_delivery_methods"],
            Self::Webhooks | Self::Webhook => &["read_webhooks"],
            Self::Imports => &["write_products", "write_customers"],
            Self::Plugins | Self::Plugin => &["read_plugins"],
            Self::PluginPage => &["read_plugins"],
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
        ["products", "catalogs"] => (Route::Catalogs, None),
        ["products", "catalogs", id] => (Route::Catalog, Some(*id)),
        ["products", "price-lists"] | ["products", "price_lists"] => (Route::PriceLists, None),
        ["products", "price-lists", id] | ["products", "price_lists", id] => {
            (Route::PriceList, Some(*id))
        }
        ["products", id] => (Route::Product, Some(*id)),
        ["orders"] => (Route::Orders, None),
        ["orders", id] => (Route::Order, Some(*id)),
        ["inventory"] => (Route::Inventory, None),
        ["transfers"] => (Route::Transfers, None),
        ["transfers", id] => (Route::Transfer, Some(*id)),
        ["customers"] => (Route::Customers, None),
        ["customers", "groups"] | ["customer_groups"] => (Route::CustomerGroups, None),
        ["customers", "groups", id] | ["customer_groups", id] => (Route::CustomerGroup, Some(*id)),
        ["customers", id] => (Route::Customer, Some(*id)),
        ["companies"] => (Route::Companies, None),
        ["companies", id] => (Route::Company, Some(*id)),
        ["loyalty", "gift-cards"] => (Route::GiftCards, None),
        ["loyalty", "store-credits"] => (Route::StoreCredits, None),
        ["promotions"] => (Route::Promotions, None),
        ["promotions", id] => (Route::Promotion, Some(*id)),
        ["settings"] => (Route::Settings, None),
        ["settings", "store"] => (Route::StoreSettings, None),
        ["settings", "payments"] => (Route::PaymentMethods, None),
        ["settings", "taxes"] => (Route::Taxes, None),
        ["settings", "delivery"] => (Route::Delivery, None),
        ["settings", "delivery", "methods", id] => (Route::DeliveryMethod, Some(*id)),
        ["settings", "stock-locations"] => (Route::StockLocations, None),
        ["settings", "webhooks"] => (Route::Webhooks, None),
        ["settings", "webhooks", id] => (Route::Webhook, Some(*id)),
        ["settings", "imports"] => (Route::Imports, None),
        ["settings", "plugins"] => (Route::Plugins, None),
        ["settings", "plugins", plugin] => (Route::Plugin, Some(*plugin)),
        ["x", plugin, ..] if !plugin.is_empty() => (Route::PluginPage, Some(*plugin)),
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

/// A runtime plugin sidebar row placed under a core nav key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginNavChild {
    pub parent: String,
    pub label: String,
    pub path: String,
}

/// Sidebar row after plugin entries are attached. Core rows leave `label` empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarEntry {
    pub key: String,
    pub label: Option<String>,
    pub path: String,
    pub children: Vec<SidebarEntry>,
}

fn sidebar_from_core(entry: &NavEntry) -> SidebarEntry {
    SidebarEntry {
        key: entry.key.to_string(),
        label: None,
        path: entry.path.to_string(),
        children: entry.children.iter().map(sidebar_from_core).collect(),
    }
}

fn find_nav_key<'a>(entries: &'a mut [SidebarEntry], key: &str) -> Option<&'a mut SidebarEntry> {
    for entry in entries {
        if entry.key == key {
            return Some(entry);
        }
        if let Some(found) = find_nav_key(&mut entry.children, key) {
            return Some(found);
        }
    }
    None
}

/// Keep the core sidebar and place each plugin entry under its named core nav key.
pub fn with_plugin_nav(core: &[NavEntry], plugins: &[PluginNavChild]) -> Vec<SidebarEntry> {
    let mut nav: Vec<SidebarEntry> = core.iter().map(sidebar_from_core).collect();
    for plugin in plugins {
        let Some(parent) = find_nav_key(&mut nav, &plugin.parent) else {
            continue;
        };
        parent.children.push(SidebarEntry {
            key: plugin.path.clone(),
            label: Some(plugin.label.clone()),
            path: plugin.path.clone(),
            children: Vec::new(),
        });
    }
    nav
}

/// Every sidebar entry these permissions open.
pub fn navigation(permissions: &Permissions) -> Vec<NavEntry> {
    registered_navigation(permissions, |_| true)
}

/// The sidebar entries that are permitted and have a registered page.
pub(crate) fn registered_navigation(
    permissions: &Permissions,
    registered: impl Fn(Route) -> bool,
) -> Vec<NavEntry> {
    let visible = |route: Route| registered(route) && route.allowed(permissions);
    let entry = |key, path, route| {
        visible(route).then(|| NavEntry {
            key,
            path,
            children: Vec::new(),
        })
    };
    let group =
        |key, parent: Option<NavEntry>, children: &[(&'static str, &'static str, Route)]| {
            let children: Vec<_> = children
                .iter()
                .filter_map(|&(key, path, route)| entry(key, path, route))
                .collect();
            parent
                .or_else(|| {
                    children.first().map(|child| NavEntry {
                        key,
                        path: child.path,
                        children: Vec::new(),
                    })
                })
                .map(|parent| NavEntry { children, ..parent })
        };
    let settings = SETTINGS_PAGES
        .into_iter()
        .any(visible)
        .then(|| entry("settings", "settings", Route::Settings))
        .flatten();
    [
        group(
            "products",
            entry("products", "products", Route::Products),
            &[
                ("catalogs", "products/catalogs", Route::Catalogs),
                ("price_lists", "products/price-lists", Route::PriceLists),
                ("categories", "products/categories", Route::Categories),
                ("options", "products/options", Route::Options),
            ],
        ),
        entry("orders", "orders", Route::Orders),
        group(
            "inventory",
            entry("inventory", "inventory", Route::Inventory),
            &[("transfers", "transfers", Route::Transfers)],
        ),
        group(
            "customers",
            entry("customers", "customers", Route::Customers),
            &[("customer_groups", "customers/groups", Route::CustomerGroups)],
        ),
        entry("companies", "companies", Route::Companies),
        group(
            "loyalty",
            None,
            &[
                ("gift_cards", "loyalty/gift-cards", Route::GiftCards),
                (
                    "store_credits",
                    "loyalty/store-credits",
                    Route::StoreCredits,
                ),
            ],
        ),
        entry("promotions", "promotions", Route::Promotions),
        settings,
    ]
    .into_iter()
    .flatten()
    .collect()
}
