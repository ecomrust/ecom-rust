use std::borrow::Cow;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PermissionKey(Cow<'static, str>);

impl PermissionKey {
    pub const fn from_static(key: &'static str) -> Self {
        Self(Cow::Borrowed(key))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_owned(key: String) -> Self {
        Self(Cow::Owned(key))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSet {
    keys: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Forbidden {
    pub code: &'static str,
    pub required_permission: String,
}

impl std::fmt::Display for Forbidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "missing permission {}", self.required_permission)
    }
}

impl std::error::Error for Forbidden {}

impl PermissionSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_keys<I, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = Self::new();
        for key in keys {
            set.insert(key.as_ref());
        }
        set
    }

    pub fn insert(&mut self, key: &str) {
        self.keys.insert(key.to_string());
        if let Some(scope) = key.strip_prefix("write_") {
            self.keys.insert(format!("read_{scope}"));
        }
    }

    /// Keys in ascending order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(String::as_str)
    }

    pub fn contains(&self, key: &PermissionKey) -> bool {
        self.keys.contains(key.as_str())
    }

    pub fn require(&self, key: &PermissionKey) -> Result<(), Forbidden> {
        if self.contains(key) {
            Ok(())
        } else {
            Err(Forbidden {
                code: "access_denied",
                required_permission: key.as_str().to_string(),
            })
        }
    }
}

/// Seller-audience keys. Store admin roles do not receive these.
pub const SELLER_KEYS: &[&str] = &[
    "read_seller_profile",
    "write_seller_profile",
    "read_seller_earnings",
];

/// Store-audience keys needed by foundation skeleton routes. Company keys stay later.
pub const FOUNDATION_ADMIN_KEYS: &[&str] = &[
    "read_dashboard",
    "read_settings",
    "write_settings",
    "read_staff",
    "write_staff",
    "read_api_keys",
    "write_api_keys",
    "read_products",
    "write_products",
    "read_categories",
    "write_categories",
    "read_media",
    "write_media",
    "read_orders",
    "write_orders",
    "read_payments",
    "write_payments",
    "read_stock",
    "write_stock",
    "read_promotions",
    "write_promotions",
    "read_customers",
    "write_customers",
    "read_gift_cards",
    "write_gift_cards",
    "read_store_credits",
    "write_store_credits",
    "read_delivery_methods",
    "write_delivery_methods",
    "read_fulfillments",
    "write_fulfillments",
    "read_refunds",
    "write_refunds",
    "read_webhooks",
    "write_webhooks",
    "read_plugins",
    "write_plugins",
    "read_sellers",
    "write_sellers",
    "read_commissions",
    "write_commissions",
    "read_payouts",
    "write_payouts",
];

pub fn admin_role_permissions() -> PermissionSet {
    PermissionSet::from_keys(FOUNDATION_ADMIN_KEYS.iter().copied())
}

/// Plugin permission keys are `read_` or `write_` plus a scope that contains a dot.
pub fn plugin_permission_key(key: &str) -> bool {
    let Some(scope) = key
        .strip_prefix("read_")
        .or_else(|| key.strip_prefix("write_"))
    else {
        return false;
    };
    !scope.is_empty()
        && scope.contains('.')
        && scope.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

fn listed(keys: &[&str], key: &str) -> bool {
    keys.contains(&key)
        || key
            .strip_prefix("read_")
            .is_some_and(|scope| keys.contains(&format!("write_{scope}").as_str()))
}

pub fn catalog_contains(key: &str) -> bool {
    listed(FOUNDATION_ADMIN_KEYS, key) || listed(SELLER_KEYS, key) || plugin_permission_key(key)
}
