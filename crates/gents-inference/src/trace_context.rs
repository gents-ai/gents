use rapidhash::RapidHashMap;

#[cfg(feature = "provider-clients")]
pub fn current_trace_context_headers() -> RapidHashMap<String, String> {
    use opentelemetry::global;
    use rapidhash::HashMapExt;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    let context = tracing::Span::current().context();
    let mut headers = RapidHashMap::new();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&context, &mut headers);
    });
    headers.retain(|name, value| !name.trim().is_empty() && !value.trim().is_empty());
    headers
}

#[cfg(not(feature = "provider-clients"))]
pub fn current_trace_context_headers() -> RapidHashMap<String, String> {
    RapidHashMap::default()
}
