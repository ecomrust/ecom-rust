use super::*;
use ecom_fulfillment::{ReceiveInput, ReturnInput, ReturnItemInput};
use ecom_kernel::Ports;
use ecom_kernel::ports::dto::{LevelUpsert, StockLine};

struct Ready {
    f: Fixture,
    ports: Ports,
    location: Uuid,
}

struct Shipped {
    order: Uuid,
    item: Uuid,
    variant: Uuid,
}

async fn ready() -> Ready {
    let f = fixture().await;
    let mut ports = Ports::unimplemented();
    ports.fulfillment = Arc::new(offline(&f));
    ports.order = Arc::new(ecom_orders::Orders);
    ports.inventory = Arc::new(ecom_inventory::Inventory::new(f.db.clone()));
    ports.pricing = Arc::new(ecom_pricing::Pricing::default());
    let mut tx = f.db.begin(&f.a).await.unwrap();
    let location = ports
        .inventory
        .ensure_default_location(&mut tx, None, "")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Ready { f, ports, location }
}

impl Ready {
    async fn shipped(&self, quantity: i32) -> Shipped {
        let store = self.f.a.store_id();
        let cart = cart(&self.f, &self.f.a, "US", quantity).await.id;
        let (order, line, variant) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mut tx = self.f.db.begin(&self.f.a).await.unwrap();
        self.ports
            .inventory
            .upsert_levels(
                &mut tx,
                &[LevelUpsert {
                    variant_id: variant,
                    location_id: self.location,
                    count_on_hand: quantity + 2,
                }],
            )
            .await
            .unwrap();
        run(
            &tx,
            &format!(
                "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, cart_id, total, created_at, updated_at) \
                 VALUES ($1, $2, $1, $1, BYTES, 'USD', 'R{order}', $3, PRICE, now(), now())"
            ),
            &[order, store, cart],
        )
        .await;
        run(
            &tx,
            &format!(
                "INSERT INTO line_items (id, store_id, order_id, variant_id, product_id, quantity, currency, price, name, match_key, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, $4, {quantity}, 'USD', PRICE, 'Tee', BYTES, now(), now())"
            ),
            &[line, store, order, variant],
        )
        .await;
        run(
            &tx,
            "INSERT INTO payments (id, store_id, order_id, payment_method_id, amount, currency, status, created_at, updated_at) \
             VALUES ($1, $2, $3, $1, PRICE, 'USD', 'completed', now(), now())",
            &[Uuid::now_v7(), store, order],
        )
        .await;
        self.ports
            .inventory
            .allocate(
                &mut tx,
                order,
                &[StockLine {
                    variant_id: variant,
                    quantity,
                    location_id: None,
                }],
            )
            .await
            .unwrap();
        self.ports.fulfillment.finalize(&mut tx, order).await.unwrap();
        self.ports.order.complete(&mut tx, order).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = self.f.db.begin(&self.f.a).await.unwrap();
        let listed = ecom_fulfillment::list_fulfillments(&mut tx, &self.ports, order)
            .await
            .unwrap();
        let fulfillment = listed[0].id;
        let item = listed[0].items[0].id;
        ecom_fulfillment::fulfill(
            &mut tx,
            &self.ports,
            order,
            fulfillment,
            ecom_fulfillment::FulfillInput::default(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        Shipped { order, item, variant }
    }

    async fn on_hand(&self, variant: Uuid) -> i32 {
        let tx = self.f.db.begin(&self.f.a).await.unwrap();
        let levels = self.ports.inventory.levels(&tx, &[variant]).await.unwrap();
        tx.commit().await.unwrap();
        levels[&variant][0].count_on_hand
    }
}

async fn open_return(ready: &Ready, shipped: &Shipped, quantity: i32) -> ecom_fulfillment::ReturnRecord {
    let mut tx = ready.f.db.begin(&ready.f.a).await.unwrap();
    let created = ecom_fulfillment::create(
        &mut tx,
        &ready.ports,
        shipped.order,
        ReturnInput {
            items: vec![ReturnItemInput {
                fulfillment_item_id: shipped.item,
                quantity,
            }],
            ..ReturnInput::default()
        },
        true,
    )
    .await
    .unwrap();
    ecom_fulfillment::approve(&mut tx, &ready.ports, shipped.order, created.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    created
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn return_receive_once() {
    let ready = ready().await;
    let shipped = ready.shipped(2).await;
    let before = ready.on_hand(shipped.variant).await;
    let created = open_return(&ready, &shipped, 2).await;
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let db = ready.f.db.clone();
        let ctx = ready.f.a.clone();
        let ports = ready.ports.clone();
        let order = shipped.order;
        let id = created.id;
        tasks.push(tokio::spawn(async move {
            let mut tx = db.begin(&ctx).await.unwrap();
            let done = ecom_fulfillment::receive(&mut tx, &ports, order, id, ReceiveInput::default()).await;
            match done {
                Ok(record) => {
                    tx.commit().await.unwrap();
                    Ok(record)
                }
                Err(err) => {
                    tx.rollback().await.unwrap();
                    Err(err.code)
                }
            }
        }));
    }
    let mut wins = 0;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            wins += 1;
        }
    }
    assert!(wins >= 1);
    assert_eq!(ready.on_hand(shipped.variant).await, before + 2);
}

#[tokio::test]
async fn return_receive_replay() {
    let ready = ready().await;
    let shipped = ready.shipped(1).await;
    let before = ready.on_hand(shipped.variant).await;
    let created = open_return(&ready, &shipped, 1).await;
    let mut tx = ready.f.db.begin(&ready.f.a).await.unwrap();
    ecom_fulfillment::receive(&mut tx, &ready.ports, shipped.order, created.id, ReceiveInput::default())
        .await
        .unwrap();
    ecom_fulfillment::receive(&mut tx, &ready.ports, shipped.order, created.id, ReceiveInput::default())
        .await
        .unwrap();
    let line = created.lines[0].id;
    ecom_fulfillment::receive(
        &mut tx,
        &ready.ports,
        shipped.order,
        created.id,
        ReceiveInput {
            items: Some(vec![ecom_fulfillment::ReceiveItemInput {
                line_id: line,
                quantity: 1,
                resellable: Some(true),
            }]),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ready.on_hand(shipped.variant).await, before + 1);
}

#[tokio::test]
async fn return_location_must_belong_to_store() {
    let ready = ready().await;
    let shipped = ready.shipped(1).await;
    let mut tx = ready.f.db.begin(&ready.f.a).await.unwrap();
    let err = ecom_fulfillment::create(
        &mut tx,
        &ready.ports,
        shipped.order,
        ReturnInput {
            items: vec![ReturnItemInput {
                fulfillment_item_id: shipped.item,
                quantity: 1,
            }],
            stock_location_id: Some(Uuid::now_v7()),
            ..ReturnInput::default()
        },
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "validation_error");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn return_quantity_and_window() {
    let ready = ready().await;
    let shipped = ready.shipped(1).await;
    let mut tx = ready.f.db.begin(&ready.f.a).await.unwrap();
    let err = ecom_fulfillment::create(
        &mut tx,
        &ready.ports,
        shipped.order,
        ReturnInput {
            items: vec![ReturnItemInput {
                fulfillment_item_id: shipped.item,
                quantity: 2,
            }],
            ..ReturnInput::default()
        },
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "quantity_exceeds_returnable");
    tx.rollback().await.unwrap();

    let mut tx = ready.f.db.begin(&ready.f.a).await.unwrap();
    let past = match tx.dialect() {
        ecom_db::Dialect::Postgres => "now() - interval '40 days'",
        ecom_db::Dialect::Sqlite => "datetime('now', '-40 days')",
    };
    run(
        &tx,
        &format!("UPDATE orders SET completed_at = {past} WHERE id = $1"),
        &[shipped.order],
    )
    .await;
    let err = ecom_fulfillment::create(
        &mut tx,
        &ready.ports,
        shipped.order,
        ReturnInput {
            items: vec![ReturnItemInput {
                fulfillment_item_id: shipped.item,
                quantity: 1,
            }],
            ..ReturnInput::default()
        },
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "outside_return_window");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn other_store_cannot_read_return() {
    let ready = ready().await;
    let shipped = ready.shipped(1).await;
    let created = open_return(&ready, &shipped, 1).await;
    let tx = ready.f.db.begin(&ready.f.b).await.unwrap();
    let err = ecom_fulfillment::load(&tx, shipped.order, created.id).await.unwrap_err();
    assert_eq!(err.code, "not_found");
    tx.rollback().await.unwrap();
}
