use ecom_identity::sellers::{
    accept_seller_invitation, invite_seller_member, login_seller, seed_seller_roles,
};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token, login};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

async fn seeded() -> (TestDb, Db, AuthKeys, Uuid, Uuid) {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "staff@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Staff".into(),
            last_name: "User".into(),
            store_name: "Seller Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    (test_db, db, keys, setup.store_id, setup.user_id)
}

async fn insert_seller(db: &Db, store_id: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let ctx = TenantContext::new(store_id, "test");
    let tx = db.begin(&ctx).await.expect("tx");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Ada', 'ada', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO sellers (id, store_id, name, slug, created_at, updated_at) \
             VALUES (?, ?, 'Ada', 'ada', datetime('now'), datetime('now'))"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![id.to_string().into(), store_id.to_string().into()],
        ecom_db::Dialect::Sqlite => vec![
            id.as_bytes().to_vec().into(),
            store_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            values,
        ))
        .await
        .expect("seller");
    tx.commit().await.expect("commit");
    id
}

#[tokio::test]
async fn seller_login_uses_seller_audience_and_staff_login_stays_admin() {
    let (_test_db, db, keys, store_id, staff_id) = seeded().await;
    let seller_id = insert_seller(&db, store_id).await;
    let ctx = TenantContext::new(store_id, "test");
    let mut tx = db.begin(&ctx).await.expect("tx");
    seed_seller_roles(&mut tx, seller_id).await.expect("seed");
    let owner = ecom_identity::sellers::seller_owner_role(&mut tx, seller_id)
        .await
        .expect("owner");
    let invite = invite_seller_member(&mut tx, seller_id, "seller@example.com", owner)
        .await
        .expect("invite");
    tx.commit().await.expect("commit");

    let staff = login(&db, &keys, "staff@example.com", "correct-horse")
        .await
        .expect("staff");
    assert!(keys.verify_access(&staff.access_token, "admin_api").is_ok());
    assert!(
        keys.verify_access(&staff.access_token, "seller_api")
            .is_err()
    );

    let accepted = accept_seller_invitation(
        &db,
        &keys,
        &invite.token,
        "correct-horse-seller",
        Some("Ada"),
        Some("Seller"),
        None,
    )
    .await
    .expect("accept");
    let claims = keys
        .verify_access(&accepted.access_token, "seller_api")
        .expect("seller audience");
    assert_eq!(claims.aud, "seller_api");
    assert!(
        keys.verify_access(&accepted.access_token, "admin_api")
            .is_err()
    );

    let (again, memberships) =
        login_seller(&db, &keys, "seller@example.com", "correct-horse-seller")
            .await
            .expect("seller login");
    assert_eq!(memberships[0].seller_id, seller_id);
    assert!(
        keys.verify_access(&again.access_token, "seller_api")
            .is_ok()
    );

    let staff_as_seller = login_seller(&db, &keys, "staff@example.com", "correct-horse")
        .await
        .expect_err("staff without a seller role");
    assert_eq!(staff_as_seller.code, "invalid_credentials");
    let _ = staff_id;
}
