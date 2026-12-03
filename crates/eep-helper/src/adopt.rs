//! AppImages, as bundles. The user unpacks the AppImage — as the user: an
//! AppImage is a program, and none is ever started as root — and the
//! helper copies the tree into `/Applications/<Name>.eep/app` as root's
//! (`tree.rs`), writes the app's launcher entry itself and links that one
//! entry into /usr with the twin.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use toml::Table;

use crate::bundle;
use crate::pacman::{self, Twin};
use crate::twin::{self, Links};
use crate::{EEP, Opts, Sys, Undo, folder_name, lock, make_dir, tree, twin_name, write_new};

/// What a card from the client adds to an AppImage bundle's card: how the
/// app looks, which version it is, where its updates come from, the
/// archive it was made from. (`icon` and `desktop` are paths in `app/`.)
const KEEPS: [&str; 11] = [
    "kind",
    "version",
    "url",
    "sha256",
    "size",
    "repo",
    "icon",
    "desktop",
    "icon_type",
    "icon_data",
    "archive",
];
/// Fields of the app's own launcher entry that the one written for it
/// takes over, each when it is one line of plain text. Never `Exec`,
/// `TryExec` or anything else that names a program.
const COPIED: [&str; 6] = [
    "Comment",
    "Categories",
    "MimeType",
    "StartupWMClass",
    "Keywords",
    "GenericName",
];
/// The largest launcher entry read.
const MAX_ENTRY: u64 = 64 * 1024;
/// Links followed to find a file inside the tree.
const MAX_LINKS: usize = 16;

pub(crate) fn adopt(sys: &Sys, caller: u32, args: &[String]) -> Result<Value> {
    let o = Opts::parse(args, &["--id", "--name", "--tree", "--card", "--replace"])?;
    if o.names.is_some() {
        bail!("adopt takes no names after --");
    }
    let id = o.id()?;
    let name = o.name(&id)?;
    let tree = o.path("--tree")?.context("--tree DIR is missing")?;
    let given = match o.path("--card")? {
        Some(f) => bundle::users_card(&f, caller)?,
        None => Table::new(),
    };
    let _lock = lock(sys)?;

    let apps = bundle::apps_dir(sys)?;
    let old = bundle::bundles(sys).into_iter().find(|b| b.id == id);
    let twin = pacman::twin(sys, &id)?;
    if twin == Twin::Other {
        bail!(
            "{} is a package that is not eep's: no app can be installed as {id}",
            twin_name(&id)
        );
    }
    let dest = match &old {
        // an app of the repositories moves on with the system, never by this
        Some(b) if b.field("source") != Some("appimage") => bail!(
            "{id} is in {} already, and it is no AppImage",
            b.path.display()
        ),
        Some(b) if o.replace => b.path.clone(),
        Some(b) => bail!("{id} is in {} already", b.path.display()),
        None if twin == Twin::Ours && !o.replace => {
            bail!("{id} is installed already ({})", twin_name(&id))
        }
        None => {
            let dest = apps.join(folder_name(&name, &id));
            bundle::free(&dest, caller)?;
            dest
        }
    };
    let version = given
        .get("version")
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let mut undo = Undo::default();
    let done = (|| -> Result<String> {
        let tmp = bundle::new_folder(apps)?;
        undo.tmp = Some(tmp.clone());
        let app = tmp.join("app");
        tree::copy(&tree, &app, caller)?;
        let icon = given.get("icon").and_then(toml::Value::as_str);
        let (entry, text) = launcher(&app, &dest.join("app"), &id, &name, icon);
        let entries = tmp.join("share/applications");
        make_dir(&tmp.join("share"), 0o755)?;
        make_dir(&entries, 0o755)?;
        write_new(&entries.join(&entry), text.as_bytes(), 0o644)?;
        let card = bundle::card(&given, &KEEPS, &id, &name, &[("source", "appimage")])?;
        bundle::write_card(&tmp, &card)?;
        bundle::seal(&tmp)?;
        match &old {
            Some(b) => {
                let kept = bundle::swap(apps, &tmp, &b.path)?;
                undo.swapped = Some((b.path.clone(), kept));
            }
            None => {
                let card = bundle::place(apps, &tmp, &dest, caller)?;
                undo.placed = Some((dest.clone(), card));
            }
        }
        undo.tmp = None;
        if twin == Twin::No {
            undo.twin = Some(id.clone());
        }
        twin::install(
            sys,
            &twin::Twin {
                id: &id,
                name: &name,
                version: &version,
                bundle: &dest,
                depends: &[],
                links: Links::Entry(&entry),
            },
        )?;
        Ok(entry)
    })();
    match done {
        Ok(entry) => {
            undo.done();
            Ok(json!({
                "ok": true, "id": id, "bundle": dest, "entry": entry,
                "version": version, "replaced": old.is_some(),
            }))
        }
        Err(e) => {
            undo.run(sys);
            Err(e)
        }
    }
}

/// The launcher entry of the app in `app` (the bundle's copy, root's; its
/// files are read as data, nothing more) → its file name and its text.
/// `at` is where `app` will be. The app's own top-level entry gives its
/// name and a few plain fields; what starts it is always `eep run <id>`.
fn launcher(app: &Path, at: &Path, id: &str, name: &str, icon: Option<&str>) -> (String, String) {
    let own = top_entry(app);
    let fields = own.as_ref().map(|(_, f)| f);
    let field = |key: &str| {
        fields
            .and_then(|f| f.get(key))
            .map(String::as_str)
            .filter(|v| one_line(v))
    };
    // its own name, when it is a plain desktop file id (it becomes a file
    // of /usr/share/applications)
    let file = own
        .as_ref()
        .map(|(file, _)| file.clone())
        .filter(|f| plain_entry(f))
        .unwrap_or_else(|| format!("{id}.desktop"));
    // the icon the card names, where it is in the bundle; else a theme
    // icon's name, as the entry has it
    let icon = icon
        .and_then(|rel| file_in_tree(app, rel))
        .and_then(|p| Some(at.join(p.strip_prefix(app).ok()?)))
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| one_line(p))
        .or_else(|| {
            field("Icon")
                .filter(|i| !i.contains('/'))
                .map(str::to_owned)
        });
    let mut text = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={EEP} run {id} %U\n",
        field("Name").unwrap_or(name)
    );
    if let Some(icon) = icon {
        let _ = writeln!(text, "Icon={icon}");
    }
    let _ = write!(text, "Terminal=false\nX-Eep-Id={id}\n");
    for key in COPIED {
        if let Some(v) = field(key) {
            let _ = writeln!(text, "{key}={v}");
        }
    }
    (file, text)
}

/// A desktop file id as the specification has them: `A-Z a-z 0-9 . _ -`,
/// no hidden file, no option.
pub(crate) fn plain_entry(name: &str) -> bool {
    name.strip_suffix(".desktop").is_some_and(|stem| {
        !stem.is_empty()
            && stem.len() <= 200
            && !stem.starts_with(['.', '-'])
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

/// One line of plain text: what a field may carry over.
fn one_line(v: &str) -> bool {
    !v.is_empty() && v.len() <= 1024 && !v.chars().any(char::is_control)
}

/// The app's own launcher entry: the first `*.desktop` at the top of its
/// tree, by name → its file name and its `[Desktop Entry]` fields.
fn top_entry(app: &Path) -> Option<(String, BTreeMap<String, String>)> {
    let mut names: Vec<String> = std::fs::read_dir(app)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            n.len() > ".desktop".len()
                && n.len() <= 255
                && n.ends_with(".desktop")
                && !n.starts_with('.')
                && !n.chars().any(char::is_control)
        })
        .collect();
    names.sort();
    names.into_iter().find_map(|name| {
        let file = file_in_tree(app, &name)?;
        if file.metadata().ok()?.len() > MAX_ENTRY {
            return None;
        }
        let text = String::from_utf8_lossy(&std::fs::read(&file).ok()?).into_owned();
        Some((name, entry_fields(&text)))
    })
}

/// The `[Desktop Entry]` group's fields (the first of each).
fn entry_fields(text: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
        } else if inside
            && !line.starts_with('#')
            && let Some((k, v)) = line.split_once('=')
        {
            fields
                .entry(k.trim().to_owned())
                .or_insert_with(|| v.trim().to_owned());
        }
    }
    fields
}

/// The regular file `rel` names inside the tree `root`, following its links
/// only while they stay inside (a link is resolved here, by hand: the
/// kernel would follow it anywhere, and this runs as root).
pub(crate) fn file_in_tree(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut at: Vec<std::ffi::OsString> = Vec::new();
    let mut todo: Vec<std::ffi::OsString> = Vec::new();
    // what is still to walk, first part last
    let push = |todo: &mut Vec<std::ffi::OsString>, path: &Path| -> Option<()> {
        let mut parts = Vec::new();
        for c in path.components() {
            match c {
                Component::Normal(n) => parts.push(n.to_owned()),
                Component::ParentDir => parts.push("..".into()),
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        todo.extend(parts.into_iter().rev());
        Some(())
    };
    push(&mut todo, Path::new(rel))?;
    let mut links = 0;
    while let Some(part) = todo.pop() {
        if part == ".." {
            at.pop()?;
            continue;
        }
        let path: PathBuf = std::iter::once(root.as_os_str())
            .chain(at.iter().map(|p| p.as_os_str()))
            .chain(std::iter::once(part.as_os_str()))
            .collect();
        let meta = path.symlink_metadata().ok()?;
        if meta.file_type().is_symlink() {
            links += 1;
            if links > MAX_LINKS {
                return None;
            }
            push(&mut todo, &std::fs::read_link(&path).ok()?)?;
        } else if meta.is_dir() {
            at.push(part);
        } else if meta.is_file() && todo.is_empty() {
            return Some(path);
        } else {
            return None;
        }
    }
    None
}
