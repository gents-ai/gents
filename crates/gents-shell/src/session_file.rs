use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::app::App;

/// Where the shell publishes the session it shows for a terminal multiplexer.
pub struct SessionFileInfo {
    pub home: PathBuf,
    pub graphql: String,
    /// The agent the shell opens with, before the node's agents are known.
    pub agent_did: Option<String>,
}

/// The fields a shell publishes about the session it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shown<'a> {
    pub graphql: &'a str,
    pub agent_did: &'a str,
    pub session_id: Option<&'a str>,
}

#[derive(Debug, Clone)]
struct Record {
    pid: u32,
    home: String,
    graphql: String,
    agent_did: String,
    session_id: Option<String>,
    updated_at: String,
}

/// The shell's session file, replaced whole only when a published field changes.
pub(crate) struct SessionFile {
    pid: u32,
    home: PathBuf,
    path: PathBuf,
    last: Option<Record>,
}

impl SessionFile {
    pub(crate) fn new(home: &Path, pid: u32) -> SessionFile {
        let home = std::path::absolute(home).unwrap_or_else(|_| home.to_path_buf());
        let path = home.join("run").join("shells").join(format!("{pid}.json"));
        SessionFile {
            pid,
            home,
            path,
            last: None,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn sync<F>(&mut self, shown: Shown<'_>, updated_at: F) -> io::Result<bool>
    where
        F: FnOnce() -> String,
    {
        if self.last.as_ref().is_some_and(|last| {
            last.graphql == shown.graphql
                && last.agent_did == shown.agent_did
                && last.session_id.as_deref() == shown.session_id
        }) {
            return Ok(false);
        }
        if !self.home.is_dir() {
            return Ok(false);
        }
        let record = Record {
            pid: self.pid,
            home: self.home.to_string_lossy().into_owned(),
            graphql: shown.graphql.to_owned(),
            agent_did: shown.agent_did.to_owned(),
            session_id: shown.session_id.map(str::to_owned),
            updated_at: updated_at(),
        };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "pid": record.pid,
            "home": record.home,
            "graphql": record.graphql,
            "agent_did": record.agent_did,
            "session_id": record.session_id,
            "updated_at": record.updated_at,
        }))
        .map_err(io::Error::other)?;
        write_atomically(&self.home, &self.path, &bytes)?;
        self.last = Some(record);
        Ok(true)
    }

    pub(crate) fn remove(&mut self) -> io::Result<()> {
        self.last = None;
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Drop for SessionFile {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

pub(crate) fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub(crate) fn shown(app: &App) -> Shown<'_> {
    let tab = &app.tabs[app.active];
    let agent_did = if tab.agent_known {
        tab.agent_id.as_str()
    } else {
        app.initial_agent_did.as_deref().unwrap_or("")
    };
    Shown {
        graphql: app.graphql.as_deref().unwrap_or(""),
        agent_did,
        session_id: tab.session.as_deref(),
    }
}

fn write_atomically(home: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "session file has no parent"))?;
    private_dir(&home.join("run"))?;
    private_dir(parent)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".session-file.")
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    staged.write_all(bytes)?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeySet::Vim;
    use crate::source::{NodeRef, Update};

    fn shown<'a>(graphql: &'a str, agent: &'a str, session: Option<&'a str>) -> Shown<'a> {
        Shown {
            graphql,
            agent_did: agent,
            session_id: session,
        }
    }

    fn read(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn the_session_file_starts_with_the_contract_fields() {
        let home = tempfile::tempdir().unwrap();
        let mut file = SessionFile::new(home.path(), 4242);
        let written = file
            .sync(
                shown(
                    "http://127.0.0.1:9191/api/v0/graphql",
                    "did:key:agent",
                    None,
                ),
                || "2026-12-29T12:00:00Z".to_owned(),
            )
            .unwrap();
        assert!(written);
        let value = read(file.path());
        assert_eq!(value["pid"], serde_json::json!(4242));
        assert_eq!(
            value["home"],
            serde_json::json!(home.path().to_string_lossy().into_owned())
        );
        assert_eq!(
            value["graphql"],
            serde_json::json!("http://127.0.0.1:9191/api/v0/graphql")
        );
        assert_eq!(value["agent_did"], serde_json::json!("did:key:agent"));
        assert_eq!(value["session_id"], serde_json::Value::Null);
        assert_eq!(
            value["updated_at"],
            serde_json::json!("2026-12-29T12:00:00Z")
        );
        chrono::DateTime::parse_from_rfc3339(value["updated_at"].as_str().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(file.path()), 0o600);
            assert_eq!(mode(&home.path().join("run")), 0o700);
            assert_eq!(mode(&home.path().join("run/shells")), 0o700);
        }
    }

    #[test]
    fn the_session_file_follows_the_shown_session() {
        let home = tempfile::tempdir().unwrap();
        let mut file = SessionFile::new(home.path(), 4242);
        file.sync(
            shown(
                "http://127.0.0.1:9191/api/v0/graphql",
                "did:key:a",
                Some("s1"),
            ),
            || "2026-12-29T12:00:00Z".to_owned(),
        )
        .unwrap();
        let first = read(file.path());
        assert_eq!(first["session_id"], serde_json::json!("s1"));
        assert_eq!(
            first["updated_at"],
            serde_json::json!("2026-12-29T12:00:00Z")
        );

        file.sync(
            shown(
                "http://127.0.0.1:9191/api/v0/graphql",
                "did:key:a",
                Some("s2"),
            ),
            || "2026-12-29T12:00:01Z".to_owned(),
        )
        .unwrap();
        let second = read(file.path());
        assert_eq!(second["session_id"], serde_json::json!("s2"));
        assert_eq!(second["agent_did"], serde_json::json!("did:key:a"));
        assert_eq!(
            second["updated_at"],
            serde_json::json!("2026-12-29T12:00:01Z")
        );

        file.sync(
            shown("http://127.0.0.1:9292/api/v0/graphql", "did:key:b", None),
            || "2026-12-29T12:00:02Z".to_owned(),
        )
        .unwrap();
        let third = read(file.path());
        assert_eq!(
            third["graphql"],
            serde_json::json!("http://127.0.0.1:9292/api/v0/graphql")
        );
        assert_eq!(third["agent_did"], serde_json::json!("did:key:b"));
        assert_eq!(third["session_id"], serde_json::Value::Null);
        assert_eq!(
            third["updated_at"],
            serde_json::json!("2026-12-29T12:00:02Z")
        );
    }

    #[test]
    fn an_unchanged_session_is_not_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let mut file = SessionFile::new(home.path(), 4242);
        let state = shown(
            "http://127.0.0.1:9191/api/v0/graphql",
            "did:key:a",
            Some("s1"),
        );
        assert!(file
            .sync(state, || "2026-12-29T12:00:00Z".to_owned())
            .unwrap());
        let before = fs::read(file.path()).unwrap();
        let changed = file
            .sync(state, || {
                panic!("an unchanged session must not be rewritten")
            })
            .unwrap();
        assert!(!changed);
        assert_eq!(fs::read(file.path()).unwrap(), before);
    }

    #[test]
    fn the_session_file_is_removed_on_exit() {
        let home = tempfile::tempdir().unwrap();
        let path = {
            let mut file = SessionFile::new(home.path(), 4242);
            file.sync(
                shown(
                    "http://127.0.0.1:9191/api/v0/graphql",
                    "did:key:a",
                    Some("s1"),
                ),
                || "2026-12-29T12:00:00Z".to_owned(),
            )
            .unwrap();
            let path = file.path().to_path_buf();
            assert!(path.is_file());
            path
        };
        assert!(!path.exists());
    }

    #[test]
    fn a_started_shell_publishes_its_startup_agent_until_agents_arrive() {
        let (mut app, _intents) = crate::testing::connected(Vim, 120, 36);
        app.graphql = Some("http://127.0.0.1:9191/api/v0/graphql".to_owned());
        app.initial_agent_did = Some("Reviewer".to_owned());
        assert_eq!(super::shown(&app).agent_did, "Reviewer");
        assert_eq!(super::shown(&app).session_id, None);

        app.apply(Update::Agents(crate::sample::agents()));
        assert_eq!(super::shown(&app).agent_did, "Engineer");

        let (mut app, _intents) = crate::testing::connected(Vim, 120, 36);
        app.initial_agent_did = Some("did:key:missing".to_owned());
        assert_eq!(super::shown(&app).agent_did, "did:key:missing");
        app.apply(Update::Agents(crate::sample::agents()));
        assert_eq!(super::shown(&app).agent_did, "Engineer");
    }

    #[test]
    fn a_node_switch_moves_the_published_graphql() {
        let (mut app, _intents) = crate::testing::connected(Vim, 120, 36);
        let node = |name: &str| NodeRef {
            did: format!("did:key:{name}"),
            name: name.to_string(),
            local: name == "studio",
        };
        let (intents, _receiver) = std::sync::mpsc::channel();
        app.switch_source(
            node("studio"),
            "http://127.0.0.1:9191/api/v0/graphql".to_owned(),
            intents.clone(),
        );
        assert_eq!(
            super::shown(&app).graphql,
            "http://127.0.0.1:9191/api/v0/graphql"
        );
        app.switch_source(
            node("rack"),
            "http://127.0.0.1:9292/api/v0/graphql".to_owned(),
            intents,
        );
        assert_eq!(
            super::shown(&app).graphql,
            "http://127.0.0.1:9292/api/v0/graphql"
        );
    }

    #[test]
    fn a_known_tab_agent_stays_published_before_agents_arrive() {
        let (mut app, _intents) = crate::testing::connected(Vim, 120, 36);
        app.initial_agent_did = Some("did:key:initial".to_owned());
        app.tabs[0].agent_id = "did:key:reviewer".to_owned();
        app.tabs[0].agent_known = true;
        assert_eq!(super::shown(&app).agent_did, "did:key:reviewer");
    }

    #[test]
    fn a_gone_home_is_not_recreated() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("run/shells/4242.json");
        std::fs::remove_dir_all(home.path()).unwrap();
        let mut file = SessionFile::new(home.path(), 4242);
        assert!(!file
            .sync(
                shown(
                    "http://127.0.0.1:9191/api/v0/graphql",
                    "did:key:a",
                    Some("s1"),
                ),
                || "2026-12-29T12:00:00Z".to_owned(),
            )
            .unwrap());
        assert!(!home.path().exists());
        assert!(!path.exists());
    }

    #[test]
    fn the_shown_session_file_fields_follow_the_active_tab() {
        let (mut app, _intents) = crate::testing::connected(Vim, 120, 36);
        app.graphql = Some("http://127.0.0.1:9191/api/v0/graphql".to_owned());
        app.initial_agent_did = Some("did:key:initial".to_owned());
        let initial = super::shown(&app);
        assert_eq!(initial.graphql, "http://127.0.0.1:9191/api/v0/graphql");
        assert_eq!(initial.agent_did, "did:key:initial");
        assert_eq!(initial.session_id, None);

        app.apply(Update::Agents(crate::sample::agents()));
        app.apply(Update::Continue {
            session: "s1".to_owned(),
            agent: Some("did:key:agent".to_owned()),
        });
        let first = super::shown(&app);
        assert_eq!(first.agent_did, "did:key:agent");
        assert_eq!(first.session_id, Some("s1"));

        app.open_tab_with_agent(1);
        let other = super::shown(&app);
        assert_eq!(other.agent_did, "Reviewer");
        assert_eq!(other.session_id, None);
        app.activate_tab(0);
        assert_eq!(super::shown(&app).session_id, Some("s1"));
    }
}
