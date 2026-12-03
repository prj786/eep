//! What a person does — `eep install`, `eep update`, `eep remove`, a card
//! put into the folder, `eep add`, a click — with a stand-in pacman, mirror
//! and helper, in a throwaway home.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use eep_core::card::{self, Card};
use serde_json::{Value, json};
use sha2::Digest;

use super::*;
use crate::activity::{self, Activity};
use crate::appimage::tests::{fake_appimage, test_ctx, tmp};
use crate::cards::tests::{arch, bundle};
use crate::pacman::tests::{asked, asking, fake, mirror};
use crate::paths::write_atomic;
use crate::{pacman, run};

fn setup(name: &str) -> (Ctx, PathBuf) {
    let root = tmp(name);
    let mut ctx = test_ctx(&root);
    ctx.pm = fake(&ctx.p, &mirror());
    (ctx, root)
}

/// The index this eep holds, checked with the server just now (an install
/// does not ask it first).
fn index(p: &Paths, apps: Value) {
    let idx = json!({
        "eep_index": 1, "channel": "nixos-unstable", "release": "r", "rev": "x",
        "released": "2026-11-30T00:00:00Z", "pieces": {},
        "system": { "driver": [], "driver_closure": [] }, "apps": apps,
    });
    write_atomic(&p.index_file(), idx.to_string().as_bytes()).expect("index");
    write_atomic(&p.cache.join("index.meta.json"), b"{}").expect("meta");
}

fn gimp_index(p: &Paths) {
    index(
        p,
        json!({ "gimp": {
            "name": "GIMP", "kind": "gui", "source": "arch", "package": "gimp",
            "entry": "gimp.desktop"
        }}),
    );
}

fn sha(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// AppImages on a test server, by name, with the https address a card or
/// the index names them by (the download takes the test's plain http).
fn serve(files: &[(&'static str, &'static [u8])]) -> String {
    let files: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(n, b)| (format!("/{n}"), b.to_vec()))
        .collect();
    let at = crate::fetch::tests::serve(move |path| {
        files
            .iter()
            .find(|(n, _)| n == path)
            .map(|(_, b)| b.clone())
    });
    at.replacen("http://", "https://", 1)
}

fn appimage_card(id: &str, name: &str, url: &str) -> Card {
    Card {
        source: card::Source::Appimage,
        url: Some(url.into()),
        ..Card::new(id, name).expect("card")
    }
}

fn helper_lines(p: &Paths) -> String {
    asked(p).join("\n")
}

/// `eep install` of an app of Arch's repositories: downloaded by eep, into
/// its bundle through the helper; listed and offered as installed, never
/// as an update; `eep remove` takes it out through the helper again. An
/// app pacman has itself is here already, and not eep's.
#[test]
fn an_app_of_the_repositories_comes_and_goes() {
    let (ctx, root) = setup("ops-arch");
    let p = &ctx.p;
    gimp_index(p);
    let r = install(&ctx, &["gimp".into()], Fetch::default()).expect("installed");
    let folder = p.apps.join("GIMP.eep");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        (&r["card"], &r["bundle"], &r["source"]),
        (&json!(folder), &json!(true), &json!("arch"))
    );
    let card = p
        .stage()
        .join(format!("gimp.{}.card.toml", std::process::id()));
    assert_eq!(
        asked(p),
        [format!(
            "install --id gimp --name GIMP --card {} --cache {} -- gimp",
            card.display(),
            p.cache.join("pacman").display()
        )]
    );
    let l = list(&ctx, false).expect("list");
    let app = &l["apps"][0];
    assert_eq!(
        (
            &app["bundle"],
            &app["source"],
            &app["version"],
            &app["card"]
        ),
        (
            &json!(true),
            &json!("arch"),
            &json!("3.2-1"),
            &json!(folder)
        ),
        "{l}"
    );
    assert_eq!(app["present"], true);
    let a = available(&ctx).expect("available");
    let app = &a["apps"][0];
    assert_eq!(
        (&app["installed"], &app["by"], &app["update"]),
        (&json!("3.2-1"), &Value::Null, &json!(false)),
        "{a}"
    );
    // asked again: it is here, nobody is asked
    let again = install(&ctx, &["gimp".into()], Fetch::default()).expect("again");
    assert_eq!(again["already"], "eep");
    assert_eq!(asked(p).len(), 1);
    // removed through the helper: the bundle goes
    let r = remove(&ctx, &["gimp".into()]).expect("removed");
    assert_eq!(asked(p).last().map(String::as_str), Some("remove -- gimp"));
    assert_eq!((&r["removed"], &r["card"]), (&json!(true), &json!(folder)));
    assert!(!folder.exists());
    // pacman has GIMP itself (from before eep, from another store): it is
    // here, it is not eep's, and nobody is asked
    std::fs::write(root.join("db/gimp"), "").expect("db");
    let r = install(&ctx, &["gimp".into()], Fetch::default()).expect("here");
    assert_eq!(r["already"], "pacman", "{r}");
    assert_eq!(asked(p).len(), 2);
    let a = available(&ctx).expect("available");
    assert_eq!(
        (&a["apps"][0]["installed"], &a["apps"][0]["by"]),
        (&json!("1.0-1"), &json!("pacman"))
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `eep install` of an AppImage the index lists: downloaded and unpacked
/// by this user, into its bundle through the helper; `eep update` puts the
/// index's newer file into the same bundle (`--replace`).
#[test]
fn an_appimage_comes_and_is_updated() {
    let (ctx, root) = setup("ops-appimage");
    let p = &ctx.p;
    let (one, two): (&[u8], &[u8]) = (b"\x7fELF demo 1", b"\x7fELF demo 2");
    let at = serve(&[("Demo-1.AppImage", one), ("Demo-2.AppImage", two)]);
    let listed = |file: &str, bytes: &[u8], version: &str| {
        json!({ "demo": {
            "name": "Demo", "kind": "gui", "source": "appimage", "repo": "o/demo",
            "url": format!("{at}/{file}"), "sha256": sha(bytes), "version": version,
            "download": bytes.len()
        }})
    };
    index(p, listed("Demo-1.AppImage", one, "1"));
    let r = install(&ctx, &["demo".into()], Fetch::default()).expect("installed");
    let folder = p.apps.join("Demo.eep");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!((&r["card"], &r["version"]), (&json!(folder), &json!("1")));
    let stage = p.stage().join(std::process::id().to_string());
    let adopt = format!(
        "adopt --id demo --name Demo --tree {} --card {}",
        stage.join("app").display(),
        stage.join("card.toml").display()
    );
    assert_eq!(asked(p), std::slice::from_ref(&adopt));
    let f = cards::find(p, "demo").expect("bundle");
    assert!(f.bundle && ready(p, &f));
    let url = format!("{at}/Demo-1.AppImage");
    assert_eq!(
        (f.card.url.as_deref(), f.card.repo.as_deref()),
        (Some(url.as_str()), Some("o/demo"))
    );
    assert_eq!(f.card.sha256, Some(sha(one)));

    // the index moves on: an update, into the same bundle
    index(p, listed("Demo-2.AppImage", two, "2"));
    let u = updates(&ctx, false).expect("updates");
    assert_eq!(u["count"], 1, "{u}");
    let r = update(&ctx, &[], Fetch::default()).expect("updated");
    assert_eq!(r["updated"][0]["version"], "2", "{r}");
    assert_eq!(asked(p), [adopt.clone(), format!("{adopt} --replace")]);
    let l = cards::listing(p);
    assert_eq!(l.good.len(), 1, "one bundle");
    assert_eq!(l.good[0].card.version, "2");
    // asked again: current, nothing to do
    let again = install(&ctx, &["demo".into()], Fetch::default()).expect("again");
    assert_eq!(again["already"], "eep", "{again}");
    assert_eq!(asked(p).len(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

/// A card put into the folder asks for its app of Arch's repositories: it
/// is installed as the index has it — and a person who says no to the
/// password is not asked again by the watcher, only when they ask
/// themselves. The card has the name the bundle gets: it becomes it.
#[test]
fn a_card_put_into_the_folder_asks_for_its_app() {
    let (mut ctx, root) = setup("ops-asks");
    ctx.pm = asking(&ctx.pm);
    let p = &ctx.p;
    gimp_index(p);
    // a card from a website, as eep-build makes them (an older package
    // than the index's: the index's is what comes)
    let mut card = arch("gimp", "GIMP");
    card.package = Some("gimp-old".into());
    let dropped = cards::save(p, &card, None).expect("card");
    assert_eq!(dropped, p.apps.join("GIMP.eep"));
    let other = cards::save(p, &arch("other", "Other"), None).expect("card");

    // the watcher's pass: the dialog is closed
    std::fs::write(root.join("declined"), "").expect("declined");
    let mut act = Activity::new(p);
    let r = reconcile_with(&ctx, false, &mut act).expect("pass");
    assert_eq!(r["held"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["held"][0]["id"], "gimp");
    assert_eq!(r["failed"], json!([]));
    assert!(dropped.is_file(), "the card stays");
    assert_eq!(asked(p).len(), 1);
    assert!(pacman::declined(p).contains("gimp"));
    let shown = activity::read(&p.activity_file());
    assert_eq!(shown.len(), 1, "the card says why it is not installed");
    assert_eq!(shown[0].state, activity::State::Failed);
    // its next passes do not ask again
    let r = reconcile_with(&ctx, false, &mut act).expect("pass");
    assert_eq!(r["held"][0]["id"], "gimp");
    assert_eq!(asked(p).len(), 1);
    // the person clicks the card (a pass they asked for) and says yes
    std::fs::remove_file(root.join("declined")).expect("rm");
    let r = reconcile(&ctx, false).expect("pass");
    assert_eq!(r["held"], json!([]), "{r}");
    assert!(dropped.is_dir(), "the card became the app's bundle");
    let f = cards::find(p, "gimp").expect("bundle");
    assert!(f.bundle && ready(p, &f));
    assert_eq!(
        f.card.package.as_deref(),
        Some("gimp"),
        "the index's package"
    );
    assert!(asked(p)[1].starts_with("install --id gimp --name GIMP "));
    assert!(asked(p)[1].ends_with(" -- gimp"));
    assert!(pacman::declined(p).is_empty());
    // a second card for an app that is here has done its part
    let copy = cards::save(p, &card, None).expect("card");
    reconcile_with(&ctx, false, &mut act).expect("pass");
    assert!(!copy.exists());
    // a card of an app eep does not offer was never handed to pacman
    assert_eq!(asked(p).len(), 2);
    assert!(!helper_lines(p).contains("other"));
    assert!(other.is_file());
    let _ = std::fs::remove_dir_all(&root);
}

/// A card that asks for an AppImage: the index's file for an app it lists
/// (never the card's), the card's own for one it does not. The card goes
/// once the app is in its bundle — at the card's own name too — and a no
/// after the password was given is held like a closed dialog.
#[test]
fn a_card_put_into_the_folder_asks_for_its_appimage() {
    let (ctx, root) = setup("ops-asks-image");
    let p = &ctx.p;
    let (zen, own): (&[u8], &[u8]) = (b"\x7fELF zen 2", b"\x7fELF own 7");
    let at = serve(&[("Zen-2.AppImage", zen), ("Own.AppImage", own)]);
    index(
        p,
        json!({ "zen": {
            "name": "Zen Browser", "kind": "gui", "source": "appimage",
            "url": format!("{at}/Zen-2.AppImage"), "sha256": sha(zen), "version": "2",
            "download": zen.len()
        }}),
    );
    let asks = cards::save(
        p,
        &appimage_card("zen", "Zen", &format!("{at}/Old.AppImage")),
        None,
    )
    .expect("card");
    // the password was given and the helper said no: held
    std::fs::write(root.join("refuse"), "").expect("refuse");
    let mut act = Activity::new(p);
    let r = reconcile_with(&ctx, false, &mut act).expect("pass");
    assert_eq!(r["held"][0]["id"], "zen", "{r}");
    assert!(asks.is_file());
    reconcile_with(&ctx, false, &mut act).expect("pass");
    assert_eq!(asked(p).len(), 1, "not asked again by itself");
    std::fs::remove_file(root.join("refuse")).expect("rm");
    let r = reconcile(&ctx, false).expect("pass");
    assert_eq!(r["held"], json!([]), "{r}");
    assert!(!asks.exists(), "the card that asked is gone");
    let f = cards::find(p, "zen").expect("bundle");
    assert_eq!(f.file, p.apps.join("Zen Browser.eep"));
    let url = format!("{at}/Zen-2.AppImage");
    assert_eq!(
        f.card.url.as_deref(),
        Some(url.as_str()),
        "the index's file"
    );
    assert_eq!(f.card.version, "2");

    // one the index does not list: its own address, its own hash; the card
    // has the bundle's name, and the helper puts the bundle in its place
    let mut mine = appimage_card("own-app", "Own App", &format!("{at}/Own.AppImage"));
    mine.sha256 = Some(sha(own));
    let card = cards::save(p, &mine, None).expect("card");
    assert_eq!(card, p.apps.join("Own App.eep"));
    let r = reconcile(&ctx, false).expect("pass");
    assert_eq!(r["failed"], json!([]), "{r}");
    assert!(card.is_dir());
    let f = cards::find(p, "own-app").expect("bundle");
    assert!(f.bundle && f.card.sha256 == Some(sha(own)));
    let _ = std::fs::remove_dir_all(&root);
}

/// A file manager's Install (`eep add`): a card from Downloads moves in and
/// its app comes; an AppImage file goes into its bundle; a card of an app
/// eep does not offer says so and leaves no dead card.
#[test]
fn eep_add_of_a_card_and_of_a_file() {
    let (ctx, root) = setup("ops-add");
    let p = &ctx.p;
    gimp_index(p);
    let downloads = root.join("Downloads");
    std::fs::create_dir_all(&downloads).expect("mkdir");
    let card = downloads.join("GIMP.eep");
    std::fs::write(&card, arch("gimp", "GIMP").to_toml()).expect("card");
    let r = add(&ctx, &card, None).expect("added");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        (&r["card"], &r["bundle"], &r["moved"]),
        (&json!(p.apps.join("GIMP.eep")), &json!(true), &json!(true))
    );
    assert!(!card.exists());

    let file = fake_appimage(&downloads, "Demo.AppImage", "demo", "1");
    let r = add(&ctx, &file, None).expect("added");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["card"], json!(p.apps.join("Demo App.eep")));
    assert!(!file.exists());

    let other = downloads.join("Other.eep");
    std::fs::write(&other, arch("other", "Other").to_toml()).expect("card");
    let e = add(&ctx, &other, None).expect_err("not offered");
    assert!(format!("{e:#}").contains("does not offer"), "{e:#}");
    assert!(!p.apps.join("Other.eep").exists(), "no dead card");
    let _ = std::fs::remove_dir_all(&root);
}

/// `eep run` and "is it ready" for the two kinds of bundle, a card that
/// only asks, and a folder that is not root's.
#[test]
fn run_and_ready_for_bundles() {
    let root = tmp("ops-run");
    let ctx = test_ctx(&root);
    let p = &ctx.p;
    let find = |id: &str| cards::find(p, id).expect("found");
    let args = |cmd: &std::process::Command| -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    let env = |cmd: &std::process::Command, k: &str| {
        cmd.get_envs()
            .find(|(key, _)| *key == k)
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    };

    // an app of Arch's repositories: its package's launcher entry starts it
    bundle(p, &arch("gimp", "GIMP"));
    assert!(!ready(p, &find("gimp")), "no launcher entry yet");
    assert!(run::command(p, "gimp", None, &[], &[]).is_err());
    std::fs::create_dir_all(&p.entries).expect("mkdir");
    let entry = p.entries.join("gimp.desktop");
    std::fs::write(&entry, "[Desktop Entry]\n").expect("entry");
    assert!(ready(p, &find("gimp")));
    let cmd = run::command(p, "gimp", None, &[], &["a.png".into()]).expect("command");
    assert_eq!(cmd.get_program(), "gio");
    assert_eq!(
        args(&cmd),
        [
            "launch".to_owned(),
            entry.display().to_string(),
            "a.png".into()
        ]
    );
    assert!(run::command(p, "gimp", Some("gimp-3"), &[], &[]).is_err());
    assert!(run::command(p, "gimp", None, &["A=b".into()], &[]).is_err());

    // an AppImage: its AppRun, with APPDIR, and no APPIMAGE to replace
    let zen = bundle(
        p,
        &appimage_card("zen", "Zen", "https://example.org/Zen.AppImage"),
    );
    let app = zen.join("app");
    assert!(!ready(p, &find("zen")), "nothing in it yet");
    std::fs::write(app.join("AppRun"), "#!/bin/sh\n").expect("AppRun");
    assert!(!ready(p, &find("zen")), "not a program");
    std::fs::set_permissions(app.join("AppRun"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    assert!(ready(p, &find("zen")));
    let cmd = run::command(p, "zen", None, &["X=1".into()], &["--new".into()]).expect("command");
    assert_eq!(cmd.get_program(), app.join("AppRun"));
    assert_eq!(args(&cmd), ["--new"]);
    assert_eq!(env(&cmd, "APPDIR"), Some(app.display().to_string()));
    assert_eq!(env(&cmd, "X").as_deref(), Some("1"));
    assert!(run::command(p, "zen", Some("zen-bin"), &[], &[]).is_err());
    // one that would not unpack: the whole file, as it is
    std::fs::remove_file(app.join("AppRun")).expect("rm");
    let whole = app.join("app.AppImage");
    std::fs::write(&whole, "#!/bin/sh\n").expect("file");
    std::fs::set_permissions(&whole, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(ready(p, &find("zen")));
    let cmd = run::command(p, "zen", None, &[], &[]).expect("command");
    assert_eq!(cmd.get_program(), whole);
    assert!(env(&cmd, "APPDIR").is_none());

    // a card that only asks for an app: not ready, not run
    cards::save(p, &arch("vlc", "VLC"), None).expect("card");
    assert!(!ready(p, &find("vlc")) && asks(p, &find("vlc")));
    let e = run::command(p, "vlc", None, &[], &[]).expect_err("not here");
    assert!(format!("{e:#}").contains("not installed yet"), "{e:#}");

    // a folder that is not root's is never run
    let theirs = Paths {
        owner: p.me.wrapping_add(1),
        ..p.clone()
    };
    assert!(run::command(&theirs, "zen", None, &[], &[]).is_err());
    assert!(run::command(&theirs, "gimp", None, &[], &[]).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

/// The Install window (`eep card`): a card of an app that lives in
/// /Applications says whether eep can bring it here, and what it takes —
/// the index's package, never the card's.
#[test]
fn what_a_card_file_would_take() {
    let (ctx, root) = setup("ops-card");
    let p = &ctx.p;
    gimp_index(p);
    let downloads = root.join("Downloads");
    std::fs::create_dir_all(&downloads).expect("mkdir");
    let mut gimp = arch("gimp", "GIMP");
    gimp.package = Some("gimp-old".into());
    let file = downloads.join("GIMP.eep");
    std::fs::write(&file, gimp.to_toml()).expect("card");
    let v = card_info(&ctx, &file).expect("card");
    assert_eq!(
        (&v["installable"], &v["package"], &v["inside"], &v["ready"]),
        (&json!(true), &json!("gimp"), &json!(false), &json!(false)),
        "{v}"
    );
    assert_eq!((&v["download"], &v["pieces"]), (&json!(17), &json!(2)));
    let image = downloads.join("Own.eep");
    let own = appimage_card("own", "Own", "https://example.org/Own.AppImage");
    std::fs::write(&image, own.to_toml()).expect("card");
    assert_eq!(card_info(&ctx, &image).expect("card")["installable"], true);
    // without eep's helper on this computer, nothing can bring them
    let bare = test_ctx(&root);
    for f in [&file, &image] {
        assert_eq!(card_info(&bare, f).expect("card")["installable"], false);
    }
    // installed: the bundle holds it, and a click on the bundle itself reads
    install(&ctx, &["gimp".into()], Fetch::default()).expect("installed");
    let v = card_info(&ctx, &file).expect("card");
    assert_eq!(
        (&v["installed"], &v["bundle"], &v["ready"]),
        (&json!(p.apps.join("GIMP.eep")), &json!(true), &json!(true))
    );
    let v = card_info(&ctx, &p.apps.join("GIMP.eep")).expect("the folder");
    assert_eq!((&v["inside"], &v["id"]), (&json!(true), &json!("gimp")));
    let _ = std::fs::remove_dir_all(&root);
}
