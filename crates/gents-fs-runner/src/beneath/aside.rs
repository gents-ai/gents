//! Versions of a file held aside under private names in the file's own
//! directory, so a caller can change the file only where it still holds what
//! the caller checked: a version is swapped into the file's place or taken
//! out of it in one rename, checked once it is out, and put back only into an
//! empty place.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::{open_regular, BeneathError, Located};

/// One version of a file under a private name beside it.
#[derive(Debug)]
pub struct Aside {
    dir: Arc<OwnedFd>,
    name: OsString,
    shown: PathBuf,
}

/// Which file a version is, so a caller can tell its own version from one
/// saved over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    device: u64,
    inode: u64,
}

/// What swapping a version into a file's place did.
#[derive(Debug)]
pub enum Swapped {
    /// The place holds the version given; this is what it held before.
    Out(Aside),
    /// Nothing was in the place, which is left empty; the version is returned.
    Empty(Aside),
    /// The file system cannot swap two names; the version is returned.
    Unsupported(Aside),
}

/// What putting a version into a file's place did.
#[derive(Debug)]
pub enum Placed {
    Placed,
    /// Something was in the place by then, and is left there; the version is
    /// returned.
    Taken(Aside),
}

impl Aside {
    /// Its bytes and permission bits.
    pub fn read(&self) -> Result<(Vec<u8>, u32), BeneathError> {
        let mut file = open_regular(&self.dir, &self.name, OFlags::RDONLY)
            .map_err(|source| BeneathError::io(&self.shown, source))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|source| BeneathError::io(&self.shown, source))?;
        let stat =
            rustix::fs::fstat(&file).map_err(|errno| BeneathError::io(&self.shown, errno))?;
        Ok((bytes, stat.st_mode as u32 & 0o7777))
    }

    pub fn identity(&self) -> Result<Identity, BeneathError> {
        let stat = rustix::fs::statat(&*self.dir, &self.name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|errno| BeneathError::io(&self.shown, errno))?;
        Ok(Identity {
            device: stat.st_dev as u64,
            inode: stat.st_ino as u64,
        })
    }

    pub fn discard(self) -> Result<(), BeneathError> {
        rustix::fs::unlinkat(&*self.dir, &self.name, AtFlags::empty())
            .map_err(|errno| BeneathError::io(&self.shown, errno))
    }
}

impl Located {
    /// A private name that fits wherever the target's name fits.
    fn aside_name() -> OsString {
        OsString::from(format!(".aside-{:016x}", rand::random::<u64>()))
    }

    /// A new version of the target, written beside it and not yet in its
    /// place; only its owner can open it until `write` widens its mode.
    pub fn stage<E>(&self, write: impl FnOnce(&mut File) -> Result<(), E>) -> Result<Aside, E>
    where
        E: From<BeneathError>,
    {
        let (dir, _) = self.leaf(true)?;
        let held = Aside {
            name: Self::aside_name(),
            dir,
            shown: self.path(),
        };
        let fd = rustix::fs::openat(
            &*held.dir,
            &held.name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|errno| BeneathError::io(&held.shown, errno))?;
        let mut file = File::from(fd);
        let written = write(&mut file).and_then(|()| {
            file.flush()
                .map_err(|source| E::from(BeneathError::io(&held.shown, source)))
        });
        if let Err(error) = written {
            let _ = held.discard();
            return Err(error);
        }
        Ok(held)
    }

    /// Puts `version` in the target's place and takes out what was there,
    /// in one step.
    pub fn swap_in(&self, version: Aside) -> Result<Swapped, BeneathError> {
        let (dir, leaf) = self.leaf(true)?;
        match exchange(&dir, &version.name, leaf) {
            Ok(()) => Ok(Swapped::Out(Aside {
                dir,
                name: version.name,
                shown: version.shown,
            })),
            Err(Errno::NOENT) => Ok(Swapped::Empty(version)),
            Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => Ok(Swapped::Unsupported(version)),
            Err(errno) => Err(self.opened(errno.into())),
        }
    }

    /// Takes what is in the target's place out of it, leaving it empty;
    /// nothing when it was empty already.
    pub fn take(&self) -> Result<Option<Aside>, BeneathError> {
        let (dir, leaf) = match self.leaf(false) {
            Ok(found) => found,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error),
        };
        let name = Self::aside_name();
        match rustix::fs::renameat(&*dir, leaf, &*dir, &*name) {
            Ok(()) => Ok(Some(Aside {
                dir,
                name,
                shown: self.path(),
            })),
            Err(Errno::NOENT) => Ok(None),
            Err(errno) => Err(self.opened(errno.into())),
        }
    }

    /// Puts `version` in the target's place only while the place is empty.
    pub fn place(&self, version: Aside) -> Result<Placed, BeneathError> {
        let (dir, leaf) = self.leaf(true)?;
        match place_new(&dir, &version.name, leaf) {
            Ok(()) => Ok(Placed::Placed),
            Err(Errno::EXIST) => Ok(Placed::Taken(version)),
            Err(errno) => Err(self.opened(errno.into())),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn exchange(dir: &OwnedFd, from: &OsStr, to: &OsStr) -> Result<(), Errno> {
    rustix::fs::renameat_with(dir, from, dir, to, rustix::fs::RenameFlags::EXCHANGE)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn exchange(_: &OwnedFd, _: &OsStr, _: &OsStr) -> Result<(), Errno> {
    Err(Errno::NOSYS)
}

/// A rename that refuses an existing destination; where the file system
/// refuses that rename, a hard link, which refuses one too, then an unlink.
fn place_new(dir: &OwnedFd, from: &OsStr, to: &OsStr) -> Result<(), Errno> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    match rustix::fs::renameat_with(dir, from, dir, to, rustix::fs::RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {}
        done => return done,
    }
    rustix::fs::linkat(dir, from, dir, to, AtFlags::empty())?;
    rustix::fs::unlinkat(dir, from, AtFlags::empty())
}
