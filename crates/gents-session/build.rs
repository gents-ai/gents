use std::io::Write;

fn main() -> std::io::Result<()> {
    writeln!(std::io::stdout(), "cargo:rerun-if-changed=build.rs")?;
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        writeln!(
            std::io::stdout(),
            "cargo:rerun-if-changed=src/exec/ownership/darwin_process.c"
        )?;
        cc::Build::new()
            .file("src/exec/ownership/darwin_process.c")
            .compile("gents_darwin_process");
    }
    Ok(())
}
