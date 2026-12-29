use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether an address is publicly routable.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let s = ip.segments();
    // Only global unicast, minus protocol assignments, documentation, and 6to4.
    (s[0] & 0xe000) == 0x2000
        && !(s[0] == 0x2001 && s[1] < 0x0200)
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && s[0] != 0x2002
        && !(s[0] == 0x3fff && s[1] < 0x1000)
}

/// Outbound webhook settings shared by the API and the job workers.
#[derive(Clone, Debug)]
pub struct WebhookPolicy {
    pub enabled: bool,
    /// Hosts that may be internal and use plain HTTP. Empty in production.
    pub allowed_internal_hosts: Vec<String>,
    pub timeout: std::time::Duration,
}

impl Default for WebhookPolicy {
    fn default() -> Self {
        Self { enabled: true, allowed_internal_hosts: Vec::new(), timeout: std::time::Duration::from_secs(30) }
    }
}

/// The webhook policy and secret keys of one running server.
#[derive(Default)]
pub struct WebhookRuntime {
    policy: std::sync::RwLock<WebhookPolicy>,
    secrets: std::sync::RwLock<Option<crate::SecretBox>>,
}

impl WebhookRuntime {
    pub fn policy(&self) -> WebhookPolicy {
        self.policy.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_policy(&self, policy: WebhookPolicy) {
        *self.policy.write().unwrap_or_else(|e| e.into_inner()) = policy;
    }

    pub fn secrets(&self) -> Option<crate::SecretBox> {
        self.secrets.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn use_secrets(&self, secrets: &crate::SecretBox) {
        *self.secrets.write().unwrap_or_else(|e| e.into_inner()) = Some(secrets.clone());
    }
}
