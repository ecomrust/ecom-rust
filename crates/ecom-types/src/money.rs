use rust_decimal::Decimal;
use rust_decimal::RoundingStrategy;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

const MAX_ABS: &str = "922337203685477.5807";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoneyError {
    UnknownCurrency,
    TooManyDecimals,
    Overflow,
    InvalidAmount,
    CurrencyMismatch,
}

impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownCurrency => "unknown_currency",
            Self::TooManyDecimals => "too_many_decimals",
            Self::Overflow => "money_overflow",
            Self::InvalidAmount => "invalid_amount",
            Self::CurrencyMismatch => "currency_mismatch",
        })
    }
}

impl std::error::Error for MoneyError {}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CurrencyCode([u8; 3]);

impl CurrencyCode {
    pub fn parse(code: &str) -> Result<Self, MoneyError> {
        let bytes = code.as_bytes();
        if bytes.len() != 3 || !bytes.iter().all(|b| b.is_ascii_uppercase()) {
            return Err(MoneyError::UnknownCurrency);
        }
        let mut arr = [0u8; 3];
        arr.copy_from_slice(bytes);
        if exponent_of(&arr).is_none() {
            return Err(MoneyError::UnknownCurrency);
        }
        Ok(Self(arr))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("???")
    }

    pub fn exponent(self) -> u32 {
        exponent_of(&self.0).unwrap_or(2)
    }
}

impl fmt::Debug for CurrencyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for CurrencyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for CurrencyCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CurrencyCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        CurrencyCode::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Money {
    pub amount: Decimal,
    pub currency: CurrencyCode,
}

impl Money {
    pub fn new(amount: Decimal, currency: CurrencyCode) -> Result<Self, MoneyError> {
        if amount.scale() > 4 {
            return Err(MoneyError::TooManyDecimals);
        }
        let max = Decimal::from_str(MAX_ABS).expect("max");
        if amount.abs() > max {
            return Err(MoneyError::Overflow);
        }
        Ok(Self { amount, currency })
    }

    pub fn zero(currency: CurrencyCode) -> Self {
        Self {
            amount: Decimal::ZERO,
            currency,
        }
    }

    /// Canonical decimal string at the currency exponent, then [`Money::new`].
    pub fn parse(amount: &str, currency: CurrencyCode) -> Result<Self, MoneyError> {
        let amount = parse_canonical(amount)?;
        if amount.scale() > currency.exponent() {
            return Err(MoneyError::TooManyDecimals);
        }
        Self::new(amount, currency)
    }

    pub fn checked_add(self, rhs: Money) -> Result<Money, MoneyError> {
        self.same_currency(rhs)?;
        Self::new(
            self.amount
                .checked_add(rhs.amount)
                .ok_or(MoneyError::Overflow)?,
            self.currency,
        )
    }

    pub fn checked_sub(self, rhs: Money) -> Result<Money, MoneyError> {
        self.same_currency(rhs)?;
        Self::new(
            self.amount
                .checked_sub(rhs.amount)
                .ok_or(MoneyError::Overflow)?,
            self.currency,
        )
    }

    /// Multiply by a rate. Callers round with [`Money::round`].
    pub fn mul_decimal(self, factor: Decimal) -> Result<Money, MoneyError> {
        let amount = self
            .amount
            .checked_mul(factor)
            .ok_or(MoneyError::Overflow)?;
        // Intermediate products may exceed storage scale; bound the absolute range only.
        let max = Decimal::from_str(MAX_ABS).expect("max");
        if amount.abs() > max {
            return Err(MoneyError::Overflow);
        }
        Ok(Self {
            amount,
            currency: self.currency,
        })
    }

    /// Half-up (away from zero on ties) at the currency exponent.
    pub fn round(self) -> Result<Self, MoneyError> {
        let amount = self.amount.round_dp_with_strategy(
            self.currency.exponent(),
            RoundingStrategy::MidpointAwayFromZero,
        );
        Self::new(amount, self.currency)
    }

    /// [`fold_totals`] with this amount as the item total.
    pub fn fold_totals(
        self,
        delivery: Money,
        discounts: &[Money],
        fees: &[Money],
        exclusive_tax: &[Money],
        included_tax: Money,
    ) -> Result<TotalsFold, MoneyError> {
        fold_totals(self, delivery, discounts, fees, exclusive_tax, included_tax)
    }

    pub fn to_minor_units(self) -> Result<i64, MoneyError> {
        if self.amount.scale() > self.currency.exponent() {
            return Err(MoneyError::TooManyDecimals);
        }
        let factor = Decimal::from(10i64.pow(self.currency.exponent()));
        let mut scaled = (self.amount * factor).round();
        scaled.rescale(0);
        scaled
            .to_string()
            .parse::<i64>()
            .map_err(|_| MoneyError::Overflow)
    }

    /// Split without losing minor units. Extra units go to the largest remainders, then by index.
    pub fn allocate(self, weights: &[Decimal]) -> Result<Vec<Money>, MoneyError> {
        if weights.is_empty() {
            return Err(MoneyError::InvalidAmount);
        }
        if weights.iter().any(|w| w.is_sign_negative()) {
            return Err(MoneyError::InvalidAmount);
        }
        if weights.iter().all(Decimal::is_zero) {
            return Err(MoneyError::InvalidAmount);
        }
        let n = self.to_minor_units()?;
        let sign = if n < 0 { -1i64 } else { 1i64 };
        let abs_n = n.unsigned_abs();
        // Exact integer arithmetic: minor units times a weight can exceed Decimal's range.
        let scale = weights
            .iter()
            .map(|w| w.normalize().scale())
            .max()
            .unwrap_or(0);
        let units: Vec<Wide> = weights
            .iter()
            .map(|w| {
                let w = w.normalize();
                let mut v = Wide::from(w.mantissa().unsigned_abs());
                for _ in w.scale()..scale {
                    v = v.mul(10);
                }
                v
            })
            .collect();
        let total_weight = units.iter().fold(Wide::default(), |acc, w| acc.add(*w));
        let mut shares = Vec::with_capacity(weights.len());
        let mut remainders = Vec::with_capacity(weights.len());
        let mut assigned = 0u64;
        for w in &units {
            let (share, remainder) = w.mul(abs_n).div_rem(total_weight);
            assigned = assigned.checked_add(share).ok_or(MoneyError::Overflow)?;
            shares.push(share);
            remainders.push(remainder);
        }
        let mut leftover = abs_n.saturating_sub(assigned);
        let mut order: Vec<usize> = (0..weights.len()).collect();
        order.sort_by(|&a, &b| match remainders[b].cmp(&remainders[a]) {
            Ordering::Equal => a.cmp(&b),
            other => other,
        });
        for idx in order {
            if leftover == 0 {
                break;
            }
            shares[idx] += 1;
            leftover -= 1;
        }
        let exponent = self.currency.exponent();
        shares
            .into_iter()
            .map(|share| {
                let units = sign * share as i64;
                let amount = Decimal::new(units, exponent);
                Self::new(amount, self.currency)
            })
            .collect()
    }

    fn same_currency(self, rhs: Money) -> Result<(), MoneyError> {
        if self.currency != rhs.currency {
            Err(MoneyError::CurrencyMismatch)
        } else {
            Ok(())
        }
    }
}

/// Unsigned integer wide enough for a sum of rescaled decimals times minor units.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Wide([u64; 6]);

impl Ord for Wide {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for Wide {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl From<u128> for Wide {
    fn from(v: u128) -> Self {
        Self([v as u64, (v >> 64) as u64, 0, 0, 0, 0])
    }
}

impl Wide {
    fn add(self, rhs: Self) -> Self {
        let mut out = Self::default();
        let mut carry = false;
        for i in 0..6 {
            let (a, c1) = self.0[i].overflowing_add(rhs.0[i]);
            let (b, c2) = a.overflowing_add(u64::from(carry));
            out.0[i] = b;
            carry = c1 || c2;
        }
        out
    }

    fn sub(self, rhs: Self) -> Self {
        let mut out = Self::default();
        let mut borrow = false;
        for i in 0..6 {
            let (a, b1) = self.0[i].overflowing_sub(rhs.0[i]);
            let (b, b2) = a.overflowing_sub(u64::from(borrow));
            out.0[i] = b;
            borrow = b1 || b2;
        }
        out
    }

    fn mul(self, rhs: u64) -> Self {
        let mut out = Self::default();
        let mut carry = 0u128;
        for i in 0..6 {
            let v = u128::from(self.0[i]) * u128::from(rhs) + carry;
            out.0[i] = v as u64;
            carry = v >> 64;
        }
        out
    }

    fn shl1(self) -> Self {
        let mut out = Self::default();
        let mut carry = 0;
        for i in 0..6 {
            out.0[i] = (self.0[i] << 1) | carry;
            carry = self.0[i] >> 63;
        }
        out
    }

    /// Quotient and remainder. The quotient must fit in a `u64`.
    fn div_rem(self, divisor: Self) -> (u64, Self) {
        let mut quotient = 0u64;
        let mut rest = Self::default();
        for bit in (0..384).rev() {
            rest = rest.shl1();
            rest.0[0] |= (self.0[bit / 64] >> (bit % 64)) & 1;
            quotient <<= 1;
            if rest >= divisor {
                rest = rest.sub(divisor);
                quotient |= 1;
            }
        }
        (quotient, rest)
    }
}

/// Signed total of item minus discounts plus fees plus delivery plus exclusive tax.
/// Inclusive tax is reported separately and is not added into the total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TotalsFold {
    pub total: Money,
    pub included_tax: Money,
}

pub fn fold_totals(
    item: Money,
    delivery: Money,
    discounts: &[Money],
    fees: &[Money],
    exclusive_tax: &[Money],
    included_tax: Money,
) -> Result<TotalsFold, MoneyError> {
    let mut total = item.checked_sub(sum_money(item.currency, discounts)?)?;
    total = total.checked_add(sum_money(item.currency, fees)?)?;
    total = total.checked_add(delivery)?;
    total = total.checked_add(sum_money(item.currency, exclusive_tax)?)?;
    if included_tax.currency != item.currency {
        return Err(MoneyError::CurrencyMismatch);
    }
    Ok(TotalsFold {
        total,
        included_tax,
    })
}

fn sum_money(currency: CurrencyCode, rows: &[Money]) -> Result<Money, MoneyError> {
    let mut total = Money::zero(currency);
    for row in rows {
        total = total.checked_add(*row)?;
    }
    Ok(total)
}

/// Canonical decimal text: optional leading minus, digits, optional fractional digits.
pub fn parse_canonical_amount(raw: &str) -> Result<Decimal, MoneyError> {
    parse_canonical(raw)
}

impl Serialize for Money {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            amount: &'a str,
            currency: CurrencyCode,
        }
        if self.amount.scale() > 4 {
            return Err(serde::ser::Error::custom("too_many_decimals"));
        }
        let formatted = format_amount(self.amount, self.currency.exponent());
        Wire {
            amount: &formatted,
            currency: self.currency,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Money {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            amount: String,
            currency: CurrencyCode,
        }
        let wire = Wire::deserialize(deserializer)?;
        let amount = parse_canonical(&wire.amount).map_err(serde::de::Error::custom)?;
        Money::new(amount, wire.currency).map_err(serde::de::Error::custom)
    }
}

fn parse_canonical(raw: &str) -> Result<Decimal, MoneyError> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return Err(MoneyError::InvalidAmount);
    }
    let mut i = 0;
    if bytes[0] == b'-' {
        i = 1;
        if bytes.len() == 1 {
            return Err(MoneyError::InvalidAmount);
        }
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    let mut frac = 0u32;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                saw_digit = true;
                if saw_dot {
                    frac += 1;
                }
            }
            b'.' if !saw_dot => saw_dot = true,
            _ => return Err(MoneyError::InvalidAmount),
        }
        i += 1;
    }
    if !saw_digit {
        return Err(MoneyError::InvalidAmount);
    }
    if frac > 4 {
        return Err(MoneyError::TooManyDecimals);
    }
    Decimal::from_str(raw).map_err(|_| MoneyError::InvalidAmount)
}

fn format_amount(amount: Decimal, exponent: u32) -> String {
    let mut value = amount;
    if value.is_zero() {
        value.set_sign_positive(true);
    }
    let scale = value.scale().max(exponent).min(4);
    value.rescale(scale);
    let mut s = value.to_string();
    if !s.contains('.') && scale > 0 {
        s.push('.');
        s.extend(std::iter::repeat_n('0', scale as usize));
    } else if let Some((_, frac)) = s.split_once('.') {
        if (frac.len() as u32) < scale {
            s.extend(std::iter::repeat_n(
                '0',
                (scale - frac.len() as u32) as usize,
            ));
        }
    }
    s
}

fn exponent_of(code: &[u8; 3]) -> Option<u32> {
    CURRENCY_EXPONENTS
        .iter()
        .find(|(c, _)| c.as_bytes() == code)
        .map(|(_, e)| *e)
}

// ISO 4217 exponents used by CurrencyCode. Unknown codes are rejected.
const CURRENCY_EXPONENTS: &[(&str, u32)] = &[
    ("AED", 2),
    ("AFN", 2),
    ("ALL", 2),
    ("AMD", 2),
    ("ANG", 2),
    ("AOA", 2),
    ("ARS", 2),
    ("AUD", 2),
    ("AWG", 2),
    ("AZN", 2),
    ("BAM", 2),
    ("BBD", 2),
    ("BDT", 2),
    ("BGN", 2),
    ("BHD", 3),
    ("BIF", 0),
    ("BMD", 2),
    ("BND", 2),
    ("BOB", 2),
    ("BRL", 2),
    ("BSD", 2),
    ("BTN", 2),
    ("BWP", 2),
    ("BYN", 2),
    ("BZD", 2),
    ("CAD", 2),
    ("CDF", 2),
    ("CHF", 2),
    ("CLP", 0),
    ("CNY", 2),
    ("COP", 2),
    ("CRC", 2),
    ("CUP", 2),
    ("CVE", 2),
    ("CZK", 2),
    ("DJF", 0),
    ("DKK", 2),
    ("DOP", 2),
    ("DZD", 2),
    ("EGP", 2),
    ("ERN", 2),
    ("ETB", 2),
    ("EUR", 2),
    ("FJD", 2),
    ("FKP", 2),
    ("GBP", 2),
    ("GEL", 2),
    ("GHS", 2),
    ("GIP", 2),
    ("GMD", 2),
    ("GNF", 0),
    ("GTQ", 2),
    ("GYD", 2),
    ("HKD", 2),
    ("HNL", 2),
    ("HTG", 2),
    ("HUF", 2),
    ("IDR", 2),
    ("ILS", 2),
    ("INR", 2),
    ("IQD", 3),
    ("IRR", 2),
    ("ISK", 0),
    ("JMD", 2),
    ("JOD", 3),
    ("JPY", 0),
    ("KES", 2),
    ("KGS", 2),
    ("KHR", 2),
    ("KMF", 0),
    ("KPW", 2),
    ("KRW", 0),
    ("KWD", 3),
    ("KYD", 2),
    ("KZT", 2),
    ("LAK", 2),
    ("LBP", 2),
    ("LKR", 2),
    ("LRD", 2),
    ("LSL", 2),
    ("LYD", 3),
    ("MAD", 2),
    ("MDL", 2),
    ("MGA", 2),
    ("MKD", 2),
    ("MMK", 2),
    ("MNT", 2),
    ("MOP", 2),
    ("MRU", 2),
    ("MUR", 2),
    ("MVR", 2),
    ("MWK", 2),
    ("MXN", 2),
    ("MYR", 2),
    ("MZN", 2),
    ("NAD", 2),
    ("NGN", 2),
    ("NIO", 2),
    ("NOK", 2),
    ("NPR", 2),
    ("NZD", 2),
    ("OMR", 3),
    ("PAB", 2),
    ("PEN", 2),
    ("PGK", 2),
    ("PHP", 2),
    ("PKR", 2),
    ("PLN", 2),
    ("PYG", 0),
    ("QAR", 2),
    ("RON", 2),
    ("RSD", 2),
    ("RUB", 2),
    ("RWF", 0),
    ("SAR", 2),
    ("SBD", 2),
    ("SCR", 2),
    ("SDG", 2),
    ("SEK", 2),
    ("SGD", 2),
    ("SHP", 2),
    ("SLE", 2),
    ("SOS", 2),
    ("SRD", 2),
    ("SSP", 2),
    ("STN", 2),
    ("SVC", 2),
    ("SYP", 2),
    ("SZL", 2),
    ("THB", 2),
    ("TJS", 2),
    ("TMT", 2),
    ("TND", 3),
    ("TOP", 2),
    ("TRY", 2),
    ("TTD", 2),
    ("TWD", 2),
    ("TZS", 2),
    ("UAH", 2),
    ("UGX", 0),
    ("USD", 2),
    ("UYU", 2),
    ("UZS", 2),
    ("VES", 2),
    ("VND", 0),
    ("VUV", 0),
    ("WST", 2),
    ("XAF", 0),
    ("XCD", 2),
    ("XOF", 0),
    ("XPF", 0),
    ("YER", 2),
    ("ZAR", 2),
    ("ZMW", 2),
    ("ZWG", 2),
];
