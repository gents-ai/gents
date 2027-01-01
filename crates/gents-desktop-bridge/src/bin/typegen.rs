fn main() -> Result<(), Box<dyn std::error::Error>> {
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let directory = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate_dir.join("../../packages/gents-desktop-client/src/generated"));
    gents_desktop_bridge::typegen::write_bindings(crate_dir, &directory)
        .map_err(std::io::Error::other)?;
    Ok(())
}
