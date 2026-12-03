//! What an unpacked archive is, and the shape eep gives it.
//!
//! An archive says nothing about itself the way an AppImage does (its
//! entry, its icon, its `AppRun`). eep reads what the usual kinds of
//! archive carry, in this order, and stops at the first that answers:
//!
//! | kind | how it is known | what it says |
//! |---|---|---|
//! | an AppDir | an `AppRun` at the top | everything, as an AppImage |
//! | JetBrains Toolbox | `bin/jetbrains-toolbox` | it keeps itself up to date: it stays the user's |
//! | a JetBrains IDE | `product-info.json` | name, version, program, window, icon |
//! | an Electron app | `resources/app.asar` (or `resources/app/`) | `package.json`: name, version, window; its icon |
//! | an app with an entry | a `.desktop` file of its own | name, program, icon |
//! | one program | the only program at the top or in `bin/` | — |
//!
//! Then it gives the folder an AppImage's shape — an `AppRun` that starts
//! the program, a launcher entry at the top, the icon — so everything eep
//! does with an unpacked AppImage (its folder in /Applications, its
//! launcher entry, `eep run`, `eep remove`) works on it unchanged. All of
//! it is read as data: nothing in the archive is started.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eep_core::appimage::{about, icon_type, icon_type_of, inside_file};
use eep_core::desktop;
use serde_json::Value;

use super::asar::Asar;
use super::elf;

/// What starts every app made from an archive (as an AppImage's does).
pub const APPRUN: &str = "AppRun";
/// An icon eep took out of the app's own archive (Electron's `app.asar`).
pub const ICON_FILE: &str = ".eep-icon";
/// Files looked at, at most, when the tree is searched (an IDE has ~10 000).
const MAX_WALK: usize = 60_000;
/// The largest JSON file read (`package.json`, `product-info.json`, …).
const MAX_JSON: u64 = 1024 * 1024;

/// How eep knew what the archive holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum How {
    #[default]
    Program,
    AppDir,
    Toolbox,
    JetBrains,
    Electron,
    Entry,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            How::Program => "program",
            How::AppDir => "appdir",
            How::Toolbox => "toolbox",
            How::JetBrains => "jetbrains",
            How::Electron => "electron",
            How::Entry => "entry",
        }
    }
}

/// Fields of the launcher entry eep writes (each one line of plain text).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fields {
    pub comment: Option<String>,
    pub categories: Option<String>,
    pub mime: Option<String>,
    pub wm_class: Option<String>,
    pub keywords: Option<String>,
}

/// An app found in an archive.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Shape {
    pub how: How,
    /// What starts it, relative to its folder (`AppRun` for an AppDir).
    pub program: String,
    pub name: String,
    pub version: String,
    /// Its icon, relative to its folder.
    pub icon: Option<String>,
    /// Its launcher entry's file name: the app's own at the top of its
    /// folder (`own_entry`), else one eep writes (`<id>.desktop` when this
    /// says none).
    pub entry: Option<String>,
    pub own_entry: bool,
    pub fields: Fields,
    /// An icon taken out of the app's own archive, written as [`ICON_FILE`].
    pub icon_bytes: Option<Vec<u8>>,
    /// The app updates itself where it is (JetBrains Toolbox): it stays
    /// this user's, in a folder it can write.
    pub keeps_itself: bool,
}

/// What [`recognise`] makes of an archive.
#[derive(Debug)]
pub enum Found {
    App(Box<Shape>),
    /// Several programs, none clearly the app: the person says which.
    Choose {
        name: String,
        programs: Vec<String>,
    },
}

/// The app's folder in what was unpacked into `root`: the one folder at
/// its top (`Antigravity-x64/`), else `root` itself.
pub fn unwrap(root: &Path) -> PathBuf {
    let Ok(rd) = std::fs::read_dir(root) else {
        return root.to_path_buf();
    };
    let top: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        // what macOS's zip leaves behind is not part of the app
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n != "__MACOSX" && !n.to_string_lossy().starts_with("._"))
        })
        .collect();
    match top.as_slice() {
        [only] if only.symlink_metadata().is_ok_and(|m| m.is_dir()) => only.clone(),
        _ => root.to_path_buf(),
    }
}

/// Read what the archive `file_name`, unpacked into `app`, holds. `chosen`
/// is the program the person picked (a path inside `app`).
pub fn recognise(app: &Path, file_name: &str, chosen: Option<&str>) -> Result<Found> {
    let stem = super::unpack::stem(file_name);
    let (guess_name, guess_version) = crate::appimage::name_and_version(&format!("{stem}.x"));
    let folder = app
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (_, folder_version) = crate::appimage::name_and_version(&format!("{folder}.x"));

    let mut s = if is_exec(app, APPRUN) {
        appdir(app)
    } else if is_exec(app, "bin/jetbrains-toolbox") {
        toolbox(app)
    } else if let Some(s) = jetbrains(app) {
        s
    } else if let Some(s) = electron(app) {
        s
    } else {
        with_entry(app).unwrap_or_default()
    };
    // an entry of its own at the top of its folder: the launcher keeps it
    // (an Electron app may ship one: Discord)
    if s.how != How::AppDir
        && !s.own_entry
        && let Some((name, text)) = top_entry(app)
    {
        let get = |k: &str| desktop::get(&text, "Desktop Entry", k).filter(|v| plain(v));
        if s.name.is_empty() {
            s.name = get("Name").unwrap_or_default();
        }
        if s.icon.is_none() && s.icon_bytes.is_none() {
            s.icon = get("Icon").and_then(|i| find_icon(app, &i));
        }
        s.entry = Some(name);
        s.own_entry = true;
    }
    if s.name.is_empty() {
        s.name = nice(&guess_name);
    }
    if s.version.is_empty() {
        s.version = if guess_version.is_empty() {
            folder_version
        } else {
            guess_version
        };
    }
    if let Some(c) = chosen {
        if !safe_rel(c) || !is_exec(app, c) {
            bail!("{c} is not a program in {file_name}");
        }
        s.program = c.to_owned();
    }
    if s.program.is_empty() {
        let cands = candidates(app);
        match pick(&cands, &[&s.name, &guess_name, &folder], app) {
            Pick::One(p) => s.program = p,
            Pick::Several(programs) => {
                return Ok(Found::Choose {
                    name: s.name,
                    programs,
                });
            }
            Pick::None => {
                if let Some(i) = installer(app) {
                    bail!(
                        "{file_name} holds an installer ({i}), not an app: eep can't make an app of it"
                    );
                }
                bail!("No app inside {file_name}: nothing in it can be started");
            }
        }
    }
    if s.icon.is_none() && s.icon_bytes.is_none() {
        s.icon = any_icon(app, &s);
    }
    Ok(Found::App(Box::new(s)))
}

/// Give the app in `app` the shape eep runs: its `AppRun`, its icon, its
/// launcher entry at the top (named `<id>.desktop` unless it has one).
pub fn write(app: &Path, s: &mut Shape, id: &str) -> Result<()> {
    if s.how != How::AppDir {
        let run = app.join(APPRUN);
        if run.symlink_metadata().is_ok() {
            bail!(
                "the app has a file called {APPRUN} that is not its start: eep can't make an app of it"
            );
        }
        let text = format!(
            "#!/bin/sh\n# eep: this app was made from an archive; this starts it.\nexec \"${{0%/*}}\"/{} \"$@\"\n",
            sh_quote(&s.program)
        );
        std::fs::write(&run, text).with_context(|| format!("writing {}", run.display()))?;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Some(bytes) = s.icon_bytes.take()
        && let Some(ext) = icon_type_of(&bytes)
    {
        let rel = format!("{ICON_FILE}.{ext}");
        std::fs::write(app.join(&rel), bytes).context("writing the app's icon")?;
        s.icon = Some(rel);
    }
    if s.own_entry {
        return Ok(());
    }
    let entry = s
        .entry
        .clone()
        .filter(|e| plain_entry(e))
        .unwrap_or_else(|| format!("{id}.desktop"));
    let mut text = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={APPRUN} %U\nTerminal=false\n",
        s.name.replace(['\n', '\r'], " ")
    );
    if let Some(icon) = &s.icon {
        text.push_str(&format!("Icon={icon}\n"));
    }
    let f = &s.fields;
    for (key, value) in [
        ("Comment", &f.comment),
        ("Categories", &f.categories),
        ("MimeType", &f.mime),
        ("StartupWMClass", &f.wm_class),
        ("Keywords", &f.keywords),
    ] {
        if let Some(v) = value.as_deref().filter(|v| plain(v)) {
            text.push_str(&format!("{key}={v}\n"));
        }
    }
    std::fs::write(app.join(&entry), text).context("writing the app's launcher entry")?;
    s.entry = Some(entry);
    Ok(())
}

/// The libraries the app's program needs that neither its folder nor the
/// computer has. Empty when that can't be told (a script, no `ldconfig`).
pub fn missing_libraries(app: &Path, s: &Shape) -> Vec<String> {
    if s.how == How::AppDir {
        return Vec::new();
    }
    let program = app.join(&s.program);
    if !elf::is_elf(&program) {
        return Vec::new();
    }
    let needed = elf::needed(&program);
    if needed.is_empty() {
        return Vec::new();
    }
    let Some(system) = elf::system_libraries() else {
        return Vec::new();
    };
    let inside: std::collections::BTreeSet<String> = walk(app)
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    needed
        .into_iter()
        .filter(|l| !inside.contains(l) && !system.contains(l))
        .collect()
}

// ── the kinds ────────────────────────────────────────────────────────────

fn appdir(app: &Path) -> Shape {
    let a = about(app);
    Shape {
        how: How::AppDir,
        program: APPRUN.into(),
        name: a.name.unwrap_or_default(),
        version: a.version.unwrap_or_default(),
        icon: a.icon,
        own_entry: a.desktop.is_some(),
        entry: a.desktop,
        ..Shape::default()
    }
}

/// JetBrains Toolbox: it installs the IDEs and updates itself in its own
/// folder. Made root's, it could not; so it stays the user's.
fn toolbox(app: &Path) -> Shape {
    let own = read_small(app, "bin/jetbrains-toolbox.desktop");
    let get = |k: &str| {
        own.as_deref()
            .and_then(|t| desktop::get(t, "Desktop Entry", k))
            .filter(|v| plain(v))
    };
    Shape {
        how: How::Toolbox,
        program: "bin/jetbrains-toolbox".into(),
        name: get("Name").unwrap_or_else(|| "JetBrains Toolbox".into()),
        version: read_small(app, "bin/build.txt")
            .and_then(|t| t.lines().next().map(|l| l.trim().to_owned()))
            .filter(|v| v.len() <= 64 && plain(v))
            .unwrap_or_default(),
        icon: ["bin/toolbox.svg", "bin/toolbox-tray-color.png"]
            .into_iter()
            .find(|i| is_icon(app, i))
            .map(str::to_owned),
        // the name Toolbox gives its own entry: the one it writes on its
        // first start takes the place of eep's, not a second icon
        entry: Some("jetbrains-toolbox.desktop".into()),
        fields: Fields {
            comment: get("Comment"),
            categories: get("Categories").or_else(|| Some("Development;".into())),
            wm_class: Some("jetbrains-toolbox".into()),
            ..Fields::default()
        },
        keeps_itself: true,
        ..Shape::default()
    }
}

/// A JetBrains IDE (`ideaIU-2026.2.tar.gz`): `product-info.json` says it all.
fn jetbrains(app: &Path) -> Option<Shape> {
    let info = read_json(app, "product-info.json")?;
    let text = |v: &Value, k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| plain(s))
    };
    let launches: Vec<&Value> = info
        .get("launch")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let arch = std::env::consts::ARCH;
    let linux = |l: &&Value| {
        l.get("os")
            .and_then(Value::as_str)
            .is_none_or(|o| o.eq_ignore_ascii_case("linux"))
    };
    let mine = |l: &&Value| {
        l.get("arch").and_then(Value::as_str).is_none_or(|a| {
            let a = a.to_ascii_lowercase();
            a == arch || (arch == "x86_64" && (a == "amd64" || a == "x64"))
        })
    };
    let launch = launches
        .iter()
        .find(|l| linux(l) && mine(l))
        .or_else(|| launches.iter().find(|l| linux(l)))?;
    let program = text(launch, "launcherPath")
        .filter(|p| safe_rel(p) && is_exec(app, p))
        .or_else(|| {
            text(launch, "launcherPath")
                .map(|p| format!("{p}.sh"))
                .filter(|p| safe_rel(p) && is_exec(app, p))
        })?;
    let icon = text(&info, "svgIconPath")
        .filter(|i| safe_rel(i) && is_icon(app, i))
        .or_else(|| {
            let stem = Path::new(&program)
                .file_stem()?
                .to_string_lossy()
                .into_owned();
            [format!("bin/{stem}.svg"), format!("bin/{stem}.png")]
                .into_iter()
                .find(|i| is_icon(app, i))
        });
    Some(Shape {
        how: How::JetBrains,
        program,
        name: text(&info, "name").unwrap_or_default(),
        version: text(&info, "version").unwrap_or_default(),
        icon,
        fields: Fields {
            wm_class: text(launch, "startupWmClass"),
            categories: Some("Development;IDE;".into()),
            ..Fields::default()
        },
        ..Shape::default()
    })
}

/// An Electron app: its `package.json` is in `resources/app.asar` (or
/// `resources/app/`); a VS Code-like app adds a `product.json`.
fn electron(app: &Path) -> Option<Shape> {
    let mut asar = Asar::open(&app.join("resources/app.asar"));
    let pkg: Value = asar
        .as_mut()
        .and_then(|a| a.read("package.json"))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .or_else(|| read_json(app, "resources/app/package.json"))?;
    let product = read_json(app, "resources/app/product.json");
    let text = |v: Option<&Value>, k: &str| {
        v.and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| plain(s))
    };
    let name = text(product.as_ref(), "nameLong")
        .or_else(|| text(Some(&pkg), "productName"))
        .or_else(|| text(Some(&pkg), "name"))
        .unwrap_or_default();
    // the program: the one its makers named, else the only one at the top
    let tops: Vec<String> = candidates(app)
        .into_iter()
        .filter(|c| !c.contains('/') && elf::is_elf(&app.join(c)))
        .collect();
    let wanted: Vec<String> = [
        text(product.as_ref(), "applicationName"),
        text(Some(&pkg), "name"),
        Some(name.clone()),
        Some(name.replace(' ', "")),
    ]
    .into_iter()
    .flatten()
    .map(|n| norm(&n))
    .filter(|n| !n.is_empty())
    .collect();
    let program = tops
        .iter()
        .find(|t| wanted.contains(&norm(t)))
        .cloned()
        .or_else(|| (tops.len() == 1).then(|| tops[0].clone()))
        .unwrap_or_default();
    // its window: the entry name it gives itself, else its package's name
    let wm_class = text(Some(&pkg), "desktopName")
        .map(|d| d.trim_end_matches(".desktop").to_owned())
        .or_else(|| text(Some(&pkg), "name"));
    let icon_bytes = asar.as_mut().and_then(|a| {
        [
            "icon.png",
            "build/icon.png",
            "resources/icon.png",
            "assets/icon.png",
            "assets/icons/icon.png",
            "images/icon.png",
            "static/icon.png",
            "icons/icon.png",
        ]
        .into_iter()
        .find_map(|p| a.read(p).filter(|b| icon_type_of(b).is_some()))
    });
    let icon = if icon_bytes.is_some() {
        None
    } else {
        let linux = text(product.as_ref(), "linuxIconName")
            .map(|n| format!("resources/app/resources/linux/{n}.png"));
        linux
            .into_iter()
            .chain([
                "resources/app/resources/linux/code.png".to_owned(),
                "resources/app/icon.png".to_owned(),
                "resources/icon.png".to_owned(),
            ])
            .find(|i| is_icon(app, i))
    };
    Some(Shape {
        how: How::Electron,
        program,
        name,
        version: text(Some(&pkg), "version").unwrap_or_default(),
        icon,
        icon_bytes,
        fields: Fields {
            comment: text(Some(&pkg), "description"),
            wm_class,
            ..Fields::default()
        },
        ..Shape::default()
    })
}

/// An app that ships a launcher entry (at the top, in `bin/`, or in
/// `share/applications/`): its `Exec` names the program.
fn with_entry(app: &Path) -> Option<Shape> {
    let mut places: Vec<String> = Vec::new();
    for dir in ["", "bin", "share/applications", "usr/share/applications"] {
        let Ok(rd) = std::fs::read_dir(app.join(dir)) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".desktop") && !n.starts_with('.'))
            .map(|n| {
                if dir.is_empty() {
                    n
                } else {
                    format!("{dir}/{n}")
                }
            })
            .collect();
        names.sort();
        places.extend(names);
    }
    places.into_iter().find_map(|rel| {
        let text = read_small(app, &rel)?;
        let get = |k: &str| desktop::get(&text, "Desktop Entry", k).filter(|v| plain(v));
        if get("Type").as_deref() != Some("Application") {
            return None;
        }
        let exec = desktop::split_exec(&get("Exec")?)?;
        let base = Path::new(&exec.program)
            .file_name()?
            .to_string_lossy()
            .into_owned();
        let program = candidates(app)
            .into_iter()
            .find(|c| {
                Path::new(c)
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == base)
            })
            .or_else(|| {
                // a path relative to the app's folder (`bin/app`)
                (safe_rel(&exec.program) && is_exec(app, &exec.program))
                    .then(|| exec.program.clone())
            })?;
        let top = !rel.contains('/');
        Some(Shape {
            how: How::Entry,
            program,
            name: get("Name").unwrap_or_default(),
            icon: get("Icon").and_then(|i| find_icon(app, &i)),
            entry: Some(Path::new(&rel).file_name()?.to_string_lossy().into_owned()),
            own_entry: top,
            fields: Fields {
                comment: get("Comment"),
                categories: get("Categories"),
                mime: get("MimeType"),
                wm_class: get("StartupWMClass"),
                keywords: get("Keywords"),
            },
            ..Shape::default()
        })
    })
}

// ── programs ─────────────────────────────────────────────────────────────

/// Programs at the top of the app's folder, in `bin/` and `usr/bin/` —
/// files that can run (an ELF, or a script), not the helpers next to them.
pub fn candidates(app: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for dir in ["", "bin", "usr/bin"] {
        let Ok(rd) = std::fs::read_dir(app.join(dir)) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.') && n != APPRUN && !helper(n))
            .map(|n| {
                if dir.is_empty() {
                    n
                } else {
                    format!("{dir}/{n}")
                }
            })
            .filter(|rel| is_exec(app, rel) && runs(&app.join(rel)))
            .collect();
        names.sort();
        out.extend(names);
    }
    out
}

/// What can't be the app: Chromium's and Java's helpers, libraries,
/// updaters, uninstallers, installers, notes.
fn helper(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const EXACT: [&str; 16] = [
        "chrome-sandbox",
        "chrome_crashpad_handler",
        "crashpad_handler",
        "chrome-management-service",
        "xdg-open",
        "askpass",
        "fsnotifier",
        "restarter",
        "repair",
        "jspawnhelper",
        "java",
        "javaw",
        "keytool",
        "jcef_helper",
        "update",
        "updater",
    ];
    const PARTS: [&str; 7] = [
        "sandbox",
        "helper",
        "uninstall",
        "updater",
        "crashpad",
        "install",
        "setup",
    ];
    const ENDS: [&str; 8] = [
        ".so", ".txt", ".json", ".md", ".desktop", ".png", ".svg", ".xml",
    ];
    EXACT.contains(&n.as_str())
        || PARTS.iter().any(|p| n.contains(p))
        || ENDS.iter().any(|e| n.ends_with(e))
        || n.contains(".so.")
        || n.starts_with("xdg-")
        || n.starts_with("remote-dev-server")
}

enum Pick {
    One(String),
    Several(Vec<String>),
    None,
}

/// The program that starts the app: the only one; else the one whose
/// name is the app's (an ELF before a script of the same name); else the
/// person says.
fn pick(cands: &[String], names: &[&str], app: &Path) -> Pick {
    match cands {
        [] => return Pick::None,
        [only] => return Pick::One(only.clone()),
        _ => {}
    }
    let targets: Vec<String> = names
        .iter()
        .map(|n| norm(strip_arch(n)))
        .filter(|n| n.len() >= 2)
        .collect();
    let score = |c: &String| {
        let base = Path::new(c)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let b = norm(base.trim_end_matches(".sh"));
        let named = if targets.contains(&b) {
            3
        } else if targets
            .iter()
            .any(|t| (b.len() >= 3 && t.contains(&b)) || (t.len() >= 3 && b.contains(t.as_str())))
        {
            2
        } else {
            0
        };
        named * 2 + u32::from(elf::is_elf(&app.join(c)))
    };
    let scored: Vec<(u32, &String)> = cands.iter().map(|c| (score(c), c)).collect();
    let best = scored.iter().map(|(s, _)| *s).max().unwrap_or(0);
    let top: Vec<&String> = scored
        .iter()
        .filter(|(s, _)| *s == best)
        .map(|(_, c)| *c)
        .collect();
    if best >= 4 && top.len() == 1 {
        Pick::One(top[0].clone())
    } else {
        Pick::Several(cands.to_vec())
    }
}

/// An installer at the top of the folder (`install.sh`, `setup`, a
/// `.run`): such an archive is not an app.
fn installer(app: &Path) -> Option<String> {
    let rd = std::fs::read_dir(app).ok()?;
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l.starts_with("install") || l.starts_with("setup") || l.ends_with(".run")
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

/// `Antigravity-x64` → `Antigravity`.
fn strip_arch(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for tail in [
        "-linux-x86_64",
        "-linux-x64",
        "-linux-amd64",
        "-x86_64",
        "-x64",
        "-amd64",
        "-linux",
        "_x86_64",
        "_x64",
        "_amd64",
    ] {
        if lower.ends_with(tail) {
            return &name[..name.len() - tail.len()];
        }
    }
    name
}

// ── icons ────────────────────────────────────────────────────────────────

/// The icon an entry's `Icon=` names, in the tree: a path (its file name
/// is looked for), or a theme name — scalable first, then the largest.
fn find_icon(app: &Path, icon: &str) -> Option<String> {
    let stem = Path::new(icon).file_stem()?.to_string_lossy().into_owned();
    let mut found: Vec<(u64, String)> = walk(app)
        .into_iter()
        .filter_map(|p| {
            let n = p.file_name()?.to_string_lossy().into_owned();
            let rel = p.strip_prefix(app).ok()?.to_string_lossy().into_owned();
            let svg = n == format!("{stem}.svg");
            let png = n == format!("{stem}.png");
            if !(svg || png) || !is_icon(app, &rel) {
                return None;
            }
            let size = if svg {
                u64::MAX
            } else {
                std::fs::metadata(&p).map_or(0, |m| m.len())
            };
            Some((size, rel))
        })
        .collect();
    found.sort();
    found.pop().map(|(_, rel)| rel)
}

/// Any picture at the top of the folder (or in `resources/`, `bin/`)
/// named like the app, else the only one at the top.
fn any_icon(app: &Path, s: &Shape) -> Option<String> {
    let program = Path::new(&s.program)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let want: Vec<String> = [norm(&s.name), norm(&program)]
        .into_iter()
        .filter(|w| w.len() >= 2)
        .collect();
    for dir in ["", "resources", "bin"] {
        let Ok(rd) = std::fs::read_dir(app.join(dir)) else {
            continue;
        };
        let mut pics: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| {
                let l = n.to_ascii_lowercase();
                (l.ends_with(".png") || l.ends_with(".svg")) && !l.starts_with('.')
            })
            .map(|n| {
                if dir.is_empty() {
                    n
                } else {
                    format!("{dir}/{n}")
                }
            })
            .filter(|rel| is_icon(app, rel))
            .collect();
        pics.sort();
        let named = pics.iter().find(|p| {
            let stem = Path::new(p)
                .file_stem()
                .map(|s| norm(&s.to_string_lossy()))
                .unwrap_or_default();
            stem.len() >= 2
                && want
                    .iter()
                    .any(|w| w.contains(&stem) || stem.contains(w.as_str()))
        });
        if let Some(n) = named {
            return Some(n.clone());
        }
        if dir.is_empty() && pics.len() == 1 {
            return pics.pop();
        }
    }
    None
}

// ── small things ─────────────────────────────────────────────────────────

/// `rel` is a regular file inside the tree (links followed only while they
/// stay inside) that can run.
fn is_exec(app: &Path, rel: &str) -> bool {
    inside_file(app, Path::new(rel)).is_some_and(|inner| {
        std::fs::metadata(app.join(inner))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// An ELF, or a script (`#!`).
fn runs(file: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    std::fs::File::open(file)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && (head == *b"\x7fELF" || head.starts_with(b"#!"))
}

fn is_icon(app: &Path, rel: &str) -> bool {
    inside_file(app, Path::new(rel)).is_some_and(|inner| icon_type(&app.join(inner)).is_some())
}

/// A path that stays inside the folder: relative, no `..`.
fn safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn read_small(app: &Path, rel: &str) -> Option<String> {
    let inner = inside_file(app, Path::new(rel))?;
    let file = app.join(inner);
    (std::fs::metadata(&file).ok()?.len() <= MAX_JSON)
        .then(|| std::fs::read_to_string(file).ok())
        .flatten()
}

fn read_json(app: &Path, rel: &str) -> Option<Value> {
    serde_json::from_str(&read_small(app, rel)?).ok()
}

/// The first launcher entry at the top of the folder → its file name and text.
fn top_entry(app: &Path) -> Option<(String, String)> {
    let rd = std::fs::read_dir(app).ok()?;
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && plain_entry(n))
        .collect();
    names.sort();
    names.into_iter().find_map(|n| {
        let text = read_small(app, &n)?;
        (desktop::get(&text, "Desktop Entry", "Type").as_deref() == Some("Application"))
            .then_some((n, text))
    })
}

/// Every regular file and link in the tree (links not followed), at most
/// [`MAX_WALK`] of them.
fn walk(app: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![app.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            if out.len() >= MAX_WALK {
                return out;
            }
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                todo.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

/// One line of plain text.
fn plain(v: &str) -> bool {
    !v.trim().is_empty() && v.len() <= 1024 && !v.chars().any(char::is_control)
}

/// A desktop file id the launcher takes: `A-Z a-z 0-9 . _ -`.
fn plain_entry(name: &str) -> bool {
    name.strip_suffix(".desktop").is_some_and(|stem| {
        !stem.is_empty()
            && stem.len() <= 200
            && !stem.starts_with(['.', '-'])
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

/// Letters and digits only, lower case: `Antigravity-x64` → `antigravityx64`.
fn norm(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A name from a file name, as a person writes it: `zed` → `Zed`.
pub fn nice(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_uppercase()) {
        return name.to_owned();
    }
    name.split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `bin/my app` → `'bin/my app'` (for `sh`).
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
