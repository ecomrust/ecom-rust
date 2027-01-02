const LIB: &str = include_str!("../src/lib.rs");
const ROUTING: &str = include_str!("../src/routing.rs");

#[test]
fn route_table_is_valid() {
    assert!(
        ROUTING.contains("access: Access"),
        "SurfaceRouter must record Access on every route"
    );
    assert!(
        LIB.contains("state.settings.marketplace"),
        "seller routes mount only when the marketplace flag is on"
    );
    assert!(!LIB.contains("/mcp"), "MCP must stay unmounted");

    let mut registrations = 0usize;
    let mut search_from = 0usize;
    while let Some(rel) = next_registration(&LIB[search_from..]) {
        let start = search_from + rel;
        let chunk = registration_chunk(&LIB[start..]);
        registrations += 1;
        assert!(
            chunk.contains("Access::"),
            "every mounted route must declare Access: {chunk}"
        );
        let surface = current_surface(&LIB[..start]);
        let discovery = chunk.contains("/openapi.json");
        let auth = chunk.contains("/auth");
        if surface == Some("Admin") && !discovery && !auth {
            assert!(
                !chunk.contains("Access::Public"),
                "Admin routes except auth and discovery are not Public: {chunk}"
            );
        }
        if surface == Some("Store") {
            assert!(
                chunk.contains("Access::Public")
                    || chunk.contains("Access::Storefront")
                    || chunk.contains("Access::Purchase")
                    || chunk.contains("Access::Customer"),
                "Store routes must declare Public, Storefront, Purchase, or Customer: {chunk}"
            );
        }
        search_from = start + 4;
    }
    assert!(
        registrations >= 4,
        "expected mounted Store and Admin routes"
    );
    assert!(LIB.contains("Surface::Admin"));
    assert!(LIB.contains("Surface::Store"));
}

fn next_registration(src: &str) -> Option<usize> {
    [".get(", ".head(", ".post(", ".patch(", ".delete("]
        .iter()
        .filter_map(|method| src.find(method))
        .min()
}

#[test]
fn registration_scan_sees_every_method() {
    for method in [".get(", ".head(", ".post(", ".patch(", ".delete("] {
        assert_eq!(
            next_registration(&format!("x{method}")),
            Some(1),
            "{method}"
        );
    }
}

fn registration_chunk(src: &str) -> &str {
    let end = src
        .find(")\n")
        .or_else(|| src.find(");"))
        .unwrap_or(src.len());
    &src[..end]
}

fn current_surface(prefix: &str) -> Option<&'static str> {
    let admin = prefix.rfind("Surface::Admin");
    let store = prefix.rfind("Surface::Store");
    match (admin, store) {
        (Some(a), Some(s)) if a > s => Some("Admin"),
        (Some(_), Some(_)) => Some("Store"),
        (Some(_), None) => Some("Admin"),
        (None, Some(_)) => Some("Store"),
        (None, None) => None,
    }
}

#[test]
fn session_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    let route = |src: &'static str, registration: &str| {
        registration_chunk(&src[src.find(registration).expect(registration)..])
    };
    for registration in [
        ".post(\"/auth/login\"",
        "\"/auth/refresh\"",
        "\"/auth/logout\"",
        "\"/auth/setup\"",
        "\"/auth/setup/countries\"",
    ] {
        assert!(
            route(admin, registration).contains("Access::Public"),
            "{registration}"
        );
    }
    for registration in ["\"/me\"", "\"/dashboard_context\""] {
        assert!(
            route(admin, registration).contains("Access::Authenticated"),
            "{registration}"
        );
    }
    assert!(!LIB[..LIB.find("Surface::Admin").unwrap()].contains("Access::Authenticated"));
    assert!(route(LIB, "\"/store\"").contains("Access::Storefront"));
}

#[test]
fn purchase_detail_routes_declare_their_access() {
    let split = LIB.find("Surface::Admin").unwrap();
    let route = |src: &'static str, registration: &str| {
        registration_chunk(&src[src.find(registration).expect(registration)..])
    };
    let store = &LIB[..split];
    assert!(route(store, "\"/delivery_methods\"").contains("Access::Storefront"));
    assert!(route(store, "\"/carts/{id}/payment_methods\"").contains("Access::Purchase"));
    for method in [".patch(", ".delete("] {
        let registration = format!("{method}\n            \"/carts/{{id}}/items/{{item_id}}\"");
        assert!(
            route(store, &registration).contains("Access::Purchase"),
            "{method}"
        );
    }
    assert!(route(&LIB[split..], "\"/orders/{id}/payments\"").contains("\"read_payments\""));
    assert!(
        route(store, "\"/carts/{id}/fulfillments/{fulfillment_id}\"").contains("Access::Purchase")
    );
    let admin = &LIB[split..];
    assert!(route(admin, "\"/delivery_profiles\"").contains("\"read_products\""));
    assert!(route(admin, "\"/payment_methods\"").contains("\"read_settings\""));
    assert!(route(admin, "\"/payment_providers\"").contains("\"read_settings\""));
    assert!(
        route(admin, ".post(\n            \"/payment_methods\"").contains("\"write_settings\"")
    );
    assert!(
        route(admin, ".patch(\n            \"/payment_methods/{id}\"")
            .contains("\"write_settings\"")
    );
    assert!(
        route(admin, ".delete(\n            \"/payment_methods/{id}\"")
            .contains("\"write_settings\"")
    );
    assert!(
        route(admin, ".get(\n            \"/webhook_endpoints\"").contains("\"read_webhooks\"")
    );
    assert!(
        route(admin, ".post(\n            \"/webhook_endpoints\"").contains("\"write_webhooks\"")
    );
    assert!(
        route(admin, ".get(\n            \"/webhook_endpoints/{id}\"")
            .contains("\"read_webhooks\"")
    );
    assert!(
        route(admin, ".patch(\n            \"/webhook_endpoints/{id}\"")
            .contains("\"write_webhooks\"")
    );
    assert!(
        route(admin, ".delete(\n            \"/webhook_endpoints/{id}\"")
            .contains("\"write_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/webhook_endpoints/{id}/enable\""
        )
        .contains("\"write_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/webhook_endpoints/{id}/disable\""
        )
        .contains("\"write_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/webhook_endpoints/{id}/rotate_secret\""
        )
        .contains("\"write_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/webhook_endpoints/{id}/send_test\""
        )
        .contains("\"write_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".get(\n            \"/webhook_endpoints/{id}/deliveries\""
        )
        .contains("\"read_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".get(\n            \"/webhook_endpoints/{id}/deliveries/{delivery_id}\""
        )
        .contains("\"read_webhooks\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/webhook_endpoints/{id}/deliveries/{delivery_id}/redeliver\""
        )
        .contains("\"write_webhooks\"")
    );
    assert!(route(admin, ".get(\n            \"/imports\"").contains("\"write_customers\""));
    assert!(route(admin, ".post(\n            \"/imports\"").contains("\"write_customers\""));
    assert!(
        route(admin, ".post(\n            \"/imports/upload\"").contains("\"write_customers\"")
    );
    assert!(
        route(admin, ".get(\n            \"/imports/template\"").contains("\"write_customers\"")
    );
    assert!(route(admin, ".get(\n            \"/imports/{id}\"").contains("\"write_customers\""));
    assert!(
        route(admin, ".delete(\n            \"/imports/{id}\"").contains("\"write_customers\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/imports/{id}/complete_mapping\""
        )
        .contains("\"write_customers\"")
    );
    assert!(
        route(admin, ".get(\n            \"/imports/{id}/rows\"").contains("\"write_customers\"")
    );
    assert!(
        route(
            admin,
            ".post(\n            \"/imports/{id}/retry_failed_rows\""
        )
        .contains("\"write_customers\"")
    );
    assert!(route(admin, ".get(\n            \"/exports\"").contains("\"read_customers\""));
    assert!(route(admin, ".post(\n            \"/exports\"").contains("\"read_customers\""));
    assert!(route(admin, ".get(\n            \"/exports/{id}\"").contains("\"read_customers\""));
    assert!(route(admin, ".delete(\n            \"/exports/{id}\"").contains("\"read_customers\""));
    assert!(route(admin, ".get(\n            \"/customers\"").contains("\"read_customers\""));
    assert!(route(admin, ".post(\n            \"/customers\"").contains("\"write_customers\""));
    assert!(route(admin, ".get(\n            \"/customers/{id}\"").contains("\"read_customers\""));
    assert!(
        route(admin, ".patch(\n            \"/customers/{id}\"").contains("\"write_customers\"")
    );
    assert!(
        route(admin, ".delete(\n            \"/customers/{id}\"").contains("\"write_customers\"")
    );
    assert!(
        route(admin, ".get(\n            \"/customers/{id}/addresses\"")
            .contains("\"read_customers\"")
    );
    assert!(
        route(admin, ".post(\n            \"/customers/{id}/addresses\"")
            .contains("\"write_customers\"")
    );
    assert!(
        route(
            admin,
            ".get(\n            \"/customers/{id}/addresses/{address_id}\""
        )
        .contains("\"read_customers\"")
    );
    assert!(
        route(
            admin,
            ".patch(\n            \"/customers/{id}/addresses/{address_id}\""
        )
        .contains("\"write_customers\"")
    );
    assert!(
        route(
            admin,
            ".delete(\n            \"/customers/{id}/addresses/{address_id}\""
        )
        .contains("\"write_customers\"")
    );
    assert!(route(admin, "\"/delivery_methods\"").contains("\"read_delivery_methods\""));
    assert!(route(store, "\"/customers/me\"").contains("Access::Customer"));
    assert!(route(store, "\"/customers/me/orders\"").contains("Access::Customer"));
    assert!(
        route(admin, ".post(\n            \"/delivery_methods\"")
            .contains("\"write_delivery_methods\"")
    );
    assert!(route(admin, ".post(\n            \"/delivery_zones\"").contains("\"write_settings\""));
}

#[test]
fn pipeline_keeps_its_order() {
    let src = include_str!("../src/middleware.rs");
    let mut from = src.find("async fn run(").unwrap();
    for step in [
        "authenticate(",
        "resolve_tenant(",
        "plugin_snapshot(",
        "rate_limit(",
        "load_permissions(",
        "locale_context(",
        "authorize(",
        "crate::idempotency::claim(",
    ] {
        from += src[from..].find(step).expect(step);
    }
}

#[test]
fn inventory_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (method, path, key) in [
        (".get(", "/variants", "read_products"),
        (".get(", "/stock_locations", "read_stock"),
        (".post(", "/stock_locations", "write_settings"),
        (".get(", "/stock_locations/{id}", "read_stock"),
        (".patch(", "/stock_locations/{id}", "write_settings"),
        (".delete(", "/stock_locations/{id}", "write_settings"),
        (".get(", "/stock_levels", "read_stock"),
        (".post(", "/stock_levels/bulk_upsert", "write_stock"),
        (".get(", "/stock_levels/{id}", "read_stock"),
        (".patch(", "/stock_levels/{id}", "write_stock"),
        (".delete(", "/stock_levels/{id}", "write_stock"),
        (".get(", "/stock_movements", "read_stock"),
        (".get(", "/stock_reservations", "read_stock"),
        (".post(", "/stock_levels/recount", "write_stock"),
        (".delete(", "/stock_reservations/{id}", "write_stock"),
        (".get(", "/stock_transfers", "read_stock"),
        (".post(", "/stock_transfers", "write_stock"),
        (".get(", "/stock_transfers/{id}", "read_stock"),
        (".patch(", "/stock_transfers/{id}", "write_stock"),
        (".delete(", "/stock_transfers/{id}", "write_stock"),
        (
            ".post(",
            "/stock_transfers/{id}/mark_in_transit",
            "write_stock",
        ),
        (
            ".post(",
            "/stock_transfers/{id}/stock_receipts",
            "write_stock",
        ),
        (".post(", "/stock_transfers/{id}/close", "write_stock"),
        (".post(", "/stock_transfers/{id}/cancel", "write_stock"),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
        assert!(chunk.contains(&format!("\"{key}\"")), "{registration}");
    }
    assert!(!admin.contains(".patch(\n            \"/stock_movements"));
    assert!(!admin.contains(".delete(\n            \"/stock_movements"));
}

#[test]
fn pricing_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (method, path, key) in [
        (".get(", "/prices", "read_products"),
        (".post(", "/prices/bulk_upsert", "write_products"),
        (".get(", "/promotions", "read_promotions"),
        (".post(", "/promotions", "write_promotions"),
        (".get(", "/promotions/{id}", "read_promotions"),
        (".patch(", "/promotions/{id}", "write_promotions"),
        (".delete(", "/promotions/{id}", "write_promotions"),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
        assert!(chunk.contains(&format!("\"{key}\"")), "{registration}");
    }
}

#[test]
fn fulfillment_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (method, path, key) in [
        (".get(", "/orders/{id}/fulfillments", "read_fulfillments"),
        (
            ".post(",
            "/orders/{id}/fulfillments/{fulfillment_id}/fulfill",
            "write_fulfillments",
        ),
        (
            ".patch(",
            "/orders/{id}/fulfillments/{fulfillment_id}",
            "write_fulfillments",
        ),
        (
            ".post(",
            "/orders/{id}/fulfillments/{fulfillment_id}/mark_delivered",
            "write_fulfillments",
        ),
        (
            ".post(",
            "/orders/{id}/fulfillments/{fulfillment_id}/cancel",
            "write_fulfillments",
        ),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
        assert!(chunk.contains(&format!("\"{key}\"")), "{registration}");
    }
}

#[test]
fn payment_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (method, path, key) in [
        (
            ".post(",
            "/orders/{id}/payments/{payment_id}/capture",
            "write_payments",
        ),
        (
            ".post(",
            "/orders/{id}/payments/{payment_id}/void",
            "write_payments",
        ),
        (".get(", "/orders/{id}/refunds", "read_refunds"),
        (".post(", "/orders/{id}/refunds", "write_refunds"),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
        assert!(chunk.contains(&format!("\"{key}\"")), "{registration}");
    }
}

#[test]
fn tax_and_fee_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (list, item, key) in [
        ("/tax_categories", "/tax_categories/{id}", "settings"),
        ("/tax_rates", "/tax_rates/{id}", "settings"),
        ("/orders/{id}/fees", "/orders/{id}/fees/{fee_id}", "orders"),
    ] {
        for (method, path, mode) in [
            (".get(", list, "read"),
            (".post(", list, "write"),
            (".get(", item, "read"),
            (".patch(", item, "write"),
            (".delete(", item, "write"),
        ] {
            let registration = format!("{method}\n            \"{path}\"");
            let chunk =
                registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
            assert!(
                chunk.contains(&format!("\"{mode}_{key}\"")),
                "{registration}"
            );
        }
    }
    let store = &LIB[..LIB.find("Surface::Admin").unwrap()];
    for (method, path) in [
        (".post(", "/carts/{id}/discount_codes"),
        (".delete(", "/carts/{id}/discount_codes/{code}"),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&store[store.find(&registration).expect(&registration)..]);
        assert!(chunk.contains("Access::Purchase"), "{registration}");
    }
}

#[test]
fn loyalty_routes_declare_their_access() {
    let admin = &LIB[LIB.find("Surface::Admin").unwrap()..];
    for (method, path, key) in [
        (".get(", "/gift_cards", "read_gift_cards"),
        (".post(", "/gift_cards", "write_gift_cards"),
        (".get(", "/gift_cards/{id}", "read_gift_cards"),
        (".patch(", "/gift_cards/{id}", "write_gift_cards"),
        (".post(", "/gift_cards/{id}/cancel", "write_gift_cards"),
        (".delete(", "/gift_cards/{id}", "write_gift_cards"),
        (".get(", "/store_credits", "read_store_credits"),
        (
            ".get(",
            "/customers/{id}/store_credits",
            "read_store_credits",
        ),
        (
            ".post(",
            "/customers/{id}/store_credits",
            "write_store_credits",
        ),
        (
            ".delete(",
            "/customers/{id}/store_credits/{credit_id}",
            "write_store_credits",
        ),
    ] {
        let registration = format!("{method}\n            \"{path}\"");
        let chunk = registration_chunk(&admin[admin.find(&registration).expect(&registration)..]);
        assert!(chunk.contains(&format!("\"{key}\"")), "{registration}");
    }
}

#[tokio::test]
async fn seller_auth_routes_follow_the_marketplace_flag() {
    use ecom_api::{AppState, ServerSettings, build_router};
    use ecom_identity::AuthKeys;
    use ecom_kernel::Db;
    use ecom_test_support::TestDb;
    use tower::ServiceExt;

    async fn post_status(app: axum::Router, uri: &str) -> u16 {
        app.oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
        .as_u16()
    }

    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let off = build_router(AppState::foundation(db.clone(), keys.clone()));
    assert_eq!(post_status(off, "/api/v1/seller/auth/login").await, 404);

    let state = AppState::foundation(db, keys);
    let settings = ServerSettings {
        marketplace: true,
        ..(*state.settings).clone()
    };
    let on = build_router(state.with_settings(settings));
    let login = post_status(on.clone(), "/api/v1/seller/auth/login").await;
    assert_ne!(
        login, 404,
        "seller login should mount when marketplace is on"
    );
    let catalog = on
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/seller/products")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(catalog.status(), 404);
}
