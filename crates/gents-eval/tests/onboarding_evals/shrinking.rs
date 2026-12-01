use std::collections::{BTreeMap, BTreeSet};

pub(super) type Found = BTreeMap<String, BTreeSet<String>>;

pub(super) struct Open {
    pub(super) list: &'static str,
    pub(super) file: &'static str,
    pub(super) rule: &'static str,
    pub(super) cases: &'static [(&'static str, usize)],
}

impl Open {
    pub(super) fn assert_only_shrinks(&self, found: &Found) {
        let Self {
            list,
            file,
            rule,
            cases,
        } = self;
        let mut open = BTreeMap::new();
        for (case, count) in *cases {
            assert!(
                open.insert((*case).to_owned(), *count).is_none(),
                "{list} lists {case} twice"
            );
        }
        let added: Vec<String> = found
            .iter()
            .filter(|(case, details)| details.len() > open.get(*case).copied().unwrap_or(0))
            .flat_map(|(case, details)| {
                details
                    .iter()
                    .map(move |detail| format!("  {case}: {detail}"))
            })
            .collect();
        assert!(
            added.is_empty(),
            "{rule}; these cases break that more often than {list} in {file} allows, so change them:\n{}",
            added.join("\n")
        );
        let shrunk: BTreeMap<String, usize> = open
            .iter()
            .map(|(case, count)| {
                let now = found.get(case).map_or(0, BTreeSet::len);
                (case.clone(), now.min(*count))
            })
            .filter(|(_, count)| *count > 0)
            .collect();
        assert!(
            shrunk == open,
            "{rule}; cases break that less often than {list} says, and it only shrinks, so replace it in {file} with:\n\n{}",
            render(list, &shrunk)
        );
    }
}

fn render(list: &str, open: &BTreeMap<String, usize>) -> String {
    let lines: Vec<String> = open
        .iter()
        .map(|(case, count)| format!("    ({case:?}, {count}),"))
        .collect();
    if lines.is_empty() {
        format!("#[rustfmt::skip]\nconst {list}: &[(&str, usize)] = &[];")
    } else {
        format!(
            "#[rustfmt::skip]\nconst {list}: &[(&str, usize)] = &[\n{}\n];",
            lines.join("\n")
        )
    }
}
