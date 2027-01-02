use super::*;
use ecom_kernel::Ports;
use ecom_kernel::ports::dto::{LevelUpsert, StockLine};

struct Orders {
    f: Fixture,
    ports: Ports,
    location: Uuid,
}

struct Placed {
    cart: Uuid,
    order: Uuid,
    line: Uuid,
    variant: Uuid,
}

async fn orders() -> Orders {
    let f = fixture().await;
    let mut ports = Ports::unimplemented();
    ports.fulfillment = Arc::new(offline(&f));
    ports.order = Arc::new(ecom_orders::Orders);
    ports.inventory = Arc::new(ecom_inventory::Inventory::new(f.db.clone()));
    let mut tx = f.db.begin(&f.a).await.unwrap();
    let location = ports
        .inventory
        .ensure_default_location(&mut tx, None, "")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Orders { f, ports, location }
}

impl Orders {
    async fn tx(&self) -> Tx {
        self.f.db.begin(&self.f.a).await.unwrap()
    }

    async fn sql(&self, sql: &str, ids: &[Uuid]) {
        let tx = self.tx().await;
        run(&tx, sql, ids).await;
        tx.commit().await.unwrap();
    }

    /// A paid draft order for `quantity` units of a variant holding `stock`.
    async fn draft(&self, quantity: i32, stock: i32) -> Placed {
        let store = self.f.a.store_id();
        let cart = cart(&self.f, &self.f.a, "US", quantity).await.id;
        let (order, line, variant) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mut tx = self.tx().await;
        self.ports
            .inventory
            .upsert_levels(
                &mut tx,
                &[LevelUpsert {
                    variant_id: variant,
                    location_id: self.location,
                    count_on_hand: stock,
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
        for (table, id) in [("carts", cart), ("orders", order)] {
            let hash = match tx.dialect() {
                ecom_db::Dialect::Postgres => format!("decode('{}', 'hex')", id.simple()),
                ecom_db::Dialect::Sqlite => format!("X'{}'", id.simple()),
            };
            run(
                &tx,
                &format!("UPDATE {table} SET token_hash = {hash} WHERE id = $1"),
                &[id],
            )
            .await;
        }
        tx.commit().await.unwrap();
        Placed {
            cart,
            order,
            line,
            variant,
        }
    }

    async fn place(&self, p: &Placed, quantity: i32) {
        let mut tx = self.tx().await;
        let lines = [StockLine {
            variant_id: p.variant,
            quantity,
            location_id: None,
        }];
        self.ports
            .inventory
            .allocate(&mut tx, p.order, &lines)
            .await
            .unwrap();
        self.ports
            .fulfillment
            .finalize(&mut tx, p.order)
            .await
            .unwrap();
        self.ports.order.complete(&mut tx, p.order).await.unwrap();
        self.ports
            .order
            .refresh_status(&mut tx, &self.ports, p.order)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn list(&self, order: Uuid) -> Vec<ecom_fulfillment::OrderFulfillment> {
        let mut tx = self.tx().await;
        let found = ecom_fulfillment::list_fulfillments(&mut tx, &self.ports, order)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        found
    }

    async fn status(&self, order: Uuid) -> Option<String> {
        let tx = self.tx().await;
        let body = ecom_orders::load_order(&tx, order).await.unwrap();
        tx.commit().await.unwrap();
        body.fulfillment_status
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fulfillment_created_once() {
    let o = orders().await;
    let flat = method(&o.f, "Flat", None, "flat_rate", "5.00").await;
    let p = o.draft(3, 5).await;
    let view = PurchaseView {
        id: p.cart,
        currency: "USD".into(),
        email: None,
        company_id: None,
        lines: Vec::new(),
    };
    let plan = o.ports.fulfillment.quote(&o.f.a, &view).await.unwrap();
    let mut tx = o.tx().await;
    o.ports
        .fulfillment
        .plan(&mut tx, p.cart, &plan, Some(flat))
        .await
        .unwrap();
    let quoted = o.ports.fulfillment.fulfillments(&tx, p.cart).await.unwrap()[0].id;

    o.ports
        .fulfillment
        .transfer_owner(&mut tx, p.cart, p.order)
        .await
        .unwrap();
    o.ports
        .fulfillment
        .transfer_owner(&mut tx, p.cart, p.order)
        .await
        .unwrap();
    let moved = ecom_fulfillment::order_fulfillments(&tx, p.order)
        .await
        .unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].id, quoted);
    assert_eq!(moved[0].number, format!("R{}-F1", p.order));
    assert_eq!(moved[0].delivery_method_name.as_deref(), Some("Flat"));
    assert_eq!(moved[0].items[0].line_item_id, p.line);

    o.ports
        .fulfillment
        .return_to_cart(&mut tx, p.order, p.cart)
        .await
        .unwrap();
    assert!(
        ecom_fulfillment::order_fulfillments(&tx, p.order)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        o.ports.fulfillment.fulfillments(&tx, p.cart).await.unwrap()[0].id,
        quoted
    );
    tx.commit().await.unwrap();

    o.place(&p, 3).await;
    let mut tx = o.tx().await;
    o.ports
        .fulfillment
        .finalize(&mut tx, p.order)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let placed = o.list(p.order).await;
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].id, quoted);
    assert_eq!(placed[0].stock_location_id, o.location);
    assert_eq!(o.status(p.order).await.as_deref(), Some("unfulfilled"));

    let mut other = o.f.db.begin(&o.f.b).await.unwrap();
    assert!(
        ecom_fulfillment::order_fulfillments(&other, p.order)
            .await
            .unwrap()
            .is_empty()
    );
    let err = ecom_fulfillment::list_fulfillments(&mut other, &o.ports, p.order)
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_found");
    other.rollback().await.unwrap();

    // An order placed before fulfillments existed gains one at its allocating location.
    let old = o.draft(2, 2).await;
    o.place(&old, 2).await;
    o.sql(
        "DELETE FROM fulfillment_items WHERE order_id = $1",
        &[old.order],
    )
    .await;
    o.sql("DELETE FROM fulfillments WHERE order_id = $1", &[old.order])
        .await;
    o.sql(
        "UPDATE orders SET fulfillment_status = NULL WHERE id = $1",
        &[old.order],
    )
    .await;
    o.sql(
        "UPDATE stock_locations SET is_default = FALSE WHERE id = $1",
        &[o.location],
    )
    .await;
    o.sql(
        "INSERT INTO stock_locations (id, store_id, name, kind, is_default, active, created_at, updated_at) \
         VALUES ($1, $2, 'Newer', 'warehouse', TRUE, TRUE, now(), now())",
        &[Uuid::now_v7(), o.f.a.store_id()],
    )
    .await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (db, ctx, ports, order) = (o.f.db.clone(), o.f.a.clone(), o.ports.clone(), old.order);
        tasks.push(tokio::spawn(async move {
            let mut tx = db.begin(&ctx).await.unwrap();
            let found = ecom_fulfillment::list_fulfillments(&mut tx, &ports, order)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            found
        }));
    }
    let mut seen = Vec::new();
    for task in tasks {
        seen.push(task.await.unwrap());
    }
    assert!(
        seen.iter()
            .all(|found| found.len() == 1 && found[0].id == seen[0][0].id)
    );
    assert_eq!(seen[0][0].status, "unfulfilled");
    assert_eq!(seen[0][0].stock_location_id, o.location);
    assert_eq!(o.status(old.order).await.as_deref(), Some("unfulfilled"));
}

use ecom_fulfillment::{FulfillInput, OrderFulfillment, TrackingInput};
use ecom_kernel::ports::dto::WorkflowError;

impl Orders {
    async fn placed(&self, quantity: i32, stock: i32) -> (Placed, Uuid) {
        let p = self.draft(quantity, stock).await;
        self.place(&p, quantity).await;
        let id = self.list(p.order).await[0].id;
        (p, id)
    }

    async fn fulfill(
        &self,
        order: Uuid,
        id: Uuid,
        input: FulfillInput,
    ) -> Result<OrderFulfillment, WorkflowError> {
        let mut tx = self.tx().await;
        let done = ecom_fulfillment::fulfill(&mut tx, &self.ports, order, id, input).await;
        match done {
            Ok(done) => {
                tx.commit().await.unwrap();
                Ok(done)
            }
            Err(err) => {
                tx.rollback().await.unwrap();
                Err(err)
            }
        }
    }

    async fn cancel(&self, order: Uuid, id: Uuid) -> Result<OrderFulfillment, WorkflowError> {
        let mut tx = self.tx().await;
        let done = ecom_fulfillment::cancel_fulfillment(&mut tx, &self.ports, order, id).await?;
        tx.commit().await.unwrap();
        Ok(done)
    }

    /// (on hand, allocated)
    async fn stock(&self, variant: Uuid) -> (i32, i32) {
        let tx = self.tx().await;
        let levels = self.ports.inventory.levels(&tx, &[variant]).await.unwrap();
        tx.commit().await.unwrap();
        let level = &levels[&variant][0];
        (level.count_on_hand, level.allocated_count)
    }

    async fn shipped(&self, id: Uuid) -> i32 {
        let tx = self.tx().await;
        let page = ecom_inventory::admin::list_movements(
            &tx,
            None,
            ecom_inventory::admin::Paging {
                cursor: None,
                limit: 100,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        page.data
            .iter()
            .filter(|m| m.kind == "shipped" && m.fulfillment_id == Some(id))
            .map(|m| m.quantity)
            .sum()
    }
}

fn units(line: Uuid, quantity: i32) -> FulfillInput {
    FulfillInput {
        items: Some(vec![(line, quantity)]),
        ..FulfillInput::default()
    }
}

#[tokio::test]
async fn partial_fulfill_leaves_remainder() {
    let o = orders().await;
    let (p, id) = o.placed(3, 5).await;
    let shipped = o
        .fulfill(
            p.order,
            id,
            FulfillInput {
                tracking_number: Some("  1z999aa ".into()),
                carrier: Some(" UPS ".into()),
                ..units(p.line, 2)
            },
        )
        .await
        .unwrap();
    assert_eq!(shipped.id, id);
    assert_eq!(shipped.status, "fulfilled");
    assert_eq!(
        (shipped.items[0].quantity, shipped.items[0].status.as_str()),
        (2, "shipped")
    );
    assert_eq!(shipped.deliveries[0].tracking_number, "1Z999AA");
    assert_eq!(shipped.deliveries[0].carrier.as_deref(), Some("UPS"));
    assert!(shipped.fulfilled_at.is_some());
    assert_eq!(o.stock(p.variant).await, (3, 1));
    assert_eq!(o.shipped(id).await, 2);
    assert_eq!(o.status(p.order).await.as_deref(), Some("partial"));

    let all = o.list(p.order).await;
    assert_eq!(all.len(), 2);
    let rest = &all[1];
    assert_eq!(
        (rest.status.as_str(), rest.items[0].quantity),
        ("unfulfilled", 1)
    );
    assert_eq!(rest.number, format!("R{}-F2", p.order));
    assert_eq!(rest.cost, "0.00");
    assert!(rest.deliveries.is_empty());

    let mut tx = o.tx().await;
    let err = ecom_orders::cancel_order(&mut tx, &o.ports, p.order)
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_cancellable");
    tx.rollback().await.unwrap();
    assert_eq!(
        o.cancel(p.order, id).await.unwrap_err().code,
        "not_cancellable"
    );

    let mut tx = o.tx().await;
    let edited = ecom_fulfillment::update_tracking(
        &mut tx,
        &o.ports,
        p.order,
        id,
        TrackingInput {
            tracking_number: Some("new-1".into()),
            carrier: Some(None),
        },
    )
    .await
    .unwrap();
    assert_eq!(edited.deliveries.len(), 1);
    assert_eq!(edited.deliveries[0].tracking_number, "NEW-1");
    assert_eq!(edited.deliveries[0].carrier, None);
    let err = ecom_fulfillment::mark_delivered(&mut tx, &o.ports, p.order, rest.id)
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_transition");
    tx.commit().await.unwrap();

    o.fulfill(p.order, rest.id, FulfillInput::default())
        .await
        .unwrap();
    assert_eq!(o.stock(p.variant).await, (2, 0));
    assert_eq!(o.status(p.order).await.as_deref(), Some("fulfilled"));
    let mut tx = o.tx().await;
    for f in [id, rest.id, id] {
        let done = ecom_fulfillment::mark_delivered(&mut tx, &o.ports, p.order, f)
            .await
            .unwrap();
        assert_eq!(done.status, "delivered");
    }
    tx.commit().await.unwrap();
    assert_eq!(o.status(p.order).await.as_deref(), Some("delivered"));
    assert_eq!(o.list(p.order).await[0].deliveries[0].status, "delivered");
}

#[tokio::test]
async fn fulfill_refuses_unpaid_short_and_invalid_requests() {
    let o = orders().await;
    let (p, id) = o.placed(3, 3).await;
    let code = |r: Result<OrderFulfillment, WorkflowError>| r.unwrap_err().code;
    assert_eq!(
        code(o.fulfill(p.order, id, units(p.line, 4)).await),
        "insufficient_quantity"
    );
    assert_eq!(
        code(o.fulfill(p.order, id, units(p.line, 0)).await),
        "validation_error"
    );
    assert_eq!(
        code(o.fulfill(p.order, id, units(Uuid::now_v7(), 1)).await),
        "not_in_fulfillment"
    );
    assert_eq!(
        code(
            o.fulfill(p.order, Uuid::now_v7(), FulfillInput::default())
                .await
        ),
        "not_found"
    );

    o.sql(
        "UPDATE payments SET status = 'failed' WHERE order_id = $1",
        &[p.order],
    )
    .await;
    assert_eq!(
        code(o.fulfill(p.order, id, FulfillInput::default()).await),
        "order_not_paid"
    );
    o.sql(
        "UPDATE payments SET status = 'pending' WHERE order_id = $1",
        &[p.order],
    )
    .await;

    o.sql(
        "UPDATE fulfillment_items SET status = 'backordered' WHERE fulfillment_id = $1",
        &[id],
    )
    .await;
    assert_eq!(
        code(o.fulfill(p.order, id, FulfillInput::default()).await),
        "backordered_units"
    );
    o.sql(
        "UPDATE fulfillment_items SET status = 'on_hand' WHERE fulfillment_id = $1",
        &[id],
    )
    .await;

    o.sql(
        "UPDATE fulfillments SET dispatch_claimed_at = now() WHERE id = $1",
        &[id],
    )
    .await;
    assert_eq!(
        code(o.fulfill(p.order, id, FulfillInput::default()).await),
        "dispatch_in_progress"
    );
    o.sql(
        "UPDATE fulfillments SET dispatch_claimed_at = NULL WHERE id = $1",
        &[id],
    )
    .await;

    o.sql(
        "UPDATE stock_levels SET count_on_hand = 1 WHERE variant_id = $1",
        &[p.variant],
    )
    .await;
    assert_eq!(
        code(o.fulfill(p.order, id, units(p.line, 2)).await),
        "insufficient_stock"
    );
    assert_eq!(o.list(p.order).await.len(), 1);
    o.fulfill(p.order, id, units(p.line, 1)).await.unwrap();
    assert_eq!(o.stock(p.variant).await, (0, 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fulfill_concurrent_once() {
    let o = Arc::new(orders().await);
    let (p, id) = o.placed(4, 4).await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (o, order, line) = (o.clone(), p.order, p.line);
        tasks.push(tokio::spawn(async move {
            o.fulfill(order, id, units(line, 2)).await.unwrap()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().id, id);
    }
    assert_eq!(o.stock(p.variant).await, (2, 2));
    assert_eq!(o.shipped(id).await, 2);
    let all = o.list(p.order).await;
    assert_eq!(all.len(), 2);

    let rest = all[1].id;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (o, order) = (o.clone(), p.order);
        tasks.push(tokio::spawn(
            async move { o.cancel(order, rest).await.unwrap() },
        ));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().status, "canceled");
    }
    assert_eq!(o.stock(p.variant).await, (2, 0));
    assert_eq!(o.status(p.order).await.as_deref(), Some("fulfilled"));
}

#[tokio::test]
async fn fulfill_replay() {
    let o = orders().await;
    let (p, id) = o.placed(2, 2).await;
    let first = o
        .fulfill(p.order, id, FulfillInput::default())
        .await
        .unwrap();
    let again = o
        .fulfill(p.order, id, FulfillInput::default())
        .await
        .unwrap();
    assert_eq!(first, again);
    assert_eq!(o.stock(p.variant).await, (0, 0));
    assert_eq!(
        o.fulfill(p.order, id, units(p.line, 1))
            .await
            .unwrap_err()
            .code,
        "cannot_fulfill"
    );

    let (q, other) = o.placed(2, 2).await;
    let canceled = o.cancel(q.order, other).await.unwrap();
    assert_eq!(o.cancel(q.order, other).await.unwrap(), canceled);
    assert_eq!(o.stock(q.variant).await, (2, 0));
    assert_eq!(o.status(q.order).await.as_deref(), Some("unfulfilled"));
    assert_eq!(
        o.fulfill(q.order, other, FulfillInput::default())
            .await
            .unwrap_err()
            .code,
        "cannot_fulfill"
    );
}

#[tokio::test]
async fn fulfillment_cost_keeps_currency_decimals() {
    let o = orders().await;
    let p = o.draft(1, 1).await;
    o.sql(
        "UPDATE orders SET currency = 'JPY', delivery_total = PRICE WHERE id = $1",
        &[p.order],
    )
    .await;
    o.place(&p, 1).await;
    let f = &o.list(p.order).await[0];
    assert_eq!((f.cost.as_str(), f.total.as_str()), ("10", "10"));
}

#[tokio::test]
async fn fulfill_repeat_ignores_zero_quantities() {
    let o = orders().await;
    let p = o.draft(2, 2).await;
    let second = Uuid::now_v7();
    o.sql(
        "INSERT INTO line_items (id, store_id, order_id, variant_id, product_id, quantity, currency, price, name, match_key, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $4, 1, 'USD', PRICE, 'Cap', BYTES, now(), now())",
        &[second, o.f.a.store_id(), p.order, Uuid::now_v7()],
    )
    .await;
    o.place(&p, 2).await;
    let id = o.list(p.order).await[0].id;
    let input = FulfillInput {
        items: Some(vec![(p.line, 2), (second, 0)]),
        tracking_number: Some("abc".into()),
        carrier: Some("UPS".into()),
        notify_customer: None,
    };
    let first = o.fulfill(p.order, id, input.clone()).await.unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(o.fulfill(p.order, id, input.clone()).await.unwrap(), first);
    let other_carrier = FulfillInput {
        carrier: Some("DHL".into()),
        ..input
    };
    let err = o.fulfill(p.order, id, other_carrier).await.unwrap_err();
    assert_eq!(err.code, "cannot_fulfill");
}

#[tokio::test]
async fn fulfill_repeat_refuses_a_different_shipment() {
    let o = orders().await;
    let (p, id) = o.placed(3, 3).await;
    let input = FulfillInput {
        tracking_number: Some("one".into()),
        ..units(p.line, 1)
    };
    let first = o.fulfill(p.order, id, input.clone()).await.unwrap();
    for other in [
        FulfillInput {
            tracking_number: Some("two".into()),
            ..FulfillInput::default()
        },
        FulfillInput {
            items: None,
            ..input.clone()
        },
        FulfillInput {
            tracking_number: Some("two".into()),
            ..input.clone()
        },
        units(p.line, 2),
    ] {
        let err = o.fulfill(p.order, id, other).await.unwrap_err();
        assert_eq!(err.code, "cannot_fulfill");
    }
    assert_eq!(o.fulfill(p.order, id, units(p.line, 1)).await.unwrap(), first);
    assert_eq!(o.fulfill(p.order, id, input).await.unwrap(), first);
    assert_eq!(o.stock(p.variant).await, (2, 2));
}
