//! Sidecar client for `gents __desktop-op`.
//!
//! Runs local pack management, dynamic workflow promotion, and fresh standard
//! home provisioning through the bundled `gents` executable instead of linking
//! the full runtime and core packs into `gents-desktop-tauri`.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;

use gents_protocol::desktop_op::{DesktopOpRequest, DesktopOpResponse};
use gents_store::client_error::BridgeError;
use serde::de::DeserializeOwned;
use tauri::{AppHandle, Runtime};

use crate::state::DesktopAppState;
use crate::tauri_commands::service_executable::resolve_gents_executable;
use crate::types::PackInstallError;

async fn invoke_raw<R>(
    app: &AppHandle<R>,
    state: &DesktopAppState,
    request: DesktopOpRequest,
) -> Result<DesktopOpResponse, BridgeError>
where
    R: Runtime,
{
    let executable = resolve_gents_executable(app, state.policy.service_executable.as_deref())?;
    let payload = serde_json::to_vec(&request)
        .map_err(|error| BridgeError::untyped(format!("encoding desktop operation: {error}")))?;
    let output = tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new(&executable)
            .arg("__desktop-op")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                BridgeError::untyped(format!(
                    "starting {} __desktop-op: {error}",
                    executable.display()
                ))
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&payload).map_err(|error| {
                BridgeError::untyped(format!("writing desktop operation input: {error}"))
            })?;
        }
        child.wait_with_output().map_err(|error| {
            BridgeError::untyped(format!("waiting for desktop operation: {error}"))
        })
    })
    .await
    .map_err(|error| BridgeError::untyped(format!("joining desktop operation: {error}")))??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if !trimmed.is_empty() {
        if let Ok(response) = serde_json::from_str::<DesktopOpResponse>(trimmed) {
            return Ok(response);
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !trimmed.is_empty() {
        trimmed
    } else {
        "the runtime exited without answering"
    };
    Err(BridgeError::untyped(format!(
        "gents __desktop-op failed ({}): {detail}",
        output.status
    )))
}

pub(super) async fn run<R, T>(
    app: &AppHandle<R>,
    state: &DesktopAppState,
    request: DesktopOpRequest,
) -> Result<T, BridgeError>
where
    R: Runtime,
    T: DeserializeOwned,
{
    match invoke_raw(app, state, request).await? {
        DesktopOpResponse::Ok { value } => serde_json::from_value(value)
            .map_err(|error| BridgeError::untyped(format!("invalid pack report: {error}"))),
        DesktopOpResponse::Error { message, .. } => Err(BridgeError::untyped(message)),
    }
}

pub(super) async fn run_install<R, T>(
    app: &AppHandle<R>,
    state: &DesktopAppState,
    request: DesktopOpRequest,
) -> Result<T, PackInstallError>
where
    R: Runtime,
    T: DeserializeOwned,
{
    let response = invoke_raw(app, state, request)
        .await
        .map_err(|error| PackInstallError {
            error: Box::new(error),
            pack_refusal: None,
        })?;
    match response {
        DesktopOpResponse::Ok { value } => {
            serde_json::from_value(value).map_err(|error| PackInstallError {
                error: Box::new(BridgeError::untyped(format!(
                    "invalid pack report: {error}"
                ))),
                pack_refusal: None,
            })
        }
        DesktopOpResponse::Error {
            message,
            pack_refusal,
        } => Err(PackInstallError {
            error: Box::new(BridgeError::untyped(message)),
            pack_refusal: pack_refusal.map(Box::new),
        }),
    }
}

pub(super) struct StandardHomeOptions {
    pub home: PathBuf,
    pub desktop_root: PathBuf,
    pub node_name: String,
    pub tool_ceiling: gents_service::args::ToolCeilingArg,
    pub tool_root: Option<PathBuf>,
    pub store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    pub default_packs: bool,
    pub registry: Option<String>,
}

fn tool_ceiling_wire(value: gents_service::args::ToolCeilingArg) -> &'static str {
    match value {
        gents_service::args::ToolCeilingArg::MetaOnly => "meta_only",
        gents_service::args::ToolCeilingArg::Readonly => "readonly",
        gents_service::args::ToolCeilingArg::Readwrite => "readwrite",
    }
}

fn custody_wire(value: gents_store::local::store_key::StoreKeyCustodyChoice) -> &'static str {
    match value {
        gents_store::local::store_key::StoreKeyCustodyChoice::Keychain => "keychain",
        gents_store::local::store_key::StoreKeyCustodyChoice::File => "file",
    }
}

/// Ensures `options.home` is initialized and configured with `tool_ceiling`,
/// `tool_root`, and `registry`. An existing home updates `init.json` in place;
/// a fresh home delegates full initialization (including bundled core packs) to
/// `gents __desktop-op`.
pub(super) async fn ensure_standard_home<R>(
    app: &AppHandle<R>,
    state: &DesktopAppState,
    options: StandardHomeOptions,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    let home = options.home.clone();
    let existing =
        tokio::task::spawn_blocking(move || gents_service::home_state::read_init_config(&home))
            .await
            .map_err(|error| BridgeError::untyped(format!("reading home init config: {error}")))?
            .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;

    if let Some(mut stored) = existing {
        stored.tool_ceiling = options.tool_ceiling;
        stored.tool_root = options
            .tool_root
            .map(|path| path.to_string_lossy().into_owned());
        if let Some(registry) =
            gents_store::local::home::normalize_registry(options.registry.as_deref())
        {
            stored.registry = Some(registry);
        }
        let home = options.home;
        tokio::task::spawn_blocking(move || {
            gents_service::home_state::write_init_config(&home, &stored)
        })
        .await
        .map_err(|error| BridgeError::untyped(format!("writing home init config: {error}")))?
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;
        return Ok(());
    }

    let _: serde_json::Value = run(
        app,
        state,
        DesktopOpRequest::EnsureStandardHome {
            home: options.home,
            desktop_root: options.desktop_root,
            node_name: options.node_name,
            tool_ceiling: tool_ceiling_wire(options.tool_ceiling).to_owned(),
            tool_root: options.tool_root,
            store_key_custody: custody_wire(options.store_key_custody).to_owned(),
            default_packs: options.default_packs,
            registry: options.registry,
        },
    )
    .await?;
    Ok(())
}
