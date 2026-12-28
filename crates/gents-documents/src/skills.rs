use std::collections::BTreeSet;

#[cfg(feature = "skill-import")]
pub mod import;
#[cfg(feature = "skill-import")]
pub use import::{
    parse_skill_md, read_skill_file, SkillFileProblem, SkillFileReading, SkillFrontmatter,
};

#[derive(Debug, Clone)]
pub struct Skill {
    pub skill_id: String,
    pub node_did: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub source_directory: Option<String>,
    pub tool_refs: Vec<String>,
    pub covers: Vec<String>,
    pub display_name: Option<String>,
    pub enabled: bool,
}

pub fn effective_skills<'a>(
    skills: &'a [Skill],
    node_did: &str,
    skill_ids: &[String],
) -> Vec<&'a Skill> {
    let selected: BTreeSet<&str> = skill_ids.iter().map(String::as_str).collect();
    skills
        .iter()
        .filter(|skill| {
            skill.node_did == node_did
                && skill.enabled
                && selected.contains(skill.skill_id.as_str())
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct SkillToolCeiling {
    names: BTreeSet<String>,
    mcp_unrestricted: bool,
}

impl SkillToolCeiling {
    pub fn new(names: BTreeSet<String>, mcp_unrestricted: bool) -> Self {
        Self {
            names,
            mcp_unrestricted,
        }
    }

    pub fn allows(&self, tool: &str) -> bool {
        self.mcp_unrestricted || self.names.contains(tool)
    }
}

pub fn skill_tool_ceiling(
    tool_names: impl IntoIterator<Item = String>,
    allowed_mcp_service_ids: &[String],
    mcp_enabled: bool,
) -> SkillToolCeiling {
    let mut names: BTreeSet<String> = tool_names.into_iter().collect();
    names.extend(allowed_mcp_service_ids.iter().cloned());
    let mcp_unrestricted = mcp_enabled && allowed_mcp_service_ids.is_empty();
    SkillToolCeiling::new(names, mcp_unrestricted)
}

pub fn skill_tools<'a>(skill: &'a Skill, ceiling: &SkillToolCeiling) -> Vec<&'a str> {
    skill
        .tool_refs
        .iter()
        .map(String::as_str)
        .filter(|tool| ceiling.allows(tool))
        .collect()
}

pub fn missing_tool_refs<'a>(skill: &'a Skill, ceiling: &SkillToolCeiling) -> Vec<&'a str> {
    skill
        .tool_refs
        .iter()
        .map(String::as_str)
        .filter(|tool| !ceiling.allows(tool))
        .collect()
}

pub fn skill_label(skill: &Skill) -> &str {
    if let Some(display_name) = skill
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return display_name;
    }
    if skill.name.trim().is_empty() {
        skill.skill_id.as_str()
    } else {
        skill.name.as_str()
    }
}

pub fn skill_short_name(skill_id: &str) -> &str {
    match skill_id.split_once("::") {
        Some((_, name)) if !name.is_empty() => name,
        _ => skill_id,
    }
}

pub fn render_skill_catalog(skills: &[Skill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let mut out = String::from(
        "## Skills\n\nLoad a matching skill with `load_skill` when entering an unfamiliar area \
         or authoring/debugging a resource you have not loaded this session; use tool `help` for \
         current arguments.\n",
    );
    for skill in skills {
        out.push_str(&format!(
            "\n- {}: {}",
            skill_label(skill),
            skill.description
        ));
    }
    Some(out)
}

pub fn render_activated_skill(skill: &Skill, ceiling: &SkillToolCeiling) -> String {
    let mut out = format!("Skill: {}\n\n", skill_label(skill));
    if let Some(directory) = &skill.source_directory {
        out.push_str(&format!(
            "Source directory: {}. Resolve supporting-file paths relative to this directory, not the working directory. This location grants no file or execution permissions; use your existing tools and report unavailable paths.\n\n",
            serde_json::to_string(directory).expect("serialize skill directory")
        ));
    }
    out.push_str(&skill.instructions);
    let missing = missing_tool_refs(skill, ceiling);
    if !missing.is_empty() {
        out.push_str(&format!(
            "\n\nNote: this skill references tools that are not available to this agent \
             and cannot be used: {}.",
            missing.join(", ")
        ));
    }
    out
}

fn normalize_skill_key(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_sep = false;
    for ch in value.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if matches!(ch, '-' | '_' | '/' | ' ' | '\t') || ch.is_whitespace() {
            if !out.is_empty() && !prev_sep {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn unique_skill_match<F>(skills: &[Skill], predicate: F) -> Option<&Skill>
where
    F: Fn(&Skill) -> bool,
{
    let mut matches = skills.iter().filter(|skill| predicate(skill));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

pub fn find_skill<'a>(skills: &'a [Skill], needle: &str) -> Option<&'a Skill> {
    let needle = needle.trim();
    if needle.is_empty() {
        return None;
    }
    let display_name = |skill: &Skill| {
        skill
            .display_name
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    skills
        .iter()
        .find(|skill| {
            skill.name == needle || skill.skill_id == needle || display_name(skill) == needle
        })
        .or_else(|| {
            unique_skill_match(skills, |skill| {
                skill.name.eq_ignore_ascii_case(needle)
                    || skill.skill_id.eq_ignore_ascii_case(needle)
                    || display_name(skill).eq_ignore_ascii_case(needle)
            })
        })
        .or_else(|| unique_skill_match(skills, |skill| skill_short_name(&skill.skill_id) == needle))
        .or_else(|| {
            unique_skill_match(skills, |skill| {
                skill_short_name(&skill.skill_id).eq_ignore_ascii_case(needle)
            })
        })
        .or_else(|| {
            let norm = normalize_skill_key(needle);
            if norm.is_empty() {
                return None;
            }
            unique_skill_match(skills, |skill| {
                normalize_skill_key(&skill.name) == norm
                    || normalize_skill_key(&skill.skill_id) == norm
                    || normalize_skill_key(&display_name(skill)) == norm
            })
            .or_else(|| {
                unique_skill_match(skills, |skill| {
                    normalize_skill_key(skill_short_name(&skill.skill_id)) == norm
                })
            })
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSlashSkillSelection {
    pub selected_skill_ids: Vec<String>,
    pub prompt: String,
}

pub fn prompt_slash_skill_selection(prompt: &str) -> PromptSlashSkillSelection {
    let mut selected = Vec::new();
    let mut body_lines = Vec::new();
    let mut saw_selector = false;

    let mut lines = prompt.lines();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() && !saw_selector {
            continue;
        }

        let Some(selector) = leading_slash_skill_selector(line) else {
            if !saw_selector {
                return PromptSlashSkillSelection {
                    selected_skill_ids: Vec::new(),
                    prompt: prompt.to_string(),
                };
            }
            body_lines.push(line.to_string());
            body_lines.extend(lines.map(ToOwned::to_owned));
            break;
        };

        if !selected
            .iter()
            .any(|existing| existing == &selector.skill_id)
        {
            selected.push(selector.skill_id);
        }
        if !selector.remainder.is_empty() {
            body_lines.push(selector.remainder);
        }
        saw_selector = true;
    }

    if !saw_selector {
        return PromptSlashSkillSelection {
            selected_skill_ids: Vec::new(),
            prompt: prompt.to_string(),
        };
    }

    PromptSlashSkillSelection {
        selected_skill_ids: selected,
        prompt: body_lines.join("\n"),
    }
}

/// A prompt with any `/skill` selection resolved: the text to send and the
/// input that carries the selected skills.
pub fn content_and_input_with_prompt_selected_skill_ids(
    input: Option<gents_protocol::request_input::RequestInput>,
    content: &str,
) -> (String, gents_protocol::request_input::RequestInput) {
    let selection = prompt_slash_skill_selection(content);
    let mut input = input.unwrap_or_default();
    for id in selection.selected_skill_ids {
        if !input.selected_skill_ids.contains(&id) {
            input.selected_skill_ids.push(id);
        }
    }
    (selection.prompt, input)
}

pub fn selected_skill_ids_from_prompt_slash_commands(prompt: &str) -> Vec<String> {
    prompt_slash_skill_selection(prompt).selected_skill_ids
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SlashSkillSelector {
    skill_id: String,
    remainder: String,
}

fn split_leading_skill_token(input: &str) -> Option<(&str, &str)> {
    let end = input
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':')))
        .unwrap_or(input.len());
    if input[end..].starts_with('/') {
        return None;
    }
    let token = input[..end].trim_end_matches(':');
    if token.is_empty() || token.starts_with(':') {
        return None;
    }
    Some((token, &input[token.len()..]))
}

fn leading_slash_skill_selector(line: &str) -> Option<SlashSkillSelector> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    let (command, after_command) = split_leading_skill_token(rest)?;

    if command.eq_ignore_ascii_case("skill") {
        let remainder = after_command.trim_start();
        return parse_skill_command_argument(remainder);
    }

    if is_reserved_client_slash_command(command) {
        return None;
    }

    Some(SlashSkillSelector {
        skill_id: command.to_string(),
        remainder: after_command.trim_start().to_string(),
    })
}

fn parse_skill_command_argument(input: &str) -> Option<SlashSkillSelector> {
    let (skill_id, remainder) = split_leading_skill_token(input)?;
    Some(SlashSkillSelector {
        skill_id: skill_id.to_string(),
        remainder: remainder.trim_start().to_string(),
    })
}

fn is_reserved_client_slash_command(command: &str) -> bool {
    matches!(
        command.to_ascii_lowercase().as_str(),
        "agent"
            | "apps"
            | "approve"
            | "btw"
            | "clean"
            | "clear"
            | "compact"
            | "copy"
            | "debug-config"
            | "debug-m-drop"
            | "debug-m-update"
            | "diff"
            | "exit"
            | "experimental"
            | "feedback"
            | "fork"
            | "goal"
            | "hooks"
            | "ide"
            | "init"
            | "keymap"
            | "logout"
            | "mcp"
            | "memories"
            | "mention"
            | "model"
            | "new"
            | "permissions"
            | "personality"
            | "pet"
            | "pets"
            | "plan"
            | "plugins"
            | "ps"
            | "quit"
            | "raw"
            | "realtime"
            | "rename"
            | "resume"
            | "review"
            | "rollout"
            | "sandbox-add-read-dir"
            | "settings"
            | "setup-default-sandbox"
            | "side"
            | "skills"
            | "status"
            | "statusline"
            | "stop"
            | "agents"
            | "test-approval"
            | "theme"
            | "title"
            | "vim"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(id: &str, node_did: &str, tool_refs: &[&str]) -> Skill {
        Skill {
            skill_id: id.to_string(),
            node_did: node_did.to_string(),
            name: format!("{id}-name"),
            description: format!("{id}-desc"),
            instructions: format!("{id}-instructions"),
            source_directory: None,
            tool_refs: tool_refs.iter().map(|s| s.to_string()).collect(),
            covers: Vec::new(),
            display_name: None,
            enabled: true,
        }
    }

    fn ceiling(tools: &[&str]) -> SkillToolCeiling {
        SkillToolCeiling::new(tools.iter().map(|s| s.to_string()).collect(), false)
    }

    #[test]
    fn source_directory_informs_references_without_granting_tools() {
        let mut imported = skill("review", "did:p", &["read", "bash"]);
        let ceiling = ceiling(&["read"]);
        let before = skill_tools(&imported, &ceiling)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        imported.source_directory = Some("/skills/code review".into());
        assert_eq!(skill_tools(&imported, &ceiling), before);
        let rendered = render_activated_skill(&imported, &ceiling);
        assert!(rendered.contains("/skills/code review"));
        assert!(rendered.contains("relative to this directory"));
        assert!(rendered.contains(&imported.instructions));
        assert_eq!(missing_tool_refs(&imported, &ceiling), vec!["bash"]);
    }

    #[test]
    fn a_short_name_drops_only_the_namespace() {
        assert_eq!(skill_short_name("gents::pages"), "pages");
        assert_eq!(skill_short_name("acme::web::fetch"), "web::fetch");
        assert_eq!(skill_short_name("commit"), "commit");
        assert_eq!(skill_short_name("gents::"), "gents::");
    }

    #[test]
    fn find_skill_matches_short_ids_and_normalized_slugs() {
        let skills = vec![Skill {
            skill_id: "gents::living-knowledge".into(),
            node_did: "did:node".into(),
            name: "Living knowledge".into(),
            description: "Knowledge base".into(),
            instructions: "Use it.".into(),
            source_directory: None,
            tool_refs: Vec::new(),
            covers: Vec::new(),
            display_name: Some("Living Knowledge".into()),
            enabled: true,
        }];
        for query in [
            "gents::living-knowledge",
            "living-knowledge",
            "Living knowledge",
            "living_knowledge",
            "LIVING  KNOWLEDGE",
        ] {
            let found = find_skill(&skills, query).unwrap_or_else(|| panic!("match {query:?}"));
            assert_eq!(found.skill_id, "gents::living-knowledge");
        }
        assert!(find_skill(&skills, "   ").is_none());
        assert!(find_skill(&skills, "unknown-skill").is_none());

        let shadowed = vec![
            Skill {
                skill_id: "acme::review".into(),
                node_did: "did:node".into(),
                name: "Acme review".into(),
                description: "Namespaced review".into(),
                instructions: "Acme".into(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: Vec::new(),
                display_name: None,
                enabled: true,
            },
            Skill {
                skill_id: "review".into(),
                node_did: "did:node".into(),
                name: "review".into(),
                description: "Exact review".into(),
                instructions: "Exact".into(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: Vec::new(),
                display_name: None,
                enabled: true,
            },
        ];
        assert_eq!(
            find_skill(&shadowed, "review").map(|skill| skill.skill_id.as_str()),
            Some("review")
        );
        assert_eq!(
            find_skill(&shadowed, "acme::review").map(|skill| skill.skill_id.as_str()),
            Some("acme::review")
        );

        let ambiguous = vec![
            Skill {
                skill_id: "acme::review".into(),
                node_did: "did:node".into(),
                name: "Acme review".into(),
                description: "Acme".into(),
                instructions: "Acme".into(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: Vec::new(),
                display_name: None,
                enabled: true,
            },
            Skill {
                skill_id: "beta::review".into(),
                node_did: "did:node".into(),
                name: "Beta review".into(),
                description: "Beta".into(),
                instructions: "Beta".into(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: Vec::new(),
                display_name: None,
                enabled: true,
            },
        ];
        assert!(find_skill(&ambiguous, "review").is_none());
        assert_eq!(
            find_skill(&ambiguous, "beta::review").map(|skill| skill.skill_id.as_str()),
            Some("beta::review")
        );
    }

    #[test]
    fn leading_slash_commands_select_skills_and_strip_control_syntax() {
        let selection = prompt_slash_skill_selection(
            "\n/vuln-scan /work --focus parser\n/triage\nRun the task.",
        );
        assert_eq!(selection.selected_skill_ids, vec!["vuln-scan", "triage"]);
        assert_eq!(selection.prompt, "/work --focus parser\nRun the task.");

        assert!(
            selected_skill_ids_from_prompt_slash_commands("Run /vuln-scan as plain text",)
                .is_empty()
        );
        assert!(
            selected_skill_ids_from_prompt_slash_commands("/work/entry.c is an absolute path",)
                .is_empty()
        );

        let explicit = prompt_slash_skill_selection("/skill review inspect the diff");
        assert_eq!(explicit.selected_skill_ids, vec!["review"]);
        assert_eq!(explicit.prompt, "inspect the diff");

        let namespaced = prompt_slash_skill_selection("/gents::pages build a tracker");
        assert_eq!(namespaced.selected_skill_ids, vec!["gents::pages"]);
        assert_eq!(namespaced.prompt, "build a tracker");

        let explicit_namespaced =
            prompt_slash_skill_selection("/skill gents::plugins add pricing rule");
        assert_eq!(
            explicit_namespaced.selected_skill_ids,
            vec!["gents::plugins"]
        );
        assert_eq!(explicit_namespaced.prompt, "add pricing rule");

        let codex_command = prompt_slash_skill_selection("/review inspect the diff");
        assert!(codex_command.selected_skill_ids.is_empty());
        assert_eq!(codex_command.prompt, "/review inspect the diff");

        let trailing_colon_reserved = prompt_slash_skill_selection("/review: inspect the diff");
        assert!(trailing_colon_reserved.selected_skill_ids.is_empty());
        assert_eq!(trailing_colon_reserved.prompt, "/review: inspect the diff");

        let leading_colon = prompt_slash_skill_selection("/:pages inspect");
        assert!(leading_colon.selected_skill_ids.is_empty());
        assert_eq!(leading_colon.prompt, "/:pages inspect");

        let mount_path = prompt_slash_skill_selection("/data:/data is the mount");
        assert!(mount_path.selected_skill_ids.is_empty());
        assert_eq!(mount_path.prompt, "/data:/data is the mount");

        let windows_path = prompt_slash_skill_selection("/c:/Users/x inspect");
        assert!(windows_path.selected_skill_ids.is_empty());
        assert_eq!(windows_path.prompt, "/c:/Users/x inspect");
    }
}
