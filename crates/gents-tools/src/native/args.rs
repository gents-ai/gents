use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub(super) struct ListFilesArgs {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub max_entries: Option<usize>,
    #[serde(default)]
    pub raw_json: bool,
}

#[derive(Debug, Deserialize)]
pub struct ReadFileArgs {
    pub path: String,
    #[serde(default)]
    pub start_line: Option<usize>,
    #[serde(default)]
    pub end_line: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub raw_json: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct GlobArgs {
    pub pattern: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub max_matches: Option<usize>,
    #[serde(default)]
    pub raw_json: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct GrepArgs {
    pub pattern: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub max_matches: Option<usize>,
    #[serde(default)]
    pub raw_json: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct WriteFileArgs {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub raw_json: bool,
    #[serde(default)]
    pub expected_content_hash: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct EditArgs {
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct EditFileArgs {
    pub path: String,
    pub edits: Vec<EditArgs>,
    #[serde(default)]
    pub raw_json: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub match_mode: Option<String>,
    #[serde(default)]
    pub expected_content_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ReadOnlyBashArgs {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub raw_json: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawBashArgsField {
    List(Vec<String>),
    CommandString(String),
}

impl Default for RawBashArgsField {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

#[derive(Debug, Deserialize)]
struct RawBashArgs {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: RawBashArgsField,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    raw_json: bool,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "RawBashArgs")]
pub(super) struct BashArgs {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub timeout_secs: Option<u64>,
    pub raw_json: bool,
}

impl TryFrom<RawBashArgs> for BashArgs {
    type Error = &'static str;

    fn try_from(raw: RawBashArgs) -> Result<Self, Self::Error> {
        let has_command = !raw.command.trim().is_empty();
        let (command, args) = match raw.args {
            RawBashArgsField::List(list) => {
                if !has_command {
                    return Err(
                        r#"Invalid bash command argument: `command` must be non-empty (or pass a shell command string in `args` when `command` is omitted). For example, use {"command":"echo hi"} or {"command":"ls","args":["."]}."#,
                    );
                }
                (raw.command, list)
            }
            RawBashArgsField::CommandString(shell_command) => {
                let has_shell_command = !shell_command.trim().is_empty();
                if !has_command {
                    if !has_shell_command {
                        return Err(
                            r#"Invalid bash command argument: `command` and `args` are both empty. Provide a shell command string, for example {"command":"echo hi"}."#,
                        );
                    }
                    (shell_command, Vec::new())
                } else if !has_shell_command {
                    (raw.command, Vec::new())
                } else {
                    return Err(
                        r#"Invalid bash command argument: when `command` is provided, `args` must be an array of strings (or omit `args` and put the full shell string in `command`)."#,
                    );
                }
            }
        };
        Ok(Self {
            command,
            args,
            cwd: raw.cwd,
            timeout_secs: raw.timeout_secs,
            raw_json: raw.raw_json,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CliToolArgs {
    #[serde(default)]
    pub argv: Vec<String>,
}
