use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Line {
    pub label: String,
    pub value: String,
    pub fraction_left: Option<f32>,
    pub reset: Option<String>,
    pub reset_at: Option<u64>,
}

impl Line {
    pub(super) fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            fraction_left: None,
            reset: None,
            reset_at: None,
        }
    }

    fn remaining(mut self, left: f64, limit: f64) -> Self {
        if limit > 0. {
            self.fraction_left = Some((left / limit).clamp(0., 1.) as f32);
        }
        self
    }
}

pub(super) fn fraction_left(lines: &[Line], now: u64) -> Option<f32> {
    lines
        .iter()
        // Copilot inline completions have a separate budget from agent chat.
        .filter(|line| line.label != "Completions")
        .filter(|line| line.reset_at.is_none_or(|reset| reset > now))
        .filter_map(|line| line.fraction_left)
        .reduce(f32::min)
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn money(value: f64) -> String {
    if value.abs() < 0.01 && value != 0. {
        format!("{value:.6}")
    } else {
        format!("{value:.2}")
    }
}

fn dollars(rows: &mut Vec<Line>, label: &str, amount: &Value) {
    if let Some(value) = number(amount) {
        rows.push(Line::new(label, format!("${}", money(value))));
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Service {
    DeepSeek,
    OpenRouter,
    Vercel,
    Copilot,
}

impl Service {
    pub(crate) fn endpoint(self, base: &str) -> Option<&'static str> {
        match (self, base.trim_end_matches('/')) {
            (Self::DeepSeek, "https://api.deepseek.com/v1" | "https://api.deepseek.com") => {
                Some("https://api.deepseek.com/user/balance")
            }
            (Self::OpenRouter, "https://openrouter.ai/api/v1") => {
                Some("https://openrouter.ai/api/v1/key")
            }
            (Self::Vercel, "https://ai-gateway.vercel.sh/v1") => {
                Some("https://ai-gateway.vercel.sh/v1/credits")
            }
            _ => None,
        }
    }

    pub(super) fn parse(self, body: &Value) -> Vec<Line> {
        let mut rows = Vec::new();
        match self {
            Self::DeepSeek => {
                for balance in body["balance_infos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(3)
                {
                    let Some(currency) = balance["currency"]
                        .as_str()
                        .filter(|s| s.len() == 3 && s.bytes().all(|c| c.is_ascii_uppercase()))
                    else {
                        continue;
                    };
                    for (key, title) in [
                        ("total_balance", "Balance"),
                        ("topped_up_balance", "Purchased"),
                        ("granted_balance", "Granted"),
                    ] {
                        if let Some(value) = number(&balance[key]) {
                            rows.push(Line::new(title, format!("{} {currency}", money(value))));
                        }
                    }
                }
            }
            Self::Vercel => {
                dollars(&mut rows, "Team balance", &body["balance"]);
                dollars(
                    &mut rows,
                    "Lifetime spend",
                    body.get("total_used").unwrap_or(&body["totalUsed"]),
                );
            }
            Self::OpenRouter => {
                let data = &body["data"];
                if let Some(left) = number(&data["limit_remaining"]) {
                    let mut line = Line::new("Key remaining", format!("${}", money(left)));
                    if let Some(cap) = number(&data["limit"]) {
                        line = line.remaining(left, cap);
                        line.value.push_str(&format!(" / ${}", money(cap)));
                    }
                    if let Some(period @ ("daily" | "weekly" | "monthly")) =
                        data["limit_reset"].as_str()
                    {
                        line.reset = Some(format!("Resets {period}"));
                    }
                    rows.push(line);
                } else if data.get("limit").is_some_and(Value::is_null) {
                    rows.push(Line::new("Key cap", "Not set"));
                }
                for (key, title) in [
                    ("usage_daily", "Today"),
                    ("usage_weekly", "This week"),
                    ("usage_monthly", "This month"),
                    ("usage", "Key usage"),
                ] {
                    dollars(&mut rows, title, &data[key]);
                }
            }
            Self::Copilot => {
                let snapshots = &body["quota_snapshots"];
                for (key, title) in [
                    ("premium_interactions", "Premium"),
                    ("chat", "Chat"),
                    ("completions", "Completions"),
                ] {
                    let snapshot = &snapshots[key];
                    if snapshot["unlimited"] == true {
                        rows.push(Line::new(title, "Unlimited"));
                    } else if let Some(percent) =
                        number(&snapshot["percent_remaining"]).filter(|n| (0.0..=100.).contains(n))
                    {
                        rows.push(
                            Line::new(title, format!("{percent:.1}% left"))
                                .remaining(percent, 100.),
                        );
                    } else if let (Some(left), Some(total)) = (
                        number(&snapshot["remaining"]),
                        number(&snapshot["entitlement"]),
                    ) {
                        rows.push(
                            Line::new(title, format!("{left} / {total} left"))
                                .remaining(left, total),
                        );
                    }
                }
                if !rows.is_empty()
                    && let Some(date) = body["quota_reset_date"]
                        .as_str()
                        .and_then(|date| date.get(..10))
                        .filter(|date| date.bytes().all(|c| c.is_ascii_digit() || c == b'-'))
                {
                    rows.push(Line::new("Resets", date));
                }
            }
        }
        rows
    }
}

pub(super) fn account_balance(body: &Value) -> Option<Line> {
    let data = &body["data"];
    let left = number(&data["total_credits"])? - number(&data["total_usage"])?;
    Some(Line::new("Account balance", format!("${}", money(left))))
}

pub(super) fn duration(seconds: u64) -> String {
    if seconds >= 86400 {
        format!("{}d {}h", seconds / 86400, seconds % 86400 / 3600)
    } else if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn codex_line(window: &str, minutes: Option<u64>, used: f64) -> Line {
    let title = match minutes {
        Some(10080) => "Weekly".to_string(),
        Some(n) if n > 0 && n % 60 == 0 => format!("{}-hour window", n / 60),
        Some(n) if n > 0 => format!("{n}-minute window"),
        _ => format!("Codex {window}"),
    };
    let left = 100. - used;
    Line::new(title, format!("{left:.1}% left")).remaining(left, 100.)
}

pub(super) fn chatgpt_usage(body: &Value, now: u64) -> Vec<Line> {
    let mut rows = Vec::new();
    for name in ["primary", "secondary"] {
        let window = &body["rate_limit"][format!("{name}_window")];
        let Some(used) =
            number(&window["used_percent"]).filter(|value| (0.0..=100.).contains(value))
        else {
            continue;
        };
        let minutes = window["limit_window_seconds"]
            .as_u64()
            .map(|seconds| seconds / 60);
        let mut line = codex_line(name, minutes, used);
        line.reset_at = window["reset_at"]
            .as_u64()
            .filter(|time| *time > 0)
            .or_else(|| now.checked_add(window["reset_after_seconds"].as_u64()?));
        rows.push(line);
    }
    let credits = &body["credits"];
    if credits["unlimited"] == true {
        rows.push(Line::new("Credits", "Unlimited"));
    } else if let Some(balance) = number(&credits["balance"]) {
        rows.push(Line::new("Credits", money(balance)));
    }
    rows
}

pub(super) fn headers<'a>(get: impl Fn(&str) -> Option<&'a str>, now: u64) -> Vec<Line> {
    let mut rows = Vec::new();
    for window in ["primary", "secondary"] {
        let prefix = format!("x-codex-{window}");
        let Some(used) = get(&format!("{prefix}-used-percent"))
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|n| (0.0..=100.).contains(n))
        else {
            continue;
        };
        let minutes = get(&format!("{prefix}-window-minutes")).and_then(|v| v.parse::<u64>().ok());
        let mut line = codex_line(window, minutes, used);
        if let Some(reset) = get(&format!("{prefix}-reset-at")).and_then(|v| v.parse::<u64>().ok())
        {
            line.reset_at = Some(reset.max(now));
        }
        rows.push(line);
    }
    if get("x-codex-credits-unlimited") == Some("true") {
        rows.push(Line::new("Credits", "Unlimited"));
    } else if let Some(balance) = get("x-codex-credits-balance")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|n| n.is_finite())
    {
        rows.push(Line::new("Credits", money(balance)));
    }
    for (kind, title) in [
        ("requests", "Requests"),
        ("tokens", "Tokens"),
        ("input-tokens", "Input tokens"),
        ("output-tokens", "Output tokens"),
        ("project-tokens", "Project tokens"),
    ] {
        for prefix in [
            format!("anthropic-ratelimit-{kind}-"),
            "x-ratelimit-".to_string(),
        ] {
            let field = |name: &str| {
                if prefix.starts_with("x-") {
                    format!("{prefix}{name}-{kind}")
                } else {
                    format!("{prefix}{name}")
                }
            };
            let Some(left) = get(&field("remaining")).and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            let mut line = Line::new(title, format!("{left} left"));
            if let Some(limit) = get(&field("limit")).and_then(|v| v.parse::<u64>().ok()) {
                line = line.remaining(left as f64, limit as f64);
                line.value = format!("{left} / {limit} left");
            }
            if let Some(reset) = get(&field("reset")).filter(|v| {
                v.len() <= 32
                    && v.bytes()
                        .all(|c| c.is_ascii_digit() || b".:-+TZdhms".contains(&c))
            }) {
                line.reset = Some(format!("Reset reported: {reset}"));
            }
            rows.push(line);
            break;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chatgpt_before_first_message() {
        let rows = chatgpt_usage(
            &json!({"rate_limit":{
            "primary_window":{"used_percent":22,"limit_window_seconds":18000,"reset_after_seconds":90},
            "secondary_window":{"used_percent":75,"limit_window_seconds":604800,"reset_at":150}},
            "credits":{"balance":"2.3"}}),
            100,
        );
        assert_eq!(
            rows.first().map(|line| line.label.as_str()),
            Some("5-hour window")
        );
        assert_eq!(fraction_left(&rows, 100), Some(0.25));
        assert_eq!(fraction_left(&rows, 150), Some(0.78));
        assert_eq!(fraction_left(&rows, 190), None);
        assert_eq!(
            fraction_left(&chatgpt_usage(&json!({"rate_limit":null}), 0), 0),
            None
        );
    }

    #[test]
    fn lowest_active_limit() {
        let mut window = Line::new("Window", "").remaining(0., 100.);
        window.reset_at = Some(10);
        let rows = [
            Line::new("Balance", "$1"),
            Line::new("Tokens", "").remaining(25., 100.),
            Line::new("Requests", "").remaining(78., 100.),
            window,
        ];
        assert_eq!(fraction_left(&rows, 9), Some(0.));
        assert_eq!(fraction_left(&rows, 10), Some(0.25));
        assert_eq!(fraction_left(&[Line::new("Balance", "$1")], 10), None);
    }

    #[test]
    fn only_official_balance_endpoints() {
        assert!(
            Service::DeepSeek
                .endpoint("https://api.deepseek.com/v1/")
                .is_some()
        );
        for service in [Service::DeepSeek, Service::OpenRouter, Service::Vercel] {
            assert_eq!(service.endpoint("https://custom.example.org/v1"), None);
        }
    }

    #[test]
    fn zero_balance_and_missing_balance_are_different() {
        let rows = Service::DeepSeek.parse(&json!({"balance_infos":[{"currency":"CNY","total_balance":"0.00","granted_balance":"NaN"}]}));
        assert_eq!(rows, vec![Line::new("Balance", "0.00 CNY")]);
        assert!(Service::DeepSeek.parse(&json!({})).is_empty());
    }

    #[test]
    fn separate_key_and_account_budget() {
        let rows = Service::OpenRouter
            .parse(&json!({"data":{"limit_remaining":0,"limit":5,"limit_reset":"monthly"}}));
        assert_eq!(rows.first().and_then(|row| row.fraction_left), Some(0.));
        assert_eq!(
            account_balance(&json!({"data":{"total_credits":50,"total_usage":12.5}})),
            Some(Line::new("Account balance", "$37.50"))
        );
        assert_eq!(account_balance(&json!({})), None);
        assert_eq!(
            Service::OpenRouter.parse(&json!({"data":{"limit":null}})),
            vec![Line::new("Key cap", "Not set")]
        );
    }

    #[test]
    fn vercel_numeric_strings() {
        assert_eq!(
            Service::Vercel.parse(&json!({"balance":"12.50","total_used":"0"})),
            vec![
                Line::new("Team balance", "$12.50"),
                Line::new("Lifetime spend", "$0.00")
            ]
        );
    }

    #[test]
    fn copilot_premium_and_unlimited() {
        let rows = Service::Copilot.parse(&json!({"quota_snapshots":{"premium_interactions":{"percent_remaining":25},"chat":{"unlimited":true}}}));
        assert_eq!(rows.first().and_then(|line| line.fraction_left), Some(0.25));
        assert_eq!(
            rows.last().map(|line| line.value.as_str()),
            Some("Unlimited")
        );
    }

    #[test]
    fn codex_windows_are_reported_not_assumed() {
        let rows = headers(
            |name| match name {
                "x-codex-primary-used-percent" => Some("27.5"),
                "x-codex-primary-window-minutes" => Some("120"),
                "x-codex-primary-reset-at" => Some("4600"),
                "x-codex-secondary-used-percent" => Some("100"),
                "x-codex-secondary-window-minutes" => Some("10080"),
                _ => None,
            },
            1000,
        );
        assert_eq!(
            rows.first().map(|line| line.label.as_str()),
            Some("2-hour window")
        );
        assert_eq!(
            rows.first().map(|line| line.value.as_str()),
            Some("72.5% left")
        );
        assert_eq!(rows.last().and_then(|line| line.fraction_left), Some(0.));
        assert_eq!(rows.first().and_then(|line| line.reset_at), Some(4600));
        assert!(headers(|_| None, 1000).is_empty());
    }

    #[test]
    fn openai_and_anthropic_headers() {
        let rows = headers(
            |name| match name {
                "x-ratelimit-remaining-requests" => Some("1"),
                "x-ratelimit-limit-requests" => Some("4"),
                "anthropic-ratelimit-output-tokens-remaining" => Some("0"),
                "anthropic-ratelimit-output-tokens-reset" => Some("2026-12-31T00:00:00Z"),
                _ => None,
            },
            0,
        );
        assert_eq!(rows.first().and_then(|line| line.fraction_left), Some(0.25));
        assert_eq!(rows.last().map(|line| line.value.as_str()), Some("0 left"));
        assert!(rows.last().is_some_and(|line| line.reset.is_some()));
    }
}
