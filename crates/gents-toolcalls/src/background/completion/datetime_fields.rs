use super::*;

pub(crate) fn push_datetime_field(
    fields: &mut Vec<String>,
    omit: &[&str],
    field: &'static str,
    value: Option<&str>,
) {
    if omit.contains(&field) {
        return;
    }
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return;
    };
    // Re-supplied DateTime fields must round-trip exactly: `started_at` is
    // part of the background listing order, so truncating it reorders rows.
    let value = DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
        .unwrap_or_else(|_| value.to_string());
    fields.push(format!(r#"{field}: "{}""#, escape_graphql_string(&value)));
}
