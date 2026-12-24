use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

struct FieldDef {
    name: String,
    constant: String,
    kind: &'static str,
}

struct TypeDef {
    name: String,
    fields: Vec<FieldDef>,
}

struct CollectionDef {
    constant: String,
    name: String,
    source: String,
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let agent_dir = "schemas/agent";
    let mut types = BTreeMap::new();
    let mut collections = Vec::new();
    let schema_dirs = [
        agent_dir,
        "../gents-protocol/schemas/inference",
        "../gents-protocol/schemas/services",
    ];
    for schema_dir in schema_dirs {
        track_schema(schema_dir);
    }
    let mut paths: Vec<(String, PathBuf)> = schema_dirs
        .iter()
        .flat_map(|schema_dir| {
            let dir = manifest.join(schema_dir);
            fs::read_dir(&dir)
                .expect("schema directory")
                .map(|entry| entry.expect("schema entry").path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "graphql"))
                .map(move |path| {
                    let file_name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .expect("schema file name is UTF-8");
                    (format!("{schema_dir}/{file_name}"), path)
                })
        })
        .collect();
    paths.sort_by(|left, right| left.0.cmp(&right.0));
    for (relative_path, path) in paths {
        track_schema(&relative_path);
        let source = fs::read_to_string(&path).expect("read schema");
        let parsed = parse_types(&path, &source);
        if relative_path.starts_with(&format!("{agent_dir}/")) {
            collections.push(collection(&path, source, &parsed));
        }
        for parsed in parsed {
            let name = parsed.name.clone();
            assert!(
                types.insert(name.clone(), parsed).is_none(),
                "duplicate schema type {name}"
            );
        }
    }

    let mut out = String::new();
    for def in types.values() {
        render_type(&mut out, def);
    }
    writeln!(
        out,
        "pub const ALL_COLLECTION_FIELDS: &[(&str, &[&str])] = &["
    )
    .unwrap();
    for def in types.values() {
        let module = module_name(&def.name);
        writeln!(out, "    ({module:?}, {module}::FIELD_NAMES),").unwrap();
    }
    writeln!(out, "];").unwrap();
    fs::write(out_dir.join("fields.rs"), out).expect("write generated fields");
    fs::write(
        out_dir.join("collections.rs"),
        render_collections(&collections),
    )
    .expect("write generated collections");
}

fn collection(path: &Path, source: String, types: &[TypeDef]) -> CollectionDef {
    let [def] = types else {
        panic!("{} must declare exactly one type", path.display());
    };
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("schema file stem");
    CollectionDef {
        constant: stem.to_ascii_uppercase(),
        name: def.name.clone(),
        source,
    }
}

fn raw_string_literal(value: &str) -> String {
    if value.contains('\r') {
        return format!("{value:?}");
    }
    let mut hashes = String::from("#");
    while value.contains(&format!("\"{hashes}")) {
        hashes.push('#');
    }
    format!("r{hashes}\"{value}\"{hashes}")
}

fn render_collections(collections: &[CollectionDef]) -> String {
    let mut out = String::new();
    for def in collections {
        let literal = raw_string_literal(&def.source);
        writeln!(
            out,
            "pub const {}_NAME: &str = {:?};\npub const {}: &str = {literal};",
            def.constant, def.name, def.constant
        )
        .unwrap();
    }
    out
}

fn track_schema(relative_path: &str) {
    use std::io::Write;
    writeln!(std::io::stdout(), "cargo:rerun-if-changed={relative_path}")
        .expect("write Cargo schema dependency");
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    for (index, ch) in line.char_indices() {
        match ch {
            '"' => in_string = !in_string,
            '#' if !in_string => return &line[..index],
            _ => {}
        }
    }
    line
}

/// The schema bundle uses one field per line and no nested selections, so the
/// brace that opens a body is the first one outside a directive argument. Field
/// directives may hold their own brace sets, so the body closes at its matching
/// brace rather than the first one.
fn parse_types(path: &Path, source: &str) -> Vec<TypeDef> {
    let text: String = source
        .lines()
        .map(strip_comment)
        .collect::<Vec<_>>()
        .join("\n");
    let mut types = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = find_type_keyword(rest) {
        rest = &rest[start + "type".len()..];
        let name: String = rest
            .trim_start()
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        assert!(!name.is_empty(), "unnamed type in {}", path.display());
        let open = body_open(rest).unwrap_or_else(|| panic!("{name} has no body"));
        let close = body_close(rest, open).unwrap_or_else(|| panic!("{name} body is not closed"));
        let fields = rest[open + 1..close]
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| parse_field(&name, line))
            .collect();
        types.push(TypeDef { name, fields });
        rest = &rest[close + 1..];
    }
    assert!(!types.is_empty(), "no type in {}", path.display());
    types
}

fn find_type_keyword(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("type ") || trimmed.starts_with("type\t") {
            return Some(offset + (line.len() - trimmed.len()));
        }
        offset += line.len();
    }
    None
}

fn body_open(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    for (index, ch) in text.char_indices() {
        match ch {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => depth = depth.saturating_sub(1),
            '{' if !in_string && depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

fn body_close(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    for (offset, ch) in text[open..].char_indices() {
        match ch {
            '"' => in_string = !in_string,
            '{' if !in_string => depth += 1,
            '}' if !in_string => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_field(type_name: &str, line: &str) -> FieldDef {
    let (name, rest) = line
        .split_once(':')
        .unwrap_or_else(|| panic!("{type_name}: unparsed schema line {line:?}"));
    let name = name.trim().to_owned();
    assert!(
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'),
        "{type_name}: invalid field name in {line:?}"
    );
    let declared = rest
        .trim()
        .split(|ch: char| ch.is_whitespace() || ch == '@')
        .next()
        .unwrap_or_default();
    let declared = declared.trim_end_matches('!');
    if declared
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_uppercase())
        && declared.chars().all(|ch| ch.is_ascii_alphanumeric())
        && !SCALARS.contains(&declared)
    {
        // A single-object relation: documents carry the related ID in `_<field>ID`.
        return FieldDef {
            constant: format!("{}_ID", name.to_ascii_uppercase()),
            name: format!("_{name}ID"),
            kind: "DocId",
        };
    }
    let kind = match declared {
        "String" => "Str",
        "ID" => "DocId",
        "Int" => "Int",
        "Float" => "Float",
        "Boolean" => "Bool",
        "DateTime" => "DateTime",
        "JSON" => "Json",
        "Blob" => "Blob",
        "[String]" | "[String!]" => "StrList",
        "[Int]" | "[Int!]" => "IntList",
        "[Float32]" | "[Float32!]" => "Float32List",
        other => panic!("{type_name}.{name}: unsupported schema type {other:?}"),
    };
    FieldDef {
        constant: name.to_ascii_uppercase(),
        name,
        kind,
    }
}

const SCALARS: [&str; 8] = [
    "String", "ID", "Int", "Float", "Boolean", "DateTime", "JSON", "Blob",
];

fn module_name(type_name: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = type_name.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev_lower = index > 0 && !chars[index - 1].is_ascii_uppercase();
            let next_lower = chars
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_lowercase());
            if index > 0 && (prev_lower || next_lower) {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(*ch);
        }
    }
    out
}

fn render_type(out: &mut String, def: &TypeDef) {
    const RESERVED: [&str; 3] = ["DOC_ID", "FIELD_NAMES", "SELECT_ALL"];
    let module = module_name(&def.name);
    writeln!(out, "pub mod {module} {{").unwrap();
    writeln!(out, "    use crate::{{kind, Collection, Field}};").unwrap();
    writeln!(out, "    #[derive(Debug, Clone, Copy, PartialEq, Eq)]").unwrap();
    writeln!(out, "    pub enum Doc {{}}").unwrap();
    writeln!(out, "    impl Collection for Doc {{").unwrap();
    writeln!(out, "        const NAME: &'static str = {:?};", def.name).unwrap();
    writeln!(out, "    }}").unwrap();
    writeln!(
        out,
        "    pub const DOC_ID: Field<Doc, kind::DocId> = Field::new(\"_docID\");"
    )
    .unwrap();
    let mut names = Vec::new();
    for field in &def.fields {
        let constant = &field.constant;
        assert!(
            !RESERVED.contains(&constant.as_str()),
            "{}.{} collides with a generated constant",
            def.name,
            field.name
        );
        writeln!(
            out,
            "    pub const {constant}: Field<Doc, kind::{}> = Field::new({:?});",
            field.kind, field.name
        )
        .unwrap();
        names.push(format!("{:?}", field.name));
    }
    writeln!(
        out,
        "    pub const FIELD_NAMES: &[&str] = &[{}];",
        names.join(", ")
    )
    .unwrap();
    writeln!(out, "    impl crate::SelectFields for Doc {{").unwrap();
    writeln!(
        out,
        "        fn select_fields<S>(selection: S) -> S where S: crate::FieldSelection<Self> {{"
    )
    .unwrap();
    write!(out, "            selection").unwrap();
    for field in &def.fields {
        write!(out, ".field({})", field.constant).unwrap();
    }
    writeln!(out, "\n        }}\n    }}").unwrap();
    if def
        .fields
        .iter()
        .any(|field| field.name == "_filed_underID")
    {
        writeln!(out, "    impl crate::FiledUnderSession for Doc {{}}").unwrap();
    }
    let is_str = |name: &str| {
        def.fields
            .iter()
            .any(|field| field.name == name && field.kind == "Str")
    };
    if is_str("node_did") && is_str("session_id") && is_str("requester_did") {
        writeln!(out, "    impl crate::SessionScoped for Doc {{").unwrap();
        writeln!(
            out,
            "        const NODE_DID: Field<Doc, kind::Str> = NODE_DID;"
        )
        .unwrap();
        writeln!(
            out,
            "        const SESSION_ID: Field<Doc, kind::Str> = SESSION_ID;"
        )
        .unwrap();
        writeln!(
            out,
            "        const REQUESTER_DID: Field<Doc, kind::Str> = REQUESTER_DID;"
        )
        .unwrap();
        let filed_under = def
            .fields
            .iter()
            .any(|field| field.name == "_filed_underID")
            .then_some("filed_under");
        writeln!(
            out,
            "        const FILED_UNDER: Option<&'static str> = {filed_under:?};"
        )
        .unwrap();
        writeln!(out, "    }}").unwrap();
    }
    writeln!(out, "}}").unwrap();
}
