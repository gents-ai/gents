mod approvals;
mod bang;
mod forms;
mod git;
mod image;
mod items;
mod menus;
mod nodes;
mod packs;
mod prefs;
mod queue;
mod sections;
mod setup;
pub(crate) mod sharing;
mod source;
mod status;
mod tree;
mod usage;
pub(crate) mod voice;
mod work;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::path::{Path, PathBuf};

pub(crate) use setup::connect_first_sign_in;

use anyhow::Context;
use edge::Edge as Handle;

/// What the system log takes from the shell. No record of these holds a `!` command or its
/// output.
const SYSTEM_LOG_TARGETS: [&str; 3] = [status::LOG_TARGET, prefs::LOG_TARGET, bang::LOG_TARGET];

/// Runs the shell on `home`'s runtime, over its GraphQL, until the user quits. Its first tab
/// takes `agent` and sends `prompt`, or opens `session`. Returns the session the center pane
/// showed at quit.
pub(crate) async fn open(
    home: &Path,
    agent: Option<String>,
    prompt: Option<String>,
    session: Option<String>,
    yolo: bool,
    runtime: Handle,
) -> anyhow::Result<Option<String>> {
    let home = home.to_path_buf();
    let (reading, saved, setup) = (home.clone(), home.clone(), home.clone());
    let (prefs, status) = nuclei::task::spawn_blocking(move || {
        let log = || gents_service::telemetry::init_system_log("shell", &SYSTEM_LOG_TARGETS);
        (prefs::read_prefs(&saved), prefs::read_status(&saved, log))
    })
    .await;
    let work = work::work_for(&reading).await;
    let config = nuclei::task::spawn_blocking(move || {
        gents_service::home_state::read_finished_init_config(&setup)
    })
    .await
    .context("reading this home's setup")?
    .context("this home is not set up: run `gents` to set it up")?;
    let (updates, inputs) = std::sync::mpsc::channel();
    let (intents, bridged) = nodes::intent_channel(&runtime);
    let cwd = std::env::current_dir().ok();
    let resume = std::env::current_exe().ok().map(|exe| {
        let cwd = cwd.clone().filter(|cwd| cwd.is_absolute());
        gents_shell::resume::Resume::new(exe, home.clone(), cwd)
    });
    // The runtime records no tool root another process can read, so the home's own setting
    // stands for it.
    let tool_root = config.tool_root.map(PathBuf::from);
    let continued = match (&session, &work) {
        (Some(session), Ok(work)) => {
            source::request_folder(&work.access(), &config.node_did, session, false)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "the continued session's folder is unread");
                    None
                })
                .flatten()
        }
        _ => None,
    };
    let start = cwd.clone();
    let (launch, tree) = nuclei::task::spawn_blocking(move || {
        let launch = launch_folder(start.as_deref(), tool_root.as_deref());
        let tree = continued
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute() && folder.is_dir())
            .or_else(|| launch.as_ref().map(PathBuf::from))
            .or(tool_root)
            .or(start);
        (launch, tree)
    })
    .await;
    // herdr-core shows this process's folder as the OS reports it. After this point only a
    // folder typed into "Add a folder" resolves against it: `home` is already absolute
    // (`home_choice`), and the only `current_dir()` read is above.
    if let Some(folder) = explorer_folder(cwd.as_deref(), tree.as_deref()) {
        if let Err(error) = std::env::set_current_dir(folder) {
            tracing::warn!(
                folder = %folder.display(),
                %error,
                "the shell stays in its start folder"
            );
        }
    }
    let unrestricted_agent = yolo.then(|| agent.clone()).flatten();
    let default_agent = if agent.is_none() {
        let default_home = home.clone();
        nuclei::task::spawn_blocking(move || {
            gents_service::home_state::read_runtime_state(&default_home)
                .ok()
                .flatten()
                .map(|state| state.default_agent_did)
                .filter(|did| !did.trim().is_empty())
        })
        .await
    } else {
        None
    };
    let session_file = gents_shell::session_file::SessionFileInfo {
        home: home.clone(),
        graphql: work
            .as_ref()
            .map(|work| work.endpoint.url().to_string())
            .unwrap_or_default(),
        agent_did: agent.clone().or(default_agent),
    };
    let local = gents_shell::source::NodeRef {
        did: config.node_did,
        name: config.node_name,
        local: true,
    };
    let groups = bang::Groups::default();
    let opening = source::Opening {
        node: local.clone(),
        local,
        agent,
        prompt,
        session,
        unrestricted_agent,
        work,
        home,
        tree,
        launch,
        groups: groups.clone(),
    };
    let source = nuclei::spawn(nodes::drive(
        opening,
        bridged,
        updates.clone(),
        runtime.clone(),
    ));
    let closing = nuclei::sync::CancellationToken::new();
    let status = status.map(|status| {
        let follow = status::follow(status, status::TIMEOUT, closing.clone(), updates.clone());
        nuclei::spawn(follow)
    });
    let ui = nuclei::task::spawn_blocking(move || {
        gents_shell::terminal::run_connected(
            prefs,
            intents,
            updates,
            inputs,
            resume,
            Some(session_file),
        )
    })
    .await;
    closing.cancel();
    let status = async {
        if let Some(status) = status {
            status.await;
        }
    };
    // The runtime would wait for a `!` command still running, and its children outlive it. The
    // source leaves them to this, so that one hang-up reaches them.
    end_commands(status, &groups).await;
    source.abort();
    ui.context("running the shell")
}

/// Waits for the status run to end while it ends the `!` commands, so neither waits for the other.
async fn end_commands(status: impl Future<Output = ()>, groups: &bang::Groups) {
    nuclei::join!(status, groups.end_all());
}

/// The start folder, when it lies inside the tool root: where the shell's messages ask the agent
/// to work.
fn launch_folder(cwd: Option<&Path>, tool_root: Option<&Path>) -> Option<String> {
    let cwd = std::fs::canonicalize(cwd?).ok()?;
    let root = std::fs::canonicalize(tool_root?).ok()?;
    let inside = cwd != root && cwd.starts_with(&root);
    cwd.into_os_string().into_string().ok().filter(|_| inside)
}

#[cfg(unix)]
#[test]
fn a_start_folder_is_named_only_inside_the_tool_root() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, outside) = (base.join("root"), base.join("outside"));
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir(&outside).unwrap();
    symlink(&project, base.join("to-project")).unwrap();
    symlink(&outside, root.join("to-outside")).unwrap();
    symlink(&root, base.join("to-root")).unwrap();
    let named = |cwd: &Path, tool_root: &Path| launch_folder(Some(cwd), Some(tool_root));
    let inside = project.to_str().map(str::to_owned);
    assert_eq!(named(&project, &root), inside);
    assert_eq!(named(&base.join("to-project"), &root), inside);
    assert_eq!(named(&project, &base.join("to-root")), inside);
    assert_eq!(named(&root, &root), None);
    assert_eq!(named(&base.join("to-root"), &root), None);
    assert_eq!(named(&outside, &root), None);
    assert_eq!(named(&root.join("to-outside"), &root), None);
    assert_eq!(named(&project.join("gone"), &root), None);
    assert_eq!(launch_folder(Some(&project), None), None, "no tool root");
}

fn explorer_folder<'a>(cwd: Option<&Path>, tree: Option<&'a Path>) -> Option<&'a Path> {
    tree.filter(|tree| tree.is_absolute() && Some(*tree) != cwd)
}

#[test]
fn the_explorer_follows_the_working_tree() {
    let p = Path::new;
    assert_eq!(explorer_folder(Some(p("/a")), Some(p("/b"))), Some(p("/b")));
    assert_eq!(
        explorer_folder(Some(p("/a")), Some(p("/a"))),
        None,
        "already there"
    );
    assert_eq!(explorer_folder(None, Some(p("/b"))), Some(p("/b")));
    assert_eq!(explorer_folder(Some(p("/a")), None), None);
    assert_eq!(
        explorer_folder(Some(p("/a")), Some(p("rel"))),
        None,
        "a relative tool root moves nothing"
    );
}
