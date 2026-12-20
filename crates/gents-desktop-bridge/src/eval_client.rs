//! Thin-client HTTP and SSE proxy from Gents Desktop to the active connected
//! node's `/eval/*` routes (`gents-host::http::eval`).
//!
//! Every read, write, and trial execution stays on the connected node, signed
//! with the User's native delegation bearer via `GraphqlEndpoint`.

use std::future::Future;
use std::time::Duration;

use gents_protocol::operations::eval::{
    EvalBatchLaunchReceipt, EvalBatchLaunchRequest, EvalCancelReceipt, EvalCancelRequest,
    EvalCaseDetailResponse, EvalCatalogResponse, EvalErrorBody, EvalLaunchReceipt,
    EvalLaunchRequest, EvalRunDetailResponse, EvalRunsListResponse, EvalTrialDetailResponse,
};
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::GraphqlEndpoint;
use nuclei::sync::CancellationToken;
use nuclei::time::Instant;
use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;

use crate::runtime_pack_watch::{
    backoff_delay_ms, step as watch_step, take_raw_sse_event, FrameError, WatchAcquireError,
    WatchEvent, WatchPhase, RETRY_BUDGET,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(feature = "tauri-host")]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Slightly longer than `gents-host`'s 15s keep-alive interval so a healthy
/// idle stream never times out between keep-alives.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(45);
const STREAM_SEND_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum EvalClientError {
    #[error("invalid runtime endpoint URL: {0}")]
    Endpoint(String),
    #[error("runtime endpoint access error: {0}")]
    Config(String),
    #[error("sending eval request to runtime: {0}")]
    Http(#[from] net::Error),
    #[error("eval request timed out")]
    Timeout,
    #[error("{message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    #[error("decoding eval response: {0}")]
    Decode(#[from] serde_json::Error),
}

impl EvalClientError {
    pub fn into_bridge_error(self) -> BridgeError {
        match self {
            Self::Endpoint(message) => BridgeError::new(BridgeErrorCode::InvalidArgument, message),
            Self::Config(message) => {
                BridgeError::new(BridgeErrorCode::EndpointUnreachable, message)
            }
            Self::Http(error) => {
                BridgeError::new(BridgeErrorCode::EndpointUnreachable, format!("{error:#}"))
            }
            Self::Timeout => BridgeError::new(
                BridgeErrorCode::EndpointUnreachable,
                "eval request timed out waiting for the runtime",
            ),
            Self::Api {
                status,
                code,
                message,
            } => {
                let bridge_code = match status {
                    401 | 403 => BridgeErrorCode::PermissionDenied,
                    404 => BridgeErrorCode::NotFound,
                    400 => BridgeErrorCode::InvalidArgument,
                    503 => BridgeErrorCode::RuntimeStillBooting,
                    _ => BridgeErrorCode::Backend,
                };
                let text = if message.is_empty() {
                    format!("eval runtime error ({code})")
                } else {
                    message
                };
                BridgeError::new(bridge_code, text)
            }
            Self::Decode(error) => BridgeError::new(
                BridgeErrorCode::Backend,
                format!("decoding eval response: {error}"),
            ),
        }
    }
}

/// One event pushed to the webview over a `desktop_eval_run_watch` Tauri
/// channel while watching `GET /eval/runs/{run_id}/stream`.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvalRunWatchEvent {
    Snapshot {
        detail: EvalRunDetailResponse,
    },
    Complete,
    Reconnecting {
        #[cfg_attr(feature = "typegen", ts(type = "number"))]
        delay_ms: u64,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        code: Option<String>,
        message: String,
    },
}

fn eval_url(endpoint: &GraphqlEndpoint, segments: &[&str]) -> Result<url::Url, EvalClientError> {
    for segment in segments {
        if segment.is_empty() || *segment == "." || *segment == ".." {
            return Err(EvalClientError::Endpoint(format!(
                "invalid eval path segment {segment:?}"
            )));
        }
    }
    let mut url = url::Url::parse(endpoint.url())
        .map_err(|error| EvalClientError::Endpoint(error.to_string()))?;
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| EvalClientError::Endpoint("runtime URL cannot be a base".to_owned()))?;
        path.clear();
        path.push("eval");
        for segment in segments {
            path.push(segment);
        }
    }
    Ok(url)
}

#[cfg(feature = "tauri-host")]
pub(crate) fn build_http_client() -> Result<net::http::Client, EvalClientError> {
    gents_protocol::graphql::http_client_builder()
        .and_then(|builder| builder.connect_timeout(CONNECT_TIMEOUT).build())
        .map_err(EvalClientError::Http)
}

async fn decode_response<T>(response: net::http::Response) -> Result<T, EvalClientError>
where
    T: DeserializeOwned,
{
    let status = response.status();
    let bytes = response.bytes().await?;
    if status.is_success() {
        return serde_json::from_slice(&bytes).map_err(EvalClientError::Decode);
    }
    if let Ok(body) = serde_json::from_slice::<EvalErrorBody>(&bytes) {
        return Err(EvalClientError::Api {
            status: status.as_u16(),
            code: body.code,
            message: body.error,
        });
    }
    let fallback = String::from_utf8_lossy(&bytes).trim().to_owned();
    Err(EvalClientError::Api {
        status: status.as_u16(),
        code: format!("http_{}", status.as_u16()),
        message: if fallback.is_empty() {
            format!("runtime returned HTTP {}", status.as_u16())
        } else {
            fallback
        },
    })
}

async fn send_get<T>(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    segments: &[&str],
) -> Result<T, EvalClientError>
where
    T: DeserializeOwned,
{
    let url = eval_url(endpoint, segments)?;
    nuclei::time::timeout(REQUEST_TIMEOUT, async {
        let response = endpoint
            .send_resolving(|ep| ep.authorize(client.get(url.clone())))
            .await
            .map_err(|error| EvalClientError::Config(format!("{error:#}")))??;
        decode_response(response).await
    })
    .await
    .map_err(|_| EvalClientError::Timeout)?
}

async fn send_post<B, T>(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    segments: &[&str],
    body: &B,
) -> Result<T, EvalClientError>
where
    B: Serialize,
    T: DeserializeOwned,
{
    let url = eval_url(endpoint, segments)?;
    nuclei::time::timeout(REQUEST_TIMEOUT, async {
        let response = endpoint
            .send_resolving(|ep| ep.authorize(client.post(url.clone()).json(body)))
            .await
            .map_err(|error| EvalClientError::Config(format!("{error:#}")))??;
        decode_response(response).await
    })
    .await
    .map_err(|_| EvalClientError::Timeout)?
}

pub async fn fetch_catalog(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
) -> Result<EvalCatalogResponse, EvalClientError> {
    send_get(client, endpoint, &["catalog"]).await
}

pub async fn fetch_case_detail(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    definition_id: &str,
    case_id: &str,
) -> Result<EvalCaseDetailResponse, EvalClientError> {
    send_get(
        client,
        endpoint,
        &["definitions", definition_id, "cases", case_id],
    )
    .await
}

pub async fn launch_eval(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    request: &EvalLaunchRequest,
) -> Result<EvalLaunchReceipt, EvalClientError> {
    let mut sanitized = request.clone();
    sanitized.allow_host_bash = false;
    send_post(client, endpoint, &["launch"], &sanitized).await
}

pub async fn launch_eval_batch(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    request: &EvalBatchLaunchRequest,
) -> Result<EvalBatchLaunchReceipt, EvalClientError> {
    let mut sanitized = request.clone();
    for run in &mut sanitized.runs {
        run.allow_host_bash = false;
    }
    send_post(client, endpoint, &["launch-batch"], &sanitized).await
}

pub async fn cancel_eval(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    request: &EvalCancelRequest,
) -> Result<EvalCancelReceipt, EvalClientError> {
    send_post(client, endpoint, &["cancel"], request).await
}

pub async fn fetch_runs_list(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
) -> Result<EvalRunsListResponse, EvalClientError> {
    send_get(client, endpoint, &["runs"]).await
}

pub async fn fetch_run_detail(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    run_id: &str,
) -> Result<EvalRunDetailResponse, EvalClientError> {
    send_get(client, endpoint, &["runs", run_id]).await
}

pub async fn fetch_trial_detail(
    client: &net::http::Client,
    endpoint: &GraphqlEndpoint,
    run_id: &str,
    trial_id: &str,
) -> Result<EvalTrialDetailResponse, EvalClientError> {
    send_get(client, endpoint, &["runs", run_id, "trials", trial_id]).await
}

#[derive(Debug, PartialEq)]
pub(crate) enum EvalStreamFrame {
    Snapshot(EvalRunDetailResponse),
    Complete,
    Reconnect,
    Revoked,
    ServerError(EvalErrorBody),
    Comment,
}

pub(crate) fn take_eval_event(
    buffer: &mut Vec<u8>,
    scanned: &mut usize,
) -> Result<Option<EvalStreamFrame>, FrameError> {
    let Some(raw) = take_raw_sse_event(buffer, scanned)? else {
        return Ok(None);
    };
    let Some(event_name) = raw.event.as_deref() else {
        if raw.data.is_empty() {
            return Ok(Some(EvalStreamFrame::Comment));
        }
        return Err(FrameError::Unexpected);
    };
    match event_name {
        "snapshot" => serde_json::from_str::<EvalRunDetailResponse>(&raw.data)
            .map(|detail| Some(EvalStreamFrame::Snapshot(detail)))
            .map_err(|_| FrameError::Json),
        "complete" => Ok(Some(EvalStreamFrame::Complete)),
        "timeout" | "expired" => Ok(Some(EvalStreamFrame::Reconnect)),
        "revoked" => Ok(Some(EvalStreamFrame::Revoked)),
        "error" => {
            let body = serde_json::from_str::<EvalErrorBody>(&raw.data).unwrap_or_else(|_| {
                EvalErrorBody {
                    code: "stream_error".to_owned(),
                    error: if raw.data.is_empty() {
                        "eval run stream failed".to_owned()
                    } else {
                        raw.data
                    },
                }
            });
            Ok(Some(EvalStreamFrame::ServerError(body)))
        }
        _ => Ok(Some(EvalStreamFrame::Comment)),
    }
}

enum StreamOutcome {
    Complete,
    Cancelled,
    CleanEnd {
        saw_snapshot: bool,
    },
    Transient {
        saw_snapshot: bool,
    },
    Auth(String),
    Permanent {
        code: Option<String>,
        message: String,
    },
}

fn advance_watch_phase(phase: WatchPhase, saw_snapshot: bool, event: WatchEvent) -> WatchPhase {
    let connected = if saw_snapshot {
        watch_step(phase, WatchEvent::Connected)
    } else {
        phase
    };
    watch_step(connected, event)
}

/// Streams `GET /eval/runs/{run_id}/stream` into `deliver` until the run
/// completes, the watch is cancelled, `revalidate` denies access, or an
/// unrecoverable error occurs.
pub async fn watch_run_stream<A, R, RFut, D>(
    client: net::http::Client,
    mut acquire: A,
    mut revalidate: R,
    run_id: &str,
    mut deliver: D,
    cancel: &CancellationToken,
) where
    A: FnMut() -> Result<GraphqlEndpoint, WatchAcquireError>,
    R: FnMut() -> RFut,
    RFut: Future<Output = Result<(), BridgeError>>,
    D: FnMut(EvalRunWatchEvent) -> bool,
{
    let mut phase = WatchPhase::Starting { failures: 0 };
    loop {
        if cancel.is_cancelled() {
            return;
        }
        if let Err(error) = revalidate().await {
            let _ = deliver(EvalRunWatchEvent::Error {
                code: Some("unauthorized".to_owned()),
                message: error.message,
            });
            return;
        }
        let attempt_started = Instant::now();
        let outcome = connect_and_stream(
            &client,
            &mut acquire,
            &mut revalidate,
            run_id,
            &mut deliver,
            cancel,
        )
        .await;
        match outcome {
            StreamOutcome::Complete => {
                let _ = deliver(EvalRunWatchEvent::Complete);
                return;
            }
            StreamOutcome::Cancelled => return,
            StreamOutcome::Auth(message) => {
                let _ = deliver(EvalRunWatchEvent::Error {
                    code: Some("unauthorized".to_owned()),
                    message,
                });
                return;
            }
            StreamOutcome::Permanent { code, message } => {
                let _ = deliver(EvalRunWatchEvent::Error { code, message });
                return;
            }
            StreamOutcome::CleanEnd { saw_snapshot }
            | StreamOutcome::Transient { saw_snapshot } => {
                let event = if matches!(outcome, StreamOutcome::CleanEnd { .. }) {
                    WatchEvent::CleanEnd
                } else {
                    WatchEvent::TransientError
                };
                phase = advance_watch_phase(phase, saw_snapshot, event);
                match phase {
                    WatchPhase::Backoff { failures } => {
                        let delay_ms = backoff_delay_ms(failures);
                        if failures > 0 && !deliver(EvalRunWatchEvent::Reconnecting { delay_ms }) {
                            return;
                        }
                        let wait_until = attempt_started + Duration::from_millis(delay_ms);
                        nuclei::select! {
                            biased;
                            _ = cancel.cancelled() => return,
                            _ = nuclei::time::sleep_until(wait_until) => {}
                        }
                        phase = watch_step(phase, WatchEvent::Retry);
                    }
                    _ => {
                        let _ = deliver(EvalRunWatchEvent::Error {
                            code: Some("unreachable".to_owned()),
                            message: format!(
                                "eval stream stopped after {RETRY_BUDGET} reconnect attempts"
                            ),
                        });
                        return;
                    }
                }
            }
        }
    }
}

async fn connect_and_stream<A, R, RFut, D>(
    client: &net::http::Client,
    acquire: &mut A,
    revalidate: &mut R,
    run_id: &str,
    deliver: &mut D,
    cancel: &CancellationToken,
) -> StreamOutcome
where
    A: FnMut() -> Result<GraphqlEndpoint, WatchAcquireError>,
    R: FnMut() -> RFut,
    RFut: Future<Output = Result<(), BridgeError>>,
    D: FnMut(EvalRunWatchEvent) -> bool,
{
    if cancel.is_cancelled() {
        return StreamOutcome::Cancelled;
    }
    let endpoint = match acquire() {
        Ok(endpoint) => endpoint,
        Err(WatchAcquireError::ClientRestarting) => {
            return StreamOutcome::Transient {
                saw_snapshot: false,
            };
        }
        Err(WatchAcquireError::Access(error)) => {
            return StreamOutcome::Permanent {
                code: Some("access".to_owned()),
                message: error.to_string(),
            };
        }
    };
    let url = match eval_url(&endpoint, &["runs", run_id, "stream"]) {
        Ok(url) => url,
        Err(error) => {
            return StreamOutcome::Permanent {
                code: Some("invalid_endpoint".to_owned()),
                message: error.to_string(),
            };
        }
    };
    let send = endpoint.send_resolving(|ep| ep.authorize(client.get(url.clone())));
    let mut response = nuclei::select! {
        biased;
        _ = cancel.cancelled() => return StreamOutcome::Cancelled,
        result = nuclei::time::timeout(STREAM_SEND_TIMEOUT, send) => match result {
            Ok(Ok(Ok(response))) => response,
            Ok(Err(error)) => return StreamOutcome::Permanent {
                code: Some("config".to_owned()),
                message: error.to_string(),
            },
            Ok(Ok(Err(_))) | Err(_) => return StreamOutcome::Transient { saw_snapshot: false },
        },
    };

    let status = response.status();
    if !status.is_success() {
        let bytes = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return StreamOutcome::Cancelled,
            result = nuclei::time::timeout(STREAM_SEND_TIMEOUT, response.bytes()) => match result {
                Ok(Ok(bytes)) => bytes,
                _ => Default::default(),
            },
        };
        let parsed = serde_json::from_slice::<EvalErrorBody>(&bytes).ok();
        let code = parsed.as_ref().map(|b| b.code.clone());
        let message = parsed
            .map(|b| b.error)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("runtime returned HTTP {}", status.as_u16()));
        return match status.as_u16() {
            401 | 403 => StreamOutcome::Auth(message),
            408 | 425 | 429 | 500..=599 => StreamOutcome::Transient {
                saw_snapshot: false,
            },
            _ => StreamOutcome::Permanent { code, message },
        };
    }

    let mut buffer = Vec::new();
    let mut scanned = 0;
    let mut saw_snapshot = false;
    loop {
        let next = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return StreamOutcome::Cancelled,
            result = nuclei::time::timeout(STREAM_READ_TIMEOUT, response.chunk()) => match result {
                Ok(result) => result,
                Err(_) => return StreamOutcome::Transient { saw_snapshot },
            },
        };
        let chunk = match next {
            Ok(Some(chunk)) => chunk,
            Ok(None) if !buffer.is_empty() => return StreamOutcome::Transient { saw_snapshot },
            Ok(None) => return StreamOutcome::CleanEnd { saw_snapshot },
            Err(_) => return StreamOutcome::Transient { saw_snapshot },
        };
        buffer.extend_from_slice(&chunk);
        loop {
            match take_eval_event(&mut buffer, &mut scanned) {
                Ok(None) => break,
                Ok(Some(EvalStreamFrame::Comment)) => continue,
                Ok(Some(EvalStreamFrame::Snapshot(detail))) => {
                    if let Err(error) = revalidate().await {
                        return StreamOutcome::Auth(error.message);
                    }
                    saw_snapshot = true;
                    if !deliver(EvalRunWatchEvent::Snapshot { detail }) {
                        return StreamOutcome::Cancelled;
                    }
                }
                Ok(Some(EvalStreamFrame::Complete)) => return StreamOutcome::Complete,
                Ok(Some(EvalStreamFrame::Reconnect)) => {
                    return StreamOutcome::CleanEnd { saw_snapshot };
                }
                Ok(Some(EvalStreamFrame::Revoked)) => {
                    return StreamOutcome::Auth(
                        "operator authorization for eval stream was revoked".to_owned(),
                    );
                }
                Ok(Some(EvalStreamFrame::ServerError(body))) => {
                    return StreamOutcome::Permanent {
                        code: Some(body.code),
                        message: body.error,
                    };
                }
                Err(error) => {
                    return StreamOutcome::Permanent {
                        code: Some("decode_error".to_owned()),
                        message: format!("invalid eval stream event ({error:?})"),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::operations::eval::EvalRunStatus;

    #[test]
    fn eval_url_percent_encodes_path_segments() {
        let endpoint = GraphqlEndpoint::anonymous("http://127.0.0.1:9181/api/v0/graphql");
        let url = eval_url(&endpoint, &["definitions", "suite/a", "cases", "case 1"]).unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:9181/eval/definitions/suite%2Fa/cases/case%201"
        );
    }

    #[test]
    fn eval_url_rejects_empty_and_dot_segments() {
        let endpoint = GraphqlEndpoint::anonymous("http://127.0.0.1:9181/api/v0/graphql");
        for bad in ["", ".", ".."] {
            let err = eval_url(&endpoint, &["runs", bad]).unwrap_err();
            assert!(
                matches!(err, EvalClientError::Endpoint(_)),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn take_eval_event_parses_snapshot_comment_complete_and_error() {
        let mut buf = Vec::new();
        let mut scanned = 0;
        buf.extend_from_slice(
            b": keep-alive\n\nevent: snapshot\ndata: {\"run_id\":\"r1\",\"node_did\":\"did:key:n\",\"status\":\"running\",\"active\":true}\n\nevent: complete\ndata: {}\n\n",
        );
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::Comment))
        );
        match take_eval_event(&mut buf, &mut scanned) {
            Ok(Some(EvalStreamFrame::Snapshot(detail))) => {
                assert_eq!(detail.run_id, "r1");
                assert_eq!(detail.status, EvalRunStatus::Running);
                assert!(detail.active);
            }
            other => panic!("expected snapshot, got {other:?}"),
        }
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::Complete))
        );
        assert_eq!(take_eval_event(&mut buf, &mut scanned), Ok(None));
    }

    #[test]
    fn take_eval_event_parses_timeout_expired_revoked_and_error() {
        let mut buf = Vec::new();
        let mut scanned = 0;
        buf.extend_from_slice(
            b"event: timeout\ndata: {\"reason\":\"stream_lifetime_expired\"}\n\nevent: expired\ndata: {\"reason\":\"bearer_expired\"}\n\nevent: revoked\ndata: {\"reason\":\"operator_authority_revoked\"}\n\nevent: error\ndata: {\"code\":\"not_found\",\"error\":\"missing\"}\n\n",
        );
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::Reconnect))
        );
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::Reconnect))
        );
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::Revoked))
        );
        assert_eq!(
            take_eval_event(&mut buf, &mut scanned),
            Ok(Some(EvalStreamFrame::ServerError(EvalErrorBody {
                code: "not_found".to_owned(),
                error: "missing".to_owned(),
            })))
        );
    }

    #[test]
    fn advance_watch_phase_bounds_pre_snapshot_clean_ends_and_resets_after_snapshot() {
        let mut phase = WatchPhase::Starting { failures: 0 };
        for attempt in 1..RETRY_BUDGET {
            phase = advance_watch_phase(phase, false, WatchEvent::CleanEnd);
            assert_eq!(phase, WatchPhase::Backoff { failures: attempt });
            phase = watch_step(phase, WatchEvent::Retry);
        }
        phase = advance_watch_phase(phase, false, WatchEvent::CleanEnd);
        assert!(phase.is_final());

        let recovered = advance_watch_phase(
            WatchPhase::Starting { failures: 3 },
            true,
            WatchEvent::CleanEnd,
        );
        assert_eq!(recovered, WatchPhase::Backoff { failures: 0 });
    }
}
