use super::support::{cfg_test, named_exceptions, production_site_counts};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use syn::visit::{self, Visit};
use syn::{Block, Expr, ExprCall, ExprMethodCall, ImplItemFn, ItemFn, ItemMod};

const RULE: &str = "a tool's retained capture is read by its creator";

/// Each production function that reads a capture without choosing its creator,
/// with why another creator's row decides nothing there.
#[rustfmt::skip]
const UNATTRIBUTED_READS: &[(&str, usize, &str)] = &[
    ("crates/gents-session/src/file_contents.rs", 2, "reads the exact documents `require_captured_contents` attributed"),
    ("crates/gents-session/src/tool_call/query/inventory_images.rs", 1, "compares one exact projection with the selected entry, whose images are attributed"),
];

/// A selection of a capture collection, typed or in a GraphQL document.
static SELECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\btool_file_(change|content|inventory) (?:as|::)|\bToolFile(Change|Content|Inventory)\(|[^_]\{TOOL_FILE_(CHANGE|CONTENT|INVENTORY)_NAME\}\(",
    )
    .expect("capture selection regex")
});

/// A capture collection given to a call as its name.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#""ToolFile(Change|Content|Inventory)"|\bTOOL_FILE_(CHANGE|CONTENT|INVENTORY)_NAME\b"#,
    )
    .expect("capture name regex")
});

/// The calls that keep a creator's rows of the collection they are given.
const ATTRIBUTES_NAMED: &[&str] = &[
    "retain_rows_owned_by_actor",
    "retain_captured_rows",
    "retain_captured_rows_in_txn",
];

/// The calls that keep a creator's inventory projections.
const ATTRIBUTES_INVENTORY: &[&str] = &["retain_source_projections", "owned_projections"];

fn collections(regex: &Regex, text: &str) -> BTreeSet<String> {
    regex
        .captures_iter(text)
        .filter_map(|found| found.iter().skip(1).flatten().next())
        .map(|name| name.as_str().to_lowercase())
        .collect()
}

/// The collections a function's calls attribute to a creator.
#[derive(Default)]
struct Attributed(BTreeSet<String>);

impl Attributed {
    fn call(&mut self, name: &str, arguments: &impl quote::ToTokens) {
        if ATTRIBUTES_NAMED.contains(&name) {
            let arguments = arguments.to_token_stream().to_string();
            self.0.extend(collections(&NAMED, &arguments));
        } else if ATTRIBUTES_INVENTORY.contains(&name) {
            self.0.insert("inventory".to_owned());
        }
    }
}

impl<'ast> Visit<'ast> for Attributed {
    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        self.call(&call.method.to_string(), &call.args);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(path) = &*call.func {
            if let Some(name) = path.path.segments.last() {
                self.call(&name.ident.to_string(), &call.args);
            }
        }
        visit::visit_expr_call(self, call);
    }
}

#[derive(Default)]
struct Scan {
    sites: usize,
}

impl Scan {
    fn function(&mut self, body: &Block) {
        let text = quote::ToTokens::to_token_stream(body).to_string();
        let mut attributed = Attributed::default();
        attributed.visit_block(body);
        if !collections(&SELECTION, &text).is_subset(&attributed.0) {
            self.sites += 1;
        }
    }
}

impl<'ast> Visit<'ast> for Scan {
    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if !cfg_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        if !cfg_test(&item.attrs) {
            self.function(&item.block);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast ImplItemFn) {
        if !cfg_test(&item.attrs) {
            self.function(&item.block);
        }
    }
}

#[test]
fn retained_captures_are_read_by_their_creator() {
    let sites = production_site_counts(|_, syntax| {
        let mut scan = Scan::default();
        scan.visit_file(syntax);
        scan.sites
    });
    named_exceptions(
        RULE,
        UNATTRIBUTED_READS,
        &sites,
        "function(s) that read a retained capture whoever created it",
        "keep only the rows of the creator that counts (`retain_captured_rows`, `retain_rows_owned_by_actor`) before decoding or counting them",
    );
}

#[test]
fn capture_scan_finds_each_way_of_reading() {
    let syntax = syn::parse_file(
        r##"
        fn typed() { use f::fields::tool_file_change as fields; txn.run(&q); }
        fn raw() { txn.execute("{ ToolFileInventory(filter: {}) { _docID } }"); }
        fn named() { txn.execute(&format!("{{ {TOOL_FILE_CONTENT_NAME}(filter: {f}) {{ _docID }} }}")); }
        fn owned() { let mut r = txn.execute("{ ToolFileChange(filter: {}) { _docID } }"); txn.retain_rows_owned_by_actor(&mut r, "ToolFileChange"); }
        fn mentions() { let keep = retain_captured_rows; txn.execute("{ ToolFileChange(filter: {}) { _docID } }"); }
        fn other() { let mut r = txn.execute("{ ToolFileChange(filter: {}) { _docID } }"); txn.retain_rows_owned_by_actor(&mut r, "ToolFileContent"); }
        fn writes() { txn.execute("mutation { create_ToolFileChange(input: $input) { _docID } }"); txn.execute(&format!("mutation {{ update_{TOOL_FILE_CONTENT_NAME}(docID: $doc) {{ _docID }} }}")); }
        #[cfg(test)]
        fn test() { txn.execute("{ ToolFileChange(filter: {}) { _docID } }"); }
        "##,
    )
    .unwrap();
    let mut scan = Scan::default();
    scan.visit_file(&syntax);
    assert_eq!(scan.sites, 5);
}
