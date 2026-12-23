//! Classification of non-2xx HTTP responses from Google's Interactions
//! `:createPerUserQuota` endpoint.
//!
//! External premise: Google's per-user quota endpoint returns errors as a JSON
//! object, a JSON array of `google.rpc.Status` objects (401 / gateway 403), or
//! an SSE `event: error` frame. Only per-minute 429s are retryable; monthly
//! allowance 429s and 0-limit / model-not-on-plan responses must fail at once.
//! Google sends a short default `Retry-After` (e.g. 30 s) when it has no reset
//! time; only values >= 300 s represent an allowance reset window.

use gents_protocol::google_ai_ultra_oauth::{GUIDE_URL, UPGRADE_URL};
use serde_json::Value;

const SIGN_IN_AGAIN: &str = "Run `gents accounts login google` to sign in again.";
const MIN_RESET_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleInteractionsError {
    pub message: String,
    pub retryable: bool,
    pub usage_exhausted: bool,
    pub reset_secs: Option<u64>,
    pub quota_window: Option<&'static str>,
}

struct ParsedErrorBody {
    message: String,
    reason: Option<String>,
    quota_window: Option<&'static str>,
    quota_limit: Option<i64>,
    retry_delay_secs: Option<u64>,
}

/// What one 429 states, as read from its body and headers.
pub(super) struct RateLimitFacts<'a> {
    pub(super) allowance_window: Option<&'a str>,
    pub(super) stated_window: Option<&'a str>,
    pub(super) stated_zero_limit: bool,
    pub(super) upgrade_asked: bool,
    pub(super) quota_limit_zero: bool,
    pub(super) quota_window: Option<&'a str>,
    pub(super) retry_after_secs: Option<u64>,
    pub(super) retry_delay_secs: Option<u64>,
}

pub(super) enum RateLimitKind<'a> {
    PerMinute,
    NotOnPlan,
    Allowance {
        explained: bool,
        reset_secs: Option<u64>,
        window: &'a str,
    },
}

/// Classifies a non-2xx Google Interactions HTTP response body + status into
/// Google's text plus an actionable hint and retry/quota flags.
///
/// External premise: Google Interactions API error wire formats and per-user
/// quota classifier rules.
pub fn classify_http_error(
    status: u16,
    retry_after_secs: Option<u64>,
    body: &str,
    model_id: &str,
) -> GoogleInteractionsError {
    let parsed = parse_error_body(body);
    let format_msg = |hint: Option<String>| -> String {
        let mut parts = vec![status.to_string()];
        if !parsed.message.is_empty() {
            parts.push(parsed.message.clone());
        }
        if let Some(hint) = hint.filter(|h| !h.is_empty()) {
            parts.push(hint);
        }
        parts.join(" ")
    };

    if status == 429 {
        return match RateLimitFacts::observe(&parsed, retry_after_secs).classify() {
            RateLimitKind::PerMinute => GoogleInteractionsError {
                message: format_msg(None),
                retryable: true,
                usage_exhausted: false,
                reset_secs: None,
                quota_window: None,
            },
            RateLimitKind::NotOnPlan => GoogleInteractionsError {
                message: not_on_plan(model_id),
                retryable: false,
                usage_exhausted: false,
                reset_secs: None,
                quota_window: None,
            },
            RateLimitKind::Allowance {
                explained,
                reset_secs,
                window,
            } => {
                let resets_in = reset_secs.map(format_duration);
                let learn_more = format!("Learn more: {GUIDE_URL}");
                let hint = if explained {
                    match resets_in {
                        Some(duration) => format!("Resets in {duration}. {learn_more}"),
                        None => learn_more,
                    }
                } else {
                    match resets_in {
                        Some(duration) => format!(
                            "Monthly Google AI Ultra allowance reached (resets in {duration}). Use a Gemini API key until then. {learn_more}"
                        ),
                        None => format!(
                            "Monthly Google AI Ultra allowance reached. Use a Gemini API key until then. {learn_more}"
                        ),
                    }
                };
                GoogleInteractionsError {
                    message: format_msg(Some(hint)),
                    retryable: false,
                    usage_exhausted: true,
                    reset_secs,
                    quota_window: Some(window),
                }
            }
        };
    }

    let hint = hint_for(status, &parsed, model_id);
    let retryable = matches!(status, 500..=599 | 408);
    GoogleInteractionsError {
        message: format_msg(hint),
        retryable,
        usage_exhausted: false,
        reset_secs: None,
        quota_window: None,
    }
}

fn allowance_message_window(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    let (window, rest) = if let Some((_, after)) = lower.split_once("reached your monthly") {
        ("monthly", after)
    } else if let Some((_, after)) = lower.split_once("reached today's") {
        ("daily", after)
    } else {
        return None;
    };
    (rest.contains("allowance") || rest.contains("limit")).then_some(window)
}

/// Parses `"rate limit exceeded ... ([limit: N ]{tokens|requests|usage|allowance} per <window>)"`.
/// Returns `Some((is_zero_limit, window_label))` when matched; the label is
/// `None` for a window other than a month or a day.
fn sanitized_allowance_match(message: &str) -> Option<(bool, Option<&'static str>)> {
    let lower = message.to_ascii_lowercase();
    let idx = lower.find("rate limit exceeded")?;
    let after = &lower[idx..];
    let open = after.find('(')?;
    let close = after[open + 1..].find(')')?;
    let inside = &after[open + 1..open + 1 + close];
    let has_unit = ["tokens", "requests", "usage", "allowance"]
        .iter()
        .any(|unit| inside.contains(unit));
    let window = if inside.contains("per month") {
        Some("monthly")
    } else if inside.contains("per day") {
        Some("daily")
    } else {
        None
    };
    if !has_unit {
        return None;
    }
    let zero_limit = inside
        .strip_prefix("limit:")
        .is_some_and(|rest| rest.split_whitespace().next().is_some_and(|num| num == "0"));
    Some((zero_limit, window))
}

impl RateLimitFacts<'static> {
    /// External premise: Google Interactions 429 responses sometimes convey
    /// zero-limit tier rejections only through the wire message text
    /// ("Please upgrade your tier" without "Please retry in").
    fn observe(parsed: &ParsedErrorBody, retry_after_secs: Option<u64>) -> Self {
        let stated = sanitized_allowance_match(&parsed.message);
        Self {
            allowance_window: allowance_message_window(&parsed.message),
            stated_window: stated.and_then(|(_, window)| window),
            stated_zero_limit: stated.is_some_and(|(zero, _)| zero),
            upgrade_asked: parsed.message.contains("Please upgrade your tier")
                && !parsed.message.contains("Please retry in"),
            quota_limit_zero: parsed.quota_limit == Some(0),
            quota_window: parsed.quota_window,
            retry_after_secs,
            retry_delay_secs: parsed.retry_delay_secs,
        }
    }
}

impl<'a> RateLimitFacts<'a> {
    pub(super) fn classify(&self) -> RateLimitKind<'a> {
        let allowance_message = self.allowance_window.is_some();
        let zero_stated = self.stated_zero_limit;
        let upgrade_only = self.upgrade_asked && self.retry_after_secs.is_none();
        if zero_stated || (!allowance_message && (self.quota_limit_zero || upgrade_only)) {
            return RateLimitKind::NotOnPlan;
        }
        let reset_secs = self
            .retry_after_secs
            .filter(|&secs| secs >= MIN_RESET_SECONDS)
            .or_else(|| {
                self.retry_delay_secs
                    .filter(|&secs| secs >= MIN_RESET_SECONDS)
            });
        if allowance_message
            || self.stated_window.is_some()
            || self.quota_window.is_some()
            || reset_secs.is_some()
        {
            return RateLimitKind::Allowance {
                explained: allowance_message,
                reset_secs,
                window: self
                    .quota_window
                    .or(self.allowance_window)
                    .or(self.stated_window)
                    .unwrap_or("monthly"),
            };
        }
        RateLimitKind::PerMinute
    }
}

/// External premise: flat Google Interactions 400/403 error bodies omit
/// `google.rpc.ErrorInfo`, so unsupported models, insufficient scopes, and
/// unauthorized OAuth clients must also be recognized from Google's wire text.
fn hint_for(status: u16, parsed: &ParsedErrorBody, model_id: &str) -> Option<String> {
    let lower = parsed.message.to_ascii_lowercase();
    if status == 400
        && (lower.contains("not supported for per-user quota")
            || lower.contains("isn't supported for this request")
            || lower.contains("aren't supported for this request"))
    {
        return Some(not_on_plan(model_id));
    }
    if status == 401 {
        return Some(SIGN_IN_AGAIN.to_owned());
    }
    if status == 403
        && (parsed.reason.as_deref() == Some("ACCESS_TOKEN_SCOPE_INSUFFICIENT")
            || lower.contains("insufficient authentication scopes"))
    {
        return Some(SIGN_IN_AGAIN.to_owned());
    }
    if status == 403
        && (parsed.reason.as_deref() == Some("SERVICE_DISABLED")
            || lower.contains("oauth client is not authorized"))
    {
        return Some("The Google AI Ultra plan is currently unavailable in Gents.".to_owned());
    }
    if status == 402 || status == 403 {
        return Some(format!(
            "Your Google account does not have an eligible Google AI Ultra plan. Upgrade at {UPGRADE_URL}, or use a Gemini API key."
        ));
    }
    None
}

fn not_on_plan(model_id: &str) -> String {
    format!("{model_id} is not available on the Google AI Ultra plan. Choose another model.")
}

fn format_duration(seconds: u64) -> String {
    let total_minutes = seconds.div_ceil(60);
    let days = total_minutes / 1440;
    let hours = (total_minutes % 1440) / 60;
    let minutes = total_minutes % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

fn parse_error_body(body: &str) -> ParsedErrorBody {
    let trimmed = body.trim();
    let json_text = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        Some(trimmed)
    } else {
        trimmed
            .lines()
            .find_map(|line| line.strip_prefix("data:").map(str::trim))
    };
    let parsed: Value = match json_text.and_then(|text| serde_json::from_str(text).ok()) {
        Some(value) => value,
        None => {
            return ParsedErrorBody {
                message: trimmed.to_owned(),
                reason: None,
                quota_window: None,
                quota_limit: None,
                retry_delay_secs: None,
            };
        }
    };
    let first = parsed
        .as_array()
        .and_then(|arr| arr.first())
        .unwrap_or(&parsed);
    let Some(error) = first.get("error").filter(|v| v.is_object()) else {
        return ParsedErrorBody {
            message: trimmed.to_owned(),
            reason: None,
            quota_window: None,
            quota_limit: None,
            retry_delay_secs: None,
        };
    };
    let Some(message) = error.get("message").and_then(Value::as_str) else {
        return ParsedErrorBody {
            message: trimmed.to_owned(),
            reason: None,
            quota_window: None,
            quota_limit: None,
            retry_delay_secs: None,
        };
    };

    let details = error
        .get("details")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let reason = details.iter().find_map(|detail| {
        let kind = detail.get("@type").and_then(Value::as_str)?;
        kind.ends_with("google.rpc.ErrorInfo")
            .then(|| {
                detail
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten()
    });

    let violations = details
        .iter()
        .find_map(|detail| {
            let kind = detail.get("@type").and_then(Value::as_str)?;
            kind.ends_with("google.rpc.QuotaFailure")
                .then(|| detail.get("violations").and_then(Value::as_array))
                .flatten()
        })
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let quota_window_for = |v: &Value| -> Option<&'static str> {
        let id = v.get("quotaId").and_then(Value::as_str)?;
        if id.contains("Month") || id.contains("Per30Days") {
            Some("monthly")
        } else if id.contains("Week") {
            Some("weekly")
        } else if id.contains("PerDay") {
            Some("daily")
        } else {
            None
        }
    };
    let violation = violations
        .iter()
        .find(|v| quota_window_for(v).is_some())
        .or_else(|| violations.first());
    let quota_window = violation.and_then(quota_window_for);
    let quota_limit = violation.and_then(|v| {
        let val = v.get("quotaValue")?;
        val.as_i64()
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });

    let retry_delay_secs = details.iter().find_map(|detail| {
        let kind = detail.get("@type").and_then(Value::as_str)?;
        if !kind.ends_with("google.rpc.RetryInfo") {
            return None;
        }
        let raw = detail.get("retryDelay").and_then(Value::as_str)?.trim();
        let secs = raw.strip_suffix('s')?.trim().parse::<f64>().ok()?;
        (secs.is_finite() && secs >= 0.0).then_some(secs.ceil() as u64)
    });

    ParsedErrorBody {
        message: message.to_owned(),
        reason,
        quota_window,
        quota_limit,
        retry_delay_secs,
    }
}
