use anyhow::{bail, Result};

mod collections;
mod concepts;
mod indexes;
mod lenses;

pub(super) const PATHS: &[&str] = &[
    "collections",
    "collections policy",
    "collections branchable",
    "collections governed",
    "collections downsample",
    "views",
    "views virtual",
    "views materialized",
    "views refresh",
    "fields",
    "fields types",
    "fields nullability",
    "fields arrays",
    "fields defaults",
    "fields crdt",
    "fields immutable",
    "fields constraints",
    "relationships",
    "relationships one-to-many",
    "relationships one-to-one",
    "relationships named",
    "relationships self",
    "evolution",
    "evolution additive",
    "evolution versions",
    "evolution migrations",
    "indexes",
    "indexes ordered",
    "indexes unique",
    "indexes composite",
    "indexes vector",
    "indexes vector dimensions",
    "indexes vector metrics",
    "indexes vector hnsw",
    "indexes vector flat",
    "indexes vector ivfpq",
    "indexes vector ivfflat",
    "indexes vector ssg",
    "indexes vector diskann",
    "indexes fulltext",
    "indexes encrypted",
    "embeddings",
    "embeddings generation",
    "embeddings indexing",
    "migration workflow",
    "migration authoring",
    "migration authoring rust",
    "migration build",
    "migration contract",
    "migration contract memory",
    "migration contract documents",
    "migration arguments",
    "migration inverse",
    "migration versions",
    "migration verify",
    "migration verify host",
    "migration recovery",
    "batch",
    "collection",
    "collection list",
    "collection get",
    "collection create",
    "collection update",
    "collection materialize",
    "collection empty",
    "collection remove",
    "version",
    "version list",
    "version get",
    "version activate",
    "migration",
    "migration set",
    "view",
    "view list",
    "view create",
];

fn equivalent(left: &str, right: &str) -> bool {
    fn normalize(word: &str) -> &str {
        match word {
            "collection" | "collections" => "collection",
            "view" | "views" => "view",
            "index" | "indexes" => "index",
            "field" | "fields" => "field",
            "relationship" | "relationships" => "relationship",
            "embedding" | "embeddings" => "embedding",
            "version" | "versions" => "version",
            "lens" | "lenses" | "migration" | "migrations" => "migration",
            "evolve" | "evolving" => "evolution",
            other => other,
        }
    }
    normalize(left) == normalize(right)
}

fn suffix_matches(requested: &[String]) -> Vec<Vec<String>> {
    PATHS
        .iter()
        .filter_map(|candidate| {
            let words: Vec<_> = candidate.split_whitespace().map(str::to_owned).collect();
            (words.len() >= requested.len()
                && words[words.len() - requested.len()..]
                    .iter()
                    .zip(requested)
                    .all(|(actual, requested)| equivalent(actual, requested)))
            .then_some(words)
        })
        .collect()
}

pub(super) fn resolve(path: &[String]) -> Option<Vec<String>> {
    if !path.is_empty()
        && path
            .iter()
            .all(|word| matches!(word.to_ascii_lowercase().as_str(), "concepts" | "sdl"))
    {
        return Some(Vec::new());
    }
    if lookup(path).is_ok() {
        return Some(path.to_vec());
    }
    let exact_len: Vec<Vec<String>> = PATHS
        .iter()
        .filter_map(|candidate| {
            let words: Vec<_> = candidate.split_whitespace().map(str::to_owned).collect();
            (words.len() == path.len()
                && words
                    .iter()
                    .zip(path)
                    .all(|(actual, requested)| equivalent(actual, requested)))
            .then_some(words)
        })
        .collect();
    if exact_len.len() == 1 {
        return exact_len.into_iter().next();
    }
    for start in 0..path.len() {
        let matches = suffix_matches(&path[start..]);
        if matches.len() == 1 {
            return matches.into_iter().next();
        }
        if start == 0 && matches.len() > 1 {
            break;
        }
    }
    None
}

pub(super) fn recovery_path(path: &[String]) -> Vec<String> {
    if let Some(path) = resolve(path) {
        return path;
    }
    for depth in (1..path.len()).rev() {
        if depth == 1 && path[0] == "collections" {
            return vec!["collection".to_owned()];
        }
        if let Some(parent) = resolve(&path[..depth]) {
            return parent;
        }
    }
    Vec::new()
}

fn direct_children(parent: &[String]) -> Vec<&'static str> {
    let mut children = Vec::new();
    for candidate in PATHS {
        let words: Vec<_> = candidate.split_whitespace().collect();
        if words.len() == parent.len() + 1
            && words[..parent.len()]
                .iter()
                .zip(parent)
                .all(|(actual, expected)| *actual == expected)
            && !children.contains(&words[parent.len()])
        {
            children.push(words[parent.len()]);
        }
    }
    children
}

pub(super) fn page(path: &[String]) -> Result<&'static str> {
    if let Some(canonical) = resolve(path) {
        return lookup(&canonical);
    }
    let parent = recovery_path(path);
    let mut next = vec!["help".to_owned(), "schema".to_owned()];
    next.extend(parent.iter().cloned());
    let next_json = serde_json::to_string(&next)?;
    if path.first().map(String::as_str) == Some("explain") {
        bail!(
            "schema has no \"explain\" help topic; query plans belong to db query (db argv:[\"help\",\"query\",\"explain\"]). Inspect collection schemas with db argv:[\"schema\",\"collection\",\"get\",NAME], or read schema topics with argv:{next_json}"
        );
    }
    let ambiguous = suffix_matches(path);
    if ambiguous.len() > 1 {
        let options = ambiguous
            .into_iter()
            .map(|words| words.join(" "))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "ambiguous schema help topic; matching topics: {options}. Read available topics with argv:{next_json}"
        );
    }
    if matches!(parent.as_slice(), [word] if word == "collection" || word == "collections") {
        let verbs = direct_children(&["collection".to_owned()]).join(", ");
        let sdl_topics = direct_children(&["collections".to_owned()]).join(", ");
        bail!(
            "unknown schema help topic; valid collection verbs: {verbs}; SDL collection topics: {sdl_topics} (and evolution for schema changes). Read available topics with argv:{next_json}"
        );
    }
    if !parent.is_empty() {
        let children = direct_children(&parent);
        if !children.is_empty() {
            bail!(
                "unknown schema help topic; valid subtopics under {:?}: {}. Read available topics with argv:{next_json}",
                parent.join(" "),
                children.join(", ")
            );
        }
    }
    bail!("unknown or ambiguous schema help topic; read available topics with argv:{next_json}")
}

fn lookup(path: &[String]) -> Result<&'static str> {
    let words: Vec<_> = path.iter().map(String::as_str).collect();
    if let Some(page) = concepts::page(&words)
        .or_else(|| indexes::page(&words))
        .or_else(|| collections::page(&words))
        .or_else(|| lenses::page(&words))
    {
        return Ok(page);
    }
    match words.as_slice() {
        [] => Ok("db schema RESOURCE VERB; inputs go in options. Names for collection/view create come from options.sdl: omit IDs. Other commands that take an ID accept it after the verb or in options.target_id.\ncollection: list, get, create, update, materialize, empty, remove\nversion: list, get, activate\nmigration: set\nview: list, create\nbatch: ordered calls in options.operations\nSDL concepts: help schema collections | fields | relationships | indexes | embeddings | evolution | views. Add subtopics to narrow the help, e.g. [\"help\",\"schema\",\"indexes\",\"vector\",\"hnsw\"]. Each page lists its children.\nCommand inputs: [\"schema\", RESOURCE, VERB, \"--help\"].\nMutations require [\"schema\", RESOURCE, \"preview\", VERB] first; inspect the effect, then use the returned next_call with options.digest. Changed inputs or schemas require a new preview. Reads need neither. Gents-managed schemas evolve through product releases. This subcommand changes definitions, not document permissions."),
        ["batch"] => Ok("batch takes options.operations: 1–64 schema calls. Calls run in order; the first error stops the batch, earlier changes remain, and later calls are not attempted. Nested batches are rejected. Each mutation needs its own preview result. Preview dependent operations after their dependencies commit."),
        ["collection"] => Ok("collection defines stored document fields. list and get inspect definitions; create installs new definitions; update patches existing ones; materialize advances cached documents through registered migrations; empty deletes every document and keeps the definition; remove deletes an empty collection's definition. Use db [\"schema\",\"collection\",VERB,\"--help\"] for inputs. SDL: db help schema collections, db help schema fields, db help schema relationships, db help schema indexes, db help schema embeddings. Changes to existing definitions: db help schema evolution."),
        ["collection", "list"] => Ok("collection list: no ID. Returns the application collection names; options.scope \"all\" adds the collections the runtime manages. Inspect one with collection get NAME."),
        ["collection", "get"] => Ok("collection get NAME: returns DefraDB field types, directives, version and metadata for any app or runtime collection. NAME may instead use target_id. Takes no options (no scope or sdl)."),
        ["collection", "create"] => Ok(r#"collection preview create: options.sdl is GraphQL SDL; collection names come from it, so omit target_id. Example: {"argv":["schema","collection","preview","create"],"options":{"sdl":"type WorkItem { handoff_id: String, title: String }"}}. Inspect the effect, then use next_call to create with options.digest. Scalars include String, Int, Float, Boolean and DateTime. An existing matching definition is a no-op; use collection update to change one."#),
        ["collection", "update"] => Ok(r#"collection preview update NAME: options.patch is an RFC 6902 array using DefraDB's field names and /COLLECTION/... paths. Example: {"argv":["schema","collection","preview","update","WorkItem"],"options":{"patch":[{"op":"add","path":"/WorkItem/Fields/-","value":{"Name":"handoff_id","Kind":"String"}}]}}. For scalar Kind names, use SDL spelling: Boolean, not Bool. Read db help schema fields types. Inspect get before using field indexes, then review the preview and use next_call. DefraDB validates changes and may create a new version. A nullable field addition needs no lens; old rows have no supplied value. options.migration {"lenses":[{"source":LENS}]} carries verified lens workspaces (config source, use migration) that map old rows to the new version; it needs the get-collection, patch-collection and set-migration node permissions. Follow a migration with collection preview materialize NAME and its next_call to advance cached rows. Update writers separately through config; never fabricate historical values."#),
        ["collection", "materialize"] => Ok("collection preview materialize NAME: no options. Review the preview and use next_call to advance cached documents through registered migrations to the active version. This creates no document commits and synthesizes no business values."),
        ["collection", "empty"] => Ok(r#"collection preview empty NAME: no options. The preview's loss counts the documents and lists the indexes whose entries go and the views reading the collection; review it, then use next_call. Every document is deleted from this node with its history; this cannot be undone, issues no replicated delete, and leaves the definition and its versions. Peers keep their own copies. A materialized view keeps its cached rows. A datastore surface entry, page data grant, event source, installed pack or P2P pairing that names the collection keeps working and is listed in loss.still_used_by: those are what will see the data disappear. Gents-managed collections are never emptied here. Needs the truncate-collection node permission, which the schema tool grant carries."#),
        ["collection", "remove"] => Ok(r#"collection preview remove NAME: no options. Removes an empty application collection: every version, its name and its indexes. Empty it first with collection preview empty NAME; the error for a non-empty collection returns that call. Review the preview's loss, then use next_call. A view reading the collection is left without a source, and DefraDB refuses while another collection's field relates to this one: remove that field or collection first. Refused while a datastore surface entry, a page data grant, an event source, an installed pack or a P2P pairing names the collection: the error lists each one with the call that releases it. After removal the name is free: collection create may reuse it and starts with no documents. Local to this node; peers keep their definitions and documents. Needs the patch-collection node permission."#),
        ["version"] => Ok("version inspects published collection definitions. list discovers exact VersionIDs; get inspects one; activate makes one active. Use version VERB --help for inputs."),
        ["version", "list"] => Ok("version list [NAME]: optionally filter by collection name, either after list or in target_id. Includes active and inactive definitions and exact VersionIDs. No options."),
        ["version", "get"] => Ok("version get VERSION_ID: copy an exact VersionID from version list. It may instead use target_id. Returns definition and transform metadata. No options."),
        ["version", "activate"] => Ok("version preview activate VERSION_ID: no options. Review the effect, then use next_call to activate this version and deactivate siblings. Activation is not a data rollback. For a transforming change: patch with /COLLECTION/IsActive=false, register the migration between source and new version, then activate and materialize."),
        ["migration"] => Ok("A migration lens transforms document values between collection versions. Build, test and apply one in-process with config source (kind: \"lens\", use: \"migration\") and db schema collection update options.migration ({\"lenses\":[{\"source\":LENS}]}). Read db help schema migration TOPIC: workflow, authoring, build, contract, arguments, inverse, versions, verify, recovery. External fallback for precompiled WASM modules: schema migration set (db [\"schema\",\"migration\",\"set\",\"--help\"])."),
        ["migration", "set"] => Ok(r#"migration preview set: options.config is DefraDB LensConfig: {"SourceCollectionVersionID":"SOURCE","DestinationCollectionVersionID":"DESTINATION","Lenses":[{"Module":"BASE64_WASM","Arguments":{},"Inverse":false}]}. Omit target_id. Discover exact version IDs with version list. Versions must exist and be adjacent as required by DefraDB. Modules implement the DefraDB lens WASM contract; this tool registers compiled modules, not source code. Inline Module bytes only: Path is rejected because schema access grants no file access. Review the preview and use next_call; DefraDB validates publication. Inspect version get, then activate and materialize. Additive nullable fields usually need no lens."#),
        ["view"] => Ok("view list lists active views and their source collections; view create defines a query-backed collection. Read db help schema views for virtual and materialized views; use db [\"schema\",\"view\",\"create\",\"--help\"] for query and SDL inputs."),
        ["view", "list"] => Ok("view list: no ID, no options. Returns active views with their Name, VersionID, IsMaterialized, and SourceCollection. Inspect full fields and SDL with collection get NAME."),
        ["view", "create"] => Ok("view preview create: options.query is a source selection such as WorkItem { title }; options.sdl declares the target view collection. Omit target_id. Review the preview and use next_call. DefraDB validates the query and schema. Inspect the result with collection get. Views grant no access to source documents. The source must be an application collection. A view that stores a copy (the default materialized view, or a @downsample) is refused when the source, a relation or relation ID the query names, the parent of a @chunk collection, or a view it reads has a @policy; a materialized view then needs @materialized(if: false) (db help schema views virtual), and a @downsample has no such form (db help schema collections downsample). A @policy on the view's own type is refused, a @downsample target's included: it is never enforced."),
        _ => bail!("unknown schema help path"),
    }
}

pub(super) fn effect(words: &[&str]) -> &'static str {
    match words {
        ["collection", "create"] => "Install new collection definitions; matching definitions are retained.",
        ["collection", "update"] => "Patch the collection definition. DefraDB may create and activate a new version; removing or changing fields can affect readers and writers. Existing data values are not backfilled.",
        ["version", "activate"] => "Switch the active version and reindex through registered migrations; this is not a document rollback.",
        ["migration", "set"] => "Register the inline WASM transformation between the specified versions.",
        ["view", "create"] => "Create a view from the source selection and target schema.",
        ["collection", "materialize"] => "Migrate and cache known documents at the active version, without new document commits.",
        ["collection", "empty"] => "Permanently delete every document of this collection on this node, with history and index entries; the definition stays. See loss. This cannot be undone.",
        ["collection", "remove"] => "Permanently remove this empty collection's definition, versions and indexes from this node; the name becomes free. See loss. This cannot be undone.",
        _ => "Inspect the command help.",
    }
}
