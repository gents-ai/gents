use super::*;

pub(super) fn surface_patch(argv: &[String]) -> Result<SelfConfigPatch> {
    let parsed = ParsedArgs::parse(argv)?;
    parse_patch_args(parsed, SelfConfigTarget::DatastoreToolSurface)
}

impl ConfigCommandTool {
    pub(super) async fn datastore(&self, argv: &[String]) -> Result<String> {
        self.ensure_resource("tools")?;
        let preview = argv.first().is_some_and(|arg| arg == "preview");
        let argv = if preview { &argv[1..] } else { argv };
        let verb = argv
            .first()
            .map(String::as_str)
            .context("see [\"help\",\"datastore\"]")?;
        let listing = !preview && (verb == "list" || verb == "get" && argv.len() == 1);
        anyhow::ensure!(
            !listing,
            "surface IDs are listed in an agent's Tools: read {{\"argv\":[\"tools\",\"get\"],\"options\":{{\"agent\":\"AGENT_DID\"}}}}, then [\"datastore\",\"get\",SURFACE_ID] for one of its datastore.datastore_tool_surface_ids"
        );
        let id = required_resource_id(argv.get(1), "SURFACE_ID")?;
        let target = SelfConfigTarget::DatastoreToolSurface;
        if verb == "get" && !preview {
            anyhow::ensure!(argv.len() == 2, "datastore get accepts only SURFACE_ID");
            return self.exact_read(target, id).await;
        }
        anyhow::ensure!(
            matches!(verb, "create" | "edit"),
            "see [\"help\",\"datastore\"]; expected create or edit"
        );
        let mut request = ApplyRequest::new(target, surface_patch(&argv[2..])?);
        let surface_id = id.clone();
        request.resolve_unique = Box::new(move |_| Ok(surface_id.clone()));
        request.allow_create = verb == "create";
        request.require_create = verb == "create";
        let owner = self.node_did.clone();
        request.on_create = Box::new(move |id, doc| {
            doc.insert("surface_id".into(), json!(id));
            doc.insert("node_did".into(), json!(owner));
            Ok(())
        });
        self.patch(
            &self.core,
            if preview { "preview" } else { "edit" },
            request,
        )
        .await
    }
}
