#!/usr/bin/env python3

import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile


LINKER_SETTINGS = (
    "CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER",
    "CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER",
)


def require_owned(path, kind, forbidden_mode):
    metadata = path.lstat()
    if (not kind(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or metadata.st_mode & forbidden_mode):
        raise OSError(f"unsafe macOS linker cache entry at {path}")


def cache_root(root):
    override = os.environ.get("GENTS_LINKER_CACHE_DIR")
    if override:
        cache = Path(override).expanduser()
        cache.parent.mkdir(parents=True, exist_ok=True)
        return cache.resolve()
    if os.environ.get("GITHUB_ACTIONS") == "true":
        cache_parent = Path.home() / ".cache"
        cache_parent.mkdir(parents=True, exist_ok=True)
        return (cache_parent / "gents-linker-cache").resolve()
    git = subprocess.run(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=root, capture_output=True, text=True,
    )
    if git.returncode != 0:
        return None
    common = Path(git.stdout.rstrip("\n")).resolve()
    require_owned(common, stat.S_ISDIR, 0o022)
    return common / "gents-linker-cache"


def linker_path(root):
    cache = cache_root(root)
    if cache is None:
        return None
    source = root / "scripts/macos-clang-lld.sh"
    wrapper = source.read_bytes()
    digest = hashlib.sha256(wrapper).hexdigest()
    directory = cache / digest
    for path in (cache, directory):
        path.mkdir(mode=0o700, exist_ok=True)
        require_owned(path, stat.S_ISDIR, 0o077)
    linker = directory / source.name
    if not linker.exists():
        with tempfile.NamedTemporaryFile(dir=directory, delete=False) as staged:
            file = Path(staged.name)
            try:
                staged.write(wrapper)
                staged.flush()
                os.fchmod(staged.fileno(), 0o500)
                # Existing commands may be using this path. Publish it once.
                try:
                    os.link(file, linker)
                except FileExistsError:
                    pass
            finally:
                file.unlink()
    require_owned(linker, stat.S_ISREG, 0o277)
    if not os.access(linker, os.X_OK) or linker.read_bytes() != wrapper:
        raise OSError(f"macOS linker cache does not match {source}")
    return linker


def configure(root):
    if sys.platform != "darwin" or all(key in os.environ for key in LINKER_SETTINGS):
        return
    try:
        linker = linker_path(root)
    except OSError as error:
        print(f"gents: using the checkout's macOS linker ({error})", file=sys.stderr)
        return
    if linker is not None:
        for key in LINKER_SETTINGS:
            os.environ.setdefault(key, str(linker))


if __name__ == "__main__":
    configure(Path.cwd())
    os.execvp(sys.argv[1], sys.argv[1:])
