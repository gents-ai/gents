use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::install_owner::{
    classify_path, marker_path_beside, marker_path_in_desktop_home, read_marker_file, InstallOwner,
    InstallOwnerMarker, MarkerRead,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkInputs {
    pub link_path: PathBuf,
    pub expected_target: PathBuf,
    pub desktop_home: PathBuf,
    pub own_marker: MarkerRead,
    pub link: LinkFacts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkFacts {
    Absent,
    NotSymlink,
    Symlink(SymlinkFacts),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymlinkFacts {
    pub target: PathBuf,
    pub resolves: bool,
    pub target_owner: InstallOwner,
    pub target_marker: MarkerRead,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    Absent,
    Current,
    OwnedStale,
    LinkRemoved,
    AdoptableLink,
    OtherInstall,
    ForeignSymlink { resolves_into: ResolvesInto },
    ForeignFile,
    MarkerNewer,
    MarkerUnreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvesInto {
    Homebrew,
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Automatic,
    UserRepair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAction {
    Create,
    Retarget,
    Leave,
    RefuseForeign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkDecision {
    pub link: LinkAction,
    pub write_marker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollisionOutcome {
    Success,
    Stop(LinkState),
}

pub fn after_create_collision(reinspected: LinkState) -> CollisionOutcome {
    match reinspected {
        LinkState::Current => CollisionOutcome::Success,
        other => CollisionOutcome::Stop(other),
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str()
}

fn same_desktop_home(a: &Path, b: &Path) -> bool {
    if a == b || lexical_normalize(a) == lexical_normalize(b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub fn observe_link(
    link_path: &Path,
    expected_target: &Path,
    desktop_home: &Path,
) -> io::Result<LinkInputs> {
    let own_marker = read_marker_file(&marker_path_in_desktop_home(desktop_home));
    let link = match fs::symlink_metadata(link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            LinkFacts::Symlink(observe_symlink(link_path)?)
        }
        Ok(_) => LinkFacts::NotSymlink,
        Err(err) if err.kind() == io::ErrorKind::NotFound => LinkFacts::Absent,
        Err(err) => return Err(err),
    };
    Ok(LinkInputs {
        link_path: link_path.to_path_buf(),
        expected_target: expected_target.to_path_buf(),
        desktop_home: desktop_home.to_path_buf(),
        own_marker,
        link,
    })
}

fn observe_symlink(link_path: &Path) -> io::Result<SymlinkFacts> {
    let target = fs::read_link(link_path)?;
    let resolved = if target.is_absolute() {
        target.clone()
    } else {
        link_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(&target)
    };
    let canonical = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
    Ok(SymlinkFacts {
        resolves: fs::metadata(link_path).is_ok(),
        target_owner: classify_path(&resolved),
        target_marker: read_marker_file(&marker_path_beside(&canonical)),
        target,
    })
}

pub fn inspect(inputs: &LinkInputs) -> LinkState {
    match inputs.own_marker {
        MarkerRead::Newer { .. } => return LinkState::MarkerNewer,
        MarkerRead::Unreadable => return LinkState::MarkerUnreadable,
        _ => {}
    }
    match &inputs.link {
        LinkFacts::Absent => {
            if supported_marker(inputs).is_some() {
                LinkState::LinkRemoved
            } else {
                LinkState::Absent
            }
        }
        LinkFacts::NotSymlink => LinkState::ForeignFile,
        LinkFacts::Symlink(link) => inspect_symlink(inputs, link),
    }
}

fn supported_marker(inputs: &LinkInputs) -> Option<&InstallOwnerMarker> {
    match &inputs.own_marker {
        MarkerRead::Supported(marker) if same_path(&marker.link.path, &inputs.link_path) => {
            Some(marker.as_ref())
        }
        _ => None,
    }
}

fn inspect_symlink(inputs: &LinkInputs, link: &SymlinkFacts) -> LinkState {
    let foreign = || LinkState::ForeignSymlink {
        resolves_into: match link.target_owner {
            InstallOwner::Homebrew { .. } => ResolvesInto::Homebrew,
            _ => ResolvesInto::User,
        },
    };

    if !link.target.is_absolute() {
        return foreign();
    }

    if let MarkerRead::Supported(other) = &link.target_marker {
        if same_path(&other.link.path, &inputs.link_path)
            && !same_desktop_home(&other.desktop_home, &inputs.desktop_home)
        {
            return LinkState::OtherInstall;
        }
    }

    if let Some(marker) = supported_marker(inputs) {
        if same_path(&marker.link.target, &link.target) {
            let current = same_path(&link.target, &inputs.expected_target)
                && link.resolves
                && same_path(&marker.runtime.path, &inputs.expected_target);
            return if current {
                LinkState::Current
            } else {
                LinkState::OwnedStale
            };
        }
    }

    if matches!(inputs.own_marker, MarkerRead::Absent)
        && same_path(&link.target, &inputs.expected_target)
    {
        return LinkState::AdoptableLink;
    }

    foreign()
}

pub fn plan(state: &LinkState, trigger: Trigger) -> LinkDecision {
    let (link, write_marker) = match state {
        LinkState::Absent => (LinkAction::Create, true),
        LinkState::LinkRemoved => match trigger {
            Trigger::UserRepair => (LinkAction::Create, true),
            Trigger::Automatic => (LinkAction::Leave, false),
        },
        LinkState::Current => (LinkAction::Leave, true),
        LinkState::OwnedStale => (LinkAction::Retarget, true),
        LinkState::AdoptableLink => (LinkAction::Leave, true),
        LinkState::OtherInstall | LinkState::MarkerNewer | LinkState::MarkerUnreadable => {
            (LinkAction::Leave, false)
        }
        LinkState::ForeignSymlink { .. } | LinkState::ForeignFile => {
            (LinkAction::RefuseForeign, false)
        }
    };
    LinkDecision { link, write_marker }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::install_owner::{
        parse_marker, MarkerApp, MarkerLink, MarkerRuntime, MARKER_FILE_NAME,
        MARKER_OWNER_DESKTOP_APP, MARKER_SCHEMA,
    };

    const LINK_PATH: &str = "/home/me/.local/bin/gents";
    const EXPECTED: &str = "/home/me/.local/share/gents/desktop/runtime/gents";
    const HOME: &str = "/home/me/.local/share/gents/desktop";

    fn marker(
        desktop_home: &Path,
        link: &Path,
        runtime: &Path,
        link_target: &Path,
    ) -> InstallOwnerMarker {
        InstallOwnerMarker {
            schema: MARKER_SCHEMA.to_owned(),
            schema_version: 1,
            owner: MARKER_OWNER_DESKTOP_APP.to_owned(),
            install_id: "5b0b6a4e-1d0e-4a54-9f2c-0f7f1f0e2c11".to_owned(),
            created_at: "2026-11-09T12:00:00Z".to_owned(),
            updated_at: "2026-11-12T09:30:00Z".to_owned(),
            app: MarkerApp {
                version: "1.0.0-rc2".to_owned(),
                bundle_id: None,
                package: "appimage".to_owned(),
                path: None,
            },
            runtime: MarkerRuntime {
                path: runtime.to_path_buf(),
                blake3: None,
            },
            link: MarkerLink {
                path: link.to_path_buf(),
                target: link_target.to_path_buf(),
            },
            desktop_home: desktop_home.to_path_buf(),
        }
    }

    fn supported(marker: InstallOwnerMarker) -> MarkerRead {
        MarkerRead::Supported(Box::new(marker))
    }

    fn foreign_user() -> LinkState {
        LinkState::ForeignSymlink {
            resolves_into: ResolvesInto::User,
        }
    }

    fn symlink_facts(target: &Path, resolves: bool, owner: InstallOwner) -> LinkFacts {
        LinkFacts::Symlink(SymlinkFacts {
            target: target.to_path_buf(),
            resolves,
            target_owner: owner,
            target_marker: MarkerRead::Absent,
        })
    }

    fn inputs(own_marker: MarkerRead, link: LinkFacts) -> LinkInputs {
        LinkInputs {
            link_path: PathBuf::from(LINK_PATH),
            expected_target: PathBuf::from(EXPECTED),
            desktop_home: PathBuf::from(HOME),
            own_marker,
            link,
        }
    }

    fn owned_inputs(link: LinkFacts) -> LinkInputs {
        let base = inputs(MarkerRead::Absent, link);
        let own = marker(
            &base.desktop_home,
            &base.link_path,
            &base.expected_target,
            &base.expected_target,
        );
        LinkInputs {
            own_marker: supported(own),
            ..base
        }
    }

    #[test]
    fn absent_when_nothing_is_there_and_no_marker() {
        assert_eq!(
            inspect(&inputs(MarkerRead::Absent, LinkFacts::Absent)),
            LinkState::Absent
        );
    }

    #[test]
    fn corrupt_marker_is_unreadable_for_an_absent_link() {
        let corrupt = parse_marker("{ not json");
        assert_eq!(
            inspect(&inputs(corrupt, LinkFacts::Absent)),
            LinkState::MarkerUnreadable
        );
    }

    #[test]
    fn current_when_marker_and_link_match_the_copy() {
        let mut current = owned_inputs(symlink_facts(
            Path::new(EXPECTED),
            true,
            InstallOwner::Manual,
        ));
        assert_eq!(inspect(&current), LinkState::Current);

        current.link = symlink_facts(Path::new(EXPECTED), false, InstallOwner::Manual);
        assert_eq!(inspect(&current), LinkState::OwnedStale);
    }

    #[test]
    fn inspect_is_unchanged_by_a_gone_app_path() {
        let root = tempfile::tempdir().expect("tempdir");
        let gone = root.path().join("Gone.app");
        let mut current = owned_inputs(symlink_facts(
            Path::new(EXPECTED),
            true,
            InstallOwner::Manual,
        ));
        if let MarkerRead::Supported(own) = &mut current.own_marker {
            own.app.path = Some(gone.to_str().expect("utf8").to_owned());
        }
        assert_eq!(inspect(&current), LinkState::Current);
    }

    #[test]
    fn owned_stale_when_the_app_moved_and_the_link_still_names_the_recorded_copy() {
        let old_copy = PathBuf::from("/old/desktop/runtime/gents");
        let mut moved = owned_inputs(symlink_facts(&old_copy, true, InstallOwner::Manual));
        if let MarkerRead::Supported(own) = &mut moved.own_marker {
            own.link.target = old_copy.clone();
        }
        assert_eq!(inspect(&moved), LinkState::OwnedStale);
    }

    #[test]
    fn owned_marker_with_a_user_repointed_link_is_foreign_not_stale() {
        let x = PathBuf::from("/home/me/old/runtime/gents");
        let y = PathBuf::from("/home/me/mine/gents");
        let mut repointed = owned_inputs(symlink_facts(&y, true, InstallOwner::Manual));
        if let MarkerRead::Supported(own) = &mut repointed.own_marker {
            own.link.target = x;
        }
        assert_eq!(inspect(&repointed), foreign_user());
    }

    #[test]
    fn link_retargeted_by_hand_is_foreign_even_with_a_marker() {
        let retargeted = owned_inputs(symlink_facts(
            Path::new("/opt/elsewhere/gents"),
            true,
            InstallOwner::Manual,
        ));
        assert_eq!(inspect(&retargeted), foreign_user());
    }

    #[test]
    fn owned_stale_when_the_link_dangles() {
        let dangling = owned_inputs(symlink_facts(
            Path::new(EXPECTED),
            false,
            InstallOwner::Manual,
        ));
        assert_eq!(inspect(&dangling), LinkState::OwnedStale);
    }

    #[test]
    fn owned_stale_when_the_marker_names_another_runtime_path() {
        let mut stale = owned_inputs(symlink_facts(
            Path::new(EXPECTED),
            true,
            InstallOwner::Manual,
        ));
        if let MarkerRead::Supported(own) = &mut stale.own_marker {
            own.runtime.path = PathBuf::from("/old/home/runtime/gents");
        }
        assert_eq!(inspect(&stale), LinkState::OwnedStale);
    }

    #[test]
    fn link_targets_are_compared_as_exact_strings_not_by_components() {
        let mut doubled = owned_inputs(symlink_facts(
            Path::new("/home/me/.local/share/gents/desktop//runtime/gents"),
            true,
            InstallOwner::Manual,
        ));
        if let MarkerRead::Supported(own) = &mut doubled.own_marker {
            own.link.target = PathBuf::from("/home/me/.local/share/gents/desktop/runtime/gents");
        }
        assert_eq!(inspect(&doubled), foreign_user());
    }

    #[test]
    fn relative_symlink_is_foreign_even_if_it_resolves_to_the_expected_copy() {
        let relative = owned_inputs(symlink_facts(
            Path::new("../desktop/runtime/gents"),
            true,
            InstallOwner::Manual,
        ));
        assert_eq!(inspect(&relative), foreign_user());
    }

    #[test]
    fn link_removed_when_the_marker_is_valid_and_the_link_is_gone() {
        let removed = owned_inputs(LinkFacts::Absent);
        assert_eq!(inspect(&removed), LinkState::LinkRemoved);
    }

    #[test]
    fn adoptable_link_when_there_is_no_marker_and_the_target_is_exact() {
        let adoptable = inputs(
            MarkerRead::Absent,
            symlink_facts(Path::new(EXPECTED), true, InstallOwner::Manual),
        );
        assert_eq!(inspect(&adoptable), LinkState::AdoptableLink);
    }

    #[test]
    fn dangling_exact_target_without_marker_is_adoptable_after_a_full_reset() {
        let reset = inputs(
            MarkerRead::Absent,
            symlink_facts(Path::new(EXPECTED), false, InstallOwner::Manual),
        );
        assert_eq!(inspect(&reset), LinkState::AdoptableLink);
    }

    #[test]
    fn corrupt_marker_blocks_adoption_and_reports_unreadable() {
        let corrupt = parse_marker("{\"schema\": ");
        let exact = inputs(
            corrupt.clone(),
            symlink_facts(Path::new(EXPECTED), true, InstallOwner::Manual),
        );
        assert_eq!(inspect(&exact), LinkState::MarkerUnreadable);

        let other = inputs(
            corrupt,
            symlink_facts(
                Path::new("/opt/elsewhere/gents"),
                true,
                InstallOwner::Manual,
            ),
        );
        assert_eq!(inspect(&other), LinkState::MarkerUnreadable);
    }

    #[test]
    fn no_adoption_of_a_different_target_without_marker() {
        let foreign = inputs(
            MarkerRead::Absent,
            symlink_facts(
                Path::new("/opt/elsewhere/gents"),
                true,
                InstallOwner::Manual,
            ),
        );
        assert_eq!(inspect(&foreign), foreign_user());
    }

    #[test]
    fn dangling_foreign_link_without_marker_is_foreign() {
        let dangling = inputs(
            MarkerRead::Absent,
            symlink_facts(Path::new("/opt/gone/gents"), false, InstallOwner::Manual),
        );
        assert_eq!(inspect(&dangling), foreign_user());
    }

    #[test]
    fn symlink_into_homebrew_is_foreign_homebrew() {
        let brew = inputs(
            MarkerRead::Absent,
            symlink_facts(
                Path::new("/usr/local/Cellar/gents/1.0/bin/gents"),
                true,
                InstallOwner::Homebrew {
                    formula: Some("gents".to_owned()),
                },
            ),
        );
        assert_eq!(
            inspect(&brew),
            LinkState::ForeignSymlink {
                resolves_into: ResolvesInto::Homebrew
            }
        );
    }

    #[test]
    fn regular_file_and_directory_at_the_link_are_foreign_files() {
        let file = inputs(MarkerRead::Absent, LinkFacts::NotSymlink);
        assert_eq!(inspect(&file), LinkState::ForeignFile);
    }

    #[test]
    fn a_file_replacing_a_marked_link_is_foreign_and_the_marker_is_not_proof() {
        let replaced = owned_inputs(LinkFacts::NotSymlink);
        assert_eq!(inspect(&replaced), LinkState::ForeignFile);
    }

    #[test]
    fn marker_whose_link_target_differs_does_not_prove_ownership() {
        let mut other_target = owned_inputs(symlink_facts(
            Path::new(EXPECTED),
            true,
            InstallOwner::Manual,
        ));
        if let MarkerRead::Supported(own) = &mut other_target.own_marker {
            own.link.target = PathBuf::from("/recorded/elsewhere");
        }
        assert_eq!(inspect(&other_target), foreign_user());
    }

    #[test]
    fn link_into_another_desktop_home_is_other_install() {
        let base = owned_inputs(symlink_facts(
            Path::new("/dev/other-home/runtime/gents"),
            true,
            InstallOwner::Manual,
        ));
        let other_home = PathBuf::from("/dev/other-home");
        let other_marker = marker(
            &other_home,
            &base.link_path,
            Path::new("/dev/other-home/runtime/gents"),
            Path::new("/dev/other-home/runtime/gents"),
        );
        let mut inputs = base;
        if let LinkFacts::Symlink(link) = &mut inputs.link {
            link.target_marker = supported(other_marker);
        }
        assert_eq!(inspect(&inputs), LinkState::OtherInstall);
    }

    #[test]
    fn newer_marker_is_marker_newer_whatever_the_link_is() {
        let newer = MarkerRead::Newer {
            schema_version: 2,
            runtime_path: PathBuf::from(EXPECTED),
        };
        let cases = [
            LinkFacts::Absent,
            LinkFacts::NotSymlink,
            symlink_facts(Path::new(EXPECTED), true, InstallOwner::Manual),
            symlink_facts(
                Path::new("/opt/elsewhere/gents"),
                true,
                InstallOwner::Manual,
            ),
        ];
        for link in cases {
            assert_eq!(
                inspect(&inputs(newer.clone(), link)),
                LinkState::MarkerNewer
            );
        }
    }

    #[test]
    fn create_collision_is_success_only_when_the_winner_left_a_current_link() {
        assert_eq!(
            after_create_collision(LinkState::Current),
            CollisionOutcome::Success
        );
        assert_eq!(
            after_create_collision(LinkState::ForeignFile),
            CollisionOutcome::Stop(LinkState::ForeignFile)
        );
        assert_eq!(
            after_create_collision(foreign_user()),
            CollisionOutcome::Stop(foreign_user())
        );
    }

    #[test]
    fn plan_matches_actions_for_every_state() {
        let cases = [
            (
                LinkState::Absent,
                Trigger::Automatic,
                LinkAction::Create,
                true,
            ),
            (
                LinkState::Absent,
                Trigger::UserRepair,
                LinkAction::Create,
                true,
            ),
            (
                LinkState::Current,
                Trigger::Automatic,
                LinkAction::Leave,
                true,
            ),
            (
                LinkState::OwnedStale,
                Trigger::Automatic,
                LinkAction::Retarget,
                true,
            ),
            (
                LinkState::AdoptableLink,
                Trigger::Automatic,
                LinkAction::Leave,
                true,
            ),
            (
                LinkState::OtherInstall,
                Trigger::Automatic,
                LinkAction::Leave,
                false,
            ),
            (
                LinkState::MarkerNewer,
                Trigger::UserRepair,
                LinkAction::Leave,
                false,
            ),
            (
                LinkState::ForeignFile,
                Trigger::UserRepair,
                LinkAction::RefuseForeign,
                false,
            ),
            (
                foreign_user(),
                Trigger::Automatic,
                LinkAction::RefuseForeign,
                false,
            ),
        ];
        for (state, trigger, link, write_marker) in cases {
            assert_eq!(
                plan(&state, trigger),
                LinkDecision { link, write_marker },
                "{state:?} {trigger:?}"
            );
        }
    }

    #[test]
    fn repair_recreates_a_removed_link_but_automatic_leaves_it() {
        assert_eq!(
            plan(&LinkState::LinkRemoved, Trigger::Automatic),
            LinkDecision {
                link: LinkAction::Leave,
                write_marker: false,
            }
        );
        assert_eq!(
            plan(&LinkState::LinkRemoved, Trigger::UserRepair),
            LinkDecision {
                link: LinkAction::Create,
                write_marker: true,
            }
        );
    }

    #[cfg(unix)]
    mod observed {
        use super::*;

        struct Fixture {
            _root: tempfile::TempDir,
            home: PathBuf,
            copy: PathBuf,
            link: PathBuf,
        }

        fn fixture() -> Fixture {
            let root = tempfile::tempdir().expect("tempdir");
            let home = root.path().join("desktop");
            let copy = home.join("runtime").join("gents");
            let link = root.path().join("bin").join("gents");
            write(&copy, "binary");
            fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
            Fixture {
                _root: root,
                home,
                copy,
                link,
            }
        }

        fn write(path: &Path, text: &str) {
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, text).expect("write");
        }

        fn write_own_marker(f: &Fixture, runtime: &Path, link_target: &Path) {
            let text = serde_json::to_string(&marker(&f.home, &f.link, runtime, link_target))
                .expect("marker json");
            write(&marker_path_in_desktop_home(&f.home), &text);
        }

        fn observe(f: &Fixture) -> LinkState {
            let inputs = observe_link(&f.link, &f.copy, &f.home).expect("observe");
            inspect(&inputs)
        }

        #[test]
        fn observed_absent_with_nothing_on_disk() {
            let f = fixture();
            assert_eq!(observe(&f), LinkState::Absent);
        }

        #[test]
        fn observed_current_after_marker_and_link_are_in_place() {
            let f = fixture();
            write_own_marker(&f, &f.copy, &f.copy);
            std::os::unix::fs::symlink(&f.copy, &f.link).expect("symlink");
            assert_eq!(observe(&f), LinkState::Current);
        }

        #[test]
        fn observed_link_removed_when_marker_stays_and_link_is_deleted() {
            let f = fixture();
            write_own_marker(&f, &f.copy, &f.copy);
            assert_eq!(observe(&f), LinkState::LinkRemoved);
        }

        #[test]
        fn observed_owned_stale_when_the_copy_is_gone() {
            let f = fixture();
            write_own_marker(&f, &f.copy, &f.copy);
            std::os::unix::fs::symlink(&f.copy, &f.link).expect("symlink");
            fs::remove_file(&f.copy).expect("remove copy");
            assert_eq!(observe(&f), LinkState::OwnedStale);
        }

        #[test]
        fn observed_adoptable_for_a_dangling_exact_target_without_marker() {
            let f = fixture();
            std::os::unix::fs::symlink(&f.copy, &f.link).expect("symlink");
            fs::remove_file(&f.copy).expect("remove copy");
            assert_eq!(observe(&f), LinkState::AdoptableLink);
        }

        #[test]
        fn observed_user_repointed_link_is_foreign_and_untouched() {
            let f = fixture();
            write_own_marker(&f, &f.copy, &f.copy);
            let user_file = f._root.path().join("mine").join("gents");
            write(&user_file, "mine");
            std::os::unix::fs::symlink(&user_file, &f.link).expect("symlink");
            assert_eq!(observe(&f), foreign_user());
            assert_eq!(
                fs::read_link(&f.link).expect("readlink"),
                user_file,
                "observation must not touch the link"
            );
        }

        #[test]
        fn observed_relative_symlink_to_the_copy_is_foreign() {
            let f = fixture();
            write_own_marker(&f, &f.copy, &f.copy);
            std::os::unix::fs::symlink("../desktop/runtime/gents", &f.link).expect("symlink");
            assert_eq!(observe(&f), foreign_user());
        }

        #[test]
        fn observed_symlinked_home_is_current_when_every_path_is_written_the_same_way() {
            let root = tempfile::tempdir().expect("tempdir");
            let real_home = root.path().join("real-home");
            let real_copy = real_home.join("runtime").join("gents");
            write(&real_copy, "binary");
            let link_home = root.path().join("home-link");
            std::os::unix::fs::symlink(&real_home, &link_home).expect("symlink home");
            let copy_via_link = link_home.join("runtime").join("gents");
            let link = root.path().join("bin").join("gents");
            fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
            std::os::unix::fs::symlink(&copy_via_link, &link).expect("symlink");
            let text =
                serde_json::to_string(&marker(&link_home, &link, &copy_via_link, &copy_via_link))
                    .expect("marker json");
            write(&marker_path_in_desktop_home(&link_home), &text);

            let inputs = observe_link(&link, &copy_via_link, &link_home).expect("observe");
            assert_eq!(inspect(&inputs), LinkState::Current);
        }

        #[test]
        fn observed_foreign_symlink_to_a_user_file() {
            let f = fixture();
            let user_file = f._root.path().join("mine").join("gents");
            write(&user_file, "mine");
            std::os::unix::fs::symlink(&user_file, &f.link).expect("symlink");
            assert_eq!(observe(&f), foreign_user());
        }

        #[test]
        fn observed_foreign_symlink_into_a_cellar() {
            let f = fixture();
            let cellar = f
                ._root
                .path()
                .join("Cellar")
                .join("gents")
                .join("1.0")
                .join("bin")
                .join("gents");
            write(&cellar, "brew");
            std::os::unix::fs::symlink(&cellar, &f.link).expect("symlink");
            assert_eq!(
                observe(&f),
                LinkState::ForeignSymlink {
                    resolves_into: ResolvesInto::Homebrew
                }
            );
        }

        #[test]
        fn observed_foreign_file_and_directory_at_the_link() {
            let f = fixture();
            write(&f.link, "user file");
            assert_eq!(observe(&f), LinkState::ForeignFile);

            fs::remove_file(&f.link).expect("remove");
            fs::create_dir(&f.link).expect("mkdir");
            assert_eq!(observe(&f), LinkState::ForeignFile);
        }

        #[test]
        fn observed_other_install_names_the_other_home_marker_beside_the_target() {
            let f = fixture();
            let other_home = f._root.path().join("dev-home");
            let other_copy = other_home.join("runtime").join("gents");
            write(&other_copy, "dev build");
            let other_marker = marker(&other_home, &f.link, &other_copy, &other_copy);
            write(
                &marker_path_beside(&other_copy),
                &serde_json::to_string(&other_marker).expect("json"),
            );
            std::os::unix::fs::symlink(&other_copy, &f.link).expect("symlink");
            assert_eq!(observe(&f), LinkState::OtherInstall);
        }

        #[test]
        fn observed_newer_marker_wins() {
            let f = fixture();
            let text = serde_json::json!({
                "schema": MARKER_SCHEMA,
                "schema_version": 3,
                "owner": MARKER_OWNER_DESKTOP_APP,
                "runtime": {"path": f.copy},
            })
            .to_string();
            write(&marker_path_in_desktop_home(&f.home), &text);
            std::os::unix::fs::symlink(&f.copy, &f.link).expect("symlink");
            assert_eq!(observe(&f), LinkState::MarkerNewer);
        }

        #[test]
        fn observed_unreadable_marker_leaves_link_and_marker_untouched() {
            let f = fixture();
            write(&marker_path_in_desktop_home(&f.home), "not valid json");
            assert_eq!(observe(&f), LinkState::MarkerUnreadable);
            assert_eq!(
                plan(&LinkState::MarkerUnreadable, Trigger::Automatic),
                LinkDecision {
                    link: LinkAction::Leave,
                    write_marker: false,
                }
            );
            assert_eq!(
                plan(&LinkState::MarkerUnreadable, Trigger::UserRepair),
                LinkDecision {
                    link: LinkAction::Leave,
                    write_marker: false,
                }
            );
        }

        #[test]
        fn observed_marker_file_name_is_the_contract_name() {
            let f = fixture();
            assert!(marker_path_in_desktop_home(&f.home)
                .ends_with(Path::new("runtime").join(MARKER_FILE_NAME)));
        }
    }
}
