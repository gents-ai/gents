use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Key, Nonce,
};
use hkdf::Hkdf;
use rand::TryRng as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::local::store_key::StoreKey;
use crate::local::store_migration::journal::exists_no_symlink;
use crate::local::store_migration::{Result, StoreMigrationError};

const SPILL_KEY_INFO: &[u8] = b"gents/store-migration/spill-v1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpillHandle {
    pub collection_index: u32,
    pub offset: u64,
    pub len: u64,
}

#[derive(Serialize, Deserialize)]
struct SpilledToolFilePayload {
    text: Option<String>,
    blob: Option<String>,
}

fn derive_spill_key(store_key: &StoreKey) -> Result<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0u8; 32]);
    store_key.with_secret(|secret| {
        Hkdf::<Sha256>::new(None, secret)
            .expand(SPILL_KEY_INFO, out.as_mut())
            .map_err(|_| StoreMigrationError::Export("deriving spill encryption key".to_owned()))
    })?;
    Ok(out)
}

fn build_aad(collection_index: u32, offset: u64) -> [u8; 12] {
    let mut aad = [0u8; 12];
    aad[..4].copy_from_slice(&collection_index.to_le_bytes());
    aad[4..].copy_from_slice(&offset.to_le_bytes());
    aad
}

fn encrypt_record(
    cipher: &Aes256Gcm,
    nonce_prefix: [u8; 4],
    seq: u64,
    collection_index: u32,
    offset: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes[..4].copy_from_slice(&nonce_prefix);
    nonce_bytes[4..].copy_from_slice(&seq.to_le_bytes());
    let aad = build_aad(collection_index, offset);
    let nonce = Nonce::from(nonce_bytes);
    let payload = Payload {
        msg: plaintext,
        aad: &aad,
    };
    let ciphertext = cipher
        .encrypt(&nonce, payload)
        .map_err(|_| StoreMigrationError::Export("encrypting spill record".to_owned()))?;
    let mut frame = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    frame.extend_from_slice(&nonce_bytes);
    frame.extend_from_slice(&ciphertext);
    Ok(frame)
}

fn decrypt_record(cipher: &Aes256Gcm, handle: SpillHandle, frame: &[u8]) -> Result<Vec<u8>> {
    if frame.len() < NONCE_LEN + TAG_LEN {
        return Err(StoreMigrationError::Export(
            "truncated encrypted spill record".to_owned(),
        ));
    }
    let (nonce_slice, ciphertext) = frame.split_at(NONCE_LEN);
    let nonce_arr: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| StoreMigrationError::Export("invalid spill nonce length".to_owned()))?;
    let aad = build_aad(handle.collection_index, handle.offset);
    let nonce = Nonce::from(nonce_arr);
    let payload = Payload {
        msg: ciphertext,
        aad: &aad,
    };
    cipher
        .decrypt(&nonce, payload)
        .map_err(|_| StoreMigrationError::Export("decrypting spill record".to_owned()))
}

fn prepare_spill_dir(dir: &Path) -> Result<()> {
    if exists_no_symlink(dir)? {
        let meta = fs::symlink_metadata(dir)?;
        if meta.is_dir() {
            fs::remove_dir_all(dir)?;
        } else if meta.is_file() {
            fs::remove_file(dir)?;
        } else {
            return Err(StoreMigrationError::SpecialFile {
                path: dir.to_path_buf(),
            });
        }
    }
    create_private_dir(dir)?;
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir(dir)
}

#[cfg(unix)]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path)
}

pub struct SpillWriter {
    dir: PathBuf,
    path: PathBuf,
    writer: Option<BufWriter<File>>,
    cipher: Option<Aes256Gcm>,
    nonce_prefix: [u8; 4],
    next_seq: u64,
    offset: u64,
}

impl SpillWriter {
    pub fn create(dir: PathBuf, store_key: &StoreKey) -> Result<Self> {
        let key = derive_spill_key(store_key)?;
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
        drop(key);
        prepare_spill_dir(&dir)?;
        let mut suffix = [0u8; 16];
        let mut nonce_prefix = [0u8; 4];
        rand::rngs::SysRng
            .try_fill_bytes(&mut suffix)
            .and_then(|()| rand::rngs::SysRng.try_fill_bytes(&mut nonce_prefix))
            .map_err(|e| StoreMigrationError::Export(format!("OS CSPRNG unavailable: {e}")))?;
        let path = dir.join(format!("spill-{}.enc", hex::encode(suffix)));
        let file = create_exclusive_private_file(&path)?;
        Ok(Self {
            dir,
            path,
            writer: Some(BufWriter::with_capacity(256 * 1024, file)),
            cipher: Some(cipher),
            nonce_prefix,
            next_seq: 0,
            offset: 0,
        })
    }

    pub fn append_fields(
        &mut self,
        collection_index: u32,
        fields: &Map<String, Value>,
    ) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(fields)?;
        self.append_bytes(collection_index, &bytes)
    }

    pub fn append_serialized_fields(
        &mut self,
        collection_index: u32,
        json_bytes: &[u8],
    ) -> Result<SpillHandle> {
        self.append_bytes(collection_index, json_bytes)
    }

    pub fn append_tool_file_version(
        &mut self,
        collection_index: u32,
        text: Option<String>,
        blob: Option<String>,
    ) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(&SpilledToolFilePayload { text, blob })?;
        self.append_bytes(collection_index, &bytes)
    }

    fn append_bytes(&mut self, collection_index: u32, plaintext: &[u8]) -> Result<SpillHandle> {
        let seq = self.next_seq;
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or_else(|| StoreMigrationError::Export("spill nonce sequence exhausted".into()))?;
        let offset = self.offset;
        let cipher = self
            .cipher
            .as_ref()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        let frame = encrypt_record(
            cipher,
            self.nonce_prefix,
            seq,
            collection_index,
            offset,
            plaintext,
        )?;
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        writer.write_all(&frame)?;
        let len = frame.len() as u64;
        self.offset += len;
        Ok(SpillHandle {
            collection_index,
            offset,
            len,
        })
    }

    pub fn finish(mut self) -> Result<SpillStore> {
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        let cipher = self
            .cipher
            .take()
            .ok_or_else(|| StoreMigrationError::Export("spill writer already closed".to_owned()))?;
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|e| StoreMigrationError::Io(e.into_error()))?;
        Ok(SpillStore {
            dir: std::mem::take(&mut self.dir),
            path: std::mem::take(&mut self.path),
            file: Some(file),
            cipher,
            nonce_prefix: self.nonce_prefix,
            next_seq: self.next_seq,
            write_pos: self.offset,
        })
    }
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        self.writer.take();
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
        if !self.dir.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub struct SpillStore {
    dir: PathBuf,
    path: PathBuf,
    file: Option<File>,
    cipher: Aes256Gcm,
    nonce_prefix: [u8; 4],
    next_seq: u64,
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

    pub fn append_fields(
        &mut self,
        collection_index: u32,
        fields: &Map<String, Value>,
    ) -> Result<SpillHandle> {
        let bytes = serde_json::to_vec(fields)?;
        let seq = self.next_seq;
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or_else(|| StoreMigrationError::Export("spill nonce sequence exhausted".into()))?;
        let offset = self.write_pos;
        let frame = encrypt_record(
            &self.cipher,
            self.nonce_prefix,
            seq,
            collection_index,
            offset,
            &bytes,
        )?;
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| StoreMigrationError::Export("spill store already closed".to_owned()))?;
        write_all_at(file, &frame, offset)?;
        let len = frame.len() as u64;
        self.write_pos += len;
        Ok(SpillHandle {
            collection_index,
            offset,
            len,
        })
    }

    fn read_bytes(&self, handle: SpillHandle) -> Result<Vec<u8>> {
        let len = usize::try_from(handle.len).map_err(|_| {
            StoreMigrationError::Export("spill entry exceeds addressable size".to_owned())
        })?;
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| StoreMigrationError::Export("spill store already closed".to_owned()))?;
        let mut buf = vec![0u8; len];
        read_exact_at(file, &mut buf, handle.offset)?;
        decrypt_record(&self.cipher, handle, &buf)
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        self.file.take();
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
        if !self.dir.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.dir);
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
