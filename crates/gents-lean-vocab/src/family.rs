use std::collections::BTreeMap;

use serde::de::{DeserializeOwned, Error as _, Expected, MapAccess, SeqAccess, Visitor};
use serde::ser::{Error as _, SerializeStruct};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};

const CHECKED_IN_SCHEMA: &str = include_str!("../families.schema.json");

type Schema<'a> = BTreeMap<&'static str, BTreeMap<&'a str, Value>>;

fn schema<'a>(
    functions: impl Iterator<Item = (&'a str, &'a Value, &'a Value)>,
    vocabularies: impl Iterator<Item = (&'a str, &'a Value)>,
) -> Schema<'a> {
    let functions = functions
        .map(|(key, input, output)| (key, serde_json::json!({ "input": input, "output": output })));
    let vocabularies = vocabularies.map(|(key, vocabulary)| (key, vocabulary.clone()));
    BTreeMap::from([
        ("functions", functions.collect()),
        ("vocabularies", vocabularies.collect()),
    ])
}

fn live_schema() -> Schema<'static> {
    let snapshot = crate::lean_contract_snapshot();
    schema(
        snapshot
            .families
            .iter()
            .map(|(key, family)| (key.as_str(), &family.input, &family.output)),
        snapshot
            .family_vocabularies
            .iter()
            .map(|(key, vocabulary)| (key.as_str(), vocabulary)),
    )
}

fn render(schema: &Schema<'_>) -> String {
    let kinds: Vec<String> = schema
        .iter()
        .map(|(kind, families)| {
            let families: Vec<String> = families
                .iter()
                .map(|(key, shape)| format!("  {key:?}: {shape}"))
                .collect();
            format!(" {kind:?}: {{\n{}\n }}", families.join(",\n"))
        })
        .collect();
    format!("{{\n{}\n}}\n", kinds.join(",\n"))
}

/// The `families.schema.json` text for an undecoded snapshot. Regeneration
/// derives it from the snapshot it writes the decoders from, so it needs no
/// test binary built against those decoders; `family_schema_is_current`
/// renders the decoded snapshot through the same `render`.
pub fn render_family_schema(snapshot: &Value) -> Result<String, String> {
    let object = |key: &str| {
        snapshot
            .get(key)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("snapshot has no {key} object"))
    };
    let families = object("families")?;
    let vocabularies = object("family_vocabularies")?;
    fn shape<'a>(key: &str, family: &'a Value, side: &str) -> Result<&'a Value, String> {
        family
            .get(side)
            .ok_or_else(|| format!("family {key} has no {side}"))
    }
    let functions = families
        .iter()
        .map(|(key, family)| {
            Ok((
                key.as_str(),
                shape(key, family, "input")?,
                shape(key, family, "output")?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(render(&schema(
        functions.into_iter(),
        vocabularies
            .iter()
            .map(|(key, vocabulary)| (key.as_str(), vocabulary)),
    )))
}

fn assert_shape_is_checked_in(kind: &str, key: &str) {
    let checked_in: BTreeMap<&str, BTreeMap<&str, Value>> =
        serde_json::from_str(CHECKED_IN_SCHEMA).expect("checked-in family schema");
    assert_eq!(
        live_schema()[kind].get(key),
        checked_in[kind].get(key),
        "family {key} changed shape in Lean; regenerate families.schema.json with \
         make lean-regen"
    );
}

const NUMBER_TOKEN: &str = "$number";

/// A Lean `Json` family field. On the wire a number that is not an `i64` or
/// `u64` integer is `{"$number": token}` (`Conformance.jsonNumberWire`). A
/// token decodes only when serde_json reads it as a float that writes the same
/// token back, so a decoded value re-encodes to its own wire form and
/// `Case::check` compares such numbers by token: `1` and `1.0` differ.
#[derive(Debug, Clone)]
pub struct Json(pub Value);

fn is_number_token(fields: &Map<String, Value>) -> bool {
    fields.len() == 1 && fields.contains_key(NUMBER_TOKEN)
}

fn json_wire(value: &Value) -> Result<Value, String> {
    Ok(match value {
        Value::Number(number) if number.is_f64() => Value::Object(Map::from_iter([(
            NUMBER_TOKEN.to_owned(),
            Value::String(number.to_string()),
        )])),
        Value::Array(items) => Value::Array(items.iter().map(json_wire).collect::<Result<_, _>>()?),
        Value::Object(fields) if is_number_token(fields) => {
            return Err(format!(
                "family JSON object {value} uses the reserved {NUMBER_TOKEN} key"
            ))
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, field)| Ok((key.clone(), json_wire(field)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => other.clone(),
    })
}

fn json_native(value: Value) -> Result<Value, String> {
    Ok(match value {
        Value::Object(fields) if is_number_token(&fields) => {
            let token = fields[NUMBER_TOKEN].as_str().ok_or_else(|| {
                format!(
                    "family JSON number token {} is not a string",
                    fields[NUMBER_TOKEN]
                )
            })?;
            let number: Number = serde_json::from_str(token)
                .map_err(|error| format!("family JSON number {token:?}: {error}"))?;
            if !number.is_f64() || number.to_string() != token {
                return Err(format!(
                    "family JSON number {token:?} has no exact serde_json value"
                ));
            }
            Value::Number(number)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(json_native)
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, field)| Ok((key, json_native(field)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => other,
    })
}

impl Serialize for Json {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        json_wire(&self.0)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        json_native(Value::deserialize(deserializer)?)
            .map(Json)
            .map_err(serde::de::Error::custom)
    }
}

pub(crate) type Encoded = Result<Value, serde_json::Error>;

pub(crate) fn encoded<T>(value: &T) -> Encoded
where
    T: Serialize,
{
    serde_json::to_value(value)
}

pub(crate) fn encode_struct<S>(
    serializer: S,
    name: &'static str,
    fields: &[(&'static str, Encoded)],
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut encoder = serializer.serialize_struct(name, fields.len())?;
    for (field, value) in fields {
        encoder.serialize_field(field, value.as_ref().map_err(S::Error::custom)?)?;
    }
    encoder.end()
}

pub(crate) struct Slot<E> {
    name: &'static str,
    value: Option<Value>,
    error: std::marker::PhantomData<fn() -> E>,
}

impl<E> Slot<E>
where
    E: serde::de::Error,
{
    pub(crate) fn required<'de, T>(self) -> Result<T, E>
    where
        T: Deserialize<'de>,
    {
        match self.value {
            Some(value) => T::deserialize(value).map_err(E::custom),
            None => T::deserialize(Absent(self.name, self.error)),
        }
    }

    pub(crate) fn nullable<'de, T>(self) -> Result<Option<T>, E>
    where
        T: Deserialize<'de>,
    {
        let value = self.value.ok_or_else(|| E::missing_field(self.name))?;
        Option::deserialize(value).map_err(E::custom)
    }
}

struct Absent<E>(&'static str, std::marker::PhantomData<fn() -> E>);

impl<'de, E> Deserializer<'de> for Absent<E>
where
    E: serde::de::Error,
{
    type Error = E;

    fn deserialize_any<V>(self, _visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        Err(E::missing_field(self.0))
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

struct StructLength {
    name: &'static str,
    len: usize,
}

impl Expected for StructLength {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(formatter, "struct {} with {} elements", self.name, self.len)
    }
}

struct StructReader {
    name: &'static str,
    fields: &'static [&'static str],
}

impl<'de> Visitor<'de> for StructReader {
    type Value = Vec<Option<Value>>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(formatter, "struct {}", self.name)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let expected = StructLength {
            name: self.name,
            len: self.fields.len(),
        };
        let mut values = Vec::with_capacity(self.fields.len());
        for index in 0..self.fields.len() {
            let value: Value = seq
                .next_element()?
                .ok_or_else(|| A::Error::invalid_length(index, &expected))?;
            values.push(Some(value));
        }
        Ok(values)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = vec![None; self.fields.len()];
        while let Some(key) = map.next_key::<String>()? {
            let index = self
                .fields
                .iter()
                .position(|field| *field == key)
                .ok_or_else(|| A::Error::unknown_field(&key, self.fields))?;
            if values[index].is_some() {
                return Err(A::Error::duplicate_field(self.fields[index]));
            }
            values[index] = Some(map.next_value()?);
        }
        Ok(values)
    }
}

pub(crate) fn decode_struct<'de, D, const N: usize>(
    deserializer: D,
    name: &'static str,
    fields: &'static [&'static str; N],
) -> Result<[Slot<D::Error>; N], D::Error>
where
    D: Deserializer<'de>,
{
    let mut values = deserializer
        .deserialize_struct(name, fields, StructReader { name, fields })?
        .into_iter();
    Ok(std::array::from_fn(|index| Slot {
        name: fields[index],
        value: values.next().flatten(),
        error: std::marker::PhantomData,
    }))
}

pub fn replay_vocabulary<T>(key: &str, all: &[T])
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_shape_is_checked_in("vocabularies", key);
    let lean = &crate::lean_contract_snapshot().family_vocabularies[key]["values"];
    let mutated = !mutated_cases(key, 1).is_empty();
    let lean: Vec<Value> = lean
        .as_array()
        .expect("vocabulary values")
        .iter()
        .map(|name| {
            if mutated {
                perturbed(name)
            } else {
                name.clone()
            }
        })
        .collect();
    for name in &lean {
        let decoded: T = serde_json::from_value(name.clone()).unwrap_or_else(|error| {
            panic!("vocabulary {key}: {name} is not a production value: {error}")
        });
        assert!(
            all.contains(&decoded),
            "vocabulary {key}: {decoded:?} is missing from the production list"
        );
    }
    for value in all {
        let name = serde_json::to_value(value).expect("vocabulary value encodes");
        assert!(
            lean.contains(&name),
            "vocabulary {key}: production {name} is not a Lean value"
        );
    }
    assert_eq!(all.len(), lean.len(), "vocabulary {key} repeats a value");
}

#[must_use = "each conformance case must be checked with `.check(...)`"]
pub struct Case<I, O> {
    pub input: I,
    key: String,
    index: usize,
    raw_input: Value,
    expected: Value,
    checked: std::sync::atomic::AtomicBool,
    output: std::marker::PhantomData<fn(O)>,
}

impl<I, O> Case<I, O> {
    fn defuse(&self) {
        self.checked
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl<I, O> Drop for Case<I, O> {
    fn drop(&mut self) {
        if !*self.checked.get_mut() && !std::thread::panicking() {
            panic!(
                "Lean conformance case {}#{} (input {}) was dropped without calling `.check(...)` — do not filter, find, first, or early-return past emitted cases",
                self.key, self.index, self.raw_input
            );
        }
    }
}

impl<I, O> Case<I, O>
where
    O: Serialize,
{
    pub fn check(&self, actual: O) {
        self.defuse();
        let actual = serde_json::to_value(actual).expect("family output encodes");
        assert_eq!(
            actual, self.expected,
            "family {} input {}",
            self.key, self.raw_input
        );
    }
}

#[must_use = "conformance cases must be iterated and verified with `.check(...)`"]
pub fn cases<I, O>(key: &str) -> Vec<Case<I, O>>
where
    I: DeserializeOwned,
{
    assert_shape_is_checked_in("functions", key);
    let family = &crate::lean_contract_snapshot().families[key];
    assert!(!family.cases.is_empty(), "family {key} has no cases");
    let mutated = mutated_cases(key, family.cases.len());
    family
        .cases
        .iter()
        .enumerate()
        .map(|(index, case)| Case {
            input: serde_json::from_value(case.input.clone())
                .unwrap_or_else(|error| panic!("family {key} input {}: {error}", case.input)),
            key: key.to_owned(),
            index,
            raw_input: case.input.clone(),
            expected: if mutated.contains(&index) {
                perturbed(&case.expected)
            } else {
                case.expected.clone()
            },
            checked: std::sync::atomic::AtomicBool::new(false),
            output: std::marker::PhantomData,
        })
        .collect()
}

/// A consumer that passes while its expectations are wrong compares nothing.
/// `GENTS_FAMILY_MUTATION=<key>` perturbs every expectation of that family and
/// `<key>#<n>` only case `n` (modulo the case count); the consumer must then
/// fail. Nothing in the repository sets it: the conversion gate does.
const MUTATION_ENV: &str = "GENTS_FAMILY_MUTATION";

fn mutated_cases(key: &str, count: usize) -> std::ops::Range<usize> {
    let Ok(mutation) = std::env::var(MUTATION_ENV) else {
        return 0..0;
    };
    let (family, case) = match mutation.split_once('#') {
        Some((family, case)) => (family, Some(case)),
        None => (mutation.as_str(), None),
    };
    if family != key {
        return 0..0;
    }
    match case {
        None => 0..count,
        Some(case) => {
            let index = case.parse::<usize>().expect("mutated case index") % count;
            index..index + 1
        }
    }
}

fn perturbed(value: &Value) -> Value {
    match value {
        Value::Null => Value::Bool(true),
        Value::Bool(flag) => Value::Bool(!flag),
        Value::Number(number) => match number.as_i64() {
            Some(signed) => Value::from(signed.wrapping_add(1)),
            None => Value::from(number.as_u64().unwrap_or(0).wrapping_add(1)),
        },
        Value::String(text) => Value::String(format!("{text}~")),
        Value::Array(items) if items.is_empty() => Value::Array(vec![Value::Null]),
        Value::Array(items) => Value::Array(items[1..].to_vec()),
        Value::Object(fields) => match fields.iter().next() {
            None => Value::Null,
            Some((name, first)) => {
                let mut fields = fields.clone();
                fields.insert(name.clone(), perturbed(first));
                Value::Object(fields)
            }
        },
    }
}

pub fn recode<T, U>(value: &T) -> U
where
    T: Serialize,
    U: DeserializeOwned,
{
    let wire = serde_json::to_value(value).expect("family value encodes");
    serde_json::from_value(wire.clone())
        .unwrap_or_else(|error| panic!("family value {wire} does not recode: {error}"))
}

pub fn replay<I, O>(key: &str, run: impl Fn(&I) -> O)
where
    I: DeserializeOwned,
    O: Serialize,
{
    for case in cases::<I, O>(key) {
        case.check(run(&case.input));
    }
}

fn shard_indices(cases: usize, shard: usize, of: usize) -> Vec<usize> {
    assert!(shard < of, "shard {shard} of {of}");
    (0..cases).filter(|index| index % of == shard).collect()
}

fn assert_shard_partition(cases: usize, shards: &[usize], of: usize) {
    let mut named = shards.to_vec();
    named.sort_unstable();
    assert_eq!(named, (0..of).collect::<Vec<_>>(), "shard tests");
    let mut replayed: Vec<usize> = (0..of)
        .flat_map(|index| shard_indices(cases, index, of))
        .collect();
    replayed.sort_unstable();
    assert_eq!(replayed, (0..cases).collect::<Vec<_>>(), "sharded cases");
}

/// The cases of shard `shard` of `of`, taken round-robin by case index, so
/// the shards of one family partition its cases: every case lands in exactly
/// one shard. A generated family too large to replay within one test's hang
/// ceiling runs as one test per shard; its consumer stays one file.
#[must_use = "sharded conformance cases must be iterated and verified with `.check(...)`"]
pub fn shard<I, O>(cases: Vec<Case<I, O>>, shard: usize, of: usize) -> Vec<Case<I, O>> {
    assert!(shard < of, "shard {shard} of {of}");
    let mut selected = Vec::new();
    for (index, case) in cases.into_iter().enumerate() {
        if index % of == shard {
            selected.push(case);
        } else {
            case.defuse();
        }
    }
    selected
}

/// Asserts that `shards` names each shard `0..of` once, so the tests that run
/// a sharded family replay every one of its `cases` cases exactly once.
pub fn assert_shards_cover<I, O>(cases: Vec<Case<I, O>>, shards: &[usize], of: usize) {
    let count = cases.len();
    for case in &cases {
        case.defuse();
    }
    assert_shard_partition(count, shards, of);
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn synthetic_case(index: usize) -> Case<usize, usize> {
        Case {
            input: index,
            key: "synthetic_family".to_owned(),
            index,
            raw_input: serde_json::json!(index),
            expected: serde_json::json!(index),
            checked: std::sync::atomic::AtomicBool::new(false),
            output: std::marker::PhantomData,
        }
    }

    fn schema_path() -> std::path::PathBuf {
        std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
        )
        .join("families.schema.json")
    }

    #[test]
    fn shards_partition_the_cases() {
        for cases in [0, 1, 7, 64, 129] {
            assert_shard_partition(cases, &[2, 0, 1], 3);
        }
        assert_eq!(shard_indices(7, 1, 3), vec![1, 4]);
    }

    #[test]
    #[should_panic(expected = "was dropped without calling `.check(...)`")]
    fn dropping_an_unchecked_case_panics() {
        let case = synthetic_case(0);
        drop(case);
    }

    #[test]
    fn shard_defuses_other_shards_and_checks_selected_shard() {
        let cases: Vec<_> = (0..5).map(synthetic_case).collect();
        let selected = shard(cases, 1, 3);
        assert_eq!(
            selected.iter().map(|case| case.input).collect::<Vec<_>>(),
            vec![1, 4]
        );
        for case in selected {
            case.check(case.input);
        }
    }

    #[test]
    #[should_panic(expected = "synthetic_family#1")]
    fn shard_keeps_selected_cases_armed() {
        let cases: Vec<_> = (0..5).map(synthetic_case).collect();
        let selected = shard(cases, 1, 3);
        drop(selected);
    }

    #[test]
    fn an_undecoded_snapshot_renders_the_decoded_schema() {
        let snapshot = serde_json::json!({
            "families": {
                "b_family": {"input": {"struct": "In", "fields": [["x", "nat"]]}, "output": "bool", "cases": []},
                "a_family": {"input": "string", "output": {"list": "int"}, "cases": [{"input": "x", "expected": [1]}]},
            },
            "family_vocabularies": {"v": {"values": ["one", "two"]}},
            "other_root_field": [],
        });
        let functions = [
            ("a_family", &snapshot["families"]["a_family"]),
            ("b_family", &snapshot["families"]["b_family"]),
        ];
        let decoded = render(&schema(
            functions
                .iter()
                .map(|(key, family)| (*key, &family["input"], &family["output"])),
            [("v", &snapshot["family_vocabularies"]["v"])].into_iter(),
        ));
        assert_eq!(render_family_schema(&snapshot).unwrap(), decoded);
        assert!(render_family_schema(&serde_json::json!({"families": {}})).is_err());
    }

    #[test]
    fn json_numbers_compare_by_integer_value_or_token() {
        let native = serde_json::json!({
            "integers": [1, -42, u64::MAX, i64::MIN],
            "decimals": [1.0, -0.5, 12.75],
            "nested": [null, [], {}],
        });
        let wire = serde_json::to_value(Json(native.clone())).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "integers": [1, -42, u64::MAX, i64::MIN],
                "decimals": [{"$number": "1.0"}, {"$number": "-0.5"}, {"$number": "12.75"}],
                "nested": [null, [], {}],
            })
        );
        let decoded: Json = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(decoded.0, native);
        assert_ne!(
            serde_json::to_value(Json(serde_json::json!(1))).unwrap(),
            serde_json::to_value(Json(serde_json::json!(1.0))).unwrap()
        );
        assert_ne!(perturbed(&wire["decimals"][0]), wire["decimals"][0]);
    }

    #[test]
    fn json_tokens_without_an_exact_native_value_are_rejected() {
        for token in ["1.00", "18446744073709551616", "5", "1e1", "x"] {
            let wire = serde_json::json!({ "$number": token });
            assert!(
                serde_json::from_value::<Json>(wire).is_err(),
                "{token} decoded"
            );
        }
        assert!(serde_json::from_value::<Json>(serde_json::json!({ "$number": 1 })).is_err());
        assert!(serde_json::to_value(Json(serde_json::json!({ "$number": "1.0" }))).is_err());
    }

    #[derive(Debug)]
    struct Sample<Kind> {
        kind: Kind,
        note: Option<String>,
    }

    impl<Kind> Serialize for Sample<Kind>
    where
        Kind: Serialize,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            let fields = [("kind", encoded(&self.kind)), ("note", encoded(&self.note))];
            encode_struct(serializer, "Sample", &fields)
        }
    }

    impl<'de, Kind> Deserialize<'de> for Sample<Kind>
    where
        Kind: Deserialize<'de>,
    {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: Deserializer<'de>,
        {
            let [kind, note] = decode_struct(deserializer, "Sample", &["kind", "note"])?;
            Ok(Self {
                kind: kind.required()?,
                note: note.nullable()?,
            })
        }
    }

    fn sample_error(text: &str) -> String {
        serde_json::from_str::<Sample<String>>(text)
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn a_family_struct_reads_exactly_its_declared_fields() {
        for text in [
            r#"{"note": null, "kind": "a"}"#,
            r#"{"kind": "a", "note": "n"}"#,
            r#"["a", null]"#,
        ] {
            let decoded: Sample<String> = serde_json::from_str(text).unwrap();
            assert_eq!(decoded.kind, "a");
            let wire = serde_json::to_string(&decoded).unwrap();
            assert!(wire.starts_with(r#"{"kind":"a","note":"#), "{wire}");
        }
        for (text, refusal) in [
            (r#"{"kind": "a"}"#, "missing field `note`"),
            (r#"{"note": null}"#, "missing field `kind`"),
            (
                r#"{"kind": "a", "note": null, "more": 1}"#,
                "unknown field `more`, expected `kind` or `note`",
            ),
            (
                r#"{"kind": "a", "kind": "b", "note": null}"#,
                "duplicate field `kind`",
            ),
            (r#"{"kind": 1, "note": null}"#, "expected a string"),
            (
                r#"["a"]"#,
                "invalid length 1, expected struct Sample with 2 elements",
            ),
            (r#"["a", null, 1]"#, "trailing characters"),
            (r#""a""#, "expected struct Sample"),
        ] {
            let error = sample_error(text);
            assert!(error.contains(refusal), "{text}: {error}");
        }
        let absent: Sample<Option<String>> = serde_json::from_str(r#"{"note": null}"#).unwrap();
        assert_eq!(absent.kind, None);
    }

    #[test]
    fn family_schema_is_current() {
        let live = render(&live_schema());
        if std::env::var_os("GENTS_WRITE_FAMILY_SCHEMA").is_some() {
            fs::write(schema_path(), &live).unwrap();
            return;
        }
        assert_eq!(live, CHECKED_IN_SCHEMA);
    }
}
