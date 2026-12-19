use std::ffi::OsStr;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::terminal::base64;

/// What herdr-core runs to bring the shell back after it loses its terminal: the Program Resume
/// Protocol, OSC 7577 rev 0.6.
pub struct Resume {
    exe: PathBuf,
    home: PathBuf,
    cwd: Option<PathBuf>,
}

impl Resume {
    pub fn new(exe: PathBuf, home: PathBuf, cwd: Option<PathBuf>) -> Resume {
        Resume { exe, home, cwd }
    }
}

/// The protocol's token alphabet and length.
pub(crate) fn valid_token(token: &str) -> bool {
    (22..=64).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(crate) struct Reporter {
    resume: Resume,
    token: String,
    pid: u32,
    reported: Option<String>,
}

impl Reporter {
    pub(crate) fn new(resume: Resume, token: &str, pid: u32) -> Reporter {
        Reporter {
            resume,
            token: token.to_owned(),
            pid,
            reported: None,
        }
    }

    /// `gents --home <home>`, continuing `session` when there is one.
    pub(crate) fn changes(&mut self, session: Option<&str>, now: u64) -> String {
        let resume = &self.resume;
        let continued = session
            .into_iter()
            .flat_map(|session| [OsStr::new("--continue"), OsStr::new(session)]);
        let argv = [
            resume.exe.as_os_str(),
            OsStr::new("--home"),
            resume.home.as_os_str(),
        ]
        .into_iter()
        .chain(continued)
        .map(|arg| base64(arg.as_encoded_bytes()))
        .collect::<Vec<_>>()
        .join(",");
        if self.reported.as_ref() == Some(&argv) {
            return String::new();
        }
        let mut body = format!("pid={}:time={now}:argv={argv}", self.pid);
        if let Some(cwd) = &resume.cwd {
            body.push_str(":cwd=");
            body.push_str(&base64(cwd.as_os_str().as_encoded_bytes()));
        }
        self.reported = Some(argv);
        self.sequence(&body)
    }

    pub(crate) fn clear(&self, now: u64) -> String {
        self.sequence(&format!("pid={}:time={now}:clear=1", self.pid))
    }

    fn sequence(&self, body: &str) -> String {
        format!("\x1b]7577;{body}:mac={}\x1b\\", mac(body, &self.token))
    }
}

fn mac(body: &str, token: &str) -> String {
    Sha256::digest(format!("{body}:{token}"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "abcdefghijklmnopqrstuv";

    fn reporter() -> Reporter {
        let resume = Resume::new(
            "/usr/local/bin/gents".into(),
            "/tmp/.gents".into(),
            Some("/work".into()),
        );
        Reporter::new(resume, TOKEN, 7)
    }

    #[test]
    fn the_spec_clear_example_matches() {
        let resume = Resume::new("/x".into(), "/h".into(), None);
        assert_eq!(
            Reporter::new(resume, "dummy-token-replace-me", 74877).clear(1795543200),
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
    }

    #[test]
    fn a_report_restores_the_shown_session_on_its_home() {
        assert_eq!(
            reporter().changes(Some("s2"), 100),
            "\x1b]7577;pid=7:time=100:argv=L3Vzci9sb2NhbC9iaW4vZ2VudHM=,LS1ob21l,L3RtcC8uZ2VudHM=,LS1jb250aW51ZQ==,czI=:cwd=L3dvcms=:mac=4d92f0063aab93858aad4ac836ce471f478a5271ee139d2c00f38da6bbbf4d9f\x1b\\"
        );
    }

    #[test]
    fn only_a_changed_argv_reports_again() {
        let mut reporter = reporter();
        assert!(!reporter.changes(Some("s2"), 100).is_empty());
        assert_eq!(reporter.changes(Some("s2"), 101), "", "nothing changed");
        let home_only = reporter.changes(None, 102);
        assert!(
            home_only.contains("argv=L3Vzci9sb2NhbC9iaW4vZ2VudHM=,LS1ob21l,L3RtcC8uZ2VudHM=:cwd="),
            "{home_only:?}"
        );
        assert!(
            !reporter.changes(Some("s3"), 103).is_empty(),
            "another session"
        );
    }

    #[test]
    fn paths_are_sent_as_their_bytes() {
        let resume = Resume::new("/x".into(), "/tmp/my gents/é".into(), None);
        let report = Reporter::new(resume, TOKEN, 7).changes(None, 100);
        assert!(
            report.contains(",L3RtcC9teSBnZW50cy/DqQ==:mac="),
            "{report:?}"
        );
        assert!(!report.contains(":cwd="), "{report:?}");
    }

    #[test]
    fn tokens_outside_the_spec_are_refused() {
        assert!(!valid_token(&"a".repeat(21)));
        assert!(valid_token("ABCDEFGHIJ0123456789_-"));
        assert!(valid_token(&"a".repeat(64)));
        assert!(!valid_token(&"a".repeat(65)));
        assert!(!valid_token("a+bcdefghijklmnopqrstuv"));
    }
}
