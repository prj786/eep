//! AppImage apps (`source = "appimage"`), for the index: the file in the
//! newest release of each one's GitHub repository, its hash and size — so
//! no client ever asks GitHub about an app eep lists — and, read out of the
//! file itself, its icon and what its launcher entry says about it.
//!
//! The file is downloaded once per release (checked against GitHub's
//! digest), unpacked in a sandbox when bubblewrap is there, and what was
//! found is kept in the builder's cache.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eep_core::appimage::{self as image, Release, Want};
use eep_core::catalog::{self, Kind, Source};
use eep_core::http::Http;
use eep_core::index::App;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::index::{log, shrink_png};
use crate::util::{sha256_hex, write_atomic};

/// The computers eep's index is built for.
const ARCH: &str = "x86_64";
/// The largest file read (the biggest known AppImages are ~1.5 GB).
const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// How long one AppImage may take to unpack itself.
const UNPACK: Duration = Duration::from_secs(600);

/// What an AppImage says about its app: kept per file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Inside {
    /// `Comment=` of its launcher entry.
    comment: Option<String>,
    /// `png` or `svg`; the bytes are in the cache file next to this one.
    icon: Option<String>,
}

/// The index's record of the catalog's AppImage app `id`. `token` lifts
/// GitHub's hourly limit; `files`: download the file to read its icon.
pub fn build_app(
    http: &Http,
    cache: &Path,
    id: &str,
    e: &catalog::Entry,
    icons_dir: &Path,
    token: Option<&str>,
    files: bool,
) -> Result<App> {
    let repo = e.repo.clone().unwrap_or_default();
    let mut app = App {
        name: e.name.clone(),
        kind: Kind::Gui,
        source: Source::Appimage,
        repo: Some(repo.clone()),
        homepage: format!("https://github.com/{repo}"),
        ..App::default()
    };
    let want = Want {
        arch: ARCH,
        have: None,
        asset: e.asset.as_deref(),
    };
    let Some(release) =
        image::latest(http, &repo, &want, token).with_context(|| format!("{id}: asking GitHub"))?
    else {
        app.unavailable = Some(format!(
            "no AppImage for {ARCH} in the newest release of {repo}"
        ));
        return Ok(app);
    };
    app.version.clone_from(&release.version);
    app.url = Some(release.url.clone());
    app.sha256.clone_from(&release.sha256);
    app.download = release.size;

    let key = sha256_hex(
        format!(
            "{}\n{}\n{}",
            release.url,
            release.sha256.as_deref().unwrap_or(""),
            release.size
        )
        .as_bytes(),
    );
    let dir = cache.join("appimage");
    let (meta, icon_file) = (
        dir.join(format!("{key}.json")),
        dir.join(format!("{key}.icon")),
    );
    let known: Option<Inside> = std::fs::read(&meta)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let inside = match known {
        Some(i) => i,
        None if !files => Inside::default(),
        None => {
            let work = dir.join(format!("work-{}-{id}", std::process::id()));
            let read = read_file(http, &release, &work);
            let _ = std::fs::remove_dir_all(&work);
            match read {
                Ok((inside, icon)) => {
                    if let Some(bytes) = &icon {
                        write_atomic(&icon_file, bytes)?;
                    }
                    write_atomic(&meta, &serde_json::to_vec(&inside)?)?;
                    inside
                }
                // the app can still be installed: it only shows no icon
                // until the next build reads the file
                Err(err) => {
                    log(&format!("{id}: its file was not read: {err:#}"));
                    Inside::default()
                }
            }
        }
    };
    app.description = inside.comment.unwrap_or_default();
    if let Some(ext) = &inside.icon
        && let Ok(bytes) = std::fs::read(&icon_file)
    {
        let file = format!("{id}.{ext}");
        write_atomic(&icons_dir.join(&file), &bytes)?;
        app.icon = Some(format!("icons/{file}"));
    }
    log(&format!(
        "{id}: {} {} (appimage, {} MB)",
        app.version,
        if app.icon.is_some() {
            "with icon"
        } else {
            "no icon"
        },
        app.download / 1_000_000
    ));
    Ok(app)
}

/// Download the release's file into `work`, unpack it there and read what
/// it says about itself.
fn read_file(http: &Http, release: &Release, work: &Path) -> Result<(Inside, Option<Vec<u8>>)> {
    std::fs::create_dir_all(work)?;
    let file = work.join("app.AppImage");
    download(http, release, &file)?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    unpack(&file, work)?;
    let tree = work.join("squashfs-root");
    let about = image::about(&tree);
    let mut icon = None;
    let mut ext = None;
    if let Some(rel) = &about.icon {
        let path = tree.join(rel);
        if let (Some(kind), Ok(mut bytes)) = (image::icon_type(&path), std::fs::read(&path)) {
            if kind == "png" && bytes.len() > eep_core::card::ICON_MAX {
                bytes = shrink_png(&bytes).unwrap_or(bytes);
            }
            ext = Some(kind.to_owned());
            icon = Some(bytes);
        }
    }
    Ok((
        Inside {
            comment: about.comment,
            icon: ext,
        },
        icon,
    ))
}

fn download(http: &Http, release: &Release, dest: &Path) -> Result<()> {
    let url = &release.url;
    let (mut body, _) = http
        .get_reader(url)?
        .with_context(|| format!("{url}: not found"))?;
    let mut out =
        std::fs::File::create(dest).with_context(|| format!("writing {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = body
            .read(&mut buf)
            .with_context(|| format!("reading {url}"))?;
        if n == 0 {
            break;
        }
        if done == 0 && !buf[..n].starts_with(b"\x7fELF") {
            bail!("{url} is not an AppImage (the address answered something else)");
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        done += n as u64;
        if done > MAX_BYTES {
            bail!("{url}: larger than the builder reads");
        }
    }
    let sum: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if release.sha256.as_deref().is_some_and(|want| want != sum) {
        bail!("{url}: not the file GitHub's digest names");
    }
    Ok(())
}

/// Whether bubblewrap is here and may make a sandbox (a CI runner often
/// has it installed but is not allowed to use it). Asked once.
fn sandbox() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let works = std::env::var("EEP_BUILD_SANDBOX").as_deref() != Ok("off")
            && Command::new("bwrap")
                .args(["--ro-bind", "/", "/", "--unshare-all", "--", "true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        if !works {
            log("no sandbox (bubblewrap) here: AppImages unpack themselves as they are");
        }
        works
    })
}

/// `<file> --appimage-extract` in `work` (→ `work/squashfs-root`). The
/// file is a program from the internet: where bubblewrap works it runs
/// with no network, no home folder and nothing to write to but `work`.
/// (Where it doesn't — a throwaway CI runner — it runs as it is.)
fn unpack(file: &Path, work: &Path) -> Result<()> {
    let mut cmd = if sandbox() {
        let mut c = Command::new("bwrap");
        c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        c.args(["--tmpfs", "/tmp"]);
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            c.arg("--tmpfs").arg(home);
        }
        c.arg("--bind").arg(work).arg(work);
        c.args(["--unshare-all", "--die-with-parent", "--new-session"]);
        c.arg("--chdir").arg(work).arg("--").arg(file);
        c
    } else {
        let mut c = Command::new(file);
        c.current_dir(work);
        c
    };
    // (another thread's download may have forked while this file was
    // being written: `exec::spawn` waits that out)
    let mut child = eep_core::exec::spawn(
        cmd.arg("--appimage-extract")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .context("starting the AppImage to unpack it")?;
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if started.elapsed() > UNPACK {
            let _ = child.kill();
            let _ = child.wait();
            bail!("it did not finish unpacking itself");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() || !work.join("squashfs-root").is_dir() {
        bail!("it does not unpack ({status})");
    }
    Ok(())
}
