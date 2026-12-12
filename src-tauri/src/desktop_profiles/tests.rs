use super::*;
use crate::database::Database;
use crate::test_support::EnvVars;
use tempfile::TempDir;

/// Isolated app config dir + LOCALAPPDATA, so the real profiles are never touched.
struct Sandbox {
    _env: EnvVars,
    home: TempDir,
    local: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let home = TempDir::new().expect("home");
        let local = TempDir::new().expect("local");
        let env = EnvVars::new()
            .set("CC_SWITCH_TEST_HOME", home.path())
            .set("LOCALAPPDATA", local.path());
        Self {
            _env: env,
            home,
            local,
        }
    }
    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }
}

fn add(name: &str, root: &Path) -> Result<(), String> {
    save_desktop_profile(
        None,
        name.into(),
        Some(root.to_string_lossy().into_owned()),
        false,
    )
    .map(|_| ())
}
use std::path::Path;

#[test]
#[serial_test::serial]
fn three_profiles_are_independent_and_survive_a_restart() {
    let sb = Sandbox::new();
    for n in ["One", "Two", "Three"] {
        add(n, &sb.dir(n)).expect(n);
    }
    // "Restart": the list only lives in the JSON file, so a fresh read is the reload.
    let list = desktop_profiles().unwrap();
    assert_eq!(list.len(), 3);
    let ids: std::collections::HashSet<_> = list.iter().map(|p| &p.id).collect();
    assert_eq!(ids.len(), 3, "stable, unique ids");
    let roots: std::collections::HashSet<_> = list.iter().map(|p| &p.root).collect();
    assert_eq!(roots.len(), 3, "independent directories");
    assert_eq!(
        list.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["One", "Two", "Three"]
    );
    let srcs = sources();
    assert_eq!(srcs.len(), 6, "Code + Usage per profile");
    for p in &list {
        assert!(srcs
            .iter()
            .any(|(_, label)| label == &format!("desktop-profile-{}", p.id)));
    }
}

#[test]
#[serial_test::serial]
fn rejects_duplicate_names_and_directories() {
    let sb = Sandbox::new();
    add("Work", &sb.dir("a")).unwrap();
    assert!(
        add("work", &sb.dir("b")).is_err(),
        "names are case-insensitive"
    );
    assert!(add("Other", &sb.dir("a")).is_err(), "same directory twice");
    assert!(add("  ", &sb.dir("c")).is_err(), "blank name");
    assert!(add(&"x".repeat(49), &sb.dir("c")).is_err(), "name too long");
    assert_eq!(desktop_profiles().unwrap().len(), 1);
}

#[test]
#[serial_test::serial]
fn rejects_invalid_and_non_empty_directories() {
    let sb = Sandbox::new();
    assert!(add("Rel", Path::new("relative/dir")).is_err());
    assert!(
        add("Local", sb.local.path()).is_err(),
        "LOCALAPPDATA itself"
    );
    let busy = sb.dir("busy");
    fs::create_dir_all(&busy).unwrap();
    fs::write(busy.join("notes.txt"), "mine").unwrap();
    assert!(add("Busy", &busy).is_err(), "non-empty, not a profile root");
    assert!(busy.join("notes.txt").exists(), "files untouched");
    // An isolated official profile root (Claude + Code, no 3p library) is accepted.
    let official = sb.dir("official");
    fs::create_dir_all(official.join("Claude")).unwrap();
    fs::create_dir_all(official.join("Code")).unwrap();
    add("Official", &official).unwrap();
    // …but not once it already has a third-party config library.
    let used = sb.dir("used");
    fs::create_dir_all(used.join("Claude")).unwrap();
    fs::create_dir_all(used.join("Code")).unwrap();
    fs::create_dir_all(used.join("Claude-3p/configLibrary")).unwrap();
    assert!(add("Used", &used).is_err());
    assert_eq!(desktop_profiles().unwrap().len(), 1);
}

#[test]
#[serial_test::serial]
fn auto_directory_lives_under_the_ccswitch_profiles_folder() {
    let sb = Sandbox::new();
    save_desktop_profile(None, "Auto".into(), None, false).unwrap();
    let p = &desktop_profiles().unwrap()[0];
    assert!(p.root.starts_with(sb.local.path().join("CCSwitchProfiles")));
    assert!(p.root.ends_with(&p.id));
    assert!(p.root.is_dir());
}

#[test]
#[serial_test::serial]
fn unlinking_keeps_the_files() {
    let sb = Sandbox::new();
    let root = sb.dir("keep");
    add("Keep", &root).unwrap();
    fs::create_dir_all(root.join("Claude")).unwrap();
    fs::write(root.join("Claude/chat.db"), "conversation").unwrap();
    let id = desktop_profiles().unwrap()[0].id.clone();
    save_desktop_profile(Some(id), "Keep".into(), None, true).unwrap();
    assert!(desktop_profiles().unwrap().is_empty());
    assert_eq!(
        fs::read(root.join("Claude/chat.db")).unwrap(),
        b"conversation"
    );
    // The folder is no longer claimed, but it is not empty, so it can't be reused blindly.
    assert!(add("Again", &root).is_err());
}

#[test]
#[serial_test::serial]
fn rename_and_unknown_ids() {
    let sb = Sandbox::new();
    add("A", &sb.dir("a")).unwrap();
    add("B", &sb.dir("b")).unwrap();
    let list = desktop_profiles().unwrap();
    save_desktop_profile(Some(list[0].id.clone()), "A2".into(), None, false).unwrap();
    assert!(
        save_desktop_profile(Some(list[0].id.clone()), "b".into(), None, false).is_err(),
        "rename onto an existing name"
    );
    assert!(save_desktop_profile(Some("nope".into()), "X".into(), None, false).is_err());
    assert!(save_desktop_profile(None, "X".into(), None, true).is_err());
    assert_eq!(desktop_profiles().unwrap()[0].name, "A2");
    assert_eq!(desktop_profiles().unwrap()[0].root, list[0].root);
}

#[test]
#[serial_test::serial]
fn a_profile_file_from_before_options_still_loads() {
    let _sb = Sandbox::new();
    let legacy = r#"[{"id":"11111111-1111-1111-1111-111111111111","name":"Old","root":"C:/Old"}]"#;
    fs::create_dir_all(file().parent().unwrap()).unwrap();
    fs::write(file(), legacy).unwrap();
    let list = desktop_profiles().unwrap();
    assert!(list[0].options == Options::default());
    assert!(!list[0].options.routed());
    // Unknown future fields in options are ignored, partial options get defaults.
    let newer = r#"[{"id":"x","name":"N","root":"C:/N","options":{"mode":"route","hidden":true,"later":1}}]"#;
    fs::write(file(), newer).unwrap();
    let o = &desktop_profiles().unwrap()[0].options;
    assert!(o.routed() && o.hidden && o.restart.is_empty());
}

#[test]
#[serial_test::serial]
fn ordering_clamps_and_non_routing_edits_do_not_report_a_change() {
    let sb = Sandbox::new();
    let db = Database::memory().unwrap();
    for n in ["A", "B", "C"] {
        add(n, &sb.dir(n)).unwrap();
    }
    let names = || {
        desktop_profiles()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect::<Vec<_>>()
    };
    let list = desktop_profiles().unwrap();
    let (a, c) = (list[0].clone(), list[2].clone());
    assert!(!routing::commit(&db, a.id.clone(), a.options.clone(), -1).unwrap());
    assert_eq!(names(), ["A", "B", "C"], "first item can't move up");
    assert!(!routing::commit(&db, a.id.clone(), a.options.clone(), 1).unwrap());
    assert_eq!(names(), ["B", "A", "C"]);
    assert!(!routing::commit(&db, c.id.clone(), c.options.clone(), 5).unwrap());
    assert_eq!(names(), ["B", "A", "C"], "last item can't move down");
    let mut hidden = c.options.clone();
    hidden.hidden = true;
    hidden.restart = "ask".into();
    assert!(
        !routing::commit(&db, c.id.clone(), hidden, 0).unwrap(),
        "hide/restart policy never restart anything"
    );
    let saved = desktop_profiles().unwrap();
    assert!(saved[2].options.hidden && saved[2].options.restart == "ask");
    assert!(routing::commit(&db, "missing".into(), Options::default(), 0).is_err());
}

#[test]
#[serial_test::serial]
fn two_routed_profiles_get_distinct_gateway_keys_and_need_a_provider() {
    let sb = Sandbox::new();
    let db = Database::memory().unwrap();
    add("R1", &sb.dir("r1")).unwrap();
    add("R2", &sb.dir("r2")).unwrap();
    let list = desktop_profiles().unwrap();
    assert_ne!(routing::key(&list[0].id), routing::key(&list[1].id));
    for p in &list {
        let o = Options {
            mode: "route".into(),
            ..Default::default()
        };
        // No provider selected: refused, and the previous options are left on disk.
        assert!(routing::commit(&db, p.id.clone(), o, 0).is_err());
    }
    assert!(desktop_profiles()
        .unwrap()
        .iter()
        .all(|p| !p.options.routed()));
    assert!(
        routing::selection(&db, &list[0].id).is_err(),
        "inactive instance"
    );
}

#[test]
#[serial_test::serial]
fn delete_needs_the_exact_name_and_only_removes_folders_cc_switch_made() {
    let sb = Sandbox::new();
    // Automatic location: really deleted, after typing the name.
    let id = save_desktop_profile(None, "Auto".into(), None, false).unwrap();
    let root = desktop_profiles().unwrap()[0].root.clone();
    fs::write(root.join("chat.db"), "x").unwrap();
    assert!(delete_desktop_profile(id.clone(), "wrong".into()).is_err());
    assert!(root.exists() && desktop_profiles().unwrap().len() == 1);
    delete_desktop_profile(id, " Auto ".into()).unwrap();
    assert!(!root.exists() && desktop_profiles().unwrap().is_empty());

    // A folder the user picked is never deleted, even with the right name.
    let mine = sb.dir("mine");
    add("Mine", &mine).unwrap();
    fs::write(mine.join("keep.txt"), "x").unwrap();
    let id = desktop_profiles().unwrap()[0].id.clone();
    assert!(delete_desktop_profile(id, "Mine".into()).is_err());
    assert!(mine.join("keep.txt").exists());
    assert_eq!(desktop_profiles().unwrap().len(), 1, "still linked");

    // Nothing but the folder under CCSwitchProfiles: a lookalike parent is refused too.
    let fake = sb.local.path().join("CCSwitchProfiles-other").join("x");
    fs::create_dir_all(&fake).unwrap();
    assert!(managed_root(&fake).is_none());
    assert!(managed_root(&sb.local.path().join("CCSwitchProfiles")).is_none());
}

#[test]
#[serial_test::serial]
fn a_missing_folder_can_still_be_deleted_from_the_list() {
    let sb = Sandbox::new();
    let id = save_desktop_profile(None, "Gone".into(), None, false).unwrap();
    let root = desktop_profiles().unwrap()[0].root.clone();
    fs::remove_dir_all(&root).unwrap();
    let _ = &sb;
    delete_desktop_profile(id, "Gone".into()).unwrap();
    assert!(desktop_profiles().unwrap().is_empty());
}
