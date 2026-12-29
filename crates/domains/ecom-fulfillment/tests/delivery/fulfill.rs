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
        .ensure_default_location(&mut tx)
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
