use std::path::PathBuf;

pub fn manifest_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo and nextest set CARGO_MANIFEST_DIR"),
    )
}

/// A scratch directory that outlives the test run, created on first use: the
/// `tmp` directory of the run-time `CARGO_TARGET_DIR`, or of the workspace's
/// `target` when that is unset. An archived test binary is extracted to a
/// temporary directory that nextest removes, and Cargo's `CARGO_TARGET_TMPDIR`
/// is a compile-time path of the build checkout, so neither the executable's
/// location nor that variable names it.
pub fn target_tmp_dir() -> PathBuf {
    let manifest_dir = manifest_dir();
    let workspace = manifest_dir
        .ancestors()
        .find(|directory| directory.join("Cargo.lock").is_file())
        .expect("a workspace root above CARGO_MANIFEST_DIR");
    let directory = workspace
        .join(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
        .join("tmp");
    std::fs::create_dir_all(&directory).expect("create the target scratch directory");
    directory
}
