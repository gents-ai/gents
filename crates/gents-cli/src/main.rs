/// External premise: glibc arenas retain DefraDB query churn at ~2.5x live heap, causing memcg OOM kills.
#[cfg(all(
    not(any(target_os = "android", target_os = "ios")),
    not(all(
        feature = "heap-profiling",
        any(target_os = "linux", target_os = "macos")
    ))
))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Sampling is enabled at process start with `_RJEM_MALLOC_CONF`; the normal
/// binary keeps mimalloc, including when a profiling build is not requested.
#[cfg(all(
    feature = "heap-profiling",
    any(target_os = "linux", target_os = "macos")
))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() {
    gents_shell::host::take_resume_token();
    let gents_server::CliExit { stderr, result } =
        gents_server::run_cli(gents_store::local::crdt_extension::CrdtExtensions::none());
    if let Err(error) = &result {
        if let Some(code) = gents_server::wait_stopped_exit_code(error.as_ref()) {
            stderr.write(&error.to_string());
            std::process::exit(code);
        }
        if let Some(code) = gents_server::signal_exit_code(error.as_ref()) {
            stderr.write(&error.to_string());
            std::process::exit(code);
        }
        tracing::error!(error = %format!("{error:#}"), "gents exited with an error");
        if let Some(code) = gents_server::refused_exit_code(error.as_ref()) {
            stderr.write(&format!("Error: {error:#}"));
            std::process::exit(code);
        }
    }
    if let Err(error) = result {
        // The layout and exit status of returning the error from `main`, with
        // a passed-through message printed once.
        stderr.write(&format!(
            "Error: {}",
            gents_protocol::error_chain::ErrorReport(error.as_ref())
        ));
        let backtrace = error.backtrace();
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            eprintln!("\nStack backtrace:\n{backtrace}");
        }
        std::process::exit(1);
    }
}
