use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use gents_protocol::prebaked_schema::SCHEMA_FILE_SUFFIX;
use serde_json::Value;

fn write_schemas(dir: &Path, schemas: &BTreeMap<String, Value>) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_file() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name.ends_with(SCHEMA_FILE_SUFFIX) && !schemas.contains_key(name) {
                fs::remove_file(&path)
                    .with_context(|| format!("removing stale schema {}", path.display()))?;
            }
        }
    }
    for (name, schema) in schemas {
        let mut rendered =
            serde_json::to_string_pretty(schema).with_context(|| format!("formatting {name}"))?;
        rendered.push('\n');
        let path = dir.join(name);
        fs::write(&path, rendered).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let crates_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("gents-cli lives under crates/")?;

    let groups: [(&str, BTreeMap<String, Value>); 4] = [
        (
            "gents-loop",
            gents_loop::compaction::summary::live_prebaked_schemas(),
        ),
        ("gents-documents", gents_documents::live_prebaked_schemas()),
        ("gents-pack", gents_pack::pack::live_prebaked_schemas()),
        (
            "gents-host",
            gents_host::http::mcp_server::live_prebaked_schemas(),
        ),
    ];

    for (crate_name, schemas) in &groups {
        let dir = crates_root.join(crate_name).join("schemas");
        write_schemas(&dir, schemas)?;
    }

    Ok(())
}
