use super::*;
use crate::builtin::self_config::configuration_discovery::{
    discover_configuration_within, DiscoveryLimits, DiscoveryRequest, DiscoveryScope,
    DiscoverySourceKind, DiscoverySourceRoot, DEFAULT_MAX_DISCOVERY_SOURCES,
};

const MAX_SOURCE_PATH_BYTES: usize = 4_096;

struct RequestedSource {
    source_id: String,
    kind: DiscoverySourceKind,
    scope: DiscoveryScope,
    path: String,
}

impl ConfigCommandTool {
    pub(super) async fn discovery(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            !self.tenant_bounded,
            "configuration discovery is forbidden by the tenant tool ceiling"
        );
        self.ensure_resource("tools")?;
        let requested = parse_sources(argv)?;
        let effective = self
            .core
            .read_effective_config(&BTreeSet::new(), false, false)
            .await?;
        let mode = effective
            .pointer("/runtime_effective/effective/file_mode")
            .and_then(Value::as_str)
            .map(gents_documents::FileToolMode::parse)
            .transpose()?
            .unwrap_or_default();
        anyhow::ensure!(
            mode != gents_documents::FileToolMode::Off,
            "configuration discovery requires effective file read permission on the invoking agent"
        );
        let root = effective
            .pointer("/runtime_effective/effective/root")
            .and_then(Value::as_str)
            .context("configuration discovery requires an effective tool root")?;
        let context = crate::native::ToolContext::new(root.into(), false)
            .map(|context| context.for_call(&self.envelope))?;
        let sources = requested
            .into_iter()
            .map(|source| {
                let root = context.resolve_path_allow_create(&source.path)?;
                Ok(DiscoverySourceRoot {
                    source_id: source.source_id,
                    kind: source.kind,
                    scope: source.scope,
                    root,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let root = context.root();
        nuclei::task::spawn_blocking(move || {
            discover_configuration_within(
                &DiscoveryRequest {
                    sources,
                    limits: DiscoveryLimits::default(),
                },
                &root,
            )
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("configuration discovery did not finish: {error}"))?
        .to_model_json_pretty()
        .context("serializing sanitized configuration discovery inventory")
    }
}

fn parse_sources(argv: &[String]) -> Result<Vec<RequestedSource>> {
    anyhow::ensure!(
        argv.first().is_some_and(|value| value == "scan"),
        "use config discovery scan --source SOURCE_ID claude|codex user|project PATH"
    );
    let mut index = 1;
    let mut sources = Vec::new();
    while index < argv.len() {
        anyhow::ensure!(
            argv.get(index).is_some_and(|value| value == "--source")
                && argv.len().saturating_sub(index) >= 5,
            "each discovery source must be --source SOURCE_ID claude|codex user|project PATH"
        );
        let source_id = argv[index + 1].clone();
        anyhow::ensure!(
            !source_id.is_empty()
                && source_id.len() <= 96
                && source_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
            "discovery source ID must contain only ASCII letters, digits, '.', '_', or '-' and be at most 96 bytes"
        );
        let kind = match argv[index + 2].as_str() {
            "claude" => DiscoverySourceKind::Claude,
            "codex" => DiscoverySourceKind::Codex,
            other => anyhow::bail!(
                "unsupported discovery source kind {other:?}; expected claude or codex"
            ),
        };
        let scope = match argv[index + 3].as_str() {
            "user" => DiscoveryScope::User,
            "project" => DiscoveryScope::Project,
            other => anyhow::bail!(
                "unsupported discovery source scope {other:?}; expected user or project"
            ),
        };
        let path = argv[index + 4].clone();
        anyhow::ensure!(
            !path.is_empty() && path.len() <= MAX_SOURCE_PATH_BYTES,
            "discovery source path must be non-empty and at most {MAX_SOURCE_PATH_BYTES} bytes"
        );
        anyhow::ensure!(
            sources.len() < DEFAULT_MAX_DISCOVERY_SOURCES,
            "configuration discovery accepts at most {DEFAULT_MAX_DISCOVERY_SOURCES} explicit sources"
        );
        sources.push(RequestedSource {
            source_id,
            kind,
            scope,
            path,
        });
        index += 5;
    }
    anyhow::ensure!(
        !sources.is_empty(),
        "configuration discovery requires at least one explicit --source"
    );
    Ok(sources)
}
