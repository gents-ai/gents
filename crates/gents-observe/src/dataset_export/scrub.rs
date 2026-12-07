use std::collections::BTreeMap;

use super::types::{DatasetExportError, DatasetRow, ExportRowDecision};

/// Lean `Observe.DatasetExport.decideExportRow`.
pub fn decide_export_row(
    scan_available: bool,
    has_detections: bool,
    redaction_valid: bool,
) -> ExportRowDecision {
    if !scan_available {
        ExportRowDecision::RefuseUnscanned
    } else if !has_detections {
        ExportRowDecision::EmitClean
    } else if redaction_valid {
        ExportRowDecision::EmitRedacted
    } else {
        ExportRowDecision::HoldBack
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubOutcome {
    pub decision: ExportRowDecision,
    pub redaction_counts: BTreeMap<String, usize>,
    pub hold_back_reason: Option<String>,
}

#[derive(Debug, Default)]
struct ScrubAccumulator {
    counts: BTreeMap<String, usize>,
    unredactable_reasons: Vec<String>,
}

impl ScrubAccumulator {
    fn record(&mut self, kind: &str) {
        *self.counts.entry(kind.to_owned()).or_insert(0) += 1;
    }

    fn record_unredactable(&mut self, reason: impl Into<String>) {
        self.unredactable_reasons.push(reason.into());
    }

    fn total_detections(&self) -> usize {
        self.counts.values().sum::<usize>() + self.unredactable_reasons.len()
    }
}

/// Scrubs a complete reconstructed row in place and verifies the post-redaction
/// serialized payload so residual or unredactable secrets fail closed.
pub fn scrub_row(
    row: &mut DatasetRow,
    scan_available: bool,
) -> Result<ScrubOutcome, DatasetExportError> {
    if !scan_available {
        let decision = decide_export_row(false, false, false);
        debug_assert_eq!(decision, ExportRowDecision::RefuseUnscanned);
        return Err(DatasetExportError::ScannerUnavailable);
    }

    let mut acc = ScrubAccumulator::default();
    for message in &mut row.messages {
        if let Some(content) = message.content.as_mut() {
            *content = scrub_text(content, &mut acc);
        }
        if let Some(reasoning) = message.reasoning.as_mut() {
            *reasoning = scrub_text(reasoning, &mut acc);
        }
        for call in &mut message.tool_calls {
            call.function.arguments = scrub_text(&call.function.arguments, &mut acc);
        }
    }
    if let Some(repo_name) = row.metadata.repo_name.as_mut() {
        *repo_name = scrub_text(repo_name, &mut acc);
    }
    if let Some(branch) = row.metadata.git_branch.as_mut() {
        *branch = scrub_text(branch, &mut acc);
    }
    for tag in &mut row.metadata.tags {
        *tag = scrub_text(tag, &mut acc);
    }

    let has_detections = acc.total_detections() > 0;
    let mut hold_back_reason = acc.unredactable_reasons.first().cloned();

    let residual = detect_residual_secrets(row)?;
    if let Some(kind) = residual {
        if hold_back_reason.is_none() {
            hold_back_reason = Some(format!(
                "residual {kind} remained after post-redaction verification"
            ));
        }
    }

    let redaction_valid = hold_back_reason.is_none();
    let effective_detections = has_detections || !redaction_valid;
    let decision = decide_export_row(true, effective_detections, redaction_valid);

    row.metadata.redacted = decision == ExportRowDecision::EmitRedacted;
    row.metadata.redaction_counts = acc.counts.clone();

    Ok(ScrubOutcome {
        decision,
        redaction_counts: acc.counts,
        hold_back_reason,
    })
}

fn detect_residual_secrets(row: &DatasetRow) -> Result<Option<&'static str>, DatasetExportError> {
    let serialized = serde_json::to_string(&row.messages)?;
    if serialized.contains("PRIVATE KEY-----") {
        return Ok(Some("private_key"));
    }
    if contains_known_api_key(&serialized) {
        return Ok(Some("api_key"));
    }
    if contains_jwt(&serialized) {
        return Ok(Some("jwt"));
    }
    if contains_credential_url(&serialized) {
        return Ok(Some("credential_url"));
    }
    if contains_auth_header(&serialized) {
        return Ok(Some("auth_header"));
    }
    Ok(None)
}

fn scrub_text(input: &str, acc: &mut ScrubAccumulator) -> String {
    let s = scrub_pem_private_keys(input, acc);
    let s = scrub_credential_urls(&s, acc);
    let s = scrub_auth_headers(&s, acc);
    let s = scrub_secret_assignments(&s, acc);
    let s = scrub_jwts(&s, acc);
    let s = scrub_api_keys(&s, acc);
    let s = scrub_emails(&s, acc);
    scrub_home_paths(&s, acc)
}

fn scrub_pem_private_keys(input: &str, acc: &mut ScrubAccumulator) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin_pos) = rest.find("-----BEGIN ") {
        let after_begin = &rest[begin_pos..];
        let Some(header_end_rel) = after_begin.find("-----") else {
            out.push_str(rest);
            return out;
        };
        let header_line_start = begin_pos;
        let Some(second_marker_rel) = after_begin[header_end_rel + 5..].find("-----") else {
            out.push_str(rest);
            return out;
        };
        let header_end = begin_pos + header_end_rel + 5 + second_marker_rel + 5;
        let header = &rest[header_line_start..header_end];
        if !header.contains("PRIVATE KEY") {
            out.push_str(&rest[..header_end]);
            rest = &rest[header_end..];
            continue;
        }
        out.push_str(&rest[..begin_pos]);
        let body_and_tail = &rest[header_end..];
        if let Some(end_marker_start) = body_and_tail.find("-----END ") {
            let after_end = &body_and_tail[end_marker_start + 9..];
            if let Some(end_close) = after_end.find("-----") {
                let end_label = &after_end[..end_close];
                if end_label.contains("PRIVATE KEY") {
                    acc.record("private_key");
                    out.push_str("[REDACTED:private_key]");
                    rest = &after_end[end_close + 5..];
                    continue;
                }
            }
        }
        // Unclosed PEM private key block cannot be safely truncated; fail closed via hold-back.
        acc.record_unredactable("unterminated PEM private key block");
        out.push_str(&rest[begin_pos..]);
        return out;
    }
    out.push_str(rest);
    out
}

const URL_SCHEMES: &[&str] = &[
    "https://",
    "http://",
    "postgresql://",
    "postgres://",
    "mysql://",
    "mongodb+srv://",
    "mongodb://",
    "rediss://",
    "redis://",
    "amqps://",
    "amqp://",
    "ftp://",
    "ssh://",
];

fn contains_credential_url(input: &str) -> bool {
    let mut probe = ScrubAccumulator::default();
    let _ = scrub_credential_urls(input, &mut probe);
    probe.total_detections() > 0
}

fn starts_with_ascii_ignore_case(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    bytes
        .get(pos..pos + needle.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
}

fn scrub_credential_urls(input: &str, acc: &mut ScrubAccumulator) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let mut matched_scheme = None;
        for scheme in URL_SCHEMES {
            if starts_with_ascii_ignore_case(bytes, i, scheme.as_bytes()) {
                matched_scheme = Some(scheme.len());
                break;
            }
        }
        let Some(scheme_len) = matched_scheme else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        };
        let authority_start = i + scheme_len;
        let mut end = authority_start;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !matches!(bytes[end], b'"' | b'\'' | b')' | b'>' | b']' | b'`')
        {
            end += 1;
        }
        let url_tail = &input[authority_start..end];
        let authority_end = url_tail.find(['/', '?', '#']).unwrap_or(url_tail.len());
        let authority = &url_tail[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            if let Some(colon_pos) = userinfo.find(':') {
                let password = &userinfo[colon_pos + 1..];
                if !password.is_empty() && !password.starts_with("[REDACTED:") {
                    acc.record("credential_url");
                    out.push_str(&input[i..authority_start]);
                    out.push_str("[REDACTED:credential_url]");
                    out.push_str(&authority[at_pos..]);
                    i = authority_start + authority_end;
                    continue;
                }
            }
        }
        out.push_str(&input[i..authority_start]);
        i = authority_start;
    }
    out
}

fn contains_auth_header(input: &str) -> bool {
    let mut probe = ScrubAccumulator::default();
    let _ = scrub_auth_headers(input, &mut probe);
    probe.total_detections() > 0
}

fn scrub_auth_headers(input: &str, acc: &mut ScrubAccumulator) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let needle = b"authorization:";
    while i < input.len() {
        if starts_with_ascii_ignore_case(bytes, i, needle) && is_word_boundary_before(input, i) {
            let after_colon = i + needle.len();
            let ws_len = input[after_colon..]
                .bytes()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            let scheme_start = after_colon + ws_len;
            let scheme = ["bearer ", "basic ", "token "]
                .into_iter()
                .find(|s| starts_with_ascii_ignore_case(bytes, scheme_start, s.as_bytes()));
            if let Some(scheme_str) = scheme {
                let val_start = scheme_start + scheme_str.len();
                let val_len = input[val_start..]
                    .bytes()
                    .take_while(|b| is_header_token_byte(*b))
                    .count();
                let value = &input[val_start..val_start + val_len];
                if val_len >= 8 && !is_placeholder_value(value) {
                    acc.record("auth_header");
                    out.push_str(&input[i..val_start]);
                    out.push_str("[REDACTED:auth_header]");
                    i = val_start + val_len;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const SECRET_KEY_SUFFIXES: &[&str] = &[
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "auth_token",
    "client_secret",
    "secret_key",
    "secret_access_key",
    "private_key",
    "password",
    "passwd",
];

fn scrub_secret_assignments(input: &str, acc: &mut ScrubAccumulator) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && is_ident_boundary_before(input, i) {
            let key_start = i;
            let mut key_end = i;
            while key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric() || matches!(bytes[key_end], b'_' | b'-'))
            {
                key_end += 1;
            }
            let key = &input[key_start..key_end];
            let key_lower = key.to_ascii_lowercase().replace('-', "_");
            let matches_secret_key = SECRET_KEY_SUFFIXES.iter().any(|suffix| {
                key_lower == *suffix
                    || key_lower
                        .strip_suffix(suffix)
                        .is_some_and(|prefix| prefix.ends_with('_'))
            });
            if matches_secret_key {
                let mut j = key_end;
                if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
                    j += 1;
                }
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < bytes.len() && matches!(bytes[j], b'=' | b':') {
                    j += 1;
                    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                        j += 1;
                    }
                    let quote = if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
                        let q = bytes[j];
                        j += 1;
                        Some(q)
                    } else {
                        None
                    };
                    let val_start = j;
                    let mut val_end = val_start;
                    if let Some(q) = quote {
                        while val_end < bytes.len()
                            && bytes[val_end] != q
                            && bytes[val_end] != b'\n'
                        {
                            val_end += 1;
                        }
                    } else {
                        while val_end < bytes.len()
                            && !bytes[val_end].is_ascii_whitespace()
                            && !matches!(
                                bytes[val_end],
                                b',' | b';' | b')' | b'}' | b']' | b'"' | b'\''
                            )
                        {
                            val_end += 1;
                        }
                    }
                    let value = &input[val_start..val_end];
                    if value.len() >= 12
                        && !is_placeholder_value(value)
                        && value.bytes().all(|b| !b.is_ascii_control() && b != b' ')
                    {
                        acc.record("secret_assignment");
                        out.push_str(&input[key_start..val_start]);
                        out.push_str("[REDACTED:secret_assignment]");
                        i = val_end;
                        continue;
                    }
                }
            }
            out.push_str(key);
            i = key_end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn contains_jwt(input: &str) -> bool {
    let mut probe = ScrubAccumulator::default();
    let _ = scrub_jwts(input, &mut probe);
    probe.total_detections() > 0
}

fn scrub_jwts(input: &str, acc: &mut ScrubAccumulator) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with("eyJ") && is_token_boundary_before(input, i) {
            if let Some(len) = match_jwt(&input[i..]) {
                acc.record("jwt");
                out.push_str("[REDACTED:jwt]");
                i += len;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_jwt(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let seg1 = bytes.iter().take_while(|b| is_b64url(**b)).count();
    if seg1 < 10 || bytes.get(seg1) != Some(&b'.') {
        return None;
    }
    let after1 = &bytes[seg1 + 1..];
    if !after1.starts_with(b"eyJ") {
        return None;
    }
    let seg2 = after1.iter().take_while(|b| is_b64url(**b)).count();
    if seg2 < 10 || after1.get(seg2) != Some(&b'.') {
        return None;
    }
    let after2 = &after1[seg2 + 1..];
    let seg3 = after2.iter().take_while(|b| is_b64url(**b)).count();
    if seg3 < 10 {
        return None;
    }
    Some(seg1 + 1 + seg2 + 1 + seg3)
}

struct PrefixSpec {
    prefix: &'static str,
    min_total_len: usize,
    exact_len: Option<usize>,
    uppercase_alnum_only: bool,
    require_second_dot: bool,
}

const API_KEY_SPECS: &[PrefixSpec] = &[
    PrefixSpec {
        prefix: "sk-ant-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "sk-proj-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "sk-svcacct-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "sk-or-v1-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "sk-live-",
        min_total_len: 20,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "sk-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "github_pat_",
        min_total_len: 30,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "ghp_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "gho_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "ghu_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "ghs_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "ghr_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "xoxb-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "xoxp-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "xoxa-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "xoxr-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "AIza",
        min_total_len: 35,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "AKIA",
        min_total_len: 20,
        exact_len: Some(20),
        uppercase_alnum_only: true,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "ASIA",
        min_total_len: 20,
        exact_len: Some(20),
        uppercase_alnum_only: true,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "hf_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "npm_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "pypi-",
        min_total_len: 28,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "glpat-",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "SG.",
        min_total_len: 28,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: true,
    },
    PrefixSpec {
        prefix: "pk_live_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
    PrefixSpec {
        prefix: "rk_live_",
        min_total_len: 24,
        exact_len: None,
        uppercase_alnum_only: false,
        require_second_dot: false,
    },
];

fn contains_known_api_key(input: &str) -> bool {
    let mut probe = ScrubAccumulator::default();
    let _ = scrub_api_keys(input, &mut probe);
    probe.total_detections() > 0
}

fn scrub_api_keys(input: &str, acc: &mut ScrubAccumulator) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if is_token_boundary_before(input, i) {
            if let Some(len) = match_api_key(&input[i..]) {
                acc.record("api_key");
                out.push_str("[REDACTED:api_key]");
                i += len;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_api_key(slice: &str) -> Option<usize> {
    for spec in API_KEY_SPECS {
        if !slice.starts_with(spec.prefix) {
            continue;
        }
        let bytes = slice.as_bytes();
        let mut end = spec.prefix.len();
        while end < bytes.len() {
            let b = bytes[end];
            let valid = if spec.uppercase_alnum_only {
                b.is_ascii_uppercase() || b.is_ascii_digit()
            } else if spec.require_second_dot {
                is_api_token_byte(b) || b == b'.'
            } else {
                is_api_token_byte(b)
            };
            if !valid {
                break;
            }
            end += 1;
        }
        if let Some(exact) = spec.exact_len {
            if end != exact {
                continue;
            }
            if bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric()) {
                continue;
            }
        }
        if end < spec.min_total_len {
            continue;
        }
        let candidate = &slice[..end];
        if spec.require_second_dot && !candidate[spec.prefix.len()..].contains('.') {
            continue;
        }
        let suffix = &candidate[spec.prefix.len()..];
        if suffix.bytes().all(|b| b == b'x' || b == b'X' || b == b'*') {
            continue;
        }
        return Some(end);
    }
    None
}

fn scrub_emails(input: &str, acc: &mut ScrubAccumulator) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_email_local_byte(bytes[i]) && is_email_boundary_before(input, i) {
            if let Some((end, local, domain)) = match_email(&input[i..]) {
                if !is_non_pii_email(local, domain) {
                    acc.record("email");
                    out.push_str("[REDACTED:email]");
                    i += end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_email(slice: &str) -> Option<(usize, &str, &str)> {
    let bytes = slice.as_bytes();
    let mut local_end = 0;
    while local_end < bytes.len() && is_email_local_byte(bytes[local_end]) {
        local_end += 1;
    }
    if local_end == 0 || local_end > 64 || bytes.get(local_end) != Some(&b'@') {
        return None;
    }
    let local = &slice[..local_end];
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return None;
    }
    let domain_start = local_end + 1;
    let mut domain_end = domain_start;
    while domain_end < bytes.len() && is_email_domain_byte(bytes[domain_end]) {
        domain_end += 1;
    }
    while domain_end > domain_start && bytes[domain_end - 1] == b'.' {
        domain_end -= 1;
    }
    let domain = &slice[domain_start..domain_end];
    if domain.len() < 4 || !domain.contains('.') || domain.starts_with('.') || domain.contains("..")
    {
        return None;
    }
    let tld = domain.rsplit('.').next()?;
    if tld.len() < 2 || tld.len() > 12 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    if bytes
        .get(domain_end)
        .is_some_and(|b| *b == b'/' || *b == b':')
    {
        // Avoid rewriting SSH URLs (`git@github.com:org/repo`) or scoped URLs.
        return None;
    }
    Some((domain_end, local, domain))
}

fn is_non_pii_email(local: &str, domain: &str) -> bool {
    let local_l = local.to_ascii_lowercase();
    let domain_l = domain.to_ascii_lowercase();
    local_l == "git"
        || domain_l == "example.com"
        || domain_l == "example.org"
        || domain_l == "example.net"
        || domain_l == "localhost.localdomain"
        || domain_l.ends_with(".invalid")
}

fn scrub_home_paths(input: &str, acc: &mut ScrubAccumulator) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let matched = ["/Users/", "/home/", "C:\\Users\\", "c:\\Users\\"]
            .into_iter()
            .find(|prefix| input[i..].starts_with(prefix));
        if let Some(prefix) = matched {
            let sep = if prefix.contains('\\') { b'\\' } else { b'/' };
            let user_start = i + prefix.len();
            let rest = &input[user_start..];
            if !rest.starts_with("[REDACTED:") {
                let user_len = rest
                    .bytes()
                    .take_while(|b| {
                        *b != sep
                            && !b.is_ascii_whitespace()
                            && !matches!(*b, b'"' | b'\'' | b')' | b'>' | b']' | b'`' | b',' | b':')
                    })
                    .count();
                let username = &rest[..user_len];
                if !username.is_empty()
                    && !matches!(
                        username,
                        "Shared" | "Public" | "Default" | "root" | "user" | "username" | "you"
                    )
                {
                    acc.record("home_path");
                    out.push_str(prefix);
                    out.push_str("[REDACTED:home_path]");
                    i = user_start + user_len;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_word_boundary_before(input: &str, pos: usize) -> bool {
    pos == 0 || !input.as_bytes()[pos - 1].is_ascii_alphanumeric()
}

fn is_ident_boundary_before(input: &str, pos: usize) -> bool {
    pos == 0
        || !(input.as_bytes()[pos - 1].is_ascii_alphanumeric()
            || matches!(input.as_bytes()[pos - 1], b'_' | b'-'))
}

fn is_token_boundary_before(input: &str, pos: usize) -> bool {
    pos == 0
        || !(input.as_bytes()[pos - 1].is_ascii_alphanumeric()
            || matches!(input.as_bytes()[pos - 1], b'_' | b'-'))
}

fn is_email_boundary_before(input: &str, pos: usize) -> bool {
    pos == 0
        || !(is_email_local_byte(input.as_bytes()[pos - 1])
            || matches!(input.as_bytes()[pos - 1], b'/' | b'@'))
}

fn is_b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=')
}

fn is_api_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_header_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=' | b'~')
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn is_placeholder_value(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.starts_with("[REDACTED:")
        || value.starts_with('$')
        || value.starts_with('<')
        || value.starts_with('{')
        || lower.starts_with("your_")
        || lower.starts_with("replace_")
        || lower.starts_with("placeholder")
        || value.bytes().all(|b| b == b'*' || b == b'x' || b == b'X')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset_export::types::{DatasetMessage, DatasetRowMetadata};

    fn sample_row(user: &str, assistant: &str) -> DatasetRow {
        DatasetRow {
            messages: vec![
                DatasetMessage {
                    role: "user".to_owned(),
                    content: Some(user.to_owned()),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    reasoning: None,
                },
                DatasetMessage {
                    role: "assistant".to_owned(),
                    content: Some(assistant.to_owned()),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    reasoning: None,
                },
            ],
            metadata: DatasetRowMetadata {
                session_id: "sess-1".to_owned(),
                agent_did: "did:key:agent".to_owned(),
                source: "native".to_owned(),
                created_at: "2026-12-04T00:00:00Z".to_owned(),
                models: vec!["claude-sonnet-4-6".to_owned()],
                repo_name: Some("gents".to_owned()),
                git_branch: Some("main".to_owned()),
                reasoning_effort: None,
                tags: Vec::new(),
                turns: 1,
                verified: false,
                redacted: false,
                redaction_counts: BTreeMap::new(),
            },
        }
    }

    #[test]
    fn export_row_decision_matches_lean_model() {
        use gents_lean_vocab::families::observe_dataset_export_decide_export_row as fam;
        fam::replay(|input: &fam::Input| {
            decide_export_row(
                input.scan_available,
                input.has_detections,
                input.redaction_valid,
            )
        });
    }

    #[test]
    fn clean_row_emits_without_redaction() {
        let mut row = sample_row(
            "Explain how Rust lifetimes work with borrow checking.",
            "Lifetimes track how long references remain valid.",
        );
        let outcome = scrub_row(&mut row, true).unwrap();
        assert_eq!(outcome.decision, ExportRowDecision::EmitClean);
        assert!(!row.metadata.redacted);
        assert!(outcome.redaction_counts.is_empty());
    }

    #[test]
    fn secrets_and_pii_are_redacted_across_complete_turns() {
        let mut row = sample_row(
            "Check /Users/alice/work/app with key sk-ant-api03-1234567890abcdefghij and email alice@acme.io",
            "Used https://admin:s3cr3tPass!@db.internal:5432/prod and Authorization: Bearer tok_supersecret99887766",
        );
        let outcome = scrub_row(&mut row, true).unwrap();
        assert_eq!(outcome.decision, ExportRowDecision::EmitRedacted);
        assert!(row.metadata.redacted);
        let user = row.messages[0].content.as_deref().unwrap();
        let assistant = row.messages[1].content.as_deref().unwrap();
        assert!(!user.contains("alice"));
        assert!(!user.contains("sk-ant-"));
        assert!(user.contains("/Users/[REDACTED:home_path]/work/app"));
        assert!(user.contains("[REDACTED:api_key]"));
        assert!(user.contains("[REDACTED:email]"));
        assert!(!assistant.contains("s3cr3tPass"));
        assert!(!assistant.contains("tok_supersecret"));
        assert!(assistant.contains("[REDACTED:credential_url]"));
        assert!(assistant.contains("[REDACTED:auth_header]"));
    }

    #[test]
    fn unterminated_private_key_holds_row_back_fail_closed() {
        let mut row = sample_row(
            "Here is my key:\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...",
            "I will not store that.",
        );
        let outcome = scrub_row(&mut row, true).unwrap();
        assert_eq!(outcome.decision, ExportRowDecision::HoldBack);
        assert!(!outcome.decision.may_emit());
        assert!(outcome.hold_back_reason.is_some());
    }

    #[test]
    fn unavailable_scanner_refuses_unscanned_export() {
        let mut row = sample_row("hello", "world");
        let err = scrub_row(&mut row, false).unwrap_err();
        assert!(matches!(err, DatasetExportError::ScannerUnavailable));
    }

    #[test]
    fn multibyte_utf8_near_url_and_auth_prefixes_never_panics() {
        let mut row = sample_row(
            "prefix h…t…t…p… 🔥 日本語 “Authorization:…” https://user:pass1234@host.test/a…b",
            "Auth…orization: Bearer tok_utf8_safe_99887766 and /Users/alice/日本語/file…rs",
        );
        let outcome = scrub_row(&mut row, true).unwrap();
        assert_eq!(outcome.decision, ExportRowDecision::EmitRedacted);
        let user = row.messages[0].content.as_deref().unwrap();
        let assistant = row.messages[1].content.as_deref().unwrap();
        assert!(!user.contains("pass1234"));
        assert!(user.contains("[REDACTED:credential_url]"));
        assert!(!assistant.contains("/Users/alice/"));
        assert!(assistant.contains("/Users/[REDACTED:home_path]/日本語/file…rs"));
    }
}
