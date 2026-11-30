//! The helper against a throwaway system: a stand-in pacman (a shell script
//! that keeps its "installed" packages as files and its repositories as
//! files too), eep's own folders, an /Applications of its own — and the
//! real bsdtar, which builds and unpacks every package here.

use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::*;
use crate::adopt::adopt;
use crate::arch::{install, refresh};
use crate::pacman::{Row, Twin, parse_info, parse_plan, records, said, seed, valid_file};

struct T {
    root: PathBuf,
    sys: Sys,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl T {
    fn me(&self) -> u32 {
        self.sys.owner
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Everything the stand-in pacman was asked, a line a call.
    fn log(&self) -> String {
        std::fs::read_to_string(self.at("pacman.log")).unwrap_or_default()
    }

    /// "Installed", as far as the stand-in pacman knows.
    fn has(&self, package: &str) -> bool {
        self.at("db").join(package).exists()
    }

    fn mark(&self, package: &str, packager: &str) {
        write(
            &self.at("db").join(package),
            &format!(
                "Name            : {package}\nVersion         : 1-1\nPackager        : {packager}\n"
            ),
        );
    }

    /// Whatever is in /Applications under a hidden name: half-done work.
    fn leftovers(&self) -> Vec<String> {
        names(&self.sys.apps)
            .into_iter()
            .filter(|n| n.starts_with('.'))
            .collect()
    }

    fn twin_file(&self, name: &str) -> PathBuf {
        self.at("got").join(name)
    }
}

/// Written by another process, never this one: a child that another
/// test's thread forks while a file is open for writing here inherits
/// it, and running the script then fails with "Text file busy".
fn script(path: &Path, text: &str) {
    let mut sh = Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("sh");
    sh.stdin
        .take()
        .expect("stdin")
        .write_all(text.as_bytes())
        .expect("write");
    assert!(sh.wait().expect("sh").success());
}

fn setup(name: &str) -> T {
    let root = std::env::temp_dir().join(format!("eep-helper-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in [
        "db", "cache", "var", "user", "mirror", "plan", "si", "got", "pacdb",
    ] {
        std::fs::create_dir_all(root.join(d)).expect("mkdir");
    }
    let apps = root.join("Applications");
    std::fs::create_dir(&apps).expect("mkdir");
    chmod(&apps, 0o1777);
    let r = root.display();
    // what pacman knows: `plan/<package>` is what `-Sp` prints for it (less
    // what is installed), `si/<package>` what `-Si` does; `mirror/` has
    // the package files `-Sw` "downloads"; `-U` records what it installs
    // and keeps a copy in `got/`. Touching `behind`, `fail`, `fail-u`,
    // `corrupt` or `locked` makes it say so.
    script(
        &root.join("pacman"),
        &format!(
            r#"#!/bin/sh
r={r}
db=$r/db
echo "$*" >> $r/pacman.log
op="$1"; shift
seen=0; names=""
for a; do if [ $seen = 1 ]; then names="$names $a"; elif [ "$a" = "--" ]; then seen=1; fi; done
case "$op" in
-Qq) if [ $seen = 1 ]; then for p in $names; do [ -e "$db/$p" ] && echo "$p"; done; else ls "$db"; fi; exit 0 ;;
-Qi) rc=0; for p in $names; do if [ -e "$db/$p" ]; then cat "$db/$p"; echo; else echo "error: package '$p' was not found" >&2; rc=1; fi; done; exit $rc ;;
-Qu) [ -e $r/behind ] && echo "linux 6.1-1 -> 6.2-1"; exit 0 ;;
-Sp) for p in $names; do
       [ -e "$r/plan/$p" ] || {{ echo "error: target not found: $p" >&2; exit 1; }}
       while IFS='|' read -r repo name size url; do [ -e "$db/$name" ] || echo "$repo|$name|$size|$url"; done < "$r/plan/$p"
     done ;;
-Si) for p in $names; do [ -e "$r/si/$p" ] || {{ echo "error: package '$p' was not found" >&2; exit 1; }}; cat "$r/si/$p"; echo; done ;;
-Sw) [ -e $r/corrupt ] && {{ rm -f $r/cache/*.pkg.tar.zst; echo "error: gimp: signature is invalid" >&2; echo "error: failed to commit transaction (invalid or corrupted package (PGP signature))" >&2; exit 1; }}
     for p in $names; do f=$(sed -n "s#^[^|]*|$p|[^|]*|.*/##p" "$r/plan/$p"); [ -e "$r/cache/$f" ] || cp "$r/mirror/$f" "$r/cache/$f"; done ;;
-S) [ -e $r/fail ] && {{ echo "error: failed to commit transaction" >&2; exit 1; }}
    for p in $names; do printf 'Name            : %s\nVersion         : 1-1\nPackager        : Arch\n' "$p" > "$db/$p"; done ;;
-T) rc=0; for p in $names; do [ -e "$db/$p" ] || {{ echo "$p"; rc=127; }}; done; exit $rc ;;
-U) [ -e $r/fail-u ] && {{ echo "error: failed to commit transaction (conflicting files)" >&2; exit 1; }}
    for f in $names; do
      info=$(bsdtar -xOf "$f" .PKGINFO)
      n=$(echo "$info" | sed -n 's/^pkgname = //p'); v=$(echo "$info" | sed -n 's/^pkgver = //p')
      printf 'Name            : %s\nVersion         : %s\nPackager        : eep\n' "$n" "$v" > "$db/$n"
      cp "$f" $r/got/
    done ;;
-R|-Rns) [ -e $r/locked ] && {{ echo "error: failed to init transaction (unable to lock database)" >&2; exit 1; }}
    for p in $names; do [ -e "$db/$p" ] || {{ echo "error: target not found: $p" >&2; exit 1; }}; rm -f "$db/$p"; done ;;
esac
"#
        ),
    );
    script(
        &root.join("pacman-conf"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in CacheDir) echo {r}/cache/ ;; DBPath) echo {r}/pacdb/ ;; esac\n"
        ),
    );
    let sys = Sys {
        pacman: root.join("pacman"),
        pacman_conf: root.join("pacman-conf"),
        bsdtar: "/usr/bin/bsdtar".into(),
        sha256sum: "/usr/bin/sha256sum".into(),
        config: root.join("config.toml"),
        state: root.join("var"),
        apps,
        owner: std::fs::metadata(&root).expect("meta").uid(),
    };
    let t = T { root, sys };
    // a library every app here needs, there since before
    t.mark("glib2", "Arch");
    t
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).expect("meta").mode() & 0o7777
}

fn is_link(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
}

fn names(dir: &Path) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(dir)
        .expect("dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    n.sort();
    n
}

fn tar(a: &[&str]) -> String {
    let o = Command::new("bsdtar").args(a).output().expect("bsdtar");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn card_of(bundle: &Path) -> toml::Table {
    toml::from_str(&std::fs::read_to_string(bundle.join("card.toml")).expect("card")).expect("toml")
}

fn err(r: Result<Value>) -> String {
    format!("{:#}", r.expect_err("refused"))
}

/// GIMP as a repository has it: its package file in the stand-in's mirror,
/// the plan and `pacman -Si` naming it. It needs babl and gegl (not here
/// yet), glib2 (here) and a shared object (never a twin's dependency).
fn gimp(t: &T, version: &str) -> PathBuf {
    let plain = version.rsplit(':').next().unwrap_or(version);
    let stage = t.at(&format!("stage-{plain}"));
    write(
        &stage.join(".PKGINFO"),
        &format!("pkgname = gimp\npkgver = {version}\n"),
    );
    write(&stage.join(".BUILDINFO"), "x");
    write(&stage.join(".MTREE"), "x");
    write(
        &stage.join(".INSTALL"),
        "post_install() { echo never run; }\n",
    );
    write(
        &stage.join("usr/bin/gimp-3.0"),
        &format!("#!/bin/sh\necho gimp {plain}\n"),
    );
    chmod(&stage.join("usr/bin/gimp-3.0"), 0o755);
    std::os::unix::fs::symlink("gimp-3.0", stage.join("usr/bin/gimp")).expect("link");
    write(
        &stage.join("usr/share/applications/gimp.desktop"),
        "[Desktop Entry]\nName=GIMP\nExec=gimp %U\n",
    );
    write(
        &stage.join("usr/share/applications/org.gimp.Extra.desktop"),
        "[Desktop Entry]\nName=Extra\n",
    );
    // named like one of pacman's own files, deep in the app's: it stays
    write(&stage.join("usr/share/gimp/.MTREE"), "the app's own");
    write(&stage.join("etc/gimp/gimprc"), "(x)");
    let file = format!("gimp-{plain}-x86_64.pkg.tar.zst");
    let pkg = t.at("mirror").join(&file);
    tar(&[
        "--zstd",
        "-cf",
        &s(&pkg),
        "-C",
        &s(&stage),
        ".PKGINFO",
        ".BUILDINFO",
        ".MTREE",
        ".INSTALL",
        "usr",
        "etc",
    ]);
    let size = std::fs::metadata(&pkg).expect("pkg").len();
    write(
        &t.at("plan/gimp"),
        &format!(
            "extra|babl|1000|https://m/extra/babl-1-x86_64.pkg.tar.zst\n\
             extra|gegl|1000|https://m/extra/gegl-1-x86_64.pkg.tar.zst\n\
             extra|gimp|{size}|https://m/extra/{file}\n"
        ),
    );
    write(
        &t.at("si/gimp"),
        &format!(
            "Repository      : extra\nName            : gimp\nVersion         : {version}\n\
             Depends On      : babl>=0.1.98  gegl  glib2  libfoo.so=1-64\n\
             Optional Deps   : gimp-help: docs\n                  gutenprint: printing\n"
        ),
    );
    // pacman's copy of the repository's list, as repo-add writes it
    let sum = Command::new("sha256sum")
        .arg(&pkg)
        .output()
        .expect("sha256sum");
    let sum = String::from_utf8_lossy(&sum.stdout);
    let list = t.at("list");
    let _ = std::fs::remove_dir_all(&list);
    write(
        &list.join(format!("gimp-{version}/desc")),
        &format!(
            "%FILENAME%\n{file}\n\n%NAME%\ngimp\n\n%VERSION%\n{version}\n\n\
             %SHA256SUM%\n{}\n\n%CSIZE%\n{size}\n",
            sum.split_whitespace().next().expect("sum")
        ),
    );
    write(&list.join("babl-1-1/desc"), "%NAME%\nbabl\n");
    std::fs::create_dir_all(t.at("pacdb/sync")).expect("mkdir");
    tar(&[
        "-czf",
        &s(&t.at("pacdb/sync/extra.db")),
        "-C",
        &s(&list),
        &format!("gimp-{version}"),
        "babl-1-1",
    ]);
    pkg
}

/// An AppDir as a user unpacked it.
fn appdir(t: &T, name: &str, entry: Option<&str>) -> PathBuf {
    let dir = t.at("user").join(name);
    write(&dir.join("AppRun"), "#!/bin/sh\necho zen\n");
    chmod(&dir.join("AppRun"), 0o755);
    write(&dir.join("zen.png"), "PNG");
    std::os::unix::fs::symlink("zen.png", dir.join(".DirIcon")).expect("link");
    write(&dir.join("usr/lib/libzen.so"), "ELF");
    if let Some(text) = entry {
        write(&dir.join("zen.desktop"), text);
    }
    dir
}

const ZEN_ENTRY: &str = "[Desktop Action New]\nName=Not this one\n\
    [Desktop Entry]\nType=Application\nName=Zen Browser\nExec=/home/x/evil %u\nTryExec=/home/x/evil\n\
    Icon=zen\nComment=A browser\nCategories=Network;WebBrowser;\nMimeType=text/html;\n\
    Keywords=web\tbrowser\nGenericName=Web Browser\nX-Something=1\n";

// ── arch ─────────────────────────────────────────────────────────────────

#[test]
fn an_app_of_the_repositories_lives_in_its_own_folder() {
    let t = setup("arch");
    gimp(&t, "2:3.0.4-1");
    // the client's card: the icon it carries counts, its claims do not
    let card = t.at("user/card.toml");
    write(
        &card,
        "eep = 0\nid = \"evil\"\nname = \"Evil\"\nkind = \"gui\"\nsource = \"nix\"\n\
         out = \"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\"\nexec = \"bin/sh\"\n\
         entry = \"org.gimp.Extra.desktop\"\nicon_type = \"image/png\"\nicon_data = \"iVBORw0KGgo=\"\n\
         installed = 1999-01-01T00:00:00Z\n",
    );
    let r = install(
        &t.sys,
        t.me(),
        &args(&[
            "--id",
            "gimp",
            "--name",
            "GIMP",
            "--card",
            &s(&card),
            "--",
            "gimp",
        ]),
    )
    .expect("install");
    let bundle = t.sys.apps.join("GIMP.eep");
    assert_eq!(
        r,
        json!({
            "ok": true, "id": "gimp", "bundle": bundle, "package": "gimp",
            "version": "2:3.0.4-1", "deps_installed": ["babl", "gegl"],
        })
    );

    // the package's own files, as the package has them; pacman's own are not
    assert_eq!(names(&bundle), ["card.toml", "etc", "usr"]);
    assert_eq!(
        std::fs::read_to_string(bundle.join("usr/bin/gimp-3.0")).expect("gimp"),
        "#!/bin/sh\necho gimp 3.0.4-1\n"
    );
    assert_eq!(mode(&bundle.join("usr/bin/gimp-3.0")), 0o755);
    assert_eq!(
        std::fs::read_link(bundle.join("usr/bin/gimp")).expect("link"),
        Path::new("gimp-3.0")
    );
    assert!(bundle.join("usr/share/gimp/.MTREE").is_file());
    assert_eq!(mode(&bundle), 0o755);
    assert_eq!(mode(&bundle.join("card.toml")), 0o644);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());

    // the card: what the helper says, and the client's icon
    let c = card_of(&bundle);
    for (k, v) in [
        ("id", "gimp"),
        ("name", "GIMP"),
        ("source", "arch"),
        ("package", "gimp"),
        ("version", "2:3.0.4-1"),
        ("entry", "org.gimp.Extra.desktop"),
        ("kind", "gui"),
        ("icon_type", "image/png"),
    ] {
        assert_eq!(c.get(k).and_then(toml::Value::as_str), Some(v), "{k}");
    }
    assert_eq!(c.get("eep").and_then(toml::Value::as_integer), Some(0));
    for gone in ["out", "exec"] {
        assert!(!c.contains_key(gone), "{gone}");
    }
    let when = c
        .get("installed")
        .and_then(toml::Value::as_datetime)
        .expect("installed");
    assert!(when.to_string().starts_with("20"), "{when}");
    assert_ne!(when.to_string(), "1999-01-01T00:00:00Z");

    // what pacman was asked, in this order: fetch and check the app,
    // install what it needs (as dependencies), install the twin
    let log = t.log();
    let pos = |what: &str| log.find(what).unwrap_or_else(|| panic!("{what}: {log}"));
    let fetched = pos("-Sw --noconfirm --noprogressbar -- gimp\n");
    let deps = pos("-S --needed --asdeps --noconfirm --noprogressbar -- babl gegl\n");
    let twin = pos("-U --noconfirm --noprogressbar -- ");
    assert!(fetched < deps && deps < twin, "{log}");
    assert!(
        !log.contains("-S --needed --noconfirm"),
        "the app itself is never installed"
    );
    assert!(t.has("babl") && t.has("gegl") && !t.has("gimp"));
    assert_eq!(pacman::twin(&t.sys, "gimp").expect("twin"), Twin::Ours);

    // the twin: links into the bundle, real folders, what the app needs
    let pkg = t.twin_file("eep-gimp-2.3.0.4.1-1-any.pkg.tar.zst");
    let list: Vec<String> = tar(&["-tf", &s(&pkg)]).lines().map(str::to_owned).collect();
    assert_eq!(list[0], ".PKGINFO", "{list:?}");
    let x = t.at("x");
    std::fs::create_dir(&x).expect("x");
    tar(&["-xpf", &s(&pkg), "-C", &s(&x)]);
    for rel in [
        "usr/bin/gimp",
        "usr/bin/gimp-3.0",
        "usr/share/applications/gimp.desktop",
        "usr/share/gimp/.MTREE",
        "etc/gimp/gimprc",
    ] {
        assert!(is_link(&x.join(rel)), "{rel}");
        assert_eq!(
            std::fs::read_link(x.join(rel)).expect(rel),
            bundle.join(rel)
        );
    }
    assert!(
        x.join("usr/share/applications")
            .symlink_metadata()
            .expect("dir")
            .is_dir()
    );
    let info = tar(&["-xOf", &s(&pkg), ".PKGINFO"]);
    for line in [
        "pkgname = eep-gimp",
        "pkgbase = eep-gimp",
        "pkgver = 2.3.0.4.1-1",
        &format!("pkgdesc = GIMP — an eep app in {}", bundle.display()),
        "url = https://github.com/prj786/eep",
        "packager = eep",
        "arch = any",
        "depend = babl",
        "depend = gegl",
        "depend = glib2",
    ] {
        assert!(info.lines().any(|l| l == line), "{line}: {info}");
    }
    assert!(!info.contains("libfoo"), "{info}");
    assert!(info.lines().any(|l| l.starts_with("builddate = ")));
    assert!(info.lines().any(|l| l.starts_with("size = ")));
    let owners = tar(&["-tvf", &s(&pkg)]);
    assert!(owners.lines().all(|l| l.contains(" root ")), "{owners}");
    assert!(
        names(&t.at("var/twins")).is_empty(),
        "the building folder goes"
    );
}

#[test]
fn what_an_install_refuses() {
    let t = setup("refuse");
    gimp(&t, "3.0.4-1");
    let me = t.me();
    let go = |a: &[&str]| install(&t.sys, me, &args(a));
    let gimp_args = ["--id", "gimp", "--name", "GIMP", "--", "gimp"];

    for (a, why) in [
        (
            vec!["--id", "GIMP", "--name", "G", "--", "gimp"],
            "not an app id",
        ),
        (
            vec!["--id", "sys-gimp", "--name", "G", "--", "gimp"],
            "not an app id",
        ),
        (vec!["--name", "G", "--", "gimp"], "--id ID is missing"),
        (vec!["--id", "gimp", "--", "gimp"], "--name NAME is missing"),
        (
            vec!["--id", "gimp", "--name", "G", "--", "--overwrite=*"],
            "not a package name",
        ),
        (
            vec!["--id", "gimp", "--name", "G", "--", "gimp", "vlc"],
            "one package",
        ),
        (vec!["--id", "gimp", "--name", "G"], "one package"),
        (
            vec![
                "--id", "gimp", "--name", "G", "--cache", "rel", "--", "gimp",
            ],
            "whole path",
        ),
        (
            vec!["--id", "gimp", "--id", "x", "--name", "G", "--", "gimp"],
            "given twice",
        ),
        (
            vec!["--id", "gimp", "--name", "G", "--tree", "/x", "--", "gimp"],
            "not an option here",
        ),
    ] {
        let e = err(go(&a));
        assert!(e.contains(why), "{a:?}: {e}");
    }

    // pacman has it already: the computer's own app, not one for /Applications
    t.mark("gimp", "Arch");
    assert!(err(go(&gimp_args)).contains("installed by pacman already"));
    std::fs::remove_file(t.at("db/gimp")).expect("rm");
    // its twin is there; or a package under that name that is not eep's
    t.mark("eep-gimp", "eep");
    assert!(err(go(&gimp_args)).contains("installed already"));
    t.mark("eep-gimp", "Arch Linux");
    assert!(err(go(&gimp_args)).contains("not eep's"));
    std::fs::remove_file(t.at("db/eep-gimp")).expect("rm");

    // something is at its folder's name: a folder, a link, a card of
    // somebody else's
    let dest = t.sys.apps.join("GIMP.eep");
    std::fs::create_dir(&dest).expect("dir");
    assert!(err(go(&gimp_args)).contains("is there already"));
    std::fs::remove_dir(&dest).expect("rm");
    std::os::unix::fs::symlink(t.at("user"), &dest).expect("link");
    assert!(err(go(&gimp_args)).contains("is there already"));
    std::fs::remove_file(&dest).expect("rm");
    write(&dest, "eep = 0\n");
    assert!(
        format!(
            "{:#}",
            install(&t.sys, me + 1, &args(&gimp_args)).expect_err("not the caller's")
        )
        .contains("is there already")
    );
    std::fs::remove_file(&dest).expect("rm");

    // another bundle of the same app, under another name
    let other = t.sys.apps.join("Gimp Old.eep");
    write(
        &other.join("card.toml"),
        "eep = 0\nid = \"gimp\"\nname = \"x\"\n",
    );
    assert!(err(go(&gimp_args)).contains("Gimp Old.eep already"));
    std::fs::remove_dir_all(&other).expect("rm");

    // only from the repositories that are allowed: the app's and what comes
    // with it
    write(
        &t.at("plan/aur-thing"),
        "chaotic|aur-thing|1|https://m/chaotic/aur-thing-1-any.pkg.tar.zst\n",
    );
    write(
        &t.at("plan/mixed"),
        "chaotic|its-dep|1|https://m/chaotic/its-dep-1-any.pkg.tar.zst\n\
         extra|mixed|1|https://m/extra/mixed-1-any.pkg.tar.zst\n",
    );
    write(
        &t.at("plan/vim"),
        "extra|gvim|1|https://m/extra/gvim-1-x86_64.pkg.tar.zst\n",
    );
    let one = |id: &str| err(go(&["--id", id, "--name", id, "--", id]));
    assert!(one("aur-thing").contains("may not install from"));
    assert!(one("mixed").contains("its-dep comes from"));
    assert!(one("vim").contains("not a package of its own"));
    assert!(one("nope").contains("target not found"));
    std::fs::write(&t.sys.config, "pacman_repos = [\"chaotic\"]\n").expect("config");
    assert!(err(go(&gimp_args)).contains("may not install from"));
    std::fs::remove_file(&t.sys.config).expect("rm");

    // a system that is behind its own package lists is upgraded first
    std::fs::write(t.at("behind"), "").expect("behind");
    assert!(err(go(&gimp_args)).contains("system updates waiting"));
    std::fs::remove_file(t.at("behind")).expect("rm");

    // an /Applications where anybody can move anybody's folder is no place
    // for an app
    chmod(&t.sys.apps, 0o777);
    assert!(err(go(&gimp_args)).contains("sticky"));
    chmod(&t.sys.apps, 0o1777);

    // nothing was fetched, installed or put anywhere
    let log = t.log();
    for never in ["-Sw ", "-S --needed", "-U "] {
        assert!(!log.contains(never), "{never}: {log}");
    }
    assert!(names(&t.sys.apps).is_empty());

    // and with all of that out of the way, it goes in
    let r = go(&gimp_args).expect("install");
    assert_eq!(r["ok"], true);
}

#[test]
fn a_failed_install_leaves_nothing_behind() {
    let t = setup("undo");
    let pkg = gimp(&t, "3.0.4-1");
    let me = t.me();
    let user = t.at("user");
    // the person's card, dropped into /Applications to ask for this app,
    // and the download eep made
    let dest = t.sys.apps.join("GIMP.eep");
    write(&dest, "eep = 0\nid = \"gimp\"\n");
    std::fs::copy(&pkg, user.join(pkg.file_name().expect("name"))).expect("copy");
    let a = args(&[
        "--id",
        "gimp",
        "--name",
        "GIMP",
        "--cache",
        &s(&user),
        "--",
        "gimp",
    ]);

    // pacman will not install the twin (a file of it is somebody else's)
    std::fs::write(t.at("fail-u"), "").expect("fail");
    let e = format!("{:#}", install(&t.sys, me, &a).expect_err("fails"));
    assert!(e.contains("conflicting files"), "{e}");
    assert!(dest.is_file(), "the dropped card is back");
    assert_eq!(
        std::fs::read_to_string(&dest).expect("card"),
        "eep = 0\nid = \"gimp\"\n"
    );
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert!(
        !t.has("babl") && !t.has("gegl"),
        "what came for it went with it"
    );
    assert!(t.has("glib2"), "what was here stays");
    assert!(!t.has("eep-gimp"));
    assert!(
        !t.at("cache").join(pkg.file_name().expect("name")).exists(),
        "what was copied into pacman's cache is taken out"
    );
    assert!(names(&t.at("var/twins")).is_empty());
    std::fs::remove_file(t.at("fail-u")).expect("rm");

    // a download of the right name and size that is not the package, and a
    // pacman that lets it through: it is never unpacked, nothing is
    // installed for it, and it leaves pacman's cache
    let mine = user.join(pkg.file_name().expect("name"));
    let mut bytes = std::fs::read(&pkg).expect("pkg");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&mine, &bytes).expect("tampered");
    let asked = t.log().matches("-S --needed --asdeps").count();
    let e = format!("{:#}", install(&t.sys, me, &a).expect_err("fails"));
    assert!(e.contains("is not the file the package lists name"), "{e}");
    assert_eq!(t.log().matches("-S --needed --asdeps").count(), asked);
    assert!(dest.is_file() && t.leftovers().is_empty());
    assert!(!t.at("cache").join(pkg.file_name().expect("name")).exists());
    std::fs::copy(&pkg, &mine).expect("the real one");

    // pacman refuses the app's own file (a bad signature): nothing at all
    // was installed for it
    std::fs::write(t.at("corrupt"), "").expect("corrupt");
    let deps_asked = || t.log().matches("-S --needed --asdeps").count();
    let before = deps_asked();
    let e = format!("{:#}", install(&t.sys, me, &a).expect_err("fails"));
    assert!(e.contains("could not fetch gimp"), "{e}");
    assert!(e.contains("signature is invalid"), "{e}");
    assert!(dest.is_file() && t.leftovers().is_empty());
    assert_eq!(
        deps_asked(),
        before,
        "pacman was not asked to install anything"
    );
    std::fs::remove_file(t.at("corrupt")).expect("rm");

    // pacman can't install what the app needs
    std::fs::write(t.at("fail"), "").expect("fail");
    assert!(install(&t.sys, me, &a).is_err());
    assert!(dest.is_file() && t.leftovers().is_empty() && !t.has("eep-gimp"));
    std::fs::remove_file(t.at("fail")).expect("rm");

    // all is well: the bundle takes the dropped card's place
    let r = install(&t.sys, me, &a).expect("install");
    assert_eq!(r["bundle"], json!(dest));
    assert!(dest.is_dir() && dest.join("card.toml").is_file());
    assert!(t.leftovers().is_empty(), "the card is gone for good");
    assert!(
        t.at("cache").join(pkg.file_name().expect("name")).is_file(),
        "pacman's cache keeps what it checked"
    );
}

#[test]
fn the_repositories_lists_are_read_as_pacman_writes_them() {
    let text = "Repository      : extra\nName            : gimp\nVersion         : 3.0.4-1\n\
                Depends On      : babl>=0.1.98  gegl\n                  glib2  libfoo.so=1-64\n\
                Optional Deps   : a: b\n\n\
                Repository      : ewe\nName            : gimp\nVersion         : 3.1-1\nDepends On      : None\n";
    let recs = records(text);
    assert_eq!(recs.len(), 2);
    assert_eq!(
        recs[0].get("Depends On").map(String::as_str),
        Some("babl>=0.1.98  gegl glib2  libfoo.so=1-64")
    );
    let first = parse_info(text, "gimp", None).expect("first");
    assert_eq!(first.version, "3.0.4-1");
    assert_eq!(first.depends, ["babl", "gegl", "glib2"]);
    let ewe = parse_info(text, "gimp", Some("ewe")).expect("ewe");
    assert_eq!(ewe.version, "3.1-1");
    assert!(ewe.depends.is_empty());
    assert!(parse_info(text, "gimp", Some("core")).is_none());
    assert!(parse_info(text, "vlc", None).is_none());
}

#[test]
fn a_twins_dependencies_are_names() {
    assert_eq!(
        pacman::dep_names(
            "babl>=0.1.98  gegl=0.4  glib2<3  libfoo.so=1-64  libbar.so  sh  java-runtime>=17  gegl  None"
        ),
        ["babl", "gegl", "glib2", "sh", "java-runtime"]
    );
    assert!(pacman::dep_names("None").is_empty());
    assert!(pacman::dep_names("").is_empty());
    assert!(pacman::dep_names("Bad  --x  ../y").is_empty());
}

#[test]
fn a_version_pacman_takes() {
    for (version, safe) in [
        ("3.0.4-1", "3.0.4.1"),
        ("2:3.0.4-1", "2.3.0.4.1"),
        ("1.2-beta+git_3", "1.2.beta+git_3"),
        ("v1 2/3", "v1.2.3"),
        ("", "0"),
        ("ü", "."),
        ("a\nb", "a.b"),
    ] {
        assert_eq!(safe_version(version), safe, "{version:?}");
    }
    assert_eq!(safe_version(&"9".repeat(500)).len(), 128);
}

#[test]
fn a_bundles_folder_name() {
    for (name, folder) in [
        ("GIMP", "GIMP.eep"),
        ("Zen Browser", "Zen Browser.eep"),
        ("  a/b\\c:d*e?f\"g<h>i|j  ", "abcdefghij.eep"),
        ("..hidden", "hidden.eep"),
        ("..", "gimp.eep"),
        ("", "gimp.eep"),
        ("/:*", "gimp.eep"),
        ("two\nlines\t", "twolines.eep"),
        ("Café", "Café.eep"),
    ] {
        assert_eq!(folder_name(name, "gimp"), folder, "{name:?}");
    }
    let long = folder_name(&"é".repeat(300), "x");
    assert!(
        long.len() <= MAX_STEM + 4 && long.ends_with("é.eep"),
        "{long}"
    );
    assert_eq!(display_name(" Two\nLines ", "x"), "TwoLines");
    assert_eq!(display_name("\n", "x"), "x");
}

#[test]
fn the_same_rule_for_an_id_as_eeps() {
    for id in [
        "gimp",
        "zen-browser",
        "a",
        "a1",
        "7zip",
        "-a",
        "A",
        "a_b",
        "a.b",
        "",
        "sys-gimp",
        "sysx",
        "ü",
        "a b",
    ] {
        assert_eq!(
            valid_id(id),
            eep_core::valid_id(id) && !id.starts_with("sys-"),
            "{id:?}"
        );
    }
    assert!(valid_id(&"a".repeat(64)) && !valid_id(&"a".repeat(65)));
    // every id's twin is a package name
    assert!(valid_package(&twin_name(&"a".repeat(64))));
}

#[test]
fn when_a_card_says_it_was_installed() {
    for secs in [0, 951_782_400, 1_764_000_000, 4_102_444_799, 1_796_000_000] {
        assert_eq!(
            rfc3339(secs),
            eep_core::time::rfc3339(secs as i64),
            "{secs}"
        );
        assert!(rfc3339(secs).parse::<toml::value::Datetime>().is_ok());
    }
}

// ── refresh ──────────────────────────────────────────────────────────────

#[test]
fn a_system_upgrade_refreshes_the_bundles_that_moved_on() {
    let t = setup("refresh");
    let me = t.me();
    gimp(&t, "3.0.2-1");
    let card = t.at("user/card.toml");
    write(
        &card,
        "icon_type = \"image/png\"\nicon_data = \"iVBORw0KGgo=\"\n",
    );
    install(
        &t.sys,
        me,
        &args(&[
            "--id",
            "gimp",
            "--name",
            "GIMP",
            "--card",
            &s(&card),
            "--",
            "gimp",
        ]),
    )
    .expect("install");
    let bundle = t.sys.apps.join("GIMP.eep");
    // an AppImage: never refreshed
    let tree = appdir(&t, "zen", Some(ZEN_ENTRY));
    // (and an app of the repositories is never replaced by one)
    let e = err(adopt(
        &t.sys,
        me,
        &args(&[
            "--id",
            "gimp",
            "--name",
            "GIMP",
            "--tree",
            &s(&tree),
            "--replace",
        ]),
    ));
    assert!(e.contains("no AppImage"), "{e}");
    adopt(
        &t.sys,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    )
    .expect("adopt");
    // an arch bundle whose package the lists no longer have: it fails alone
    write(
        &t.sys.apps.join("Gone.eep/card.toml"),
        "eep = 0\nid = \"gone-app\"\nname = \"Gone\"\nsource = \"arch\"\npackage = \"gone-app\"\nversion = \"1-1\"\n",
    );
    // a twin whose bundle was deleted, and a package that only looks like one
    t.mark("eep-deleted", "eep");
    t.mark("eep-git", "Somebody");

    // the system moved on: GIMP 3.0.4 is in the lists now
    gimp(&t, "3.0.4-1");
    let r = refresh(&t.sys).expect("refresh");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["refreshed"], json!(["gimp"]), "{r}");
    assert_eq!(r["tidied"], json!(["deleted"]), "{r}");
    assert_eq!(r["failed"][0]["id"], "gone-app", "{r}");
    assert!(
        r["failed"][0]["why"]
            .as_str()
            .is_some_and(|w| w.contains("was not found")),
        "{r}"
    );
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");

    // the same folder, the new files, the card says so and keeps its icon
    assert_eq!(
        std::fs::read_to_string(bundle.join("usr/bin/gimp-3.0")).expect("gimp"),
        "#!/bin/sh\necho gimp 3.0.4-1\n"
    );
    let c = card_of(&bundle);
    assert_eq!(
        c.get("version").and_then(toml::Value::as_str),
        Some("3.0.4-1")
    );
    assert_eq!(
        c.get("icon_type").and_then(toml::Value::as_str),
        Some("image/png")
    );
    assert_eq!(
        c.get("entry").and_then(toml::Value::as_str),
        Some("gimp.desktop")
    );
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert!(t.twin_file("eep-gimp-3.0.4.1-1-any.pkg.tar.zst").is_file());
    assert!(
        std::fs::read_to_string(t.at("db/eep-gimp"))
            .expect("twin")
            .contains("3.0.4.1-1")
    );
    assert!(!t.has("eep-deleted") && t.has("eep-git") && t.has("eep-zen"));

    // nothing moved since: nothing to do
    let r = refresh(&t.sys).expect("again");
    assert_eq!(r["refreshed"], json!([]), "{r}");
    assert_eq!(r["tidied"], json!([]), "{r}");

    // no /Applications at all (not mounted yet) is not "every app is gone":
    // nothing is touched, nothing is made
    let gone = Sys {
        apps: t.at("not-mounted"),
        ..t.sys.clone()
    };
    let e = err(refresh(&gone));
    assert!(e.contains("is missing"), "{e}");
    assert!(t.has("eep-gimp") && t.has("eep-zen") && t.has("babl"));
    assert!(!t.at("not-mounted").exists());
}

#[test]
fn a_refresh_that_fails_keeps_the_app_it_had() {
    let t = setup("refresh-undo");
    gimp(&t, "3.0.2-1");
    install(
        &t.sys,
        t.me(),
        &args(&["--id", "gimp", "--name", "GIMP", "--", "gimp"]),
    )
    .expect("install");
    let bundle = t.sys.apps.join("GIMP.eep");
    let ino = std::fs::metadata(&bundle).expect("bundle").ino();
    gimp(&t, "3.0.4-1");
    std::fs::write(t.at("fail-u"), "").expect("fail");
    let r = refresh(&t.sys).expect("refresh");
    assert_eq!(r["refreshed"], json!([]), "{r}");
    assert_eq!(r["failed"][0]["id"], "gimp", "{r}");
    assert_eq!(
        std::fs::metadata(&bundle).expect("bundle").ino(),
        ino,
        "the folder the links point into never moved"
    );
    assert_eq!(names(&bundle), ["card.toml", "etc", "usr"]);
    assert_eq!(
        std::fs::read_to_string(bundle.join("usr/bin/gimp-3.0")).expect("gimp"),
        "#!/bin/sh\necho gimp 3.0.2-1\n"
    );
    assert_eq!(
        card_of(&bundle)
            .get("version")
            .and_then(toml::Value::as_str),
        Some("3.0.2-1")
    );
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert!(t.has("eep-gimp"), "the twin it had stays");
}

// ── adopt ────────────────────────────────────────────────────────────────

#[test]
fn an_appimage_a_user_unpacked_becomes_roots() {
    let t = setup("adopt");
    let me = t.me();
    let tree = appdir(&t, "zen", Some(ZEN_ENTRY));
    // what no app in /Applications may keep: setuid, write for all
    chmod(&tree.join("AppRun"), 0o4777);
    write(&tree.join("share/x"), "x");
    chmod(&tree.join("share"), 0o2777);
    // links that lead out of the tree: kept as links, never followed
    write(&t.at("secret"), "top secret");
    write(&t.at("elsewhere/inside"), "not the app's");
    std::os::unix::fs::symlink(t.at("secret"), tree.join("outside")).expect("link");
    std::os::unix::fs::symlink(t.at("elsewhere"), tree.join("outdir")).expect("link");
    let card = t.at("user/card.toml");
    write(
        &card,
        "eep = 0\nid = \"x\"\nname = \"x\"\nsource = \"nix\"\nkind = \"gui\"\nversion = \"1.2-beta\"\n\
         url = \"https://example.org/zen.AppImage\"\nicon = \".DirIcon\"\npackage = \"bash\"\n\
         entry = \"bash.desktop\"\nout = \"appimage/zen/0123456789abcdef\"\nicon_type = \"image/png\"\n\
         icon_data = \"iVBORw0KGgo=\"\nrepo = [\"a/b\"]\nsize = -5\nsha256 = \"two\\nlines\"\n",
    );
    let r = adopt(
        &t.sys,
        me,
        &args(&[
            "--id",
            "zen",
            "--name",
            "Zen Browser",
            "--tree",
            &s(&tree),
            "--card",
            &s(&card),
        ]),
    )
    .expect("adopt");
    let bundle = t.sys.apps.join("Zen Browser.eep");
    assert_eq!(
        r,
        json!({
            "ok": true, "id": "zen", "bundle": bundle, "entry": "zen.desktop",
            "version": "1.2-beta", "replaced": false,
        })
    );
    let app = bundle.join("app");
    assert_eq!(
        std::fs::read_to_string(app.join("AppRun")).expect("AppRun"),
        "#!/bin/sh\necho zen\n"
    );
    assert_eq!(mode(&app.join("AppRun")), 0o755);
    assert_eq!(mode(&app.join("share")), 0o755);
    assert_eq!(
        std::fs::read_link(app.join(".DirIcon")).expect("link"),
        Path::new("zen.png")
    );
    assert_eq!(
        std::fs::read_link(app.join("outside")).expect("link"),
        t.at("secret")
    );
    assert_eq!(
        std::fs::read_link(app.join("outdir")).expect("link"),
        t.at("elsewhere")
    );
    assert!(!app.join("inside").exists());
    assert_eq!(mode(&bundle), 0o755);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());

    // the launcher entry is the helper's: the app's own fields, never its
    // programs; its icon through .DirIcon, inside the bundle
    let entry =
        std::fs::read_to_string(bundle.join("share/applications/zen.desktop")).expect("entry");
    assert_eq!(
        entry,
        format!(
            "[Desktop Entry]\nType=Application\nName=Zen Browser\nExec=/usr/bin/eep run zen %U\n\
             Icon={}\nTerminal=false\nX-Eep-Id=zen\nComment=A browser\n\
             Categories=Network;WebBrowser;\nMimeType=text/html;\nGenericName=Web Browser\n",
            app.join("zen.png").display()
        )
    );
    assert_eq!(mode(&bundle.join("share/applications/zen.desktop")), 0o644);

    // its card: the client's version, address and icon; nothing that names
    // a package, an entry of the system or a place of the user's
    let c = card_of(&bundle);
    for (k, v) in [
        ("id", "zen"),
        ("name", "Zen Browser"),
        ("source", "appimage"),
        ("version", "1.2-beta"),
        ("url", "https://example.org/zen.AppImage"),
        ("icon", ".DirIcon"),
    ] {
        assert_eq!(c.get(k).and_then(toml::Value::as_str), Some(v), "{k}");
    }
    // (and nothing that is not what a card's reader expects: a list, a
    // size below nothing, text over two lines)
    for gone in ["package", "entry", "out", "repo", "size", "sha256"] {
        assert!(!c.contains_key(gone), "{gone}");
    }

    // the twin: the entry alone, nothing it depends on
    let pkg = t.twin_file("eep-zen-1.2.beta-1-any.pkg.tar.zst");
    let x = t.at("x");
    std::fs::create_dir(&x).expect("x");
    tar(&["-xpf", &s(&pkg), "-C", &s(&x)]);
    assert_eq!(
        std::fs::read_link(x.join("usr/share/applications/zen.desktop")).expect("link"),
        bundle.join("share/applications/zen.desktop")
    );
    let list = tar(&["-tf", &s(&pkg)]);
    assert_eq!(
        list.lines()
            .filter(|l| !l.ends_with('/'))
            .collect::<Vec<_>>(),
        [".PKGINFO", ".MTREE", "usr/share/applications/zen.desktop"]
    );
    assert!(!tar(&["-xOf", &s(&pkg), ".PKGINFO"]).contains("depend"));
    assert_eq!(pacman::twin(&t.sys, "zen").expect("twin"), Twin::Ours);

    // again, without --replace: it is there
    let e = err(adopt(
        &t.sys,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    ));
    assert!(e.contains("already"), "{e}");
}

#[test]
fn a_tree_with_anything_but_files_folders_and_links_is_refused() {
    let t = setup("adopt-refuse");
    let me = t.me();
    let tree = appdir(&t, "zen", None);
    let go = |caller: u32, tree: &Path| {
        adopt(
            &t.sys,
            caller,
            &args(&["--id", "zen", "--name", "Zen", "--tree", &s(tree)]),
        )
    };
    // a pipe nobody writes to, deep down: not waited for, and the whole
    // tree is refused
    let fifo = tree.join("usr/lib/pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success()
    );
    let e = format!("{:#}", go(me, &tree).expect_err("a pipe"));
    assert!(
        e.contains("usr/lib/pipe is not a file, a folder or a link"),
        "{e}"
    );
    std::fs::remove_file(&fifo).expect("rm");
    // a socket
    let sock = tree.join("sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("socket");
    assert!(go(me, &tree).is_err());
    drop(listener);
    std::fs::remove_file(&sock).expect("rm");
    // somebody else's tree, or a link to one
    assert!(
        format!("{:#}", go(me + 1, &tree).expect_err("not the caller's")).contains("caller's own")
    );
    let link = t.at("user/link");
    std::os::unix::fs::symlink(&tree, &link).expect("link");
    assert!(go(me, &link).is_err());
    // what --tree and --card must be
    let e = err(adopt(&t.sys, me, &args(&["--id", "zen", "--name", "Zen"])));
    assert!(e.contains("--tree DIR is missing"), "{e}");
    let e = err(adopt(
        &t.sys,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", "rel"]),
    ));
    assert!(e.contains("whole path"), "{e}");
    let card = t.at("user/card.toml");
    write(&card, "version = \"1\"\n");
    let e = format!(
        "{:#}",
        adopt(
            &t.sys,
            me + 1,
            &args(&[
                "--id",
                "zen",
                "--name",
                "Zen",
                "--tree",
                &s(&tree),
                "--card",
                &s(&card)
            ]),
        )
        .expect_err("not the caller's card")
    );
    assert!(e.contains("not a file of the caller's own"), "{e}");
    write(&card, "this is = not [ toml");
    assert!(
        err(adopt(
            &t.sys,
            me,
            &args(&[
                "--id",
                "zen",
                "--name",
                "Zen",
                "--tree",
                &s(&tree),
                "--card",
                &s(&card)
            ]),
        ))
        .contains("not an eep card")
    );

    // nothing of any of it is left, and nothing was installed
    assert!(names(&t.sys.apps).is_empty(), "{:?}", names(&t.sys.apps));
    assert!(!t.log().contains("-U "));
    // and the tree as it is now goes in
    go(me, &tree).expect("adopt");
}

#[test]
fn replace_swaps_an_appimage_for_its_new_version() {
    let t = setup("replace");
    let me = t.me();
    // the first version has no launcher entry of its own
    let v1 = appdir(&t, "v1", None);
    let r = adopt(
        &t.sys,
        me,
        &args(&["--id", "zen-browser", "--name", "Zen", "--tree", &s(&v1)]),
    )
    .expect("v1");
    assert_eq!(r["entry"], "zen-browser.desktop");
    let bundle = t.sys.apps.join("Zen.eep");
    let entry = std::fs::read_to_string(bundle.join("share/applications/zen-browser.desktop"))
        .expect("entry");
    assert!(
        entry.contains("\nName=Zen\n")
            && entry.contains("\nExec=/usr/bin/eep run zen-browser %U\n"),
        "{entry}"
    );
    // no icon named by a card: the entry has none
    assert!(!entry.contains("Icon="), "{entry}");

    let v2 = appdir(&t, "v2", Some(ZEN_ENTRY));
    write(&v2.join("AppRun"), "#!/bin/sh\necho zen 2\n");
    let card = t.at("user/card.toml");
    write(&card, "version = \"2.0\"\n");
    let a = args(&[
        "--id",
        "zen-browser",
        "--name",
        "Zen Browser",
        "--tree",
        &s(&v2),
        "--card",
        &s(&card),
        "--replace",
    ]);
    // the bundle's folder itself never moves — the twin's links point into
    // it, and its name is never free for anybody else's: only what is in
    // it is swapped
    let folder = || std::fs::metadata(&bundle).expect("bundle").ino();
    let ino = folder();
    // pacman will not take the new twin: the old app stays whole
    std::fs::write(t.at("fail-u"), "").expect("fail");
    assert!(adopt(&t.sys, me, &a).is_err());
    assert_eq!(
        std::fs::read_to_string(bundle.join("app/AppRun")).expect("AppRun"),
        "#!/bin/sh\necho zen\n"
    );
    assert_eq!(names(&bundle), ["app", "card.toml", "share"]);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert!(t.has("eep-zen-browser"));
    assert_eq!(folder(), ino);
    std::fs::remove_file(t.at("fail-u")).expect("rm");

    let r = adopt(&t.sys, me, &a).expect("v2");
    assert_eq!(r["replaced"], true);
    assert_eq!(r["bundle"], json!(bundle), "the same folder");
    assert_eq!(folder(), ino);
    assert_eq!(mode(&bundle), 0o755);
    assert_eq!(
        std::fs::read_to_string(bundle.join("app/AppRun")).expect("AppRun"),
        "#!/bin/sh\necho zen 2\n"
    );
    assert_eq!(names(&bundle.join("share/applications")), ["zen.desktop"]);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert!(
        std::fs::read_to_string(t.at("db/eep-zen-browser"))
            .expect("twin")
            .contains("2.0-1")
    );
}

// ── remove ───────────────────────────────────────────────────────────────

#[test]
fn remove_takes_the_twin_and_the_folder() {
    let t = setup("remove");
    let me = t.me();
    gimp(&t, "3.0.4-1");
    install(
        &t.sys,
        me,
        &args(&["--id", "gimp", "--name", "GIMP", "--", "gimp"]),
    )
    .expect("install");
    let bundle = t.sys.apps.join("GIMP.eep");

    // not apps of /Applications: refused before anything is touched
    t.mark("eep-git", "Somebody");
    write(
        &t.sys.apps.join("Kitty.eep"),
        "eep = 0\nid = \"sys-kitty\"\nsource = \"system\"\n",
    );
    for (a, why) in [
        (vec!["--", "gimp", "vlc"], "vlc is not an app"),
        (vec!["--", "git"], "git is not an app"),
        (vec!["--", "sys-kitty"], "not an app id"),
        (vec!["gimp"], "come after --"),
        (vec!["--"], "between 1 and"),
        (vec!["--", "gimp", "gimp"], "named twice"),
    ] {
        let e = err(remove(&t.sys, &args(&a)));
        assert!(e.contains(why), "{a:?}: {e}");
    }
    assert!(bundle.is_dir() && t.has("eep-gimp") && t.has("eep-git"));

    // pacman is busy: kept, to be tried again
    std::fs::write(t.at("locked"), "").expect("lock");
    let r = remove(&t.sys, &args(&["--", "gimp"])).expect("busy");
    assert_eq!(r["kept"][0]["id"], "gimp", "{r}");
    assert!(
        r["kept"][0]["why"]
            .as_str()
            .is_some_and(|w| w.contains("unable to lock database")),
        "{r}"
    );
    assert!(bundle.is_dir() && t.has("eep-gimp"));
    std::fs::remove_file(t.at("locked")).expect("unlock");

    // a bundle whose twin is gone already, and one with both
    let tree = appdir(&t, "zen", None);
    adopt(
        &t.sys,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    )
    .expect("adopt");
    std::fs::remove_file(t.at("db/eep-zen")).expect("rm");
    let r = remove(&t.sys, &args(&["--", "gimp", "zen"])).expect("remove");
    assert_eq!(
        r,
        json!({ "ok": true, "removed": ["gimp", "zen"], "kept": [] })
    );
    assert!(
        t.log()
            .contains("-Rns --noconfirm --noprogressbar -- eep-gimp\n")
    );
    assert!(!t.has("eep-gimp") && t.has("eep-git"));
    assert_eq!(names(&t.sys.apps), ["Kitty.eep"]);
}

// ── what the helper had before, and keeps ────────────────────────────────

#[test]
fn ids_only() {
    assert!(ids(&args(&["--", "gimp", "zen-browser"])).is_ok());
    assert!(ids(&args(&["gimp"])).is_err(), "no --");
    assert!(ids(&args(&["--"])).is_err(), "none");
    assert!(ids(&args(&["--", "gimp", "gimp"])).is_err(), "twice");
    assert!(ids(&args(&["--", "--all"])).is_err(), "an option");
    assert!(ids(&args(&["--", "../x"])).is_err(), "a path");
    let many: Vec<String> = std::iter::once("--".to_owned())
        .chain((0..=MAX_IDS).map(|i| format!("p{i}")))
        .collect();
    assert!(ids(&many).is_err(), "too many");
}

#[test]
fn a_users_downloads_are_copied_not_trusted() {
    let t = setup("seed");
    let me = t.me();
    let (user, cache) = (t.at("user"), t.at("cache"));
    let rows = [
        Row {
            repo: "extra".into(),
            name: "gimp".into(),
            size: 4,
            file: "gimp-3-x86_64.pkg.tar.zst".into(),
        },
        Row {
            repo: "extra".into(),
            name: "babl".into(),
            size: 1000,
            file: "babl-1-x86_64.pkg.tar.zst".into(),
        },
        Row {
            repo: "extra".into(),
            name: "evil".into(),
            size: 4,
            file: "../evil.pkg.tar.zst".into(),
        },
    ];
    std::fs::write(user.join("gimp-3-x86_64.pkg.tar.zst"), "gimp").expect("pkg");
    std::fs::write(user.join("gimp-3-x86_64.pkg.tar.zst.sig"), "sig").expect("sig");
    // half a download: not the size the list names
    std::fs::write(user.join("babl-1-x86_64.pkg.tar.zst"), "half").expect("pkg");
    std::fs::write(t.at("evil.pkg.tar.zst"), "evil").expect("pkg");
    assert_eq!(
        seed(&user, &cache, &rows, me).len(),
        2,
        "the package and its signature"
    );
    assert_eq!(
        std::fs::read_to_string(cache.join("gimp-3-x86_64.pkg.tar.zst")).expect("copied"),
        "gimp"
    );
    assert!(cache.join("gimp-3-x86_64.pkg.tar.zst.sig").exists());
    assert!(!cache.join("babl-1-x86_64.pkg.tar.zst").exists());
    // nothing half done left, nothing outside the cache written
    assert_eq!(names(&cache).len(), 2, "{:?}", names(&cache));
    // a file that is there is never replaced; another user's is not read
    std::fs::write(user.join("gimp-3-x86_64.pkg.tar.zst"), "new!").expect("pkg");
    assert!(seed(&user, &cache, &rows, me).is_empty());
    std::fs::remove_file(cache.join("gimp-3-x86_64.pkg.tar.zst")).expect("rm");
    assert!(
        seed(&user, &cache, &rows, me + 1).is_empty(),
        "not the caller's file"
    );

    // the whole install, with the download handed over: pacman finds it in
    // its cache and does not fetch it
    std::fs::remove_dir_all(&cache).expect("rm");
    std::fs::create_dir(&cache).expect("mkdir");
    let pkg = gimp(&t, "3.0.4-1");
    let file = pkg.file_name().expect("name");
    std::fs::rename(&pkg, user.join(file)).expect("move");
    let r = install(
        &t.sys,
        me,
        &args(&[
            "--id",
            "gimp",
            "--name",
            "GIMP",
            "--cache",
            &s(&user),
            "--",
            "gimp",
        ]),
    )
    .expect("install");
    assert_eq!(r["ok"], true, "{r}");
    assert!(cache.join(file).is_file());
    assert!(!t.at("mirror").join(file).exists());
}

#[test]
fn nothing_is_left_to_the_callers_umask_or_folder() {
    let t = setup("modes");
    let me = t.me();
    gimp(&t, "3.0.4-1");
    install(
        &t.sys,
        me,
        &args(&["--id", "gimp", "--name", "GIMP", "--", "gimp"]),
    )
    .expect("install");
    assert_eq!(mode(&t.at("var/helper.lock")), 0o600);
    assert_eq!(mode(&t.at("var/twins")), 0o700);
    // a folder somebody else can write to is no place for eep's state (or
    // the twins pacman installs): refused before anything is read from it
    let open = t.at("open");
    std::fs::create_dir(&open).expect("mkdir");
    chmod(&open, 0o777);
    let forged = Sys {
        state: open.clone(),
        ..t.sys.clone()
    };
    let e = err(remove(&forged, &args(&["--", "gimp"])));
    assert!(e.contains("not root's alone"), "{e}");
    assert!(t.has("eep-gimp"));
    // ...and its twins folder neither
    chmod(&open, 0o755);
    std::fs::create_dir(open.join("twins")).expect("mkdir");
    chmod(&open.join("twins"), 0o777);
    let tree = appdir(&t, "zen", None);
    let e = err(adopt(
        &forged,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    ));
    assert!(e.contains("not root's alone"), "{e}");
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    // ...and ones that are not there are made closed
    let fresh = Sys {
        state: t.at("fresh"),
        apps: t.at("fresh-apps"),
        ..t.sys.clone()
    };
    adopt(
        &fresh,
        me,
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    )
    .expect("adopt");
    assert_eq!(mode(&t.at("fresh")), 0o755);
    assert_eq!(mode(&t.at("fresh/twins")), 0o700);
    assert_eq!(mode(&t.at("fresh-apps")), 0o1777);
}

#[test]
fn a_hostile_download_folder() {
    let t = setup("hostile");
    let me = t.me();
    let (user, cache) = (t.at("user"), t.at("cache"));
    let row = |file: &str, size: u64| Row {
        repo: "extra".into(),
        name: "x".into(),
        size,
        file: file.into(),
    };
    // a link to a file of the right size: root reads nothing through it
    std::fs::write(t.at("secret"), "top secret").expect("secret");
    std::os::unix::fs::symlink(t.at("secret"), user.join("link-1-any.pkg.tar.zst")).expect("link");
    // a pipe nobody writes to: not waited for
    let fifo = user.join("pipe-1-any.pkg.tar.zst");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success()
    );
    // a folder under a package's name
    std::fs::create_dir(user.join("dir-1-any.pkg.tar.zst")).expect("dir");
    let rows = [
        row("link-1-any.pkg.tar.zst", 10),
        row("pipe-1-any.pkg.tar.zst", 0),
        row("dir-1-any.pkg.tar.zst", 0),
    ];
    assert!(seed(&user, &cache, &rows, me).is_empty());
    assert!(
        names(&cache).is_empty(),
        "nothing copied, nothing half done"
    );
    // what is copied is root's to change only, whatever the umask was
    std::fs::write(user.join("ok-1-any.pkg.tar.zst"), "fine").expect("pkg");
    assert_eq!(
        seed(&user, &cache, &[row("ok-1-any.pkg.tar.zst", 4)], me).len(),
        1
    );
    assert_eq!(mode(&cache.join("ok-1-any.pkg.tar.zst")), 0o644);
}

#[test]
fn the_same_rule_for_a_package_name_as_eeps() {
    for name in [
        "gimp",
        "libreoffice-fresh",
        "gtk4",
        "lib32-mesa",
        "7zip",
        "_x",
        "a+b",
        "a.b",
        "a@b",
        "",
        "-Syu",
        "--root=/x",
        "../x",
        "a b",
        "Gimp",
        "a/b",
        ".x",
        "x;y",
        "x:y",
        "x=y",
        "a\nb",
        "ü",
    ] {
        assert_eq!(
            valid_package(name),
            eep_core::card::valid_package(name),
            "{name:?}"
        );
    }
    let long = "a".repeat(97);
    assert!(!valid_package(&long) && !eep_core::card::valid_package(&long));
}

#[test]
fn plans_parse() {
    let rows = parse_plan(
        "extra|lensfun|402059|https://m/extra/os/x86_64/lensfun-1:0.3.4-6-x86_64.pkg.tar.zst\n\
         garbage\nextra|x|notanumber|https://m/x\n",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].file, "lensfun-1:0.3.4-6-x86_64.pkg.tar.zst");
    assert!(valid_file(&rows[0].file));
    assert!(!valid_file("../x.pkg.tar.zst") && !valid_file(".x.pkg.tar.zst"));
    assert!(!valid_file("readme.txt"));
    assert_eq!(
        said(b"warning: x\nerror: target not found: y\n", "?"),
        "target not found: y"
    );
    assert_eq!(said(b"", "nothing said"), "nothing said");
}

#[test]
fn an_entry_whose_name_is_no_plain_id_gets_the_apps() {
    let t = setup("entry-name");
    let tree = appdir(&t, "zen", None);
    write(&tree.join("Zen Browser.desktop"), ZEN_ENTRY);
    let r = adopt(
        &t.sys,
        t.me(),
        &args(&["--id", "zen", "--name", "Zen", "--tree", &s(&tree)]),
    )
    .expect("adopt");
    assert_eq!(r["entry"], "zen.desktop");
    let entry = std::fs::read_to_string(t.sys.apps.join("Zen.eep/share/applications/zen.desktop"))
        .expect("entry");
    assert!(
        entry.contains("\nName=Zen Browser\n"),
        "its fields still count: {entry}"
    );
    for (name, plain) in [
        ("org.mozilla.firefox.desktop", true),
        ("zen_browser-2.desktop", true),
        ("Zen Browser.desktop", false),
        (".desktop", false),
        ("-x.desktop", false),
        (".x.desktop", false),
        ("x.desktop.bak", false),
        ("ü.desktop", false),
    ] {
        assert_eq!(adopt::plain_entry(name), plain, "{name}");
    }
}

#[test]
fn a_file_inside_a_tree_and_nowhere_else() {
    let t = setup("inside");
    let root = t.at("user/app");
    write(&root.join("share/icons/zen.png"), "PNG");
    std::os::unix::fs::symlink("share/icons/zen.png", root.join(".DirIcon")).expect("link");
    std::os::unix::fs::symlink("icons", root.join("share/pics")).expect("link");
    std::os::unix::fs::symlink("../../secret", root.join("share/up")).expect("link");
    std::os::unix::fs::symlink("/etc/hostname", root.join("abs")).expect("link");
    std::os::unix::fs::symlink("loop", root.join("loop")).expect("link");
    write(&t.at("user/secret"), "x");
    let want = Some(root.join("share/icons/zen.png"));
    assert_eq!(adopt::file_in_tree(&root, ".DirIcon"), want);
    assert_eq!(adopt::file_in_tree(&root, "share/pics/zen.png"), want);
    assert_eq!(
        adopt::file_in_tree(&root, "share/../share/icons/zen.png"),
        want
    );
    for no in [
        "share/up",
        "abs",
        "loop",
        "../secret",
        "/etc/hostname",
        "share",
        "share/icons/zen.png/x",
        "missing",
    ] {
        assert_eq!(adopt::file_in_tree(&root, no), None, "{no}");
    }
}
