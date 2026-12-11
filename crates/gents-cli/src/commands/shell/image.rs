use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use gents_protocol::request_input::RequestAttachment;
use gents_shell::source::Image;

/// A clipboard tool is an external process; dropping a timed-out one kills it.
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);

const NO_IMAGE: &str = "No image on the clipboard.";

const MACOS_SCRIPT: &str =
    "try\nthe clipboard as «class PNGf»\non error\nthe clipboard as JPEG picture\nend try";

const WINDOWS_SCRIPT: &str = "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
    $image = [System.Windows.Forms.Clipboard]::GetImage(); \
    if ($image) { $stream = New-Object System.IO.MemoryStream; \
    $image.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png); \
    [Convert]::ToBase64String($stream.ToArray()) }";

/// The image at `path`, else the clipboard's, frozen by the attachment owner.
pub(super) async fn read(path: Option<String>) -> Result<Image, String> {
    let (name, bytes) = match path {
        Some(path) => {
            let name = Path::new(&path)
                .file_name()
                .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
            let bytes = nuclei::task::spawn_blocking(move || std::fs::read(path)).await;
            let bytes = bytes.map_err(|error| format!("Couldn’t read {name}: {error}"))?;
            (name, bytes)
        }
        None => ("clipboard".to_string(), clipboard().await?),
    };
    let attachment = RequestAttachment::from_bytes(&name, &bytes).map_err(|e| e.to_string())?;
    Ok(Image {
        name: attachment.name,
        media_type: attachment.media_type,
        data: attachment.data,
    })
}

/// Each platform's own clipboard tool, its output read as bytes.
async fn clipboard() -> Result<Vec<u8>, String> {
    if cfg!(target_os = "macos") {
        let out = run("osascript", &["-e", MACOS_SCRIPT]).await?;
        return out
            .and_then(|out| applescript_data(&out))
            .ok_or_else(|| NO_IMAGE.to_string());
    }
    if cfg!(windows) {
        let args = ["-NoProfile", "-NonInteractive", "-STA", "-Command"];
        let out = run("powershell.exe", &[&args[..], &[WINDOWS_SCRIPT]].concat()).await?;
        return out
            .and_then(|out| STANDARD.decode(out.trim_ascii()).ok())
            .ok_or_else(|| NO_IMAGE.to_string());
    }
    let tools: [(&str, &[&str]); 2] = [
        ("wl-paste", &["--no-newline", "--type", "image/png"]),
        (
            "xclip",
            &["-selection", "clipboard", "-target", "image/png", "-out"],
        ),
    ];
    let mut ran = false;
    for (program, args) in tools {
        match run(program, args).await {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => ran = true,
            Err(_) => {}
        }
    }
    Err(match ran {
        true => NO_IMAGE.to_string(),
        false => "Reading the clipboard needs wl-paste or xclip.".to_string(),
    })
}

/// The tool's output, or `None` when it ran and held no image. Exit status and output decide,
/// never the tool's words.
async fn run(program: &str, args: &[&str]) -> Result<Option<Vec<u8>>, String> {
    let mut command = nuclei::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = gents_session::exec::native_spawn::output_nuclei(&mut command);
    let output = nuclei::time::timeout(CLIPBOARD_TIMEOUT, output)
        .await
        .map_err(|_| format!("{program} timed out"))?
        .map_err(|error| format!("Couldn’t run {program}: {error}"))?;
    Ok((output.status.success() && !output.stdout.is_empty()).then_some(output.stdout))
}

/// The bytes of AppleScript's `«data PNGf89504E47…»`.
fn applescript_data(out: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(out).ok()?.trim();
    let hex = text.strip_prefix("«data ")?.strip_suffix('»')?.get(4..)?;
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16];

    #[test]
    fn applescript_data_is_the_hex_after_its_class() {
        let out = "«data JPEGFFD8FFE00010»\n".as_bytes();
        assert_eq!(applescript_data(out).as_deref(), Some(JPEG));
        assert_eq!(applescript_data("«data PNGf8»".as_bytes()), None);
        assert_eq!(applescript_data(b"text"), None);
    }

    #[nuclei::test]
    async fn a_file_is_read_whole_and_typed_by_its_bytes() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("photo.png");
        std::fs::write(&path, JPEG).unwrap();
        let image = read(Some(path.display().to_string())).await.unwrap();
        assert_eq!(
            (image.name.as_str(), image.media_type.as_str()),
            ("photo.png", "image/jpeg")
        );
        std::fs::write(&path, "not an image").unwrap();
        let refused = read(Some(path.display().to_string())).await.unwrap_err();
        assert!(refused.starts_with("Unsupported file"), "{refused}");
        let missing = folder.path().join("gone.png").display().to_string();
        let refused = read(Some(missing)).await.unwrap_err();
        assert!(refused.contains("gone.png"), "{refused}");
    }
}
