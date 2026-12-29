use ecom_kernel::permissions::{admin_role_permissions, PermissionKey, PermissionSet, FOUNDATION_ADMIN_KEYS};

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
