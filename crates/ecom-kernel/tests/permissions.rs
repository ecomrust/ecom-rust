use ecom_kernel::permissions::{
    FOUNDATION_ADMIN_KEYS, PermissionKey, PermissionSet, SELLER_KEYS, admin_role_permissions,
    catalog_contains,
};

#[test]
fn require_fails_when_key_absent() {
    let set = PermissionSet::from_keys(["read_settings"]);
    let err = set
        .require(&PermissionKey::from_static("write_staff"))
        .expect_err("missing key");
    assert_eq!(err.code, "access_denied");
    assert_eq!(err.required_permission, "write_staff");
}

#[test]
fn admin_role_includes_foundation_keys() {
    let admin = admin_role_permissions();
    for key in FOUNDATION_ADMIN_KEYS {
        admin
            .require(&PermissionKey::from_static(key))
            .unwrap_or_else(|_| panic!("admin missing {key}"));
    }
    admin
        .require(&PermissionKey::from_static("read_payments"))
        .expect("admin reads payments");
    admin
        .require(&PermissionKey::from_static("read_settings"))
        .expect("write implies read");
}

#[test]
fn commerce_owner_keys() {
    let admin = admin_role_permissions();
    for key in [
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
        "write_payments",
        "read_plugins",
        "write_plugins",
    ] {
        admin
            .require(&PermissionKey::from_static(key))
            .unwrap_or_else(|_| panic!("owner missing {key}"));
    }
    assert!(
        !FOUNDATION_ADMIN_KEYS.contains(&"email_templates")
            && !FOUNDATION_ADMIN_KEYS.contains(&"read_email_templates")
            && !FOUNDATION_ADMIN_KEYS.contains(&"write_email_templates"),
        "email template keys stay later"
    );
}

#[test]
fn foundation_admin_keys_include_plugins() {
    assert!(FOUNDATION_ADMIN_KEYS.contains(&"read_plugins"));
    assert!(FOUNDATION_ADMIN_KEYS.contains(&"write_plugins"));
}

#[test]
fn catalog_contains_plugin_keys() {
    assert!(catalog_contains("read_plugins"));
    assert!(catalog_contains("write_plugins"));
}

#[test]
fn catalog_accepts_marketplace_and_seller_keys() {
    let admin = admin_role_permissions();
    for key in [
        "read_sellers",
        "write_sellers",
        "read_commissions",
        "write_commissions",
        "read_payouts",
        "write_payouts",
    ] {
        assert!(catalog_contains(key), "{key}");
        admin
            .require(&PermissionKey::from_static(key))
            .unwrap_or_else(|_| panic!("admin missing {key}"));
    }
    for key in SELLER_KEYS {
        assert!(catalog_contains(key), "{key}");
        assert!(
            admin.require(&PermissionKey::from_static(key)).is_err(),
            "store admin must not receive {key}"
        );
    }
}
