use std::sync::Arc;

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
    tx.commit().await.expect("commit");
}
