use super::support::{cfg_test, macro_expressions, named_exceptions, production_site_counts};
use proc_macro2::{TokenStream, TokenTree};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use syn::visit::{self, Visit};
use syn::{
    Expr, ExprCall, ExprMethodCall, ImplItemFn, Item, ItemConst, ItemFn, ItemImpl, ItemMod, Stmt,
    UseTree,
};

const RULE: &str = "session rows are selected by the session they are filed under";

/// Each production place that selects by a row's own text alone, with why the
/// text decides nothing there.
#[rustfmt::skip]
const TEXT_SELECTIONS: &[(&str, usize, &str)] = &[
    ("crates/gents-cli/src/commands/pack/scenario.rs", 1, "reads a trial's own home, which no other User shares"),
    ("crates/gents-cli/src/commands/pack/scenario/fan_in.rs", 8, "reads a trial's own home, which no other User shares"),
    ("crates/gents-cli/src/commands/pack/scenario/provenance.rs", 3, "every row must carry commits signed by the expected Agent"),
    ("crates/gents-cli/src/commands/pack/scenario/results.rs", 1, "reads a trial's own home, which no other User shares"),
    ("crates/gents-cli/src/commands/pack/scenario/stages.rs", 4, "reads a trial's own home, which no other User shares"),
    ("crates/gents-desktop-bridge/src/snapshot/session/request_context.rs", 1, "narrows the filed compaction view it is given to one page"),
    ("crates/gents-eval/src/runner/cluster/oracle.rs", 1, "reads a trial's own home, which no other User shares"),
    ("crates/gents-eval/src/runner/embedded/executor/install/expired_request.rs", 1, "reads a trial's own home, which no other User shares"),
    ("crates/gents-eval/src/runner/embedded/executor/submit.rs", 1, "reads a trial's own home, which no other User shares"),
    ("crates/gents-eval/src/runner/embedded/observe.rs", 4, "reads a trial's own home, which no other User shares"),
    ("crates/gents-eval/src/runner/embedded/transcript_fetch.rs", 9, "reads a trial's own home, which no other User shares"),
    ("crates/gents-observe/src/observe/run_timeline_fetch/context_loaders.rs", 1, "scopes the AgentSession itself"),
    ("crates/gents-session/src/request/interrupt/backlog.rs", 2, "narrows a node-wide operator backlog stop across sessions; each stop settles one row by _docID"),
    ("crates/gents-session/src/session/origin.rs", 8, "scopes the AgentSession itself"),
    ("crates/gents-session/src/session/output/reconstruct.rs", 1, "its scope is the filed session scope"),
    ("crates/gents-session/src/views/reductions.rs", 1, "narrows the filed session scope it is given"),
    ("crates/gents-store/src/config_client/session_children.rs", 1, "scopes the AgentSession itself"),
    ("crates/gents-toolcalls/src/background/completion/notification_delivery.rs", 1, "narrows `call_of_parent`, which is filed under the parent's session"),
    ("crates/gents-tools/src/native/session_history/investigation.rs", 1, "its reader keeps only the children the session's Agent created"),
];

/// The text fields a row's author writes, which name a session, a request, a
/// Goal, a fire or a cause without proving the row belongs to it. A field
/// starting `CAUSED_BY_` is one too.
const TEXT_FIELDS: [&str; 7] = [
    "SESSION_ID",
    "SESSION_DOC_ID",
    "REQUEST_ID",
    "REQUEST_DOC_ID",
    "GOAL_ID",
    "FIRE_KEY",
    "RETRY_KEY",
];

fn text_field(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    TEXT_FIELDS.contains(&name.as_str()) || name.starts_with("CAUSED_BY_")
}

/// The field modules of the collections whose schema has `filed_under`.
static FILED_MODULES: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    gents_protocol::document_query::fields::ALL_COLLECTION_FIELDS
        .iter()
        .filter(|(_, fields)| fields.contains(&"_filed_underID"))
        .map(|(module, _)| *module)
        .collect()
});

/// The start of a GraphQL selection or update of a filed collection, or of
/// one named at run time.
static SELECTION: LazyLock<Regex> = LazyLock::new(|| {
    let names = FILED_MODULES
        .iter()
        .map(|module| {
            module
                .split('_')
                .map(|word| word[..1].to_uppercase() + &word[1..])
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(
        r"(?:\b(?:update_|delete_)?(?:{names})|\{{\w*collection\w*\}})\("
    ))
    .expect("selection regex")
});

/// A filter on a text field, or on a field named at run time.
static TEXT_FILTER: LazyLock<Regex> = LazyLock::new(|| {
    let names = TEXT_FIELDS.map(str::to_ascii_lowercase).join("|");
    Regex::new(&format!(
        r"(?:\b(?:{names}|caused_by_\w+)|\{{\w*field\w*\}}): *\{{\{{? *_(?:eq|in|like)\b"
    ))
    .expect("text filter regex")
});

/// An argument naming one document.
static EXACT_DOCUMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bdocID: *["$]|\b_docID: *\{\{? *_eq\b"#).expect("exact document regex")
});

/// A typed filter naming one document.
static EXACT_FILTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Filter::eq\((?:\w+::)*DOC_ID,").expect("exact filter regex"));

/// The length of what an already opened bracket holds.
fn enclosed(text: &str, open: u8, close: u8) -> usize {
    let mut depth = 1;
    for (index, byte) in text.bytes().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
        }
        if depth == 0 {
            return index;
        }
    }
    text.len()
}

/// Whether text constrains the filed session, or selects it for its reader to
/// compare.
fn names_filed_session(text: &str) -> bool {
    text.to_ascii_lowercase().contains("filed") || text.contains("session_scope(")
}

/// Whether a function keeps only the rows its transaction's actor owns, which
/// that actor filed itself.
fn keeps_owned_rows(body: &str) -> bool {
    [
        ".documents_owned_by_actor(",
        ".first_owned_rows(",
        ".retain_rows_owned_by_actor(",
        "own_requests(",
    ]
    .iter()
    .any(|owner| body.contains(owner))
}

/// Whether a literal is part of a filter another literal selects with.
fn filter_fragment(text: &str) -> bool {
    static CALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\w}] *\(").expect("selection call regex"));
    TEXT_FILTER.is_match(text)
        && !CALL.is_match(text)
        && !EXACT_DOCUMENT.is_match(text)
        && !names_filed_session(text)
}

/// Whether a method chain builds a query from its own `Query::select`.
fn selects(call: &ExprMethodCall) -> bool {
    let mut root = call.receiver.as_ref();
    while let Expr::MethodCall(inner) = root {
        root = &inner.receiver;
    }
    matches!(root, Expr::Call(select) if compact(&select.func).ends_with("Query::select"))
}

/// Selections by text alone in a GraphQL document. One of an exact document
/// is no selection by its text.
fn raw_selections(text: &str) -> usize {
    SELECTION
        .find_iter(text)
        .filter(|found| {
            let rest = &text[found.end()..];
            let (arguments, rest) = rest.split_at(enclosed(rest, b'(', b')'));
            let selection = rest
                .find('{')
                .map(|start| &rest[start + 1..])
                .map_or("", |rest| &rest[..enclosed(rest, b'{', b'}')]);
            TEXT_FILTER.is_match(arguments)
                && !EXACT_DOCUMENT.is_match(arguments)
                && !names_filed_session(arguments)
                && !names_filed_session(selection)
        })
        .count()
}

fn compact(tokens: impl quote::ToTokens) -> String {
    tokens
        .to_token_stream()
        .to_string()
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect()
}

/// Counts selections of filed collections by text: GraphQL documents, typed
/// filters over [`TEXT_FIELDS`] and calls of the text scope filter, whose own
/// query chain, or statement when it builds none, names no filed session. A
/// statement that narrows a query its function built is judged with that
/// function.
#[derive(Default)]
struct Scan {
    sites: usize,
    aliases: Vec<BTreeMap<String, String>>,
    filed: Vec<bool>,
    function_filed: bool,
    function_owned: bool,
    /// Whether the function selects a filed collection in a document of its
    /// own, which its filter fragments then narrow.
    function_selects: bool,
    in_macro: bool,
    /// The receiver a judged query chain continues with.
    chained: Option<*const ExprMethodCall>,
    /// Whether each enclosing block names the documents its view reads.
    exact_view: Vec<bool>,
}

impl Scan {
    fn aliases_of<'a>(items: impl Iterator<Item = &'a Item>) -> BTreeMap<String, String> {
        fn collect(tree: &UseTree, output: &mut BTreeMap<String, String>) {
            match tree {
                UseTree::Path(path) => collect(&path.tree, output),
                UseTree::Group(group) => {
                    group.items.iter().for_each(|tree| collect(tree, output));
                }
                UseTree::Name(name) => {
                    output.insert(name.ident.to_string(), name.ident.to_string());
                }
                UseTree::Rename(rename) => {
                    output.insert(rename.rename.to_string(), rename.ident.to_string());
                }
                UseTree::Glob(_) => {}
            }
        }
        let mut output = BTreeMap::new();
        for item in items {
            if let Item::Use(item) = item {
                collect(&item.tree, &mut output);
            }
        }
        output
    }

    fn scoped(&mut self, filed: bool, visit: impl FnOnce(&mut Self)) {
        self.filed.push(filed);
        visit(self);
        self.filed.pop();
    }

    fn function(&mut self, body: &syn::Block, visit: impl FnOnce(&mut Self)) {
        let text = compact(body);
        let outer = (
            std::mem::replace(&mut self.function_filed, names_filed_session(&text)),
            std::mem::replace(&mut self.function_owned, keeps_owned_rows(&text)),
            std::mem::replace(&mut self.function_selects, SELECTION.is_match(&text)),
        );
        visit(self);
        (
            self.function_filed,
            self.function_owned,
            self.function_selects,
        ) = outer;
    }

    fn unfiled(&self) -> bool {
        self.filed.last() != Some(&true) && !self.function_owned
    }

    fn literal(&mut self, text: &str) {
        if self.function_owned {
            return;
        }
        self.sites += raw_selections(text);
        if self.function_selects && !self.function_filed && filter_fragment(text) {
            self.sites += 1;
        }
    }

    /// Whether a filter's field is a text field of a filed collection. A
    /// module this file does not name counts as one.
    fn selects_text(&self, field: &Expr) -> bool {
        let Expr::Path(field) = field else {
            return false;
        };
        let segments = &field.path.segments;
        let Some(constant) = segments.last() else {
            return false;
        };
        if !text_field(&constant.ident.to_string()) {
            return false;
        }
        let Some(module) = segments
            .iter()
            .rev()
            .nth(1)
            .map(|part| part.ident.to_string())
        else {
            return true;
        };
        let module = self
            .aliases
            .iter()
            .rev()
            .find_map(|names| names.get(&module))
            .cloned()
            .unwrap_or(module);
        FILED_MODULES.contains(module.as_str())
            || !gents_protocol::document_query::fields::ALL_COLLECTION_FIELDS
                .iter()
                .any(|(known, _)| *known == module)
    }

    fn literals(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.literals(group.stream()),
                TokenTree::Literal(literal) => {
                    if let syn::Lit::Str(text) = syn::Lit::new(literal) {
                        self.literal(&text.value());
                    }
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Scan {
    fn visit_file(&mut self, file: &'ast syn::File) {
        self.aliases.push(Self::aliases_of(file.items.iter()));
        visit::visit_file(self, file);
        self.aliases.pop();
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if !cfg_test(&item.attrs) {
            let items = item.content.iter().flat_map(|(_, items)| items);
            self.aliases.push(Self::aliases_of(items));
            visit::visit_item_mod(self, item);
            self.aliases.pop();
        }
    }

    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_impl(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        if !cfg_test(&item.attrs) {
            self.function(&item.block, |scan| visit::visit_item_fn(scan, item));
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast ImplItemFn) {
        if !cfg_test(&item.attrs) {
            self.function(&item.block, |scan| visit::visit_impl_item_fn(scan, item));
        }
    }

    fn visit_item_const(&mut self, item: &'ast ItemConst) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_const(self, item);
        }
    }

    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let items = block.stmts.iter().filter_map(|stmt| match stmt {
            Stmt::Item(item) => Some(item),
            _ => None,
        });
        self.aliases.push(Self::aliases_of(items));
        self.exact_view
            .push(compact(block).contains(".document_ids=Some("));
        visit::visit_block(self, block);
        self.exact_view.pop();
        self.aliases.pop();
    }

    /// A view over every session of a reader, which only the documents it
    /// names can scope.
    fn visit_expr_struct(&mut self, value: &'ast syn::ExprStruct) {
        if compact(&value.path).ends_with("Scope::Origin") && self.exact_view.last() != Some(&true)
        {
            self.sites += 1;
        }
        visit::visit_expr_struct(self, value);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        let narrows = matches!(stmt, Stmt::Expr(Expr::Assign(assign), _)
            if compact(&assign.right).starts_with(&format!("{}.", compact(&assign.left))));
        let text = compact(stmt);
        let filed = names_filed_session(&text)
            || EXACT_FILTER.is_match(&text)
            || narrows && self.function_filed;
        self.scoped(filed, |scan| visit::visit_stmt(scan, stmt));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let filed = names_filed_session(&compact(&arm.body));
        self.scoped(filed, |scan| visit::visit_arm(scan, arm));
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(function) = call.func.as_ref() {
            let mut names = function.path.segments.iter().rev();
            let name = names.next().map(|part| part.ident.to_string());
            let owner = names.next().map(|part| part.ident.to_string());
            match (owner.as_deref(), name.as_deref()) {
                (Some("Filter"), Some(kind @ ("eq" | "any_of" | "is_null"))) => {
                    let names_none = kind == "is_null"
                        || call.args.iter().nth(1).is_some_and(|value| {
                            matches!(value, Expr::Lit(literal)
                                if matches!(&literal.lit, syn::Lit::Str(text) if text.value().is_empty()))
                        });
                    let absent = names_none
                        && !call
                            .args
                            .first()
                            .is_some_and(|field| compact(field).ends_with("SESSION_ID"));
                    if call
                        .args
                        .first()
                        .is_some_and(|field| self.selects_text(field))
                        && !absent
                        && self.unfiled()
                    {
                        self.sites += 1;
                    }
                }
                (_, Some("session_scope_filter")) if self.unfiled() => self.sites += 1,
                _ => {}
            }
        }
        visit::visit_expr_call(self, call);
    }

    /// A hook's query, `Query::select("Collection", ..).eq("field", ..)`, which
    /// its function compares with the filed session.
    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let named = |value: Option<&Expr>| match value {
            Some(Expr::Lit(literal)) => match &literal.lit {
                syn::Lit::Str(text) => Some(text.value()),
                _ => None,
            },
            _ => None,
        };
        if call.method == "eq" || call.method == "any_of" {
            let mut root = call.receiver.as_ref();
            while let Expr::MethodCall(inner) = root {
                root = &inner.receiver;
            }
            let collection = match root {
                Expr::Call(select) if compact(&select.func).ends_with("Query::select") => {
                    named(select.args.first())
                }
                _ => None,
            };
            if collection.is_some_and(|name| SELECTION.is_match(&format!("{name}(")))
                && named(call.args.first()).is_some_and(|field| text_field(&field))
                && self.unfiled()
            {
                self.sites += 1;
            }
        }
        let judged = self.chained.take() == Some(std::ptr::from_ref(call));
        if let Expr::MethodCall(receiver) = call.receiver.as_ref() {
            self.chained = Some(std::ptr::from_ref(receiver));
        }
        if judged || !selects(call) {
            visit::visit_expr_method_call(self, call);
        } else {
            let text = compact(call);
            let filed = names_filed_session(&text) || EXACT_FILTER.is_match(&text);
            self.scoped(filed, |scan| visit::visit_expr_method_call(scan, call));
        }
    }

    fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
        if !self.in_macro {
            self.literal(&text.value());
        }
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        if !self.in_macro {
            self.literals(invocation.tokens.clone());
        }
        let mut expressions = Vec::new();
        macro_expressions(invocation.tokens.clone(), &mut expressions, &mut Vec::new());
        let outer = std::mem::replace(&mut self.in_macro, true);
        for expression in expressions {
            self.visit_expr(&expression);
        }
        self.in_macro = outer;
    }
}

#[test]
fn session_rows_are_selected_by_the_session_they_are_filed_under() {
    let sites = production_site_counts(|_, syntax| {
        let mut scan = Scan::default();
        scan.visit_file(syntax);
        scan.sites
    });
    named_exceptions(
        RULE,
        TEXT_SELECTIONS,
        &sites,
        "selection(s) of a filed collection by session or request text alone",
        "the text is its author's; add `filed_under_session` or use `session_scope` (raw documents: `filed_under_filter` or `filed_session_scope_filter`), and list only a read whose text decides nothing",
    );
}

#[test]
fn filed_session_scan_finds_each_way_of_selecting_by_text() {
    let syntax = syn::parse_file(
        r##"
        use gents_protocol::document_query::fields::agent_message;
        fn typed() {
            let a = { use f::fields::agent_tool_call as fields; Query::select(x).filter(Filter::eq(fields::SESSION_ID, s)) };
            let b = Query::select(x).filter(Filter::any_of(agent_message::REQUEST_DOC_ID, d)).render();
            let c = Query::select(x).filter(Filter::eq(agent_message::SESSION_ID, s)).filter(filed_under_session(n, s));
            let d = Query::select(x).filter(session_scope(n, s, r)).filter(Filter::eq(agent_message::REQUEST_DOC_ID, d));
            let e = { use f::fields::agent_session as fields; Query::select(x).filter(Filter::eq(fields::SESSION_ID, s)) };
            let f = Query::select(x).filter(Filter::eq(agent_message::DOC_ID, d));
            let g = match key { Key::Text => Filter::eq(agent_message::SESSION_ID, s), Key::Filed => filed_under_session(n, s) };
            run!(Filter::eq(inherited::SESSION_ID, s));
            let h = Filter::eq(agent_message::REQUEST_DOC_ID, "");
            let o = Query::select(x).filter(Filter::is_null(agent_message::SESSION_ID));
            let p = Query::select(x).filter(Filter::eq(agent_message::SESSION_ID, ""));
            let q = Query::select(x).filter(Filter::is_null(agent_message::SESSION_ID)).filter(filed_under_session(n, s));
            let r = Query::select(x).filter(Filter::is_null(agent_message::REQUEST_DOC_ID));
            let n = QuerySet::new()
                .plain(&Query::select(x).filter(Filter::eq(agent_message::SESSION_ID, s)).filter(filed_under_session(n, s)))
                .plain(&Query::select(x).filter(Filter::eq(agent_output_segment::SESSION_ID, s)).limit(1));
        }
        fn narrowed() {
            let mut query = Query::select(x).filter(filed_under_session(n, s));
            query = query.filter(Filter::any_of(agent_message::REQUEST_DOC_ID, d));
        }
        fn widened() {
            let mut query = Query::select(x);
            query = query.filter(Filter::any_of(agent_message::REQUEST_DOC_ID, d));
        }
        fn raw() {
            let scope = session_scope_filter(n, s, r);
            txn.execute("{ AgentMessage(filter: { session_id: { _eq: \"s\" } }) { _docID } }");
            txn.execute(&format!("{{ a: AgentToolCall(filter: {{ request_doc_id: {{ _in: [{list}] }} }}) {{ _docID }} }}"));
            txn.execute(&format!("mutation {{ update_AgentToolCall(filter: {{ session_id: {{ _eq: \"{s}\" }} }}, input: {{}}) {{ _docID }} }}"));
            txn.execute(&format!("{{ {collection}(filter: {{ request_doc_id: {{ _eq: \"{d}\" }} }}) {{ _docID }} }}"));
            txn.execute(&format!("{{ AgentMessage(filter: {{ {filed_under}, session_id: {{ _eq: \"{s}\" }} }}) {{ _docID }} }}"));
            txn.execute(&format!("{{ AgentMessage(docID: \"{d}\") {{ session_id }} AgentSession(filter: {{ session_id: {{ _eq: \"{s}\" }} }}) {{ _docID }} }}"));
            txn.execute(&format!("{{ AgentRequest(filter: {{ session_id: {{ _in: [{list}] }} }}) {{ {FILED_UNDER_SELECTION} }} }}"));
            txn.execute(&format!("{{ AgentToolCall(filter: {{ _docID: {{ _eq: \"{d}\" }}, session_id: {{ _eq: \"{s}\" }} }}) {{ _docID }} }}"));
            txn.execute("mutation { create_AgentMessage(input: { session_id: \"s\" }) { _docID } }");
        }
        fn causes() {
            txn.execute("{ AgentRequest(filter: { caused_by_trigger_id: { _eq: \"t\" } }) { _docID } }");
            txn.execute("{ TriggerFire(filter: { fire_key: { _eq: \"k\" } }) { _docID } }");
            let i = Query::select(x).filter(Filter::eq(agent_message::REQUEST_ID, d));
            let m = Query::select(x).filter(Filter::eq(agent_message::DOC_ID, d)).filter(Filter::eq(agent_message::REQUEST_ID, r));
        }
        fn views() {
            let named = |id| {
                let mut view = SegmentRows::new(Scope::Origin { node_did, requester_did });
                view.document_ids = Some(vec![id]);
                view
            };
            let unnamed = |id| {
                let mut view = SegmentRows::new(Scope::Origin { node_did, requester_did });
                view.request_doc_ids = Some(vec![id]);
                view
            };
        }
        fn fragment() {
            let filter = format!("retry_key: {{ _eq: \"{key}\" }}");
            txn.execute(&format!("{{ AgentRequest(filter: {{ {filter} }}) {{ _docID }} }}"));
            txn.execute(&format!("{{ AgentRequest(filter: {{ {field}: {{ _eq: \"{key}\" }} }}) {{ _docID }} }}"));
        }
        fn owned() {
            let mut rows = txn.execute("{ TriggerFire(filter: { fire_key: { _eq: \"k\" } }) { _docID } }");
            txn.retain_rows_owned_by_actor(&mut rows, "TriggerFire");
        }
        fn hook() {
            let j = Query::select("Goal", FIELDS).eq("node_did", n).eq("session_id", s);
            let k = Query::select("Goal", format!("{FILED_UNDER_ID}")).eq("session_id", s);
            let l = Query::select("AgentSession", FIELDS).eq("session_id", s);
        }
        #[cfg(test)]
        fn test() { txn.execute("{ AgentMessage(filter: { session_id: { _eq: \"s\" } }) { _docID } }"); }
        "##,
    )
    .unwrap();
    let mut scan = Scan::default();
    scan.visit_file(&syntax);
    assert_eq!(scan.sites, 20);
}

/// Selections of the `filed_under` relation itself: a document literal, or a
/// typed `nested` selection of it. A filter on the relation is neither.
#[derive(Default)]
struct RelationSelections(usize);

impl RelationSelections {
    fn literal(&mut self, text: &str) {
        static OPENING: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bfiled_under\s*\{").expect("relation selection regex"));
        self.0 += OPENING.find_iter(text).count();
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Literal(literal) => {
                    if let Ok(text) = syn::parse_str::<syn::LitStr>(&literal.to_string()) {
                        self.literal(&text.value());
                    }
                }
                TokenTree::Ident(_) | TokenTree::Punct(_) => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for RelationSelections {
    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

    fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
        self.literal(&text.value());
    }

    fn visit_macro(&mut self, invocation: &'ast syn::Macro) {
        self.tokens(invocation.tokens.clone());
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        if call.method == "nested"
            && call.args.first().is_some_and(|field| {
                let field = compact(field);
                field == "\"filed_under\"" || field.ends_with("FILED_UNDER")
            })
        {
            self.0 += 1;
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn relation_selections(syntax: &syn::File) -> usize {
    let mut selections = RelationSelections::default();
    selections.visit_file(syntax);
    selections.0
}

/// A relation selection makes DefraDB read every AgentSession for each query,
/// whatever the query returns.
#[test]
fn filed_sessions_are_read_by_document_not_through_the_relation() {
    let sites = production_site_counts(|_, syntax| relation_selections(syntax));
    named_exceptions(
        "filed sessions are read by document",
        &[],
        &sites,
        "selection(s) of the filed_under relation",
        "select `gents_protocol::session::FILED_SESSION_REF`, which gents-store answers as `filed_under`",
    );
}

#[test]
fn relation_selection_scan_finds_selections_and_not_filters() {
    let syntax = syn::parse_file(
        r##"
        /// Answered as `filed_under { node_did }`.
        fn documents() {
            let a = "{ AgentRequest { filed_under { node_did } } }";
            let b = format!("{{ AgentRequest {{ filed_under {{ node_did }} }} }}");
            let c = Selection::new().nested("filed_under", session);
            let d = "{ AgentRequest(filter: {filed_under: {node_did: {_eq: $v0}}}) { _docID } }";
            let e = "filed_under_ref: _filed_underID";
        }
        "##,
    )
    .expect("fixture source");
    assert_eq!(relation_selections(&syntax), 3);
}
