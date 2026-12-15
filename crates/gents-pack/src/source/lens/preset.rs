//! The lens presets Gents ships, written by Gents and licensed with it. Each
//! is one WebAssembly text module generated from the workspace's arguments,
//! which it carries as data: a walker over a document's top-level members
//! that copies, renames or drops a member, adds one at the end, or passes or
//! drops the whole document. The module is assembled in process.

use gents_documents::source_workspace::LensUse;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Copy,
    SetDefault,
    Rename,
    Remove,
    Filter,
}

impl Preset {
    pub fn named(name: &str) -> Option<Self> {
        serde_json::from_value(Value::String(name.to_owned())).ok()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::SetDefault => "set_default",
            Self::Rename => "rename",
            Self::Remove => "remove",
            Self::Filter => "filter",
        }
    }

    /// The arguments the preset takes, as the error for any other names.
    fn expects(self) -> &'static str {
        match self {
            Self::Copy | Self::Rename => r#"{"src": FIELD, "dst": FIELD}"#,
            Self::Remove => r#"{"target": FIELD}"#,
            Self::SetDefault => r#"{"dst": FIELD, "value": JSON}"#,
            Self::Filter => r#"{"src": FIELD, "value": JSON}"#,
        }
    }
}

/// Whether the preset serves `lens_use` (Lean `Pack.LensBuild.presetAdmitsUse`):
/// a migration maps each document to exactly one, and `filter` drops some.
pub fn preset_admits_use(preset: Preset, lens_use: LensUse) -> bool {
    !matches!((preset, lens_use), (Preset::Filter, LensUse::Migration))
}

#[derive(Debug, thiserror::Error)]
pub enum PresetError {
    #[error("there is no lens preset {name:?}; the presets are copy, set_default, rename, remove and filter")]
    Unknown { name: String },
    #[error("a {preset} lens takes spec.arguments {expects}", preset = preset.as_str(), expects = preset.expects())]
    Arguments { preset: Preset },
    #[error(transparent)]
    Assemble(#[from] wat::Error),
}

/// What one call of the walker does to a document. `Rename` and `Copy`
/// are Lean `Pack.LensBuild.moveRun`: each traps on a document that already
/// has member `b`, and passes one without member `a` unchanged.
#[derive(Clone, Copy)]
enum Op {
    /// Writes member `a` under the key `b`.
    Rename = 1,
    /// Keeps every member and appends `b` with the value of `a`.
    Copy = 2,
    /// Drops member `a`.
    Remove = 3,
    /// Appends `b` with value `v` when the document has no member `b`.
    SetDefault = 4,
    /// Passes the document when member `a` is exactly `v`, else drops it.
    Filter = 5,
}

/// One call of the walker: the op and its literals, as JSON text.
struct Call {
    op: Op,
    a: String,
    b: String,
    v: String,
}

fn field(arguments: &serde_json::Map<String, Value>, name: &str) -> Option<String> {
    arguments
        .get(name)?
        .as_str()
        .filter(|field| !field.is_empty())
        .map(|field| Value::String(field.to_owned()).to_string())
}

fn calls(preset: Preset, arguments: Option<&Value>) -> Result<(Call, Option<Call>), PresetError> {
    let refused = || PresetError::Arguments { preset };
    let arguments = arguments.and_then(Value::as_object).ok_or_else(refused)?;
    let mut names: Vec<&str> = arguments.keys().map(String::as_str).collect();
    names.sort_unstable();
    let call = |op, a: Option<String>, b: Option<String>, v: Option<String>| Call {
        op,
        a: a.unwrap_or_default(),
        b: b.unwrap_or_default(),
        v: v.unwrap_or_default(),
    };
    let value = arguments.get("value").map(Value::to_string);
    Ok(match preset {
        Preset::Rename | Preset::Copy => {
            let (Some(src), Some(dst), ["dst", "src"]) = (
                field(arguments, "src"),
                field(arguments, "dst"),
                names.as_slice(),
            ) else {
                return Err(refused());
            };
            if src == dst {
                return Err(refused());
            }
            if preset == Preset::Rename {
                (
                    call(Op::Rename, Some(src.clone()), Some(dst.clone()), None),
                    Some(call(Op::Rename, Some(dst), Some(src), None)),
                )
            } else {
                (
                    call(Op::Copy, Some(src), Some(dst.clone()), None),
                    Some(call(Op::Remove, Some(dst), None, None)),
                )
            }
        }
        Preset::Remove => {
            let (Some(target), ["target"]) = (field(arguments, "target"), names.as_slice()) else {
                return Err(refused());
            };
            (call(Op::Remove, Some(target), None, None), None)
        }
        Preset::SetDefault => {
            let (Some(dst), Some(value), ["dst", "value"]) =
                (field(arguments, "dst"), value, names.as_slice())
            else {
                return Err(refused());
            };
            (call(Op::SetDefault, None, Some(dst), Some(value)), None)
        }
        Preset::Filter => {
            let (Some(src), Some(value), ["src", "value"]) =
                (field(arguments, "src"), value, names.as_slice())
            else {
                return Err(refused());
            };
            (call(Op::Filter, Some(src), None, Some(value)), None)
        }
    })
}

/// `bytes` as a WebAssembly text string literal.
fn literal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:02x}")).collect()
}

/// The module of `preset` with `arguments` as its data.
pub fn preset_module(preset: Preset, arguments: Option<&Value>) -> Result<Vec<u8>, PresetError> {
    let (forward, inverse) = calls(preset, arguments)?;
    let mut data = String::new();
    let mut at = 16usize;
    let mut place = |text: &str| {
        let start = at;
        data.push_str(&format!(
            "  (data (i32.const {start}) \"{}\")\n",
            literal(text.as_bytes())
        ));
        at += text.len();
        (start, text.len())
    };
    let mut entry = |call: &Call| {
        let (a, an) = place(&call.a);
        let (b, bn) = place(&call.b);
        let (v, vn) = place(&call.v);
        format!(
            "(call $run (i32.const {}) (i32.const {a}) (i32.const {an}) (i32.const {b}) (i32.const {bn}) (i32.const {v}) (i32.const {vn}))",
            call.op as i32
        )
    };
    let transform = format!(
        "  (func (export \"transform\") (result i32) {})\n",
        entry(&forward)
    );
    let inverse = inverse
        .map(|call| {
            format!(
                "  (func (export \"inverse\") (result i32) {})\n",
                entry(&call)
            )
        })
        .unwrap_or_default();
    let heap = (at + 7) & !7;
    let pages = (heap >> 16) + 1;
    let text = format!(
        "(module\n  (import \"lens\" \"next\" (func $next (result i32)))\n  (memory (export \"memory\") {pages})\n  (global $heap (mut i32) (i32.const {heap}))\n{data}{WALKER}{transform}{inverse}  (func $run (param $op i32) (param $a i32) (param $an i32) (param $b i32) (param $bn i32) (param $v i32) (param $vn i32) (result i32)\n    (local $rec i32) (local $out i32)\n    (loop $again\n      (global.set $heap (i32.const {heap}))\n      (local.set $rec (call $next))\n      (if (i32.ne (i32.load8_s (local.get $rec)) (i32.const 1)) (then (return (local.get $rec))))\n      (local.set $out (call $apply (local.get $op) (local.get $a) (local.get $an) (local.get $b) (local.get $bn) (local.get $v) (local.get $vn) (local.get $rec)))\n      (br_if $again (i32.eqz (local.get $out))))\n    (local.get $out))\n)\n"
    );
    Ok(wat::parse_str(text)?)
}

/// The walker every preset shares. Records are `[type: i8][len: u32 LE][bytes]`;
/// the byte at 8 is zero, the nil record `set_param` answers with.
const WALKER: &str = r#"  (global $w (mut i32) (i32.const 0))
  (global $first (mut i32) (i32.const 1))
  (func $alloc (export "alloc") (param $size i32) (result i32)
    (local $at i32) (local $end i32) (local $have i32)
    (local.set $at (global.get $heap))
    (local.set $end (i32.and (i32.add (i32.add (local.get $at) (local.get $size)) (i32.const 7)) (i32.const -8)))
    (local.set $have (i32.shl (memory.size) (i32.const 16)))
    (if (i32.gt_u (local.get $end) (local.get $have))
      (then
        (if (i32.eq
              (memory.grow (i32.shr_u (i32.add (i32.sub (local.get $end) (local.get $have)) (i32.const 65535)) (i32.const 16)))
              (i32.const -1))
          (then unreachable))))
    (global.set $heap (local.get $end))
    (local.get $at))
  (func (export "set_param") (param i32) (result i32) (i32.const 8))
  (func $is_ws (param $c i32) (result i32)
    (i32.or
      (i32.or (i32.eq (local.get $c) (i32.const 32)) (i32.eq (local.get $c) (i32.const 9)))
      (i32.or (i32.eq (local.get $c) (i32.const 10)) (i32.eq (local.get $c) (i32.const 13)))))
  (func $ws (param $p i32) (param $end i32) (result i32)
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $p) (local.get $end)))
        (br_if $done (i32.eqz (call $is_ws (i32.load8_u (local.get $p)))))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (br $more)))
    (local.get $p))
  (func $string (param $p i32) (param $end i32) (result i32)
    (local $c i32)
    (local.set $p (i32.add (local.get $p) (i32.const 1)))
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $p) (local.get $end)))
        (local.set $c (i32.load8_u (local.get $p)))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (if (i32.eq (local.get $c) (i32.const 92))
          (then (local.set $p (i32.add (local.get $p) (i32.const 1))) (br $more)))
        (br_if $done (i32.eq (local.get $c) (i32.const 34)))
        (br $more)))
    (if (result i32) (i32.gt_u (local.get $p) (local.get $end))
      (then (local.get $end))
      (else (local.get $p))))
  (func $value (param $p i32) (param $end i32) (result i32)
    (local $c i32) (local $depth i32)
    (if (i32.ge_u (local.get $p) (local.get $end)) (then (return (local.get $end))))
    (local.set $c (i32.load8_u (local.get $p)))
    (if (i32.eq (local.get $c) (i32.const 34))
      (then (return (call $string (local.get $p) (local.get $end)))))
    (if (i32.or (i32.eq (local.get $c) (i32.const 123)) (i32.eq (local.get $c) (i32.const 91)))
      (then
        (block $done
          (loop $more
            (br_if $done (i32.ge_u (local.get $p) (local.get $end)))
            (local.set $c (i32.load8_u (local.get $p)))
            (if (i32.eq (local.get $c) (i32.const 34))
              (then (local.set $p (call $string (local.get $p) (local.get $end))) (br $more)))
            (if (i32.or (i32.eq (local.get $c) (i32.const 123)) (i32.eq (local.get $c) (i32.const 91)))
              (then (local.set $depth (i32.add (local.get $depth) (i32.const 1)))))
            (if (i32.or (i32.eq (local.get $c) (i32.const 125)) (i32.eq (local.get $c) (i32.const 93)))
              (then (local.set $depth (i32.sub (local.get $depth) (i32.const 1)))))
            (local.set $p (i32.add (local.get $p) (i32.const 1)))
            (br_if $done (i32.eqz (local.get $depth)))
            (br $more)))
        (return (local.get $p))))
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $p) (local.get $end)))
        (local.set $c (i32.load8_u (local.get $p)))
        (br_if $done (i32.eq (local.get $c) (i32.const 44)))
        (br_if $done (i32.eq (local.get $c) (i32.const 125)))
        (br_if $done (i32.eq (local.get $c) (i32.const 93)))
        (br_if $done (call $is_ws (local.get $c)))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (br $more)))
    (local.get $p))
  (func $eq (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32)
    (local $i i32)
    (if (i32.ne (local.get $n) (local.get $m)) (then (return (i32.const 0))))
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (if (i32.ne
              (i32.load8_u (i32.add (local.get $p) (local.get $i)))
              (i32.load8_u (i32.add (local.get $q) (local.get $i))))
          (then (return (i32.const 0))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $more)))
    (i32.const 1))
  (func $put (param $p i32) (param $n i32)
    (local $i i32)
    (block $done
      (loop $more
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (i32.store8
          (i32.add (global.get $w) (local.get $i))
          (i32.load8_u (i32.add (local.get $p) (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $more)))
    (global.set $w (i32.add (global.get $w) (local.get $n))))
  (func $putc (param $c i32)
    (i32.store8 (global.get $w) (local.get $c))
    (global.set $w (i32.add (global.get $w) (i32.const 1))))
  (func $member (param $k i32) (param $kn i32) (param $v i32) (param $vn i32)
    (if (i32.eqz (global.get $first)) (then (call $putc (i32.const 44))))
    (global.set $first (i32.const 0))
    (call $put (local.get $k) (local.get $kn))
    (call $putc (i32.const 58))
    (call $put (local.get $v) (local.get $vn)))
  (func $apply (param $op i32) (param $a i32) (param $an i32) (param $b i32) (param $bn i32) (param $v i32) (param $vn i32) (param $rec i32) (result i32)
    (local $doc i32) (local $end i32) (local $p i32) (local $out i32)
    (local $ks i32) (local $kn i32) (local $vs i32) (local $vl i32)
    (local $isa i32) (local $isb i32) (local $found i32) (local $fs i32) (local $fl i32)
    (local.set $doc (i32.add (local.get $rec) (i32.const 5)))
    (local.set $end (i32.add (local.get $doc) (i32.load align=1 (i32.add (local.get $rec) (i32.const 1)))))
    (local.set $p (call $ws (local.get $doc) (local.get $end)))
    (if (i32.or
          (i32.ge_u (local.get $p) (local.get $end))
          (i32.ne (i32.load8_u (local.get $p)) (i32.const 123)))
      (then (return (select (i32.const 0) (local.get $rec) (i32.eq (local.get $op) (i32.const 5))))))
    (local.set $out (call $alloc
      (i32.add
        (i32.shl (i32.sub (local.get $end) (local.get $doc)) (i32.const 1))
        (i32.add (i32.add (local.get $an) (local.get $bn)) (i32.add (local.get $vn) (i32.const 16))))))
    (global.set $w (i32.add (local.get $out) (i32.const 5)))
    (global.set $first (i32.const 1))
    (call $putc (i32.const 123))
    (local.set $p (i32.add (local.get $p) (i32.const 1)))
    (block $done
      (loop $more
        (local.set $p (call $ws (local.get $p) (local.get $end)))
        (br_if $done (i32.ge_u (local.get $p) (local.get $end)))
        (br_if $done (i32.eq (i32.load8_u (local.get $p)) (i32.const 125)))
        (if (i32.eq (i32.load8_u (local.get $p)) (i32.const 44))
          (then (local.set $p (i32.add (local.get $p) (i32.const 1))) (br $more)))
        (local.set $ks (local.get $p))
        (local.set $p (call $string (local.get $p) (local.get $end)))
        (local.set $kn (i32.sub (local.get $p) (local.get $ks)))
        (local.set $p (call $ws (local.get $p) (local.get $end)))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (local.set $p (call $ws (local.get $p) (local.get $end)))
        (local.set $vs (local.get $p))
        (local.set $p (call $value (local.get $p) (local.get $end)))
        (local.set $vl (i32.sub (local.get $p) (local.get $vs)))
        (local.set $isa (call $eq (local.get $ks) (local.get $kn) (local.get $a) (local.get $an)))
        (local.set $isb (call $eq (local.get $ks) (local.get $kn) (local.get $b) (local.get $bn)))
        (if (i32.and (i32.le_u (local.get $op) (i32.const 2)) (local.get $isb))
          (then unreachable))
        (if (i32.eq (local.get $op) (i32.const 1))
          (then
            (if (local.get $isa)
              (then (call $member (local.get $b) (local.get $bn) (local.get $vs) (local.get $vl)))
              (else (call $member (local.get $ks) (local.get $kn) (local.get $vs) (local.get $vl))))))
        (if (i32.eq (local.get $op) (i32.const 2))
          (then
            (if (local.get $isa)
              (then
                (local.set $found (i32.const 1))
                (local.set $fs (local.get $vs))
                (local.set $fl (local.get $vl))))
            (call $member (local.get $ks) (local.get $kn) (local.get $vs) (local.get $vl))))
        (if (i32.eq (local.get $op) (i32.const 3))
          (then
            (if (i32.eqz (local.get $isa))
              (then (call $member (local.get $ks) (local.get $kn) (local.get $vs) (local.get $vl))))))
        (if (i32.eq (local.get $op) (i32.const 4))
          (then
            (if (local.get $isb) (then (local.set $found (i32.const 1))))
            (call $member (local.get $ks) (local.get $kn) (local.get $vs) (local.get $vl))))
        (if (i32.and (i32.eq (local.get $op) (i32.const 5)) (local.get $isa))
          (then
            (if (call $eq (local.get $vs) (local.get $vl) (local.get $v) (local.get $vn))
              (then (local.set $found (i32.const 1))))))
        (br $more)))
    (if (i32.eq (local.get $op) (i32.const 5))
      (then (return (select (local.get $rec) (i32.const 0) (local.get $found)))))
    (if (i32.and (i32.eq (local.get $op) (i32.const 2)) (local.get $found))
      (then (call $member (local.get $b) (local.get $bn) (local.get $fs) (local.get $fl))))
    (if (i32.and (i32.eq (local.get $op) (i32.const 4)) (i32.eqz (local.get $found)))
      (then (call $member (local.get $b) (local.get $bn) (local.get $v) (local.get $vn))))
    (call $putc (i32.const 125))
    (i32.store8 (local.get $out) (i32.const 1))
    (i32.store align=1
      (i32.add (local.get $out) (i32.const 1))
      (i32.sub (global.get $w) (i32.add (local.get $out) (i32.const 5))))
    (local.get $out))
"#;
