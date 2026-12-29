use ecom_plugin_sdk::ecom::plugin::core_services::{TaxRateRow, tax_rates};
use ecom_plugin_sdk::ecom::plugin::types::Refusal;
use ecom_plugin_sdk::exports::ecom::plugin::tax_provider::{TaxLine, TaxableItem};
use ecom_plugin_sdk::prelude::*;

struct Tax;

impl Plugin for Tax {}

impl TaxProvider for Tax {
    fn estimate(
        _ctx: CallContext,
        _binding: Binding,
        request: TaxRequest,
    ) -> Result<Vec<ItemTax>, PluginError> {
        let exponent =
            exponent(&request.context).ok_or_else(|| refuse("missing currency exponent"))?;
        let mut out = Vec::new();
        let mut pending: Vec<&TaxableItem> = request.items.iter().collect();
        // One rate lookup serves every item delivered to the same place.
        while let Some(first) = pending.first() {
            let destination = first.destination.clone();
            let (group, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(|item| {
                item.destination.country == destination.country
                    && item.destination.region == destination.region
            });
            pending = rest;
            let mut categories: Vec<String> = group
                .iter()
                .filter_map(|item| item.tax_category_id.clone())
                .collect();
            categories.sort();
            categories.dedup();
            let rates = tax_rates(&destination, &categories)
                .map_err(|_| PluginError::Unavailable("tax rates could not be read".into()))?;
            for item in group {
                let own: Vec<&TaxRateRow> = rates
                    .iter()
                    .filter(|rate| {
                        rate.tax_category_id.is_none()
                            || rate.tax_category_id == item.tax_category_id
                    })
                    .collect();
                if !own.is_empty() {
                    out.push(item_tax(item, &own, request.inclusive, exponent)?);
                }
            }
        }
        Ok(out)
    }

    fn commit(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
        _lines: Vec<RecordedLine>,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn void(
        _ctx: CallContext,
        _binding: Binding,
        _order_id: String,
        _filing: Filing,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn estimate_refund(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
        _original: Vec<RecordedLine>,
    ) -> Result<Vec<ItemTax>, PluginError> {
        Ok(Vec::new())
    }

    fn refund(
        _ctx: CallContext,
        _binding: Binding,
        _record_id: String,
        _request: TaxRequest,
        _credits: Vec<RecordedLine>,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn estimate_replacement(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
    ) -> Result<Vec<ItemTax>, PluginError> {
        Ok(Vec::new())
    }

    fn commit_replacement(
        _ctx: CallContext,
        _binding: Binding,
        _exchange_id: String,
        _request: TaxRequest,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn service_tax_rate(
        _ctx: CallContext,
        _binding: Binding,
        _destination: Address,
    ) -> Result<Option<String>, PluginError> {
        Ok(None)
    }

    fn tax_codes(
        _ctx: CallContext,
        _binding: Binding,
        _query: String,
    ) -> Result<Vec<TaxCode>, PluginError> {
        Ok(Vec::new())
    }

    fn exemption_reasons(
        _ctx: CallContext,
        _binding: Binding,
    ) -> Result<Vec<TaxCode>, PluginError> {
        Ok(Vec::new())
    }
}

ecom_plugin_sdk::export_plugin!(Tax);

const RATE_ONE: i128 = 100_000;

fn refuse(message: &str) -> PluginError {
    PluginError::Refused(Refusal {
        code: "tax_calculation_refused".into(),
        message: message.into(),
        details: "{}".into(),
    })
}

/// The currency exponent the caller put in `{"exponent": n}`.
fn exponent(context: &str) -> Option<u32> {
    let rest = context.split_once("\"exponent\"")?.1;
    let digit = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .chars()
        .next()?;
    digit.to_digit(10).filter(|d| *d <= 4)
}

/// A non-negative decimal as an integer at `scale`.
fn scaled(raw: &str, scale: u32) -> Result<i128, PluginError> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let fraction = fraction.trim_end_matches('0');
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty()
        || !digits(whole)
        || !digits(fraction)
        || fraction.len() > scale as usize
        || whole.len() > 18
    {
        return Err(refuse("invalid decimal"));
    }
    let mut value: i128 = whole.parse().map_err(|_| refuse("invalid decimal"))?;
    value *= 10i128.pow(scale);
    if !fraction.is_empty() {
        let part: i128 = fraction.parse().map_err(|_| refuse("invalid decimal"))?;
        value += part * 10i128.pow(scale - fraction.len() as u32);
    }
    Ok(value)
}

fn money(units: i128, exponent: u32, currency: &str) -> Money {
    let one = 10i128.pow(exponent);
    let amount = if exponent == 0 {
        units.to_string()
    } else {
        format!(
            "{}.{:0width$}",
            units / one,
            units % one,
            width = exponent as usize
        )
    };
    Money {
        amount,
        currency: currency.into(),
    }
}

/// Half-up division of non-negative integers.
fn divide(numerator: i128, denominator: i128) -> i128 {
    (numerator * 2 + denominator) / (denominator * 2)
}

fn item_tax(
    item: &TaxableItem,
    rates: &[&TaxRateRow],
    inclusive: bool,
    exponent: u32,
) -> Result<ItemTax, PluginError> {
    let currency = item.amount.currency.as_str();
    if item.discount.currency != currency {
        return Err(refuse("discount currency differs"));
    }
    let basis =
        (scaled(&item.amount.amount, exponent)? - scaled(&item.discount.amount, exponent)?).max(0);
    let fractions = rates
        .iter()
        .map(|rate| scaled(&rate.rate, 5))
        .collect::<Result<Vec<_>, _>>()?;
    let divisor = if inclusive {
        RATE_ONE + fractions.iter().sum::<i128>()
    } else {
        RATE_ONE
    };
    let pre_tax = if inclusive {
        divide(basis * RATE_ONE, divisor)
    } else {
        basis
    };
    let lines = rates
        .iter()
        .zip(fractions)
        .map(|(rate, fraction)| TaxLine {
            item_id: item.id.clone(),
            amount: money(divide(basis * fraction, divisor), exponent, currency),
            rate: rate.rate.clone(),
            label: rate.name.clone(),
            included: inclusive,
            taxability_reason: if fraction == 0 {
                "zero_rated"
            } else {
                "standard_rated"
            }
            .into(),
            country: Some(rate.country.clone()),
            region: rate.region.clone(),
            tax_rate_id: Some(rate.id.clone()),
            original_tax_line_id: None,
            data: "{}".into(),
        })
        .collect();
    Ok(ItemTax {
        item_id: item.id.clone(),
        pre_tax_amount: money(pre_tax, exponent, currency),
        lines,
    })
}
