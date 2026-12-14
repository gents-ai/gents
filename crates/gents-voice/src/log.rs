//! A plain-text log of what the conversation decided and when, kept to
//! troubleshoot it: dropped phrases, pauses and their cause, and how long a
//! reply took to be heard. Lines are written on a thread of their own, so a
//! slow disk never stalls the conversation.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Where the log goes unless `GENTS_VOICE_LOG` names another file.
const DEFAULT_PATH: &str = ".gents/logs/voice.log";
/// The log is started afresh once it grows past this.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct VoiceLog {
    lines: Option<mpsc::Sender<String>>,
    started: Instant,
}

impl VoiceLog {
    /// Logs to `GENTS_VOICE_LOG`, else `~/.gents/logs/voice.log`; nowhere when
    /// neither can be found or `GENTS_VOICE_LOG` is empty.
    pub fn open() -> Self {
        let path = match std::env::var_os("GENTS_VOICE_LOG") {
            Some(path) if path.is_empty() => None,
            Some(path) => Some(PathBuf::from(path)),
            None => std::env::var_os("HOME").map(|home| Path::new(&home).join(DEFAULT_PATH)),
        };
        match path {
            Some(path) => Self::to(path),
            None => Self::off(),
        }
    }

    pub fn to(path: PathBuf) -> Self {
        let (lines, received) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("gents-voice-log".into())
            .spawn(move || write(&path, &received))
            .map_or_else(
                |_| Self::off(),
                |_| Self {
                    lines: Some(lines),
                    started: Instant::now(),
                },
            )
    }

    pub fn off() -> Self {
        Self {
            lines: None,
            started: Instant::now(),
        }
    }

    /// Records `line` with the wall-clock time and the seconds since the
    /// conversation started.
    pub fn line(&self, line: impl std::fmt::Display) {
        let Some(lines) = &self.lines else { return };
        let since = self.started.elapsed().as_secs_f64();
        let _ = lines.send(format!("{} +{since:.3}s {line}", timestamp()));
    }
}

fn write(path: &Path, lines: &mpsc::Receiver<String>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    while let Ok(line) = lines.recv() {
        let _ = writeln!(file, "{line}");
    }
}

/// UTC as `YYYY-MM-DDTHH:MM:SS.mmmZ`, without a date crate.
fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let (secs, millis) = (now.as_secs(), now.subsec_millis());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (year, month, day) = civil(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_430), (2025, 12, 8));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn lines_reach_the_file_in_a_directory_made_for_it() {
        let dir = std::env::temp_dir().join(format!("gents-voice-log-{}", std::process::id()));
        let path = dir.join("logs").join("voice.log");
        let (lines, received) = mpsc::channel();
        let log = VoiceLog {
            lines: Some(lines),
            started: Instant::now(),
        };
        log.line("hello");
        log.line("again");
        drop(log);
        write(&path, &received);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].ends_with("s hello") && lines[1].ends_with("s again"),
            "{text}"
        );
        assert!(
            lines[0].starts_with("20") && lines[0].contains("Z +0."),
            "{text}"
        );
    }

    #[test]
    fn a_log_that_is_off_takes_lines_quietly() {
        VoiceLog::off().line("nowhere");
    }
}
