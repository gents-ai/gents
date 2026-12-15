use gents_documents::source_workspace::LensUse;
use gents_lean_vocab::{families, family};
use serde_json::{json, Value};

use super::cases::run_case;
use super::*;
use crate::source::build::{CaseResult, SourceCase};
use crate::source::decision::CaseOutcome;

fn wat_type(value: ValType) -> &'static str {
    match value {
        ValType::I32 => "i32",
        ValType::I64 => "i64",
        ValType::F32 => "f32",
        ValType::F64 => "f64",
        ValType::V128 => "v128",
        ValType::Funcref => "funcref",
        ValType::Externref => "externref",
    }
}

fn zero(value: ValType) -> &'static str {
    match value {
        ValType::I32 => "(i32.const 0)",
        ValType::I64 => "(i64.const 0)",
        ValType::F32 => "(f32.const 0)",
        ValType::F64 => "(f64.const 0)",
        ValType::V128 => "(v128.const i64x2 0 0)",
        ValType::Funcref => "(ref.null func)",
        ValType::Externref => "(ref.null extern)",
    }
}

fn signature(params: &[ValType], results: &[ValType]) -> String {
    let list = |values: &[ValType]| {
        values
            .iter()
            .map(|value| wat_type(*value))
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!("(param {}) (result {})", list(params), list(results))
}

/// The module a case describes, written as WebAssembly text and assembled:
/// what an author would hand the build. It defines the memories and tables
/// the case counts at the initial size it names, and every memory or table
/// export names the first of its kind.
fn assemble(module: &Module) -> Vec<u8> {
    let mut text = String::from("(module\n");
    for import in &module.imports {
        let item = match import.kind {
            ExternKind::Function => {
                format!("(func {})", signature(&import.params, &import.results))
            }
            ExternKind::Memory => "(memory 1)".to_owned(),
            ExternKind::Global => "(global i32)".to_owned(),
            ExternKind::Table => "(table 1 funcref)".to_owned(),
        };
        text.push_str(&format!(
            "  (import {:?} {:?} {item})\n",
            import.module, import.name
        ));
    }
    for _ in 0..module.memories {
        text.push_str(&format!("  (memory {})\n", module.initial_pages));
    }
    for _ in 0..module.tables {
        text.push_str(&format!("  (table {} funcref)\n", module.initial_elements));
    }
    if module.start {
        text.push_str("  (func $start)\n  (start $start)\n");
    }
    for export in &module.exports {
        let name = format!("{:?}", export.name);
        text.push_str(&match export.kind {
            ExternKind::Function => format!(
                "  (func (export {name}) {} {})\n",
                signature(&export.params, &export.results),
                export
                    .results
                    .iter()
                    .map(|value| zero(*value))
                    .collect::<String>()
            ),
            ExternKind::Memory => format!("  (export {name} (memory 0))\n"),
            ExternKind::Global => format!("  (global (export {name}) i32 (i32.const 0))\n"),
            ExternKind::Table => format!("  (export {name} (table 0))\n"),
        });
    }
    text.push(')');
    wat::parse_str(&text).expect("the case's module assembles")
}

/// Each module shape the model names, assembled and read back by the
/// production inspector before the production decision.
#[test]
fn abi_admission_replays_the_model_over_assembled_modules() {
    families::lens_abi_admission::replay::<Abi, ExternKind, ValType>(|input| {
        let described: Module = family::recode(&input.module);
        let inspected = inspect(&assemble(&described)).expect("an assembled module is read");
        assert_eq!(inspected, described, "case {}", input.name);
        abi_admitted(&inspected, family::recode(&input.needs))
    });
}

#[test]
fn case_outcome_replays_the_model() {
    families::pack_lens_build_case_outcome::replay::<CaseOutcome, LensUse>(|input| {
        case_outcome(
            input.r#use,
            input.matches_expected,
            input.same_count,
            input.same_doc_ids,
        )
    });
}

/// A move preset's real module, run over one document through the dry run,
/// beside a member it never names: a run that errors is the lens refusing.
#[nuclei::test]
async fn move_presets_replay_the_model_through_the_dry_run() {
    let arguments = json!({"src": "src", "dst": "dst"});
    for case in families::lens_move_runs::cases::<Preset>() {
        let bytes =
            preset_module(case.input.r#move, Some(&arguments)).expect("a move preset assembles");
        let mut document = serde_json::Map::new();
        document.insert("other".to_owned(), json!("kept"));
        for (name, value) in [
            ("src", case.input.doc.source),
            ("dst", case.input.doc.destination),
        ] {
            if let Some(value) = value {
                document.insert(name.to_owned(), json!(value));
            }
        }
        let ran = run_lens(
            &lens_modules(&bytes, Some(&arguments)),
            vec![Value::Object(document)],
            case.input.inverse,
        )
        .await;
        let members = ran.ok().map(|output| {
            let [Value::Object(output)] = output.as_slice() else {
                panic!("a move yields one document: {output:?}");
            };
            assert_eq!(output.get("other"), Some(&json!("kept")), "{output:?}");
            assert!(
                output
                    .keys()
                    .all(|key| ["other", "src", "dst"].contains(&key.as_str())),
                "{output:?}"
            );
            let member = |name: &str| {
                output
                    .get(name)
                    .map(|value| value.as_u64().expect("a member keeps its value"))
            };
            families::lens_move_runs::Members {
                source: member("src"),
                destination: member("dst"),
            }
        });
        case.check(members);
    }
}

fn appending(member: &str) -> Vec<lens::LensModule> {
    let text = crate::test_support::appending_lens_wat(member);
    lens_modules(&wat::parse_str(text).expect("the lens assembles"), None)
}

/// A lens that yields every document it reads eight times.
fn repeating() -> Vec<lens::LensModule> {
    let text = r#"(module
  (import "lens" "next" (func $next (result i32)))
  (memory (export "memory") 1)
  (global $heap (mut i32) (i32.const 16))
  (global $held (mut i32) (i32.const 0))
  (global $left (mut i32) (i32.const 0))
  (func (export "alloc") (param $size i32) (result i32)
    (local $at i32)
    (local.set $at (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $at))
  (func (export "transform") (result i32)
    (if (i32.eqz (global.get $left))
      (then
        (global.set $heap (i32.const 16))
        (global.set $held (call $next))
        (global.set $left (i32.const 8))))
    (global.set $left (i32.sub (global.get $left) (i32.const 1)))
    (global.get $held)))"#;
    lens_modules(&wat::parse_str(text).expect("the lens assembles"), None)
}

async fn case(modules: &[lens::LensModule], lens_use: LensUse, text: Value) -> CaseResult {
    run_case(
        modules,
        lens_use,
        &SourceCase {
            name: "case".to_owned(),
            text: text.to_string(),
        },
    )
    .await
}

#[nuclei::test]
async fn a_run_stops_reading_a_lens_past_its_caps() {
    let documents = |count: usize, pad: usize| {
        (0..count)
            .map(|_| json!({"pad": "x".repeat(pad)}))
            .collect::<Vec<_>>()
    };
    let refused = |result: Result<Vec<Value>, LensRunError>| result.expect_err("a cap refuses");
    assert!(matches!(
        refused(run_lens(&repeating(), documents(257, 1), false).await),
        LensRunError::TooManyInputs { count: 257 }
    ));
    assert!(matches!(
        refused(run_lens(&repeating(), documents(200, 1), false).await),
        LensRunError::TooManyOutputs
    ));
    assert!(matches!(
        refused(run_lens(&repeating(), documents(64, 16 << 10), false).await),
        LensRunError::OutputTooLarge
    ));
    assert_eq!(
        run_lens(&repeating(), documents(2, 1), false)
            .await
            .unwrap()
            .len(),
        16
    );
    let errored = case(
        &repeating(),
        LensUse::View,
        json!({"input": documents(200, 1), "expect": []}),
    )
    .await;
    assert_eq!(errored.outcome, CaseOutcome::Errored, "{errored:?}");
}

/// A migration runs each document alone and keeps the `_docID` it is given;
/// a view runs the case's documents as one stream.
#[nuclei::test]
async fn a_migration_case_runs_each_document_alone_and_keeps_its_doc_id() {
    let counter = appending(r##""n":#"##);
    let numbered = json!({
        "input": [{"t": "a"}, {"t": "b"}],
        "expect": [{"t": "a", "n": 1}, {"t": "b", "n": 2}],
    });
    assert_eq!(
        case(&counter, LensUse::View, numbered.clone())
            .await
            .outcome,
        CaseOutcome::Passed
    );
    let batched = case(&counter, LensUse::Migration, numbered).await;
    assert_eq!(batched.outcome, CaseOutcome::Failed, "{batched:?}");
    let alone = json!({
        "input": [{"t": "a"}, {"_docID": "given", "t": "b"}],
        "expect": [{"t": "a", "n": 1}, {"_docID": "given", "t": "b", "n": 1}],
        "roundtrip": false,
    });
    let passed = case(&counter, LensUse::Migration, alone).await;
    assert_eq!(passed.outcome, CaseOutcome::Passed, "{passed:?}");
    let short = case(
        &counter,
        LensUse::Migration,
        json!({"input": [{"t": "a"}, {"t": "b"}], "expect": [{"t": "a", "n": 1}]}),
    )
    .await;
    assert_eq!(short.outcome, CaseOutcome::Failed, "{short:?}");

    let rekeyed = json!({"input": [{"t": "a"}], "expect": [{"t": "a", "_docID": "changed"}]});
    let mutating = appending(r#""_docID":"changed""#);
    assert_eq!(
        case(&mutating, LensUse::View, rekeyed.clone())
            .await
            .outcome,
        CaseOutcome::Passed
    );
    let mutated = case(&mutating, LensUse::Migration, rekeyed).await;
    assert_eq!(mutated.outcome, CaseOutcome::Failed, "{mutated:?}");
    assert!(
        mutated
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("_docID"),
        "{mutated:?}"
    );

    let arguments = json!({"target": "_docID"});
    let dropping = lens_modules(
        &preset_module(Preset::Remove, Some(&arguments)).unwrap(),
        Some(&arguments),
    );
    let dropped = case(
        &dropping,
        LensUse::Migration,
        json!({"input": [{"t": "a"}], "expect": [{"t": "a"}]}),
    )
    .await;
    assert_eq!(dropped.outcome, CaseOutcome::Failed, "{dropped:?}");
}
