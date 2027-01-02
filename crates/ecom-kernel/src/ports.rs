//! Cross-domain ports. Domain crates call each other only through these traits.
//! First-slice methods are declared here; implementations stay unimplemented until later plans.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use crate::context::TenantContext;
use crate::tx::Tx;

pub mod dto {
    use uuid::Uuid;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct WorkflowError {
        pub code: &'static str,
        pub message: String,
        /// The request field a validation failure names.
        pub field: Option<&'static str>,
    }

    impl WorkflowError {
        pub fn unimplemented(port: &'static str) -> Self {
            Self {
                code: "port_unimplemented",
                message: format!("{port} is not implemented"),
                field: None,
            }
        }

        pub fn new(code: &'static str, message: impl Into<String>) -> Self {
            Self {
                code,
                message: message.into(),
                field: None,
            }
        }

        pub fn invalid(field: &'static str, message: impl Into<String>) -> Self {
            Self {
                code: "validation_error",
                message: message.into(),
                field: Some(field),
            }
        }
    }

    impl std::fmt::Display for WorkflowError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}: {}", self.code, self.message)
        }
    }

    impl std::error::Error for WorkflowError {}

    #[derive(Clone, Debug)]
    pub struct ChannelInfo {
        pub id: Uuid,
        pub name: String,
        pub code: String,
        pub active: bool,
        pub is_default: bool,
    }

    #[derive(Clone, Debug)]
    pub struct MarketInfo {
        pub id: Uuid,
        pub name: String,
        pub currency: String,
        pub is_default: bool,
        pub tax_inclusive: bool,
        pub default_country_code: String,
        pub return_window_days: Option<i32>,
    }

    #[derive(Clone, Debug)]
    pub struct StoreSnapshot {
        pub store_id: Uuid,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Publishable {
        Product,
        Category,
    }

    #[derive(Clone, Debug)]
    pub struct VariantInfo {
        pub id: Uuid,
        pub product_id: Uuid,
        pub sku: Option<String>,
        pub purchasable: bool,
    }

    #[derive(Clone, Debug)]
    pub struct StockQuery {
        pub variant_id: Uuid,
        pub quantity: i32,
    }

    #[derive(Clone, Debug)]
    pub struct StockAnswer {
        pub variant_id: Uuid,
        pub available: i32,
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct StockCount {
        pub on_hand: i32,
        pub available: i32,
        /// The most available at the default location or any open pickup location.
        pub shopper_available: i32,
    }

    #[derive(Clone, Debug)]
    pub struct StockLine {
        pub variant_id: Uuid,
        pub quantity: i32,
        /// `None` uses the store's default location.
        pub location_id: Option<Uuid>,
    }

    #[derive(Clone, Debug)]
    pub struct LevelInfo {
        pub id: Uuid,
        pub stock_location_id: Uuid,
        pub variant_id: Uuid,
        pub count_on_hand: i32,
        pub allocated_count: i32,
        pub reserved_count: i32,
        pub incoming_count: i32,
        pub backorderable: bool,
    }

    #[derive(Clone, Debug)]
    pub struct LocationInfo {
        pub id: Uuid,
        pub seller_id: Option<Uuid>,
        pub name: String,
        pub kind: String,
        pub is_default: bool,
        pub active: bool,
        pub pickup_enabled: bool,
        pub returns_enabled: bool,
        pub address: LocationAddress,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct LocationAddress {
        pub company: Option<String>,
        pub address1: Option<String>,
        pub address2: Option<String>,
        pub city: Option<String>,
        pub state_code: Option<String>,
        pub state_name: Option<String>,
        pub postal_code: Option<String>,
        pub country_code: Option<String>,
        pub phone: Option<String>,
    }

    /// First-slice stock write. `count_on_hand` replaces the default-location count.
    #[derive(Clone, Debug)]
    pub struct LevelUpsert {
        pub variant_id: Uuid,
        pub location_id: Uuid,
        pub count_on_hand: i32,
    }

    #[derive(Clone, Debug)]
    pub struct PriceRequest {
        pub variant_ids: Vec<Uuid>,
        pub currency: String,
        pub customer_id: Option<Uuid>,
        pub company_id: Option<Uuid>,
        /// Parallel to `variant_ids`. An empty list prices every item at quantity 1.
        pub quantities: Vec<i32>,
    }

    impl PriceRequest {
        pub fn of(variant_ids: Vec<Uuid>, currency: impl Into<String>) -> Self {
            Self {
                variant_ids,
                currency: currency.into(),
                customer_id: None,
                company_id: None,
                quantities: Vec::new(),
            }
        }

        pub fn quantity_at(&self, index: usize) -> i32 {
            self.quantities
                .get(index)
                .copied()
                .unwrap_or(1)
                .max(1)
        }
    }

    /// Decimal amount as a string, matching the money wire format.
    #[derive(Clone, Debug)]
    pub struct PriceQuote {
        pub variant_id: Uuid,
        pub amount: String,
        pub currency: String,
    }

    #[derive(Clone, Debug)]
    pub struct BasePrice {
        pub currency: String,
        pub amount: String,
    }

    #[derive(Clone, Debug)]
    pub struct PurchaseView {
        pub id: Uuid,
        pub currency: String,
        pub email: Option<String>,
        pub company_id: Option<Uuid>,
        /// Lines of this purchase. Empty until a later load fills them.
        pub lines: Vec<LineBody>,
    }

    #[derive(Clone, Debug)]
    pub struct LineBody {
        pub id: Uuid,
        pub variant_id: Uuid,
        pub product_id: Uuid,
        pub quantity: i32,
        pub price: String,
        pub amount: String,
        pub name: String,
        pub sku: Option<String>,
        pub options_text: String,
        /// Seller of the line. `None` is first-party.
        pub seller_id: Option<Uuid>,
    }

    #[derive(Clone, Debug)]
    pub struct Requirement {
        pub code: String,
    }

    #[derive(Clone, Debug)]
    pub struct PlacedOrders {
        pub order_id: Uuid,
        pub order_group_id: Option<Uuid>,
        /// The placed order and any sibling orders. One id for a single-order placement.
        pub order_ids: Vec<Uuid>,
    }

    impl PlacedOrders {
        /// A placement that created one order and no group.
        pub fn one(order_id: Uuid) -> Self {
            Self {
                order_id,
                order_group_id: None,
                order_ids: vec![order_id],
            }
        }
    }

    #[derive(Clone, Debug)]
    pub struct PaymentOutcome {
        pub status: String,
        pub outcome_unknown: bool,
    }

    /// Money to refund from an order's completed payments.
    #[derive(Clone, Debug)]
    pub struct RefundPlan {
        pub order: Uuid,
        /// A positive amount in the order currency.
        pub amount: String,
        /// The tax share of `amount`.
        pub tax: Option<String>,
        /// Refund only this payment; otherwise completed payments are drawn oldest first.
        pub payment: Option<Uuid>,
        pub reason: Option<Uuid>,
        /// The return this refund settles.
        pub return_id: Option<Uuid>,
    }

    /// Store credit issued to settle a return.
    #[derive(Clone, Debug)]
    pub struct RefundCredit {
        pub customer: Uuid,
        pub amount: String,
        pub currency: String,
        pub order: Uuid,
        pub record: Uuid,
    }

    /// An amount in a currency, as a decimal string.
    #[derive(Clone, Debug, Default)]
    pub struct MoneyAmount {
        pub amount: String,
        pub currency: String,
    }

    /// One post-sale tax credit.
    #[derive(Clone, Debug)]
    pub struct PostSaleTax {
        pub line_item_id: Uuid,
        pub return_line_item_id: Uuid,
        pub amount: String,
        pub included: bool,
        pub currency: String,
    }

    #[derive(Clone, Debug, Default)]
    pub struct RefundOutcome {
        pub completed: String,
        pub requested: String,
        pub failed: Vec<Uuid>,
        pub unknown: bool,
    }

    #[derive(Clone, Debug)]
    pub struct MethodOffer {
        pub method: String,
    }

    #[derive(Clone, Debug)]
    pub struct CustomerInfo {
        pub id: Uuid,
        pub email: String,
    }

    #[derive(Clone, Debug, Default)]
    pub struct NewCustomer {
        pub email: String,
        pub first_name: Option<String>,
        pub last_name: Option<String>,
        pub phone: Option<String>,
    }

    /// A customer's completed orders. `total_spent` is a decimal string in the asked currency.
    #[derive(Clone, Debug, Default)]
    pub struct CustomerTotals {
        pub orders_count: i32,
        pub total_spent: String,
        /// Unix seconds.
        pub last_order_completed_at: Option<i64>,
    }

    #[derive(Clone, Debug)]
    pub struct SearchRequest {
        pub query: String,
        pub prices_hidden: bool,
    }

    #[derive(Clone, Debug)]
    pub struct SearchPage {
        pub product_ids: Vec<Uuid>,
    }

    /// One CSV row keyed by schema field. Blank cells are absent.
    #[derive(Clone, Debug, Default)]
    pub struct CsvRow {
        pub fields: std::collections::BTreeMap<String, String>,
    }

    impl CsvRow {
        /// The trimmed value of `field`, or `None` when blank.
        pub fn get(&self, field: &str) -> Option<&str> {
            self.fields.get(field).map(|v| v.trim()).filter(|v| !v.is_empty())
        }

        pub fn require(&self, field: &'static str) -> Result<&str, WorkflowError> {
            self.get(field).ok_or_else(|| WorkflowError::invalid(field, "is required"))
        }
    }

    pub type ProductImportRow = CsvRow;
    pub type CustomerImportRow = CsvRow;

    /// A page of export rows and the cursor of the next page.
    #[derive(Clone, Debug, Default)]
    pub struct ExportPage {
        pub rows: Vec<CsvRow>,
        pub next: Option<Uuid>,
    }

    #[derive(Clone, Debug)]
    pub struct FileMeta {
        pub filename: String,
        pub content_type: String,
    }

    #[derive(Clone, Debug)]
    pub struct FileInfo {
        pub id: Uuid,
        pub filename: String,
        pub content_type: String,
        pub byte_size: u64,
        pub storage_key: String,
    }

    /// Where a tax quote is delivered.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct TaxDestination {
        pub country_code: String,
        pub state_code: Option<String>,
        pub city: String,
        pub postal_code: Option<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TaxRateInfo {
        pub id: Uuid,
        pub name: String,
        /// Decimal fraction, such as `0.0825`.
        pub rate: String,
        pub tax_category_id: Option<Uuid>,
        pub included_in_price: bool,
        pub country_code: String,
        pub state_code: Option<String>,
    }

    #[derive(Clone, Debug)]
    pub struct ProviderRef {
        pub plugin_id: String,
        pub provider: String,
    }

    /// An unsaved delivery quote for one cart.
    #[derive(Clone, Debug, Default)]
    pub struct DeliveryPlan {
        pub fingerprint: String,
        pub parcels: Vec<Parcel>,
        pub undeliverable: Vec<Uuid>,
    }

    #[derive(Clone, Debug)]
    pub struct Parcel {
        pub stock_location_id: Option<Uuid>,
        pub delivery_profile_id: Option<Uuid>,
        pub fulfillment_type: String,
        pub currency: String,
        pub rates: Vec<RateQuote>,
    }

    #[derive(Clone, Debug)]
    pub struct RateQuote {
        pub delivery_method_id: Uuid,
        pub name: String,
        pub cost: String,
        pub estimated_delivery_date: Option<String>,
    }

    #[derive(Clone, Debug)]
    pub struct FulfillmentView {
        pub id: Uuid,
        pub fulfillment_type: String,
        pub currency: String,
        pub cost: String,
        pub selected_delivery_rate_id: Option<Uuid>,
        pub delivery_rates: Vec<DeliveryRateView>,
    }

    #[derive(Clone, Debug, Default)]
    pub struct FulfillmentSummary {
        pub statuses: Vec<String>,
        pub backordered: bool,
    }

    #[derive(Clone, Debug)]
    pub struct OrderState {
        pub status: String,
        pub number: String,
        /// Whether checkout payment is still owed.
        pub unpaid: bool,
        /// Whether captured or gateway-authorized money covers the total.
        pub funds_held: bool,
    }

    #[derive(Clone, Debug)]
    pub struct DeliveryRateView {
        pub id: Uuid,
        pub delivery_method_id: Uuid,
        pub name: String,
        pub cost: String,
        pub selected: bool,
        pub estimated_delivery_date: Option<String>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PurchaseRef {
        Cart(Uuid),
        Order(Uuid),
    }

    /// What promotions are evaluated against.
    #[derive(Clone, Debug)]
    pub struct PromotionPurchase {
        pub owner: PurchaseRef,
        pub currency: String,
        pub lines: Vec<LineBody>,
        pub fulfillments: Vec<FulfillmentView>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AdjustmentTarget {
        Line(Uuid),
        Fulfillment(Uuid),
    }

    /// One promotion discount on a line or fulfillment.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct PromotionDiscount {
        pub promotion_id: Uuid,
        pub promotion_action_id: Uuid,
        pub target: AdjustmentTarget,
        /// `line_item`, `fulfillment`, or `order`.
        pub scope: String,
        pub label: String,
        pub code: Option<String>,
        /// A non-negative magnitude in the purchase currency.
        pub amount: String,
        pub value: Option<String>,
        /// `percent` or `flat`.
        pub value_type: Option<String>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum TaxTarget {
        Line(Uuid),
        Fulfillment(Uuid),
        Fee(Uuid),
    }

    /// One amount a tax provider is asked to tax.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TaxableItem {
        pub target: TaxTarget,
        pub product_id: Option<Uuid>,
        pub sku: Option<String>,
        pub quantity: i32,
        pub amount: String,
        /// A non-negative magnitude taken off `amount`.
        pub discount: String,
        /// `None` uses the store's default category.
        pub tax_category_id: Option<Uuid>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TaxRequest {
        pub owner: PurchaseRef,
        pub currency: String,
        /// `None` uses the store's country.
        pub destination: Option<TaxDestination>,
        pub items: Vec<TaxableItem>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TaxQuote {
        pub target: TaxTarget,
        pub amount: String,
        pub rate: String,
        pub label: String,
        pub included: bool,
        pub pre_tax_amount: String,
        pub taxability_reason: String,
        pub country_code: Option<String>,
        pub state_code: Option<String>,
        pub tax_rate_id: Option<Uuid>,
        pub provider: String,
    }

    /// A stored discount. `amount` is a non-negative magnitude.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DiscountLine {
        pub id: Uuid,
        pub promotion_id: Option<Uuid>,
        pub target: AdjustmentTarget,
        pub label: String,
        pub code: Option<String>,
        pub amount: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FeeLine {
        pub id: Uuid,
        pub label: String,
        pub amount: String,
        pub taxable: bool,
        pub tax_category_id: Option<Uuid>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TaxLine {
        pub id: Uuid,
        pub target: TaxTarget,
        pub name: String,
        pub rate: String,
        pub amount: String,
        pub included: bool,
    }

    /// The discount, fee, and sale tax rows of a purchase.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Adjustments {
        pub discounts: Vec<DiscountLine>,
        pub fees: Vec<FeeLine>,
        pub taxes: Vec<TaxLine>,
    }

    /// A coupon code attached to a purchase, `applied` or `pending`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct AttachedCode {
        pub promotion_id: Uuid,
        pub code: String,
        pub status: String,
    }

    /// An amount drawn from one store credit to pay a purchase.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct StoreCreditDraw {
        pub store_credit: Uuid,
        pub amount: String,
        pub currency: String,
    }

    /// The cart stored value is applied to.
    #[derive(Clone, Debug)]
    pub struct StoredValuePurchase {
        pub cart: Uuid,
        pub total: String,
        pub currency: String,
        pub customer: Option<Uuid>,
    }

    /// The gift card held by a purchase.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HeldGiftCard {
        pub id: Uuid,
        pub code: String,
        pub store_credit: Uuid,
        pub customer: Option<Uuid>,
    }

    /// What copying a purchase needs from its caller.
    #[derive(Clone, Debug, Default)]
    pub struct CopyMaps {
        /// Source line id to copied line id.
        pub lines: std::collections::HashMap<Uuid, Uuid>,
        /// Promotions that produced the source's discounts.
        pub promotions: Vec<Uuid>,
    }

    /// The components of one line's or fulfillment's total, as non-negative magnitudes.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct TargetTotals {
        pub discount_total: String,
        pub fee_total: String,
        pub included_tax_total: String,
        pub additional_tax_total: String,
        pub pre_tax_amount: String,
    }

    /// One email to render and send. `dedupe_key` makes a repeated send a no-op.
    #[derive(Clone, Default)]
    pub struct EmailRequest {
        pub key: String,
        /// `order`, `fulfillment`, or `customer`.
        pub subject_type: &'static str,
        pub subject_id: Uuid,
        /// Recipients; `None` uses the subject's own.
        pub to: Option<Vec<String>>,
        pub locale: Option<String>,
        pub dedupe_key: String,
        pub vars: serde_json::Map<String, serde_json::Value>,
        /// Template variables that are never stored, such as reset links.
        pub secrets: serde_json::Map<String, serde_json::Value>,
        /// Send even when the store turned customer emails off.
        pub force: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum EmailOutcome {
        Sent { message_id: String },
        AlreadySent,
        Skipped(SkipReason),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SkipReason {
        Disabled,
        NoRecipient,
        SubjectGone,
    }

    /// What an email about an order shows. Amounts are decimal strings in `currency`.
    #[derive(Clone, Debug)]
    pub struct OrderEmail {
        pub number: String,
        pub email: Option<String>,
        pub customer_id: Option<Uuid>,
        pub locale: String,
        pub currency: String,
        pub item_total: String,
        pub delivery_total: String,
        pub discount_total: String,
        pub fee_total: String,
        pub additional_tax_total: String,
        pub total: String,
        pub lines: Vec<LineBody>,
    }

    /// What an email about a shipment shows.
    #[derive(Clone, Debug)]
    pub struct FulfillmentEmail {
        pub order_id: Uuid,
        pub number: String,
        pub fulfillment_type: String,
        pub tracking_number: Option<String>,
        pub carrier: Option<String>,
        pub items: Vec<(String, i32)>,
    }

    #[derive(Clone, Debug)]
    pub struct CompanyInfo {
        pub id: Uuid,
        pub name: String,
        pub kind: String,
        pub parent_id: Option<Uuid>,
        pub root_id: Uuid,
        pub depth: i32,
        pub po_number_required: bool,
        pub legal_entity_id: Uuid,
    }

    /// Seller facts other domains read. Status and remittance stay the stored strings.
    #[derive(Clone, Debug)]
    pub struct SellerInfo {
        pub id: Uuid,
        pub name: String,
        pub slug: String,
        pub status: String,
        pub sellable: bool,
        pub tax_remittance: String,
        pub contact_email: Option<String>,
        pub billing_email: Option<String>,
        pub legal_name: Option<String>,
        pub billing_address_id: Option<Uuid>,
        pub logo_file_id: Option<Uuid>,
    }

    /// Lines that belong to one seller, or to the store when `seller_id` is `None`.
    #[derive(Clone, Debug)]
    pub struct SellerPartition {
        pub seller_id: Option<Uuid>,
        pub lines: Vec<Uuid>,
    }

    #[derive(Clone, Debug, Default)]
    pub struct CommissionTotals {
        pub amount: MoneyAmount,
        pub tax: MoneyAmount,
        pub total: MoneyAmount,
    }

    #[derive(Clone, Debug)]
    pub struct PayoutInfo {
        pub id: Uuid,
        pub seller_id: Uuid,
        pub amount: MoneyAmount,
        pub status: String,
    }

    #[derive(Clone, Debug)]
    pub struct InboundPayoutWebhook {
        pub provider: ProviderRef,
        pub events: Vec<PayoutEvent>,
    }

    #[derive(Clone, Debug)]
    pub enum PayoutEvent {
        AccountUpdated {
            external_id: String,
            state: String,
            message: Option<String>,
        },
        PayoutPaid {
            reference: String,
        },
        PayoutFailed {
            reference: String,
            message: String,
        },
    }

    /// Lines and fulfillments moved onto a sibling order.
    #[derive(Clone, Debug, Default)]
    pub struct SplitLines {
        pub lines: Vec<Uuid>,
        pub fulfillments: Vec<Uuid>,
    }

    #[derive(Clone, Debug)]
    pub struct RefundInfo {
        pub id: Uuid,
        pub payment_id: Uuid,
        pub order_id: Option<Uuid>,
        pub amount: MoneyAmount,
        pub tax_amount: MoneyAmount,
        pub status: String,
        pub originator_type: Option<String>,
        pub originator_id: Option<Uuid>,
    }

    /// Who owns a saved address.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AddressOwner {
        None,
        Customer(Uuid),
        Company(Uuid),
        Seller(Uuid),
    }

    /// Address fields a port caller can save. Optional clears use `None`.
    #[derive(Clone, Debug, Default)]
    pub struct AddressInput {
        pub label: Option<String>,
        pub first_name: Option<String>,
        pub last_name: Option<String>,
        pub company: Option<String>,
        pub address1: Option<String>,
        pub address2: Option<String>,
        pub city: String,
        pub postal_code: Option<String>,
        pub country_code: String,
        pub state_code: Option<String>,
        pub state_name: Option<String>,
        pub phone: Option<String>,
        pub is_default_billing: Option<bool>,
        pub is_default_shipping: Option<bool>,
    }

    #[derive(Clone, Debug)]
    pub struct PackageTypeInfo {
        pub id: Uuid,
        pub seller_id: Option<Uuid>,
        pub name: String,
        pub is_default: bool,
    }

    /// Live product counts keyed by stored status.
    pub type SellerProductCounts = std::collections::BTreeMap<String, i64>;
}

use dto::*;

/// Marketplace sellers, commission, and payouts. Left unset until that phase.
#[async_trait::async_trait]
pub trait SellerPort: Send + Sync {
    async fn seller(&self, tx: &Tx, id: Uuid) -> Result<SellerInfo, WorkflowError>;
    async fn sellers(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, SellerInfo>, WorkflowError>;
    async fn selling_sellers(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError>;
    async fn split_by_seller(
        &self,
        tx: &Tx,
        purchase: &PurchaseView,
    ) -> Result<Vec<SellerPartition>, WorkflowError>;
    async fn record_commission(
        &self,
        tx: &mut Tx,
        order: &PurchaseView,
    ) -> Result<CommissionTotals, WorkflowError>;
    async fn commission_totals(
        &self,
        tx: &Tx,
        order: Uuid,
    ) -> Result<CommissionTotals, WorkflowError>;
    async fn start_onboarding(&self, tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError>;
    async fn lock_payout(&self, tx: &mut Tx, id: Uuid) -> Result<PayoutInfo, WorkflowError>;
    async fn payouts(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PayoutInfo>, WorkflowError>;
    /// Applies one parsed payout webhook. The kernel has no workflow context, so this
    /// follows the payment webhook shape: tenant, ports, and the delivery.
    async fn handle_webhook(
        &self,
        ctx: &TenantContext,
        ports: &Ports,
        delivery: InboundPayoutWebhook,
    ) -> Result<(), WorkflowError>;
}

/// Company tree, standing, and purchase checks.
#[async_trait::async_trait]
pub trait CompanyPort: Send + Sync {
    async fn company(&self, tx: &Tx, id: Uuid) -> Result<CompanyInfo, WorkflowError>;
    async fn ancestors(&self, tx: &Tx, id: Uuid) -> Result<Vec<Uuid>, WorkflowError>;
    async fn legal_entity(&self, tx: &Tx, id: Uuid) -> Result<Uuid, WorkflowError>;
    async fn lock_tree(&self, tx: &mut Tx, id: Uuid) -> Result<Uuid, WorkflowError>;
    async fn sole_standing(
        &self,
        tx: &mut Tx,
        customer: Uuid,
    ) -> Result<Option<Uuid>, WorkflowError>;
    async fn purchasable_by(
        &self,
        tx: &mut Tx,
        id: Uuid,
        customer: Uuid,
    ) -> Result<bool, WorkflowError>;
    async fn purchasable_by_read(
        &self,
        tx: &Tx,
        id: Uuid,
        customer: Uuid,
    ) -> Result<bool, WorkflowError>;
    async fn is_member(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError>;
    async fn po_number_required(&self, tx: &Tx, id: Uuid) -> Result<bool, WorkflowError>;
}

#[async_trait::async_trait]
pub trait StorePort: Send + Sync {
    async fn snapshot(&self, store: Uuid) -> Result<Arc<StoreSnapshot>, WorkflowError>;
    async fn channels(&self, tx: &Tx) -> Result<Vec<ChannelInfo>, WorkflowError>;
    async fn channel(&self, tx: &Tx, id: Uuid) -> Result<ChannelInfo, WorkflowError>;
    async fn markets(&self, tx: &Tx) -> Result<Vec<MarketInfo>, WorkflowError>;
    async fn market(&self, tx: &Tx, id: Uuid) -> Result<MarketInfo, WorkflowError>;
}

#[async_trait::async_trait]
pub trait PublicationPort: Send + Sync {
    async fn published_ids(
        &self,
        tx: &Tx,
        channel: Uuid,
        kind: Publishable,
        ids: &[Uuid],
    ) -> Result<HashSet<Uuid>, WorkflowError>;
    async fn publish_on_default_channel(
        &self,
        tx: &mut Tx,
        kind: Publishable,
        id: Uuid,
    ) -> Result<(), WorkflowError>;
}

#[async_trait::async_trait]
pub trait CatalogDomainPort: Send + Sync {
    async fn variants(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, VariantInfo>, WorkflowError>;
    /// Live variants of active products. Says nothing about stock.
    async fn purchasable(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError>;
    /// The variant's options as `Type: Value` pairs.
    async fn options_text(&self, tx: &Tx, variant: Uuid) -> Result<String, WorkflowError>;
    async fn visible_products(
        &self,
        tx: &Tx,
        channel: Uuid,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, WorkflowError>;
    async fn product_variants(
        &self,
        tx: &Tx,
        products: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<VariantInfo>>, WorkflowError>;
    /// The ids among `ids` that name live products.
    async fn live_products(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError> {
        let _ = (tx, ids);
        Err(missing("CatalogDomainPort"))
    }
    /// The tax category of each variant that has one, its own or else its product's.
    async fn tax_categories(&self, tx: &Tx, variants: &[Uuid]) -> Result<HashMap<Uuid, Uuid>, WorkflowError> {
        let _ = (tx, variants);
        Ok(HashMap::new())
    }
    /// Drop references to a tax category being deleted.
    async fn clear_tax_category(&self, tx: &mut Tx, category: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, category);
        Ok(())
    }
    /// Create or update the product and variant one CSV row names, on the caller's transaction.
    async fn import_product(&self, tx: &mut Tx, ports: &Ports, row: ProductImportRow) -> Result<Uuid, WorkflowError> {
        let _ = (tx, ports, row);
        Err(missing("CatalogDomainPort"))
    }
    /// One export row per variant of the products matching `search`.
    async fn export_products(&self, tx: &Tx, ports: &Ports, search: &str, after: Option<Uuid>) -> Result<ExportPage, WorkflowError> {
        let _ = (tx, ports, search, after);
        Err(missing("CatalogDomainPort"))
    }
    /// Live products of each seller, counted by stored status.
    async fn seller_product_counts(
        &self,
        tx: &Tx,
        sellers: &[Uuid],
    ) -> Result<HashMap<Uuid, SellerProductCounts>, WorkflowError> {
        let _ = (tx, sellers);
        Err(missing("CatalogDomainPort"))
    }
    /// Clear a deleted seller from that seller's products and variants.
    async fn release_seller(&self, tx: &mut Tx, seller: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, seller);
        Err(missing("CatalogDomainPort"))
    }
    /// Move a seller product into review.
    async fn propose_product(
        &self,
        tx: &mut Tx,
        id: Uuid,
        reason: &str,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, id, reason);
        Err(missing("CatalogDomainPort"))
    }
    /// Approve a product that is waiting for review.
    async fn approve_product(
        &self,
        tx: &mut Tx,
        id: Uuid,
        note: Option<&str>,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, id, note);
        Err(missing("CatalogDomainPort"))
    }
}

#[async_trait::async_trait]
pub trait InventoryPort: Send + Sync {
    async fn availability(
        &self,
        tenant: &TenantContext,
        items: &[StockQuery],
    ) -> Result<Vec<StockAnswer>, WorkflowError>;
    /// On-hand and available counts per variant, read on the caller's transaction.
    async fn stock(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, StockCount>, WorkflowError>;
    /// Replace every hold `owner` has with `items`.
    async fn reserve(
        &self,
        tx: &mut Tx,
        owner: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError>;
    /// Like `reserve`, but holds only what is free when stock runs short.
    async fn reserve_available(
        &self,
        tx: &mut Tx,
        owner: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError>;
    async fn release(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError>;
    async fn allocate(
        &self,
        tx: &mut Tx,
        order: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError>;
    /// Default location for the store when `seller` is `None`, or for that seller.
    /// `name` is used when the location has to be created.
    async fn ensure_default_location(
        &self,
        tx: &mut Tx,
        seller: Option<Uuid>,
        name: &str,
    ) -> Result<Uuid, WorkflowError>;
    async fn upsert_levels(
        &self,
        tx: &mut Tx,
        rows: &[LevelUpsert],
    ) -> Result<u32, WorkflowError>;
    /// Live stock levels of each variant.
    async fn levels(
        &self,
        _tx: &Tx,
        _variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<dto::LevelInfo>>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    /// Stock rows for the bundled provider. Does not call the plugin host.
    async fn stock_rows(
        &self,
        _tenant: &TenantContext,
        _variants: &[Uuid],
        _location: Option<Uuid>,
    ) -> Result<Vec<dto::LevelInfo>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    /// The store's live stock location with this name, ignoring case.
    async fn store_location_named(&self, tx: &Tx, name: &str) -> Result<Option<dto::LocationInfo>, WorkflowError> {
        let _ = (tx, name);
        Err(missing("InventoryPort"))
    }
    /// The store's own live stock locations.
    async fn store_locations(&self, _tx: &Tx) -> Result<Vec<dto::LocationInfo>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    /// Live stock locations by id.
    async fn locations(
        &self,
        _tx: &Tx,
        _ids: &[Uuid],
    ) -> Result<HashMap<Uuid, dto::LocationInfo>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    /// Take shipped units off hand and release the order's allocation for them.
    async fn ship(
        &self,
        tx: &mut Tx,
        order: Uuid,
        fulfillment: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        let _ = (tx, order, fulfillment, items);
        Err(missing("InventoryPort"))
    }
    /// Release part of the order's allocation.
    async fn deallocate(
        &self,
        tx: &mut Tx,
        order: Uuid,
        fulfillment: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        let _ = (tx, order, fulfillment, items);
        Err(missing("InventoryPort"))
    }
    /// Put returned resellable units back on hand at their location.
    async fn restock(
        &self,
        tx: &mut Tx,
        order: Uuid,
        items: &[StockLine],
        reason: &str,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, order, items, reason);
        Err(missing("InventoryPort"))
    }
    /// Make a deleted seller's locations store-owned.
    async fn release_seller(&self, tx: &mut Tx, seller: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, seller);
        Err(missing("InventoryPort"))
    }
    /// Write the address stored on a stock location.
    async fn set_location_address(
        &self,
        tx: &mut Tx,
        location: Uuid,
        address: &dto::LocationAddress,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, location, address);
        Err(missing("InventoryPort"))
    }
}

#[async_trait::async_trait]
pub trait PricingPort: Send + Sync {
    async fn prices(
        &self,
        tenant: &TenantContext,
        req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>, WorkflowError>;
    /// Persisted prices for the bundled provider. Does not call the plugin host.
    async fn resolve_internal_prices(
        &self,
        tenant: &TenantContext,
        req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        let _ = (tenant, req);
        Err(missing("PricingPort"))
    }
    async fn base_prices(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<BasePrice>>, WorkflowError>;
    /// Resolve prices on the caller's transaction, including a catalog list when one applies.
    async fn resolved_prices(
        &self,
        tx: &Tx,
        req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        let _ = (tx, req);
        Err(missing("PricingPort"))
    }
    /// Refuse a quantity the buyer's catalog does not allow. No catalog is a no-op.
    async fn quantity_allowed(
        &self,
        tx: &Tx,
        req: &PriceRequest,
        variant_id: Uuid,
        quantity: i32,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, req, variant_id, quantity);
        Ok(())
    }
    /// True when a narrowing catalog assortment excludes the product.
    async fn catalog_blocks_product(
        &self,
        tx: &Tx,
        req: &PriceRequest,
        product_id: Uuid,
    ) -> Result<bool, WorkflowError> {
        let _ = (tx, req, product_id);
        Ok(false)
    }
    async fn replace_base_prices(
        &self,
        tx: &mut Tx,
        variant: Uuid,
        prices: &[BasePrice],
    ) -> Result<(), WorkflowError>;
    async fn tax_rates_for(
        &self,
        tenant: &TenantContext,
        dest: &TaxDestination,
        categories: &[Uuid],
    ) -> Result<Vec<TaxRateInfo>, WorkflowError> {
        let _ = (tenant, dest, categories);
        Err(missing("PricingPort"))
    }
    /// Quote tax through the tax provider. Callers hold no transaction.
    async fn taxes(&self, tenant: &TenantContext, request: &TaxRequest) -> Result<Vec<TaxQuote>, WorkflowError> {
        let _ = (tenant, request);
        Err(missing("PricingPort"))
    }
    /// Replace the owner's sale tax lines. The caller has locked the purchase.
    async fn store_taxes(&self, tx: &mut Tx, owner: PurchaseRef, currency: &str, quotes: &[TaxQuote]) -> Result<(), WorkflowError> {
        let _ = (tx, owner, currency, quotes);
        Err(missing("PricingPort"))
    }
    /// The live tax category with this name, ignoring case.
    async fn tax_category_named(&self, tx: &Tx, name: &str) -> Result<Option<Uuid>, WorkflowError> {
        let _ = (tx, name);
        Err(missing("PricingPort"))
    }
    /// Names of the live tax categories by id.
    async fn tax_category_names(&self, tx: &Tx) -> Result<HashMap<Uuid, String>, WorkflowError> {
        let _ = tx;
        Err(missing("PricingPort"))
    }
    /// Refuse an id that names no live tax category and hold the category until commit.
    async fn require_tax_category(&self, tx: &Tx, id: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, id);
        Err(missing("PricingPort"))
    }
    /// Evaluate the purchase's promotions and record which apply. The caller has locked the purchase.
    /// Takes shared locks on the candidate promotions in ascending id order.
    async fn promotions(
        &self,
        tx: &mut Tx,
        purchase: &PromotionPurchase,
    ) -> Result<Vec<PromotionDiscount>, WorkflowError> {
        let _ = (tx, purchase);
        Err(missing("PricingPort"))
    }
    /// Attach the promotion behind `code`. Applying an attached code again changes nothing.
    /// Takes the same shared locks as `promotions`, which may follow in the same transaction.
    /// Apply at most one code per transaction.
    async fn apply_code(
        &self,
        tx: &mut Tx,
        owner: PurchaseRef,
        code: &str,
    ) -> Result<Uuid, WorkflowError> {
        let _ = (tx, owner, code);
        Err(missing("PricingPort"))
    }
    async fn remove_code(
        &self,
        tx: &mut Tx,
        owner: PurchaseRef,
        code: &str,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, owner, code);
        Err(missing("PricingPort"))
    }
    /// Copy the cart's attached promotions, discounts, fees, and tax lines onto the order and
    /// reserve a redemption for each applied promotion and each of `maps.promotions`. Refuses an
    /// exhausted usage limit or a promotion that no longer exists. Run it before payment, in a
    /// transaction that has not called `promotions`, `apply_code`, or `remove_code`.
    async fn copy_purchase(
        &self,
        tx: &mut Tx,
        from: PurchaseRef,
        to: PurchaseRef,
        maps: &CopyMaps,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, from, to, maps);
        Err(missing("PricingPort"))
    }
    /// Replace the owner's promotion discounts. The caller has locked the purchase.
    async fn store_discounts(&self, tx: &mut Tx, owner: PurchaseRef, currency: &str, discounts: &[PromotionDiscount]) -> Result<(), WorkflowError> {
        let _ = (tx, owner, currency, discounts);
        Err(missing("PricingPort"))
    }
    /// Bring the cart's store surcharge in line with the store setting and return its fees.
    async fn fees(&self, tx: &mut Tx, purchase: &PromotionPurchase) -> Result<Vec<FeeLine>, WorkflowError> {
        let _ = (tx, purchase);
        Err(missing("PricingPort"))
    }
    async fn adjustments(&self, tx: &Tx, owner: PurchaseRef) -> Result<Adjustments, WorkflowError> {
        let _ = (tx, owner);
        Ok(Adjustments::default())
    }
    /// The coupon codes attached to the purchase, pending ones included.
    async fn codes(&self, tx: &Tx, owner: PurchaseRef) -> Result<Vec<AttachedCode>, WorkflowError> {
        let _ = (tx, owner);
        Ok(Vec::new())
    }
    /// Whether `promotion` is eligible for `purchase`, whether or not it produced a discount.
    async fn eligible(&self, tx: &Tx, purchase: &PromotionPurchase, promotion: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, purchase, promotion);
        Err(missing("PricingPort"))
    }
    /// Delete the owner's discounts, fees, and tax lines before the owner itself is deleted.
    async fn clear_adjustments(&self, tx: &mut Tx, owner: PurchaseRef) -> Result<(), WorkflowError> {
        let _ = (tx, owner);
        Ok(())
    }
    /// Mark the order's redemptions of `promotions` consumed and drop its other reservations.
    /// A promotion without a reservation is checked against its usage limit first.
    async fn consume(
        &self,
        tx: &mut Tx,
        order: Uuid,
        promotions: &[Uuid],
    ) -> Result<(), WorkflowError> {
        let _ = (tx, order, promotions);
        Err(missing("PricingPort"))
    }
    /// Drop the owner's attached promotions and free its redemptions, reserved ones included.
    async fn release_purchase(&self, tx: &mut Tx, owner: PurchaseRef) -> Result<(), WorkflowError> {
        let _ = (tx, owner);
        Ok(())
    }
    /// Hold the gift card behind `code` for the cart. `None` when no gift card has that code.
    /// Applying the held card again returns the same draw. The caller has locked the cart.
    async fn apply_gift_card(&self, tx: &mut Tx, purchase: &dto::StoredValuePurchase, code: &str, shopper: Option<Uuid>) -> Result<Option<dto::StoreCreditDraw>, WorkflowError> {
        let _ = (tx, purchase, code, shopper);
        Ok(None)
    }
    /// Release the cart's gift card hold when it matches `code`, or any hold when `code` is `None`.
    async fn remove_gift_card(&self, tx: &mut Tx, cart: Uuid, code: Option<&str>) -> Result<bool, WorkflowError> {
        let _ = (tx, cart, code);
        Ok(false)
    }
    /// The cart holding the gift card behind `code`, if any.
    async fn gift_card_holder(&self, tx: &Tx, code: &str) -> Result<Option<Uuid>, WorkflowError> {
        let _ = (tx, code);
        Ok(None)
    }
    /// The gift card held by a cart, its draft, or an order.
    async fn held_gift_card(&self, tx: &Tx, owner: PurchaseRef) -> Result<Option<dto::HeldGiftCard>, WorkflowError> {
        let _ = (tx, owner);
        Ok(None)
    }
    /// Fit the cart's gift card hold to its total. `None` when the cart holds no gift card;
    /// otherwise the draws that now pay for it.
    async fn resize_gift_card(&self, tx: &mut Tx, purchase: &dto::StoredValuePurchase) -> Result<Option<Vec<dto::StoreCreditDraw>>, WorkflowError> {
        let _ = (tx, purchase);
        Ok(None)
    }
    /// The customer's store credit that can pay the cart's total, oldest first.
    async fn plan_store_credit(&self, tx: &mut Tx, purchase: &dto::StoredValuePurchase) -> Result<Vec<dto::StoreCreditDraw>, WorkflowError> {
        let _ = (tx, purchase);
        Err(missing("PricingPort"))
    }
    /// Lock the drawn credits and refuse draws their balances no longer cover.
    async fn check_store_credit(&self, tx: &mut Tx, draws: &[dto::StoreCreditDraw]) -> Result<(), WorkflowError> {
        let _ = (tx, draws);
        Ok(())
    }
    /// Move a discarded draft's gift card hold back to its cart.
    async fn return_gift_card(&self, tx: &mut Tx, draft: Uuid, cart: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, draft, cart);
        Ok(())
    }
    /// Spend store credit on `payment` and return the authorization code. Safe to repeat.
    async fn store_credit_capture(&self, tx: &mut Tx, draw: &dto::StoreCreditDraw, payment: Uuid) -> Result<String, WorkflowError> {
        let _ = (tx, draw, payment);
        Err(missing("PricingPort"))
    }
    /// Give back the store credit `payment` spent. Safe to repeat.
    async fn store_credit_void(&self, tx: &mut Tx, credit: Uuid, payment: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, credit, payment);
        Err(missing("PricingPort"))
    }
    /// Return part of what `payment` spent. Safe to repeat for one refund.
    async fn store_credit_credit(&self, tx: &mut Tx, draw: &dto::StoreCreditDraw, payment: Uuid, refund: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, draw, payment, refund);
        Err(missing("PricingPort"))
    }
    /// Issue store credit that settles a return. Safe to repeat for one return.
    async fn issue_refund_credit(&self, tx: &mut Tx, req: &dto::RefundCredit) -> Result<Uuid, WorkflowError> {
        let _ = (tx, req);
        Err(missing("PricingPort"))
    }
    /// Store credit already issued to settle this order's returns.
    async fn refund_credit_issued(&self, tx: &Tx, order: Uuid) -> Result<dto::MoneyAmount, WorkflowError> {
        let _ = (tx, order);
        Ok(dto::MoneyAmount { amount: "0".into(), currency: String::new() })
    }
    /// Write tax credits for a post-sale record onto `tax_lines`.
    async fn write_post_sale_tax(&self, tx: &mut Tx, order: Uuid, record: Uuid, lines: &[dto::PostSaleTax]) -> Result<(), WorkflowError> {
        let _ = (tx, order, record, lines);
        Ok(())
    }
    /// Drop tax credits written for a canceled post-sale record.
    async fn clear_post_sale_tax(&self, tx: &mut Tx, record: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, record);
        Ok(())
    }
    /// Remove a customer's store credit before the customer is deleted. The caller holds the customer lock.
    async fn remove_customer_records(&self, tx: &mut Tx, customer: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, customer);
        Ok(())
    }
    /// Service tax rate for a destination. `None` means the store default applies.
    async fn service_tax_rate(
        &self,
        tenant: &TenantContext,
        market: Option<Uuid>,
        dest: &TaxDestination,
    ) -> Result<Option<String>, WorkflowError> {
        let _ = (tenant, market, dest);
        Err(missing("PricingPort"))
    }
    /// `service_tax_rate` inside the caller's transaction.
    async fn service_tax_rate_in(
        &self,
        tx: &mut Tx,
        market: Option<Uuid>,
        dest: &TaxDestination,
    ) -> Result<Option<String>, WorkflowError> {
        let _ = (tx, market, dest);
        Err(missing("PricingPort"))
    }
    /// Move a sibling order's adjustments and its share of order-level fees.
    async fn move_adjustments(
        &self,
        tx: &mut Tx,
        from: Uuid,
        to: Uuid,
        lines: &SplitLines,
        share: &str,
    ) -> Result<(), WorkflowError>;
}

#[async_trait::async_trait]
pub trait CartPort: Send + Sync {
    async fn cart(&self, tx: &Tx, id: Uuid) -> Result<PurchaseView, WorkflowError>;
    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Result<PurchaseView, WorkflowError>;
    async fn lock_for_edit(&self, tx: &mut Tx, id: Uuid) -> Result<PurchaseView, WorkflowError>;
    async fn requirements(
        &self,
        tx: &Tx,
        ports: &Ports,
        purchase: &PurchaseView,
        completing: bool,
    ) -> Result<Vec<Requirement>, WorkflowError>;
    /// Run the full cart completion after a payment settled. Callers hold no transaction.
    async fn complete_after_payment(
        &self,
        db: &crate::Db,
        ports: &Ports,
        ctx: &TenantContext,
        id: Uuid,
    ) -> Result<(), WorkflowError>;
    /// Like `complete_after_payment`, but only while `payment` still holds the cart's money.
    /// The payment is checked under the cart lock; otherwise `payment_superseded` is returned.
    async fn complete_with_payment(
        &self,
        db: &crate::Db,
        ports: &Ports,
        ctx: &TenantContext,
        id: Uuid,
        payment: Uuid,
    ) -> Result<(), WorkflowError> {
        let _ = (db, ports, ctx, id, payment);
        Err(missing("CartPort"))
    }
    /// Release the gift card held by `cart` so another purchase or staff can use it.
    /// Fails with `gift_card_held_by_another_order` while the cart is completing or holds a payment.
    async fn release_gift_card(&self, tx: &mut Tx, cart: Uuid, gift_card: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, cart, gift_card);
        Err(missing("CartPort"))
    }
    /// Record that the cart's applied stored value shrank without the shopper asking.
    async fn lose_stored_value(&self, tx: &mut Tx, cart: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, cart);
        Ok(())
    }
    /// Detach a customer's carts, locking them in id order and discarding abandoned drafts.
    /// Fails with `customer_has_orders` while a checkout is live.
    async fn detach_customer(&self, tx: &mut Tx, customer: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, customer);
        Err(missing("CartPort"))
    }
    /// Whether any cart still belongs to the customer.
    async fn has_customer_carts(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, customer);
        Err(missing("CartPort"))
    }
    /// The customers among `customers` with a live checkout.
    async fn live_checkouts(&self, tx: &Tx, customers: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError> {
        let _ = (tx, customers);
        Err(missing("CartPort"))
    }
    /// Recalculate totals the cart owes after an edit. Callers hold no transaction.
    async fn settle_totals(&self, db: &crate::Db, ports: &Ports, ctx: &TenantContext, id: Uuid) -> Result<(), WorkflowError> {
        let _ = (db, ports, ctx, id);
        Ok(())
    }
    /// Requirements other than a missing payment that would stop the cart from checking out
    /// once a payment is applied to it.
    async fn checkout_blockers(&self, tx: &Tx, ports: &Ports, id: Uuid) -> Result<Vec<Requirement>, WorkflowError> {
        let _ = (tx, ports, id);
        Err(missing("CartPort"))
    }
}

#[async_trait::async_trait]
pub trait OrderPort: Send + Sync {
    async fn create_from_cart(
        &self,
        tx: &mut Tx,
        cart: &PurchaseView,
    ) -> Result<PlacedOrders, WorkflowError>;
    async fn for_cart(&self, tx: &Tx, cart: Uuid) -> Result<Option<PlacedOrders>, WorkflowError>;
    /// Recompute the order's payment status from its payments and refunds.
    async fn refresh_payment_status(&self, tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, id);
        Ok(())
    }
    async fn complete(&self, tx: &mut Tx, id: Uuid) -> Result<PlacedOrders, WorkflowError>;
    /// The customer an order belongs to.
    async fn customer_of(&self, tx: &Tx, id: Uuid) -> Result<Option<Uuid>, WorkflowError> {
        let _ = (tx, id);
        Err(missing("OrderPort"))
    }
    /// Whether any order row, drafts included, belongs to the customer.
    async fn has_customer_orders(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, customer);
        Err(missing("OrderPort"))
    }
    /// The customers among `customers` with a placed or canceled order.
    async fn customers_with_orders(&self, tx: &Tx, customers: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError> {
        let _ = (tx, customers);
        Err(missing("OrderPort"))
    }
    async fn customer_totals(&self, tx: &Tx, customer: Uuid, currency: &str) -> Result<CustomerTotals, WorkflowError> {
        let _ = (tx, customer, currency);
        Err(missing("OrderPort"))
    }
    async fn order(&self, tx: &Tx, id: Uuid) -> Result<PurchaseView, WorkflowError>;
    /// The order's state without locking it.
    async fn state(&self, tx: &Tx, id: Uuid) -> Result<dto::OrderState, WorkflowError> {
        let _ = (tx, id);
        Err(missing("OrderPort"))
    }
    /// Lock the order row, which every fulfillment write takes before stock levels.
    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Result<dto::OrderState, WorkflowError> {
        let _ = (tx, id);
        Err(missing("OrderPort"))
    }
    /// Re-sum a placed order's totals from its stored rows. The caller has locked the order.
    async fn resum(&self, tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, ports, id);
        Err(missing("OrderPort"))
    }
    /// The placed order's email content, or `None` when it is gone.
    async fn email_data(&self, tx: &Tx, id: Uuid) -> Result<Option<OrderEmail>, WorkflowError> {
        let _ = (tx, id);
        Err(missing("OrderPort"))
    }
    /// Recompute the order's fulfillment status.
    async fn refresh_status(&self, tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, ports, id);
        Ok(())
    }
}

#[async_trait::async_trait]
pub trait PaymentPort: Send + Sync {
    /// Process owns its transactions, so callers hold none while the provider runs.
    async fn process(
        &self,
        ctx: &TenantContext,
        owner: Uuid,
    ) -> Result<PaymentOutcome, WorkflowError>;
    async fn available_methods(
        &self,
        tenant: &TenantContext,
        purchase: &PurchaseView,
    ) -> Result<Vec<MethodOffer>, WorkflowError>;
    async fn requirements(&self, tx: &Tx, owner: Uuid) -> Result<Vec<Requirement>, WorkflowError>;
    /// Every order holding a processing payment.
    async fn processing_owners(&self, tx: &Tx) -> Result<HashSet<Uuid>, WorkflowError>;
    /// Void the owner's pending offline payments. Gateway payments wait for `settle_cancellation`.
    async fn void_pending(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError>;
    /// Undo capture or void claims that were never sent. The caller holds the order lock.
    async fn release_stale_claims(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, owner);
        Ok(())
    }
    /// Replace the owner's checkout store credit payments with one payment per draw.
    /// The caller has locked the owner.
    async fn set_store_credit(&self, tx: &mut Tx, owner: PurchaseRef, draws: &[dto::StoreCreditDraw]) -> Result<Vec<Uuid>, WorkflowError> {
        let _ = (tx, owner, draws);
        Err(missing("PaymentPort"))
    }
    /// The store credit draws of the owner's live payments.
    async fn store_credit_draws(&self, tx: &Tx, owner: PurchaseRef) -> Result<Vec<dto::StoreCreditDraw>, WorkflowError> {
        let _ = (tx, owner);
        Ok(Vec::new())
    }
    /// Drop checkout payments drawn on `credit`. Locks their carts, so call it before locking the credit.
    async fn invalidate_store_credit_draws(&self, tx: &mut Tx, ports: &Ports, credit: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, ports, credit);
        Ok(())
    }
    /// Void the store credit a draft spent and ready the same draws for another attempt.
    /// The caller holds the draft and payment locks.
    async fn reopen_store_credit(&self, tx: &mut Tx, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, order);
        Ok(())
    }
    /// Bring the order's checkout payment in line with the order total and require full coverage.
    async fn sync_owner(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError>;
    /// Capture the whole payment. Owns its transactions like `process`.
    async fn capture(
        &self,
        ctx: &TenantContext,
        ports: &Ports,
        payment: Uuid,
        amount: Option<&str>,
    ) -> Result<PaymentOutcome, WorkflowError> {
        let _ = (ctx, ports, payment, amount);
        Err(missing("PaymentPort"))
    }
    /// Release the payment. Owns its transactions like `process`.
    async fn void(&self, ctx: &TenantContext, ports: &Ports, payment: Uuid) -> Result<PaymentOutcome, WorkflowError> {
        let _ = (ctx, ports, payment);
        Err(missing("PaymentPort"))
    }
    /// Reserve refunds inside the caller's transaction. `execute_refunds` sends them after commit.
    async fn reserve_refunds(&self, tx: &mut Tx, plan: &dto::RefundPlan) -> Result<Vec<Uuid>, WorkflowError> {
        let _ = (tx, plan);
        Err(missing("PaymentPort"))
    }
    /// Amount still refundable on the order after reserved refunds and issued return credit.
    async fn refund_room(&self, tx: &Tx, order: Uuid) -> Result<dto::MoneyAmount, WorkflowError> {
        let _ = (tx, order);
        Err(missing("PaymentPort"))
    }
    /// Send reserved refunds to their providers. Callers hold no transaction.
    async fn execute_refunds(
        &self,
        ctx: &TenantContext,
        ports: &Ports,
        refunds: &[Uuid],
    ) -> Result<dto::RefundOutcome, WorkflowError> {
        let _ = (ctx, ports, refunds);
        Err(missing("PaymentPort"))
    }
    /// Cancel a closed payment session at its provider. Safe to repeat.
    async fn cancel_session(&self, ctx: &TenantContext, session: Uuid) -> Result<(), WorkflowError> {
        let _ = (ctx, session);
        Err(missing("PaymentPort"))
    }
    /// Give up the session payment held by a draft order that cannot be placed. The caller holds the cart and order locks.
    async fn unapply_session_payment(&self, tx: &mut Tx, order: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, order);
        Ok(false)
    }
    /// Return a session payment that could not be applied to its cart. Safe to repeat.
    async fn return_unapplied(&self, ctx: &TenantContext, payment: Uuid) -> Result<(), WorkflowError> {
        let _ = (ctx, payment);
        Err(missing("PaymentPort"))
    }
    /// Return the cart's session payment after completion refused the cart for good.
    /// The caller holds the cart lock. Returns whether a payment was released.
    async fn release_refused(&self, tx: &mut Tx, cart: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, cart);
        Ok(false)
    }
    /// Complete the carts a recorded inbound webhook paid for. Safe to repeat.
    async fn handle_webhook(&self, ctx: &TenantContext, ports: &Ports, webhook: Uuid) -> Result<(), WorkflowError> {
        let _ = (ctx, ports, webhook);
        Err(missing("PaymentPort"))
    }
    /// Void what a canceled order still holds uncaptured. Safe to repeat.
    async fn settle_cancellation(&self, ctx: &TenantContext, ports: &Ports, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (ctx, ports, order);
        Err(missing("PaymentPort"))
    }
    /// Move group payments onto each sibling order and record that order's share.
    async fn allocate_splits(
        &self,
        tx: &mut Tx,
        group: Uuid,
        orders: &[(Uuid, MoneyAmount)],
    ) -> Result<(), WorkflowError> {
        let _ = (tx, group, orders);
        Err(missing("PaymentPort"))
    }
    /// Provider reference of the order's largest completed payment.
    async fn source_reference(&self, tx: &Tx, order: Uuid) -> Result<Option<String>, WorkflowError> {
        let _ = (tx, order);
        Err(missing("PaymentPort"))
    }
    async fn refund_info(&self, tx: &Tx, refund: Uuid) -> Result<RefundInfo, WorkflowError> {
        let _ = (tx, refund);
        Err(missing("PaymentPort"))
    }
}

/// Job enqueued by order cancellation with `{"order_id": ...}`.
pub const SETTLE_CANCELLATION: &str = "orders.settle_cancellation";
/// Job enqueued with reserved refunds as `{"refund_ids": [...]}`.
pub const EXECUTE_REFUNDS: &str = "payments.execute_refunds";
/// Job enqueued with a closed payment session as `{"session_id": ...}`.
pub const CANCEL_SESSION: &str = "payments.cancel_sessions";
/// Job enqueued with a session payment that could not be applied as `{"payment_id": ...}`.
pub const RETURN_UNAPPLIED: &str = "payments.return_unapplied";
/// Job enqueued with a settled inbound webhook as `{"webhook_id": ...}`.
pub const HANDLE_WEBHOOK: &str = "payments.handle_webhook";
pub const ORDER_PLACED: &str = "order.placed";
/// Job enqueued when a placed order's funds become held as `{"order_id": ...}`.
pub const AUTO_FULFILL: &str = "fulfillment.auto_fulfill";
pub const ORDER_CANCELED: &str = "order.canceled";
pub const FULFILLMENT_FULFILLED: &str = "fulfillment.fulfilled";
/// Emitted once every refund of a return completed. The payload carries `order_id` and
/// optionally `amount`, the refunded total in the order currency.
pub const RETURN_REFUND_COMPLETED: &str = "return.refund_completed";

/// Delivery quotes and the rates chosen on a cart.
#[async_trait::async_trait]
pub trait FulfillmentPort: Send + Sync {
    async fn quote(
        &self,
        tenant: &TenantContext,
        purchase: &PurchaseView,
    ) -> Result<DeliveryPlan, WorkflowError>;
    async fn requirements(
        &self,
        tx: &Tx,
        owner: Uuid,
    ) -> Result<Vec<Requirement>, WorkflowError>;
    async fn finalize(&self, tx: &mut Tx, order: Uuid) -> Result<(), WorkflowError>;
    async fn stock_lines(&self, tx: &Tx, owner: Uuid) -> Result<Vec<StockLine>, WorkflowError>;
    /// Store `plan` on the cart, which the caller has locked, and select `method`'s rate.
    /// Returns the selected rate, or `None` when `method` is unset or no longer offered.
    async fn plan(
        &self,
        tx: &mut Tx,
        cart: Uuid,
        plan: &DeliveryPlan,
        method: Option<Uuid>,
    ) -> Result<Option<DeliveryRateView>, WorkflowError> {
        let _ = (tx, cart, plan, method);
        Err(missing("FulfillmentPort"))
    }
    /// Whether the cart's stored quote no longer matches its contents or the delivery setup.
    async fn is_stale(&self, tx: &Tx, cart: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, cart);
        Ok(false)
    }
    /// The kind of each live delivery profile among `ids`: `shipping` or `digital`.
    async fn delivery_profiles(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, WorkflowError> {
        let _ = (tx, ids);
        Err(missing("FulfillmentPort"))
    }
    /// Fulfill the order's digital fulfillments once it is paid.
    async fn auto_fulfill(&self, tenant: &TenantContext, ports: &Ports, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (tenant, ports, order);
        Ok(())
    }
    /// Email the download links of a fulfilled digital fulfillment.
    async fn send_digital_links(&self, tenant: &TenantContext, ports: &Ports, fulfillment: Uuid) -> Result<(), WorkflowError> {
        let _ = (tenant, ports, fulfillment);
        Ok(())
    }
    /// Refuse a location shoppers cannot pick up from.
    async fn require_pickup_location(&self, tx: &Tx, location: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, location);
        Err(missing("FulfillmentPort"))
    }
    /// Whether `method` is a shipping method.
    async fn ships(&self, tx: &Tx, method: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, method);
        Ok(false)
    }
    /// Where the cart's pickup location is, for tax.
    async fn pickup_destination(&self, tx: &Tx, cart: Uuid) -> Result<Option<TaxDestination>, WorkflowError> {
        let _ = (tx, cart);
        Ok(None)
    }
    /// Whether the cart's stored quote is a complete delivery that a paid cart can keep.
    async fn keeps_quote(&self, tx: &Tx, cart: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, cart);
        Ok(false)
    }
    /// Refuse a method the cart cannot be delivered with.
    async fn require_method(&self, tx: &Tx, cart: Uuid, method: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, cart, method);
        Err(missing("FulfillmentPort"))
    }
    /// Select one of the cart fulfillment's rates. The caller has locked the cart.
    async fn select_rate(
        &self,
        tx: &mut Tx,
        cart: Uuid,
        fulfillment: Uuid,
        rate: Uuid,
    ) -> Result<DeliveryRateView, WorkflowError> {
        let _ = (tx, cart, fulfillment, rate);
        Err(missing("FulfillmentPort"))
    }
    async fn fulfillments(
        &self,
        tx: &Tx,
        owner: Uuid,
    ) -> Result<Vec<FulfillmentView>, WorkflowError> {
        let _ = (tx, owner);
        Ok(Vec::new())
    }
    /// Move the cart's fulfillment onto its new draft order. The caller has locked the cart.
    async fn transfer_owner(&self, tx: &mut Tx, cart: Uuid, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, cart, order);
        Ok(())
    }
    /// Undo `transfer_owner` before a draft order is deleted.
    async fn return_to_cart(&self, tx: &mut Tx, order: Uuid, cart: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, order, cart);
        Ok(())
    }
    /// Cancel the order's unfulfilled fulfillments. The caller releases the order's stock.
    async fn cancel_for_order(&self, tx: &mut Tx, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, order);
        Ok(())
    }
    /// Store the discount, fee, and tax components of an order's fulfillment.
    async fn write_totals(&self, tx: &mut Tx, order: Uuid, fulfillment: Uuid, totals: &TargetTotals) -> Result<(), WorkflowError> {
        let _ = (tx, order, fulfillment, totals);
        Ok(())
    }
    /// The fulfillment's email content, or `None` when it is gone.
    async fn email_data(&self, tx: &Tx, id: Uuid) -> Result<Option<FulfillmentEmail>, WorkflowError> {
        let _ = (tx, id);
        Err(missing("FulfillmentPort"))
    }
    /// The order's fulfillment statuses and whether a live item is backordered.
    async fn status_summary(&self, tx: &Tx, order: Uuid) -> Result<dto::FulfillmentSummary, WorkflowError> {
        let _ = (tx, order);
        Ok(dto::FulfillmentSummary::default())
    }
    /// Record a refund outcome against the return that reserved it.
    async fn refund_settled(&self, tx: &mut Tx, refund: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, refund);
        Ok(())
    }
    /// Move fulfillments with the lines that left the original order.
    async fn split_for_orders(
        &self,
        tx: &mut Tx,
        moves: &[(Uuid, Uuid)],
    ) -> Result<(), WorkflowError> {
        let _ = (tx, moves);
        Err(missing("FulfillmentPort"))
    }
    /// True when the seller has a storefront-visible delivery method.
    async fn seller_has_delivery(&self, tx: &Tx, seller: Uuid) -> Result<bool, WorkflowError> {
        let _ = (tx, seller);
        Err(missing("FulfillmentPort"))
    }
    /// Default package type for the store, or for `seller` when set.
    async fn default_package_type(
        &self,
        tx: &Tx,
        seller: Option<Uuid>,
    ) -> Result<Option<PackageTypeInfo>, WorkflowError> {
        let _ = (tx, seller);
        Err(missing("FulfillmentPort"))
    }
    /// Create the default package type for the store, or for `seller` when set.
    async fn ensure_default_package(
        &self,
        tx: &mut Tx,
        seller: Option<Uuid>,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, seller);
        Err(missing("FulfillmentPort"))
    }
}

#[async_trait::async_trait]
pub trait CustomerPort: Send + Sync {
    async fn customer(&self, tx: &Tx, id: Uuid) -> Result<CustomerInfo, WorkflowError>;
    async fn find_by_email(
        &self,
        tx: &Tx,
        email: &str,
    ) -> Result<Option<CustomerInfo>, WorkflowError>;
    async fn register(&self, tx: &mut Tx, input: NewCustomer) -> Result<Uuid, WorkflowError>;
    /// Lock an active customer's row. Every change to a customer's credentials takes this first.
    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Result<CustomerInfo, WorkflowError> {
        let _ = (tx, id);
        Err(missing("CustomerPort"))
    }
    /// Copy one of `customer`'s saved addresses into an ownerless snapshot.
    async fn snapshot_address(&self, tx: &mut Tx, customer: Uuid, id: Uuid) -> Result<Uuid, WorkflowError> {
        let _ = (tx, customer, id);
        Err(missing("CustomerPort"))
    }
    /// Recompute the order metrics of the customer who placed `order`.
    async fn refresh_metrics(&self, tx: &mut Tx, orders: &dyn OrderPort, order: Uuid) -> Result<(), WorkflowError> {
        let _ = (tx, orders, order);
        Ok(())
    }
    /// Create or update the customer one CSV row names, on the caller's transaction.
    async fn import_customer(&self, tx: &mut Tx, row: CustomerImportRow) -> Result<Uuid, WorkflowError> {
        let _ = (tx, row);
        Err(missing("CustomerPort"))
    }
    /// One export row per customer matching `search`.
    async fn export_customers(&self, tx: &Tx, search: &str, after: Option<Uuid>) -> Result<ExportPage, WorkflowError> {
        let _ = (tx, search, after);
        Err(missing("CustomerPort"))
    }
    /// Save an address for a customer, company, or seller owner.
    async fn save_address(
        &self,
        tx: &mut Tx,
        owner: AddressOwner,
        input: AddressInput,
    ) -> Result<Uuid, WorkflowError> {
        let _ = (tx, owner, input);
        Err(missing("CustomerPort"))
    }
}

#[async_trait::async_trait]
pub trait SearchPort: Send + Sync {
    async fn search(
        &self,
        tenant: &TenantContext,
        req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError>;
    async fn database_search(
        &self,
        tenant: &TenantContext,
        req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError>;
}

#[async_trait::async_trait]
pub trait FilePort: Send + Sync {
    async fn put(
        &self,
        tenant: &TenantContext,
        bytes: &[u8],
        meta: FileMeta,
    ) -> Result<FileInfo, WorkflowError>;
    async fn get_many(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, FileInfo>, WorkflowError>;
    async fn verify(&self, tenant: &TenantContext, id: Uuid) -> Result<FileInfo, WorkflowError>;
    async fn claim(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError>;
    /// Bytes of a live, public, ready image named exactly by `storage_key`.
    async fn open_public(&self, storage_key: &str) -> Result<(FileInfo, Vec<u8>), WorkflowError>;
    /// Store a file that only a signed URL can serve.
    async fn put_private(&self, tenant: &TenantContext, bytes: &[u8], meta: FileMeta) -> Result<FileInfo, WorkflowError> {
        let _ = (tenant, bytes, meta);
        Err(missing("FilePort"))
    }
    /// Mark a live, private, ready file attached.
    async fn claim_private(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let _ = (tx, id);
        Err(missing("FilePort"))
    }
    /// Bytes of a live, private, ready file.
    async fn open_private(&self, tenant: &TenantContext, id: Uuid) -> Result<(FileInfo, Vec<u8>), WorkflowError> {
        let _ = (tenant, id);
        Err(missing("FilePort"))
    }
    /// Start writing a CSV of at most `limit` bytes to disk.
    fn csv_draft(&self, tenant: &TenantContext, limit: u64) -> Result<crate::files::CsvDraft, WorkflowError> {
        let _ = (tenant, limit);
        Err(missing("FilePort"))
    }
    /// Start or continue the named CSV draft of one piece of work, such as an export.
    fn csv_draft_named(&self, tenant: &TenantContext, name: &str, limit: u64) -> Result<crate::files::CsvDraft, WorkflowError> {
        let _ = (tenant, name, limit);
        Err(missing("FilePort"))
    }
    /// Where a named CSV draft is kept.
    fn csv_draft_path(&self, tenant: &TenantContext, name: &str) -> std::path::PathBuf {
        let _ = (tenant, name);
        std::path::PathBuf::new()
    }
    /// CSV uploads never claimed by an import and stored before `before`, in Unix seconds.
    async fn abandoned_csv(&self, tx: &Tx, before: i64) -> Result<Vec<Uuid>, WorkflowError> {
        let _ = (tx, before);
        Err(missing("FilePort"))
    }
    /// Store a finished CSV apart from media files.
    async fn put_csv(&self, tx: &mut Tx, draft: crate::files::CsvDraft, filename: &str, purpose: crate::files::CsvUse) -> Result<FileInfo, WorkflowError> {
        let _ = (tx, draft, filename, purpose);
        Err(missing("FilePort"))
    }
    /// A live CSV file and where its bytes are on disk.
    async fn csv_file(&self, tx: &Tx, id: Uuid) -> Result<(FileInfo, std::path::PathBuf), WorkflowError> {
        let _ = (tx, id);
        Err(missing("FilePort"))
    }
    /// A CSV template stored earlier under `filename`.
    async fn csv_template(&self, tx: &Tx, filename: &str) -> Result<Option<FileInfo>, WorkflowError> {
        let _ = (tx, filename);
        Err(missing("FilePort"))
    }
    /// Mark a live CSV file attached.
    async fn claim_csv(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let _ = (tx, id);
        Err(missing("FilePort"))
    }
    /// Delete a CSV file. The caller unlinks the returned path after commit.
    async fn remove_csv(&self, tx: &mut Tx, id: Uuid) -> Result<std::path::PathBuf, WorkflowError> {
        let _ = (tx, id);
        Err(missing("FilePort"))
    }
    /// Soft-delete a file and return its path so the caller can unlink it after commit.
    async fn remove(&self, tx: &mut Tx, id: Uuid) -> Result<std::path::PathBuf, WorkflowError> {
        let _ = (tx, id);
        Err(missing("FilePort"))
    }
}

#[async_trait::async_trait]
pub trait ProviderBindingPort: Send + Sync {
    async fn validate_config(
        &self,
        tenant: &TenantContext,
        provider: &ProviderRef,
        config: &str,
    ) -> Result<String, WorkflowError>;
    /// The decrypted secret `key` stored for one binding of `provider`.
    async fn binding_secret(
        &self,
        tenant: &TenantContext,
        provider: &ProviderRef,
        owner: Option<&str>,
        key: &str,
    ) -> Result<Option<String>, WorkflowError> {
        let _ = (tenant, provider, owner, key);
        Ok(None)
    }
    /// Use `secrets` to seal and open binding secrets from now on.
    fn use_secrets(&self, secrets: &crate::SecretBox) {
        let _ = secrets;
    }
    /// Seal each secret for the binding `owner`.
    async fn set_secrets(
        &self,
        tx: &mut Tx,
        provider: &ProviderRef,
        owner: &str,
        secrets: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), WorkflowError> {
        let _ = (tx, provider, owner, secrets);
        Err(missing("ProviderBindingPort"))
    }
    /// The stored secret keys of `owner`, each with a masked value.
    async fn masked_secrets(
        &self,
        tx: &Tx,
        provider: &ProviderRef,
        owner: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, WorkflowError> {
        let _ = (tx, provider, owner);
        Err(missing("ProviderBindingPort"))
    }
    /// The inbound webhook endpoint of `owner`, created on first use.
    async fn ensure_webhook(&self, tx: &mut Tx, provider: &ProviderRef, owner: &str) -> Result<Uuid, WorkflowError> {
        let _ = (tx, provider, owner);
        Err(missing("ProviderBindingPort"))
    }
}

#[async_trait::async_trait]
pub trait EmailPort: Send + Sync {
    /// Render and deliver one email outside any transaction, once per `dedupe_key`.
    async fn send(&self, tenant: &TenantContext, req: EmailRequest) -> Result<EmailOutcome, WorkflowError> {
        let _ = (tenant, req);
        Err(missing("EmailPort"))
    }
    /// Send an outbox event's email and keep retrying it until it is sent or given up.
    async fn dispatch(&self, tenant: &TenantContext, event: Uuid, name: &str, payload: &serde_json::Value) -> Result<(), WorkflowError> {
        let _ = (tenant, event, name, payload);
        Err(missing("EmailPort"))
    }
    /// Run a scheduled retry of a dispatched email.
    async fn retry(&self, tenant: &TenantContext, delivery: Uuid, schedule: Option<i32>) -> Result<(), WorkflowError> {
        let _ = (tenant, delivery, schedule);
        Err(missing("EmailPort"))
    }
    /// Whether the email of `dedupe_key` is finished. Fails with `email_in_progress` while it is being sent.
    async fn settled(&self, tx: &Tx, dedupe_key: &str) -> Result<bool, WorkflowError> {
        let _ = (tx, dedupe_key);
        Ok(false)
    }
    /// The sender used when a store has none.
    fn use_sender(&self, from: &str) {
        let _ = from;
    }
}

#[derive(Clone)]
pub struct Ports {
    pub store: Arc<dyn StorePort>,
    pub publication: Arc<dyn PublicationPort>,
    pub catalog_domain: Arc<dyn CatalogDomainPort>,
    pub inventory: Arc<dyn InventoryPort>,
    pub pricing: Arc<dyn PricingPort>,
    pub cart: Arc<dyn CartPort>,
    pub order: Arc<dyn OrderPort>,
    pub payment: Arc<dyn PaymentPort>,
    pub fulfillment: Arc<dyn FulfillmentPort>,
    pub customer: Arc<dyn CustomerPort>,
    pub company: Option<Arc<dyn CompanyPort>>,
    pub seller: Option<Arc<dyn SellerPort>>,
    pub search: Arc<dyn SearchPort>,
    pub file: Arc<dyn FilePort>,
    pub provider_binding: Arc<dyn ProviderBindingPort>,
    pub email: Arc<dyn EmailPort>,
    pub webhooks: Arc<crate::network::WebhookRuntime>,
    /// The pepper that digests tokens minted by jobs.
    pub token_pepper: Arc<std::sync::RwLock<Option<Vec<u8>>>>,
    /// Plugin host seam. Domain crates call this port and never import the host crate.
    pub plugins: Arc<crate::Plugins>,
}

impl Ports {
    /// Registry of unimplemented adapters. Marketplace ports stay unset.
    pub fn unimplemented() -> Self {
        Self {
            store: Arc::new(Unimplemented),
            publication: Arc::new(Unimplemented),
            catalog_domain: Arc::new(Unimplemented),
            inventory: Arc::new(Unimplemented),
            pricing: Arc::new(Unimplemented),
            cart: Arc::new(Unimplemented),
            order: Arc::new(Unimplemented),
            payment: Arc::new(Unimplemented),
            fulfillment: Arc::new(Unimplemented),
            customer: Arc::new(Unimplemented),
            company: None,
            seller: None,
            search: Arc::new(Unimplemented),
            file: Arc::new(Unimplemented),
            provider_binding: Arc::new(Unimplemented),
            email: Arc::new(Unimplemented),
            webhooks: Arc::default(),
            token_pepper: Arc::default(),
            plugins: Arc::new(crate::Plugins::new(Arc::new(crate::EmptyPluginHost))),
        }
    }
}

struct Unimplemented;

fn missing(port: &'static str) -> WorkflowError {
    WorkflowError::unimplemented(port)
}

#[async_trait::async_trait]
impl StorePort for Unimplemented {
    async fn snapshot(&self, _store: Uuid) -> Result<Arc<StoreSnapshot>, WorkflowError> {
        Err(missing("StorePort"))
    }
    async fn channels(&self, _tx: &Tx) -> Result<Vec<ChannelInfo>, WorkflowError> {
        Err(missing("StorePort"))
    }
    async fn channel(&self, _tx: &Tx, _id: Uuid) -> Result<ChannelInfo, WorkflowError> {
        Err(missing("StorePort"))
    }
    async fn markets(&self, _tx: &Tx) -> Result<Vec<MarketInfo>, WorkflowError> {
        Err(missing("StorePort"))
    }
    async fn market(&self, _tx: &Tx, _id: Uuid) -> Result<MarketInfo, WorkflowError> {
        Err(missing("StorePort"))
    }
}

#[async_trait::async_trait]
impl PublicationPort for Unimplemented {
    async fn published_ids(
        &self,
        _tx: &Tx,
        _channel: Uuid,
        _kind: Publishable,
        _ids: &[Uuid],
    ) -> Result<HashSet<Uuid>, WorkflowError> {
        Err(missing("PublicationPort"))
    }
    async fn publish_on_default_channel(
        &self,
        _tx: &mut Tx,
        _kind: Publishable,
        _id: Uuid,
    ) -> Result<(), WorkflowError> {
        Err(missing("PublicationPort"))
    }
}

#[async_trait::async_trait]
impl CatalogDomainPort for Unimplemented {
    async fn variants(
        &self,
        _tx: &Tx,
        _ids: &[Uuid],
    ) -> Result<HashMap<Uuid, VariantInfo>, WorkflowError> {
        Err(missing("CatalogDomainPort"))
    }
    async fn purchasable(&self, _tx: &Tx, _ids: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError> {
        Err(missing("CatalogDomainPort"))
    }
    async fn options_text(&self, _tx: &Tx, _variant: Uuid) -> Result<String, WorkflowError> {
        Err(missing("CatalogDomainPort"))
    }
    async fn visible_products(
        &self,
        _tx: &Tx,
        _channel: Uuid,
        _ids: &[Uuid],
    ) -> Result<Vec<Uuid>, WorkflowError> {
        Err(missing("CatalogDomainPort"))
    }
    async fn product_variants(
        &self,
        _tx: &Tx,
        _products: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<VariantInfo>>, WorkflowError> {
        Err(missing("CatalogDomainPort"))
    }
}

#[async_trait::async_trait]
impl InventoryPort for Unimplemented {
    async fn availability(
        &self,
        _tenant: &TenantContext,
        _items: &[StockQuery],
    ) -> Result<Vec<StockAnswer>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn stock(
        &self,
        _tx: &Tx,
        _variants: &[Uuid],
    ) -> Result<HashMap<Uuid, StockCount>, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn reserve(
        &self,
        _tx: &mut Tx,
        _owner: Uuid,
        _items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn reserve_available(
        &self,
        _tx: &mut Tx,
        _owner: Uuid,
        _items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn release(&self, _tx: &mut Tx, _owner: Uuid) -> Result<(), WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn allocate(
        &self,
        _tx: &mut Tx,
        _order: Uuid,
        _items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn ensure_default_location(
        &self,
        _tx: &mut Tx,
        _seller: Option<Uuid>,
        _name: &str,
    ) -> Result<Uuid, WorkflowError> {
        Err(missing("InventoryPort"))
    }
    async fn upsert_levels(
        &self,
        _tx: &mut Tx,
        _rows: &[LevelUpsert],
    ) -> Result<u32, WorkflowError> {
        Err(missing("InventoryPort"))
    }
}

#[async_trait::async_trait]
impl PricingPort for Unimplemented {
    async fn prices(
        &self,
        _tenant: &TenantContext,
        _req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        Err(missing("PricingPort"))
    }
    async fn base_prices(
        &self,
        _tx: &Tx,
        _variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<BasePrice>>, WorkflowError> {
        Err(missing("PricingPort"))
    }
    async fn replace_base_prices(
        &self,
        _tx: &mut Tx,
        _variant: Uuid,
        _prices: &[BasePrice],
    ) -> Result<(), WorkflowError> {
        Err(missing("PricingPort"))
    }
    async fn move_adjustments(
        &self,
        _tx: &mut Tx,
        _from: Uuid,
        _to: Uuid,
        _lines: &SplitLines,
        _share: &str,
    ) -> Result<(), WorkflowError> {
        Err(missing("PricingPort"))
    }
}

#[async_trait::async_trait]
impl CartPort for Unimplemented {
    async fn cart(&self, _tx: &Tx, _id: Uuid) -> Result<PurchaseView, WorkflowError> {
        Err(missing("CartPort"))
    }
    async fn lock(&self, _tx: &mut Tx, _id: Uuid) -> Result<PurchaseView, WorkflowError> {
        Err(missing("CartPort"))
    }
    async fn lock_for_edit(&self, _tx: &mut Tx, _id: Uuid) -> Result<PurchaseView, WorkflowError> {
        Err(missing("CartPort"))
    }
    async fn requirements(
        &self,
        _tx: &Tx,
        _ports: &Ports,
        _purchase: &PurchaseView,
        _completing: bool,
    ) -> Result<Vec<Requirement>, WorkflowError> {
        Err(missing("CartPort"))
    }
    async fn complete_after_payment(
        &self,
        _db: &crate::Db,
        _ports: &Ports,
        _ctx: &TenantContext,
        _id: Uuid,
    ) -> Result<(), WorkflowError> {
        Err(missing("CartPort"))
    }
}

#[async_trait::async_trait]
impl OrderPort for Unimplemented {
    async fn create_from_cart(
        &self,
        _tx: &mut Tx,
        _cart: &PurchaseView,
    ) -> Result<PlacedOrders, WorkflowError> {
        Err(missing("OrderPort"))
    }
    async fn for_cart(&self, _tx: &Tx, _cart: Uuid) -> Result<Option<PlacedOrders>, WorkflowError> {
        Err(missing("OrderPort"))
    }
    async fn complete(&self, _tx: &mut Tx, _id: Uuid) -> Result<PlacedOrders, WorkflowError> {
        Err(missing("OrderPort"))
    }
    async fn order(&self, _tx: &Tx, _id: Uuid) -> Result<PurchaseView, WorkflowError> {
        Err(missing("OrderPort"))
    }
}

#[async_trait::async_trait]
impl PaymentPort for Unimplemented {
    async fn process(
        &self,
        _ctx: &TenantContext,
        _owner: Uuid,
    ) -> Result<PaymentOutcome, WorkflowError> {
        Err(missing("PaymentPort"))
    }
    async fn available_methods(
        &self,
        _tenant: &TenantContext,
        _purchase: &PurchaseView,
    ) -> Result<Vec<MethodOffer>, WorkflowError> {
        Err(missing("PaymentPort"))
    }
    async fn requirements(
        &self,
        _tx: &Tx,
        _owner: Uuid,
    ) -> Result<Vec<Requirement>, WorkflowError> {
        Err(missing("PaymentPort"))
    }
    async fn processing_owners(&self, _tx: &Tx) -> Result<HashSet<Uuid>, WorkflowError> {
        Err(missing("PaymentPort"))
    }
    async fn void_pending(&self, _tx: &mut Tx, _owner: Uuid) -> Result<(), WorkflowError> {
        Err(missing("PaymentPort"))
    }
    async fn sync_owner(&self, _tx: &mut Tx, _owner: Uuid) -> Result<(), WorkflowError> {
        Err(missing("PaymentPort"))
    }
}

#[async_trait::async_trait]
impl FulfillmentPort for Unimplemented {
    async fn quote(
        &self,
        _tenant: &TenantContext,
        _purchase: &PurchaseView,
    ) -> Result<DeliveryPlan, WorkflowError> {
        Err(missing("FulfillmentPort"))
    }
    async fn requirements(
        &self,
        _tx: &Tx,
        _owner: Uuid,
    ) -> Result<Vec<Requirement>, WorkflowError> {
        Err(missing("FulfillmentPort"))
    }
    async fn finalize(&self, _tx: &mut Tx, _order: Uuid) -> Result<(), WorkflowError> {
        Err(missing("FulfillmentPort"))
    }
    async fn stock_lines(
        &self,
        _tx: &Tx,
        _owner: Uuid,
    ) -> Result<Vec<StockLine>, WorkflowError> {
        Err(missing("FulfillmentPort"))
    }
}

#[async_trait::async_trait]
impl CustomerPort for Unimplemented {
    async fn customer(&self, _tx: &Tx, _id: Uuid) -> Result<CustomerInfo, WorkflowError> {
        Err(missing("CustomerPort"))
    }
    async fn find_by_email(
        &self,
        _tx: &Tx,
        _email: &str,
    ) -> Result<Option<CustomerInfo>, WorkflowError> {
        Err(missing("CustomerPort"))
    }
    async fn register(&self, _tx: &mut Tx, _input: NewCustomer) -> Result<Uuid, WorkflowError> {
        Err(missing("CustomerPort"))
    }
}

#[async_trait::async_trait]
impl SearchPort for Unimplemented {
    async fn search(
        &self,
        _tenant: &TenantContext,
        _req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError> {
        Err(missing("SearchPort"))
    }
    async fn database_search(
        &self,
        _tenant: &TenantContext,
        _req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError> {
        Err(missing("SearchPort"))
    }
}

#[async_trait::async_trait]
impl FilePort for Unimplemented {
    async fn put(
        &self,
        _tenant: &TenantContext,
        _bytes: &[u8],
        _meta: FileMeta,
    ) -> Result<FileInfo, WorkflowError> {
        Err(missing("FilePort"))
    }
    async fn get_many(
        &self,
        _tx: &Tx,
        _ids: &[Uuid],
    ) -> Result<HashMap<Uuid, FileInfo>, WorkflowError> {
        Err(missing("FilePort"))
    }
    async fn verify(&self, _tenant: &TenantContext, _id: Uuid) -> Result<FileInfo, WorkflowError> {
        Err(missing("FilePort"))
    }
    async fn claim(&self, _tx: &mut Tx, _id: Uuid) -> Result<FileInfo, WorkflowError> {
        Err(missing("FilePort"))
    }
    async fn open_public(&self, _storage_key: &str) -> Result<(FileInfo, Vec<u8>), WorkflowError> {
        Err(missing("FilePort"))
    }
}

#[async_trait::async_trait]
impl ProviderBindingPort for Unimplemented {
    async fn validate_config(
        &self,
        _tenant: &TenantContext,
        _provider: &ProviderRef,
        _config: &str,
    ) -> Result<String, WorkflowError> {
        Err(missing("ProviderBindingPort"))
    }
}

impl EmailPort for Unimplemented {}
