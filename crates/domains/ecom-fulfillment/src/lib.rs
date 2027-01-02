//! Delivery setup and the rates quoted for carts.

mod calculator;
mod config;
mod digital;
mod fulfill;
mod packages;
mod pickup;
mod quoting;
mod returns;
mod sql;

pub use returns::*;

use std::sync::Arc;

use ecom_kernel::ports::FulfillmentPort;
use ecom_kernel::ports::dto::{
    DeliveryPlan, DeliveryRateView, FulfillmentSummary, FulfillmentView, PurchaseView, Requirement,
    StockLine,
};
use ecom_kernel::{Db, Plugins, TenantContext, Tx};
use uuid::Uuid;

pub use config::*;
pub use digital::*;
pub use fulfill::*;
pub use pickup::*;
use sql::Result;

#[derive(Clone)]
pub struct Fulfillment {
    db: Db,
    plugins: Arc<Plugins>,
}

impl Fulfillment {
    pub fn new(db: Db, plugins: Arc<Plugins>) -> Self {
        Self { db, plugins }
    }
}

#[async_trait::async_trait]
impl FulfillmentPort for Fulfillment {
    async fn quote(&self, tenant: &TenantContext, purchase: &PurchaseView) -> Result<DeliveryPlan> {
        quoting::quote(self, tenant, purchase).await
    }

    async fn requirements(&self, tx: &Tx, owner: Uuid) -> Result<Vec<Requirement>> {
        quoting::requirements(tx, owner).await
    }

    async fn finalize(&self, tx: &mut Tx, order: Uuid) -> Result<()> {
        fulfill::finalize(tx, order).await
    }

    async fn stock_lines(&self, tx: &Tx, owner: Uuid) -> Result<Vec<StockLine>> {
        quoting::stock_lines(tx, owner).await
    }

    async fn plan(
        &self,
        tx: &mut Tx,
        cart: Uuid,
        plan: &DeliveryPlan,
        method: Option<Uuid>,
    ) -> Result<Option<DeliveryRateView>> {
        quoting::plan(tx, cart, plan, method).await
    }

    async fn is_stale(&self, tx: &Tx, cart: Uuid) -> Result<bool> {
        quoting::is_stale(tx, cart).await
    }

    async fn delivery_profiles(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, String>> {
        digital::profile_kinds(tx, ids).await
    }

    async fn auto_fulfill(
        &self,
        tenant: &TenantContext,
        ports: &ecom_kernel::Ports,
        order: Uuid,
    ) -> Result<()> {
        digital::auto_fulfill(self, tenant, ports, order).await
    }

    async fn send_digital_links(
        &self,
        tenant: &TenantContext,
        ports: &ecom_kernel::Ports,
        fulfillment: Uuid,
    ) -> Result<()> {
        digital::send_links(self, tenant, ports, fulfillment).await
    }

    async fn require_pickup_location(&self, tx: &Tx, location: Uuid) -> Result<()> {
        pickup::require_location(tx, location).await
    }

    async fn ships(&self, tx: &Tx, method: Uuid) -> Result<bool> {
        Ok(config::storefront_methods(tx, Some("shipping"))
            .await?
            .iter()
            .any(|m| m.id == method))
    }

    async fn pickup_destination(
        &self,
        tx: &Tx,
        cart: Uuid,
    ) -> Result<Option<ecom_kernel::ports::dto::TaxDestination>> {
        pickup::tax_destination(tx, cart).await
    }

    async fn keeps_quote(&self, tx: &Tx, cart: Uuid) -> Result<bool> {
        quoting::keeps_quote(tx, cart).await
    }

    async fn require_method(&self, tx: &Tx, cart: Uuid, method: Uuid) -> Result<()> {
        quoting::require_method(tx, cart, method).await
    }

    async fn select_rate(
        &self,
        tx: &mut Tx,
        cart: Uuid,
        fulfillment: Uuid,
        rate: Uuid,
    ) -> Result<DeliveryRateView> {
        quoting::select_rate(tx, cart, fulfillment, rate).await
    }

    async fn fulfillments(&self, tx: &Tx, owner: Uuid) -> Result<Vec<FulfillmentView>> {
        quoting::fulfillments(tx, owner).await
    }

    async fn transfer_owner(&self, tx: &mut Tx, cart: Uuid, order: Uuid) -> Result<()> {
        fulfill::transfer_owner(tx, cart, order).await
    }

    async fn return_to_cart(&self, tx: &mut Tx, order: Uuid, cart: Uuid) -> Result<()> {
        fulfill::return_to_cart(tx, order, cart).await
    }

    async fn cancel_for_order(&self, tx: &mut Tx, order: Uuid) -> Result<()> {
        fulfill::cancel_for_order(tx, order).await
    }

    async fn write_totals(
        &self,
        tx: &mut Tx,
        order: Uuid,
        fulfillment: Uuid,
        totals: &ecom_kernel::ports::dto::TargetTotals,
    ) -> Result<()> {
        fulfill::write_totals(tx, order, fulfillment, totals).await
    }

    async fn email_data(
        &self,
        tx: &Tx,
        id: Uuid,
    ) -> Result<Option<ecom_kernel::ports::dto::FulfillmentEmail>> {
        fulfill::email_data(tx, id).await
    }

    async fn status_summary(&self, tx: &Tx, order: Uuid) -> Result<FulfillmentSummary> {
        fulfill::status_summary(tx, order).await
    }

    async fn refund_settled(&self, tx: &mut Tx, refund: Uuid) -> Result<()> {
        returns::refund_settled(tx, refund).await
    }

    async fn seller_has_delivery(&self, tx: &Tx, _seller: Uuid) -> Result<bool> {
        let row = sql::one(
            tx,
            "SELECT id FROM delivery_methods WHERE store_id = $1 AND active = $2 AND storefront_visible = $3 AND deleted_at IS NULL LIMIT 1",
            vec![true.into(), true.into()],
        )
        .await?;
        Ok(row.is_some())
    }

    async fn default_package_type(
        &self,
        tx: &Tx,
        seller: Option<Uuid>,
    ) -> Result<Option<ecom_kernel::ports::dto::PackageTypeInfo>> {
        packages::default_package_type(tx, seller).await
    }

    async fn ensure_default_package(&self, tx: &mut Tx, seller: Option<Uuid>) -> Result<()> {
        packages::ensure_default_package(tx, seller).await
    }
}
