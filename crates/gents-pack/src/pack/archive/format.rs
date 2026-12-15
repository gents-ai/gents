use std::io::{self, BufRead, Read, Write};
#[cfg(test)]
use std::path::Path;

use anyhow::{ensure, Context, Result};
use flate2::bufread::GzDecoder;
use flate2::{Compression, GzBuilder};
use gents_fs_runner::beneath::{OpenRoot, RootDir};
use serde::{Deserialize, Serialize};

use crate::pack::core_packs::{
    check_gents_version, runtime_release, PluginInterfaceError, Release,
};
use crate::pack::{
    declared_paths, is_distributable_asset_path, validate_manifest, PackDigester, PackManifest,
};

use super::{MAX_DECOMPRESSED_BYTES, MAX_ENTRIES, MAX_PACK_BYTES};

pub const FORMAT: &str = "gents-pack";
pub const FORMAT_VERSION: u32 = 1;
pub const MEDIA_TYPE: &str = "application/vnd.gents.pack";
pub const EXTENSION: &str = "pack";
pub const HEADER_ENTRY: &str = "pack.json";
/// The untrusted first archive entry is buffered before parsing, including by
/// header-only readers, so it has its own allocation bound.
const MAX_HEADER_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackHeader {
    pub format: String,
    pub format_version: u32,
    pub digest: String,
    pub coordinate: String,
    pub version: String,
}

impl PackHeader {
    fn describe(manifest: &PackManifest, digest: String) -> Self {
        Self {
            format: FORMAT.to_owned(),
            format_version: FORMAT_VERSION,
            digest,
            coordinate: format!("{}/{}", manifest.metadata.namespace, manifest.name),
            version: manifest.version.clone(),
        }
    }

    pub fn file_name(&self) -> String {
        pack_file_name(&self.coordinate, &self.version)
    }
}

/// The file `pack build` writes for `coordinate` at `version`.
pub fn pack_file_name(coordinate: &str, version: &str) -> String {
    format!("{}-{version}.{EXTENSION}", coordinate.replace('/', "."))
}

pub fn digest_hex(digest: &str) -> Result<&str> {
    let hex = digest
        .strip_prefix("sha256:")
        .with_context(|| format!("{digest:?} is not a pack digest; expected sha256:<64 hex>"))?;
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "{digest:?} is not a pack digest; expected sha256:<64 lowercase hex>"
    );
    Ok(hex)
}

#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub compressed: u64,
    pub decompressed: u64,
    pub entries: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            compressed: MAX_PACK_BYTES as u64,
            decompressed: MAX_DECOMPRESSED_BYTES,
            entries: MAX_ENTRIES,
        }
    }
}

#[derive(Debug)]
pub struct VerifiedPack {
    pub header: PackHeader,
    pub manifest: PackManifest,
    pub manifest_bytes: Vec<u8>,
}

/// Why an archive did not open. A caller deciding on the release a pack was
/// built for matches `Interface`; every other failure is `Invalid`.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// A well-formed pack built for a Gents release this runtime does not load.
    #[error(transparent)]
    Interface(#[from] PluginInterfaceError),
    /// Not a readable, self-consistent pack whose manifest validates.
    #[error(fmt = gents_protocol::error_chain::held)]
    Invalid(#[source] anyhow::Error),
}

/// Opens a pack: its structure, its digest, the Gents release it was built
/// for (checked against [`runtime_release`]), then its manifest.
pub fn read_pack(
    input: impl Read,
    bounds: Bounds,
    asset: impl FnMut(&str, &mut dyn Read) -> Result<()>,
) -> Result<VerifiedPack, OpenError> {
    let verified = read_unchecked(input, bounds, asset).map_err(OpenError::Invalid)?;
    check_gents_version(&runtime_release(), &verified.manifest)?;
    validate_manifest(&verified.manifest.name, &verified.manifest).map_err(OpenError::Invalid)?;
    Ok(verified)
}

fn read_unchecked(
    input: impl Read,
    bounds: Bounds,
    mut asset: impl FnMut(&str, &mut dyn Read) -> Result<()>,
) -> Result<VerifiedPack> {
    let compressed = io::BufReader::new(BoundedReader::new(input, bounds.compressed, "compressed"));
    let decompressed = BoundedReader::new(
        GzDecoder::new(compressed),
        bounds.decompressed,
        "decompressed",
    );
    let mut archive = tar::Archive::new(decompressed);

    let mut header: Option<PackHeader> = None;
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut digest = PackDigester::default();
    let mut count = 0usize;
    for entry in archive.entries().context("reading the pack")? {
        let mut entry = entry.context("reading a pack entry")?;
        count += 1;
        ensure!(
            count <= bounds.entries,
            "pack carries more than {} entries",
            bounds.entries
        );
        ensure!(
            entry.header().entry_type().is_file(),
            "pack member {:?} is not a regular file",
            entry.path().ok().map(|path| path.display().to_string())
        );
        let path = entry
            .path()
            .context("reading a pack member's path")?
            .to_str()
            .context("a pack member path is not valid UTF-8")?
            .to_owned();

        if header.is_none() {
            ensure!(
                path == HEADER_ENTRY,
                "this file does not start with {HEADER_ENTRY}, so it is not a .{EXTENSION} file"
            );
            header = Some(read_header(&mut entry)?);
            continue;
        }
        ensure!(
            path != HEADER_ENTRY && is_distributable_asset_path(&path),
            "pack member {path:?} is not a path a pack may carry"
        );
        if let Some(previous) = paths.last() {
            ensure!(
                path.as_str() > previous.as_str(),
                "pack member {path:?} is out of order or repeated after {previous:?}"
            );
        }
        let len = entry
            .header()
            .size()
            .context("reading a pack member's size")?;
        digest.begin_entry(&path, len);
        let mut hashing = HashingReader {
            inner: &mut entry,
            digest: &mut digest,
        };
        if path == "manifest.json" {
            let mut bytes = Vec::new();
            hashing
                .read_to_end(&mut bytes)
                .context("reading manifest.json")?;
            manifest_bytes = Some(bytes);
        } else {
            asset(&path, &mut hashing).with_context(|| format!("reading pack member {path:?}"))?;
            io::copy(&mut hashing, &mut io::sink())
                .with_context(|| format!("reading pack member {path:?}"))?;
        }
        paths.push(path);
    }
    let mut decompressed = archive.into_inner();
    io::copy(&mut decompressed, &mut io::sink()).context("reading the end of the pack")?;
    let mut compressed = decompressed.inner.into_inner();
    ensure!(
        compressed
            .fill_buf()
            .context("reading the end of the pack")?
            .is_empty(),
        "the file has data after the end of the pack"
    );

    let header =
        header.with_context(|| format!("this file is empty, so it is not a .{EXTENSION} file"))?;
    let manifest_bytes =
        manifest_bytes.context("this pack carries no manifest.json, so it is not a pack")?;
    let manifest =
        PackManifest::from_slice(&manifest_bytes).context("the pack manifest is not valid JSON")?;

    let declared = declared_paths(&manifest);
    for path in &declared {
        ensure!(
            paths.binary_search(path).is_ok(),
            "the pack declares {path:?} and does not carry it"
        );
    }
    for path in &paths {
        ensure!(
            declared.binary_search(path).is_ok(),
            "the pack carries {path:?}, which its manifest does not declare"
        );
    }

    let computed = digest.finish();
    ensure!(
        computed == header.digest,
        "{HEADER_ENTRY} claims digest {} but the contents hash to {computed}",
        header.digest
    );
    let described = PackHeader::describe(&manifest, computed);
    ensure!(
        described == header,
        "{HEADER_ENTRY} describes {} {} but the manifest is {} {}",
        header.coordinate,
        header.version,
        described.coordinate,
        described.version,
    );
    Ok(VerifiedPack {
        header,
        manifest,
        manifest_bytes,
    })
}

pub fn peek_header(input: impl Read, bounds: Bounds) -> Result<PackHeader> {
    let compressed = io::BufReader::new(BoundedReader::new(input, bounds.compressed, "compressed"));
    let decompressed = BoundedReader::new(
        GzDecoder::new(compressed),
        bounds.decompressed,
        "decompressed",
    );
    let mut archive = tar::Archive::new(decompressed);
    let mut entries = archive.entries().context("reading the pack")?;
    let mut entry = entries
        .next()
        .with_context(|| format!("this file is empty, so it is not a .{EXTENSION} file"))??;
    let path = entry
        .path()
        .context("reading a pack member's path")?
        .to_str()
        .context("a pack member path is not valid UTF-8")?
        .to_owned();
    ensure!(
        path == HEADER_ENTRY,
        "this file does not start with {HEADER_ENTRY}, so it is not a .{EXTENSION} file"
    );
    read_header(&mut entry)
}

fn read_header(entry: &mut impl Read) -> Result<PackHeader> {
    let mut bytes = Vec::new();
    entry
        .take(MAX_HEADER_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {HEADER_ENTRY}"))?;
    ensure!(
        bytes.len() as u64 <= MAX_HEADER_BYTES,
        "{HEADER_ENTRY} is larger than {MAX_HEADER_BYTES} bytes"
    );
    #[derive(Deserialize)]
    struct Probe {
        format: Option<String>,
        format_version: Option<u32>,
    }
    let probe: Probe = serde_json::from_slice(&bytes)
        .with_context(|| format!("{HEADER_ENTRY} is not valid JSON"))?;
    ensure!(
        probe.format.as_deref() == Some(FORMAT),
        "{HEADER_ENTRY} does not describe a gents config pack"
    );
    let version = probe.format_version.unwrap_or_default();
    ensure!(
        version == FORMAT_VERSION,
        "this pack uses format version {version}; this gents reads version {FORMAT_VERSION}, \
         so update gents to install it"
    );
    serde_json::from_slice(&bytes).with_context(|| format!("{HEADER_ENTRY} is malformed"))
}

pub fn write_pack(dir: impl OpenRoot, out: impl Write) -> Result<PackHeader> {
    write_pack_bounded(&dir.open_root()?, out, Bounds::default())
}

fn write_pack_bounded(dir: &RootDir, out: impl Write, bounds: Bounds) -> Result<PackHeader> {
    write_pack_validated(dir, out, bounds, None, |manifest| {
        validate_manifest(&manifest.name, manifest)
    })
}

/// [`write_pack`] for a source directory, as `gents config pack build` and an
/// install of the directory pack it: a manifest that declares no
/// `gents_version` is packed declaring `release`, the packing runtime's own,
/// and the digest covers the manifest as packed.
pub fn write_built_pack(
    dir: impl OpenRoot,
    out: impl Write,
    release: &Release,
) -> Result<PackHeader> {
    write_pack_validated(
        &dir.open_root()?,
        out,
        Bounds::default(),
        Some(release),
        |manifest| validate_manifest(&manifest.name, manifest),
    )
}

/// [`pack_dir`] for a pack built for a Gents release this runtime does not
/// load: a fixture of an archive another runtime built.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn pack_dir_for_any_interface(dir: impl OpenRoot) -> Result<(Vec<u8>, PackHeader)> {
    let mut bytes = Vec::new();
    let header = write_pack_validated(
        &dir.open_root()?,
        &mut bytes,
        Bounds::default(),
        None,
        |manifest| {
            let current = PackManifest {
                gents_version: None,
                ..manifest.clone()
            };
            validate_manifest(&current.name, &current)
        },
    )?;
    Ok((bytes, header))
}

/// The manifest as packed with `gents_version` set to `release`.
fn stamped_manifest(manifest_bytes: &[u8], release: &Release) -> Result<Vec<u8>> {
    let mut raw: serde_json::Value =
        serde_json::from_slice(manifest_bytes).context("parsing manifest.json")?;
    raw.as_object_mut()
        .context("manifest.json is not a JSON object")?
        .insert(
            "gents_version".to_owned(),
            serde_json::Value::String(release.to_string()),
        );
    let mut bytes = serde_json::to_vec_pretty(&raw).context("encoding manifest.json")?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn packed_manifest<'a>(stamped: Option<&'a [u8]>, path: &str) -> Option<&'a [u8]> {
    stamped.filter(|_| path == "manifest.json")
}

/// The files a pack is written from: a directory, or entries already held.
trait PackFiles {
    fn manifest(&self) -> Result<Vec<u8>>;
    fn declared(&self, path: &str) -> Result<(Box<dyn Read + '_>, u64)>;
    fn shown(&self) -> String;
}

impl PackFiles for RootDir {
    fn manifest(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        crate::pack::open_pack_asset(self, "manifest.json")?
            .read_to_end(&mut bytes)
            .context("reading manifest.json")?;
        Ok(bytes)
    }

    fn declared(&self, path: &str) -> Result<(Box<dyn Read + '_>, u64)> {
        let (file, len) = open_declared(self, path)?;
        Ok((Box::new(file), len))
    }

    fn shown(&self) -> String {
        self.path().display().to_string()
    }
}

impl PackFiles for std::collections::BTreeMap<String, Vec<u8>> {
    fn manifest(&self) -> Result<Vec<u8>> {
        self.get("manifest.json")
            .cloned()
            .context("the pack holds no manifest.json")
    }

    fn declared(&self, path: &str) -> Result<(Box<dyn Read + '_>, u64)> {
        let bytes = self
            .get(path)
            .with_context(|| format!("the pack declares {path:?} and holds no such file"))?;
        Ok((Box::new(bytes.as_slice()), bytes.len() as u64))
    }

    fn shown(&self) -> String {
        "the held pack files".to_owned()
    }
}

fn ensure_held_files_declared(
    files: &std::collections::BTreeMap<String, Vec<u8>>,
    manifest: &PackManifest,
) -> Result<()> {
    validate_manifest(&manifest.name, manifest)?;
    let declared = declared_paths(manifest);
    if let Some(extra) = files.keys().find(|path| !declared.contains(path)) {
        anyhow::bail!("the pack holds {extra:?}, which its manifest does not declare");
    }
    Ok(())
}

pub fn write_pack_files(
    files: &std::collections::BTreeMap<String, Vec<u8>>,
    out: impl Write,
) -> Result<PackHeader> {
    write_pack_validated(files, out, Bounds::default(), None, |manifest| {
        ensure_held_files_declared(files, manifest)
    })
}

/// [`write_built_pack`] from files already held in memory, keyed by their
/// path in the pack: nothing is read from a directory, so nothing a process
/// writes while the pack is written reaches it. Every declared file must be
/// held, and a held file the manifest does not declare is refused.
pub fn write_built_pack_files(
    files: &std::collections::BTreeMap<String, Vec<u8>>,
    out: impl Write,
    release: &Release,
) -> Result<PackHeader> {
    write_pack_validated(files, out, Bounds::default(), Some(release), |manifest| {
        ensure_held_files_declared(files, manifest)
    })
}

fn write_pack_validated(
    dir: &impl PackFiles,
    out: impl Write,
    bounds: Bounds,
    stamp: Option<&Release>,
    validate: impl FnOnce(&PackManifest) -> Result<()>,
) -> Result<PackHeader> {
    let manifest_bytes = dir.manifest()?;
    let mut manifest =
        PackManifest::from_slice(&manifest_bytes).context("parsing manifest.json")?;
    let stamped = match stamp {
        Some(release) if manifest.gents_version.is_none() => {
            manifest.gents_version = Some(release.to_string());
            Some(stamped_manifest(&manifest_bytes, release)?)
        }
        _ => None,
    };
    validate(&manifest)?;
    let paths = declared_paths(&manifest);
    ensure!(
        paths.len() < bounds.entries,
        "the pack declares {} files, over the {} entry bound",
        paths.len(),
        bounds.entries
    );

    let mut total = 0u64;
    let mut digest = PackDigester::default();
    for path in &paths {
        if let Some(bytes) = packed_manifest(stamped.as_deref(), path) {
            total += bytes.len() as u64;
            digest.begin_entry(path, bytes.len() as u64);
            digest.update(bytes);
            continue;
        }
        let (mut file, len) = dir.declared(path)?;
        total += len;
        ensure!(
            total <= bounds.decompressed,
            "the pack's files exceed the {} byte bound",
            bounds.decompressed
        );
        digest.begin_entry(path, len);
        copy_exact(&mut file, len, &mut DigestWriter(&mut digest), path)?;
    }
    let header = PackHeader::describe(&manifest, digest.finish());
    let header_bytes = serde_json::to_vec(&header).context("encoding pack.json")?;

    let counted = CountingWriter {
        inner: out,
        written: 0,
    };
    let gz = GzBuilder::new()
        .mtime(0)
        .write(counted, Compression::default());
    let mut builder = tar::Builder::new(gz);
    append_entry(
        &mut builder,
        HEADER_ENTRY,
        header_bytes.len() as u64,
        header_bytes.as_slice(),
    )?;
    let mut again = PackDigester::default();
    for path in &paths {
        if let Some(bytes) = packed_manifest(stamped.as_deref(), path) {
            let len = bytes.len() as u64;
            again.begin_entry(path, len);
            let hashing = HashingReader {
                inner: bytes,
                digest: &mut again,
            };
            append_entry(&mut builder, path, len, hashing)?;
            continue;
        }
        let (file, len) = dir.declared(path)?;
        again.begin_entry(path, len);
        let hashing = HashingReader {
            inner: file.take(len),
            digest: &mut again,
        };
        append_entry(&mut builder, path, len, hashing)?;
    }
    ensure!(
        again.finish() == header.digest,
        "a file in {} changed while the pack was being written; build it again",
        dir.shown()
    );
    let counted = builder
        .into_inner()
        .context("finishing the pack")?
        .finish()
        .context("finishing pack compression")?;
    ensure!(
        counted.written <= bounds.compressed,
        "the pack is {} bytes compressed, over the {} byte bound",
        counted.written,
        bounds.compressed
    );
    Ok(header)
}

pub fn pack_dir(dir: impl OpenRoot) -> Result<(Vec<u8>, PackHeader)> {
    let mut bytes = Vec::new();
    let header = write_pack(dir, &mut bytes)?;
    Ok((bytes, header))
}

/// [`pack_dir`] as [`write_built_pack`] packs it, so a check reports the
/// digest the build produces.
pub fn pack_built_dir(dir: impl OpenRoot, release: &Release) -> Result<(Vec<u8>, PackHeader)> {
    let mut bytes = Vec::new();
    let header = write_built_pack(dir, &mut bytes, release)?;
    Ok((bytes, header))
}

fn open_declared(dir: &RootDir, path: &str) -> Result<(std::fs::File, u64)> {
    let file = crate::pack::open_pack_asset(dir, path).with_context(|| {
        format!(
            "the pack declares {path:?} and it is unreadable; a plugin's artifact has to be \
             built before the pack is packed"
        )
    })?;
    let metadata = file
        .metadata()
        .with_context(|| format!("reading declared pack asset {path:?}"))?;
    ensure!(
        metadata.is_file(),
        "the pack declares {path:?} and it is not a regular file"
    );
    Ok((file, metadata.len()))
}

fn copy_exact(from: &mut impl Read, len: u64, to: &mut impl Write, path: &str) -> Result<()> {
    let copied = io::copy(&mut from.take(len), to).with_context(|| format!("reading {path:?}"))?;
    ensure!(
        copied == len,
        "{path:?} changed while the pack was being written; build it again"
    );
    Ok(())
}

pub(super) fn append_entry(
    builder: &mut tar::Builder<impl Write>,
    path: &str,
    len: u64,
    data: impl Read,
) -> Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_size(len);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_entry_type(tar::EntryType::Regular);
    builder
        .append_data(&mut header, path, data)
        .with_context(|| format!("writing pack member {path:?}"))
}

struct HashingReader<'a, R> {
    inner: R,
    digest: &'a mut PackDigester,
}

impl<R> Read for HashingReader<'_, R>
where
    R: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.digest.update(&buf[..n]);
        Ok(n)
    }
}

struct DigestWriter<'a>(&'a mut PackDigester);

impl Write for DigestWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W> Write for CountingWriter<W>
where
    W: Write,
{
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct BoundedReader<R> {
    inner: R,
    limit: u64,
    read: u64,
    what: &'static str,
}

impl<R> BoundedReader<R> {
    fn new(inner: R, limit: u64, what: &'static str) -> Self {
        Self {
            inner,
            limit,
            read: 0,
            what,
        }
    }
}

impl<R> Read for BoundedReader<R>
where
    R: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if self.read > self.limit {
            return Err(io::Error::other(format!(
                "pack is more than {} {} bytes",
                self.limit, self.what
            )));
        }
        Ok(n)
    }
}

#[cfg(test)]
pub(super) fn write_pack_with(dir: &Path, bounds: Bounds) -> Result<(Vec<u8>, PackHeader)> {
    let mut bytes = Vec::new();
    let header = write_pack_bounded(&dir.open_root()?, &mut bytes, bounds)?;
    Ok((bytes, header))
}
