//! Apps from the repositories, with a stand-in pacman, mirror and helper.

use super::*;
use crate::testing::script;

/// What the stand-in helper does, as eep's does by its spec: it records
/// its arguments; `install` puts the package into a bundle (with the card
/// it was handed, its version said) and the twin's launcher entry into
/// `/usr/share/applications`; `adopt` copies the tree into a bundle
/// (`--replace`: swaps the one that is there) and makes the launcher entry;
/// `remove` takes bundles away. A card file of the bundle's name is
/// replaced by the bundle. `declined`: the person closed the dialog
/// (pkexec's 126); `refuse`: pacman said no.
const HELPER: &str = r#"
: "${R:?}" "${APPS:?}" "${ENTRIES:?}"
echo "$*" >> "$R/helper.log"
[ -e "$R/declined" ] && exit 126
[ -e "$R/refuse" ] && { echo '{"ok":false,"error":"pacman could not install it"}'; exit 0; }
verb=$1; shift
id=; name=; card=; cache=; tree=; replace=
while [ $# -gt 0 ]; do
  case "$1" in
    --id) id=$2; shift 2 ;;
    --name) name=$2; shift 2 ;;
    --card) card=$2; shift 2 ;;
    --cache) cache=$2; shift 2 ;;
    --tree) tree=$2; shift 2 ;;
    --replace) replace=1; shift ;;
    --) shift; break ;;
    *) echo '{"ok":false,"error":"unknown argument"}'; exit 0 ;;
  esac
done
bundle_of() {
  for c in "$APPS"/*.eep/card.toml; do
    grep -qx "id = \"$1\"" "$c" 2>/dev/null && { dirname "$c"; return; }
  done
}
place() {
  if [ -d "$APPS/${name:?}.eep" ]; then
    rm -r -- "$1"; echo '{"ok":false,"error":"the folder is there"}'; exit 0
  fi
  [ -f "$APPS/$name.eep" ] && rm -- "$APPS/$name.eep"
  mv "$1" "$APPS/$name.eep"
}
mkdir -p "$ENTRIES"
case "$verb" in
install)
  pkg=$1
  [ -e "$R/db/eep-$id" ] && { echo '{"ok":false,"error":"installed already"}'; exit 0; }
  cp "$cache"/* "$R/pkgcache/" 2>/dev/null
  new="$APPS/.new-${id:?}"; mkdir -p "$new/usr/bin"
  printf '#!/bin/sh\n' > "$new/usr/bin/$pkg"
  sed 's/^version = .*/version = "3.2-1"/' "$card" > "$new/card.toml"
  place "$new"
  touch "$R/db/eep-$id" "$R/db/babl"
  printf '[Desktop Entry]\nType=Application\nName=%s\nExec=%s\n' "$name" "$pkg" > "$ENTRIES/$pkg.desktop"
  echo '{"ok":true,"id":"'"$id"'","bundle":"'"$APPS/$name.eep"'","package":"'"$pkg"'","version":"3.2-1","deps_installed":["babl"]}'
  ;;
adopt)
  old=$(bundle_of "$id")
  [ -n "$old" ] && [ -z "$replace" ] && { echo '{"ok":false,"error":"installed already"}'; exit 0; }
  new="$APPS/.new-${id:?}"; mkdir -p "$new/share/applications"
  cp -R "$tree" "$new/app"
  cp "$card" "$new/card.toml"
  entry=$(cd "$tree" && ls -- *.desktop 2>/dev/null | head -n 1)
  [ -n "$entry" ] || entry="$id.desktop"
  printf '[Desktop Entry]\nType=Application\nName=%s\nExec=/usr/bin/eep run %s %%U\nX-Eep-Id=%s\n' "$name" "$id" "$id" > "$new/share/applications/$entry"
  [ -n "$old" ] && rm -r -- "$old"
  place "$new"
  ln -sf "$APPS/$name.eep/share/applications/$entry" "$ENTRIES/$entry"
  touch "$R/db/eep-$id"
  echo '{"ok":true,"id":"'"$id"'","bundle":"'"$APPS/$name.eep"'"}'
  ;;
remove)
  removed=
  for i; do
    b=$(bundle_of "$i")
    [ -n "$b" ] && rm -r -- "$b"
    [ -e "$R/db/eep-$i" ] && rm -- "$R/db/eep-$i"
    removed="$removed${removed:+,}\"$i\""
  done
  echo '{"ok":true,"removed":['"$removed"'],"kept":[]}'
  ;;
esac
"#;

/// A stand-in Arch system beside the test's apps folder: a pacman that
/// knows `gimp` (which needs `babl`) from the mirror at `mirror` and keeps
/// what is "installed" as files in `db/`, and the helper above.
pub(crate) fn fake(p: &Paths, mirror: &str) -> Pacman {
    let root = p.apps.parent().expect("root");
    for d in ["db", "pkgcache"] {
        std::fs::create_dir_all(root.join(d)).expect("mkdir");
    }
    let r = root.display();
    script(
        &root.join("pacman"),
        &format!(
            r#"#!/bin/sh
db={r}/db
case "$1" in
--version) echo fake ;;
-Q) shift; shift; for p; do [ -e "$db/$p" ] && echo "$p 1.0-1"; done; exit 0 ;;
-Qu) [ -e {r}/behind ] && echo "linux 6.1-1 -> 6.2-1"; exit 0 ;;
-Sp) for last; do :; done
     case "$last" in
       gimp) [ -e "$db/babl" ] || echo "extra|babl|0.1-1|9|{mirror}/old/babl-0.1-1-x86_64.pkg.tar.zst"
             echo "extra|gimp|3.2-1|8|{mirror}/extra/gimp-3.2-1-x86_64.pkg.tar.zst" ;;
       *) echo "error: target not found: $last" >&2; exit 1 ;;
     esac ;;
esac
"#
        ),
    );
    script(
        &root.join("pacman-conf"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in CacheDir) echo {r}/pkgcache/ ;; --repo) echo {mirror}/old; echo {mirror}/extra ;; esac\n"
        ),
    );
    let vars = format!(
        "#!/bin/sh\nR='{r}'\nAPPS='{}'\nENTRIES='{}'\n",
        p.apps.display(),
        p.entries.display()
    );
    script(&root.join("helper"), &format!("{vars}{HELPER}"));
    script(&root.join("bsdtar"), "#!/bin/sh\n");
    Pacman {
        pacman: root.join("pacman"),
        conf: root.join("pacman-conf"),
        helper: root.join("helper"),
        pkexec: None,
        bsdtar: root.join("bsdtar"),
    }
}

/// `pm`, asking the person through a stand-in pkexec, so that "the dialog
/// was closed" (126) reads as it does.
pub(crate) fn asking(pm: &Pacman) -> Pacman {
    let pkexec = pm.helper.with_file_name("pkexec");
    script(&pkexec, "#!/bin/sh\nexec \"$@\"\n");
    Pacman {
        pkexec: Some(pkexec),
        ..pm.clone()
    }
}

/// The helper's command lines so far.
pub(crate) fn asked(p: &Paths) -> Vec<String> {
    std::fs::read_to_string(p.apps.parent().expect("root").join("helper.log"))
        .map(|l| l.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

pub(crate) fn mirror() -> String {
    fetch::tests::serve(|path| match path {
        // the first mirror moved on: only the second still has babl
        "/extra/babl-0.1-1-x86_64.pkg.tar.zst" => Some(b"babl pkg.".to_vec()),
        "/extra/gimp-3.2-1-x86_64.pkg.tar.zst" => Some(b"gimp pkg".to_vec()),
        "/extra/gimp-3.2-1-x86_64.pkg.tar.zst.sig" => Some(b"sig".to_vec()),
        _ => None,
    })
}

fn gimp<'a>() -> Wanted<'a> {
    Wanted {
        id: "gimp",
        name: "GIMP",
        package: "gimp",
        entry: Some("gimp.desktop"),
        kind: Kind::Gui,
        icon: None,
        card: None,
    }
}

#[test]
fn an_app_from_the_repositories_into_its_bundle() {
    let ctx = crate::appimage::tests::test_ctx(&crate::appimage::tests::tmp("pacman-in"));
    let p = &ctx.p;
    let root = p.apps.parent().expect("root").to_path_buf();
    let pm = fake(p, &mirror());
    assert!(pm.here() && pm.ready());
    let plan = pm.plan(&["gimp".into()]).expect("plan");
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[1].file(), "gimp-3.2-1-x86_64.pkg.tar.zst");
    assert!(pm.plan(&["nope".into()]).is_err());
    assert!(pm.plan(&["--root=/x".into()]).is_err(), "not a name");

    let mut act = Activity::new(p);
    let r = install(p, &pm, &gimp(), &mut act, &|| false).expect("installed");
    assert_eq!(r["card"], json!(p.apps.join("GIMP.eep")), "{r}");
    assert_eq!(
        (r["version"].as_str(), r["bundle"].as_bool()),
        (Some("3.2-1"), Some(true))
    );
    assert_eq!(r["deps_installed"], json!(["babl"]));
    assert_eq!(
        (r["download_full"].as_u64(), r["fetched"].as_u64()),
        (Some(17), Some(2))
    );
    // downloaded by eep (the second mirror had babl), handed to pacman
    // with the signature that was there, and not kept
    for f in [
        "babl-0.1-1-x86_64.pkg.tar.zst",
        "gimp-3.2-1-x86_64.pkg.tar.zst",
        "gimp-3.2-1-x86_64.pkg.tar.zst.sig",
    ] {
        assert!(root.join("pkgcache").join(f).is_file(), "{f}");
    }
    assert!(!downloads(p).exists());
    // the one root step, with the card eep made for the bundle
    let card = p
        .stage()
        .join(format!("gimp.{}.card.toml", std::process::id()));
    assert_eq!(
        asked(p),
        [format!(
            "install --id gimp --name GIMP --card {} --cache {} -- gimp",
            card.display(),
            downloads(p).display()
        )]
    );
    assert!(!card.exists(), "the card went into the bundle");
    let f = crate::cards::find(p, "gimp").expect("the bundle");
    assert!(f.bundle && f.card.is_arch());
    assert_eq!(f.card.entry.as_deref(), Some("gimp.desktop"));
    assert_eq!(f.card.version, "3.2-1");

    // pacman has the package itself: here already, nobody is asked
    std::fs::write(root.join("db/vlc-pkg"), "").expect("db");
    let vlc = Wanted {
        id: "vlc",
        name: "VLC",
        package: "vlc-pkg",
        ..gimp()
    };
    let r = install(p, &pm, &vlc, &mut act, &|| false).expect("here");
    assert_eq!(
        (r["already"].as_str(), r["version"].as_str()),
        (Some("pacman"), Some("1.0-1"))
    );
    assert_eq!(asked(p).len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn what_stops_an_install_before_anybody_is_asked() {
    let ctx = crate::appimage::tests::test_ctx(&crate::appimage::tests::tmp("pacman-stop"));
    let p = &ctx.p;
    let root = p.apps.parent().expect("root").to_path_buf();
    let pm = fake(p, &mirror());
    let mut act = Activity::new(p);

    // the system is behind its own package lists
    std::fs::write(root.join("behind"), "").expect("behind");
    let e = install(p, &pm, &gimp(), &mut act, &|| false).expect_err("behind");
    assert!(format!("{e:#}").contains("system updates waiting"), "{e:#}");
    std::fs::remove_file(root.join("behind")).expect("rm");
    // the card left while it downloaded
    let e = install(p, &pm, &gimp(), &mut act, &|| true).expect_err("stopped");
    assert!(format!("{e:#}").contains("stopped"), "{e:#}");
    // a package the lists don't have
    let ghost = Wanted {
        id: "ghost",
        name: "Ghost",
        package: "ghost",
        ..gimp()
    };
    let e = install(p, &pm, &ghost, &mut act, &|| false).expect_err("unknown");
    assert!(
        format!("{e:#}").contains("system update brings newer"),
        "{e:#}"
    );
    assert!(asked(p).is_empty(), "none of these reached the root step");

    // the person closes the password dialog (pkexec answers 126): said
    // so as its own kind of failure, which the watcher does not retry
    std::fs::write(root.join("declined"), "").expect("declined");
    let e = install(p, &asking(&pm), &gimp(), &mut act, &|| false).expect_err("declined");
    assert!(e.downcast_ref::<Declined>().is_some(), "{e:#}");
    assert_eq!(asked(p).len(), 1);
    // what was downloaded is kept for the next try; no bundle came
    assert!(downloads(p).join("gimp-3.2-1-x86_64.pkg.tar.zst").is_file());
    assert!(!p.apps.join("GIMP.eep").exists());
    // the password was given, and pacman said no: the person's to see too
    std::fs::remove_file(root.join("declined")).expect("rm");
    std::fs::write(root.join("refuse"), "").expect("refuse");
    let e = install(p, &pm, &gimp(), &mut act, &|| false).expect_err("refused");
    assert!(
        needs_the_person(&e) && e.downcast_ref::<Refused>().is_some(),
        "{e:#}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plans_and_declines() {
    let rows = parse_plan(
        "extra|lensfun|1:0.3.4-6|402059|https://m/extra/os/x86_64/lensfun-1:0.3.4-6-x86_64.pkg.tar.zst\n\
         nonsense\n",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version, "1:0.3.4-6");
    assert_eq!(rows[0].file(), "lensfun-1:0.3.4-6-x86_64.pkg.tar.zst");
    let e: anyhow::Error = Declined("no").into();
    assert!(e.downcast_ref::<Declined>().is_some());
}
