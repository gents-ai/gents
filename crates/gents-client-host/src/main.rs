use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use gents_store::client_journal::paths::DesktopPaths;

#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(long)]
    home: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with = "stdio")]
    serve: bool,
    #[arg(long)]
    stdio: bool,
    #[arg(long, hide = true)]
    editor_store: bool,
    #[arg(long, hide = true, requires = "editor_store")]
    allow_keychain_prompts: bool,
    #[arg(long, conflicts_with_all = ["home", "serve", "stdio"])]
    describe: bool,
    #[arg(long, hide = true, conflicts_with_all = ["home", "serve", "stdio", "editor_store", "allow_keychain_prompts", "describe"])]
    editor_checkpoints: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with_all = ["home", "serve", "stdio", "editor_store", "allow_keychain_prompts", "describe", "editor_checkpoints"])]
    unlock_runtime_keys: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with_all = ["home", "serve", "stdio", "editor_store", "allow_keychain_prompts", "describe", "editor_checkpoints", "unlock_runtime_keys"])]
    unlock_and_prepare_runtime: Option<PathBuf>,
}

mod editor_checkpoints;
#[cfg(any(unix, windows))]
mod editor_store;
#[cfg(any(unix, windows))]
mod native;

#[cfg(windows)]
mod windows_stdio;

fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| !argument.to_string_lossy().starts_with('-'))
    {
        return gents_client_ops::runtime_cli::run_without_keychain_prompts(
            gents_store::local::crdt_extension::CrdtExtensions::none(),
        );
    }
    let args = Args::parse();
    if let Some(home) = &args.unlock_and_prepare_runtime {
        let runtime = edge::EdgeRuntime::start(gents_store::edge_runtime::gents_edge_config(
            "gents-client-host",
            gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
        ))?;
        let edge = runtime.edge().clone();
        gents_protocol::graphql::install_process_edge(edge.clone());
        #[expect(
            clippy::disallowed_methods,
            reason = "client-host entry point owns the process EdgeRuntime"
        )]
        let result = edge.block_on(gents_client_ops::runtime_cli::prepare_runtime_after_unlock(
            home,
            edge.clone(),
        ))?;
        let _ = runtime.shutdown();
        return result;
    }
    if let Some(home) = &args.unlock_runtime_keys {
        let runtime = nuclei::runtime::Builder::new().worker_threads(0).build()?;
        return runtime.block_on(gents_host::prepare_runtime::unlock_runtime_keys(home));
    }
    if let Some(directory) = args.editor_checkpoints {
        return editor_checkpoints::serve(
            &directory,
            std::io::stdin().lock(),
            std::io::stdout().lock(),
        );
    }
    let attachment_process = !args.serve && !args.describe;
    let runtime = edge::EdgeRuntime::start(gents_store::edge_runtime::gents_edge_config(
        "gents-client-host",
        gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
    ))?;
    let edge = runtime.edge().clone();
    gents_protocol::graphql::install_process_edge(edge.clone());
    #[expect(
        clippy::disallowed_methods,
        reason = "client-host entry point owns the process EdgeRuntime"
    )]
    let result = edge.block_on(client_main(args, edge.clone()))?;
    if attachment_process {
        // Stdin reads cannot be cancelled while editor stdin is open. The
        // server owns request execution and database cleanup; this attachment
        // exits without joining its remaining input read.
        std::mem::forget(runtime);
    } else {
        let _ = runtime.shutdown();
    }
    result
}

async fn client_main(args: Args, edge: edge::Edge) -> Result<()> {
    if args.describe {
        use gents_desktop_bridge::host::protocol;
        let mut output = std::io::stdout().lock();
        serde_json::to_writer(
            &mut output,
            &serde_json::json!({
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
                "protocolVersion": protocol::PROTOCOL_VERSION,
                "mailboxQuestionVersion": gents_protocol::mailbox_question::MAILBOX_QUESTION_VERSION,
                "maxFrameBytes": protocol::MAX_FRAME_BYTES,
                "commands": protocol::ClientCommand::NAMES,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "transportSupported": cfg!(unix),
                "localRuntimeCli": true,
                "runtimeKeyUnlock": true,
                "runtimeKeyUnlockAndPrepare": true,
                "runtimeToolRootChange": true,
                "runtimePreparationVersion": gents_protocol::serve_lifecycle::preparation::RUNTIME_PREPARATION_VERSION,
                "editorStoreBootstrapVersion": protocol::EDITOR_STORE_BOOTSTRAP_VERSION,
                "editorCheckpointVersion": editor_checkpoints::VERSION,
                "editorCheckpointSupported": cfg!(unix),
            }),
        )?;
        output.write_all(b"\n")?;
        return Ok(());
    }
    anyhow::ensure!(
        cfg!(unix),
        "The native Gents client requires a Unix host. Use WSL or a remote Linux host on Windows."
    );
    gents_desktop_bridge::logging::init_tracing_with_config(gents_desktop_bridge::TracingConfig {
        filter: None,
        console: true,
    });
    let paths = match args.home {
        Some(home) => {
            anyhow::ensure!(
                home.is_absolute(),
                "client home must be an absolute directory"
            );
            DesktopPaths::from_root(home)
        }
        None => DesktopPaths::platform_default()?,
    };
    #[cfg(any(unix, windows))]
    return if args.serve {
        native::serve(paths, args.editor_store, args.allow_keychain_prompts, edge).await
    } else {
        native::attach(paths, args.editor_store, args.allow_keychain_prompts).await
    };
    #[cfg(not(any(unix, windows)))]
    {
        let _ = paths;
        anyhow::bail!("the native client transport is not available on this platform")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_runtime_unlock_is_separate_from_history_and_automatic_modes() {
        let args = Args::try_parse_from([
            "gents-client-host",
            "--unlock-and-prepare-runtime",
            "/runtime",
        ])
        .unwrap();
        assert_eq!(
            args.unlock_and_prepare_runtime,
            Some(PathBuf::from("/runtime"))
        );
        for extra in ["--stdio", "--serve", "--describe", "--editor-store"] {
            assert!(
                Args::try_parse_from([
                    "gents-client-host",
                    "--unlock-and-prepare-runtime",
                    "/runtime",
                    extra
                ])
                .is_err(),
                "{extra}"
            );
        }
        let automatic = Args::try_parse_from([
            "gents-client-host",
            "--stdio",
            "--home",
            "/history",
            "--editor-store",
        ])
        .unwrap();
        assert!(automatic.unlock_and_prepare_runtime.is_none());
    }
}
