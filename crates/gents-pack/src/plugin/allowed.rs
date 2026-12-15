use rapidhash::{HashSetExt, RapidHashSet};

use super::bound::BindFileError;
use super::BoundDir;
use crate::pack::BindAccess;

pub use gents_documents::plugin_allowed::{
    add, canonical_target, ensure_mount_safe, file, grant_at_least, is_protected, list,
    own_folder_grant, prepare_answered_grant, prepare_grant, protect, protected, put_entry,
    reject_gents_home, remove, resolve, user_home, write_permission_file, AllowedDir,
    CommandProtection, PathChanged, Resolved, Scope,
};

/// The digests of the core pack archives this build carries: Lean
/// `ownFolderGrant`'s `release`. A registry build of the same coordinate has
/// another digest and is not release.
#[derive(Clone, Debug, Default)]
pub struct ReleaseDigests(RapidHashSet<String>);

impl ReleaseDigests {
    pub fn embedded() -> Self {
        static EMBEDDED: std::sync::LazyLock<ReleaseDigests> = std::sync::LazyLock::new(|| {
            ReleaseDigests::of_archives(
                gents_core_packs::archives()
                    .iter()
                    .map(|(_, archive)| *archive),
            )
        });
        EMBEDDED.clone()
    }

    pub fn of_archives<'a, I>(archives: I) -> Self
    where
        I: IntoIterator<Item = &'a [u8]>,
    {
        use crate::pack::archive::{peek_header, Bounds};
        Self::from_digests(archives.into_iter().filter_map(|archive| {
            peek_header(archive, Bounds::default())
                .inspect_err(|error| {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "a core pack archive has no readable header; its plugins are not release"
                    );
                })
                .ok()
                .map(|header| header.digest)
        }))
    }

    pub fn from_digests<I, S>(digests: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut set = RapidHashSet::new();
        set.extend(digests.into_iter().map(Into::into));
        Self(set)
    }

    pub fn contains(&self, digest: &str) -> bool {
        self.0.contains(digest)
    }

    pub fn is_release(&self, record: &super::store::InstalledPlugin) -> bool {
        record
            .owner_pack_digest
            .as_deref()
            .is_some_and(|digest| self.0.contains(digest))
    }
}

pub fn bind(
    resolved: &Resolved,
    access: BindAccess,
    folder_allowed: bool,
) -> Result<BoundDir, String> {
    let failed = |error: anyhow::Error| format!("{error:#}");
    if resolved.is_dir {
        return BoundDir::folder(&resolved.target, access).map_err(failed);
    }
    if !resolved.target.is_file() {
        return Err(format!(
            "{} is not a file or folder",
            resolved.target.display()
        ));
    }
    match BoundDir::for_file(&resolved.target, access) {
        Err(BindFileError::NotLinkable(_)) if folder_allowed && access == BindAccess::Read => {
            BoundDir::beside(&resolved.target, access).map_err(failed)
        }
        Err(error @ BindFileError::NotLinkable(_)) => Err(format!(
            "{error:#}; allow its folder with `gents config pack plugin dirs add {}`",
            resolved.folder().display()
        )),
        Err(BindFileError::Other(error)) => Err(failed(error)),
        Ok(bound) => Ok(bound),
    }
}

#[cfg(test)]
#[path = "allowed_tests.rs"]
mod tests;
