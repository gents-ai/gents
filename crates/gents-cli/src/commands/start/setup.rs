use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use clap::Parser as _;
use gents_store::local::home::remember_home;
use gents_tools::surface::refuse_too_broad_root;

use crate::cli::args::InitArgs;
use crate::cli::{Cli, Command};
use crate::commands::eval::terminal_size;
use crate::commands::init::{default_packs, init_home_with_core_packs};
use crate::interactive_backend::{confirm, prompt_line_default, resolve_backend_interactively};
use gents_host::args::StoreKeyCustodyArg;
use gents_pack::pack::core_packs::StarterBundle;
use gents_service::home_state::read_finished_init_config;
use gents_service::home_state::resolve_home_dir;

/// The app icon's bars sit exactly on this grid, measured from
/// `apps/gents-desktop/src-tauri/icons/icon.png`.
const LOGO_GRID: [&str; 5] = ["...###.", "###....", ".....##", "..#....", "...###."];

/// The logo's size in terminal columns and rows, the two numbers that set its shape. The icon's
/// own proportions would be 14 by 5, since a terminal cell is about twice as tall as it is wide.
const LOGO_WIDTH: usize = 18;
const LOGO_HEIGHT: usize = 7;
const LOGO_CELLS: usize = 7;

/// Samples the grid at the middle of each column and half row, so the bars stay even and the
/// shape symmetric at any size.
pub(super) fn logo() -> String {
    let nearest =
        |position: usize, size: usize, cells: usize| (2 * position + 1) * cells / (2 * size);
    let filled = |half_row: usize, column: usize| {
        let row = LOGO_GRID[nearest(half_row, 2 * LOGO_HEIGHT, LOGO_GRID.len())];
        row.as_bytes()[nearest(column, LOGO_WIDTH, LOGO_CELLS)] == b'#'
    };
    (0..LOGO_HEIGHT)
        .map(|row| {
            (0..LOGO_WIDTH)
                .map(
                    |column| match (filled(2 * row, column), filled(2 * row + 1, column)) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    },
                )
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The logo in the middle of a pane, with the lines above it. A question under it that does not
/// fit scrolls it up; nothing is lost but the padding.
fn centered_logo(columns: usize, rows: usize) -> String {
    let above = "\n".repeat(rows.saturating_sub(LOGO_HEIGHT) / 2);
    let indent = " ".repeat(columns.saturating_sub(LOGO_WIDTH) / 2);
    let logo = logo()
        .lines()
        .map(|row| format!("{indent}{row}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{above}{logo}")
}

/// Gives the next question a screen to itself. It clears only what is visible: `3J` would also
/// erase the scrollback the person was reading before they typed `gents`.
fn next_screen() {
    let (columns, rows) = terminal_size().unwrap_or_default();
    eprintln!("\x1b[2J\x1b[H{}\n", centered_logo(columns, rows));
}

/// `~user` is not expanded, so that spelling is an ordinary relative folder.
pub(super) fn resolve_folder_answer(
    answer: &str,
    default: &Path,
    user_home: &Path,
    cwd: &Path,
) -> PathBuf {
    match answer.trim() {
        "" => default.to_path_buf(),
        "~" => user_home.to_path_buf(),
        answer => match answer.strip_prefix("~/") {
            Some(rest) => user_home.join(rest),
            None => cwd.join(answer),
        },
    }
}

/// The Engineer with the authority the desktop's setup defaults to: its read/write ceiling
/// is the `yolo` package (`server_host::ensure_standard_home`).
pub(super) fn init_argv(home: &Path, tool_root: &Path) -> Vec<String> {
    [
        "gents",
        "init",
        "--home",
        &home.to_string_lossy(),
        "--tool-package",
        "yolo",
        "--engineer",
        "--tool-root",
        &tool_root.to_string_lossy(),
    ]
    .map(String::from)
    .to_vec()
}

fn parse_init_args(argv: &[String]) -> Result<InitArgs> {
    let Some(Command::Init(args)) = Cli::try_parse_from(argv)?.command else {
        unreachable!("setup's argv must parse as init")
    };
    Ok(args)
}

/// Asks in the desktop's order, folders then provider. Inline sign-in writes to the store
/// `init_home` creates, so it comes after every question.
/// Only setup remembers a home, once one exists, so an abandoned run asks again.
pub(super) async fn setup(
    home_given: Option<PathBuf>,
    store_key_custody: Option<StoreKeyCustodyArg>,
    registry: Option<&str>,
) -> Result<PathBuf> {
    next_screen();
    eprintln!("Welcome to Gents. A few questions and this machine is ready.\n");
    let cwd = std::env::current_dir().context("resolving current directory")?;
    let user_home = std::env::home_dir().context("resolving the user home directory")?;
    let folder_asked = home_given.is_none();
    let home = match home_given {
        Some(home) => crate::absolutize(home)?,
        None => {
            let default = crate::absolutize(resolve_home_dir(None))?;
            let answer = prompt_line_default("Gents home", &default.to_string_lossy()).await?;
            next_screen();
            resolve_folder_answer(&answer, &default, &user_home, &cwd)
        }
    };
    ensure!(
        !home.exists() || home.is_dir(),
        "{} is not a folder; choose a folder for Gents' data",
        home.display()
    );
    if folder_asked && read_finished_init_config(&home)?.is_some() {
        remember_home(&home)?;
        return Ok(home);
    }

    eprintln!("Gents keeps its data in {}.", home.display());
    eprintln!("Agents work in another folder and run commands there as you; it is not a sandbox.");
    let tool_root = ask_tool_root(&cwd, &user_home, &home).await?;
    next_screen();
    let mut args = parse_init_args(&init_argv(&home, &tool_root))?;
    args.store_key_custody = store_key_custody;
    args.registry = registry.map(str::to_owned);
    resolve_backend_interactively(&mut args, next_screen).await?;

    let initialized = init_home_with_core_packs(
        args,
        StarterBundle::embedded(),
        gents_core_packs::archives(),
        default_packs::InitEntryPoint::Start,
    )
    .await?;
    for line in next_step_lines(&initialized, &home) {
        eprintln!("{line}");
    }
    if folder_asked {
        remember_home(&home)?;
    }
    Ok(home)
}

/// Continues a setup that stopped before it installed every core pack.
pub(super) async fn continue_setup(home: &Path, registry: Option<&str>) -> Result<()> {
    default_packs::install_missing(
        home,
        StarterBundle::embedded(),
        gents_core_packs::archives(),
        registry,
    )
    .await?;
    default_packs::record_installed(home)
}

/// What the folder question accepts. A symlink or `..` is judged by where it leads.
pub(super) fn check_tool_root(
    answer: &Path,
    user_home: Option<&Path>,
    data_home: &Path,
) -> std::result::Result<PathBuf, String> {
    if in_data_home(answer, data_home) {
        return Err(format!(
            "{} is where Gents keeps its data; choose a folder outside it for agents.",
            data_home.display()
        ));
    }
    let root = std::fs::canonicalize(answer)
        .ok()
        .filter(|root| root.is_dir())
        .ok_or_else(|| {
            format!(
                "{} is not an existing folder; choose a folder for agents to work in.",
                answer.display()
            )
        })?;
    refuse_too_broad_root(&root, user_home).map_err(|refusal| refusal.to_string())?;
    Ok(root)
}

/// Neither folder need exist yet: the data folder is made after this question.
fn in_data_home(path: &Path, data_home: &Path) -> bool {
    resolved(path).starts_with(resolved(data_home))
}

/// Where `path` leads when its end may not exist yet: its deepest existing ancestor through
/// symlinks, then the rest as written, so a `..` in that rest is judged only once it exists.
fn resolved(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let real = std::fs::canonicalize(ancestor).ok()?;
            Some(real.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// A person's home is a legal root, but a new terminal starts there, so answering with the
/// default can hand over the whole of it without anyone choosing that.
async fn ask_tool_root(cwd: &Path, user_home: &Path, data_home: &Path) -> Result<PathBuf> {
    let canonical_home = std::fs::canonicalize(user_home).ok();
    loop {
        let answer = prompt_line_default(
            "Which folder should agents work in?",
            &cwd.to_string_lossy(),
        )
        .await?;
        let answer = resolve_folder_answer(&answer, cwd, user_home, cwd);
        if !answer.exists() && !in_data_home(&answer, data_home) {
            let question = format!("{} doesn't exist. Create it?", answer.display());
            if !confirm(&question, true).await {
                continue;
            }
            if let Err(error) = std::fs::create_dir_all(&answer) {
                eprintln!("Couldn't create {}: {error}.", answer.display());
                continue;
            }
        }
        match check_tool_root(&answer, canonical_home.as_deref(), data_home) {
            Err(refusal) => eprintln!("{refusal}"),
            Ok(root) if canonical_home.as_deref() == Some(root.as_path()) => {
                eprintln!(
                    "{} is your whole home folder. Agents can reach everything in it.",
                    root.display()
                );
                if confirm("Use it?", false).await {
                    return Ok(root);
                }
            }
            Ok(root) => return Ok(root),
        }
    }
}

/// `init_home` lists steps for someone working by hand. Setup starts the server and the
/// interface itself right after this, so only what it cannot do is left to say.
fn next_step_lines(initialized: &serde_json::Value, home: &Path) -> Vec<String> {
    initialized["next_steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|step| !matches!(*step, "gents runtime server" | "gents"))
        .map(|step| {
            if step.starts_with("gents accounts login") {
                format!(
                    "Sign in later with `{step} --home {}`.",
                    crate::shell_word(home)
                )
            } else if step.starts_with("ollama ") || step.starts_with("llama-server ") {
                format!("If your model is not running yet, start it with `{step}`.")
            } else {
                step.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_service::args::ToolCeilingArg;
    use gents_service::args::ToolPackageArg;

    #[test]
    fn logo_keeps_the_app_icon_grid_at_its_size() {
        let rows: Vec<Vec<char>> = logo().lines().map(|row| row.chars().collect()).collect();
        assert_eq!(rows.len(), LOGO_HEIGHT);
        assert!(rows.iter().all(|row| row.len() == LOGO_WIDTH));
        for (grid_row, grid) in LOGO_GRID.iter().enumerate() {
            let row = (2 * grid_row + 1) * LOGO_HEIGHT / (2 * LOGO_GRID.len());
            for (cell, mark) in grid.chars().enumerate() {
                let column = (2 * cell + 1) * LOGO_WIDTH / (2 * LOGO_CELLS);
                assert_eq!(rows[row][column] != ' ', mark == '#', "{grid} cell {cell}");
            }
        }
    }

    #[test]
    fn the_logo_sits_in_the_middle_of_the_pane() {
        let centered = centered_logo(120, 40);
        let lines: Vec<&str> = centered.split('\n').collect();
        let above = (40 - LOGO_HEIGHT) / 2;
        assert!(lines[..above].iter().all(|line| line.is_empty()));
        let indent = " ".repeat((120 - LOGO_WIDTH) / 2);
        let expected: Vec<String> = logo().lines().map(|row| format!("{indent}{row}")).collect();
        assert_eq!(lines[above..], expected);
    }

    #[test]
    fn a_pane_too_small_or_unknown_gets_the_logo_at_the_top_left() {
        assert_eq!(centered_logo(LOGO_WIDTH, LOGO_HEIGHT), logo());
        assert_eq!(centered_logo(10, 3), logo());
        assert_eq!(centered_logo(0, 0), logo());
    }

    #[test]
    fn only_steps_setup_does_not_take_itself_are_printed() {
        let initialized = serde_json::json!({
            "next_steps": [
                "gents accounts login codex",
                "llama-server -hf m",
                "gents runtime server",
                "gents",
                "To change the model's address, do this.",
            ],
        });
        let home = Path::new("/srv/home");
        assert_eq!(
            next_step_lines(&initialized, home),
            [
                "Sign in later with `gents accounts login codex --home /srv/home`.",
                "If your model is not running yet, start it with `llama-server -hf m`.",
                "To change the model's address, do this.",
            ]
        );
        assert!(next_step_lines(&serde_json::json!({}), home).is_empty());
        assert_eq!(
            next_step_lines(
                &serde_json::json!({"next_steps": ["gents accounts login codex"]}),
                Path::new("/srv/my home")
            ),
            ["Sign in later with `gents accounts login codex --home '/srv/my home'`."]
        );
    }

    #[test]
    fn tilde_and_relative_answers_become_absolute() {
        let default = Path::new("/default/home");
        let user = Path::new("/users/me");
        let cwd = Path::new("/work");
        let resolve = |answer| resolve_folder_answer(answer, default, user, cwd);

        assert_eq!(resolve(""), default);
        assert_eq!(resolve("  \n"), default);
        assert_eq!(resolve("~"), user);
        assert_eq!(resolve("~/x"), user.join("x"));
        assert_eq!(resolve("x y"), cwd.join("x y"));
        assert_eq!(resolve("/abs/x y"), Path::new("/abs/x y"));
        assert_eq!(resolve("~user/x"), cwd.join("~user/x"));
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_question_accepts_only_a_narrow_existing_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let user_home = base.join("users/me");
        let inside = user_home.join("my project");
        std::fs::create_dir_all(&inside).unwrap();
        let file = base.join("a-file");
        std::fs::write(&file, "").unwrap();
        let to_root = base.join("to-root");
        std::os::unix::fs::symlink("/", &to_root).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&inside, &link).unwrap();
        let data = base.join("data");
        let check = |answer: &Path| check_tool_root(answer, Some(&user_home), &data);

        assert_eq!(check(&inside).unwrap(), inside);
        assert_eq!(check(&link).unwrap(), inside);
        assert_eq!(check(&user_home.join("my project/..")).unwrap(), user_home);

        assert!(check(&base.join("missing"))
            .unwrap_err()
            .contains("not an existing folder"));
        assert!(check(&file).unwrap_err().contains("not an existing folder"));
        for too_broad in [Path::new("/"), to_root.as_path()] {
            assert!(
                check(too_broad).unwrap_err().contains("too broad"),
                "{too_broad:?}"
            );
        }
        assert!(check(&base.join("users"))
            .unwrap_err()
            .contains("broader than your home"));
    }

    #[cfg(unix)]
    #[test]
    fn the_data_folder_is_never_where_agents_work() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&base, &alias).unwrap();
        let data = alias.join(".gents");
        let check = |answer: &Path| check_tool_root(answer, None, &data);
        let refused = |answer: &Path| {
            check(answer)
                .unwrap_err()
                .contains("is where Gents keeps its data")
        };

        assert!(refused(&base.join(".gents")), "before it exists");
        assert!(
            refused(&base.join(".gents/work")),
            "inside, before it exists"
        );
        std::fs::create_dir_all(base.join(".gents/work")).unwrap();
        assert!(refused(&base.join(".gents/work")), "inside, once it exists");
        for beside in [".gents-work", "work"] {
            std::fs::create_dir(base.join(beside)).unwrap();
            assert_eq!(check(&alias.join(beside)).unwrap(), base.join(beside));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn init_argv_seeds_the_engineer_with_the_desktop_authority() {
        let root = Path::new("/srv/agents");
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("my home");
        let mut argv = init_argv(&home, root);
        argv.extend(
            [
                "--store-key-custody",
                "file",
                "--inference-url",
                "http://127.0.0.1:9/v1",
                "--model-name",
                "m",
            ]
            .map(String::from),
        );

        let Some(Command::Init(mut args)) = Cli::try_parse_from(argv).unwrap().command else {
            panic!("setup's argv should parse as init");
        };
        assert!(args.engineer);
        args.no_default_packs = true;
        crate::commands::init::init_home(args).await.unwrap();

        let config = gents_service::home_state::read_init_config(&home)
            .unwrap()
            .unwrap();
        assert_eq!(config.tool_package, Some(ToolPackageArg::Yolo));
        assert_eq!(config.tool_ceiling, ToolCeilingArg::Readwrite);
        assert_eq!(config.tool_root.as_deref(), root.to_str());
    }
}
