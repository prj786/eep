use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::shape::{self, Found, How, Shape};
use super::{elf, unpack};
use crate::appimage::tests::tmp;

/// A file that looks like a program to eep (an ELF's first bytes), never run.
fn fake_elf(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut bytes = b"\x7fELF".to_vec();
    bytes.resize(64, 0);
    std::fs::write(path, bytes).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg'/>";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

/// An `app.asar` holding these files (Electron's layout).
fn fake_asar(path: &Path, files: &[(&str, &[u8])]) {
    let mut table = serde_json::Map::new();
    let mut offset = 0usize;
    let mut data = Vec::new();
    for (name, bytes) in files {
        table.insert(
            (*name).to_owned(),
            serde_json::json!({ "size": bytes.len(), "offset": offset.to_string() }),
        );
        offset += bytes.len();
        data.extend_from_slice(bytes);
    }
    let json = serde_json::json!({ "files": table }).to_string();
    let padded = (json.len() + 3) & !3;
    let payload = 4 + padded;
    let header = 4 + payload;
    let mut out = Vec::new();
    for v in [4usize, header, payload, json.len()] {
        out.extend_from_slice(&u32::try_from(v).expect("small").to_le_bytes());
    }
    out.extend_from_slice(json.as_bytes());
    out.resize(16 + padded, 0);
    out.extend_from_slice(&data);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, out).expect("write");
}

fn app_of(found: Found) -> Shape {
    match found {
        Found::App(s) => *s,
        Found::Choose { programs, .. } => panic!("asked to choose among {programs:?}"),
    }
}

// ── what eep reads ───────────────────────────────────────────────────────

#[test]
fn archive_names() {
    assert!(unpack::is_archive_name("Antigravity.tar.gz"));
    assert!(unpack::is_archive_name("zed-linux-x86_64.TAR.XZ"));
    assert!(unpack::is_archive_name("app.zip"));
    assert!(unpack::is_archive_name("x.tzst"));
    assert!(!unpack::is_archive_name(".tar.gz"));
    assert!(!unpack::is_archive_name(".hidden.tar.gz"));
    assert!(!unpack::is_archive_name("notes.gz"));
    assert!(!unpack::is_archive_name("App.AppImage"));
    assert_eq!(unpack::stem("Antigravity.tar.gz"), "Antigravity");
    assert_eq!(
        unpack::stem("jetbrains-toolbox-3.10.0.90010.tar.gz"),
        "jetbrains-toolbox-3.10.0.90010"
    );
}

#[test]
fn one_folder_at_the_top_is_the_app() {
    let root = tmp("unwrap");
    std::fs::create_dir_all(root.join("Antigravity-x64/resources")).expect("mkdir");
    assert_eq!(shape::unwrap(&root), root.join("Antigravity-x64"));
    // macOS's leftovers don't count
    std::fs::create_dir_all(root.join("__MACOSX")).expect("mkdir");
    assert_eq!(shape::unwrap(&root), root.join("Antigravity-x64"));
    put(&root.join("README"), "x");
    assert_eq!(shape::unwrap(&root), root);
}

#[test]
fn an_electron_app_says_who_it_is_in_its_asar() {
    let app = tmp("electron").join("Antigravity-x64");
    fake_elf(&app.join("antigravity"));
    fake_elf(&app.join("chrome-sandbox"));
    fake_elf(&app.join("chrome_crashpad_handler"));
    fake_elf(&app.join("libffmpeg.so"));
    fake_elf(&app.join("resources/bin/language_server"));
    // Electron's own version: never the app's
    put(&app.join("version"), "44.9.1");
    let pkg = br#"{"name":"antigravity","productName":"Antigravity","version":"2.37.0",
        "description":"Antigravity - Agentic Desktop Application","main":"dist/main.js"}"#;
    fake_asar(
        &app.join("resources/app.asar"),
        &[("package.json", pkg), ("icon.png", PNG)],
    );
    let s = app_of(shape::recognise(&app, "Antigravity.tar.gz", None).expect("recognised"));
    assert_eq!(s.how, How::Electron);
    assert_eq!(s.name, "Antigravity");
    assert_eq!(s.version, "2.37.0");
    assert_eq!(s.program, "antigravity");
    assert_eq!(s.fields.wm_class.as_deref(), Some("antigravity"));
    assert_eq!(s.icon_bytes.as_deref(), Some(PNG));
    assert!(!s.keeps_itself);
}

#[test]
fn jetbrains_toolbox_keeps_itself() {
    let app = tmp("toolbox").join("jetbrains-toolbox-3.10.0.90010");
    fake_elf(&app.join("bin/jetbrains-toolbox"));
    fake_elf(&app.join("bin/askpass"));
    fake_elf(&app.join("bin/jre/bin/java"));
    put(
        &app.join("bin/jetbrains-toolbox.desktop"),
        "[Desktop Entry]\nType=Application\nName=JetBrains Toolbox\nExec=jetbrains-toolbox\nIcon=jetbrains-toolbox\n",
    );
    put(&app.join("bin/build.txt"), "3.10.0.90010\n");
    put(&app.join("bin/toolbox.svg"), SVG);
    let s = app_of(
        shape::recognise(&app, "jetbrains-toolbox-3.10.0.90010.tar.gz", None).expect("recognised"),
    );
    assert_eq!(s.how, How::Toolbox);
    assert!(s.keeps_itself);
    assert_eq!(s.name, "JetBrains Toolbox");
    assert_eq!(s.version, "3.10.0.90010");
    assert_eq!(s.program, "bin/jetbrains-toolbox");
    assert_eq!(s.icon.as_deref(), Some("bin/toolbox.svg"));
    assert_eq!(s.entry.as_deref(), Some("jetbrains-toolbox.desktop"));
}

#[test]
fn a_jetbrains_ide_has_its_product_info() {
    let app = tmp("ide").join("idea-IU-262.1");
    fake_elf(&app.join("bin/idea"));
    put(&app.join("bin/idea.sh"), "#!/bin/sh\n");
    fake_elf(&app.join("bin/fsnotifier"));
    put(&app.join("bin/idea.svg"), SVG);
    put(
        &app.join("product-info.json"),
        r#"{"name":"IntelliJ IDEA","version":"2026.2","productCode":"IU",
            "svgIconPath":"bin/idea.svg",
            "launch":[{"os":"macOS","launcherPath":"../MacOS/idea"},
                      {"os":"Linux","arch":"amd64","launcherPath":"bin/idea","startupWmClass":"jetbrains-idea"}]}"#,
    );
    let s = app_of(shape::recognise(&app, "ideaIU-2026.2.tar.gz", None).expect("recognised"));
    assert_eq!(s.how, How::JetBrains);
    assert_eq!(s.name, "IntelliJ IDEA");
    assert_eq!(s.version, "2026.2");
    assert_eq!(s.program, "bin/idea");
    assert_eq!(s.icon.as_deref(), Some("bin/idea.svg"));
    assert_eq!(s.fields.wm_class.as_deref(), Some("jetbrains-idea"));
}

#[test]
fn an_app_with_its_own_entry_keeps_it() {
    let app = tmp("entry").join("Discord");
    fake_elf(&app.join("Discord"));
    fake_elf(&app.join("chrome-sandbox"));
    put(
        &app.join("discord.desktop"),
        "[Desktop Entry]\nType=Application\nName=Discord\nExec=/usr/share/discord/Discord\nIcon=discord\nStartupWMClass=discord\n",
    );
    std::fs::write(app.join("discord.png"), PNG).expect("png");
    let s = app_of(shape::recognise(&app, "discord-0.0.80.tar.gz", None).expect("recognised"));
    assert_eq!(s.how, How::Entry);
    assert_eq!(s.name, "Discord");
    assert_eq!(s.version, "0.0.80");
    assert_eq!(s.program, "Discord");
    assert_eq!(s.icon.as_deref(), Some("discord.png"));
    assert!(s.own_entry);
    assert_eq!(s.entry.as_deref(), Some("discord.desktop"));
}

#[test]
fn one_program_named_like_the_archive() {
    let app = tmp("program").join("zed-linux-x86_64");
    fake_elf(&app.join("bin/zed"));
    fake_elf(&app.join("bin/cli"));
    let s = app_of(shape::recognise(&app, "zed-linux-x86_64.tar.gz", None).expect("recognised"));
    assert_eq!(s.how, How::Program);
    assert_eq!(s.name, "Zed");
    assert_eq!(s.program, "bin/zed");
}

#[test]
fn several_programs_ask_which() {
    let app = tmp("choose").join("tools");
    fake_elf(&app.join("alpha"));
    fake_elf(&app.join("beta"));
    match shape::recognise(&app, "tools-1.0.tar.gz", None).expect("recognised") {
        Found::Choose { name, programs } => {
            assert_eq!(name, "Tools");
            assert_eq!(programs, ["alpha", "beta"]);
        }
        Found::App(s) => panic!("picked {:?} by itself", s.program),
    }
    // the person said
    let s = app_of(shape::recognise(&app, "tools-1.0.tar.gz", Some("beta")).expect("chosen"));
    assert_eq!(s.program, "beta");
    // never a path out of the folder
    assert!(shape::recognise(&app, "tools-1.0.tar.gz", Some("../beta")).is_err());
    assert!(shape::recognise(&app, "tools-1.0.tar.gz", Some("/bin/sh")).is_err());
}

#[test]
fn an_installer_or_nothing_is_no_app() {
    let app = tmp("installer").join("thing");
    put(&app.join("install.sh"), "#!/bin/sh\n");
    std::fs::set_permissions(
        app.join("install.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    let e = shape::recognise(&app, "thing.tar.gz", None).expect_err("an installer");
    assert!(format!("{e:#}").contains("installer (install.sh)"), "{e:#}");

    let app = tmp("nothing").join("photos");
    put(&app.join("a.jpg"), "x");
    let e = shape::recognise(&app, "photos.zip", None).expect_err("nothing");
    assert!(
        format!("{e:#}").contains("No app inside photos.zip"),
        "{e:#}"
    );
}

// ── the shape eep gives it ───────────────────────────────────────────────

#[test]
fn the_app_gets_an_apprun_an_entry_and_its_icon() {
    let app = tmp("write").join("My App");
    std::fs::create_dir_all(app.join("bin")).expect("mkdir");
    crate::testing::script(&app.join("bin/my app"), "#!/bin/sh\necho \"started $*\"\n");
    let mut s = Shape {
        how: How::Program,
        program: "bin/my app".into(),
        name: "My App".into(),
        version: "1.0".into(),
        icon_bytes: Some(PNG.to_vec()),
        fields: shape::Fields {
            wm_class: Some("myapp".into()),
            comment: Some("Does\nthings".into()),
            ..shape::Fields::default()
        },
        ..Shape::default()
    };
    shape::write(&app, &mut s, "my-app").expect("written");
    // the AppRun starts the program, from anywhere, with its arguments
    let out = Command::new(app.join("AppRun"))
        .args(["a", "b c"])
        .current_dir("/")
        .output()
        .expect("AppRun runs");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "started a b c\n");
    assert_eq!(s.icon.as_deref(), Some(".eep-icon.png"));
    assert_eq!(std::fs::read(app.join(".eep-icon.png")).expect("icon"), PNG);
    assert_eq!(s.entry.as_deref(), Some("my-app.desktop"));
    let entry = std::fs::read_to_string(app.join("my-app.desktop")).expect("entry");
    assert!(entry.contains("Name=My App\n"), "{entry}");
    assert!(entry.contains("Icon=.eep-icon.png\n"), "{entry}");
    assert!(entry.contains("StartupWMClass=myapp\n"), "{entry}");
    // a field of two lines is left out, never split into two keys
    assert!(!entry.contains("Comment"), "{entry}");
    // what eep's helper reads of it: the same as an unpacked AppImage
    let a = eep_core::appimage::about(&app);
    assert_eq!(a.desktop.as_deref(), Some("my-app.desktop"));
    assert_eq!(a.name.as_deref(), Some("My App"));
    // an app with an AppRun of its own that is no start: refused
    let mut again = s.clone();
    assert!(shape::write(&app, &mut again, "my-app").is_err());
}

// ── libraries ────────────────────────────────────────────────────────────

#[test]
fn libraries_are_read_from_the_file() {
    // this test's own program: an ELF that needs the C library
    let me = std::env::current_exe().expect("exe");
    assert!(elf::is_elf(&me));
    let needed = elf::needed(&me);
    assert!(
        needed.iter().any(|l| l.starts_with("libc.so")),
        "{needed:?}"
    );
    // a script, a fake ELF: none named, nothing refused
    let dir = tmp("needed");
    fake_elf(&dir.join("fake"));
    assert!(elf::needed(&dir.join("fake")).is_empty());
    put(&dir.join("script"), "#!/bin/sh\n");
    assert!(elf::needed(&dir.join("script")).is_empty());
}

#[test]
fn library_names_as_pacman_has_them() {
    assert_eq!(
        elf::provides_name("libgtk-3.so.0").as_deref(),
        Some("libgtk-3.so=0-64")
    );
    assert_eq!(
        elf::provides_name("libicuuc.so.78.1").as_deref(),
        Some("libicuuc.so=78.1-64")
    );
    assert_eq!(elf::provides_name("libnss3.so"), None);
    assert_eq!(
        elf::guesses("libXcomposite.so.1"),
        ["libxcomposite", "xcomposite"]
    );
    assert_eq!(
        elf::guesses("libnspr4.so"),
        ["libnspr4", "nspr4", "nspr", "libnspr"]
    );
    assert!(elf::guesses("ld-linux-x86-64.so.2").is_empty());
    let have = elf::parse_ldconfig(
        "2 libs found in cache `/etc/ld.so.cache'\n\
         \tlibc.so.6 (libc6,x86-64) => /usr/lib/libc.so.6\n\
         \tlibc.so.6 (libc6) => /usr/lib32/libc.so.6\n\
         \tlibz.so.1 (libc6,x86-64) => /usr/lib/libz.so.1\n",
    );
    assert!(have.contains("libc.so.6") && have.contains("libz.so.1"));
    assert_eq!(have.len(), 2);
}

#[test]
fn a_library_inside_the_app_counts() {
    let app = tmp("libs-inside").join("x");
    std::fs::create_dir_all(&app).expect("mkdir");
    // the test binary's own libraries are all on this computer
    let me = std::env::current_exe().expect("exe");
    std::fs::copy(&me, app.join("prog")).expect("copy");
    let s = Shape {
        program: "prog".into(),
        ..Shape::default()
    };
    assert!(shape::missing_libraries(&app, &s).is_empty());
}

// ── unpacking ────────────────────────────────────────────────────────────

fn bsdtar(dir: &Path, args: &[&str]) {
    let ok = Command::new("bsdtar")
        .args(args)
        .current_dir(dir)
        .status()
        .expect("bsdtar")
        .success();
    assert!(ok, "bsdtar {args:?}");
}

#[test]
fn archives_unpack_as_this_user_and_stay_inside() {
    let dir = tmp("unpack");
    std::fs::create_dir_all(dir.join("src/App-1.0")).expect("mkdir");
    crate::testing::script(&dir.join("src/App-1.0/app"), "#!/bin/sh\n");
    put(&dir.join("src/App-1.0/README"), "hi");
    for name in ["App-1.0.tar.gz", "App-1.0.tar.zst", "App-1.0.zip"] {
        bsdtar(
            &dir.join("src"),
            &["-a", "-cf", &format!("../{name}"), "App-1.0"],
        );
        let dest = dir.join(format!("out-{name}"));
        std::fs::create_dir_all(&dest).expect("mkdir");
        let mut seen = 0;
        let got = unpack::unpack(&dir.join(name), &dest, &mut |done, total| {
            assert!(done <= total);
            seen += 1;
            true
        })
        .expect("unpacked");
        assert!(seen > 0, "{name}: progress");
        let app = dest.join("App-1.0/app");
        assert!(
            std::fs::metadata(&app).expect("app").permissions().mode() & 0o111 != 0,
            "{name}: a program stays one"
        );
        assert_eq!(
            got.sha256,
            crate::fetch::hash_file(&dir.join(name))
                .expect("hash")
                .sha256
        );
    }
    // an archive that reaches out of its folder does not
    put(&dir.join("src/escape.txt"), "x");
    bsdtar(
        &dir.join("src"),
        &[
            "-czf",
            "../evil.tar.gz",
            "-s",
            ",^escape.txt$,../escape.txt,",
            "escape.txt",
        ],
    );
    let dest = dir.join("out-evil/inner");
    std::fs::create_dir_all(&dest).expect("mkdir");
    let _ = unpack::unpack(&dir.join("evil.tar.gz"), &dest, &mut |_, _| true);
    assert!(!dir.join("out-evil/escape.txt").exists());
    // a file that is no archive says so
    put(&dir.join("broken.tar.gz"), "not an archive");
    let dest = dir.join("out-broken");
    std::fs::create_dir_all(&dest).expect("mkdir");
    let e =
        unpack::unpack(&dir.join("broken.tar.gz"), &dest, &mut |_, _| true).expect_err("broken");
    assert!(format!("{e:#}").contains("does not unpack"), "{e:#}");
}

// ── real archives (by hand) ──────────────────────────────────────────────

/// `EEP_TEST_ARCHIVE=~/Downloads/Antigravity.tar.gz cargo test -p eep
/// real_archive -- --ignored --nocapture`: unpack and read a real one
/// (nothing is installed, nothing in it is started).
#[test]
#[ignore = "reads EEP_TEST_ARCHIVE"]
fn real_archive() {
    let file = PathBuf::from(std::env::var("EEP_TEST_ARCHIVE").expect("EEP_TEST_ARCHIVE"));
    let dir = tmp("real");
    let x = dir.join("x");
    std::fs::create_dir_all(&x).expect("mkdir");
    let t = std::time::Instant::now();
    let got = unpack::unpack(&file, &x, &mut |_, _| true).expect("unpacked");
    let unpacked = t.elapsed();
    let app = shape::unwrap(&x);
    let name = file
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    let found = shape::recognise(&app, &name, None).expect("recognised");
    let read = t.elapsed() - unpacked;
    match found {
        Found::App(mut s) => {
            let missing = shape::missing_libraries(&app, &s);
            let icon = s.icon_bytes.as_ref().map(Vec::len);
            s.icon_bytes = None;
            println!("{s:#?}\nicon bytes from asar: {icon:?}\nmissing: {missing:?}");
        }
        Found::Choose { name, programs } => println!("{name}: choose {programs:?}"),
    }
    println!(
        "sha256 {} size {} unpacked in {unpacked:?}, read in {read:?}",
        got.sha256, got.size
    );
    let _ = std::fs::remove_dir_all(&dir);
}
