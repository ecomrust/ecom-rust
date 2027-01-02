use std::sync::Arc;

use ecom_kernel::permissions::catalog_contains;
use ecom_kernel::{Db, EmptyPluginHost, Kernel, Plugins, TenantContext};
use ecom_test_support::TestDb;
use uuid::Uuid;

#[tokio::test]
async fn kernel_holds_unimplemented_ports_and_marketplace_ports_stay_none() {
    let test_db = TestDb::new().await;
    let kernel = Kernel::new(
        Db::new(test_db.db().clone()),
        Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
    );

    assert!(kernel.ports.company.is_none());
    assert!(kernel.ports.seller.is_none());

    let ctx = TenantContext::new(Uuid::now_v7(), "system:test");
    let tx = kernel.db.begin(&ctx).await.expect("tenant tx");
    let err = kernel
        .ports
        .store
        .channels(&tx)
        .await
        .expect_err("store port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    let err = kernel
        .ports
        .inventory
        .stock(&tx, &[Uuid::now_v7()])
        .await
        .expect_err("inventory port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    let err = kernel
        .ports
        .catalog_domain
        .options_text(&tx, Uuid::now_v7())
        .await
        .expect_err("catalog port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    let mut tx = tx;
    let err = kernel
        .ports
        .payment
        .void_pending(&mut tx, Uuid::now_v7())
        .await
        .expect_err("payment port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    tx.commit().await.expect("commit");
    let err = kernel
        .ports
        .payment
        .process(&ctx, Uuid::now_v7())
        .await
        .expect_err("payment port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    let err = kernel
        .ports
        .file
        .open_public("store/2026-01/file")
        .await
        .expect_err("file port starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");

    let mut tx = kernel.db.begin(&ctx).await.expect("tenant tx");
    let err = kernel
        .ports
        .pricing
        .move_adjustments(
            &mut tx,
            Uuid::now_v7(),
            Uuid::now_v7(),
            &ecom_kernel::ports::dto::SplitLines::default(),
            "1",
        )
        .await
        .expect_err("adjustment move starts unimplemented");
    assert_eq!(err.code, "port_unimplemented");
    tx.commit().await.expect("commit");
}

#[test]
fn catalog_accepts_product_and_order_keys_and_rejects_unknown() {
    assert!(catalog_contains("write_products"));
    assert!(catalog_contains("write_orders"));
    assert!(catalog_contains("read_acme.points"));
    assert!(catalog_contains("write_acme.points"));
    assert!(!catalog_contains("write_unknown_slice_key"));
}
