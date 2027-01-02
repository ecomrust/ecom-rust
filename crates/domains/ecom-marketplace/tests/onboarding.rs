use std::sync::Arc;

use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, EmptyPluginHost, Plugins, Ports, TenantContext};
use ecom_marketplace::{
    SellerInput, approve, create, ensure_defaults, evaluate, invite, start_onboarding,
    submit_for_review, waive_submission,
};
use ecom_test_support::TestDb;

fn ports(db: &Db) -> Ports {
    let plugins = Arc::new(Plugins::new(Arc::new(EmptyPluginHost)));
    let mut ports = Ports::unimplemented();
    ports.store = Arc::new(ecom_stores::Stores);
    ports.catalog_domain = Arc::new(ecom_catalog::Catalog);
    ports.inventory = Arc::new(ecom_inventory::Inventory::new(db.clone()));
    ports.fulfillment = Arc::new(ecom_fulfillment::Fulfillment::new(
        db.clone(),
        plugins.clone(),
    ));
    ports.customer = Arc::new(ecom_customers::Customers {
        stores: ports.store.clone(),
    });
    ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(
        db.clone(),
        std::env::temp_dir(),
    ));
    ports
}

#[tokio::test]
async fn seeder_and_lifecycle_reach_approval_after_waivers() {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Ada".into(),
            last_name: "Lovelace".into(),
            store_name: "Market".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let ports = ports(&db);
    let ctx = TenantContext::new(setup.store_id, "test");
    let mut tx = db.begin(&ctx).await.unwrap();
    ensure_defaults(&mut tx).await.unwrap();
    ensure_defaults(&mut tx).await.unwrap();
    let seller = create(
        &mut tx,
        &ports,
        SellerInput {
            name: Some("Ada".into()),
            ..SellerInput::default()
        },
    )
    .await
    .expect("create");
    invite(&mut tx, seller.id, "seller@example.com", None)
        .await
        .expect("invite");
    start_onboarding(&mut tx, seller.id).await.expect("start");
    let checklist = evaluate(&tx, &ports, seller.id).await.expect("checklist");
    assert!(checklist.total >= 7, "{checklist:?}");
    for line in &checklist.requirements {
        if line.blocking {
            waive_submission(&mut tx, seller.id, line.id, None)
                .await
                .expect("waive");
        }
    }
    let submitted = submit_for_review(&mut tx, &ports, seller.id)
        .await
        .expect("submit");
    assert_eq!(submitted.status, "ready_for_review");
    let approved = approve(&mut tx, &ports, seller.id, false)
        .await
        .expect("approve");
    assert_eq!(approved.status, "approved");
    tx.commit().await.unwrap();
}
