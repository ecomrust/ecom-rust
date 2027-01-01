use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Country {
    pub code: &'static str,
    pub name: &'static str,
    pub currency: &'static str,
    pub locale: &'static str,
}

const fn country(
    code: &'static str,
    name: &'static str,
    currency: &'static str,
    locale: &'static str,
) -> Country {
    Country {
        code,
        name,
        currency,
        locale,
    }
}

// shortcut: a subset of ISO 3166-1, extend the table when merchants need other countries
/// Supported countries, ordered by name.
pub const COUNTRIES: &[Country] = &[
    country("AR", "Argentina", "ARS", "es"),
    country("AU", "Australia", "AUD", "en"),
    country("AT", "Austria", "EUR", "de"),
    country("BD", "Bangladesh", "BDT", "bn"),
    country("BE", "Belgium", "EUR", "nl"),
    country("BR", "Brazil", "BRL", "pt"),
    country("BG", "Bulgaria", "EUR", "bg"),
    country("CA", "Canada", "CAD", "en"),
    country("CL", "Chile", "CLP", "es"),
    country("CN", "China", "CNY", "zh"),
    country("CO", "Colombia", "COP", "es"),
    country("HR", "Croatia", "EUR", "hr"),
    country("CY", "Cyprus", "EUR", "el"),
    country("CZ", "Czechia", "CZK", "cs"),
    country("DK", "Denmark", "DKK", "da"),
    country("EG", "Egypt", "EGP", "ar"),
    country("EE", "Estonia", "EUR", "et"),
    country("FI", "Finland", "EUR", "fi"),
    country("FR", "France", "EUR", "fr"),
    country("DE", "Germany", "EUR", "de"),
    country("GR", "Greece", "EUR", "el"),
    country("HK", "Hong Kong", "HKD", "zh"),
    country("HU", "Hungary", "HUF", "hu"),
    country("IS", "Iceland", "ISK", "is"),
    country("IN", "India", "INR", "en"),
    country("ID", "Indonesia", "IDR", "id"),
    country("IE", "Ireland", "EUR", "en"),
    country("IL", "Israel", "ILS", "he"),
    country("IT", "Italy", "EUR", "it"),
    country("JP", "Japan", "JPY", "ja"),
    country("KE", "Kenya", "KES", "en"),
    country("LV", "Latvia", "EUR", "lv"),
    country("LT", "Lithuania", "EUR", "lt"),
    country("LU", "Luxembourg", "EUR", "fr"),
    country("MY", "Malaysia", "MYR", "ms"),
    country("MT", "Malta", "EUR", "en"),
    country("MX", "Mexico", "MXN", "es"),
    country("MA", "Morocco", "MAD", "ar"),
    country("NL", "Netherlands", "EUR", "nl"),
    country("NZ", "New Zealand", "NZD", "en"),
    country("NG", "Nigeria", "NGN", "en"),
    country("NO", "Norway", "NOK", "nb"),
    country("PK", "Pakistan", "PKR", "en"),
    country("PE", "Peru", "PEN", "es"),
    country("PH", "Philippines", "PHP", "en"),
    country("PL", "Poland", "PLN", "pl"),
    country("PT", "Portugal", "EUR", "pt"),
    country("RO", "Romania", "RON", "ro"),
    country("SA", "Saudi Arabia", "SAR", "ar"),
    country("SG", "Singapore", "SGD", "en"),
    country("SK", "Slovakia", "EUR", "sk"),
    country("SI", "Slovenia", "EUR", "sl"),
    country("ZA", "South Africa", "ZAR", "en"),
    country("KR", "South Korea", "KRW", "ko"),
    country("ES", "Spain", "EUR", "es"),
    country("LK", "Sri Lanka", "LKR", "en"),
    country("SE", "Sweden", "SEK", "sv"),
    country("CH", "Switzerland", "CHF", "de"),
    country("TW", "Taiwan", "TWD", "zh"),
    country("TH", "Thailand", "THB", "th"),
    country("TR", "Türkiye", "TRY", "tr"),
    country("UA", "Ukraine", "UAH", "uk"),
    country("AE", "United Arab Emirates", "AED", "ar"),
    country("GB", "United Kingdom", "GBP", "en"),
    country("US", "United States", "USD", "en"),
    country("VN", "Vietnam", "VND", "vi"),
];

pub fn find_country(code: &str) -> Option<&'static Country> {
    let code = code.trim();
    COUNTRIES
        .iter()
        .find(|country| country.code.eq_ignore_ascii_case(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countries_are_unique_and_use_known_currencies() {
        let mut seen = std::collections::HashSet::new();
        for country in COUNTRIES {
            assert!(seen.insert(country.code), "{}", country.code);
            crate::CurrencyCode::parse(country.currency).expect(country.code);
        }
        assert_eq!(find_country(" in ").unwrap().currency, "INR");
        assert!(find_country("XX").is_none());
    }
}
