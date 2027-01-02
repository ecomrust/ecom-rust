use std::sync::Arc;

use ecom_kernel::{Db, Plugins, Ports};

/// The one commerce port list shared by the running server and API tests.
pub fn commerce_ports(db: Db, plugins: Arc<Plugins>) -> Ports {
    let mut ports = Ports::unimplemented();
    let files_root = std::env::var("ECOM_FILES_ROOT").unwrap_or_else(|_| "var/files".into());
    ports.store = Arc::new(ecom_stores::Stores);
    ports.publication = Arc::new(ecom_stores::Stores);
    ports.catalog_domain = Arc::new(ecom_catalog::Catalog);
    ports.inventory = Arc::new(ecom_inventory::Inventory::with_plugins(
        db.clone(),
        plugins.clone(),
    ));
    ports.pricing = Arc::new(ecom_pricing::Pricing::new(db.clone(), plugins.clone()));
    ports.order = Arc::new(ecom_orders::Orders);
    ports.fulfillment = Arc::new(ecom_fulfillment::Fulfillment::new(
        db.clone(),
        plugins.clone(),
    ));
    ports.payment = Arc::new(
        ecom_payments::Payments::new(db.clone(), plugins.clone())
            .with_pricing(ports.pricing.clone()),
    );
    ports.cart = Arc::new(ecom_checkout::Checkout {
        fulfillment: ports.fulfillment.clone(),
        pricing: ports.pricing.clone(),
        payment: ports.payment.clone(),
    });
    ports.customer = Arc::new(ecom_customers::Customers {
        stores: ports.store.clone(),
    });
    ports.company = Some(Arc::new(ecom_customers::companies::Companies));
    ports.email = Arc::new(ecom_platform::email::Email::new(
        db.clone(),
        plugins.clone(),
        ports.order.clone(),
        ports.fulfillment.clone(),
        ports.customer.clone(),
    ));
    ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files_root));
    ports.provider_binding = Arc::new(ecom_payments::bindings::Bindings::new(db.clone()));
    ports.search = Arc::new(ecom_platform::DatabaseSearch::with_plugins(
        db,
        plugins.clone(),
    ));
    ports.plugins = plugins.clone();
    ports
}

/// Attach the marketplace seller port. Call only when `features.marketplace` is on.
pub fn enable_marketplace(ports: &mut Ports) {
    ports.seller = Some(Arc::new(ecom_marketplace::Marketplace));
}
