use super::support::{cfg_test, named_exceptions, parse_production, production_sources, repo_root};
use std::collections::{BTreeMap, BTreeSet};
use syn::visit::{self, Visit};
use syn::{
    Expr, ExprCall, ExprMethodCall, ImplItem, ItemImpl, ItemMod, ItemStruct, Meta, Type, UseTree,
};

/// Intentional partial projections where a `View` decodes into a shared canonical
/// `Row` struct whose full schema includes fields the view deliberately omits.
/// Adding any unselected schema field to a `View::Row` struct outside this list
/// fails `graphql_view_selections_cover_row_fields` instead of silently
/// deserializing `Option<T>` as `None`.
const PARTIAL_VIEW_PROJECTIONS: &[(&str, usize, &str)] = &[
    (
        "crates/gents-p2p/src/views.rs::EnrollmentDecisions",
        1,
        "public decision view omits sealed_answer from EnrollmentDecisionRow",
    ),
    (
        "crates/gents-p2p/src/views.rs::EnrollmentRequests",
        3,
        "list request view omits candidate_sealing_key, candidate_sealing_kem_key, and candidate_listen from EnrollmentRequestRow",
    ),
    (
        "crates/gents-session/src/views/transcript.rs::ToolCallRows",
        4,
        "transcript view omits host-only/receipt fields (plugin_effect_ordinal, plugin_execution_receipt, job_step_state, completion_notification_delivered_at) from AgentToolCallRow",
    ),
];

fn load_graphql_schemas() -> BTreeMap<String, BTreeSet<String>> {
    let mut schemas = BTreeMap::new();
    for (module, fields) in gents_protocol::document_query::fields::ALL_COLLECTION_FIELDS {
        let mut set = BTreeSet::new();
        set.insert("_docID".to_owned());
        for field in *fields {
            set.insert((*field).to_owned());
        }
        schemas.insert((*module).to_owned(), set);
    }
    schemas
}

pub(crate) fn derives_deserialize(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .any(|attr| {
            let Ok(list) = attr.meta.require_list() else {
                return false;
            };
            let Ok(metas) = list.parse_args_with(
                syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            metas.iter().any(|meta| {
                matches!(
                    meta,
                    Meta::Path(path)
                        if path
                            .segments
                            .last()
                            .is_some_and(|seg| seg.ident == "Deserialize")
                )
            })
        })
}

pub(crate) fn serde_wire_field(field: &syn::Field) -> Option<String> {
    let ident = field.ident.as_ref()?.to_string();
    let mut wire = ident;
    for attr in &field.attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        let Ok(list) = attr.meta.require_list() else {
            continue;
        };
        let Ok(metas) = list
            .parse_args_with(syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated)
        else {
            continue;
        };
        for meta in metas {
            match meta {
                Meta::Path(path)
                    if path.is_ident("skip")
                        || path.is_ident("skip_deserializing")
                        || path.is_ident("flatten") =>
                {
                    return None;
                }
                Meta::NameValue(pair) if pair.path.is_ident("rename") => {
                    if let Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(lit),
                        ..
                    }) = pair.value
                    {
                        wire = lit.value();
                    }
                }
                Meta::List(sub) if sub.path.is_ident("rename") => {
                    if let Ok(sub_metas) = sub.parse_args_with(
                        syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated,
                    ) {
                        for sub_meta in sub_metas {
                            if let Meta::NameValue(pair) = sub_meta {
                                if pair.path.is_ident("deserialize") {
                                    if let Expr::Lit(syn::ExprLit {
                                        lit: syn::Lit::Str(lit),
                                        ..
                                    }) = pair.value
                                    {
                                        wire = lit.value();
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some(wire)
}

fn type_path_string(ty: &Type) -> Option<String> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    Some(
        type_path
            .path
            .segments
            .iter()
            .map(|seg| seg.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

fn collect_use_aliases(tree: &UseTree, aliases: &mut BTreeMap<String, String>) {
    match tree {
        UseTree::Path(path) => collect_use_aliases(&path.tree, aliases),
        UseTree::Group(group) => {
            for item in &group.items {
                collect_use_aliases(item, aliases);
            }
        }
        UseTree::Rename(rename) => {
            aliases.insert(rename.rename.to_string(), rename.ident.to_string());
        }
        UseTree::Name(_) | UseTree::Glob(_) => {}
    }
}

#[derive(Default)]
struct FileInventory {
    manual_deserialize: BTreeSet<String>,
    structs: BTreeMap<String, Option<Vec<String>>>,
    use_aliases: BTreeMap<String, String>,
}

impl<'ast> Visit<'ast> for FileInventory {
    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !cfg_test(&item.attrs) {
            collect_use_aliases(&item.tree, &mut self.use_aliases);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        if cfg_test(&item.attrs) {
            return;
        }
        let is_deserialize = item.trait_.as_ref().is_some_and(|(_, path, _)| {
            path.segments
                .last()
                .is_some_and(|seg| seg.ident == "Deserialize")
        });
        if is_deserialize {
            if let Some(self_ty) = type_path_string(&item.self_ty) {
                if let Some(name) = self_ty.rsplit("::").next() {
                    self.manual_deserialize.insert(name.to_owned());
                }
            }
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast ItemStruct) {
        if cfg_test(&item.attrs) {
            return;
        }
        let name = item.ident.to_string();
        if derives_deserialize(&item.attrs) {
            if let syn::Fields::Named(named) = &item.fields {
                let fields = named
                    .named
                    .iter()
                    .filter_map(serde_wire_field)
                    .collect::<Vec<_>>();
                self.structs.insert(name, Some(fields));
                return;
            }
        }
        self.structs.entry(name).or_insert(None);
    }
}

#[derive(Default)]
struct SelectionVisitor {
    uses_all_or_count: bool,
    uses_explicit_selection: bool,
    selected_fields: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for SelectionVisitor {
    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(path) = call.func.as_ref() {
            let joined = path
                .path
                .segments
                .iter()
                .map(|seg| seg.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if joined.ends_with("Selection::all") || joined.ends_with("Query::count") {
                self.uses_all_or_count = true;
            } else if joined.ends_with("Selection::owned") {
                if let Some(Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(literal),
                    ..
                })) = call.args.first()
                {
                    self.uses_explicit_selection = true;
                    for token in literal.value().split_whitespace() {
                        self.selected_fields.insert(token.to_owned());
                    }
                } else {
                    self.uses_all_or_count = true;
                }
            } else if joined.ends_with("Selection::new") {
                self.uses_explicit_selection = true;
            } else if joined.ends_with("Selection::doc_id") {
                self.uses_explicit_selection = true;
                self.selected_fields.insert("_docID".to_owned());
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let method = call.method.to_string();
        if method == "counted" {
            self.uses_all_or_count = true;
        } else if method == "field" {
            if let Some(Expr::Path(arg_path)) = call.args.first() {
                if let Some(last) = arg_path.path.segments.last() {
                    let ident = last.ident.to_string();
                    let wire = if ident == "DOC_ID" {
                        "_docID".to_owned()
                    } else if ident == "FILED_UNDER_ID" {
                        gents_protocol::session::FILED_UNDER_ID.to_owned()
                    } else {
                        ident.to_ascii_lowercase()
                    };
                    self.selected_fields.insert(wire);
                }
            }
        }
        visit::visit_expr_method_call(self, call);
    }
}

struct ViewImplRecord {
    view_name: String,
    collection_path: Option<String>,
    row_path: String,
    uses_all_or_count: bool,
    uses_explicit_selection: bool,
    selected_fields: BTreeSet<String>,
}

#[derive(Default)]
struct ViewCollector {
    views: Vec<ViewImplRecord>,
}

impl<'ast> Visit<'ast> for ViewCollector {
    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        if cfg_test(&item.attrs) {
            return;
        }
        let is_view = item.trait_.as_ref().is_some_and(|(_, path, _)| {
            path.segments.last().is_some_and(|seg| seg.ident == "View")
        });
        if !is_view {
            return;
        }
        let Some(view_name) = type_path_string(&item.self_ty) else {
            return;
        };
        let mut collection_path = None;
        let mut row_path = None;
        let mut selection = SelectionVisitor::default();
        for impl_item in &item.items {
            match impl_item {
                ImplItem::Type(assoc) if assoc.ident == "Collection" => {
                    collection_path = type_path_string(&assoc.ty);
                }
                ImplItem::Type(assoc) if assoc.ident == "Row" => {
                    row_path = type_path_string(&assoc.ty);
                }
                ImplItem::Fn(func) if func.sig.ident == "query" => {
                    selection.visit_block(&func.block);
                }
                _ => {}
            }
        }
        if let Some(row_path) = row_path {
            self.views.push(ViewImplRecord {
                view_name,
                collection_path,
                row_path,
                uses_all_or_count: selection.uses_all_or_count,
                uses_explicit_selection: selection.uses_explicit_selection,
                selected_fields: selection.selected_fields,
            });
        }
    }
}

fn collect_view_selection_gaps(
    parsed: &[(String, syn::File)],
    schemas: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeMap<String, Vec<String>> {
    let mut inventories: BTreeMap<String, FileInventory> = BTreeMap::new();
    let mut global_structs: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();

    for (relative, syntax) in parsed {
        let mut inv = FileInventory::default();
        inv.visit_file(syntax);
        for manual in &inv.manual_deserialize {
            if let Some(slot) = inv.structs.get_mut(manual) {
                *slot = None;
            }
        }
        for (name, fields) in &inv.structs {
            if let Some(fields) = fields {
                global_structs
                    .entry(name.clone())
                    .or_default()
                    .push((relative.clone(), fields.clone()));
            }
        }
        inventories.insert(relative.clone(), inv);
    }

    let mut gaps = BTreeMap::new();
    for (relative, syntax) in parsed {
        let mut collector = ViewCollector::default();
        collector.visit_file(syntax);
        let inv = &inventories[relative];

        for view in collector.views {
            if !view.uses_explicit_selection || view.uses_all_or_count {
                continue;
            }
            let row_name = view.row_path.rsplit("::").next().unwrap_or(&view.row_path);
            let row_fields: Option<&Vec<String>> = if let Some(local) = inv.structs.get(row_name) {
                local.as_ref()
            } else if let Some(candidates) = global_structs.get(row_name) {
                if view.row_path.contains("gents_protocol::row::") {
                    candidates
                        .iter()
                        .find(|(path, _)| path.starts_with("crates/gents-protocol/src/"))
                        .map(|(_, fields)| fields)
                } else if candidates.len() == 1 {
                    Some(&candidates[0].1)
                } else {
                    None
                }
            } else {
                None
            };
            let Some(row_fields) = row_fields else {
                continue;
            };

            let schema_fields = view.collection_path.as_deref().and_then(|col_path| {
                let segments: Vec<&str> = col_path.split("::").collect();
                let module = segments.len().checked_sub(2).map(|idx| segments[idx])?;
                schemas.get(module).or_else(|| {
                    inv.use_aliases
                        .get(module)
                        .and_then(|target| schemas.get(target))
                })
            });

            let missing = row_fields
                .iter()
                .filter(|wire| {
                    schema_fields.is_none_or(|fields| fields.contains(wire.as_str()))
                        && !view.selected_fields.contains(wire.as_str())
                })
                .cloned()
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                gaps.insert(format!("{relative}::{}", view.view_name), missing);
            }
        }
    }
    gaps
}

#[test]
fn graphql_view_selections_cover_row_fields() {
    let root = repo_root();
    let schemas = load_graphql_schemas();
    assert!(
        !schemas.is_empty(),
        "expected GraphQL schema definitions from gents_protocol::document_query::fields::ALL_COLLECTION_FIELDS"
    );
    let parsed = parse_production(&root, production_sources(&root));
    let gaps = collect_view_selection_gaps(&parsed, &schemas);
    let counts = gaps
        .iter()
        .map(|(key, missing)| (key.clone(), missing.len()))
        .collect::<BTreeMap<_, _>>();
    named_exceptions(
        "graphql_view_selections_cover_row_fields",
        PARTIAL_VIEW_PROJECTIONS,
        &counts,
        "unselected Row schema field(s)",
        "select the missing field(s) in View::query via `.field(...)`, or document the intentional partial projection",
    );
}

#[test]
fn view_selection_guard_catches_missing_row_field() {
    let source = syn::parse_file(
        r#"
        use gents_protocol::document_query::{fields::agent_request as request, Query, Selection};
        use gents_protocol::views::View;
        use serde::Deserialize;

        #[derive(Deserialize)]
        pub struct BrokenRow {
            #[serde(rename = "_docID")]
            pub doc_id: String,
            pub max_turns: Option<i64>,
            #[serde(skip)]
            pub local_only: bool,
        }

        pub struct BrokenView;

        impl View for BrokenView {
            type Collection = request::Doc;
            type Row = BrokenRow;

            fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
                Query::select(Selection::doc_id())
            }
        }

        #[derive(Deserialize)]
        pub struct CompleteRow {
            #[serde(rename = "_docID")]
            pub doc_id: String,
            pub max_turns: Option<i64>,
            #[serde(skip_deserializing)]
            pub derived: String,
        }

        pub struct CompleteView;

        impl View for CompleteView {
            type Collection = request::Doc;
            type Row = CompleteRow;

            fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
                Query::select(
                    Selection::new()
                        .field(request::DOC_ID)
                        .field(request::MAX_TURNS),
                )
            }
        }

        pub struct AllView;

        impl View for AllView {
            type Collection = request::Doc;
            type Row = BrokenRow;

            fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
                Query::select(Selection::all().field(request::DOC_ID))
            }
        }
        "#,
    )
    .expect("parse synthetic views");

    let schemas = BTreeMap::from([(
        "agent_request".to_owned(),
        BTreeSet::from(["_docID".to_owned(), "max_turns".to_owned()]),
    )]);
    let gaps = collect_view_selection_gaps(&[("synthetic.rs".to_owned(), source)], &schemas);
    assert_eq!(
        gaps,
        BTreeMap::from([(
            "synthetic.rs::BrokenView".to_owned(),
            vec!["max_turns".to_owned()]
        )])
    );
}

#[test]
fn agent_request_fields_covers_request_header_view_fields() {
    let selected: BTreeSet<&str> = gents_protocol::row::AGENT_REQUEST_FIELDS
        .split_whitespace()
        .collect();
    for required in [
        "_docID",
        "request_id",
        "purpose",
        "node_did",
        "requester_did",
        "agent_did",
        "session_id",
        "max_total_tokens",
        "max_turns",
        "execution_origin",
        "created_at",
        "deadline",
        "executed_model_name",
        "executed_reasoning_effort",
        "executed_service_tier",
        "executed_inference_profile_id",
        "executed_runtime_generation",
        "request_hop",
        "interrupt_generation",
    ] {
        assert!(
            selected.contains(required),
            "AGENT_REQUEST_FIELDS is missing `{required}`"
        );
    }
}
