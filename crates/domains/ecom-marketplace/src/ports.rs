use std::collections::{HashMap, HashSet};

use ecom_kernel::TenantContext;
use ecom_kernel::Tx;
use ecom_kernel::ports::SellerPort;
use ecom_kernel::ports::dto::{
    CommissionTotals, InboundPayoutWebhook, MoneyAmount, PayoutInfo, PurchaseView, SellerInfo,
    SellerPartition, WorkflowError,
};
use uuid::Uuid;

use crate::sellers::{get, start_onboarding};
use crate::sql::{self, args};

#[derive(Clone, Copy, Debug, Default)]
pub struct Marketplace;

async fn holiday_active(tx: &Tx, id: Uuid) -> Result<bool, WorkflowError> {
    let row = sql::one(
        tx,
        "SELECT id FROM sellers WHERE store_id = $1 AND id = $2 AND holiday_mode_until IS NOT NULL AND holiday_mode_until > now()",
        args![id],
    )
    .await?;
    Ok(row.is_some())
}

fn info(seller: crate::Seller, holiday: bool) -> SellerInfo {
    let sellable = seller.status == "approved" && !holiday;
    SellerInfo {
        id: seller.id,
        name: seller.name,
        slug: seller.slug,
        status: seller.status,
        sellable,
        tax_remittance: seller.tax_remittance,
        contact_email: seller.contact_email,
        billing_email: seller.billing_email,
        legal_name: seller.legal_name,
        billing_address_id: seller.billing_address_id,
        logo_file_id: seller.logo_file_id,
    }
}

#[async_trait::async_trait]
impl SellerPort for Marketplace {
    async fn seller(&self, tx: &Tx, id: Uuid) -> Result<SellerInfo, WorkflowError> {
        let seller = get(tx, id, true).await?;
        Ok(info(seller, holiday_active(tx, id).await?))
    }

    async fn sellers(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, SellerInfo>, WorkflowError> {
        let mut out = HashMap::new();
        for id in ids {
            if let Ok(seller) = get(tx, *id, true).await {
                out.insert(*id, info(seller, holiday_active(tx, *id).await?));
            }
        }
        Ok(out)
    }

    async fn selling_sellers(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashSet<Uuid>, WorkflowError> {
        let mut out = HashSet::new();
        for id in ids {
            if let Ok(seller) = get(tx, *id, false).await
                && seller.status == "approved"
                && !holiday_active(tx, *id).await?
            {
                out.insert(*id);
            }
        }
        Ok(out)
    }

    async fn split_by_seller(
        &self,
        _tx: &Tx,
        purchase: &PurchaseView,
    ) -> Result<Vec<SellerPartition>, WorkflowError> {
        let mut first_party = Vec::new();
        let mut by_seller: Vec<(Uuid, Vec<Uuid>)> = Vec::new();
        for line in &purchase.lines {
            match line.seller_id {
                None => first_party.push(line.id),
                Some(seller) => {
                    if let Some((_, lines)) = by_seller.iter_mut().find(|(id, _)| *id == seller) {
                        lines.push(line.id);
                    } else {
                        by_seller.push((seller, vec![line.id]));
                    }
                }
            }
        }
        let mut out = Vec::new();
        if !first_party.is_empty() {
            out.push(SellerPartition {
                seller_id: None,
                lines: first_party,
            });
        }
        for (seller, lines) in by_seller {
            out.push(SellerPartition {
                seller_id: Some(seller),
                lines,
            });
        }
        Ok(out)
    }

    async fn record_commission(
        &self,
        _tx: &mut Tx,
        order: &PurchaseView,
    ) -> Result<CommissionTotals, WorkflowError> {
        Ok(CommissionTotals {
            amount: MoneyAmount {
                amount: "0".into(),
                currency: order.currency.clone(),
            },
            tax: MoneyAmount {
                amount: "0".into(),
                currency: order.currency.clone(),
            },
            total: MoneyAmount {
                amount: "0".into(),
                currency: order.currency.clone(),
            },
        })
    }

    async fn commission_totals(
        &self,
        _tx: &Tx,
        _order: Uuid,
    ) -> Result<CommissionTotals, WorkflowError> {
        Ok(CommissionTotals::default())
    }

    async fn start_onboarding(&self, tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
        start_onboarding(tx, id).await
    }

    async fn lock_payout(&self, tx: &mut Tx, id: Uuid) -> Result<PayoutInfo, WorkflowError> {
        sql::begin_write(tx, "seller_payouts").await?;
        let row = sql::one(
            tx,
            "SELECT id, seller_id, amount, currency, status FROM seller_payouts WHERE store_id = $1 AND id = $2 FOR UPDATE",
            args![id],
        )
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "payout was not found"))?;
        Ok(PayoutInfo {
            id: sql::id(tx, &row, "id")?,
            seller_id: sql::id(tx, &row, "seller_id")?,
            amount: MoneyAmount {
                amount: sql::money(tx, &row, "amount")?.normalize().to_string(),
                currency: sql::get(&row, "currency")?,
            },
            status: sql::get(&row, "status")?,
        })
    }

    async fn payouts(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PayoutInfo>, WorkflowError> {
        let mut out = HashMap::new();
        for id in ids {
            if let Ok(info) = self.lock_payout_read(tx, *id).await {
                out.insert(*id, info);
            }
        }
        Ok(out)
    }

    async fn handle_webhook(
        &self,
        _ctx: &TenantContext,
        _ports: &ecom_kernel::Ports,
        _delivery: InboundPayoutWebhook,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }
}

impl Marketplace {
    async fn lock_payout_read(&self, tx: &Tx, id: Uuid) -> Result<PayoutInfo, WorkflowError> {
        let row = sql::one(
            tx,
            "SELECT id, seller_id, amount, currency, status FROM seller_payouts WHERE store_id = $1 AND id = $2",
            args![id],
        )
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "payout was not found"))?;
        Ok(PayoutInfo {
            id: sql::id(tx, &row, "id")?,
            seller_id: sql::id(tx, &row, "seller_id")?,
            amount: MoneyAmount {
                amount: sql::money(tx, &row, "amount")?.normalize().to_string(),
                currency: sql::get(&row, "currency")?,
            },
            status: sql::get(&row, "status")?,
        })
    }
}
