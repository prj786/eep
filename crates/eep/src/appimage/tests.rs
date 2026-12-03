//! AppImages, with stand-in AppImages, a stand-in helper and a throwaway
//! home.

use serde_json::json;

use super::bundle::{self, Get, Want};
use super::*;
use crate::activity::Activity;
use crate::pacman::tests::{asked, asking, fake};

/// A stand-in AppImage: a program that unpacks "itself" when asked to,
/// the way the real runtime does.
pub(crate) fn fake_appimage(dir: &Path, file: &str, entry: &str, version: &str) -> PathBuf {
    let path = dir.join(file);
    let script = format!(
        "#!/bin/sh\n\
         [ \"$1\" = --appimage-extract ] || exit 1\n\
         mkdir -p squashfs-root/usr/share/icons/hicolor/256x256/apps\n\
         printf '#!/bin/sh\\necho \"ran $APPDIR $*\"\\n' > squashfs-root/AppRun\n\
         chmod +x squashfs-root/AppRun\n\
         printf '[Desktop Entry]\\nType=Application\\nName=Demo App\\nExec=demo --flag %%U\\nIcon=demo\\nX-AppImage-Version={version}\\nTryExec=demo\\n' > squashfs-root/{entry}.desktop\n\
         printf '\\211PNG\\r\\n\\032\\npicture {version}' > squashfs-root/usr/share/icons/hicolor/256x256/apps/demo.png\n\
         ln -s usr/share/icons/hicolor/256x256/apps/demo.png squashfs-root/.DirIcon\n\
         ln -s /etc/passwd squashfs-root/escape.png\n"
    );
    crate::testing::script(&path, &script);
    path
}

/// A throwaway home and apps folder: nothing of this computer's is read or
/// written — no eep server, no found apps, no pacman, no helper (a test
/// that wants one sets `pm`).
pub(crate) fn test_ctx(root: &Path) -> Ctx {
    let me = crate::paths::my_uid();
    let p = Paths {
        apps: root.join("Applications"),
        home_apps: root.join("home/Applications"),
        entries: root.join("usr/share/applications"),
        // the test's own files are "root's": it can make no others
        owner: me,
        me,
        cache: root.join("cache"),
        roots: root.join("state/eep/roots"),
        data: root.join("data/eep"),
        launchers: root.join("data/applications"),
        config: root.join("config"),
        local_cache: root.join("local"),
        driver_farm: root.join("driver"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&p.apps).expect("mkdir");
    write_atomic(
        &p.config.join("config.toml"),
        b"server = \"http://127.0.0.1:9\"\nfind_apps = false\n",
    )
    .expect("config");
    let none = |n: &str| root.join(format!("no-{n}"));
    Ctx {
        p,
        eep: PathBuf::from("/usr/bin/eep"),
        pm: crate::pacman::Pacman {
            pacman: none("pacman"),
            conf: none("pacman-conf"),
            helper: none("helper"),
            pkexec: None,
            bsdtar: none("bsdtar"),
        },
    }
}

/// Old enough to be whole (`settled`): a test does not wait for it.
pub(crate) fn settle(file: &Path) {
    let ok = std::process::Command::new("touch")
        .args(["-d", "1 minute ago"])
        .arg(file)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "touch {}", file.display());
}

/// An AppImage as eep 0.4 installed it: unpacked for this user under its
/// data folder, kept by its root, in the launcher, its card in the folder.
pub(crate) fn old_install(ctx: &Ctx, file: &Path) -> cards::Found {
    let p = &ctx.p;
    let got = crate::fetch::hash_file(file).expect("hash");
    let file_name = file.file_name().expect("name").to_string_lossy();
    let (name, version) = name_and_version(&file_name);
    let id = make_id(&name).expect("id");
    let out = card::appimage_out(&id, &got.sha256);
    let tree = p.data.join(&out);
    unpack(file, &tree).expect("unpacked");
    let a = eep_core::appimage::about(&tree);
    let card = Card {
        source: card::Source::Appimage,
        sha256: Some(got.sha256),
        size: Some(got.size),
        version,
        out,
        desktop: a.desktop,
        icon: a.icon,
        ..Card::new(&id, &name).expect("card")
    };
    link_root(p, &id, &tree).expect("root");
    let f = cards::Found {
        file: cards::free_name(p, &card).expect("name"),
        card: card.clone(),
        bundle: false,
    };
    finish(ctx, &f, card).expect("finished");
    cards::find(p, &id).expect("its card")
}

/// A throwaway home whose eep has a helper (the stand-in).
fn with_helper(name: &str) -> (Ctx, PathBuf) {
    let root = tmp(name);
    let mut ctx = test_ctx(&root);
    ctx.pm = fake(&ctx.p, "http://127.0.0.1:9");
    (ctx, root)
}

/// Where this eep unpacks an AppImage, and the card it hands the helper.
fn staged(p: &Paths) -> (PathBuf, PathBuf) {
    let stage = p.stage().join(std::process::id().to_string());
    (stage.join("app"), stage.join("card.toml"))
}

pub(crate) fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("eep-appimage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

#[test]
fn a_dropped_file_goes_into_its_bundle() {
    let (ctx, root) = with_helper("adopt");
    let p = &ctx.p;
    let file = fake_appimage(
        &p.apps,
        "Demo-App-1.2.3-x86_64.AppImage",
        "org.demo.DemoApp",
        "1.2.3",
    );
    settle(&file);
    let mut act = Activity::new(p);
    let d = bundle::dropped(&ctx, &mut act);
    assert!(d.failed.is_empty() && d.held.is_empty(), "{d:?}");
    let folder = p.apps.join("Demo App.eep");
    assert_eq!(
        d.made,
        [json!({ "id": "demoapp", "name": "Demo App", "card": folder })]
    );
    // unpacked here by this user; the helper gets the tree, never the file
    let (tree, card) = staged(p);
    assert_eq!(
        asked(p),
        [format!(
            "adopt --id demoapp --name Demo App --tree {} --card {}",
            tree.display(),
            card.display()
        )]
    );
    assert!(
        !tree.exists() && !card.exists(),
        "nothing is left in the stage"
    );
    assert!(!file.exists(), "the file became the app");
    let f = cards::find(p, "demoapp").expect("its bundle");
    assert!(f.bundle && f.file == folder);
    let c = &f.card;
    assert_eq!((c.name.as_str(), c.version.as_str()), ("Demo App", "1.2.3"));
    assert!(c.is_appimage() && c.url.is_none() && c.out.is_empty());
    assert_eq!(c.desktop.as_deref(), Some("org.demo.DemoApp.desktop"));
    // the icon is the real file inside the tree, never the link out of it
    assert_eq!(
        c.icon.as_deref(),
        Some("usr/share/icons/hicolor/256x256/apps/demo.png")
    );
    assert_eq!(c.icon_type.as_deref(), Some("image/png"));
    assert!(crate::ops::ready(p, &f));
    // in the launcher through its bundle, for everybody: nothing per user
    assert!(p.entries.join("org.demo.DemoApp.desktop").exists());
    assert!(integrate::launcher_owners(p).is_empty());
    assert!(!store(p).exists(), "nothing unpacked per user");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_newer_file_replaces_the_bundle() {
    let (ctx, root) = with_helper("newer");
    let p = &ctx.p;
    let mut act = Activity::new(p);
    let one = bundle::adopt_file(
        &ctx,
        &fake_appimage(&p.apps, "Demo-1.0.AppImage", "demo", "1.0"),
        &mut act,
    )
    .expect("one");
    let two = bundle::adopt_file(
        &ctx,
        &fake_appimage(&p.apps, "Demo-2.0.AppImage", "demo", "2.0"),
        &mut act,
    )
    .expect("two");
    assert_eq!((one.id.as_str(), two.id.as_str()), ("demo", "demo"));
    assert_eq!(one.bundle, two.bundle, "one bundle for the app");
    let log = asked(p);
    assert!(
        !log[0].ends_with("--replace") && log[1].ends_with(" --replace"),
        "{log:?}"
    );
    let l = cards::listing(p);
    assert_eq!(l.good.len(), 1);
    assert_eq!(l.good[0].card.version, "2.0");
    let _ = std::fs::remove_dir_all(&root);
}

/// A person who closes the password dialog: the file stays, the watcher
/// does not ask again by itself, `eep add <file>` does.
#[test]
fn a_person_who_says_no_to_a_dropped_file() {
    let (mut ctx, root) = with_helper("dropped-no");
    ctx.pm = asking(&ctx.pm);
    let p = &ctx.p;
    let file = fake_appimage(&p.apps, "Demo.AppImage", "demo", "1");
    settle(&file);
    std::fs::write(root.join("declined"), "").expect("declined");
    let mut act = Activity::new(p);
    let d = bundle::dropped(&ctx, &mut act);
    assert!(d.made.is_empty() && d.failed.is_empty(), "{d:?}");
    assert_eq!(d.held.len(), 1);
    assert!(file.is_file() && cards::find(p, "demo").is_none());
    assert_eq!(asked(p).len(), 1);
    let d = bundle::dropped(&ctx, &mut act);
    assert!(d.held.is_empty() && d.made.is_empty());
    assert_eq!(asked(p).len(), 1, "not asked again by itself");
    std::fs::remove_file(root.join("declined")).expect("rm");
    let r = crate::ops::add(&ctx, &file, None).expect("added");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["card"], json!(p.apps.join("Demo App.eep")));
    assert!(!file.exists());
    assert_eq!(asked(p).len(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_file_that_will_not_unpack_runs_as_it_is() {
    let (ctx, root) = with_helper("whole");
    let p = &ctx.p;
    let file = p.apps.join("Stubborn.AppImage");
    // a program that does not answer --appimage-extract (an old AppImage)
    std::fs::write(&file, b"\x7fELF not really a program").expect("write");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let a = bundle::adopt_file(&ctx, &file, &mut Activity::new(p)).expect("adopted");
    assert_eq!(a.id, "stubborn");
    assert!(a.bundle.join("app").join(WHOLE).is_file());
    let f = cards::find(p, "stubborn").expect("bundle");
    assert!(crate::ops::ready(p, &f) && f.card.desktop.is_none());
    // it has no entry of its own: the helper makes one
    assert!(p.entries.join("stubborn.desktop").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn names_and_ids() {
    assert_eq!(make_id("Obsidian").as_deref(), Some("obsidian"));
    assert_eq!(make_id("org.gimp.GIMP").as_deref(), Some("gimp"));
    assert_eq!(make_id("My  Cool App!").as_deref(), Some("my-cool-app"));
    assert_eq!(make_id("7zip").as_deref(), Some("app-7zip"));
    assert_eq!(make_id("sys-thing"), None);
    assert_eq!(make_id("…"), None);
    assert_eq!(
        name_and_version("Obsidian-1.8.4-x86_64.AppImage"),
        ("Obsidian".to_owned(), "1.8.4".to_owned())
    );
    assert_eq!(
        name_and_version("krita_5.2.9-x86_64.appimage"),
        ("krita".to_owned(), "5.2.9".to_owned())
    );
    assert_eq!(
        name_and_version("Demo.AppImage"),
        ("Demo".to_owned(), String::new())
    );
    assert!(is_appimage_name("X-1.AppImage") && is_appimage_name("x.appimage"));
    assert!(
        !is_appimage_name(".x.AppImage")
            && !is_appimage_name("x.eep")
            && !is_appimage_name(".AppImage")
    );
}

#[test]
fn a_download_that_is_not_the_file_the_card_names_is_refused() {
    let (ctx, root) = with_helper("pinned");
    let p = &ctx.p;
    let at = crate::fetch::tests::serve(|_| Some(b"\x7fELF another program".to_vec()));
    let url = format!("{at}/app");
    let pinned = "0".repeat(64);
    let want = Want {
        get: Get::Url {
            url: &url,
            sha256: Some(&pinned),
        },
        id: Some("demo"),
        name: Some("Demo"),
        ..Want::file(Path::new("/nonexistent"))
    };
    let err = bundle::adopt(&ctx, &want, &mut Activity::new(p), &|| false).expect_err("refused");
    assert!(
        format!("{err:#}").contains("not the file its card names"),
        "{err:#}"
    );
    // nothing of it is kept, and nobody was asked
    assert!(asked(p).is_empty());
    assert!(!p.stage().join(std::process::id().to_string()).exists());
    assert!(cards::find(p, "demo").is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_download_is_checked_and_can_be_stopped() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    let root = tmp("download");
    // a tiny server: /app answers a "program", /page a web page
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let body: Vec<u8> = [b"\x7fELF".as_slice(), &vec![7u8; 600_000]].concat();
    let served = body.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            let page = String::from_utf8_lossy(&req[..n]).contains("GET /page");
            let payload: &[u8] = if page {
                b"<html>not found</html>"
            } else {
                &served
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(payload);
        }
    });
    let dest = root.join("got");
    let got = download(&format!("http://127.0.0.1:{port}/app"), &dest, &mut |_| {
        true
    })
    .expect("downloaded");
    assert_eq!(got.size, body.len() as u64);
    assert_eq!(got, crate::fetch::hash_file(&dest).expect("hash"));
    // a web page where the app should be: refused, nothing left
    let err = download(&format!("http://127.0.0.1:{port}/page"), &dest, &mut |_| {
        true
    })
    .expect_err("a page");
    assert!(format!("{err:#}").contains("not an AppImage"), "{err:#}");
    assert!(!dest.exists());
    // stopped half way: nothing left
    let err = download(&format!("http://127.0.0.1:{port}/app"), &dest, &mut |_| {
        false
    })
    .expect_err("stopped");
    assert!(format!("{err:#}").contains("stopped"), "{err:#}");
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// For an app the index lists, the index says when there is a newer file
/// — another address, or the same address with other bytes — and no
/// network is asked.
#[test]
fn the_index_says_when_a_listed_app_has_a_newer_file() {
    let (ctx, root) = with_helper("listed");
    let p = &ctx.p;
    let mut act = Activity::new(p);
    bundle::adopt_file(
        &ctx,
        &fake_appimage(&p.apps, "Demo.AppImage", "demo", "1"),
        &mut act,
    )
    .expect("adopted");
    let made = cards::find(p, "demo").expect("bundle");
    let index = |url: &str, sha: &str| -> eep_core::index::Index {
        serde_json::from_value(json!({
            "eep_index": 1, "channel": "c", "release": "r", "rev": "x", "released": "y",
            "pieces": {}, "system": { "driver": [], "driver_closure": [] },
            "apps": { "demo": {
                "name": "Demo App", "kind": "gui", "source": "appimage", "repo": "o/demo",
                "url": url, "sha256": sha, "version": "2", "download": 10
            }},
        }))
        .expect("index")
    };
    let sha = made.card.sha256.clone().expect("sha");
    // the app was made from a file (no address): the index's is another
    let idx = index("https://example.org/Demo-2.AppImage", &"cd".repeat(32));
    sync_listed(p, &idx);
    let found = pending(p, &[]);
    assert_eq!(found.len(), 1);
    assert!(found[0].0.bundle);
    assert_eq!(found[0].1.version, "2");
    // installed from that address since (the helper writes the bundle's
    // card; here the test does): nothing newer...
    let mut card = made.card.clone();
    card.url = Some("https://example.org/Demo-2.AppImage".into());
    std::fs::write(made.file.join(cards::BUNDLE_CARD), card.to_toml()).expect("card");
    sync_listed(p, &index("https://example.org/Demo-2.AppImage", &sha));
    assert!(pending(p, &[]).is_empty());
    // ...until other bytes are behind the same address (a `latest` tag)
    sync_listed(p, &idx);
    assert_eq!(pending(p, &[]).len(), 1);
    // an app the index does not list keeps what its own repository said
    let other = Latest {
        id: "demo".into(),
        version: "9".into(),
        url: "https://example.org/Other.AppImage".into(),
        size: 1,
        sha256: None,
    };
    let unlisted: eep_core::index::Index = serde_json::from_value(json!({
        "eep_index": 1, "channel": "c", "release": "r", "rev": "x", "released": "y",
        "pieces": {}, "system": { "driver": [], "driver_closure": [] }, "apps": {},
    }))
    .expect("index");
    std::fs::write(
        p.cache.join("appimage-updates.json"),
        serde_json::to_vec(&[&other]).expect("json"),
    )
    .expect("write");
    sync_listed(p, &unlisted);
    assert_eq!(pending(p, &[])[0].1, other);
    let _ = std::fs::remove_dir_all(&root);
}

/// An AppImage eep 0.4 unpacked for this user keeps working where it is: a
/// card back from the Trash needs no download, and `eep gc` frees it only
/// when nothing keeps it.
#[test]
fn an_old_app_unpacked_for_this_user() {
    let root = tmp("old");
    let ctx = test_ctx(&root);
    let p = &ctx.p;
    let found = old_install(&ctx, &fake_appimage(&root, "Demo.AppImage", "demo", "1"));
    assert!(!found.bundle && ready(p, &found.card) && crate::ops::ready(p, &found));
    assert!(
        !crate::ops::asks(p, &found),
        "an installed app, not a request"
    );
    let cmd = command(
        &dir(p, &found.card).expect("dir"),
        "Demo",
        &[],
        &["--x".into()],
    )
    .expect("runs");
    assert!(cmd.get_program().to_string_lossy().ends_with("/AppRun"));
    // the Trash: out of the launcher, kept whole while the card is there
    std::fs::remove_file(&found.file).expect("trash");
    integrate::forget(p, "demo").expect("forget");
    assert!(!ready(p, &found.card));
    assert_eq!(gc(p, std::slice::from_ref(&found.card), false).1, 0);
    // restored: no download, back in the launcher
    std::fs::write(&found.file, found.card.to_toml()).expect("restore");
    restore(&ctx, &found).expect("restored");
    assert!(ready(p, &found.card));
    assert!(integrate::launcher_owners(p).contains_key("demo"));
    // a dry run frees nothing; with the card and its root gone, gc frees it
    assert_eq!(gc(p, &[], true).1, 0);
    std::fs::remove_file(&found.file).expect("trash");
    integrate::forget(p, "demo").expect("forget");
    assert_eq!(gc(p, &[], true).1, 1, "a dry run says so, removes nothing");
    assert!(p.data.join(&found.card.out).exists());
    assert_eq!(gc(p, &[], false).1, 1, "the Trash was emptied");
    assert!(!store(p).join("demo").exists());
    // and one whose app is gone asks for it again: a request, as any card
    assert!(crate::ops::asks(p, &found));
    let _ = std::fs::remove_dir_all(&root);
}
