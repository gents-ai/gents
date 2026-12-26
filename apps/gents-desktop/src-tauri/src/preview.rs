//! One hidden, nonpersistent webview per theme. No Desktop bootstrap, User
//! journal or bridge: only the node that started us can answer a data call.

use anyhow::{ensure, Context, Result};
use gents_store::local::preview::{MAX_DIMENSION, MAX_REPLY_BYTES, MAX_REQUEST_BYTES};
use serde_json::{json, Value};
use tauri::utils::config::BackgroundThrottlingPolicy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

pub(crate) struct Pipe {
    input: tokio::io::Stdin,
    output: tokio::io::Stdout,
}

impl Pipe {
    async fn exchange(&mut self, verb: &str, body: Value) -> Result<Value> {
        let message = serde_json::to_vec(&json!({ "verb": verb, "body": body }))?;
        ensure!(
            message.len() <= MAX_REQUEST_BYTES,
            "preview request too large"
        );
        self.output.write_u32(message.len().try_into()?).await?;
        self.output.write_all(&message).await?;
        self.output.flush().await?;
        if verb == "finished" {
            return Ok(Value::Null);
        }
        let size = self.input.read_u32().await? as usize;
        ensure!(size <= MAX_REPLY_BYTES, "preview reply too large");
        let mut response = vec![0; size];
        self.input.read_exact(&mut response).await?;
        Ok(serde_json::from_slice(&response)?)
    }
}

#[tauri::command]
pub(crate) async fn preview(
    app: tauri::AppHandle,
    pipe: tauri::State<'_, Mutex<Pipe>>,
    verb: String,
    body: Value,
) -> Result<Value, String> {
    let response = pipe.lock().await.exchange(&verb, body).await;
    if response.is_err() || verb == "finished" {
        app.exit(i32::from(response.is_err()));
    }
    response.map_err(|error| error.to_string())
}

pub fn run(mut args: impl Iterator<Item = String>) -> Result<()> {
    let theme = args.next().context("missing theme")?;
    let width = args.next().context("missing width")?.parse::<u32>()?;
    let height = args.next().context("missing height")?.parse::<u32>()?;
    ensure!(
        matches!(theme.as_str(), "light" | "dark") && args.next().is_none(),
        "invalid theme"
    );
    ensure!(
        (1..=MAX_DIMENSION).contains(&width) && (1..=MAX_DIMENSION).contains(&height),
        "invalid viewport"
    );
    let mut context = crate::bridge::context();
    context.config_mut().app.windows.clear();
    crate::bridge::preview_builder()
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
            use tauri::Manager as _;
            app.manage(Mutex::new(Pipe {
                input: tokio::io::stdin(),
                output: tokio::io::stdout(),
            }));
            let url = tauri::WebviewUrl::App(format!("ux-preview.html?theme={theme}").into());
            gents_desktop_bridge::navigation::restrict_window(tauri::WebviewWindowBuilder::new(
                app.handle(),
                "ux-preview",
                url,
            ))
            .on_navigation(|url| {
                url.as_str() == "about:srcdoc"
                    || (url.scheme() == "tauri"
                        && url.host_str() == Some("localhost")
                        && url.port().is_none()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.path() == "/ux-preview.html")
            })
            .background_throttling(BackgroundThrottlingPolicy::Disabled)
            .incognito(true)
            .decorations(false)
            .inner_size(f64::from(width), f64::from(height))
            .visible(false)
            .focused(false)
            .skip_taskbar(true)
            .build()?;
            Ok(())
        })
        .run(context)?;
    Ok(())
}
