use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

#[derive(PartialEq, Eq)]
struct Field {
    name: String,
    rust_type: String,
    nullable: bool,
}

#[derive(PartialEq, Eq)]
struct Shape {
    name: String,
    parameters: Vec<String>,
    fields: Vec<Field>,
}

#[derive(Default)]
struct Module {
    structs: BTreeMap<String, Shape>,
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "fn", "for", "if",
    "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static",
    "struct", "trait", "type", "unsafe", "use", "where", "while",
];

impl Module {
    fn rust_type(&mut self, schema: &Value, enums: &mut Vec<String>) -> String {
        if let Some(scalar) = schema.as_str() {
            return match scalar {
                "bool" => "bool".into(),
                "nat" => "u64".into(),
                "int" => "i64".into(),
                "string" => "String".into(),
                "json" => "crate::family::Json".into(),
                other => panic!("unknown family scalar {other}"),
            };
        }
        if let Some(item) = schema.get("option") {
            return format!("Option<{}>", self.rust_type(item, enums));
        }
        if let Some(item) = schema.get("list") {
            return format!("Vec<{}>", self.rust_type(item, enums));
        }
        if let Some(name) = schema.get("enum").and_then(Value::as_str) {
            if !enums.iter().any(|known| known == name) {
                enums.push(name.to_owned());
            }
            return name.to_owned();
        }
        let name = schema["struct"].as_str().expect("family struct name");
        let mut parameters = Vec::new();
        let fields = schema["fields"]
            .as_array()
            .expect("family struct fields")
            .iter()
            .map(|field| match field[1].get("option") {
                Some(item) => Field {
                    name: field[0].as_str().expect("family field name").to_owned(),
                    rust_type: self.rust_type(item, &mut parameters),
                    nullable: true,
                },
                None => Field {
                    name: field[0].as_str().expect("family field name").to_owned(),
                    rust_type: self.rust_type(&field[1], &mut parameters),
                    nullable: false,
                },
            })
            .collect();
        parameters.sort();
        for parameter in &parameters {
            if !enums.contains(parameter) {
                enums.push(parameter.clone());
            }
        }
        let rendered = generic(name, &parameters);
        let shape = Shape {
            name: name.to_owned(),
            parameters,
            fields,
        };
        let previous = self.structs.insert(name.to_owned(), shape);
        assert!(
            previous
                .as_ref()
                .is_none_or(|known| known == &self.structs[name]),
            "family struct {name} has two shapes"
        );
        rendered
    }
}

fn generic(name: &str, parameters: &[String]) -> String {
    if parameters.is_empty() {
        name.to_owned()
    } else {
        format!("{name}<{}>", parameters.join(", "))
    }
}

fn bounds(parameters: &[String], bound: &str) -> String {
    parameters
        .iter()
        .map(|parameter| format!("        {parameter}: {bound},\n"))
        .collect()
}

fn render_shape(out: &mut String, shape: &Shape) {
    let Shape {
        name,
        parameters,
        fields,
    } = shape;
    let rendered = generic(name, parameters);
    let listed = parameters.join(", ");
    let ident = |field: &Field| {
        let raw = if KEYWORDS.contains(&field.name.as_str()) {
            "r#"
        } else {
            ""
        };
        format!("{raw}{}", field.name)
    };
    writeln!(
        out,
        "    #[derive(Debug, Clone)]\n    pub struct {rendered} {{"
    )
    .unwrap();
    for field in fields {
        let rust_type = if field.nullable {
            format!("Option<{}>", field.rust_type)
        } else {
            field.rust_type.clone()
        };
        writeln!(out, "        pub {}: {rust_type},", ident(field)).unwrap();
    }
    let encoded: String = fields
        .iter()
        .map(|field| {
            format!(
                "({:?}, crate::family::encoded(&self.{})), ",
                field.name,
                ident(field)
            )
        })
        .collect();
    let names: String = fields
        .iter()
        .map(|field| format!("{:?}, ", field.name))
        .collect();
    let slots: String = (0..fields.len()).map(|slot| format!("f{slot}, ")).collect();
    let decoded: String = fields
        .iter()
        .enumerate()
        .map(|(slot, field)| {
            let read = if field.nullable {
                "nullable"
            } else {
                "required"
            };
            format!("{}: f{slot}.{read}()?, ", ident(field))
        })
        .collect();
    writeln!(
        out,
        "    }}\n    \
         impl<{listed}> serde::Serialize for {rendered}\n    where\n{serialize}    {{\n        \
         fn serialize<__S>(&self, serializer: __S) -> ::core::result::Result<__S::Ok, __S::Error>\n        where\n            \
         __S: serde::Serializer,\n        {{\n            \
         crate::family::encode_struct(serializer, {name:?}, &[{encoded}])\n        }}\n    }}\n    \
         impl<'de, {listed}> serde::Deserialize<'de> for {rendered}\n    where\n{deserialize}    {{\n        \
         fn deserialize<__D>(deserializer: __D) -> ::core::result::Result<Self, __D::Error>\n        where\n            \
         __D: serde::Deserializer<'de>,\n        {{\n            \
         let [{slots}] = crate::family::decode_struct(deserializer, {name:?}, &[{names}])?;\n            \
         Ok(Self {{ {decoded}}})\n        }}\n    }}",
        serialize = bounds(parameters, "serde::Serialize"),
        deserialize = bounds(parameters, "serde::Deserialize<'de>"),
    )
    .unwrap();
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let path = manifest.join("families.schema.json");
    println!("cargo:rerun-if-changed=families.schema.json");
    let schema: BTreeMap<String, BTreeMap<String, Value>> =
        serde_json::from_str(&fs::read_to_string(&path).expect("family schema"))
            .expect("family schema JSON");

    let mut out = String::new();
    for key in schema["vocabularies"].keys() {
        assert!(
            !schema["functions"].contains_key(key),
            "family key {key} names a function and a vocabulary"
        );
        writeln!(
            out,
            "pub mod {key} {{\n    \
             pub fn replay<T>(all: &[T])\n    where\n        \
             T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,\n    {{\n        \
             crate::family::replay_vocabulary({key:?}, all)\n    }}\n}}"
        )
        .unwrap();
    }
    for (key, family) in &schema["functions"] {
        let mut module = Module::default();
        let mut enums = Vec::new();
        let input = module.rust_type(&family["input"], &mut enums);
        let output = module.rust_type(&family["output"], &mut enums);
        enums.sort();
        writeln!(out, "pub mod {key} {{").unwrap();
        for shape in module.structs.values() {
            render_shape(&mut out, shape);
        }
        writeln!(
            out,
            "    pub type {} = Vec<crate::family::Case<{input}, {output}>>;",
            generic("Cases", &enums)
        )
        .unwrap();
        writeln!(
            out,
            "    pub fn replay<{parameters}>(run: impl Fn(&{input}) -> {output})\n    where\n        \
             {input}: serde::de::DeserializeOwned,\n        {output}: serde::Serialize,\n    {{\n        \
             crate::family::replay({key:?}, run)\n    }}\n    \
             #[must_use = \"conformance cases must be iterated and verified with `.check(...)`\"]\n    \
             pub fn cases<{parameters}>() -> {cases}\n    where\n        \
             {input}: serde::de::DeserializeOwned,\n    {{\n        \
             crate::family::cases({key:?})\n    }}\n}}",
            parameters = enums.join(", "),
            cases = generic("Cases", &enums),
        )
        .unwrap();
    }
    let dest = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("families.rs");
    fs::write(dest, out).expect("write generated families");
}
