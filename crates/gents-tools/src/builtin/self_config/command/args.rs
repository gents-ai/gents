use super::*;

pub(super) fn parse_limit(parsed: &ParsedArgs) -> Result<usize> {
    let limit = parsed
        .one("limit")?
        .map(str::parse::<usize>)
        .transpose()
        .context("--limit must be a positive integer")?
        .unwrap_or(20);
    anyhow::ensure!(limit >= 1, "--limit must be a positive integer");
    Ok(limit)
}

pub(super) fn extract_agent_target(argv: &[String]) -> Result<(Option<String>, Vec<String>)> {
    let mut agent_did = None;
    let mut rest = Vec::with_capacity(argv.len());
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        let value = if arg == "--agent" {
            index += 1;
            Some(
                argv.get(index)
                    .filter(|value| !value.starts_with("--"))
                    .context("--agent requires a AGENT_DID")?
                    .clone(),
            )
        } else {
            arg.strip_prefix("--agent=").map(ToOwned::to_owned)
        };
        if let Some(value) = value {
            anyhow::ensure!(
                !value.trim().is_empty(),
                "--agent requires a non-empty AGENT_DID"
            );
            anyhow::ensure!(
                agent_did.replace(value).is_none(),
                "--agent may be supplied once"
            );
        } else {
            rest.push(arg.clone());
        }
        index += 1;
    }
    Ok((agent_did, rest))
}

/// `--shared acknowledge` (or `options.shared = "acknowledge"`): accept an
/// edit to a Context or Tools that more than one agent selects. Anything else
/// is refused here rather than silently treated as an acknowledgement.
pub(super) fn extract_shared(argv: &[String]) -> Result<(bool, Vec<String>)> {
    extract_keyword(
        argv,
        "shared",
        "acknowledge",
        "; it is the acknowledgement that a shared Context or Tools is edited for every agent that selects it",
    )
}

pub(super) fn extract_current_session(argv: &[String]) -> Result<(bool, Vec<String>)> {
    extract_keyword(
        argv,
        "session",
        "current",
        ", the session this call runs in; to target any other session set session_id_template to its ID",
    )
}

fn extract_keyword(
    argv: &[String],
    flag: &str,
    keyword: &str,
    meaning: &str,
) -> Result<(bool, Vec<String>)> {
    let spaced = format!("--{flag}");
    let inline = format!("--{flag}=");
    let mut given = false;
    let mut rest = Vec::with_capacity(argv.len());
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        let value = if *arg == spaced {
            index += 1;
            Some(
                argv.get(index)
                    .filter(|value| !value.starts_with("--"))
                    .with_context(|| format!("{spaced} requires the value \"{keyword}\""))?
                    .as_str(),
            )
        } else {
            arg.strip_prefix(&inline)
        };
        if let Some(value) = value {
            anyhow::ensure!(
                value == keyword,
                "{spaced} accepts only \"{keyword}\"{meaning}"
            );
            anyhow::ensure!(!given, "{spaced} may be supplied once");
            given = true;
        } else {
            rest.push(arg.clone());
        }
        index += 1;
    }
    Ok((given, rest))
}

pub(super) fn extract_allow_drop(argv: &[String]) -> Result<(BTreeSet<String>, Vec<String>)> {
    let mut groups = BTreeSet::new();
    let mut rest = Vec::with_capacity(argv.len());
    let mut index = 0;
    while index < argv.len() {
        if argv[index] == "--allow-drop" {
            index += 1;
            let value = argv
                .get(index)
                .filter(|value| !value.starts_with("--"))
                .context("--allow-drop requires a Tools group name")?;
            let names: Vec<String> = if value.starts_with('[') {
                serde_json::from_str(value).context("allow-drop must name Tools groups")?
            } else {
                value
                    .split(',')
                    .map(|name| name.trim().to_owned())
                    .collect()
            };
            for name in names {
                anyhow::ensure!(
                    SelfConfigTarget::Tools
                        .writable_fields()
                        .contains(&name.as_str()),
                    "allow-drop names unknown Tools group {name:?}; see [\"help\",\"tools\"]"
                );
                groups.insert(name);
            }
        } else {
            rest.push(argv[index].clone());
        }
        index += 1;
    }
    Ok((groups, rest))
}

pub(super) fn parse_patch(argv: &[String], target: SelfConfigTarget) -> Result<SelfConfigPatch> {
    parse_patch_args(ParsedArgs::parse(argv)?, target)
}

pub(super) fn parse_patch_args(
    parsed: ParsedArgs,
    target: SelfConfigTarget,
) -> Result<SelfConfigPatch> {
    let patch = parse_patch_entries(parsed)?;
    gents_documents::patch::ensure_admissible(target, &patch)?;
    Ok(patch)
}

pub(super) fn parse_patch_entries(parsed: ParsedArgs) -> Result<SelfConfigPatch> {
    anyhow::ensure!(
        parsed.positionals.is_empty(),
        "unexpected positional argument {:?}; use top-level set for fields or clear for optional field names",
        parsed.positionals[0]
    );
    anyhow::ensure!(
        parsed.switches.is_empty(),
        "unexpected switch; use top-level set for fields or clear for optional field names"
    );
    for name in parsed.options.keys() {
        anyhow::ensure!(
            matches!(name.as_str(), "set" | "clear"),
            "unknown patch option --{name}; put fields in top-level set or clear, not options"
        );
    }
    let mut seen = BTreeSet::new();
    let mut patch = Vec::new();
    for assignment in parsed.options.get("set").into_iter().flatten() {
        let (field, raw) = assignment
            .split_once('=')
            .context("--set must be FIELD=JSON; strings need JSON quotes")?;
        anyhow::ensure!(!field.is_empty(), "--set field must not be empty");
        anyhow::ensure!(
            seen.insert(field.to_owned()),
            "field {field:?} was supplied more than once"
        );
        let value = serde_json::from_str(raw).with_context(|| {
            format!("invalid JSON value for field {field:?}; strings need JSON quotes")
        })?;
        patch.push((field.to_owned(), Some(value)));
    }
    for field in parsed.options.get("clear").into_iter().flatten() {
        anyhow::ensure!(
            seen.insert(field.to_owned()),
            "field {field:?} was supplied more than once"
        );
        patch.push((field.to_owned(), None));
    }
    anyhow::ensure!(
        !patch.is_empty(),
        "empty patch; use top-level set for fields or clear for optional field names"
    );
    Ok(patch)
}

#[derive(Default)]
pub(super) struct ParsedArgs {
    pub(super) positionals: Vec<String>,
    pub(super) options: BTreeMap<String, Vec<String>>,
    pub(super) switches: BTreeSet<String>,
}

impl ParsedArgs {
    pub(super) fn parse(argv: &[String]) -> Result<Self> {
        Self::parse_allowed(argv, &[], None)
    }

    pub(super) fn parse_allowed(
        argv: &[String],
        switches: &[&str],
        allowed_options: Option<(&[&str], &str)>,
    ) -> Result<Self> {
        let mut parsed = Self::default();
        let mut index = 0;
        while index < argv.len() {
            let arg = &argv[index];
            if let Some(raw) = arg.strip_prefix("--") {
                if raw.is_empty() {
                    bail!("empty option name");
                }
                if switches.contains(&raw) {
                    anyhow::ensure!(
                        parsed.switches.insert(raw.into()),
                        "--{raw} may be supplied once"
                    );
                    index += 1;
                    continue;
                }
                let (name, inline) = raw
                    .split_once('=')
                    .map_or((raw, None), |(name, value)| (name, Some(value)));
                if let Some((allowed, usage)) = allowed_options {
                    anyhow::ensure!(allowed.contains(&name), "{usage}");
                }
                let value = match inline {
                    Some(value) => value.to_owned(),
                    None => {
                        index += 1;
                        argv.get(index)
                            .filter(|value| !value.starts_with("--"))
                            .cloned()
                            .with_context(|| format!("--{name} requires a value"))?
                    }
                };
                parsed
                    .options
                    .entry(name.to_owned())
                    .or_default()
                    .push(value);
            } else {
                parsed.positionals.push(arg.clone());
            }
            index += 1;
        }
        Ok(parsed)
    }

    pub(super) fn one(&self, name: &str) -> Result<Option<&str>> {
        let Some(values) = self.options.get(name) else {
            return Ok(None);
        };
        anyhow::ensure!(values.len() == 1, "--{name} may be supplied once");
        Ok(values.first().map(String::as_str))
    }

    pub(super) fn reject_mutation_flags(&self) -> Result<()> {
        anyhow::ensure!(
            self.positionals.is_empty(),
            "list command accepts no positional arguments"
        );
        anyhow::ensure!(
            self.switches.is_empty(),
            "read command received a write-only switch"
        );
        for name in self.options.keys() {
            anyhow::ensure!(
                matches!(name.as_str(), "limit" | "cursor"),
                "unknown read option --{name}"
            );
        }
        Ok(())
    }
}
