use super::support::{cfg_test, named_exceptions, parse_production, production_sources, repo_root};
use super::view_selections::{derives_deserialize, serde_wire_field};
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use syn::visit::{self, Visit};
use syn::{Block, ImplItemFn, ItemFn, ItemMod, ItemStruct, Meta};

/// Functions whose statement selects a collection for something other than the
/// row type they name.
const OTHER_SELECTIONS: &[(&str, usize, &str)] = &[
    (
        "crates/gents-automation/src/triggers/engine/goal_source.rs::latest_request_when_session_idle",
        1,
        "the active probe asks only whether a row exists",
    ),
    (
        "crates/gents-cli/src/commands/pack/scenario/provenance.rs::verify_stage_provenance",
        1,
        "the first read resolves a request to its document ID",
    ),
    (
        "crates/gents-session/src/request/lifecycle/queue/atomic_inputs.rs::background_completion_transaction_attempt",
        1,
        "the generations read takes only the newest retry key",
    ),
];

/// The fields each `<Collection>Row` refuses to decode without, by collection.
#[derive(Default)]
struct RequiredFields(BTreeMap<String, BTreeSet<String>>);

fn serde_names(attributes: &[syn::Attribute], name: &str) -> bool {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("serde"))
        .filter_map(|attribute| attribute.meta.require_list().ok())
        .filter_map(|list| {
            list.parse_args_with(
                syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated,
            )
            .ok()
        })
        .flatten()
        .any(|meta| meta.path().is_ident(name))
}

impl<'ast> Visit<'ast> for RequiredFields {
    fn visit_item_struct(&mut self, item: &'ast ItemStruct) {
        let name = item.ident.to_string();
        let Some(collection) = name.strip_suffix("Row") else {
            return;
        };
        if !derives_deserialize(&item.attrs) || serde_names(&item.attrs, "default") {
            return;
        }
        let required = item
            .fields
            .iter()
            .filter(|field| !serde_names(&field.attrs, "default"))
            .filter(|field| match &field.ty {
                syn::Type::Path(path) => path
                    .path
                    .segments
                    .last()
                    .is_none_or(|segment| segment.ident != "Option"),
                _ => true,
            })
            .filter_map(serde_wire_field)
            .collect();
        self.0.insert(collection.to_owned(), required);
    }
}

fn names_and_texts(tokens: TokenStream, names: &mut BTreeSet<String>, texts: &mut Vec<String>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => names_and_texts(group.stream(), names, texts),
            TokenTree::Ident(ident) => {
                names.insert(ident.to_string());
            }
            TokenTree::Literal(literal) => {
                if let Ok(text) = syn::parse2::<syn::LitStr>(literal.into_token_stream()) {
                    texts.push(text.value().replace("{{", "{").replace("}}", "}"));
                }
            }
            TokenTree::Punct(_) => {}
        }
    }
}

fn balanced(text: &str, open: char, close: char) -> Option<(&str, &str)> {
    let mut depth = 0;
    for (index, ch) in text.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((
                    &text[open.len_utf8()..index],
                    &text[index + close.len_utf8()..],
                ));
            }
        }
    }
    None
}

/// The fields each selection of `collection` in `text` names, leaving out a
/// selection whose fields are interpolated.
fn selections(text: &str, collection: &str) -> Vec<BTreeSet<String>> {
    text.match_indices(&format!("{collection}("))
        .filter(|(start, _)| {
            !text[..*start].ends_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
        })
        .filter_map(|(start, _)| {
            let (_, rest) = balanced(&text[start + collection.len()..], '(', ')')?;
            let rest = rest.trim_start();
            rest.starts_with('{').then(|| balanced(rest, '{', '}'))?
        })
        .filter(|(fields, _)| !fields.contains('{'))
        .map(|(fields, _)| fields.split_whitespace().map(str::to_owned).collect())
        .collect()
}

struct Statements<'a> {
    required: &'a RequiredFields,
    relative: &'a str,
    gaps: BTreeMap<String, usize>,
}

impl Statements<'_> {
    fn check(&mut self, name: &syn::Ident, block: &Block) {
        let (mut names, mut texts) = (BTreeSet::new(), Vec::new());
        names_and_texts(block.to_token_stream(), &mut names, &mut texts);
        let missing: usize = self
            .required
            .0
            .iter()
            .filter(|(collection, _)| names.contains(&format!("{collection}Row")))
            .flat_map(|(collection, required)| {
                texts
                    .iter()
                    .flat_map(|text| selections(text, collection))
                    .map(|selected| required.difference(&selected).count())
            })
            .sum();
        if missing > 0 {
            *self
                .gaps
                .entry(format!("{}::{name}", self.relative))
                .or_default() += missing;
        }
    }
}

impl<'ast> Visit<'ast> for Statements<'_> {
    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        if !cfg_test(&item.attrs) {
            self.check(&item.sig.ident, &item.block);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast ImplItemFn) {
        if !cfg_test(&item.attrs) {
            self.check(&item.sig.ident, &item.block);
        }
    }
}

fn gaps(parsed: &[(String, syn::File)]) -> BTreeMap<String, usize> {
    let mut required = RequiredFields::default();
    for (relative, syntax) in parsed {
        if relative.starts_with("crates/gents-protocol/src/") {
            required.visit_file(syntax);
        }
    }
    assert!(required.0.values().any(|fields| !fields.is_empty()));
    parsed
        .iter()
        .flat_map(|(relative, syntax)| {
            let mut statements = Statements {
                required: &required,
                relative,
                gaps: BTreeMap::new(),
            };
            statements.visit_file(syntax);
            statements.gaps
        })
        .collect()
}

#[test]
fn a_graphql_document_selects_the_fields_its_row_requires() {
    let root = repo_root();
    named_exceptions(
        "a_graphql_document_selects_the_fields_its_row_requires",
        OTHER_SELECTIONS,
        &gaps(&parse_production(&root, production_sources(&root))),
        "field(s) its row requires left out of a GraphQL selection",
        "select every field the row type decodes without a default, or name the selection's other use",
    );
}

#[test]
fn a_selection_without_a_required_field_is_found() {
    let row = syn::parse_file(
        r#"
        #[derive(Deserialize)]
        pub struct AgentRequestRow {
            #[serde(rename = "_docID", default)]
            pub doc_id: Option<String>,
            pub request_id: String,
            pub node_did: Option<String>,
            #[serde(default)]
            pub tags: Vec<String>,
        }
        "#,
    )
    .unwrap();
    let reads = syn::parse_file(
        r##"
        fn partial() {
            let rows: Vec<AgentRequestRow> = run(&format!(r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ node_did }} }}"#));
        }
        fn whole() {
            let rows: Vec<AgentRequestRow> = run("{ AgentRequest(limit: 1) { request_id node_did } }");
        }
        fn untyped() { run("{ AgentRequest(limit: 1) { node_did } }"); }
        fn named() {
            let rows: Vec<AgentRequestRow> = run(&format!("{{ AgentRequest(limit: 1) {{ {FIELDS} }} }}"));
        }
        fn write() {
            let rows: Vec<AgentRequestRow> = run("mutation { update_AgentRequest(docID: \"d\", input: {}) { _docID } }");
        }
        "##,
    )
    .unwrap();
    assert_eq!(
        gaps(&[
            ("crates/gents-protocol/src/row.rs".to_owned(), row),
            ("reads.rs".to_owned(), reads),
        ]),
        BTreeMap::from([("reads.rs::partial".to_owned(), 1)])
    );
}
