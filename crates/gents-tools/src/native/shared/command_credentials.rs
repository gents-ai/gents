use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{ensure, Context as _, Result};
use gents_store::client_journal::paths::DesktopPaths;

/// These host credential namespaces are excluded even when a workspace contains
/// the user's home. Resolved links are also excluded; hard-link aliases outside
/// those namespaces refuse launch rather than leaving a readable name.
/// Host-side namespace replacement after inspection is outside the child sandbox's authority.
const USER_CREDENTIALS: &[&str] = &[
    ".ssh",
    ".aws",
    ".config/gh",
    ".netrc",
    ".gnupg",
    "Library/Keychains",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".npmrc",
    ".docker/config.json",
    ".kube",
    ".azure",
    ".config/gcloud",
];

#[derive(Debug)]
pub(super) struct CredentialProtection {
    paths: BTreeSet<PathBuf>,
    #[cfg(target_os = "macos")]
    firmlinks: gents_session::workspace::sandbox::MacosFirmlinks,
}

pub(super) async fn capture(
    call: &gents_loop::tool::ToolCallEnvelope,
) -> Result<CredentialProtection> {
    capture_with_worker(call, capture_native).await
}

#[cfg(target_os = "macos")]
pub(super) async fn capture_with_firmlinks(
    call: &gents_loop::tool::ToolCallEnvelope,
    firmlinks: gents_session::workspace::sandbox::MacosFirmlinks,
) -> Result<CredentialProtection> {
    capture_with_worker(call, move |runtime_home, approval_home| {
        let paths = collect_host_native_paths(runtime_home, approval_home)?;
        CredentialProtection::capture_with_firmlinks(paths, firmlinks)
    })
    .await
}

async fn capture_with_worker<F>(
    call: &gents_loop::tool::ToolCallEnvelope,
    worker: F,
) -> Result<CredentialProtection>
where
    F: FnOnce(Option<PathBuf>, Option<PathBuf>) -> Result<CredentialProtection> + Send + 'static,
{
    let context = crate::runtime_context::tool_runtime_context(call);
    let runtime_home = context
        .as_ref()
        .and_then(|context| context.runtime_home.clone());
    let node_did = context.and_then(|context| context.node_did);
    let approval_home = crate::plugin::approval::workspace::command_context_home(
        crate::runtime_context::host(call).approval.as_ref(),
    );
    let result = nuclei::task::spawn_blocking(move || worker(runtime_home, approval_home))
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("credential inspection worker failed: {error}"))
        .and_then(|result| result);
    report_capture_failure(result, node_did.as_deref())
}

fn report_capture_failure<T>(result: Result<T>, node_did: Option<&str>) -> Result<T> {
    result.inspect_err(|_| {
        crate::native::command_observability::credential_inspection_failed(node_did)
    })
}

fn collect_host_native_paths(
    runtime_home: Option<PathBuf>,
    approval_home: Option<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let mut homes = vec![account_home()?];
    if let Some(home) = dirs::home_dir() {
        homes.push(home);
    }
    collect_native_paths(homes, dirs::data_local_dir(), runtime_home, approval_home)
}

fn capture_native(
    runtime_home: Option<PathBuf>,
    approval_home: Option<PathBuf>,
) -> Result<CredentialProtection> {
    CredentialProtection::capture(collect_host_native_paths(runtime_home, approval_home)?)
}

#[cfg(test)]
fn capture_native_in(
    homes: Vec<PathBuf>,
    data_local: Option<PathBuf>,
    runtime_home: Option<PathBuf>,
    approval_home: Option<PathBuf>,
) -> Result<CredentialProtection> {
    CredentialProtection::capture(collect_native_paths(
        homes,
        data_local,
        runtime_home,
        approval_home,
    )?)
}

fn collect_native_paths(
    homes: Vec<PathBuf>,
    data_local: Option<PathBuf>,
    runtime_home: Option<PathBuf>,
    approval_home: Option<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let runtimes = runtime_home
        .into_iter()
        .chain(approval_home)
        .collect::<BTreeSet<_>>();
    let mut paths = host_exclusions(&homes, data_local);
    // Inactive homes may have a different configuration schema. Their standard
    // credential paths do not require decoding configuration or walking data.
    for home in inactive_runtime_homes(&homes)? {
        paths.extend(standard_runtime_credentials(&home)?);
    }
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        let config = PathBuf::from(config);
        paths.extend([config.join("gh"), config.join("gcloud")]);
    }
    if let Some(cargo) = std::env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
        let cargo = PathBuf::from(cargo);
        paths.extend([cargo.join("credentials"), cargo.join("credentials.toml")]);
    }
    for home in runtimes {
        paths.extend(runtime_credentials(&home)?);
    }
    Ok(paths)
}

fn host_exclusions(homes: &[PathBuf], data_local: Option<PathBuf>) -> Vec<PathBuf> {
    let mut paths = homes
        .iter()
        .flat_map(|home| account_credentials(home))
        .collect::<Vec<_>>();
    if let Some(data) = data_local {
        paths.extend(client_state_credentials(&data));
    }
    paths
}

fn account_credentials(account: &Path) -> Vec<PathBuf> {
    let data_dirs = account_data_dirs(account, DesktopPaths::account_data_dir(account));
    USER_CREDENTIALS
        .iter()
        .map(|name| account.join(name))
        .chain(
            data_dirs
                .iter()
                .flat_map(|data| client_state_credentials(data)),
        )
        .collect()
}

fn account_data_dirs(account: &Path, derived: PathBuf) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let default = DesktopPaths::default_account_data_dir(account);
        if default != derived {
            return vec![derived, default];
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = account;
    vec![derived]
}

fn client_state_credentials(data: &Path) -> Vec<PathBuf> {
    let desktop = DesktopPaths::for_data_dir(data);
    let cli = desktop.cli_client();
    desktop
        .client_records()
        .into_iter()
        .chain(cli.client_records())
        .map(Path::to_owned)
        .collect()
}

/// Each account's `~/.gents` and the home the operator's commands open without
/// `--home` (the remembered folder). An unreadable remembered file fails the
/// capture rather than leaving that home unprotected. The runtime's own home
/// adds its full credential set through `runtimes` in `capture_native`.
#[cfg(not(any(test, feature = "test-home-guard")))]
fn inactive_runtime_homes(homes: &[PathBuf]) -> Result<Vec<PathBuf>> {
    Ok(homes
        .iter()
        .map(|account| account.join(".gents"))
        .chain(Some(gents_store::local::home::default_home_dir()?))
        .collect())
}

#[cfg(any(test, feature = "test-home-guard"))]
fn inactive_runtime_homes(_homes: &[PathBuf]) -> Result<Vec<PathBuf>> {
    static NAMESPACE: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| {
        tempfile::Builder::new()
            .prefix("gents-test-credentials-")
            .tempdir()
            .unwrap()
    });
    Ok(vec![NAMESPACE.path().join("runtime")])
}

fn runtime_credentials(home: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = standard_runtime_credentials(home)?;
    match std::fs::symlink_metadata(gents_store::local::home::init_config_path(home)) {
        Ok(_) => {
            let config = gents_store::local::home::read_init_config::<serde_json::Value, serde_json::Value>(home)?
                .context("Runtime identity configuration changed during command isolation. Retry the command.")?;
            paths.extend(config.key_path.map(PathBuf::from));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspecting runtime identity configuration"),
    }
    Ok(paths)
}

fn standard_runtime_credentials(home: &Path) -> Result<Vec<PathBuf>> {
    use gents_store::local::home::{
        is_secret_key_tmp_file_name, HUB_SECRET_KEY_FILE_NAME, P2P_SECRET_KEY_FILE_NAME,
    };
    let mut paths = vec![
        gents_store::local::home::keys_dir(home),
        home.join(P2P_SECRET_KEY_FILE_NAME),
        home.join(HUB_SECRET_KEY_FILE_NAME),
        gents_store::local::home::init_config_path(home),
        // Maintenance plans/binaries act as the operator and cold backups
        // contain identity keys. Bounded commands cannot inspect or alter them.
        home.join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME),
    ];
    match std::fs::read_dir(home) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry
                    .with_context(|| format!("inspecting credentials in {}", home.display()))?;
                if entry.file_name().to_str().is_some_and(|name| {
                    is_secret_key_tmp_file_name(P2P_SECRET_KEY_FILE_NAME, name)
                        || is_secret_key_tmp_file_name(HUB_SECRET_KEY_FILE_NAME, name)
                }) {
                    paths.push(entry.path());
                }
            }
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspecting credentials in {}", home.display()))
        }
    }
    Ok(paths)
}

struct CaptureState {
    paths: BTreeSet<PathBuf>,
    inspected: BTreeSet<PathBuf>,
    hard_links: BTreeMap<(u64, u64), (u64, BTreeSet<PathBuf>)>,
    #[cfg(target_os = "macos")]
    firmlinks: gents_session::workspace::sandbox::MacosFirmlinks,
}

impl CaptureState {
    fn new(
        #[cfg(target_os = "macos")] firmlinks: gents_session::workspace::sandbox::MacosFirmlinks,
    ) -> Self {
        Self {
            paths: BTreeSet::new(),
            inspected: BTreeSet::new(),
            hard_links: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            firmlinks,
        }
    }

    fn insert_path_with_aliases(&mut self, path: PathBuf) {
        #[cfg(target_os = "macos")]
        self.paths.extend(self.firmlinks.aliases(&path));
        self.paths.insert(path);
    }

    fn insert_resolved_links(&mut self, path: PathBuf) -> Result<PathBuf> {
        let (links, resolved) = resolve_links(&path)?;
        self.insert_path_with_aliases(path);
        for link in links {
            self.insert_path_with_aliases(link);
        }
        self.insert_path_with_aliases(resolved.clone());
        Ok(resolved)
    }

    fn inspect(&mut self, path: &Path) -> Result<()> {
        if !self.inspected.insert(path.to_owned()) {
            return Ok(());
        }
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspecting credential exclusion"),
        };
        if metadata.is_symlink() {
            let target = self.insert_resolved_links(path.to_owned())?;
            self.inspect(&target)?;
        } else if metadata.is_dir() {
            for entry in std::fs::read_dir(path).context("inspecting credential directory")? {
                self.inspect(&entry?.path())?;
            }
        } else if metadata.is_file() {
            let aliases = self
                .hard_links
                .entry((metadata.dev(), metadata.ino()))
                .or_insert_with(|| (metadata.nlink(), BTreeSet::new()));
            ensure!(
                aliases.0 == metadata.nlink(),
                "A credential file changed during hard-link inspection. Retry the command."
            );
            aliases.1.insert(path.to_owned());
        }
        Ok(())
    }
}

impl CredentialProtection {
    fn capture(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            let firmlinks = gents_session::workspace::sandbox::MacosFirmlinks::load()?;
            Self::capture_with_firmlinks(paths, firmlinks)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::capture_with_state(paths, CaptureState::new())
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_with_firmlinks(
        paths: impl IntoIterator<Item = PathBuf>,
        firmlinks: gents_session::workspace::sandbox::MacosFirmlinks,
    ) -> Result<Self> {
        Self::capture_with_state(paths, CaptureState::new(firmlinks))
    }

    fn capture_with_state(
        paths: impl IntoIterator<Item = PathBuf>,
        mut state: CaptureState,
    ) -> Result<Self> {
        for path in paths {
            let path = std::path::absolute(path).context("resolving credential exclusion")?;
            let resolved = state.insert_resolved_links(path.clone())?;
            state
                .inspect(&resolved)
                .with_context(|| format!("inspecting credential exclusion {}", path.display()))?;
        }
        validate_hard_link_coverage(&state.hard_links)?;
        Ok(Self {
            paths: state.paths,
            #[cfg(target_os = "macos")]
            firmlinks: state.firmlinks,
        })
    }

    pub(super) async fn revalidate(&self, call: &gents_loop::tool::ToolCallEnvelope) -> Result<()> {
        #[cfg(target_os = "macos")]
        let current = capture_with_firmlinks(call, self.firmlinks.clone()).await?;
        #[cfg(not(target_os = "macos"))]
        let current = capture(call).await?;
        ensure!(
            current.paths == self.paths,
            "Credential exclusions changed while the command awaited approval. Retry the command."
        );
        Ok(())
    }

    pub(super) fn snapshot(&self) -> Vec<PathBuf> {
        self.paths.iter().cloned().collect()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn protect_launch(&self, args: &mut Vec<String>) -> Result<()> {
        let profile = args
            .get_mut(1)
            .context("command sandbox profile is unavailable")?;
        let mut parameters = Vec::new();
        self.apply(profile, &mut parameters)?;
        let boundary = args
            .iter()
            .position(|arg| arg == "--")
            .context("command sandbox boundary is unavailable")?;
        args.splice(boundary..boundary, parameters);
        Ok(())
    }

    /// Emits one `CREDENTIAL_n` subpath rule per captured path (including
    /// macOS APFS firmlink twin spellings inserted during capture) and one
    /// `CREDENTIAL_PARENT_n` unlink guard per unique ancestor.
    #[cfg(target_os = "macos")]
    pub(super) fn apply(&self, profile: &mut String, parameters: &mut Vec<String>) -> Result<()> {
        for (index, path) in self.paths.iter().enumerate() {
            profile.push_str(&format!("\n(deny file-read* file-write* file-link (subpath (param \"CREDENTIAL_{index}\")))\n"));
            parameters.push(format!(
                "-DCREDENTIAL_{index}={}",
                path.to_str()
                    .context("credential path is not valid UTF-8")?
            ));
        }
        let parents = denial_ancestors(&self.paths);
        for (index, parent) in parents.iter().enumerate() {
            profile.push_str(&format!(
                "\n(deny file-write-unlink (literal (param \"CREDENTIAL_PARENT_{index}\")))\n"
            ));
            parameters.push(format!(
                "-DCREDENTIAL_PARENT_{index}={}",
                parent
                    .to_str()
                    .context("credential ancestor is not valid UTF-8")?
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(super) fn denial_ancestors(paths: &BTreeSet<PathBuf>) -> BTreeSet<&Path> {
    paths
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .collect()
}

/// Native link counts cover directory entries on the file's device. Inspection
/// counts each distinct non-symlink protected path once, including resolved
/// symlink targets; repeated or overlapping roots do not add aliases. A count
/// larger than that inventory proves at least one hard-link name lies outside
/// the protected namespace.
fn validate_hard_link_coverage(
    hard_links: &BTreeMap<(u64, u64), (u64, BTreeSet<PathBuf>)>,
) -> Result<()> {
    for (link_count, protected_aliases) in hard_links.values() {
        ensure!(
            *link_count <= protected_aliases.len() as u64,
            "A credential file has a hard-link alias outside the protected namespaces. Remove the alias outside this session before running a bounded command."
        );
    }
    Ok(())
}

/// Names every symbolic link met on the way from `path` to whatever it reaches,
/// and returns that final path. A link whose target or chain is missing is not
/// an error: a missing target holds nothing a bounded command could read, so the
/// walk stops there and the caller protects the links it saw. A cycle, or a
/// chain longer than the kernel follows, cannot be traversed either, so its
/// links are protected and the walk stops. An unreadable component still fails,
/// because the capture must not guess what it cannot inspect.
///
/// Each hop canonicalizes the deepest existing prefix first, so the host's own
/// namespace links (`/var` on macOS, say) are structure rather than credential
/// links and are never named.
fn resolve_links(path: &Path) -> Result<(BTreeSet<PathBuf>, PathBuf)> {
    let mut links = BTreeSet::new();
    let mut followed = BTreeSet::new();
    let mut pending = path.to_owned();
    let mut hops = 0;
    loop {
        let (existing, missing) = split_existing(&pending)?;
        match next_link(&existing, &missing)? {
            Step::End(resolved) => return Ok((links, resolved)),
            Step::Link { link, target } => {
                links.insert(link.clone());
                if hops == MAX_LINK_HOPS || !followed.insert(link.clone()) {
                    return Ok((links, link));
                }
                hops += 1;
                pending = target;
            }
        }
    }
}

/// The kernel's own limit on symbolic links in one resolution.
const MAX_LINK_HOPS: usize = 40;

enum Step {
    Link { link: PathBuf, target: PathBuf },
    End(PathBuf),
}

/// The deepest prefix of `path` that canonicalizes, and the components below it.
fn split_existing(path: &Path) -> Result<(PathBuf, PathBuf)> {
    let mut existing = path.to_owned();
    let mut missing = Vec::new();
    loop {
        match existing.canonicalize() {
            Ok(base) => return Ok((base, missing.into_iter().rev().collect())),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ELOOP) =>
            {
                missing.push(
                    existing
                        .components()
                        .next_back()
                        .context("credential path has no existing ancestor")?
                        .as_os_str()
                        .to_owned(),
                );
                existing = existing
                    .parent()
                    .context("credential path has no parent")?
                    .to_owned();
            }
            Err(error) => return Err(error).context("resolving credential namespace"),
        }
    }
}

/// The first symbolic link below `existing`, with the path that following it
/// leaves to resolve (its target plus the components after the link), or the
/// path itself once no link remains.
fn next_link(existing: &Path, missing: &Path) -> Result<Step> {
    let mut resolved = existing.to_owned();
    let mut saw_missing = false;
    let mut components = missing.components();
    while let Some(component) = components.next() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if saw_missing {
                    return Ok(Step::End(resolved));
                }
                resolved.pop();
            }
            Component::Normal(name) => {
                if saw_missing {
                    resolved.push(name);
                    continue;
                }
                let candidate = resolved.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.is_symlink() => {
                        let target =
                            std::fs::read_link(&candidate).context("reading credential link")?;
                        let mut target = if target.is_absolute() {
                            target
                        } else {
                            resolved.join(target)
                        };
                        let rest = components.as_path();
                        if !rest.as_os_str().is_empty() {
                            target.push(rest);
                        }
                        return Ok(Step::Link {
                            link: candidate,
                            target,
                        });
                    }
                    Ok(_) => resolved.push(name),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        saw_missing = true;
                        resolved.push(name);
                    }
                    Err(error) => return Err(error).context("resolving credential link"),
                }
            }
        }
    }
    Ok(Step::End(resolved))
}

/// HOME is a child environment setting, not the OS account boundary. Include the
/// account record as well so an inherited or tool-selected HOME cannot expose
/// the account's credentials. getpwuid_r owns only caller-provided storage.
fn account_home() -> Result<PathBuf> {
    let mut size = 16 * 1024;
    loop {
        let mut buffer = vec![0_u8; size];
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: passwd and buffer are writable for their declared sizes; the
        // returned strings remain valid until this caller-owned buffer drops.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        ensure!(
            status == 0 && !result.is_null(),
            "Cannot resolve the OS account home for command isolation."
        );
        // SAFETY: successful getpwuid_r initialized the passwd and its pw_dir.
        let pointer = unsafe { (*result).pw_dir };
        ensure!(!pointer.is_null(), "OS account home is unavailable.");
        // SAFETY: pw_dir is non-null and points into the live passwd buffer.
        let directory = unsafe { CStr::from_ptr(pointer) };
        let directory = PathBuf::from(std::ffi::OsStr::from_bytes(directory.to_bytes()));
        ensure!(
            directory.is_absolute(),
            "OS account home is not an absolute path."
        );
        return Ok(directory);
    }
}

#[cfg(test)]
#[path = "command_credentials_tests.rs"]
mod tests;
