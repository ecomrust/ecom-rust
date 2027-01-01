use ecom_db::Dialect;
use ecom_inventory::Inventory;
use ecom_inventory::admin::{self, BulkRow, Correction, Paging};
use ecom_kernel::ports::InventoryPort;
use ecom_kernel::ports::dto::{LevelUpsert, StockLine};
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    ctx: TenantContext,
    inventory: Inventory,
    location: Uuid,
    product: Uuid,
}

fn id(id: Uuid) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

fn now() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    }
}

fn bytes() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "decode('aa', 'hex')",
        Dialect::Sqlite => "x'aa'",
    }
}

fn line(variant_id: Uuid, quantity: i32) -> StockLine {
    StockLine {
        variant_id,
        quantity,
        location_id: None,
    }
}

fn fields(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

impl Shop {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let store = seed_two_stores(test.db()).await.unwrap().store_a;
        let db = Db::new(test.db().clone());
        let ctx = TenantContext::new(store, format!("user:{}", Uuid::now_v7()));
        let mut tx = db.begin(&ctx).await.unwrap();
        let location = ecom_inventory::ensure_default_location(&mut tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let shop = Self {
            _db: test,
            inventory: Inventory::new(db.clone()),
            db,
            ctx,
            location,
            product: Uuid::now_v7(),
        };
        shop.sql(&format!(
            "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
             VALUES ({}, {}, 'Tee', 'tee', 'active', {n}, {n})",
            id(shop.product),
            shop.store(),
            n = now()
        ))
        .await;
        shop
    }

    fn store(&self) -> String {
        id(self.ctx.store_id())
    }

    async fn tx(&self) -> Tx {
        self.db.begin(&self.ctx).await.unwrap()
    }

    async fn sql(&self, sql: &str) {
        let tx = self.tx().await;
        tx.conn()
            .execute_unprepared(sql)
            .await
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
        tx.commit().await.unwrap();
    }

    async fn variant(&self, stock: Option<i32>) -> Uuid {
        let variant = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO variants (id, store_id, product_id, sku, created_at, updated_at) \
             VALUES ({}, {}, {}, '{variant}', {n}, {n})",
            id(variant),
            self.store(),
            id(self.product),
            n = now()
        ))
        .await;
        if let Some(count) = stock {
            self.upsert(variant, self.location, count).await;
        }
        variant
    }

    async fn upsert(&self, variant_id: Uuid, location_id: Uuid, count_on_hand: i32) {
        let mut tx = self.tx().await;
        self.inventory
            .upsert_levels(
                &mut tx,
                &[LevelUpsert {
                    variant_id,
                    location_id,
                    count_on_hand,
                }],
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn lines(&self, owner: &str, owner_id: Uuid, variants: &[Uuid]) {
        for variant in variants {
            self.sql(&format!(
                "INSERT INTO line_items (id, store_id, {owner}, variant_id, product_id, quantity, currency, \
                 price, name, match_key, created_at, updated_at) \
                 VALUES ({}, {}, {}, {}, {}, 1, 'USD', 10, 'Tee', {}, {n}, {n})",
                id(Uuid::now_v7()),
                self.store(),
                id(owner_id),
                id(*variant),
                id(self.product),
                bytes(),
                n = now()
            ))
            .await;
        }
    }

    async fn cart(&self, variants: &[Uuid]) -> Uuid {
        let cart = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
             VALUES ({}, {}, {}, {}, {}, {n}, {n})",
            id(cart),
            self.store(),
            id(Uuid::now_v7()),
            id(Uuid::now_v7()),
            match test_dialect() {
                Dialect::Postgres => format!("decode('{}', 'hex')", cart.simple()),
                Dialect::Sqlite => format!("x'{}'", cart.simple()),
            },
            n = now()
        ))
        .await;
        self.lines("cart_id", cart, variants).await;
        cart
    }

    async fn order(&self, cart: Uuid, variants: &[Uuid]) -> Uuid {
        let order = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, cart_id, \
             created_at, updated_at) VALUES ({}, {}, {}, {}, {}, 'USD', 'R{order}', {}, {n}, {n})",
            id(order),
            self.store(),
            id(Uuid::now_v7()),
            id(Uuid::now_v7()),
            bytes(),
            id(cart),
            n = now()
        ))
        .await;
        self.lines("order_id", order, variants).await;
        order
    }

    async fn reserve(&self, cart: Uuid, items: &[StockLine]) {
        let mut tx = self.tx().await;
        self.inventory.reserve(&mut tx, cart, items).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn release(&self, owner: Uuid) {
        let mut tx = self.tx().await;
        self.inventory.release(&mut tx, owner).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn allocate(&self, order: Uuid, items: &[StockLine]) {
        let mut tx = self.tx().await;
        self.inventory
            .allocate(&mut tx, order, items)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn level(&self, variant: Uuid) -> ecom_kernel::ports::dto::LevelInfo {
        let tx = self.tx().await;
        let mut levels = self.inventory.levels(&tx, &[variant]).await.unwrap();
        levels
            .remove(&variant)
            .unwrap()
            .into_iter()
            .find(|l| l.stock_location_id == self.location)
            .unwrap()
    }

    /// Movements of a level, oldest first.
    async fn moves(&self, level: Uuid) -> Vec<(String, i32)> {
        let tx = self.tx().await;
        let page = admin::list_movements(
            &tx,
            Some(level),
            Paging {
                cursor: None,
                limit: 100,
            },
        )
        .await
        .unwrap();
        page.data
            .into_iter()
            .rev()
            .map(|m| (m.kind, m.quantity))
            .collect()
    }

    async fn count(&self, sql: &str) -> i64 {
        let backend = match test_dialect() {
            Dialect::Postgres => DatabaseBackend::Postgres,
            Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.tx().await;
        let row = tx
            .conn()
            .query_one_raw(Statement::from_string(
                backend,
                format!("SELECT CAST(count(*) AS BIGINT) AS n FROM {sql}"),
            ))
            .await
            .unwrap()
            .unwrap();
        row.try_get("", "n").unwrap()
    }
}

fn kinds(list: &[(&str, i32)]) -> Vec<(String, i32)> {
    list.iter().map(|(k, q)| (k.to_string(), *q)).collect()
}

#[tokio::test]
async fn upsert_writes_adjusted_movement() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(5)).await;
    let level = shop.level(variant).await.id;
    shop.upsert(variant, shop.location, 8).await;
    shop.upsert(variant, shop.location, 8).await;
    shop.upsert(variant, shop.location, 2).await;
    assert_eq!(
        shop.moves(level).await,
        kinds(&[("adjusted", 5), ("adjusted", 3), ("adjusted", -6)])
    );
    assert_eq!(shop.level(variant).await.count_on_hand, 2);

    // A rolled back change leaves no movement.
    let mut tx = shop.tx().await;
    shop.inventory
        .upsert_levels(
            &mut tx,
            &[LevelUpsert {
                variant_id: variant,
                location_id: shop.location,
                count_on_hand: 9,
            }],
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(shop.moves(level).await.len(), 3);
    let actor = format!(
        "stock_movements WHERE store_id = {} AND actor_type = 'user' AND actor_id IS NOT NULL",
        shop.store()
    );
    assert_eq!(shop.count(&actor).await, 3);
}

#[tokio::test]
async fn holds_and_allocations_write_movements() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(10)).await;
    let level = shop.level(variant).await.id;
    let cart = shop.cart(&[variant]).await;
    shop.reserve(cart, &[line(variant, 3)]).await;
    shop.reserve(cart, &[line(variant, 3)]).await;
    shop.reserve(cart, &[line(variant, 2)]).await;
    shop.release(cart).await;
    shop.release(cart).await;
    shop.reserve(cart, &[line(variant, 4)]).await;
    let order = shop.order(cart, &[variant]).await;
    shop.allocate(order, &[line(variant, 4)]).await;
    shop.allocate(order, &[line(variant, 4)]).await;
    assert_eq!(shop.level(variant).await.allocated_count, 4);
    shop.release(order).await;
    shop.release(order).await;
    assert_eq!(
        shop.moves(level).await,
        kinds(&[
            ("adjusted", 10),
            ("reserved", 3),
            ("unreserved", 1),
            ("unreserved", 2),
            ("reserved", 4),
            ("unreserved", 4),
            ("allocated", 4),
            ("released", 4),
        ])
    );
    let after = shop.level(variant).await;
    assert_eq!((after.allocated_count, after.reserved_count), (0, 0));

    shop.reserve(cart, &[line(variant, 1)]).await;
    let past = match test_dialect() {
        Dialect::Postgres => "now() - interval '1 minute'",
        Dialect::Sqlite => "datetime('now', '-1 minute')",
    };
    shop.sql(&format!(
        "UPDATE stock_reservations SET expires_at = {past} WHERE store_id = {}",
        shop.store()
    ))
    .await;
    shop.release(cart).await;
    assert_eq!(
        shop.moves(level).await.last().unwrap(),
        &("unreserved".to_string(), 1)
    );
    assert_eq!(shop.level(variant).await.reserved_count, 0);
}

#[tokio::test]
async fn untracked_variants_skip_holds() {
    let shop = Shop::new().await;
    let bare = shop.variant(None).await;
    let stocked = shop.variant(Some(1)).await;
    shop.sql(&format!(
        "UPDATE variants SET track_inventory = {} WHERE store_id = {}",
        if test_dialect() == Dialect::Postgres {
            "FALSE"
        } else {
            "0"
        },
        shop.store()
    ))
    .await;
    let cart = shop.cart(&[bare, stocked]).await;
    let items = [line(bare, 5), line(stocked, 5)];
    shop.reserve(cart, &items).await;
    let order = shop.order(cart, &[bare, stocked]).await;
    shop.allocate(order, &items).await;
    assert_eq!(
        shop.count(&format!(
            "stock_reservations WHERE store_id = {}",
            shop.store()
        ))
        .await,
        0
    );
    let level = shop.level(stocked).await.id;
    assert_eq!(shop.moves(level).await, kinds(&[("adjusted", 1)]));
}

#[tokio::test]
async fn stock_lines_can_name_a_location() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(2)).await;
    let mut tx = shop.tx().await;
    let other = admin::create_location(&mut tx, &fields(json!({ "name": "East", "city": "Pune" })))
        .await
        .unwrap()
        .id;
    tx.commit().await.unwrap();
    shop.upsert(variant, other, 6).await;
    let cart = shop.cart(&[variant]).await;
    let at = [StockLine {
        variant_id: variant,
        quantity: 4,
        location_id: Some(other),
    }];
    shop.reserve(cart, &at).await;
    let order = shop.order(cart, &[variant]).await;
    shop.allocate(order, &at).await;
    shop.allocate(order, &[line(variant, 1)]).await;
    let tx = shop.tx().await;
    let levels = shop
        .inventory
        .levels(&tx, &[variant])
        .await
        .unwrap()
        .remove(&variant)
        .unwrap();
    let allocated = |loc| {
        levels
            .iter()
            .find(|l| l.stock_location_id == loc)
            .unwrap()
            .allocated_count
    };
    assert_eq!((allocated(other), allocated(shop.location)), (4, 1));
    let found = shop
        .inventory
        .locations(&tx, &[other, Uuid::now_v7()])
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[&other].address.city.as_deref(), Some("Pune"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_holds_keep_lock_order() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let mut variants = Vec::new();
    for _ in 0..3 {
        variants.push(shop.variant(Some(100)).await);
    }
    variants.sort();
    let mut carts = Vec::new();
    for _ in 0..6 {
        carts.push(shop.cart(&variants).await);
    }
    let mut running = Vec::new();
    for (i, cart) in carts.iter().copied().enumerate() {
        let mut items: Vec<_> = variants.iter().map(|v| line(*v, 1)).collect();
        if i % 2 == 0 {
            items.reverse();
        }
        let shop = shop.clone();
        running.push(tokio::spawn(async move {
            let mut tx = shop.tx().await;
            // SQLite readers cannot upgrade once another writer commits.
            if test_dialect() == Dialect::Sqlite {
                tx.conn()
                    .execute_unprepared("UPDATE stock_levels SET updated_at = updated_at WHERE 0")
                    .await
                    .unwrap();
            }
            shop.inventory.reserve(&mut tx, cart, &items).await.unwrap();
            tx.commit().await.unwrap();
        }));
    }
    let upserts: Vec<_> = variants
        .iter()
        .rev()
        .map(|v| LevelUpsert {
            variant_id: *v,
            location_id: shop.location,
            count_on_hand: 90,
        })
        .collect();
    let writer = shop.clone();
    running.push(tokio::spawn(async move {
        let mut tx = writer.tx().await;
        if test_dialect() == Dialect::Sqlite {
            tx.conn()
                .execute_unprepared("UPDATE stock_levels SET updated_at = updated_at WHERE 0")
                .await
                .unwrap();
        }
        writer
            .inventory
            .upsert_levels(&mut tx, &upserts)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }));
    for task in running {
        task.await.unwrap();
    }
    for variant in &variants {
        let level = shop.level(*variant).await;
        assert_eq!((level.count_on_hand, level.reserved_count), (90, 6));
        let moves = shop.moves(level.id).await;
        let reserved: i32 = moves
            .iter()
            .filter(|(k, _)| k == "reserved")
            .map(|(_, q)| q)
            .sum();
        assert_eq!(reserved, 6);
    }

    if test_dialect() == Dialect::Postgres {
        let holder = shop.tx().await;
        let lock = |v: Uuid, tail: &str| {
            format!(
                "SELECT id FROM stock_levels WHERE store_id = {} AND variant_id = {} FOR UPDATE{tail}",
                shop.store(),
                id(v)
            )
        };
        holder
            .conn()
            .execute_unprepared(&lock(variants[0], ""))
            .await
            .unwrap();
        let rows: Vec<_> = variants
            .iter()
            .rev()
            .map(|v| BulkRow {
                variant_id: *v,
                stock_location_id: shop.location,
                correction: Correction {
                    adjustment: Some(1),
                    ..Default::default()
                },
            })
            .collect();
        let mut tx = shop.tx().await;
        let waiting = tokio::spawn(async move {
            admin::bulk_upsert(&mut tx, &rows).await.unwrap();
            tx.commit().await.unwrap();
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!waiting.is_finished());
        for v in &variants[1..] {
            holder
                .conn()
                .execute_unprepared(&lock(*v, " NOWAIT"))
                .await
                .expect("higher levels stay unlocked");
        }
        holder.rollback().await.unwrap();
        waiting.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_adjustments_and_location_writes_serialize() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let variant = shop.variant(Some(3)).await;
    let level = shop.level(variant).await.id;
    let mut running = Vec::new();
    for _ in 0..5 {
        let shop = shop.clone();
        running.push(tokio::spawn(async move {
            let mut tx = shop.tx().await;
            let down = Correction {
                adjustment: Some(-1),
                ..Default::default()
            };
            match admin::update_level(&mut tx, level, &down).await {
                Ok(_) => {
                    tx.commit().await.unwrap();
                    true
                }
                Err(err) => {
                    assert_eq!(err.code, "negative_stock");
                    false
                }
            }
        }));
    }
    let mut done = 0;
    for task in running {
        done += i32::from(task.await.unwrap());
    }
    assert_eq!(done, 3);
    assert_eq!(shop.level(variant).await.count_on_hand, 0);

    let mut running = Vec::new();
    for _ in 0..3 {
        let shop = shop.clone();
        running.push(tokio::spawn(async move {
            let mut tx = shop.tx().await;
            match admin::create_location(&mut tx, &fields(json!({ "name": "North" }))).await {
                Ok(created) => {
                    tx.commit().await.unwrap();
                    Some(created.id)
                }
                Err(err) => {
                    assert_eq!(err.code, "name_taken");
                    None
                }
            }
        }));
    }
    let mut created = Vec::new();
    for task in running {
        created.extend(task.await.unwrap());
    }
    assert_eq!(created.len(), 1);

    let cart = shop.cart(&[variant]).await;
    shop.upsert(variant, created[0], 4).await;
    shop.reserve(
        cart,
        &[StockLine {
            variant_id: variant,
            quantity: 2,
            location_id: Some(created[0]),
        }],
    )
    .await;
    let mut tx = shop.tx().await;
    admin::delete_location(&mut tx, created[0]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        shop.count(&format!(
            "stock_reservations WHERE store_id = {}",
            shop.store()
        ))
        .await,
        0
    );
    assert_eq!(
        shop.count(&format!(
            "stock_levels WHERE store_id = {} AND reserved_count <> 0",
            shop.store()
        ))
        .await,
        0
    );
    let mut tx = shop.tx().await;
    assert_eq!(
        admin::delete_location(&mut tx, created[0])
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
}

async fn annex(shop: &Shop, name: &str) -> Uuid {
    let mut tx = shop.tx().await;
    let created = admin::create_location(&mut tx, &fields(json!({ "name": name })))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    created.id
}

async fn level_at(
    shop: &Shop,
    variant: Uuid,
    location: Uuid,
) -> ecom_kernel::ports::dto::LevelInfo {
    let tx = shop.tx().await;
    let levels = shop
        .inventory
        .levels(&tx, &[variant])
        .await
        .unwrap()
        .remove(&variant)
        .unwrap();
    levels
        .into_iter()
        .find(|l| l.stock_location_id == location)
        .unwrap()
}

#[tokio::test]
async fn availability_counts_only_the_default_location() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(5)).await;
    let other = annex(&shop, "Annex").await;
    shop.upsert(variant, other, 10).await;
    let elsewhere = shop.variant(None).await;
    shop.upsert(elsewhere, other, 4).await;
    let tx = shop.tx().await;
    let counts = shop
        .inventory
        .stock(&tx, &[variant, elsewhere])
        .await
        .unwrap();
    assert_eq!(
        (counts[&variant].on_hand, counts[&variant].available),
        (5, 5)
    );
    assert_eq!(counts[&elsewhere].available, 0);
    tx.rollback().await.unwrap();
    let query = [ecom_kernel::ports::dto::StockQuery {
        variant_id: variant,
        quantity: 1,
    }];
    assert_eq!(
        shop.inventory
            .availability(&shop.ctx, &query)
            .await
            .unwrap()[0]
            .available,
        5
    );
}

#[tokio::test]
async fn allocation_releases_every_cart_hold() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(5)).await;
    let other = annex(&shop, "Annex").await;
    shop.upsert(variant, other, 10).await;
    let old = shop.level(variant).await.id;

    // The default location moves while the cart is in checkout.
    let cart = shop.cart(&[variant]).await;
    shop.reserve(cart, &[line(variant, 2)]).await;
    let mut tx = shop.tx().await;
    admin::update_location(&mut tx, other, &fields(json!({ "is_default": true })))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let order = shop.order(cart, &[variant]).await;
    shop.allocate(order, &[line(variant, 2)]).await;
    assert_eq!(shop.level(variant).await.reserved_count, 0);
    assert_eq!(level_at(&shop, variant, other).await.allocated_count, 2);
    assert_eq!(
        shop.moves(old).await.last().unwrap(),
        &("unreserved".to_string(), 2)
    );
    let linked = format!(
        "stock_movements WHERE store_id = {} AND kind = 'unreserved' AND order_id = {}",
        shop.store(),
        id(order)
    );
    assert_eq!(shop.count(&linked).await, 1);

    // A variant that stops being tracked after its hold.
    let cart = shop.cart(&[variant]).await;
    shop.reserve(cart, &[line(variant, 3)]).await;
    shop.sql(&format!(
        "UPDATE variants SET track_inventory = {} WHERE store_id = {}",
        if test_dialect() == Dialect::Postgres {
            "FALSE"
        } else {
            "0"
        },
        shop.store()
    ))
    .await;
    let order = shop.order(cart, &[variant]).await;
    shop.allocate(order, &[line(variant, 3)]).await;
    assert_eq!(level_at(&shop, variant, other).await.reserved_count, 0);
    assert_eq!(
        shop.count(&format!(
            "stock_reservations WHERE store_id = {} AND cart_id IS NOT NULL",
            shop.store()
        ))
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn levels_of_one_variant_lock_by_id() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(None).await;
    // The other location's level gets the lower id.
    shop.upsert(variant, other, 50).await;
    shop.upsert(variant, shop.location, 50).await;
    let low = level_at(&shop, variant, other).await.id;
    let high = shop.level(variant).await.id;
    assert!(low < high);
    let both = vec![
        line(variant, 1),
        StockLine {
            variant_id: variant,
            quantity: 1,
            location_id: Some(other),
        },
    ];

    let mut running = Vec::new();
    for _ in 0..4 {
        let cart = shop.cart(&[variant]).await;
        shop.reserve(cart, &both).await;
        let order = shop.order(cart, &[variant]).await;
        shop.allocate(order, &both).await;
        let held = shop.cart(&[variant]).await;
        shop.reserve(held, &both).await;
        let (shop, both) = (shop.clone(), both.clone());
        running.push(tokio::spawn(async move {
            let mut tx = shop.tx().await;
            if test_dialect() == Dialect::Sqlite {
                tx.conn()
                    .execute_unprepared("UPDATE stock_levels SET updated_at = updated_at WHERE 0")
                    .await
                    .unwrap();
            }
            shop.inventory.release(&mut tx, order).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx = shop.tx().await;
            if test_dialect() == Dialect::Sqlite {
                tx.conn()
                    .execute_unprepared("UPDATE stock_levels SET updated_at = updated_at WHERE 0")
                    .await
                    .unwrap();
            }
            shop.inventory.reserve(&mut tx, held, &both).await.unwrap();
            tx.commit().await.unwrap();
        }));
    }
    for task in running {
        task.await.unwrap();
    }
    assert_eq!(shop.level(variant).await.reserved_count, 4);

    if test_dialect() == Dialect::Postgres {
        let cart = shop.cart(&[variant]).await;
        for upsert in [false, true] {
            let holder = shop.tx().await;
            holder
                .conn()
                .execute_unprepared(&format!(
                    "SELECT id FROM stock_levels WHERE store_id = {} AND id = {} FOR UPDATE",
                    shop.store(),
                    id(low)
                ))
                .await
                .unwrap();
            let mut tx = shop.tx().await;
            let (writer, both) = (shop.clone(), both.clone());
            let waiting = tokio::spawn(async move {
                if upsert {
                    let rows = [writer.location, other].map(|location_id| LevelUpsert {
                        variant_id: variant,
                        location_id,
                        count_on_hand: 50,
                    });
                    writer
                        .inventory
                        .upsert_levels(&mut tx, &rows)
                        .await
                        .unwrap();
                } else {
                    writer
                        .inventory
                        .reserve(&mut tx, cart, &both)
                        .await
                        .unwrap();
                }
                tx.rollback().await.unwrap();
            });
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert!(!waiting.is_finished());
            holder
                .conn()
                .execute_unprepared(&format!(
                    "SELECT id FROM stock_levels WHERE store_id = {} AND id = {} FOR UPDATE NOWAIT",
                    shop.store(),
                    id(high)
                ))
                .await
                .expect("the higher level stays unlocked");
            holder.rollback().await.unwrap();
            waiting.await.unwrap();
        }
    }
}

#[tokio::test]
async fn default_location_stays_active_and_editable() {
    let shop = Shop::new().await;
    let mut tx = shop.tx().await;
    let err = admin::update_location(&mut tx, shop.location, &fields(json!({ "active": false })))
        .await
        .unwrap_err();
    assert_eq!(err.code, "inactive_default_location");
    let err = admin::create_location(
        &mut tx,
        &fields(json!({ "name": "Off", "is_default": true, "active": false })),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "inactive_default_location");
    let off = admin::create_location(&mut tx, &fields(json!({ "name": "Off", "active": false })))
        .await
        .unwrap()
        .id;
    let err = admin::update_location(&mut tx, off, &fields(json!({ "is_default": true })))
        .await
        .unwrap_err();
    assert_eq!(err.code, "inactive_default_location");
    tx.commit().await.unwrap();

    let variant = shop.variant(Some(1)).await;
    shop.upsert(variant, off, 5).await;
    let cart = shop.cart(&[variant]).await;
    let mut tx = shop.tx().await;
    let at = [StockLine {
        variant_id: variant,
        quantity: 1,
        location_id: Some(off),
    }];
    assert_eq!(
        shop.inventory
            .reserve(&mut tx, cart, &at)
            .await
            .unwrap_err()
            .code,
        "insufficient_stock"
    );
    tx.rollback().await.unwrap();

    let long = "n".repeat(300);
    shop.sql(&format!(
        "UPDATE stock_locations SET name = '{long}' WHERE store_id = {} AND id = {}",
        shop.store(),
        id(shop.location)
    ))
    .await;
    let mut tx = shop.tx().await;
    let edited = admin::update_location(&mut tx, shop.location, &fields(json!({ "city": "Pune" })))
        .await
        .unwrap();
    assert_eq!(edited.name, long);
    let err = admin::update_location(&mut tx, shop.location, &fields(json!({ "name": long })))
        .await
        .unwrap_err();
    assert_eq!(err.code, "validation_error");
    tx.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_switch_and_bulk_upsert_do_not_deadlock() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(1)).await;
    for round in 0..6 {
        let target = if round % 2 == 0 { other } else { shop.location };
        let switch = {
            let shop = shop.clone();
            tokio::spawn(async move {
                let mut tx = shop.tx().await;
                admin::update_location(&mut tx, target, &fields(json!({ "is_default": true })))
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            })
        };
        let rows = [shop.location, other].map(|stock_location_id| BulkRow {
            variant_id: variant,
            stock_location_id,
            correction: Correction {
                adjustment: Some(1),
                ..Default::default()
            },
        });
        let mut tx = shop.tx().await;
        admin::bulk_upsert(&mut tx, &rows).await.unwrap();
        tx.commit().await.unwrap();
        switch.await.unwrap();
    }
    assert_eq!(shop.level(variant).await.count_on_hand, 7);
}

use ecom_inventory::transfers::{
    self, CancelInput, CloseInput, ReceiptInput, ReceiptLine, Transfer,
};

async fn draft(shop: &Shop, to: Uuid, items: &[(Uuid, i32)]) -> Transfer {
    let items: Vec<_> = items
        .iter()
        .map(|(variant_id, quantity_shipped)| json!({ "variant_id": variant_id, "quantity_shipped": quantity_shipped }))
        .collect();
    let mut tx = shop.tx().await;
    let created = transfers::create(
        &mut tx,
        &fields(json!({
            "source_location_id": shop.location,
            "destination_location_id": to,
            "reference": "  Dock 4 ",
            "items": items,
        })),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    created
}

async fn ship(shop: &Shop, transfer: Uuid) -> Result<Transfer, &'static str> {
    let mut tx = shop.tx().await;
    let shipped = transfers::mark_in_transit(&mut tx, transfer)
        .await
        .map_err(|e| e.code)?;
    tx.commit().await.unwrap();
    Ok(shipped)
}

fn accept(transfer: &Transfer, quantity_accepted: i32) -> ReceiptInput {
    ReceiptInput {
        items: Some(vec![ReceiptLine {
            line_id: transfer.items.as_ref().unwrap()[0].id,
            quantity_accepted,
            ..Default::default()
        }]),
        ..Default::default()
    }
}

async fn receive(
    shop: &Shop,
    transfer: Uuid,
    input: ReceiptInput,
) -> Result<Transfer, &'static str> {
    let mut tx = shop.tx().await;
    let receipt = transfers::receive(&mut tx, transfer, input)
        .await
        .map_err(|e| e.code)?;
    tx.commit().await.unwrap();
    Ok(receipt.stock_transfer)
}

async fn cancel(
    shop: &Shop,
    transfer: Uuid,
    outcome: Option<&str>,
) -> Result<Transfer, &'static str> {
    let mut tx = shop.tx().await;
    let input = CancelInput {
        on_in_transit: outcome.map(str::to_string),
        reason: None,
    };
    let canceled = transfers::cancel(&mut tx, transfer, input)
        .await
        .map_err(|e| e.code)?;
    tx.commit().await.unwrap();
    Ok(canceled)
}

async fn counters(shop: &Shop, variant: Uuid, location: Uuid) -> (i32, i32) {
    let level = level_at(shop, variant, location).await;
    (level.count_on_hand, level.incoming_count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_ship_once() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(10)).await;
    let transfer = draft(&shop, other, &[(variant, 4)]).await;
    assert_eq!(transfer.number, "T1");
    assert_eq!(transfer.reference.as_deref(), Some("Dock 4"));
    assert!(transfer.editable);

    let running: Vec<_> = (0..4)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move { ship(&shop, transfer.id).await })
        })
        .collect();
    let mut shipped = 0;
    for task in running {
        match task.await.unwrap() {
            Ok(done) => {
                assert_eq!(done.status, "in_transit");
                assert!(done.shipped_at.is_some());
                shipped += 1;
            }
            Err(code) => assert_eq!(code, "invalid_transition"),
        }
    }
    assert_eq!(shipped, 1);
    assert_eq!(counters(&shop, variant, shop.location).await, (6, 0));
    assert_eq!(counters(&shop, variant, other).await, (0, 4));
    let source = shop.level(variant).await.id;
    assert_eq!(
        shop.moves(source).await,
        kinds(&[("adjusted", 10), ("shipped", 4)])
    );
    let linked = format!(
        "stock_movements WHERE store_id = {} AND stock_transfer_id = {}",
        shop.store(),
        id(transfer.id)
    );
    assert_eq!(shop.count(&linked).await, 1);

    // Two transfers racing for the same units: only one ships.
    let a = draft(&shop, other, &[(variant, 5)]).await;
    let b = draft(&shop, other, &[(variant, 5)]).await;
    let (first, second) = tokio::join!(ship(&shop, a.id), ship(&shop, b.id));
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    assert_eq!(first.err().or(second.err()), Some("insufficient_stock"));
    assert_eq!(counters(&shop, variant, shop.location).await, (1, 0));
    assert_eq!(counters(&shop, variant, other).await, (0, 9));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_receive_replay() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(10)).await;
    let transfer = draft(&shop, other, &[(variant, 6)]).await;
    assert_eq!(
        receive(&shop, transfer.id, accept(&transfer, 1))
            .await
            .unwrap_err(),
        "invalid_transition"
    );
    ship(&shop, transfer.id).await.unwrap();

    let partial = receive(&shop, transfer.id, accept(&transfer, 2))
        .await
        .unwrap();
    assert_eq!(partial.status, "partially_received");
    assert_eq!(partial.items.as_ref().unwrap()[0].outstanding, 4);
    assert_eq!(counters(&shop, variant, other).await, (2, 4));

    let running: Vec<_> = (0..3)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move { receive(&shop, transfer.id, ReceiptInput::default()).await })
        })
        .collect();
    let mut done = 0;
    for task in running {
        match task.await.unwrap() {
            Ok(finished) => {
                assert_eq!(finished.status, "received");
                assert!(finished.received_at.is_some());
                done += 1;
            }
            Err(code) => assert_eq!(code, "invalid_transition"),
        }
    }
    assert_eq!(done, 1);
    assert_eq!(
        receive(&shop, transfer.id, accept(&transfer, 1))
            .await
            .unwrap_err(),
        "invalid_transition"
    );
    assert_eq!(counters(&shop, variant, other).await, (6, 0));
    let destination = level_at(&shop, variant, other).await.id;
    assert_eq!(
        shop.moves(destination).await,
        kinds(&[("received", 2), ("received", 4)])
    );
    assert_eq!(
        shop.count(&format!("stock_receipts WHERE store_id = {}", shop.store()))
            .await,
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_cancel_replay() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(10)).await;
    let transfer = draft(&shop, other, &[(variant, 6)]).await;
    ship(&shop, transfer.id).await.unwrap();
    receive(&shop, transfer.id, accept(&transfer, 2))
        .await
        .unwrap();
    assert_eq!(
        cancel(&shop, transfer.id, None).await.unwrap_err(),
        "in_transit_resolution_required"
    );

    let (first, second) = tokio::join!(
        cancel(&shop, transfer.id, Some("restock")),
        cancel(&shop, transfer.id, Some("restock"))
    );
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    assert_eq!(first.err().or(second.err()), Some("invalid_transition"));
    assert_eq!(
        cancel(&shop, transfer.id, Some("write_off"))
            .await
            .unwrap_err(),
        "invalid_transition"
    );
    assert_eq!(counters(&shop, variant, shop.location).await, (8, 0));
    assert_eq!(counters(&shop, variant, other).await, (2, 0));
    let source = shop.level(variant).await.id;
    assert_eq!(
        shop.moves(source).await,
        kinds(&[("adjusted", 10), ("shipped", 6), ("received", 4)])
    );

    let lost = draft(&shop, other, &[(variant, 3)]).await;
    ship(&shop, lost.id).await.unwrap();
    let written = cancel(&shop, lost.id, Some(" Write_Off ")).await.unwrap();
    assert_eq!(written.status, "canceled");
    assert_eq!(written.close_reason.as_deref(), Some("lost_in_transit"));
    assert_eq!(counters(&shop, variant, shop.location).await, (5, 0));
    assert_eq!(counters(&shop, variant, other).await, (2, 0));

    let idle = draft(&shop, other, &[(variant, 1)]).await;
    assert_eq!(
        cancel(&shop, idle.id, None).await.unwrap().status,
        "canceled"
    );
    assert_eq!(counters(&shop, variant, shop.location).await, (5, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_rules_close_and_over_receipt() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let tee = shop.variant(Some(10)).await;
    let hat = shop.variant(Some(10)).await;
    let mut tx = shop.tx().await;
    let same = fields(
        json!({ "source_location_id": shop.location, "destination_location_id": shop.location }),
    );
    assert_eq!(
        transfers::create(&mut tx, &same).await.unwrap_err().code,
        "same_location"
    );
    let twice = json!([
        { "variant_id": tee, "quantity_shipped": 1 },
        { "variant_id": tee, "quantity_shipped": 2 },
    ]);
    let dup = fields(
        json!({ "source_location_id": shop.location, "destination_location_id": other, "items": twice }),
    );
    assert_eq!(
        transfers::create(&mut tx, &dup).await.unwrap_err().code,
        "duplicate_variant"
    );
    tx.rollback().await.unwrap();

    let empty = draft(&shop, other, &[]).await;
    assert_eq!(ship(&shop, empty.id).await.unwrap_err(), "items_required");
    let mut tx = shop.tx().await;
    transfers::destroy(&mut tx, empty.id).await.unwrap();
    tx.commit().await.unwrap();

    let short = draft(&shop, other, &[(tee, 11)]).await;
    assert_eq!(
        ship(&shop, short.id).await.unwrap_err(),
        "insufficient_stock"
    );
    let mut tx = shop.tx().await;
    let patch = fields(json!({ "items": [
        { "variant_id": tee, "quantity_shipped": 4 },
        { "variant_id": hat, "quantity_shipped": 4 },
    ]}));
    let short = transfers::update(&mut tx, short.id, &patch).await.unwrap();
    assert_eq!(short.items_count, 2);
    tx.commit().await.unwrap();
    ship(&shop, short.id).await.unwrap();
    let mut tx = shop.tx().await;
    assert_eq!(
        transfers::update(&mut tx, short.id, &patch)
            .await
            .unwrap_err()
            .code,
        "not_editable"
    );
    assert_eq!(
        transfers::destroy(&mut tx, short.id)
            .await
            .unwrap_err()
            .code,
        "not_editable"
    );
    assert_eq!(
        transfers::close(&mut tx, short.id, CloseInput::default())
            .await
            .unwrap_err()
            .code,
        "invalid_transition"
    );
    tx.rollback().await.unwrap();

    assert_eq!(
        receive(&shop, short.id, accept(&short, 0))
            .await
            .unwrap_err(),
        "no_items_received"
    );
    assert_eq!(
        receive(&shop, short.id, accept(&short, -1))
            .await
            .unwrap_err(),
        "invalid_receipt_quantity"
    );
    let mut foreign = accept(&short, 1);
    foreign.items.as_mut().unwrap()[0].line_id = Uuid::now_v7();
    assert_eq!(
        receive(&shop, short.id, foreign).await.unwrap_err(),
        "item_not_on_document"
    );
    let mut rejected = accept(&short, 1);
    rejected.items.as_mut().unwrap()[0].quantity_rejected = 1;
    assert_eq!(
        receive(&shop, short.id, rejected.clone())
            .await
            .unwrap_err(),
        "rejection_reason_required"
    );
    rejected.items.as_mut().unwrap()[0].rejection_reason = Some("damaged".into());
    let partial = receive(&shop, short.id, rejected).await.unwrap();
    assert_eq!(
        (partial.quantity_received, partial.quantity_rejected),
        (1, 1)
    );

    let closers: Vec<_> = (0..2)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move {
                let mut tx = shop.tx().await;
                let closed = transfers::close(
                    &mut tx,
                    short.id,
                    CloseInput {
                        reason: Some("late".into()),
                    },
                )
                .await
                .map_err(|e| e.code)?;
                tx.commit().await.unwrap();
                Ok::<_, &'static str>(closed)
            })
        })
        .collect();
    let mut closed = 0;
    for task in closers {
        match task.await.unwrap() {
            Ok(done) => {
                assert!(done.closed_short && done.status == "received");
                closed += 1;
            }
            Err(code) => assert_eq!(code, "invalid_transition"),
        }
    }
    assert_eq!(closed, 1);
    assert_eq!(counters(&shop, tee, other).await, (1, 0));
    assert_eq!(counters(&shop, hat, other).await, (0, 0));

    let over = draft(&shop, other, &[(tee, 2), (hat, 2)]).await;
    ship(&shop, over.id).await.unwrap();
    assert_eq!(
        receive(&shop, over.id, accept(&over, 3))
            .await
            .unwrap()
            .status,
        "over_received"
    );
    assert_eq!(counters(&shop, tee, other).await, (4, 0));
    assert_eq!(counters(&shop, hat, other).await, (0, 0));

    // Another store cannot see the transfer.
    let stores = ecom_db::system::list_store_ids(shop.db.pool().conn(), test_dialect(), None, 10)
        .await
        .unwrap();
    let stranger = stores
        .into_iter()
        .find(|s| *s != shop.ctx.store_id())
        .unwrap();
    let mut tx = shop
        .db
        .begin(&TenantContext::new(stranger, "system:test"))
        .await
        .unwrap();
    assert_eq!(
        transfers::show(&tx, over.id).await.unwrap_err().code,
        "not_found"
    );
    let listed = transfers::list(
        &tx,
        "",
        Paging {
            cursor: None,
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert!(listed.data.is_empty());
    assert_eq!(
        transfers::mark_in_transit(&mut tx, over.id)
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
    tx.rollback().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opposing_transfers_keep_lock_order() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let a = shop.variant(Some(100)).await;
    let b = shop.variant(Some(100)).await;
    shop.upsert(a, other, 100).await;
    shop.upsert(b, other, 100).await;
    let mut running = Vec::new();
    for i in 0..6 {
        let (from, to) = if i % 2 == 0 {
            (shop.location, other)
        } else {
            (other, shop.location)
        };
        let mut tx = shop.tx().await;
        let created = transfers::create(
            &mut tx,
            &fields(json!({
                "source_location_id": from,
                "destination_location_id": to,
                "items": [
                    { "variant_id": b, "quantity_shipped": 1 },
                    { "variant_id": a, "quantity_shipped": 1 },
                ],
            })),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let shop = shop.clone();
        running.push(tokio::spawn(async move {
            ship(&shop, created.id).await.unwrap();
            receive(&shop, created.id, ReceiptInput::default())
                .await
                .unwrap();
        }));
    }
    for task in running {
        task.await.unwrap();
    }
    for variant in [a, b] {
        assert_eq!(counters(&shop, variant, shop.location).await, (100, 0));
        assert_eq!(counters(&shop, variant, other).await, (100, 0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recount_and_release_settle_once() {
    let shop = std::sync::Arc::new(Shop::new().await);
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(10)).await;
    let transfer = draft(&shop, other, &[(variant, 4)]).await;
    ship(&shop, transfer.id).await.unwrap();
    let cart = shop.cart(&[variant]).await;
    shop.reserve(cart, &[line(variant, 2)]).await;
    shop.sql(&format!(
        "UPDATE stock_levels SET reserved_count = 0, incoming_count = 0 WHERE store_id = {}",
        shop.store()
    ))
    .await;
    let recount = || {
        let shop = shop.clone();
        tokio::spawn(async move {
            let mut tx = shop.tx().await;
            let changed = admin::recount(&mut tx).await.unwrap();
            tx.commit().await.unwrap();
            changed
        })
    };
    let (a, b) = (recount(), recount());
    assert_eq!(a.await.unwrap() + b.await.unwrap(), 2);
    assert_eq!(shop.level(variant).await.reserved_count, 2);
    assert_eq!(counters(&shop, variant, other).await, (0, 4));

    let tx = shop.tx().await;
    let held = admin::list_reservations(
        &tx,
        None,
        Paging {
            cursor: None,
            limit: 10,
        },
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    let hold = held.data[0].id;
    let running: Vec<_> = (0..3)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move {
                let mut tx = shop.tx().await;
                admin::release_reservation(&mut tx, hold).await.unwrap();
                tx.commit().await.unwrap();
            })
        })
        .collect();
    for task in running {
        task.await.unwrap();
    }
    let level = shop.level(variant).await;
    assert_eq!(level.reserved_count, 0);
    let released = shop
        .moves(level.id)
        .await
        .into_iter()
        .filter(|(k, _)| k == "unreserved")
        .count();
    assert_eq!(released, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expire_reservations_once() {
    let shop = Shop::new().await;
    let store = shop.store();
    shop.sql(&format!(
        "UPDATE stores SET settings = '{{\"reservation_hold_minutes\": 90}}' WHERE id = {store}"
    ))
    .await;
    let variant = shop.variant(Some(20)).await;
    let level = shop.level(variant).await.id;

    let placed = shop.cart(&[variant]).await;
    shop.reserve(placed, &[line(variant, 2)]).await;
    let order = shop.order(placed, &[variant]).await;
    shop.allocate(order, &[line(variant, 2)]).await;
    // An allocation recorded before the ledger existed.
    let legacy = shop.order(shop.cart(&[variant]).await, &[variant]).await;
    shop.sql(&format!(
        "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, order_id, quantity, \
         expires_at, created_at, updated_at) SELECT {}, store_id, {}, id, order_id, 1, {n}, {n}, {n} \
         FROM line_items WHERE store_id = {store} AND order_id = {}",
        id(Uuid::now_v7()),
        id(level),
        id(legacy),
        n = now()
    ))
    .await;
    shop.sql(&format!(
        "UPDATE stock_levels SET allocated_count = allocated_count + 1 WHERE store_id = {store}"
    ))
    .await;

    let stale = shop.cart(&[variant]).await;
    shop.reserve(stale, &[line(variant, 3)]).await;
    let fresh = shop.cart(&[variant]).await;
    shop.reserve(fresh, &[line(variant, 4)]).await;
    let (later, past) = match test_dialect() {
        Dialect::Postgres => (
            "now() + interval '80 minutes'",
            "now() - interval '1 minute'",
        ),
        Dialect::Sqlite => (
            "datetime('now', '+80 minutes')",
            "datetime('now', '-1 minute')",
        ),
    };
    let long = format!(
        "stock_reservations WHERE store_id = {store} AND cart_id IS NOT NULL AND expires_at > {later}"
    );
    assert_eq!(
        shop.count(&long).await,
        2,
        "holds last the store's hold minutes"
    );
    shop.sql(&format!(
        "UPDATE stock_reservations SET expires_at = {past} WHERE store_id = {store} \
         AND (order_id IS NOT NULL OR cart_id = {})",
        id(stale)
    ))
    .await;

    let mut jobs = ecom_jobs::Jobs::new(shop.db.clone());
    jobs.handle(ecom_inventory::EXPIRE_RESERVATIONS, |ctx| async move {
        ecom_inventory::expire_reservations(&ctx.db, ctx.tenant()?)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))
    });
    assert_eq!(jobs.run_once().await.unwrap(), 2);
    let holds = format!("stock_reservations WHERE store_id = {store} AND cart_id IS NOT NULL");
    let allocations =
        format!("stock_reservations WHERE store_id = {store} AND order_id IS NOT NULL");
    assert_eq!(shop.count(&holds).await, 1);
    assert_eq!(
        shop.count(&format!("{holds} AND cart_id = {}", id(fresh)))
            .await,
        1
    );
    assert_eq!(shop.count(&allocations).await, 2);
    let after = shop.level(variant).await;
    assert_eq!((after.reserved_count, after.allocated_count), (4, 3));
    let moves = shop.moves(level).await;
    assert_eq!(moves.last().unwrap(), &("unreserved".to_string(), 3));

    shop.db
        .pool()
        .conn()
        .execute_unprepared(&format!(
            "UPDATE job_schedules SET next_run_at = {} WHERE name = '{}'",
            now(),
            ecom_inventory::EXPIRE_RESERVATIONS
        ))
        .await
        .unwrap();
    assert_eq!(jobs.run_once().await.unwrap(), 2);
    assert_eq!(shop.moves(level).await, moves);
    assert_eq!(shop.level(variant).await.reserved_count, 4);

    shop.sql(&format!(
        "UPDATE stock_reservations SET expires_at = {past} WHERE store_id = {store}"
    ))
    .await;
    let (a, b) = tokio::join!(
        ecom_inventory::expire_reservations(&shop.db, &shop.ctx),
        ecom_inventory::expire_reservations(&shop.db, &shop.ctx)
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(shop.count(&holds).await, 0);
    assert_eq!(shop.count(&allocations).await, 2);
    let after = shop.level(variant).await;
    assert_eq!((after.reserved_count, after.allocated_count), (0, 3));
    assert_eq!(shop.moves(level).await.len(), moves.len() + 1);
}

#[tokio::test]
async fn oversized_receipt_is_refused() {
    let shop = Shop::new().await;
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(5)).await;
    let transfer = draft(&shop, other, &[(variant, 5)]).await;
    ship(&shop, transfer.id).await.unwrap();
    receive(&shop, transfer.id, accept(&transfer, 1))
        .await
        .unwrap();
    let mut huge = accept(&transfer, i32::MAX - 1);
    let entry = &mut huge.items.as_mut().unwrap()[0];
    entry.quantity_rejected = 1;
    entry.rejection_reason = Some("other".into());
    assert_eq!(
        receive(&shop, transfer.id, huge).await.unwrap_err(),
        "quantity_overflow"
    );
    let mut tx = shop.tx().await;
    assert_eq!(admin::recount(&mut tx).await.unwrap(), 0);
    let shown = transfers::show(&tx, transfer.id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((shown.quantity_received, shown.quantity_rejected), (1, 0));
    assert_eq!(counters(&shop, variant, other).await, (1, 4));
}

#[tokio::test]
async fn level_with_incoming_stock_cannot_be_deleted() {
    let shop = Shop::new().await;
    let other = annex(&shop, "Annex").await;
    let variant = shop.variant(Some(20)).await;
    let first = draft(&shop, other, &[(variant, 5)]).await;
    ship(&shop, first.id).await.unwrap();
    let destination = level_at(&shop, variant, other).await.id;
    let mut tx = shop.tx().await;
    assert_eq!(
        admin::delete_level(&mut tx, destination)
            .await
            .unwrap_err()
            .code,
        "incoming_stock"
    );
    tx.rollback().await.unwrap();

    let second = draft(&shop, other, &[(variant, 7)]).await;
    ship(&shop, second.id).await.unwrap();
    receive(&shop, first.id, ReceiptInput::default())
        .await
        .unwrap();
    assert_eq!(counters(&shop, variant, other).await, (5, 7));
    receive(&shop, second.id, ReceiptInput::default())
        .await
        .unwrap();
    let mut tx = shop.tx().await;
    admin::delete_level(&mut tx, destination).await.unwrap();
    tx.commit().await.unwrap();
}

struct StockPlugin {
    location: Uuid,
    on_hand: i64,
}

#[async_trait::async_trait]
impl ecom_kernel::plugins::PluginHost for StockPlugin {
    fn snapshot(&self) -> ecom_kernel::PluginSnapshot {
        ecom_kernel::PluginSnapshot::default()
    }

    async fn providers(&self, contract: &str) -> Vec<ecom_kernel::ProviderInfo> {
        if contract != "inventory" {
            return Vec::new();
        }
        vec![ecom_kernel::ProviderInfo {
            plugin_id: "ecom.inventory".into(),
            key: "internal".into(),
            label: None,
            features: Vec::new(),
            storefront_adapter: None,
            secrets: Vec::new(),
        }]
    }

    async fn invoke_provider(
        &self,
        _tenant: &TenantContext,
        call: ecom_kernel::ProviderCall,
    ) -> Result<Value, ecom_kernel::PluginInvokeError> {
        let variant = call.payload["variant_ids"][0].as_str().unwrap_or_default();
        Ok(json!([{
            "variant_id": variant,
            "stock_location_id": self.location,
            "on_hand": self.on_hand,
            "backorderable": false,
        }]))
    }
}

#[tokio::test]
async fn availability_uses_plugin_stock_rows() {
    let shop = Shop::new().await;
    let variant = shop.variant(Some(5)).await;
    shop.sql(&format!(
        "UPDATE stock_levels SET allocated_count = 3 WHERE store_id = {} AND variant_id = {}",
        shop.store(),
        id(variant)
    ))
    .await;
    let inventory = Inventory::with_plugins(
        shop.db.clone(),
        std::sync::Arc::new(ecom_kernel::Plugins::new(std::sync::Arc::new(StockPlugin {
            location: shop.location,
            on_hand: 11,
        }))),
    );
    let answers = inventory
        .availability(
            &shop.ctx,
            &[ecom_kernel::ports::dto::StockQuery {
                variant_id: variant,
                quantity: 1,
            }],
        )
        .await
        .expect("availability");
    assert_eq!(
        answers[0].available, 8,
        "availability must use the plugin on_hand and still subtract the reserved hold"
    );
    assert_ne!(answers[0].available, 2, "plugin rows were discarded");
    assert_ne!(answers[0].available, 11, "reserved subtraction was dropped");
}
