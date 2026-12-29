use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::local::store_migration::{Result, StoreMigrationError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillHandle {
    pub offset: u64,
    pub len: u64,
}

#[derive(Serialize, Deserialize)]
struct SpilledToolFilePayload {
    text: Option<String>,
    blob: Option<String>,
}

pub struct SpillWriter {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
    offset: u64,
}

impl SpillWriter {
    pub fn create(path: PathBuf) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            path,
            writer: Some(BufWriter::with_capacity(256 * 1024, file)),
            offset: 0,
        })
    }

    pub fn append_fields(&mut self, fields: &Map<String, Value>) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(fields)?;
        self.append_bytes(&bytes)
    }

    pub fn append_tool_file_version(
        &mut self,
        text: Option<String>,
        blob: Option<String>,
    ) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(&SpilledToolFilePayload { text, blob })?;
        self.append_bytes(&bytes)
    }

    fn append_bytes(&mut self, bytes: &[u8]) -> Result<SpillHandle> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        let offset = self.offset;
        writer.write_all(bytes)?;
        let len = bytes.len() as u64;
        self.offset += len;
        Ok(SpillHandle { offset, len })
    }

    pub fn finish(mut self) -> Result<SpillStore> {
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|e| StoreMigrationError::Io(e.into_error()))?;
        Ok(SpillStore {
            path: std::mem::take(&mut self.path),
            file,
            write_pos: self.offset,
        })
    }
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        self.writer.take();
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub struct SpillStore {
    path: PathBuf,
    file: File,
    write_pos: u64,
}

impl SpillStore {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_fields(&self, handle: SpillHandle) -> Result<Map<String, Value>> {
        let bytes = self.read_bytes(handle)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn read_tool_file_version(
        &self,
        handle: SpillHandle,
    ) -> Result<(Option<String>, Option<String>)> {
        let bytes = self.read_bytes(handle)?;
        let payload: SpilledToolFilePayload = serde_json::from_slice(&bytes)?;
        Ok((payload.text, payload.blob))
    }

    pub fn append_fields(&mut self, fields: &Map<String, Value>) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(fields)?;
        let offset = self.write_pos;
        write_all_at(&self.file, &bytes, offset)?;
        let len = bytes.len() as u64;
        self.write_pos += len;
        Ok(SpillHandle { offset, len })
    }

    fn read_bytes(&self, handle: SpillHandle) -> Result<Vec<u8>> {
        let len = usize::try_from(handle.len).map_err(|_| {
            StoreMigrationError::Export("spill entry exceeds addressable size".to_owned())
        })?;
        let mut buf = vec![0u8; len];
        read_exact_at(&self.file, &mut buf, handle.offset)?;
        Ok(buf)
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    file.read_exact_at(buf, offset)
}

#[cfg(not(unix))]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(offset))?;
    clone.read_exact(buf)
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    file.write_all_at(buf, offset)
}

#[cfg(not(unix))]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Seek as _, SeekFrom};
    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(offset))?;
    clone.write_all(buf)
}
