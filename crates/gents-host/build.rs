use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::{Compression, GzBuilder};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dist_dir = manifest_dir.join("../../third_party/defradb-explorer/dist");
    let compressed_root = out_dir.join("explorer_dist");

    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let mut files = Vec::new();
    collect_files(&dist_dir, &dist_dir, &mut files);
    files.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut generated = String::from("static EXPLORER_FILES: &[(&str, &[u8])] = &[\n");
    for (rel_path, source_path) in &files {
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

        let dest_rel = format!("{rel_path}.gz");
        let dest_path = compressed_root.join(&dest_rel);
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|error| panic!("mkdir {}: {error}", parent.display()));
        }
        fs::write(&dest_path, compressed)
            .unwrap_or_else(|error| panic!("write {}: {error}", dest_path.display()));

        let dest_suffix = format!("/explorer_dist/{dest_rel}");
        generated.push_str(&format!(
            "    ({rel_path:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), {dest_suffix:?}))),\n"
        ));
    }
    generated.push_str("];\n");

    let generated_path = out_dir.join("explorer_dist.rs");
    fs::write(&generated_path, generated)
        .unwrap_or_else(|error| panic!("write {}: {error}", generated_path.display()));
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()))
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect_files(root, &path, out);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("file under dist root")
                .to_str()
                .expect("utf-8 asset path")
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
}
