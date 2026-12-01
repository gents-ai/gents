use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use afterburner_core::manifold::{Manifold, NetAccess};
use anyhow::{Context, Result};
use base64::Engine;
use futures::future::BoxFuture;
use futures::StreamExt;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Method, Url};
use serde_json::{json, Map, Value};

mod cancellation;

/// The host limits guest HTTP fan-out and retained bodies independently of the
/// guest budget so a single plugin cannot monopolize connections or memory.
pub const MAX_REQUESTS_PER_ROUND: usize = 16;
pub const MAX_IN_FLIGHT: usize = 8;
pub const MAX_REQUESTS_PER_CALL: usize = 256;
pub const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_RESPONSE_BYTES_PER_CALL: usize = 16 * 1024 * 1024;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const HOST_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetHost {
    Name(String),
    Ip(IpAddr),
}

impl std::fmt::Display for TargetHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]"),
            Self::Ip(ip) => write!(f, "{ip}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HostPattern {
    Exact(TargetHost),
    Suffix(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pattern: HostPattern,
    plaintext: bool,
    port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortVariable {
    pub(crate) name: String,
    pub(crate) default: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DeclaredPort {
    None,
    Literal(u16),
    Variable(PortVariable),
}

struct DeclaredEntry {
    pattern: HostPattern,
    plaintext: bool,
    port: DeclaredPort,
    host_prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NetGrant {
    Sealed,
    AnyHost,
    Hosts(Vec<Entry>),
}

pub(crate) fn parse_canonical_port(text: &str) -> Result<u16, String> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "port {text:?} must be a canonical integer in 1-65535"
        ));
    }
    text.parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("port {text:?} is outside 1-65535"))
}

fn parse_port_variable(port: &str, text: &str) -> Result<PortVariable, String> {
    let invalid = |why: &str| format!("network allow-list entry {text:?} {why}");
    let spec = &port[2..port.len() - 1];
    if spec.contains('{') || spec.contains('}') {
        return Err(invalid(
            "must name a single ${VAR} or ${VAR:-port} port variable",
        ));
    }
    let (name, default) = match spec.split_once(":-") {
        Some((name, default)) => (
            name,
            Some(
                parse_canonical_port(default)
                    .map_err(|why| invalid(&format!("has invalid default {why}")))?,
            ),
        ),
        None => (spec, None),
    };
    crate::operations::pack::validate_variable_name(name)
        .map_err(|error| invalid(&format!("has invalid port variable: {error}")))?;
    Ok(PortVariable {
        name: name.to_owned(),
        default,
    })
}

pub(crate) fn net_grant(net: &NetAccess) -> Result<NetGrant, String> {
    match net {
        NetAccess::None => Ok(NetGrant::Sealed),
        NetAccess::OutboundHttp(None) => Ok(NetGrant::AnyHost),
        NetAccess::OutboundHttp(Some(hosts)) if hosts.is_empty() => Ok(NetGrant::Sealed),
        NetAccess::OutboundHttp(Some(hosts)) => hosts
            .iter()
            .map(|host| parse_entry(host))
            .collect::<Result<Vec<_>, _>>()
            .map(NetGrant::Hosts),
        NetAccess::OutboundFull(_) => Err(
            "raw TCP (OutboundFull) is never offered to a plugin; declare OutboundHttp, which the host serves"
                .to_owned(),
        ),
    }
}

fn parse_declared_entry(text: &str) -> Result<DeclaredEntry, String> {
    let invalid = |why: &str| format!("network allow-list entry {text:?} {why}");
    let trimmed = text.trim();
    let (plaintext, scheme_prefix, rest) = if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        (true, "http://", &trimmed[7..])
    } else if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        (false, "https://", &trimmed[8..])
    } else {
        (false, "", trimmed)
    };
    let (host, port) = if rest.ends_with('}') {
        match rest.rsplit_once(":${") {
            Some((host, _)) if !host.contains(':') || host.ends_with(']') => {
                let port = &rest[host.len() + 1..];
                (
                    host,
                    DeclaredPort::Variable(parse_port_variable(port, text)?),
                )
            }
            _ => (rest, DeclaredPort::None),
        }
    } else {
        match rest.rsplit_once(':') {
            Some((host, port))
                if !port.is_empty()
                    && port.bytes().all(|byte| byte.is_ascii_digit())
                    && (!host.contains(':') || host.ends_with(']')) =>
            {
                let port = parse_canonical_port(port)
                    .map_err(|why| invalid(&format!("has invalid {why}")))?;
                (host, DeclaredPort::Literal(port))
            }
            _ => (rest, DeclaredPort::None),
        }
    };
    let lower_host = host.to_ascii_lowercase();
    let (wildcard, host_body) = match lower_host.strip_prefix("*.") {
        Some(domain) => (true, domain),
        None => (false, lower_host.as_str()),
    };
    if host_body.is_empty() || host_body.contains(['/', '@', '?', '#', '*', '$', '{', '}']) {
        return Err(invalid(
            "must be a host, *.domain or IP literal, optionally with http:// and :port",
        ));
    }
    let parsed = Url::parse(&format!("https://{host_body}/"))
        .ok()
        .and_then(|url| target_host(&url))
        .ok_or_else(|| invalid("does not name a host"))?;
    let pattern = match (wildcard, parsed) {
        (false, host) => HostPattern::Exact(host),
        (true, TargetHost::Name(domain)) => HostPattern::Suffix(domain),
        (true, TargetHost::Ip(_)) => return Err(invalid("puts a wildcard on an IP literal")),
    };
    if wildcard && matches!(port, DeclaredPort::Variable(_)) {
        return Err(invalid("puts a port variable on a wildcard host"));
    }
    Ok(DeclaredEntry {
        pattern,
        plaintext,
        port,
        host_prefix: format!("{scheme_prefix}{lower_host}"),
    })
}

fn parse_entry(text: &str) -> Result<Entry, String> {
    let declared = parse_declared_entry(text)?;
    let port = match declared.port {
        DeclaredPort::None => None,
        DeclaredPort::Literal(port) => Some(port),
        DeclaredPort::Variable(_) => {
            return Err(format!(
                "network allow-list entry {text:?} has an unresolved port variable"
            ))
        }
    };
    Ok(Entry {
        pattern: declared.pattern,
        plaintext: declared.plaintext,
        port,
    })
}

pub(crate) fn validate_declared(manifold: &Manifold) -> Result<(), String> {
    if manifold.http_timeout_ms == Some(0) {
        return Err("http_timeout_ms must be at least 1; omit it for the default".to_owned());
    }
    match &manifold.net {
        NetAccess::None | NetAccess::OutboundHttp(None) => Ok(()),
        NetAccess::OutboundHttp(Some(hosts)) => {
            for host in hosts {
                parse_declared_entry(host)?;
            }
            Ok(())
        }
        NetAccess::OutboundFull(_) => Err(
            "raw TCP (OutboundFull) is never offered to a plugin; declare OutboundHttp, which the host serves"
                .to_owned(),
        ),
    }
}

pub(crate) fn net_port_variables(net: &NetAccess) -> Vec<(usize, PortVariable)> {
    let NetAccess::OutboundHttp(Some(hosts)) = net else {
        return Vec::new();
    };
    hosts
        .iter()
        .enumerate()
        .filter_map(
            |(index, host)| match parse_declared_entry(host).ok()?.port {
                DeclaredPort::Variable(var) => Some((index, var)),
                DeclaredPort::None | DeclaredPort::Literal(_) => None,
            },
        )
        .collect()
}

pub(crate) fn resolve_net_access(
    net: &NetAccess,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<NetAccess> {
    resolve_net_access_with_bindings(net, lookup).map(|(resolved, _)| resolved)
}

pub(crate) fn resolve_net_access_with_bindings(
    net: &NetAccess,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<(NetAccess, std::collections::BTreeMap<String, String>)> {
    let NetAccess::OutboundHttp(Some(hosts)) = net else {
        return Ok((net.clone(), std::collections::BTreeMap::new()));
    };
    let mut resolved = Vec::with_capacity(hosts.len());
    let mut bindings = std::collections::BTreeMap::new();
    let mut missing = Vec::new();
    for host in hosts {
        let parsed = parse_declared_entry(host).map_err(anyhow::Error::msg)?;
        match parsed.port {
            DeclaredPort::Variable(var) => {
                let port = match lookup(&var.name).filter(|value| !value.is_empty()) {
                    Some(raw) => parse_canonical_port(&raw).map_err(|why| {
                        anyhow::anyhow!(
                            "install variable {} for network grant {host:?} has invalid {why}",
                            var.name
                        )
                    })?,
                    None => match var.default {
                        Some(port) => port,
                        None => {
                            if !missing.iter().any(|seen| seen == &var.name) {
                                missing.push(var.name);
                            }
                            continue;
                        }
                    },
                };
                bindings.insert(var.name, port.to_string());
                resolved.push(format!("{}:{port}", parsed.host_prefix));
            }
            DeclaredPort::None | DeclaredPort::Literal(_) => resolved.push(host.clone()),
        }
    }
    if !missing.is_empty() {
        return Err(crate::pack::interpolate::UnsetVariables { names: missing }.into());
    }
    Ok((NetAccess::OutboundHttp(Some(resolved)), bindings))
}

fn target_host(url: &Url) -> Option<TargetHost> {
    let host = url.host_str()?;
    if let Some(v6) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        return v6.parse().ok().map(|ip| TargetHost::Ip(IpAddr::V6(ip)));
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(TargetHost::Ip(IpAddr::V4(ip)));
    }
    let domain = host.trim_end_matches('.').to_ascii_lowercase();
    (!domain.is_empty()).then_some(TargetHost::Name(domain))
}

pub(crate) fn ip_public(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => v4_public(ip),
        IpAddr::V6(ip) => v6_public(ip),
    }
}

fn v4_public(ip: &Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 224)
}

fn v6_public(ip: &Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return v4_public(&v4);
    }
    let segments = ip.segments();
    if segments[0] == 0x2002 {
        let [hi, lo] = [segments[1].to_be_bytes(), segments[2].to_be_bytes()];
        return v4_public(&Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    (segments[0] & 0xe000) == 0x2000
        && !(segments[0] == 0x2001
            && (segments[1] == 0 || segments[1] == 0x0db8 || (0x10..0x30).contains(&segments[1])))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Admission {
    explicit: bool,
    literal: Option<IpAddr>,
}

pub(crate) fn admit(grant: &NetGrant, url: &Url, coordinate: &str) -> Result<Admission, String> {
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        other => {
            return Err(format!(
                "plugin {coordinate} may send only http(s) requests, not {other}:"
            ))
        }
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "a plugin request URL may not carry credentials; send them as a header".to_owned(),
        );
    }
    let host = target_host(url).ok_or("the request URL names no host")?;
    let port = url.port_or_known_default().unwrap_or(0);
    let literal = match host {
        TargetHost::Ip(ip) => Some(ip),
        TargetHost::Name(_) => None,
    };
    let default_port = if https { 443 } else { 80 };
    let admitted = match grant {
        NetGrant::Sealed => None,
        NetGrant::AnyHost => (https && port == 443).then_some(false),
        NetGrant::Hosts(entries) => entries
            .iter()
            .filter(|entry| {
                let matches = match &entry.pattern {
                    HostPattern::Exact(exact) => *exact == host,
                    HostPattern::Suffix(domain) => matches!(
                        &host,
                        TargetHost::Name(name) if name.ends_with(&format!(".{domain}"))
                    ),
                };
                matches && (https || entry.plaintext) && port == entry.port.unwrap_or(default_port)
            })
            .map(|entry| matches!(entry.pattern, HostPattern::Exact(TargetHost::Ip(_))))
            .reduce(|a, b| a || b),
    };
    let scheme = url.scheme();
    admitted
        .map(|explicit| Admission { explicit, literal })
        .ok_or_else(|| {
            format!(
                "{scheme}://{host}:{port} is not in plugin {coordinate}'s granted network allow-list; \
                 add it to the plugin's manifold net OutboundHttp allow-list (prefix http:// for \
                 plaintext) and reinstall with --grant-authority"
            )
        })
}

pub(crate) fn addresses_allowed(explicit: bool, addrs: &[IpAddr]) -> bool {
    !addrs.is_empty() && (explicit || addrs.iter().all(ip_public))
}

fn internal_refusal(host: Option<&str>, ip: &IpAddr) -> String {
    match host {
        Some(host) => format!(
            "{host} resolves to the internal address {ip}; a hostname grant reaches public \
             addresses only, so to reach it, name the IP literal in the request URL and grant \
             that literal"
        ),
        None => {
            let literal = TargetHost::Ip(*ip);
            format!(
                "{ip} is an internal address; only an allow-list entry naming that exact IP \
                 literal grants it, so add {literal} to the plugin's allow-list to reach it"
            )
        }
    }
}

pub(crate) trait Lookup: Send + Sync {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<IpAddr>>>;
}

struct SystemLookup;

impl Lookup for SystemLookup {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .map(|addr| addr.ip())
                .collect())
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct InternalAddress(String);

impl InternalAddress {
    pub(crate) fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }
}

struct Guarded(Arc<dyn Lookup>);

impl reqwest::dns::Resolve for Guarded {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let lookup = self.0.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // The checked addresses must also be the ones used by this connection, preventing DNS rebinding.
            let addrs = lookup.lookup(host.clone()).await?;
            if let Some(ip) = addrs.iter().find(|ip| !ip_public(ip)) {
                return Err(Box::new(InternalAddress(internal_refusal(Some(&host), ip))) as _);
            }
            if !addresses_allowed(false, &addrs) {
                return Err(format!("{host} did not resolve").into());
            }
            let addrs: reqwest::dns::Addrs =
                Box::new(addrs.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

pub struct Request {
    id: String,
    method: Method,
    url: Url,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Option<Vec<u8>>,
}

pub struct Batch {
    pub requests: Vec<Request>,
    pub state: Option<Value>,
    pub on_cancel: Option<Request>,
}

#[derive(Debug, thiserror::Error)]
#[error("a cancellation request needs one POST start on the same granted origin and room for both requests")]
pub struct CancellationRefused;

pub fn parse_batch(output: &Value) -> Result<Option<Batch>, String> {
    let Some(calls) = output
        .as_object()
        .and_then(|object| object.get("http_calls"))
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };
    let requests = calls
        .get("requests")
        .and_then(Value::as_array)
        .ok_or("http_calls.requests must be an array")?;
    if requests.len() > MAX_REQUESTS_PER_ROUND {
        return Err(format!(
            "http_calls.requests holds {} requests; one round takes at most {MAX_REQUESTS_PER_ROUND}",
            requests.len()
        ));
    }
    let mut ids = BTreeSet::new();
    let requests = requests
        .iter()
        .map(|request| {
            let id = request
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or("every http request needs a non-empty string id")?;
            if !ids.insert(id) {
                return Err(format!("http request id {id:?} is used twice in one round"));
            }
            parse_request(id, request).map_err(|why| format!("http request {id:?} {why}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Some(Batch {
        requests,
        state: calls.get("state").filter(|state| !state.is_null()).cloned(),
        on_cancel: calls
            .get("on_cancel")
            .filter(|request| !request.is_null())
            .map(|request| parse_request("cancel", request))
            .transpose()
            .map_err(|why| format!("http_calls.on_cancel {why}"))?,
    }))
}

fn parse_request(id: &str, request: &Value) -> Result<Request, String> {
    let method = match request.get("method") {
        None | Some(Value::Null) => Method::GET,
        Some(Value::String(method)) => match method.to_ascii_uppercase().as_str() {
            "GET" => Method::GET,
            "HEAD" => Method::HEAD,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => {
                return Err(format!(
                    "has method {method:?}; use GET, HEAD, POST, PUT, PATCH or DELETE"
                ))
            }
        },
        Some(_) => return Err("method must be a string".to_owned()),
    };
    let url = request
        .get("url")
        .and_then(Value::as_str)
        .ok_or("needs a url")?;
    let url = Url::parse(url).map_err(|error| format!("url is not a URL: {error}"))?;
    let headers = match request.get("headers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(headers)) => headers
            .iter()
            .map(|(name, value)| {
                let header = HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| format!("header {name:?} is not a header name"))?;
                if HOST_HEADERS.contains(&header.as_str()) || header.as_str().starts_with("proxy-")
                {
                    return Err(format!("header {name:?} is set by the host"));
                }
                let value = value
                    .as_str()
                    .and_then(|value| HeaderValue::from_str(value).ok())
                    .ok_or_else(|| format!("header {name:?} needs a string value"))?;
                Ok((header, value))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("headers must be an object".to_owned()),
    };
    let body = match (request.get("body"), request.get("body_base64")) {
        (None | Some(Value::Null), None | Some(Value::Null)) => None,
        (Some(Value::String(body)), None | Some(Value::Null)) => Some(body.as_bytes().to_vec()),
        (None | Some(Value::Null), Some(Value::String(body))) => Some(
            base64::engine::general_purpose::STANDARD
                .decode(body)
                .map_err(|_| "body_base64 is not base64".to_owned())?,
        ),
        _ => return Err("takes one string body or body_base64".to_owned()),
    };
    if body
        .as_ref()
        .is_some_and(|body| body.len() > MAX_REQUEST_BODY_BYTES)
    {
        return Err(format!(
            "body is larger than {MAX_REQUEST_BODY_BYTES} bytes"
        ));
    }
    Ok(Request {
        id: id.to_owned(),
        method,
        url,
        headers,
        body,
    })
}

#[derive(Clone, Copy)]
enum Refusal {
    RequestLimit,
    ResponseBudget,
}

impl Refusal {
    fn message(self) -> &'static str {
        match self {
            Self::RequestLimit => {
                "this call used up its http request limit; this request was not sent"
            }
            Self::ResponseBudget => {
                "this call used up its http response budget; this request was not sent"
            }
        }
    }
}

pub struct Session {
    coordinate: String,
    grant: NetGrant,
    client: reqwest::Client,
    request_timeout: Duration,
    requests_sent: usize,
    response_bytes: AtomicUsize,
    max_requests: usize,
    max_response_bytes: usize,
    cancel: Option<cancellation::CancelOnDrop>,
}

impl Session {
    pub fn request_timeout_ms(&self) -> u64 {
        self.request_timeout.as_millis() as u64
    }

    pub fn for_grant(coordinate: &str, manifold: &Manifold) -> Result<Option<Self>> {
        Self::with_lookup(coordinate, manifold, Arc::new(SystemLookup))
    }

    pub(super) fn with_lookup(
        coordinate: &str,
        manifold: &Manifold,
        lookup: Arc<dyn Lookup>,
    ) -> Result<Option<Self>> {
        let grant = net_grant(&manifold.net)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("plugin {coordinate}'s network grant"))?;
        if grant == NetGrant::Sealed {
            return Ok(None);
        }
        // Do not follow redirects or attach host credentials to plugin requests.
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(Guarded(lookup)))
            .build()
            .context("building the plugin HTTP client")?;
        let request_timeout = manifold.http_timeout_ms.map_or(REQUEST_TIMEOUT, |ms| {
            Duration::from_millis(ms).min(REQUEST_TIMEOUT)
        });
        Ok(Some(Self {
            coordinate: coordinate.to_owned(),
            grant,
            client,
            request_timeout,
            requests_sent: 0,
            response_bytes: AtomicUsize::new(0),
            max_requests: MAX_REQUESTS_PER_CALL,
            max_response_bytes: MAX_RESPONSE_BYTES_PER_CALL,
            cancel: None,
        }))
    }

    pub fn arm_cancel(
        &mut self,
        start: &[Request],
        cancel: Request,
    ) -> Result<(), CancellationRefused> {
        use cancellation::{decide, Action, Event};

        let allowed = matches!(start, [request]
            if request.method == Method::POST
                && cancel.method == Method::POST
                && request.url.origin() == cancel.url.origin()
                && self.check(&request.url).is_ok()
                && self.check(&cancel.url).is_ok());
        let room = self.requests_sent.saturating_add(2) <= self.max_requests;
        if decide(Event::Register, self.cancel.is_some(), allowed, room, false) != Action::Arm {
            return Err(CancellationRefused);
        }
        self.requests_sent += 1;
        self.cancel = Some(cancellation::CancelOnDrop::new(
            self.coordinate.clone(),
            self.client.clone(),
            self.request_timeout,
            cancel,
        ));
        Ok(())
    }

    pub fn acknowledge_cancel(&mut self, output: &mut Value) {
        if let Some(cancel) = self.cancel.as_mut() {
            cancel.acknowledge(output);
        }
    }

    pub async fn serve(&mut self, requests: Vec<Request>, deadline: Instant) -> Map<String, Value> {
        let mut room = self.max_requests.saturating_sub(self.requests_sent);
        let plan: Vec<(Request, Option<Refusal>)> = requests
            .into_iter()
            .map(|request| {
                let refusal = if room == 0 {
                    Some(Refusal::RequestLimit)
                } else {
                    room -= 1;
                    None
                };
                (request, refusal)
            })
            .collect();
        self.requests_sent += plan.iter().filter(|(_, refusal)| refusal.is_none()).count();
        let this = &*self;
        let answers: Vec<(String, Result<Value, String>)> = futures::stream::iter(plan)
            .map(|(request, refusal)| async move {
                let id = request.id.clone();
                let refusal = refusal.or_else(|| {
                    (this.response_bytes.load(Ordering::Relaxed) >= this.max_response_bytes)
                        .then_some(Refusal::ResponseBudget)
                });
                let answer = match refusal {
                    Some(why) => Err(why.message().to_owned()),
                    None => this.fetch(request, deadline).await,
                };
                (id, answer)
            })
            .buffer_unordered(MAX_IN_FLIGHT)
            .collect()
            .await;
        let mut results = Map::new();
        for (id, answer) in answers {
            results.insert(
                id,
                answer.unwrap_or_else(|error| {
                    tracing::debug!(plugin = %self.coordinate, %error, "plugin http request refused or failed");
                    json!({"error": error})
                }),
            );
        }
        results
    }

    async fn fetch(&self, request: Request, deadline: Instant) -> Result<Value, String> {
        let wall = tokio::time::Instant::from_std(deadline);
        let limit = (tokio::time::Instant::now() + self.request_timeout).min(wall);
        match tokio::time::timeout_at(limit, self.exchange(request)).await {
            Ok(result) => result,
            Err(_) => Err("the http request timed out".to_owned()),
        }
    }

    fn check(&self, url: &Url) -> Result<(), String> {
        let admission = admit(&self.grant, url, &self.coordinate).inspect_err(|why| {
            tracing::warn!(plugin = %self.coordinate, url = %url, "{why}");
        })?;
        if let Some(ip) = admission.literal {
            if !addresses_allowed(admission.explicit, &[ip]) {
                return Err(internal_refusal(None, &ip));
            }
        }
        Ok(())
    }

    async fn exchange(&self, request: Request) -> Result<Value, String> {
        self.check(&request.url)?;
        let mut response = send_request(&self.client, request).await?;
        let status = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "the http response was cut off".to_owned())?
        {
            let charged = self
                .response_bytes
                .fetch_add(chunk.len(), Ordering::Relaxed);
            if charged + chunk.len() > self.max_response_bytes {
                return Err("this call used up its http response budget".to_owned());
            }
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_RESPONSE_BYTES {
                return Err(format!(
                    "the http response body is larger than {MAX_RESPONSE_BYTES} bytes"
                ));
            }
        }
        let mut names = Map::new();
        for (name, value) in response.headers() {
            let Ok(value) = value.to_str() else { continue };
            match names.get_mut(name.as_str()) {
                Some(Value::String(joined)) => {
                    joined.push_str(", ");
                    joined.push_str(value);
                }
                _ => {
                    names.insert(name.as_str().to_owned(), Value::String(value.to_owned()));
                }
            }
        }
        let mut answer = json!({
            "status": status.as_u16(),
            "headers": names,
        });
        match String::from_utf8(bytes) {
            Ok(text) => answer["body"] = Value::String(text),
            Err(error) => {
                answer["body_base64"] = Value::String(
                    base64::engine::general_purpose::STANDARD.encode(error.into_bytes()),
                )
            }
        }
        Ok(answer)
    }
}

async fn send_request(
    client: &reqwest::Client,
    request: Request,
) -> Result<reqwest::Response, String> {
    let Request {
        method,
        url,
        headers,
        body,
        ..
    } = request;
    let mut call = client.request(method, url.clone());
    for (name, value) in headers {
        call = call.header(name, value);
    }
    if let Some(body) = body {
        call = call.body(body);
    }
    call.send().await.map_err(|error| send_error(&url, &error))
}

fn send_error(url: &Url, error: &reqwest::Error) -> String {
    if let Some(internal) = InternalAddress::in_chain(error) {
        return internal.0.clone();
    }
    let host = url.host_str().unwrap_or_default();
    if error.is_timeout() {
        format!("the http request to {host} timed out")
    } else if error.is_connect() {
        format!("{host} could not be reached")
    } else {
        format!("the http request to {host} failed")
    }
}

#[cfg(test)]
#[path = "http_calls_tests.rs"]
mod tests;
