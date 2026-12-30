use gents_documents::patch::SelfConfigTarget;
use gents_protocol::operations::NextCall;

/// The CLI command line for the call an operation names. `target` is the
/// document the refused call addressed, when the caller knows it; it fills
/// the argument a preview or inspection takes.
pub fn command(next: NextCall, target: Option<&str>) -> String {
    match next {
        NextCall::VerbHelp {
            resource: "context",
            ..
        }
        | NextCall::ResourceHelp {
            resource: "context",
        } => "gents config agent --help".to_owned(),
        NextCall::VerbHelp { resource, .. } | NextCall::ResourceHelp { resource }
            if queried(resource).is_some() =>
        {
            "gents utils data query --help".to_owned()
        }
        NextCall::VerbHelp {
            resource: "mcp-service" | "task" | "trigger" | "schedule",
            verb: "delete",
        } => format!(
            "{} --help",
            prefix(match next {
                NextCall::VerbHelp { resource, .. } => resource,
                _ => unreachable!(),
            })
        ),
        NextCall::VerbHelp { resource, verb } => {
            format!("{} {} --help", prefix(resource), spelling(resource, verb))
        }
        NextCall::ResourceHelp { resource } => format!("{} --help", prefix(resource)),
        NextCall::Inspect { resource } => inspect(resource, target),
        NextCall::List { resource } => list(resource),
        NextCall::Preview { resource, verb } => match preview(resource, verb, target) {
            Some(rendered) => rendered,
            None => command(NextCall::VerbHelp { resource, verb }, target),
        },
        NextCall::Verb {
            resource: "backend",
            verb: "accounts",
        } => "gents accounts list".to_owned(),
        NextCall::Verb {
            resource: "goal",
            verb: "start",
        } => format!(
            "gents automation goal start --session {} --objective <OBJECTIVE>",
            target.unwrap_or("<SESSION_ID>")
        ),
        NextCall::Verb { resource, verb } => {
            format!("{} {}", prefix(resource), spelling(resource, verb))
        }
    }
}

fn prefix(resource: &str) -> String {
    match resource {
        "service" => "gents runtime service".to_owned(),
        "runtime" | "server" => "gents runtime".to_owned(),
        "node" => "gents".to_owned(),
        "request" => "gents utils debug request".to_owned(),
        "session" => "gents sessions".to_owned(),
        "question" => "gents automation question".to_owned(),
        "task" => "gents automation task".to_owned(),
        "goal" => "gents automation goal".to_owned(),
        "mcp-service" => "gents config mcp".to_owned(),
        "collection" => "gents utils data schema".to_owned(),
        resource => format!("gents config {resource}"),
    }
}

fn spelling<'a>(resource: &str, verb: &'a str) -> &'a str {
    match (resource, verb) {
        ("server", "run") => "server",
        ("skill", "update") => "add",
        ("collection", "update") => "apply",
        ("backend", "discover") => "discover-models",
        ("tools" | "agent" | "backend" | "profile", "update") => "set",
        ("backend" | "profile", "create") => "set",
        ("workspace-root", "publish") => "set",
        ("backend" | "profile" | "workspace-root", "remove") => "rm",
        ("request" | "session" | "question" | "task" | "goal", verb) => verb,
        (_, "delete") => "rm",
        (_, verb) => verb,
    }
}

fn preview(resource: &str, verb: &str, target: Option<&str>) -> Option<String> {
    match (resource, verb) {
        ("pack", "install") => Some(format!(
            "gents config pack install {} --preview",
            target.unwrap_or("<ID>")
        )),
        ("pack", "wire") => Some(format!(
            "gents config pack wire {} --agent <AGENT_DID> --preview",
            target.unwrap_or("<ID>")
        )),
        ("skill", "import") => Some(format!(
            "gents config skill import --graphql <GRAPHQL_URL> --node-did <NODE_DID> {} --dry-run",
            target.unwrap_or("<PATH>")
        )),
        _ => None,
    }
}

/// A configuration document no command group shows, read through a query.
fn queried(resource: &str) -> Option<SelfConfigTarget> {
    SelfConfigTarget::from_resource(resource).filter(|target| match target {
        SelfConfigTarget::AgentContext
        | SelfConfigTarget::Compaction
        | SelfConfigTarget::AgentTarget
        | SelfConfigTarget::InferenceSampling
        | SelfConfigTarget::InferenceExecution
        | SelfConfigTarget::InferenceRetryPolicy
        | SelfConfigTarget::EventSource
        | SelfConfigTarget::DatastoreToolSurface
        | SelfConfigTarget::Page => true,
        SelfConfigTarget::Agent
        | SelfConfigTarget::Tools
        | SelfConfigTarget::InferenceProfile
        | SelfConfigTarget::InferenceBackend
        | SelfConfigTarget::ToolServiceRegistry
        | SelfConfigTarget::Task
        | SelfConfigTarget::Schedule
        | SelfConfigTarget::Trigger
        | SelfConfigTarget::Skill => false,
    })
}

fn query_collection(document: SelfConfigTarget, target: Option<&str>) -> String {
    let (collection, id_field) = (document.collection_name(), document.unique_field());
    match target {
        Some(id) => {
            let filter = serde_json::json!({ id_field: { "_eq": id } }).to_string();
            let quoted = shlex::try_quote(&filter).unwrap_or(filter.as_str().into());
            format!(
                "gents utils data query find --collection {collection} --field {id_field} --filter {quoted}"
            )
        }
        None => format!("gents utils data query find --collection {collection} --field {id_field}"),
    }
}

fn inspect(resource: &str, target: Option<&str>) -> String {
    if let Some(document) = queried(resource) {
        return query_collection(document, target);
    }
    let placeholder = match resource {
        "node" => return "gents status".to_owned(),
        "p2p" => return "gents runtime p2p status".to_owned(),
        "pack" => return "gents config pack --help".to_owned(),
        "collection" => {
            return format!(
                "gents utils data query fields --collection {}",
                target.unwrap_or("<COLLECTION>")
            )
        }
        "skill" => {
            return format!(
                "gents config skill show --graphql <GRAPHQL_URL> --skill-id {}",
                target.unwrap_or("<SKILL_ID>")
            )
        }
        "request" => "<REQUEST_ID>",
        "session" => "<SESSION_ID>",
        "agent" => "<AGENT_DID>",
        "question" => "<DOC_ID>",
        "task" => "<TASK_ID>",
        "goal" => {
            return format!(
                "gents automation goal show --session {}",
                target.unwrap_or("<SESSION_ID>")
            )
        }
        _ => "<ID>",
    };
    format!(
        "{} show {}",
        prefix(resource),
        target.unwrap_or(placeholder)
    )
}

fn list(resource: &str) -> String {
    if let Some(document) = queried(resource) {
        return query_collection(document, None);
    }
    match resource {
        "request" | "session" => "gents sessions list".to_owned(),
        "skill" => {
            "gents config skill list --graphql <GRAPHQL_URL> --node-did <NODE_DID>".to_owned()
        }
        "p2p-template" => "gents runtime p2p templates list".to_owned(),
        resource => format!("{} list", prefix(resource)),
    }
}
