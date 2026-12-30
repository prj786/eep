//! Found apps, in a throwaway home and /usr/share.

use super::*;

/// A throwaway tree: a home and a /usr/share, removed on drop.
struct T {
    root: PathBuf,
    p: Paths,
    dirs: Dirs,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn setup(name: &str) -> T {
    let root = std::env::temp_dir().join(format!("eep-system-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let r = root.as_path();
    let me = crate::paths::my_uid();
    let p = Paths {
        apps: r.join("Applications"),
        home_apps: r.join("home/Applications"),
        entries: r.join("usr/share/applications"),
        owner: me,
        me,
        cache: r.join("home/.cache/eep"),
        roots: r.join("home/.local/state/eep/roots"),
        data: r.join("home/.local/share/eep"),
        launchers: r.join("home/.local/share/applications"),
        config: r.join("home/.config/eep"),
        local_cache: r.join("var/cache/eep/local"),
        driver_farm: r.join("var/lib/eep/opengl-driver"),
        runtime: r.join("run/eep"),
    };
    let dirs = Dirs {
        user: p.launchers.clone(),
        system: vec![r.join("usr/share/applications")],
        icons: vec![r.join("usr/share/icons")],
        pixmaps: vec![r.join("usr/share/pixmaps")],
        theme: None,
        toolbox: r.join("home/.local/share/JetBrains/Toolbox/state.json"),
        ours: vec![p.data.join(card::APPIMAGE_DIR), p.apps.clone()],
    };
    for d in [&p.apps, &dirs.user, &dirs.system[0]] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    T { root, p, dirs }
}

fn entry(name: &str, extra: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName={name}\nExec={name} %U\nIcon=app\n{extra}")
}

fn no_owners(_: &[PathBuf]) -> HashMap<PathBuf, (String, String)> {
    HashMap::new()
}

fn owners(files: &[PathBuf]) -> HashMap<PathBuf, (String, String)> {
    files
        .iter()
        .map(|f| (f.clone(), ("gimp".to_owned(), "3.2.8-1".to_owned())))
        .collect()
}

fn cards_of(t: &T) -> Vec<Card> {
    cards::all(&t.p).0.into_iter().map(|f| f.card).collect()
}

/// Desktop ids the launcher shows.
fn shown(t: &T) -> Vec<String> {
    scan(&t.dirs)
        .into_iter()
        .filter(|(_, paths)| read(&paths[0]).is_some_and(|x| look(&x, &t.dirs) == Look::App))
        .map(|(e, _)| e)
        .collect()
}

fn run(t: &T, o: &Owners) -> Report {
    pass_with(&t.p, &t.dirs, true, o).expect("pass")
}

#[test]
fn finds_hides_shows_and_forgets() {
    let t = setup("cycle");
    let sys = t.dirs.system[0].join("gimp.desktop");
    std::fs::write(&sys, entry("GIMP", "")).expect("write");
    let helper = entry("Helper", "NoDisplay=true\n");
    std::fs::write(t.dirs.system[0].join("helper.desktop"), helper).expect("write");
    let gone = entry("Broken", "TryExec=/nonexistent/AppRun\n");
    std::fs::write(t.dirs.system[0].join("broken.desktop"), gone).expect("write");
    // another app's entry (Mobile's phone apps): shown, never a card
    let phone = entry("WhatsApp", "X-Eep-Skip=true\n");
    std::fs::write(
        t.dirs.user.join("ewe-mobile-app-com.whatsapp.desktop"),
        phone,
    )
    .expect("write");
    let icon = t.dirs.icons[0].join("hicolor/scalable/apps/app.svg");
    std::fs::create_dir_all(icon.parent().expect("dir")).expect("mkdir");
    std::fs::write(&icon, "<svg/>").expect("icon");

    assert_eq!(run(&t, &owners).found, vec!["GIMP"]);
    let c = cards_of(&t).remove(0);
    assert_eq!(c.id, "sys-gimp");
    assert_eq!(c.source, Source::System);
    assert_eq!(c.package.as_deref(), Some("gimp"));
    assert_eq!(c.version, "3.2.8-1");
    assert_eq!(c.icon_type.as_deref(), Some("image/svg+xml"));
    assert!(t.p.apps.join("GIMP.eep").is_file());
    assert!(run(&t, &owners).is_empty(), "a second pass changes nothing");

    // the card goes to the Trash: the app leaves the launcher, its
    // entry still opens files (NoDisplay, not Hidden)
    std::fs::remove_file(t.p.apps.join("GIMP.eep")).expect("rm");
    assert_eq!(run(&t, &owners).hidden, vec!["GIMP"]);
    assert!(shown(&t).is_empty());
    let copy = std::fs::read_to_string(t.dirs.user.join("gimp.desktop")).expect("copy");
    assert!(copy.contains("NoDisplay=true") && copy.contains("X-Eep-Hides=sys-gimp"));
    assert!(copy.contains("Exec=GIMP %U"));
    assert!(run(&t, &owners).is_empty(), "not found again");
    assert!(cards_of(&t).is_empty());

    // restored: shown again, eep's copy gone
    std::fs::write(t.p.apps.join("GIMP.eep"), c.to_toml()).expect("restore");
    assert_eq!(run(&t, &owners).shown, vec!["GIMP"]);
    assert!(!t.dirs.user.join("gimp.desktop").exists());
    assert_eq!(shown(&t), vec!["gimp.desktop"]);

    // uninstalled: the card goes
    std::fs::remove_file(&sys).expect("rm");
    assert_eq!(run(&t, &owners).gone, vec!["GIMP"]);
    assert!(cards_of(&t).is_empty());
}

#[test]
fn the_users_own_entry_comes_back_byte_for_byte() {
    let t = setup("own");
    let mine = t.dirs.user.join("Dota 2.desktop");
    let original = "[Desktop Entry]\r\nType=Application\r\nName=Dota 2\r\nExec=steam steam://rungameid/570\r\n# my note\r\n";
    std::fs::write(&mine, original).expect("write");
    assert_eq!(run(&t, &no_owners).found, vec!["Dota 2"]);
    let c = cards_of(&t).remove(0);
    assert_eq!(c.id, "sys-dota-2");
    assert_eq!(c.from.as_deref(), Some("steam"));

    std::fs::remove_file(t.p.apps.join("Dota 2.eep")).expect("rm");
    assert_eq!(run(&t, &no_owners).hidden, vec!["Dota 2"]);
    assert!(shown(&t).is_empty());
    let stash = std::fs::read_to_string(t.p.hidden().join("Dota 2.desktop")).expect("stash");
    assert_eq!(stash, original);
    // a lost found.json: eep's mark still knows the app is hidden
    std::fs::remove_file(found_file(&t.p)).expect("rm");
    assert!(run(&t, &no_owners).is_empty());
    assert!(shown(&t).is_empty());

    std::fs::write(t.p.apps.join("Dota 2.eep"), c.to_toml()).expect("restore");
    assert_eq!(run(&t, &no_owners).shown, vec!["Dota 2"]);
    assert_eq!(std::fs::read_to_string(&mine).expect("back"), original);
    assert!(!t.p.hidden().join("Dota 2.desktop").exists());
}

#[test]
fn an_eep_app_takes_the_place_of_a_found_one() {
    let t = setup("shadow");
    std::fs::write(t.dirs.system[0].join("gimp.desktop"), entry("GIMP", "")).expect("write");
    run(&t, &no_owners);
    assert_eq!(cards_of(&t).len(), 1);
    // eep installs GIMP from the cache under the same desktop id
    let eep_entry = entry("GIMP", "X-Eep-Id=gimp\n");
    std::fs::write(t.dirs.user.join("gimp.desktop"), eep_entry).expect("write");
    assert_eq!(run(&t, &no_owners).gone, vec!["GIMP"]);
    assert!(cards_of(&t).is_empty());
}

#[test]
fn a_package_update_while_hidden_stays_hidden() {
    let t = setup("update");
    let sys = t.dirs.system[0].join("vlc.desktop");
    std::fs::write(&sys, entry("VLC", "")).expect("write");
    run(&t, &no_owners);
    std::fs::remove_file(t.p.apps.join("VLC.eep")).expect("rm");
    run(&t, &no_owners);
    // pacman writes a new entry (a later mtime)
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&sys, entry("VLC", "Comment=new\n")).expect("write");
    run(&t, &no_owners);
    let copy = std::fs::read_to_string(t.dirs.user.join("vlc.desktop")).expect("copy");
    assert!(copy.contains("Comment=new") && copy.contains("NoDisplay=true"));
    assert!(shown(&t).is_empty());
    // uninstalled while hidden: eep's copy goes too
    std::fs::remove_file(&sys).expect("rm");
    assert_eq!(run(&t, &no_owners).gone, vec!["VLC"]);
    assert!(!t.dirs.user.join("vlc.desktop").exists());
}

#[test]
fn foreign_cards_are_left_alone() {
    let t = setup("foreign");
    let c = Card::parse(
        "eep = 0\nid = \"sys-zed\"\nname = \"Zed\"\nsource = \"system\"\n\
         entry = \"dev.zed.Zed.desktop\"\ninstalled = 2026-11-23T10:00:00Z\n",
    )
    .expect("card");
    std::fs::write(t.p.apps.join("Zed.eep"), c.to_toml()).expect("write");
    assert!(run(&t, &no_owners).is_empty());
    assert!(t.p.apps.join("Zed.eep").is_file());
}

#[test]
fn someone_elses_entry_is_never_deleted() {
    let t = setup("others");
    let theirs = t.dirs.user.join("x.desktop");
    std::fs::write(&theirs, entry("X", "NoDisplay=true\n")).expect("write");
    assert!(remove_ours(&theirs, "sys-x").is_ok());
    assert!(theirs.is_file());
    assert!(unhide(&t.p, &t.dirs, "sys-x", "x.desktop").is_ok());
    assert!(theirs.is_file());
}

#[test]
fn a_broken_card_or_a_moved_folder_hides_nothing() {
    let t = setup("broken");
    std::fs::write(t.dirs.system[0].join("vlc.desktop"), entry("VLC", "")).expect("write");
    run(&t, &no_owners);
    // a typo in the card: its id still reads, the app stays
    let card = t.p.apps.join("VLC.eep");
    let text = std::fs::read_to_string(&card).expect("card");
    std::fs::write(
        &card,
        text.replace("source = \"system\"", "source = \"sytsem\""),
    )
    .expect("typo");
    assert!(run(&t, &no_owners).is_empty());
    assert_eq!(shown(&t), vec!["vlc.desktop"]);
    // not TOML at all: nothing is hidden while it is broken
    std::fs::write(&card, "id = \"sys-vlc").expect("broken");
    assert!(run(&t, &no_owners).is_empty());
    assert_eq!(shown(&t), vec!["vlc.desktop"]);
    // the folder moved away: nothing changes, and it isn't made again
    std::fs::remove_file(&card).expect("rm");
    let moved = t.root.join("Applications-old");
    std::fs::rename(&t.p.apps, &moved).expect("mv");
    assert!(run(&t, &no_owners).is_empty());
    assert!(!t.p.apps.exists());
    assert_eq!(shown(&t), vec!["vlc.desktop"]);
}

/// An app in its bundle in the apps folder has its card: the launcher
/// entry it names is claimed, never found — and what hid a found app of
/// that entry for this user goes, so the bundle's app shows.
#[test]
fn a_bundles_launcher_entry_never_gets_a_found_card() {
    let t = setup("bundled");
    std::fs::write(t.dirs.system[0].join("gimp.desktop"), entry("GIMP", "")).expect("write");
    std::fs::write(t.dirs.system[0].join("vlc.desktop"), entry("VLC", "")).expect("write");
    assert_eq!(run(&t, &no_owners).found, vec!["GIMP", "VLC"]);
    std::fs::remove_file(t.p.apps.join("GIMP.eep")).expect("rm");
    assert_eq!(run(&t, &no_owners).hidden, vec!["GIMP"]);
    // GIMP lives in its bundle now (`eep install gimp`): its entry is the bundle's
    let gimp = Card {
        source: Source::Arch,
        package: Some("gimp".into()),
        entry: Some("gimp.desktop".into()),
        ..Card::new("gimp", "GIMP").expect("card")
    };
    crate::cards::tests::bundle(&t.p, &gimp);
    assert_eq!(run(&t, &no_owners).gone, vec!["GIMP"]);
    assert!(
        shown(&t).contains(&"gimp.desktop".to_owned()),
        "not hidden any more"
    );
    assert!(run(&t, &no_owners).is_empty(), "never found again");
    let ids: Vec<String> = cards_of(&t)
        .into_iter()
        .filter(Card::is_system)
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, ["sys-vlc"]);
    // an AppImage's bundle: the entry its helper made is claimed too
    std::fs::write(t.dirs.system[0].join("zen.desktop"), entry("Zen", "")).expect("write");
    let zen = crate::cards::tests::bundle(
        &t.p,
        &Card {
            source: Source::Appimage,
            ..Card::new("zen", "Zen").expect("card")
        },
    );
    std::fs::create_dir_all(zen.join("share/applications")).expect("mkdir");
    std::fs::write(zen.join("share/applications/zen.desktop"), "").expect("entry");
    assert!(run(&t, &no_owners).found.is_empty());
}

/// The apps folder is every user's: a found app's card another user's eep
/// wrote can't be taken out by this one (only its owner may, in a sticky
/// folder). That is no reason for this user's pass to fail.
#[test]
fn another_users_card_that_cannot_be_taken_out() {
    use std::os::unix::fs::PermissionsExt;
    let t = setup("theirs");
    let sys = t.dirs.system[0].join("vlc.desktop");
    std::fs::write(&sys, entry("VLC", "")).expect("write");
    run(&t, &no_owners);
    // uninstalled, and the card is out of this user's reach
    std::fs::remove_file(&sys).expect("rm");
    let mode = |m| std::fs::Permissions::from_mode(m);
    std::fs::set_permissions(&t.p.apps, mode(0o555)).expect("chmod");
    let r = pass_with(&t.p, &t.dirs, true, &no_owners);
    std::fs::set_permissions(&t.p.apps, mode(0o755)).expect("chmod");
    assert_eq!(r.expect("the pass goes on").gone, vec!["VLC"]);
    assert!(run(&t, &no_owners).is_empty(), "and is not repeated");
}

#[test]
fn ids() {
    let none = BTreeSet::new();
    assert_eq!(make_id("org.gimp.GIMP.desktop", &none), "sys-org-gimp-gimp");
    assert_eq!(make_id("Dota 2.desktop", &none), "sys-dota-2");
    assert_eq!(make_id("..desktop", &none), "sys-app");
    let taken: BTreeSet<String> = ["sys-dota-2".to_owned()].into();
    assert_eq!(make_id("dota-2.desktop", &taken), "sys-dota-2-2");
    let long = format!("{}.desktop", "a".repeat(100));
    let id = make_id(&long, &none);
    assert!(id.len() <= 64 && eep_core::valid_id(&id), "{id}");
}

/// Toolbox's state file, saying it installed `RustRover` `version` in `dir`.
fn toolbox_state(t: &T, dir: &Path, version: &str) {
    std::fs::create_dir_all(t.dirs.toolbox.parent().expect("dir")).expect("mkdir");
    let state = serde_json::json!({ "version": 1, "tools": [{
        "toolId": "RustRover", "displayName": "RustRover", "displayVersion": version,
        "installLocation": dir, "launchCommand": dir.join("bin/rustrover"),
    }]});
    std::fs::write(&t.dirs.toolbox, state.to_string()).expect("state");
}

fn toolbox_entry(name: &str, dir: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec=\"{}\" %u\nIcon=app\nStartupWMClass=jetbrains-rustrover\n",
        dir.join("bin/rustrover").display()
    )
}

#[test]
fn an_ide_toolbox_installed_is_named_as_toolbox_says() {
    let t = setup("toolbox");
    let dir = t
        .root
        .join("home/.local/share/JetBrains/Toolbox/apps/rustrover");
    let file = t.dirs.user.join("jetbrains-rustrover-207232cb.desktop");
    toolbox_state(&t, &dir, "2026.2.4");
    std::fs::write(&file, toolbox_entry("RustRover 2026.2.4", &dir)).expect("entry");
    assert_eq!(run(&t, &no_owners).found, vec!["RustRover"]);
    let c = cards_of(&t).remove(0);
    assert_eq!(c.id, "sys-jetbrains-rustrover-207232cb");
    assert_eq!(c.from.as_deref(), Some("toolbox"));
    assert_eq!(c.name, "RustRover");
    assert_eq!(c.version, "2026.2.4");
    assert!(t.p.apps.join("RustRover.eep").is_file());
    assert!(
        run(&t, &no_owners).is_empty(),
        "a second pass changes nothing"
    );

    // Toolbox updated it: the card follows, under the same name
    toolbox_state(&t, &dir, "2026.3");
    std::fs::write(&file, toolbox_entry("RustRover 2026.3", &dir)).expect("entry");
    run(&t, &no_owners);
    let c = cards_of(&t).remove(0);
    assert_eq!(
        (c.name.as_str(), c.version.as_str()),
        ("RustRover", "2026.3")
    );
    assert_eq!(cards_of(&t).len(), 1);
}

#[test]
fn a_card_found_before_toolbox_was_known_is_renamed_never_hidden() {
    let t = setup("toolbox-old");
    let dir = t
        .root
        .join("home/.local/share/JetBrains/Toolbox/apps/rustrover");
    let file = t.dirs.user.join("jetbrains-rustrover-207232cb.desktop");
    std::fs::write(&file, toolbox_entry("RustRover 2026.2.4", &dir)).expect("entry");
    // eep 0.5 found it as the user's own entry
    assert_eq!(run(&t, &no_owners).found, vec!["RustRover 2026.2.4"]);
    assert!(t.p.apps.join("RustRover 2026.2.4.eep").is_file());
    toolbox_state(&t, &dir, "2026.2.4");
    let r = run(&t, &no_owners);
    assert!(r.hidden.is_empty() && r.gone.is_empty(), "{r:?}");
    assert!(!t.p.apps.join("RustRover 2026.2.4.eep").exists());
    let c = cards_of(&t).remove(0);
    assert_eq!(c.name, "RustRover");
    assert_eq!(c.from.as_deref(), Some("toolbox"));
    assert!(t.p.apps.join("RustRover.eep").is_file());
    assert_eq!(shown(&t), vec!["jetbrains-rustrover-207232cb.desktop"]);
    assert!(run(&t, &no_owners).is_empty(), "and stays");
}

#[test]
fn ewes_apps_drop_ewe_from_their_cards() {
    let t = setup("ewe-names");
    let icon = t.dirs.icons[0].join("hicolor/scalable/apps/app.svg");
    std::fs::create_dir_all(icon.parent().expect("dir")).expect("mkdir");
    std::fs::write(&icon, "<svg/>").expect("icon");
    let file = |id: &str| t.dirs.system[0].join(format!("ewe-{id}.desktop"));
    for (id, name) in [
        ("files", "ewe Files"),
        ("sync", "ewe Sync"),
        ("safe", "ewe Safe"),
        ("web", "ewe Web"),
    ] {
        std::fs::write(file(id), entry(name, "")).expect("write");
    }
    assert_eq!(run(&t, &owners).found.len(), 4);
    let apps = &t.p.apps;
    // someone renamed one file, and gave another card a name of their own
    std::fs::rename(apps.join("ewe Sync.eep"), apps.join("Cloud.eep")).expect("mv");
    let own = std::fs::read_to_string(apps.join("ewe Safe.eep")).expect("card");
    std::fs::write(apps.join("ewe Safe.eep"), own.replace("ewe Safe", "Vault")).expect("name");
    // the update: plain names and a new icon; ewe Web's is not here yet
    std::fs::write(&icon, "<svg id=\"new\"/>").expect("icon");
    for (id, name) in [("files", "Files"), ("sync", "Sync"), ("safe", "Safe")] {
        std::fs::write(file(id), entry(name, "")).expect("write");
    }
    let old = cards_of(&t)
        .into_iter()
        .find(|c| c.id == "sys-ewe-files")
        .expect("card");
    let r = run(&t, &owners);
    assert!(r.is_empty(), "nothing hidden, gone or found: {r:?}");
    let mut names: Vec<(String, String)> = cards::all(&t.p)
        .0
        .into_iter()
        .map(|f| {
            (
                f.file
                    .file_name()
                    .expect("name")
                    .to_string_lossy()
                    .into_owned(),
                f.card.name,
            )
        })
        .collect();
    names.sort();
    let want = [
        ("Cloud.eep", "Sync"),
        ("Files.eep", "Files"),
        ("ewe Safe.eep", "Vault"),
        ("ewe Web.eep", "ewe Web"),
    ];
    assert_eq!(names, want.map(|(f, n)| (f.to_owned(), n.to_owned())));
    let new = cards_of(&t)
        .into_iter()
        .find(|c| c.id == "sys-ewe-files")
        .expect("card");
    assert_ne!(new.icon_data, old.icon_data, "the new icon");
    assert_eq!((new.package, new.installed), (old.package, old.installed));
    assert_eq!(shown(&t).len(), 4, "every app is still in the launcher");
    assert!(
        run(&t, &owners).is_empty() && cards_of(&t).len() == 4,
        "and stays"
    );
}

#[test]
fn an_entry_of_an_app_eep_keeps_is_never_found() {
    let t = setup("ours");
    // JetBrains Toolbox (unpacked by eep for this user) wrote its own entry
    // over eep's: still eep's app, no second card
    let tree = t.p.data.join("appimage/jetbrains-toolbox/0123456789abcdef");
    let own = format!(
        "[Desktop Entry]\nType=Application\nName=JetBrains Toolbox\nExec={}/bin/jetbrains-toolbox %u\n",
        tree.display()
    );
    std::fs::write(t.dirs.user.join("jetbrains-toolbox.desktop"), own).expect("entry");
    assert!(run(&t, &no_owners).found.is_empty());
    assert!(cards_of(&t).is_empty());
}
