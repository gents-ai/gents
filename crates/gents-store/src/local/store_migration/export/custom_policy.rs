use std::collections::BTreeMap;
use std::fmt::Write as _;

use acp::policy_yaml::{generate_policy_id, parse_policy_yaml};
use acp::{Policy, Relation, RelationExpression, Resource, SubjectRestriction};

use crate::local::store_migration::{Result, StoreMigrationError};

const POLICY_COUNTER_SEARCH_MAX: u64 = 4096;

pub(crate) fn policy_to_yaml(policy: &Policy) -> Result<String> {
    render_policy_yaml(policy, false, false)
}

pub(crate) fn find_matching_policy_yaml_and_counter(
    policy: &Policy,
    expected_id: &str,
) -> Result<Option<(String, u64)>> {
    for (explicit_owner_rel, explicit_owner_expr) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let yaml = render_policy_yaml(policy, explicit_owner_rel, explicit_owner_expr)?;
        if let Ok(parsed) = parse_policy_yaml(&yaml) {
            if let Some(counter) = (0..=POLICY_COUNTER_SEARCH_MAX)
                .find(|&counter| generate_policy_id(&parsed, counter) == expected_id)
            {
                return Ok(Some((yaml, counter)));
            }
        }
    }
    Ok(None)
}

fn actor_rels(p: &Policy) -> BTreeMap<&str, &Relation> {
    p.actor
        .as_ref()
        .map(|a| a.relations.iter().map(|r| (r.name.as_str(), r)).collect())
        .unwrap_or_default()
}

fn res_map(p: &Policy) -> BTreeMap<&str, &Resource> {
    p.resources.iter().map(|r| (r.name.as_str(), r)).collect()
}

pub(crate) fn policies_structurally_equal(expected: &Policy, actual: &Policy) -> bool {
    if expected.name != actual.name
        || expected.description != actual.description
        || expected.specification != actual.specification
        || expected.attributes != actual.attributes
    {
        return false;
    }
    if actor_rels(expected) != actor_rels(actual) {
        return false;
    }
    let exp_res = res_map(expected);
    let act_res = res_map(actual);
    if exp_res.len() != act_res.len() {
        return false;
    }
    for (name, er) in exp_res {
        let Some(ar) = act_res.get(name) else {
            return false;
        };
        if er.description != ar.description || er.collection_create != ar.collection_create {
            return false;
        }
        let er_rels: BTreeMap<&str, &Relation> =
            er.relations.iter().map(|r| (r.name.as_str(), r)).collect();
        let ar_rels: BTreeMap<&str, &Relation> =
            ar.relations.iter().map(|r| (r.name.as_str(), r)).collect();
        if er_rels != ar_rels {
            return false;
        }
    }
    true
}

fn render_policy_yaml(
    policy: &Policy,
    explicit_owner_rel: bool,
    explicit_owner_expr: bool,
) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "name: {}", yaml_str(&policy.name)).unwrap();
    if !policy.description.is_empty() {
        writeln!(out, "description: {}", yaml_str(&policy.description)).unwrap();
    }
    let is_defra_spec = !policy.specification.is_none();
    if is_defra_spec {
        writeln!(out, "spec: defra").unwrap();
    }
    if !policy.attributes.is_empty() {
        writeln!(out, "meta:").unwrap();
        for (k, v) in &policy.attributes {
            writeln!(out, "  {}: {}", yaml_str(k), yaml_str(v)).unwrap();
        }
    }
    if let Some(actor) = policy.actor.as_ref().filter(|a| !a.relations.is_empty()) {
        writeln!(out, "actor:").unwrap();
        writeln!(out, "  relations:").unwrap();
        for rel in &actor.relations {
            write_relation(&mut out, "    ", rel)?;
        }
    }
    writeln!(out, "resources:").unwrap();
    for res in &policy.resources {
        writeln!(out, "  - name: {}", yaml_str(&res.name)).unwrap();
        if !res.description.is_empty() {
            writeln!(out, "    description: {}", yaml_str(&res.description)).unwrap();
        }
        if let Some(create) = res.collection_create.as_deref() {
            writeln!(out, "    collection:").unwrap();
            writeln!(out, "      create: {}", yaml_str(create)).unwrap();
        }
        let direct: Vec<&Relation> = res
            .relations
            .iter()
            .filter(|r| r.expression.is_this())
            .filter(|r| {
                explicit_owner_rel
                    || !(r.name == "owner"
                        && r.description.is_empty()
                        && r.manages.is_empty()
                        && r.subject_restriction.is_none())
            })
            .collect();
        if !direct.is_empty() {
            writeln!(out, "    relations:").unwrap();
            for rel in direct {
                write_relation(&mut out, "      ", rel)?;
            }
        }
        let computed: Vec<&Relation> = res
            .relations
            .iter()
            .filter(|r| !r.expression.is_this())
            .collect();
        if !computed.is_empty() {
            writeln!(out, "    permissions:").unwrap();
            for perm in computed {
                writeln!(out, "      - name: {}", yaml_str(&perm.name)).unwrap();
                if !perm.description.is_empty() {
                    writeln!(out, "        doc: {}", yaml_str(&perm.description)).unwrap();
                }
                let expr = render_permission_expr(
                    is_defra_spec,
                    &perm.name,
                    &perm.expression,
                    explicit_owner_expr,
                )?;
                if !expr.is_empty() {
                    writeln!(out, "        expr: {}", yaml_str(&expr)).unwrap();
                }
            }
        }
    }
    Ok(out)
}

fn write_relation(out: &mut String, indent: &str, rel: &Relation) -> Result<()> {
    writeln!(out, "{indent}- name: {}", yaml_str(&rel.name)).unwrap();
    if !rel.description.is_empty() {
        writeln!(out, "{indent}  doc: {}", yaml_str(&rel.description)).unwrap();
    }
    if let Some(restriction) = rel.subject_restriction.as_ref() {
        let mut types = Vec::new();
        collect_restriction_types(&rel.name, restriction, &mut types)?;
        if !types.is_empty() {
            let rendered: Vec<String> = types.iter().map(|t| yaml_str(t)).collect();
            writeln!(out, "{indent}  types: [{}]", rendered.join(", ")).unwrap();
        }
    }
    if !rel.manages.is_empty() {
        let rendered: Vec<String> = rel.manages.iter().map(|m| yaml_str(m)).collect();
        writeln!(out, "{indent}  manages: [{}]", rendered.join(", ")).unwrap();
    }
    Ok(())
}

fn collect_restriction_types(
    relation_name: &str,
    restriction: &SubjectRestriction,
    out: &mut Vec<String>,
) -> Result<()> {
    match restriction {
        SubjectRestriction::Actor => out.push("actor".to_owned()),
        SubjectRestriction::Entity => out.push("actor:individual".to_owned()),
        SubjectRestriction::EntitySet { resource, relation } => {
            if relation.is_empty() {
                out.push(resource.clone());
            } else {
                out.push(format!("{resource}->{relation}"));
            }
        }
        SubjectRestriction::AnyOf(items) => {
            for item in items {
                collect_restriction_types(relation_name, item, out)?;
            }
        }
        other => {
            return Err(StoreMigrationError::CustomCollection {
                collection: "policy".to_owned(),
                reason: format!(
                    "unsupported subject restriction {other:?} on relation {relation_name}"
                ),
            });
        }
    }
    Ok(())
}

fn render_permission_expr(
    is_defra_spec: bool,
    perm_name: &str,
    expr: &RelationExpression,
    explicit_owner_expr: bool,
) -> Result<String> {
    let mut inner = expr;
    if is_defra_spec && perm_name == "read" {
        if let RelationExpression::Union(parts) = inner {
            if parts.len() == 2
                && matches!(
                    &parts[1],
                    RelationExpression::ComputedUserset { relation } if relation == "write"
                )
            {
                inner = &parts[0];
            }
        }
    }
    if !explicit_owner_expr {
        if let RelationExpression::Union(parts) = inner {
            if parts.len() == 2
                && matches!(
                    &parts[0],
                    RelationExpression::ComputedUserset { relation } if relation == "owner"
                )
            {
                inner = &parts[1];
            }
        }
        if matches!(
            inner,
            RelationExpression::ComputedUserset { relation } if relation == "owner"
        ) {
            return Ok(String::new());
        }
    }
    render_expr(inner, true)
}

fn render_expr(expr: &RelationExpression, top_level: bool) -> Result<String> {
    match expr {
        RelationExpression::This => Ok("_this".to_owned()),
        RelationExpression::ComputedUserset { relation } => Ok(relation.clone()),
        RelationExpression::TupleToUserset {
            tuple_relation,
            computed_relation,
        } => Ok(format!("{tuple_relation}->{computed_relation}")),
        RelationExpression::Union(parts) => {
            let rendered = parts
                .iter()
                .map(|p| render_expr(p, false))
                .collect::<Result<Vec<_>>>()?
                .join(" + ");
            Ok(if top_level {
                rendered
            } else {
                format!("({rendered})")
            })
        }
        RelationExpression::Intersection(parts) => {
            let rendered = parts
                .iter()
                .map(|p| render_expr(p, false))
                .collect::<Result<Vec<_>>>()?
                .join(" & ");
            Ok(if top_level {
                rendered
            } else {
                format!("({rendered})")
            })
        }
        RelationExpression::Difference { base, subtract } => {
            let rendered = format!(
                "{} - {}",
                render_expr(base, false)?,
                render_expr(subtract, false)?
            );
            Ok(if top_level {
                rendered
            } else {
                format!("({rendered})")
            })
        }
        other => Err(StoreMigrationError::CustomCollection {
            collection: "policy".to_owned(),
            reason: format!("unsupported policy expression in custom policy: {other}"),
        }),
    }
}

fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}
