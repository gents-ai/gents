use std::env;
use std::time::Duration;

use anyhow::{Context, Result};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry::{global, KeyValue};
use opentelemetry_otlp::WithHttpConfig as _;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanExporter};
use opentelemetry_sdk::Resource;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer, Layered};
use tracing_subscriber::{fmt, prelude::*, EnvFilter, Registry};

const DEFAULT_OTLP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct NetHttpClient {
    edge: edge::Edge,
    http: net::http::Client,
}

#[async_trait::async_trait]
impl opentelemetry_http::HttpClient for NetHttpClient {
    async fn send_bytes(
        &self,
        request: opentelemetry_http::Request<opentelemetry_http::Bytes>,
    ) -> std::result::Result<
        opentelemetry_http::Response<opentelemetry_http::Bytes>,
        opentelemetry_http::HttpError,
    > {
        // OpenTelemetry's batch exporter polls this future on a plain std
        // thread via `futures_executor::block_on`; run the `net::http` I/O on
        // the process `Edge` runtime so nuclei timers and sockets stay on it.
        let http = self.http.clone();
        self.edge
            .spawn(async move {
                let (parts, body) = request.into_parts();
                let response = http
                    .request(parts.method, parts.uri.to_string())
                    .headers(parts.headers)
                    .body(body)
                    .send()
                    .await?
                    .error_for_status()?;
                let status = response.status();
                let headers = response.headers().clone();
                let body = response.bytes().await?;
                let mut http_response = opentelemetry_http::Response::builder()
                    .status(status)
                    .body(body)?;
                *http_response.headers_mut() = headers;
                Ok::<_, opentelemetry_http::HttpError>(http_response)
            })
            .within(Duration::MAX)
            .await
            .map_err(|error| -> opentelemetry_http::HttpError { Box::new(error) })?
    }
}

const DEFAULT_SERVICE_NAME: &str = "gents";
const DEFAULT_HOSTNAME: &str = "unknown";
const TRACER_NAME: &str = "gents";

pub struct TelemetryGuard {
    tracer_provider: Option<SdkTracerProvider>,
}

fn with_default_transport_noise_filters(filter: EnvFilter) -> EnvFilter {
    const NOISE_DIRECTIVES: &[&str] = &[
        "p2p=warn",
        "defra_pinc=warn",
        "pinc=warn",
        // Upstream defradb.rs emits spurious FK-join warnings on primary AgentSession.filed_under joins.
        "query::plan::type_join::join_side=error",
    ];
    // Equal-specificity directives added later replace earlier ones. Parse the
    // built-in noise floor first so explicit RUST_LOG directives remain the
    // final authority for any transport target they mention.
    EnvFilter::new(format!("{},{}", NOISE_DIRECTIVES.join(","), filter))
}

impl TelemetryGuard {
    pub fn shutdown(self) {
        let Some(provider) = self.tracer_provider else {
            return;
        };

        if let Err(error) = provider.force_flush() {
            tracing::warn!(%error, "force flushing OTLP tracer provider failed");
        }
        if let Err(error) = provider.shutdown() {
            tracing::warn!(%error, "shutting down OTLP tracer provider failed");
        }
    }

    pub async fn shutdown_async(self) {
        if self.tracer_provider.is_none() {
            return;
        }
        nuclei::task::spawn_blocking(move || self.shutdown()).await;
    }
}

fn log_rate_ceiling() -> gents_session::log_rate::RateLimitFilter {
    gents_session::log_rate::RateLimitFilter::new(
        gents_session::log_rate::RateLimitConfig::default(),
    )
}

/// Logs the warnings and errors of `targets` to the platform's system log alone, for a process
/// that draws on its terminal. Does nothing where there is none, or once a subscriber is installed.
pub fn init_system_log(category: &'static str, targets: &[&str]) {
    let Some(native) = gents_session::native_logging::layer(category) else {
        return;
    };
    let _ = system_log_subscriber(native, targets).try_init();
}

/// The filter is fixed: `RUST_LOG` exported for another process would otherwise send this one's
/// debug records, its dependencies' too, to the system log.
fn system_log_subscriber<L>(output: L, targets: &[&str]) -> impl tracing::Subscriber + Send + Sync
where
    L: Layer<Layered<Targets, Registry>> + Send + Sync + 'static,
{
    let warnings =
        Targets::new().with_targets(targets.iter().map(|target| (*target, LevelFilter::WARN)));
    tracing_subscriber::registry()
        .with(warnings)
        .with(output.with_filter(log_rate_ceiling()))
}

/// `system_log` replaces the console layer with the platform's system log.
pub fn init(
    default_log_filter: &str,
    system_log: bool,
    edge: edge::Edge,
) -> Result<TelemetryGuard> {
    install_trace_context_propagator();

    let env_filter = with_default_transport_noise_filters(
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_log_filter)),
    );
    let native = system_log
        .then(|| gents_session::native_logging::layer("runtime"))
        .flatten();
    let console = native.is_none();

    if !otlp_enabled_from_env() {
        tracing_subscriber::registry()
            .with(env_filter)
            .with(native.map(|layer| layer.with_filter(log_rate_ceiling())))
            .with(console.then(|| {
                fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_filter(log_rate_ceiling())
            }))
            .try_init()
            .context("initializing tracing subscriber")?;
        return Ok(TelemetryGuard {
            tracer_provider: None,
        });
    }

    let service_name = resolve_service_name();
    let timeout = resolve_otlp_timeout();
    let http = net::http::Client::builder(edge.clone())
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()
        .context("building HTTP client for OTLP exporter")?;
    let http_client = NetHttpClient { edge, http };
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(http_client)
        .build()
        .context("building OTLP span exporter")?;
    let provider = build_tracer_provider_with_batch_exporter(&service_name, exporter);
    let tracer = provider.tracer(TRACER_NAME);

    tracing_subscriber::registry()
        .with(env_filter)
        .with(native.map(|layer| layer.with_filter(log_rate_ceiling())))
        .with(console.then(|| {
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(log_rate_ceiling())
        }))
        .with(tracing_opentelemetry::layer().with_tracer(tracer))
        .try_init()
        .context("initializing tracing subscriber")?;

    tracing::info!(
        service_name = %service_name,
        otlp_endpoint = %configured_otlp_endpoint().unwrap_or_default(),
        "OTLP trace export enabled"
    );

    Ok(TelemetryGuard {
        tracer_provider: Some(provider),
    })
}

fn install_trace_context_propagator() {
    global::set_text_map_propagator(TraceContextPropagator::new());
}

fn build_tracer_provider_with_batch_exporter<T>(
    service_name: &str,
    exporter: T,
) -> SdkTracerProvider
where
    T: SpanExporter + 'static,
{
    SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(build_resource(service_name))
        .build()
}

fn build_resource(service_name: &str) -> Resource {
    Resource::builder_empty()
        .with_service_name(service_name.to_string())
        .with_attributes([
            KeyValue::new("service.namespace", "sourcenetwork"),
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new(
                "service.instance.id",
                format!("{}:{}", resolve_hostname(), std::process::id()),
            ),
        ])
        .build()
}

fn otlp_enabled_from_env() -> bool {
    configured_otlp_endpoint().is_some()
}

fn configured_otlp_endpoint() -> Option<String> {
    env_var_nonempty("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .or_else(|| env_var_nonempty("OTEL_EXPORTER_OTLP_ENDPOINT"))
}

fn resolve_service_name() -> String {
    env_var_nonempty("OTEL_SERVICE_NAME").unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_string())
}

fn resolve_otlp_timeout() -> Duration {
    env_var_nonempty("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT")
        .or_else(|| env_var_nonempty("OTEL_EXPORTER_OTLP_TIMEOUT"))
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_OTLP_TIMEOUT)
}

fn env_var_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn resolve_hostname() -> String {
    gents_protocol::host::hostname()
        .map(|host| host.to_string_lossy().to_string())
        .unwrap_or_else(|_| DEFAULT_HOSTNAME.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::{system_log_subscriber, with_default_transport_noise_filters};
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::EnvFilter;

    #[derive(Clone, Default)]
    struct Passed(Arc<Mutex<Vec<String>>>);

    impl<S> Layer<S> for Passed
    where
        S: tracing::Subscriber,
    {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let event = event.metadata();
            let passed = format!("{} {}", event.level(), event.target());
            self.0.lock().unwrap().push(passed);
        }
    }

    #[test]
    fn the_system_log_takes_only_warnings_of_the_named_targets_whatever_rust_log_says() {
        const CHILD: &str = "GENTS_TEST_SYSTEM_LOG_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let passed = Passed::default();
            let subscriber =
                system_log_subscriber(passed.clone(), &["shell::status", "shell::prefs"]);
            tracing::subscriber::with_default(subscriber, || {
                tracing::error!(target: "shell::status", "");
                tracing::warn!(target: "shell::prefs", "");
                tracing::info!(target: "shell::status", "");
                tracing::trace!(target: "shell::prefs", "");
                tracing::warn!(target: "shell::source", "");
                tracing::error!(target: "dependency", "");
            });
            assert_eq!(
                *passed.0.lock().unwrap(),
                ["ERROR shell::status", "WARN shell::prefs"]
            );
            return;
        }
        // A process of its own carries `RUST_LOG`, leaving this one's environment alone.
        let module = module_path!().split_once("::").unwrap().1;
        let test = format!(
            "{module}::the_system_log_takes_only_warnings_of_the_named_targets_whatever_rust_log_says"
        );
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", &test])
            .env(CHILD, "1")
            .env("RUST_LOG", "trace");
        let ran = gents_store::native_spawn::output_std(&mut child).unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && told.contains("1 passed"), "{told}");
    }

    #[test]
    fn default_noise_filter_mutes_defra_type_join_fk_warning_unless_overridden() {
        let default = with_default_transport_noise_filters(EnvFilter::new("info")).to_string();
        assert!(
            default.contains("query::plan::type_join::join_side=error"),
            "{default}"
        );
        let overridden = with_default_transport_noise_filters(EnvFilter::new(
            "info,query::plan::type_join::join_side=warn",
        ))
        .to_string();
        assert!(
            overridden.contains("query::plan::type_join::join_side=warn")
                && !overridden.contains("query::plan::type_join::join_side=error"),
            "{overridden}"
        );
    }
}
