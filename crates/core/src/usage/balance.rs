use super::{num, Plan, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct Balance {
    pub amount: f64,
    pub currency: String,
}

impl Balance {
    fn new(amount: f64, code: &str) -> Option<Self> {
        let code = code.trim();
        (amount.is_finite() && code.len() == 3 && code.bytes().all(|c| c.is_ascii_alphabetic())).then(|| Self { amount, currency: code.to_ascii_uppercase() })
    }

    pub(super) fn read(v: &Value) -> Option<Self> {
        let b = v.get("balance").filter(|b| b.is_object()).unwrap_or(v);
        Self::new(num(b, &["balance", "amount", "total_balance"])?, b.get("currency")?.as_str()?)
    }

    /// Show at least cents, keeping small API credits distinguishable from zero.
    fn formatted(&self, compact: bool, comma: bool) -> String {
        let n = self.amount.abs();
        let mut digits = if n != 0.0 && !(0.000001..1e10).contains(&n) {
            format!("{n:.2e}")
        } else if compact && n >= 0.01 {
            format!("{n:.2}")
        } else {
            let mut s = format!("{n:.6}");
            let keep = s.len() - 4;
            while s.len() > keep && s.ends_with('0') {
                s.pop();
            }
            s
        };
        if comma {
            digits = digits.replace('.', ",");
        }
        let sign = if self.amount < 0.0 { "-" } else { "" };
        let unit = match (compact, self.currency.as_str()) {
            (true, "USD") => "$",
            (true, "CNY") => "¥",
            (true, "EUR") => "€",
            (true, "GBP") => "£",
            (_, code) => return format!("{code} {sign}{digits}"),
        };
        format!("{sign}{unit}{digits}")
    }

    pub fn display(&self) -> String {
        self.formatted(false, crate::i18n::decimal_comma())
    }

    pub fn compact(&self) -> String {
        self.formatted(true, crate::i18n::decimal_comma())
    }
}

/// Read snapshots from provider APIs. Separate currencies always get separate seats.
pub(super) fn provider(v: &Value, from: &str, seen: i64) -> Vec<Plan> {
    let account = |maker: &str, b: Balance| {
        let name = v.get("name").and_then(Value::as_str).unwrap_or(maker);
        Plan { id: format!("{from}#{name}:{}", b.currency), name: name.into(), maker: maker.into(), balance: Some(b), seen, ..Plan::default() }
    };
    if let Some(infos) = v.get("balance_infos").and_then(Value::as_array) {
        // DeepSeek's total already includes grants and top-ups.
        return infos
            .iter()
            .filter_map(|b| {
                let balance = Balance::new(num(b, &["total_balance"])?, b.get("currency")?.as_str()?)?;
                Some(account("DeepSeek", balance))
            })
            .collect();
    }
    let router = |data: &Value| {
        let left = num(data, &["total_credits"])? - num(data, &["total_usage"])?;
        Some(account("OpenRouter", Balance::new(left, "USD")?))
    };
    let vercel = || {
        if v.get("currency").is_some() {
            return None;
        }
        // Both fields are USD strings. Lifetime spend identifies the response and is already deducted.
        let dollars = |key: &str| v.get(key)?.as_str()?.parse::<f64>().ok().filter(|n| n.is_finite());
        dollars("total_used")?;
        Some(account("Vercel AI Gateway", Balance::new(dollars("balance")?, "USD")?))
    };
    v.get("data").and_then(router).or_else(vercel).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{merge, own};

    #[test]
    fn formats_extremes_and_local_decimal_marks() {
        let b = |n| Balance::new(n, "USD").unwrap().formatted(true, true);
        assert_eq!(b(0.00000012), "$1,20e-7");
        assert_eq!(b(-0.0), "$0,00");
        assert_eq!(b(-0.0004), "-$0,0004");
        assert!(b(f64::MAX).len() < 16);
    }

    #[test]
    fn a_local_export_only_needs_an_amount_and_currency() {
        let wallet = r#"{"status":"ok","currency":"EUR","amount":"8.50","time":123}"#;
        let p = own(wallet, "wallets/Work.json", 456);
        assert_eq!((p[0].name.as_str(), p[0].seen), ("Work", 123));
        assert_eq!(p[0].balance.as_ref().unwrap().formatted(true, false), "€8.50");
        assert!(own(wallet, "https://example.com/private", 0).is_empty());
        assert!(own(&format!("[{wallet},{wallet}]"), "Work.json", 0).is_empty());
    }

    #[test]
    fn money_and_limits_are_independent() {
        let plans = own(
            r#"{"accounts":[
            {"name":"API","balance":"18.256347","currency":"cny","time":12},
            {"name":"Work","windows":[{"used":10,"of":40}],"balance":{"amount":-3.5,"currency":"USD"}},
            {"name":"Other","windows":[{"used":4}],"balance":"NaN","currency":"USD"}
        ]}"#,
            "f",
            5,
        );
        assert_eq!(plans.len(), 3);
        assert!(plans[0].windows.is_empty());
        assert_eq!((plans[0].id.as_str(), plans[0].seen), ("f#API", 12));
        let b = plans[0].balance.as_ref().unwrap();
        assert_eq!(b.formatted(true, false), "¥18.26");
        assert_eq!(b.formatted(false, false), "CNY 18.256347");
        assert_eq!(plans[1].windows[0].used, 25.0);
        assert_eq!(plans[1].balance.as_ref().unwrap().formatted(true, false), "-$3.50");
        assert_eq!(plans[2].balance, None);
    }

    #[test]
    fn a_missing_or_invalid_balance_is_not_zero() {
        for fields in [
            r#""balance":"NaN""#,
            r#""balance":"inf""#,
            r#""amount":null"#,
            r#""amount":false"#,
            r#""ok":false,"balance":0"#,
            r#""status":"error","amount":0"#,
            r#""status":"signed-out","balance":10"#,
        ] {
            assert!(own(&format!(r#"{{"name":"A","currency":"USD",{fields}}}"#), "f", 0).is_empty(), "{fields}");
        }
        for json in [r#"{"name":"A","amount":1}"#, r#"{"name":"A","amount":1,"currency":"$"}"#, r#"{"data":{"total_credits":12}}"#, r#"{"balance_infos":[{"currency":"USD","granted_balance":"1.2"}]}"#]
        {
            assert!(own(json, "f", 0).is_empty(), "{json}");
        }
        let plans = own(r#"[{"name":"A","amount":0,"currency":"JPY","seen":7},{"name":"A","total_balance":5,"currency":"JPY","seen":6}]"#, "f", 0);
        assert_eq!(merge(plans)[0].balance.as_ref().unwrap().formatted(true, false), "JPY 0.00");
    }

    #[test]
    fn vercel_reports_the_balance_separately_from_lifetime_spend_and_token_pass() {
        let json = r#"{"balance":"95.50","total_used":"4.50","token_pass":{"remaining":"12.34","window":{"limit":"4.00","used":"1.25"}}}"#;
        let plans = own(json, "credits.json", 123);
        assert_eq!(plans.len(), 1);
        let p = &plans[0];
        assert_eq!((p.name.as_str(), p.seen), ("Vercel AI Gateway", 123));
        assert_eq!(p.balance.as_ref().unwrap().formatted(true, false), "$95.50");
        assert!(p.windows.is_empty());

        let empty = own(r#"{"balance":"0","total_used":"123.45"}"#, "credits.json", 124);
        assert_eq!(empty[0].id, p.id);
        assert_eq!(empty[0].balance.as_ref().unwrap().formatted(false, false), "USD 0.00");
        assert!(empty[0].windows.is_empty());
    }

    #[test]
    fn vercel_requires_both_decimal_strings_and_never_overrides_a_currency() {
        for json in [
            r#"{"balance":"5"}"#,
            r#"{"total_used":"5"}"#,
            r#"{"balance":"NaN","total_used":"2"}"#,
            r#"{"balance":"5","total_used":"inf"}"#,
            r#"{"balance":5,"total_used":"2"}"#,
            r#"{"balance":"5","total_used":2}"#,
            r#"{"balance":"5","total_used":"2","currency":"?"}"#,
            r#"{"balance":"5","total_used":"2","ok":false}"#,
        ] {
            assert!(own(json, "f", 0).is_empty(), "{json}");
        }
        let plans = own(r#"{"name":"Work","balance":"5","total_used":"2","currency":"EUR"}"#, "f", 0);
        assert_eq!(plans[0].balance.as_ref().unwrap().formatted(false, false), "EUR 5.00");
    }

    #[test]
    fn provider_totals_do_not_mix_currencies_or_count_grants_twice() {
        let plans = own(
            r#"{"is_available":true,"balance_infos":[
            {"currency":"CNY","total_balance":"11.20","granted_balance":"2.00","topped_up_balance":"9.20"},
            {"currency":"USD","total_balance":"0.0003"}
        ]}"#,
            "f",
            5,
        );
        assert_eq!(plans.len(), 2);
        assert_ne!(plans[0].id, plans[1].id);
        assert_eq!(plans[0].balance.as_ref().unwrap().formatted(false, false), "CNY 11.20");
        assert_eq!(plans[1].balance.as_ref().unwrap().formatted(true, false), "$0.0003");
        let router = own(r#"{"data":{"total_credits":100.5,"total_usage":25.75}}"#, "f", 5);
        assert_eq!(router[0].balance.as_ref().unwrap().formatted(false, false), "USD 74.75");
    }
}
