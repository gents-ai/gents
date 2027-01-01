use gents_desktop_core::ansi::strip_ansi;
use nuclei::io::{AsyncRead, AsyncReadExt};

/// How much of the first line is kept: the bar shows far less, and escapes take the rest.
pub(super) const LINE_BYTES: usize = 4096;

/// Reads `stream` to its end, so its writer never blocks, keeping the start of its first line.
pub(super) async fn first_line(stream: &mut (impl AsyncRead + Unpin), line: &mut Vec<u8>) {
    let mut buf = [0; 1024];
    let mut whole = false;
    while let Ok(read @ 1..) = stream.read(&mut buf).await {
        if whole {
            continue;
        }
        let end = buf[..read].iter().position(|byte| *byte == b'\n');
        let part = &buf[..end.unwrap_or(read)];
        line.extend_from_slice(&part[..part.len().min(LINE_BYTES - line.len())]);
        whole = end.is_some() || line.len() == LINE_BYTES;
    }
}

/// `line` as the bar shows it, if anything is left to show.
pub(super) fn shown(line: &[u8]) -> Option<String> {
    let text = strip_ansi(&String::from_utf8_lossy(line)).replace('\t', " ");
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}
