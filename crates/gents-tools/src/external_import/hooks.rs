//! Session-end auto-sync hook installer for Claude Code, Codex CLI, and Grok CLI.
//!
//! Installs lightweight, idempotent hooks that run `gents import sync --source <source>`
//! when an external agent session finishes, while preserving every existing user
//! setting and refusing symlinks or conflicting non-Gents hooks unless forced.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value as JsonValue};

use super::adapters::is_symlink;
use super::types::{ExternalImportError, ExternalSource, ImportRoots};

const HOOK_MARKER: &str = "import sync --source ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookAction {
    Install,
    Remove,
    Status,
}

#[derive(Debug, Clone)]
pub struct HookConfig {
    pub gents_bin: String,
    pub home: Option<PathBuf>,
    pub force: bool,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            gents_bin: "gents".to_owned(),
            home: None,
            force: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HookStatusEntry {
    pub source: ExternalSource,
    pub supported: bool,
    pub config_path: Option<PathBuf>,
    pub installed: bool,
    pub action_taken: &'static str,
    pub detail: String,
}

pub fn manage_hooks(
    action: HookAction,
    sources: &[ExternalSource],
    roots: &ImportRoots,
    config: &HookConfig,
) -> Result<Vec<HookStatusEntry>, ExternalImportError> {
    let mut results = Vec::with_capacity(sources.len());
    for &source in sources {
        let entry = match source {
            ExternalSource::Claude => manage_claude_hook(action, roots, config)?,
            ExternalSource::Codex => manage_codex_hook(action, roots, config)?,
            ExternalSource::Grok => manage_grok_hook(action, roots, config)?,
            ExternalSource::Agy => HookStatusEntry {
                source,
                supported: false,
                config_path: roots.agy_dir.clone(),
                installed: false,
                action_taken: "unsupported",
                detail: "Antigravity CLI does not expose a session-end hook; run `gents import sync --source agy` or schedule it".to_owned(),
            },
            ExternalSource::Omp => HookStatusEntry {
                source,
                supported: false,
                config_path: roots.omp_dir.clone(),
                installed: false,
                action_taken: "unsupported",
                detail: "Oh My Pi session hooks are TypeScript extensions; run `gents import sync --source omp` or schedule it".to_owned(),
            },
        };
        results.push(entry);
    }
    Ok(results)
}

fn build_shell_command(source: ExternalSource, config: &HookConfig) -> String {
    let mut cmd = format!(
        "{} import sync --source {}",
        shell_quote(&config.gents_bin),
        source.as_str()
    );
    if let Some(home) = config.home.as_deref() {
        cmd.push_str(" --home ");
        cmd.push_str(&shell_quote(&home.to_string_lossy()));
    }
    cmd.push_str(" >/dev/null 2>&1 &");
    cmd
}

fn build_argv(source: ExternalSource, config: &HookConfig) -> Vec<String> {
    let mut argv = vec![
        config.gents_bin.clone(),
        "import".to_owned(),
        "sync".to_owned(),
        "--source".to_owned(),
        source.as_str().to_owned(),
    ];
    if let Some(home) = config.home.as_deref() {
        argv.push("--home".to_owned());
        argv.push(home.to_string_lossy().into_owned());
    }
    argv
}

fn is_our_hook_command(cmd: &str, source: ExternalSource) -> bool {
    cmd.contains(&format!("{HOOK_MARKER}{}", source.as_str()))
}

fn manage_claude_hook(
    action: HookAction,
    roots: &ImportRoots,
    config: &HookConfig,
) -> Result<HookStatusEntry, ExternalImportError> {
    let Some(claude_dir) = roots.claude_dir.as_deref() else {
        return Ok(missing_root_entry(ExternalSource::Claude));
    };
    let settings_path = claude_dir.join("settings.json");
    reject_symlink(&settings_path)?;

    let mut root: JsonValue = if settings_path.exists() {
        let raw = fs::read_to_string(&settings_path)
            .map_err(|e| ExternalImportError::failed(&e.into()))?;
        serde_json::from_str(&raw).map_err(|e| {
            ExternalImportError::refused(format!(
                "refusing to edit malformed JSON at {}: {e}",
                settings_path.display()
            ))
        })?
    } else {
        json!({})
    };

    let installed = claude_has_our_hook(&root);
    if action == HookAction::Status {
        return Ok(HookStatusEntry {
            source: ExternalSource::Claude,
            supported: true,
            config_path: Some(settings_path),
            installed,
            action_taken: "status",
            detail: if installed {
                "SessionEnd hook installed".to_owned()
            } else {
                "not installed".to_owned()
            },
        });
    }

    let root_obj = root.as_object_mut().ok_or_else(|| {
        ExternalImportError::refused(format!(
            "{} must contain a JSON object",
            settings_path.display()
        ))
    })?;

    match action {
        HookAction::Install => {
            let cmd = build_shell_command(ExternalSource::Claude, config);
            let hooks_obj = root_obj
                .entry("hooks")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| {
                    ExternalImportError::refused("Claude settings.json `hooks` must be an object")
                })?;
            let session_end = hooks_obj
                .entry("SessionEnd")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| {
                    ExternalImportError::refused(
                        "Claude settings.json `hooks.SessionEnd` must be an array",
                    )
                })?;
            session_end.retain(|entry| !claude_entry_is_ours(entry));
            session_end.push(json!({
                "matcher": "",
                "hooks": [
                    {
                        "type": "command",
                        "command": cmd,
                        "async": true
                    }
                ]
            }));
            atomic_write(
                &settings_path,
                &format!("{}\n", serde_json::to_string_pretty(&root).unwrap()),
            )?;
            Ok(HookStatusEntry {
                source: ExternalSource::Claude,
                supported: true,
                config_path: Some(settings_path),
                installed: true,
                action_taken: if installed { "updated" } else { "installed" },
                detail: format!("SessionEnd hook -> {cmd}"),
            })
        }
        HookAction::Remove => {
            if !installed {
                return Ok(HookStatusEntry {
                    source: ExternalSource::Claude,
                    supported: true,
                    config_path: Some(settings_path),
                    installed: false,
                    action_taken: "unchanged",
                    detail: "no Gents SessionEnd hook found".to_owned(),
                });
            }
            if let Some(session_end) = root_obj
                .get_mut("hooks")
                .and_then(JsonValue::as_object_mut)
                .and_then(|h| h.get_mut("SessionEnd"))
                .and_then(JsonValue::as_array_mut)
            {
                session_end.retain(|entry| !claude_entry_is_ours(entry));
            }
            atomic_write(
                &settings_path,
                &format!("{}\n", serde_json::to_string_pretty(&root).unwrap()),
            )?;
            Ok(HookStatusEntry {
                source: ExternalSource::Claude,
                supported: true,
                config_path: Some(settings_path),
                installed: false,
                action_taken: "removed",
                detail: "removed Gents SessionEnd hook".to_owned(),
            })
        }
        HookAction::Status => unreachable!(),
    }
}

fn claude_has_our_hook(root: &JsonValue) -> bool {
    root.pointer("/hooks/SessionEnd")
        .and_then(JsonValue::as_array)
        .is_some_and(|entries| entries.iter().any(claude_entry_is_ours))
}

fn claude_entry_is_ours(entry: &JsonValue) -> bool {
    entry
        .get("hooks")
        .and_then(JsonValue::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|hook| {
                hook.get("command")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|cmd| is_our_hook_command(cmd, ExternalSource::Claude))
            })
        })
}

fn manage_codex_hook(
    action: HookAction,
    roots: &ImportRoots,
    config: &HookConfig,
) -> Result<HookStatusEntry, ExternalImportError> {
    let Some(codex_dir) = roots.codex_dir.as_deref() else {
        return Ok(missing_root_entry(ExternalSource::Codex));
    };
    let config_path = codex_dir.join("config.toml");
    reject_symlink(&config_path)?;

    let mut doc: toml::Table = if config_path.exists() {
        let raw =
            fs::read_to_string(&config_path).map_err(|e| ExternalImportError::failed(&e.into()))?;
        toml::from_str(&raw).map_err(|e| {
            ExternalImportError::refused(format!(
                "refusing to edit malformed TOML at {}: {e}",
                config_path.display()
            ))
        })?
    } else {
        toml::Table::new()
    };

    let existing_notify = doc.get("notify").cloned();
    let installed = existing_notify.as_ref().is_some_and(codex_notify_is_ours);
    let foreign_notify = existing_notify.is_some() && !installed;

    if action == HookAction::Status {
        return Ok(HookStatusEntry {
            source: ExternalSource::Codex,
            supported: true,
            config_path: Some(config_path),
            installed,
            action_taken: "status",
            detail: if installed {
                "Codex notify hook installed".to_owned()
            } else if foreign_notify {
                "another non-Gents `notify` command is already configured".to_owned()
            } else {
                "not installed".to_owned()
            },
        });
    }

    match action {
        HookAction::Install => {
            if foreign_notify && !config.force {
                return Err(ExternalImportError::refused(format!(
                    "{} already sets a non-Gents `notify` command; pass --force to replace it",
                    config_path.display()
                )));
            }
            let argv = build_argv(ExternalSource::Codex, config);
            let toml_argv: Vec<toml::Value> =
                argv.iter().cloned().map(toml::Value::String).collect();
            doc.insert("notify".to_owned(), toml::Value::Array(toml_argv));
            let rendered =
                toml::to_string_pretty(&doc).map_err(|e| ExternalImportError::failed(&e.into()))?;
            atomic_write(&config_path, &rendered)?;
            Ok(HookStatusEntry {
                source: ExternalSource::Codex,
                supported: true,
                config_path: Some(config_path),
                installed: true,
                action_taken: if installed { "updated" } else { "installed" },
                detail: format!("notify = {:?}", argv),
            })
        }
        HookAction::Remove => {
            if !installed {
                return Ok(HookStatusEntry {
                    source: ExternalSource::Codex,
                    supported: true,
                    config_path: Some(config_path),
                    installed: false,
                    action_taken: "unchanged",
                    detail: "no Gents notify hook found".to_owned(),
                });
            }
            doc.remove("notify");
            let rendered =
                toml::to_string_pretty(&doc).map_err(|e| ExternalImportError::failed(&e.into()))?;
            atomic_write(&config_path, &rendered)?;
            Ok(HookStatusEntry {
                source: ExternalSource::Codex,
                supported: true,
                config_path: Some(config_path),
                installed: false,
                action_taken: "removed",
                detail: "removed Gents notify hook".to_owned(),
            })
        }
        HookAction::Status => unreachable!(),
    }
}

fn codex_notify_is_ours(val: &toml::Value) -> bool {
    let Some(arr) = val.as_array() else {
        return false;
    };
    let joined: String = arr
        .iter()
        .filter_map(toml::Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    is_our_hook_command(&joined, ExternalSource::Codex)
}

fn manage_grok_hook(
    action: HookAction,
    roots: &ImportRoots,
    config: &HookConfig,
) -> Result<HookStatusEntry, ExternalImportError> {
    let Some(grok_dir) = roots.grok_dir.as_deref() else {
        return Ok(missing_root_entry(ExternalSource::Grok));
    };
    let config_path = grok_dir.join("config.toml");
    reject_symlink(&config_path)?;

    let mut doc: toml::Table = if config_path.exists() {
        let raw =
            fs::read_to_string(&config_path).map_err(|e| ExternalImportError::failed(&e.into()))?;
        toml::from_str(&raw).map_err(|e| {
            ExternalImportError::refused(format!(
                "refusing to edit malformed TOML at {}: {e}",
                config_path.display()
            ))
        })?
    } else {
        toml::Table::new()
    };

    let installed = grok_has_our_hook(&doc);
    if action == HookAction::Status {
        return Ok(HookStatusEntry {
            source: ExternalSource::Grok,
            supported: true,
            config_path: Some(config_path),
            installed,
            action_taken: "status",
            detail: if installed {
                "Grok [[hooks.SessionEnd]] hook installed".to_owned()
            } else {
                "not installed".to_owned()
            },
        });
    }

    match action {
        HookAction::Install => {
            let cmd = build_shell_command(ExternalSource::Grok, config);
            let hooks_table = doc
                .entry("hooks")
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .ok_or_else(|| {
                    ExternalImportError::refused("Grok config.toml `hooks` must be a table")
                })?;
            let session_end = hooks_table
                .entry("SessionEnd")
                .or_insert_with(|| toml::Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| {
                    ExternalImportError::refused(
                        "Grok config.toml `hooks.SessionEnd` must be an array",
                    )
                })?;
            session_end.retain(|entry| !grok_entry_is_ours(entry));

            let mut inner = toml::Table::new();
            inner.insert("type".to_owned(), toml::Value::String("command".to_owned()));
            inner.insert("command".to_owned(), toml::Value::String(cmd.clone()));
            inner.insert("timeout".to_owned(), toml::Value::Integer(15));
            let mut outer = toml::Table::new();
            outer.insert(
                "hooks".to_owned(),
                toml::Value::Array(vec![toml::Value::Table(inner)]),
            );
            session_end.push(toml::Value::Table(outer));

            let rendered =
                toml::to_string_pretty(&doc).map_err(|e| ExternalImportError::failed(&e.into()))?;
            atomic_write(&config_path, &rendered)?;
            Ok(HookStatusEntry {
                source: ExternalSource::Grok,
                supported: true,
                config_path: Some(config_path),
                installed: true,
                action_taken: if installed { "updated" } else { "installed" },
                detail: format!("[[hooks.SessionEnd]] -> {cmd}"),
            })
        }
        HookAction::Remove => {
            if !installed {
                return Ok(HookStatusEntry {
                    source: ExternalSource::Grok,
                    supported: true,
                    config_path: Some(config_path),
                    installed: false,
                    action_taken: "unchanged",
                    detail: "no Gents [[hooks.SessionEnd]] hook found".to_owned(),
                });
            }
            if let Some(session_end) = doc
                .get_mut("hooks")
                .and_then(toml::Value::as_table_mut)
                .and_then(|h| h.get_mut("SessionEnd"))
                .and_then(toml::Value::as_array_mut)
            {
                session_end.retain(|entry| !grok_entry_is_ours(entry));
            }
            let rendered =
                toml::to_string_pretty(&doc).map_err(|e| ExternalImportError::failed(&e.into()))?;
            atomic_write(&config_path, &rendered)?;
            Ok(HookStatusEntry {
                source: ExternalSource::Grok,
                supported: true,
                config_path: Some(config_path),
                installed: false,
                action_taken: "removed",
                detail: "removed Gents [[hooks.SessionEnd]] hook".to_owned(),
            })
        }
        HookAction::Status => unreachable!(),
    }
}

fn grok_has_our_hook(doc: &toml::Table) -> bool {
    doc.get("hooks")
        .and_then(toml::Value::as_table)
        .and_then(|h| h.get("SessionEnd"))
        .and_then(toml::Value::as_array)
        .is_some_and(|entries| entries.iter().any(grok_entry_is_ours))
}

fn grok_entry_is_ours(entry: &toml::Value) -> bool {
    entry
        .as_table()
        .and_then(|t| t.get("hooks"))
        .and_then(toml::Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|hook| {
                hook.as_table()
                    .and_then(|t| t.get("command"))
                    .and_then(toml::Value::as_str)
                    .is_some_and(|cmd| is_our_hook_command(cmd, ExternalSource::Grok))
            })
        })
}

fn missing_root_entry(source: ExternalSource) -> HookStatusEntry {
    HookStatusEntry {
        source,
        supported: true,
        config_path: None,
        installed: false,
        action_taken: "skipped",
        detail: "no config directory resolved for source".to_owned(),
    }
}

fn reject_symlink(path: &Path) -> Result<(), ExternalImportError> {
    if is_symlink(path) {
        return Err(ExternalImportError::refused(format!(
            "refusing to modify symlinked config file: {}",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        if is_symlink(parent) {
            return Err(ExternalImportError::refused(format!(
                "refusing to write under symlinked directory: {}",
                parent.display()
            )));
        }
    }
    Ok(())
}

fn atomic_write(path: &Path, content: &str) -> Result<(), ExternalImportError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| ExternalImportError::failed(&e.into()))?;
    }
    let tmp = path.with_extension("gents-hook.tmp");
    fs::write(&tmp, content).map_err(|e| ExternalImportError::failed(&e.into()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        ExternalImportError::failed(&e.into())
    })?;
    Ok(())
}

fn shell_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | ':'))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_status_and_remove_hooks_preserve_existing_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let claude_dir = temp.path().join("claude");
        let codex_dir = temp.path().join("codex");
        let grok_dir = temp.path().join("grok");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&grok_dir).unwrap();

        fs::write(
            claude_dir.join("settings.json"),
            r#"{"model":"claude-opus-4-6","hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"echo user-stop"}]}]}}"#,
        )
        .unwrap();
        fs::write(codex_dir.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        fs::write(
            grok_dir.join("config.toml"),
            "[models]\ndefault = \"grok-4.7\"\n",
        )
        .unwrap();

        let roots = ImportRoots {
            claude_dir: Some(claude_dir.clone()),
            codex_dir: Some(codex_dir.clone()),
            grok_dir: Some(grok_dir.clone()),
            ..Default::default()
        };
        let cfg = HookConfig {
            gents_bin: "/usr/local/bin/gents".to_owned(),
            home: Some(PathBuf::from("/tmp/my gents")),
            force: false,
        };
        let sources = [
            ExternalSource::Claude,
            ExternalSource::Codex,
            ExternalSource::Grok,
        ];

        let installed = manage_hooks(HookAction::Install, &sources, &roots, &cfg).unwrap();
        assert!(installed
            .iter()
            .all(|e| e.installed && e.action_taken == "installed"));

        // Re-install is idempotent (updates without duplicating).
        let updated = manage_hooks(HookAction::Install, &sources, &roots, &cfg).unwrap();
        assert!(updated
            .iter()
            .all(|e| e.installed && e.action_taken == "updated"));

        // Preserves unrelated Claude Stop hook & model setting.
        let claude_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(claude_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(claude_json["model"], "claude-opus-4-6");
        assert_eq!(claude_json["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(
            claude_json["hooks"]["SessionEnd"].as_array().unwrap().len(),
            1
        );

        // Status reports installed.
        let status = manage_hooks(HookAction::Status, &sources, &roots, &cfg).unwrap();
        assert!(status.iter().all(|e| e.installed));

        // Remove cleans up cleanly and preserves existing keys.
        let removed = manage_hooks(HookAction::Remove, &sources, &roots, &cfg).unwrap();
        assert!(removed
            .iter()
            .all(|e| !e.installed && e.action_taken == "removed"));
        let codex_after: toml::Table =
            toml::from_str(&fs::read_to_string(codex_dir.join("config.toml")).unwrap()).unwrap();
        assert_eq!(codex_after["model"].as_str(), Some("gpt-5"));
        assert!(!codex_after.contains_key("notify"));
    }

    #[test]
    fn codex_refuses_to_clobber_foreign_notify_without_force() {
        let temp = tempfile::tempdir().expect("tempdir");
        let codex_dir = temp.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("config.toml"),
            "notify = [\"/usr/local/bin/custom-notify\"]\n",
        )
        .unwrap();
        let roots = ImportRoots {
            codex_dir: Some(codex_dir),
            ..Default::default()
        };
        let err = manage_hooks(
            HookAction::Install,
            &[ExternalSource::Codex],
            &roots,
            &HookConfig::default(),
        )
        .expect_err("foreign notify must be refused without --force");
        assert!(err.to_string().contains("--force"));
    }
}
