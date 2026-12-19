use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use flate2::{Compression, GzBuilder};

const SCHEMA_FILE_SUFFIX: &str = ".schema.json";

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let schemas_dir = manifest_dir.join("schemas");
    let compressed_root = out_dir.join("prebaked_schemas");

    println!("cargo:rerun-if-changed={}", schemas_dir.display());
    assert!(
        schemas_dir.is_dir(),
        "missing pre-baked schemas directory {}",
        schemas_dir.display()
    );
    fs::create_dir_all(&compressed_root)
        .unwrap_or_else(|error| panic!("mkdir {}: {error}", compressed_root.display()));

    let mut files = Vec::new();
    for entry in fs::read_dir(&schemas_dir)
        .unwrap_or_else(|error| panic!("read_dir {}: {error}", schemas_dir.display()))
    {
        let path = entry.expect("dir entry").path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .expect("schema file name")
            .to_str()
            .expect("utf-8 schema file name")
            .to_owned();
        if name.ends_with(SCHEMA_FILE_SUFFIX) {
            files.push((name, path));
        }
    }
    assert!(
        !files.is_empty(),
        "no *{SCHEMA_FILE_SUFFIX} files found under {}",
        schemas_dir.display()
    );
    files.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut generated = String::from("static PREBAKED_SCHEMAS: &[(&str, &[u8])] = &[\n");
    for (name, source_path) in &files {
        println!("cargo:rerun-if-changed={}", source_path.display());
        let raw = fs::read(source_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", source_path.display()));
        // Deterministic gzip header (mtime 0, unknown OS) keeps builds reproducible across platforms.
        let mut encoder = GzBuilder::new()
            .mtime(0)
            .operating_system(255)
            .write(Vec::new(), Compression::best());
        encoder
            .write_all(&raw)
            .unwrap_or_else(|error| panic!("compress {}: {error}", source_path.display()));
        let compressed = encoder
            .finish()
            .unwrap_or_else(|error| panic!("finish {}: {error}", source_path.display()));

        let dest_name = format!("{name}.gz");
        let dest_path = compressed_root.join(&dest_name);
        fs::write(&dest_path, compressed)
            .unwrap_or_else(|error| panic!("write {}: {error}", dest_path.display()));

        let dest_suffix = format!("/prebaked_schemas/{dest_name}");
        generated.push_str(&format!(
            "    ({name:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), {dest_suffix:?}))),\n"
        ));
    }
    generated.push_str("];\n");

    let generated_path = out_dir.join("prebaked_schemas.rs");
    fs::write(&generated_path, generated)
        .unwrap_or_else(|error| panic!("write {}: {error}", generated_path.display()));
}
