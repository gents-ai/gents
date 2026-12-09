use std::path::{Path, PathBuf};

use gents_store::test_support::STALL_CEILING;
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::net::unix::pipe::{OpenOptions, Receiver};

#[cfg(test)]
pub(crate) const HOLD: &str = "printf R > ready && read ignored < gate";

pub struct HeldProcess {
    ready: Receiver,
    // Keep a read/write descriptor on the FIFO so macOS kqueue does not report
    // immediate EOF on the non-blocking Receiver before the child opens it.
    _ready_hold: std::fs::File,
    input: PathBuf,
    writer: Option<nuclei::fs::File>,
}

impl HeldProcess {
    pub async fn new(directory: &Path) -> Self {
        let status = nuclei::process::Command::new("mkfifo")
            .current_dir(directory)
            .args(["ready", "gate"])
            .status()
            .await
            .unwrap();
        assert!(status.success(), "mkfifo exited with {status}");
        let ready_path = directory.join("ready");
        let _ready_hold = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&ready_path)
            .unwrap();
        let ready = OpenOptions::new().open_receiver(&ready_path).unwrap();
        Self {
            ready,
            _ready_hold,
            input: directory.join("gate"),
            writer: None,
        }
    }

    pub fn input(&self) -> &Path {
        &self.input
    }

    pub async fn release_line(&mut self) {
        if self.writer.is_some() {
            return;
        }
        let mut writer = nuclei::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.input)
            .await
            .unwrap();
        writer.write_all(b"settled\n").await.unwrap();
        writer.flush().await.unwrap();
        self.writer = Some(writer);
    }

    pub async fn entered(&mut self) {
        let signal = nuclei::time::timeout(STALL_CEILING, self.ready.read_u8())
            .await
            .expect("child did not signal readiness")
            .expect("reading child readiness");
        assert_eq!(signal, b'R');
    }
}
