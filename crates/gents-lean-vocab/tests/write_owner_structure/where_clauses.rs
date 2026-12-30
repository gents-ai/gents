use super::support::with_inventory;
use std::collections::BTreeSet;
use syn::visit::{self, Visit};

#[derive(Default)]
struct InlineBoundVisitor {
    sites: usize,
}

impl<'ast> Visit<'ast> for InlineBoundVisitor {
    fn visit_generic_param(&mut self, param: &'ast syn::GenericParam) {
        let inline = match param {
            syn::GenericParam::Type(parameter) => !parameter.bounds.is_empty(),
            syn::GenericParam::Lifetime(parameter) => !parameter.bounds.is_empty(),
            syn::GenericParam::Const(_) => false,
        };
        if inline {
            self.sites += 1;
        }
        visit::visit_generic_param(self, param);
    }
}

fn inline_bound_sites(syntax: &syn::File) -> usize {
    let mut visitor = InlineBoundVisitor::default();
    visitor.visit_file(syntax);
    visitor.sites
}

/// Trait and lifetime bounds go in a where clause, never inline in the generic
/// parameter list, matching DefraDB; this covers tests too.
#[test]
fn trait_bounds_live_in_where_clauses() {
    let violations = with_inventory(|inventory| {
        inventory
            .workspace()
            .iter()
            .filter_map(|file| {
                let sites = inline_bound_sites(file.syntax());
                (sites > 0).then(|| {
                    let relative = file
                        .path
                        .strip_prefix(inventory.root())
                        .expect("source under repo root")
                        .to_string_lossy()
                        .into_owned();
                    format!(
                        "{relative}: {sites} inline generic bounds; move them to a where clause"
                    )
                })
            })
            .collect::<BTreeSet<_>>()
    });
    assert!(
        violations.is_empty(),
        "where-clause rule failed:\n{}",
        violations.into_iter().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn where_clause_fence_counts_inline_bounds_only() {
    for (source, sites) in [
        ("fn f<T: Clone>(t: T) {}", 1),
        ("fn f<'a, 'b: 'a, T>(t: &'b T) {}", 1),
        ("struct S<T: Default = u8>(T);", 1),
        ("impl<T: Send, U: Sync> Tr for S<T, U> {}", 2),
        ("trait Tr { fn f<T: Clone>(t: T); type A<B: Copy>; }", 2),
        ("impl S { fn f<T: Clone>(t: T) {} }", 1),
        ("fn f<T>(t: T) where T: Clone {}", 0),
        ("struct S<T = u8>(T) where T: Default;", 0),
        ("fn f<const N: usize>(t: impl Clone) {}", 0),
        ("fn f<F>(f: F) where F: for<'a> Fn(&'a u8) {}", 0),
        ("fn f() { m!(fn g<T: Clone>(t: T) {}); }", 0),
    ] {
        let syntax = syn::parse_file(source).expect("parse snippet");
        assert_eq!(inline_bound_sites(&syntax), sites, "{source}");
    }
}
