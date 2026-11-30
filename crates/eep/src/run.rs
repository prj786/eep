//! `eep run <id>`: start an app with a clean environment. This is the hot
//! path (every launcher click), so it does as little as possible: read the
//! card, fix the environment, `exec` — no parent process stays behind.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::paths::Paths;
use crate::{appimage, cards, env, nix, state, system};

pub fn run(
    p: &Paths,
    id: &str,
    exec: Option<&str>,
    extra_env: &[String],
    args: &[OsString],
) -> Result<()> {
    let mut cmd = command(p, id, exec, extra_env, args)?;
    let err = cmd.exec(); // returns only on failure
    Err(err).with_context(|| format!("starting {}", Path::new(cmd.get_program()).display()))
}

/// What `eep run` becomes, for each kind of app.
pub fn command(
    p: &Paths,
    id: &str,
    exec: Option<&str>,
    extra_env: &[String],
    args: &[OsString],
) -> Result<Command> {
    let found = cards::find(p, id)
        .with_context(|| format!("{id} is not installed (no card in {})", p.apps.display()))?;
    let card = &found.card;
    if found.bundle {
        if exec.is_some() {
            bail!(
                "{} lives in {}: --exec doesn't apply",
                card.name,
                found.file.display()
            );
        }
        if card.is_arch() {
            // Its package's own launcher entry starts it, as a found app's.
            if !extra_env.is_empty() {
                bail!(
                    "{} is from the system's repositories: --env doesn't apply",
                    card.name
                );
            }
            let entry = card
                .entry
                .as_ref()
                .map(|e| p.entries.join(e))
                .filter(|e| e.exists())
                .with_context(|| format!("{} is not installed (no launcher entry)", card.name))?;
            return Ok(system::gio_launch(&entry, args));
        }
        return appimage::command(&appimage::bundle::tree(&found), &card.name, extra_env, args);
    }
    if card.is_system() {
        // An app found on the computer: its own launcher entry starts it.
        if exec.is_some() || !extra_env.is_empty() {
            bail!(
                "{} is not an eep app: --exec and --env don't apply",
                card.name
            );
        }
        return system::launch(p, card, args);
    }
    if card.is_arch() {
        bail!(
            "{} is not installed yet (its card asks for it: eep installs it)",
            card.name
        );
    }
    if card.is_appimage() {
        // An AppImage decides itself what runs (its AppRun).
        if exec.is_some() {
            bail!("{} is an AppImage: --exec doesn't apply", card.name);
        }
        let dir = appimage::dir(p, card)
            .with_context(|| format!("{} is not installed yet", card.name))?;
        return appimage::command(&dir, &card.name, extra_env, args);
    }
    let out = PathBuf::from(&card.out);
    if !out.exists() {
        // A card copied in from elsewhere, or collected: fetch it now.
        let _lock = state::lock(p)?;
        crate::journal::recover(p)?;
        let _fetching = crate::journal::begin(p, "run")?;
        nix::realise(&card.out, &p.root(id))?;
    }
    let program = match exec {
        Some(e) if e.starts_with('/') => {
            if !e.starts_with("/nix/store/") {
                bail!("--exec must be a program name or a /nix/store path");
            }
            PathBuf::from(e)
        }
        Some(e) if e.is_empty() || e.contains('/') => bail!("bad --exec {e:?}"),
        Some(e) => out.join("bin").join(e),
        None => out.join(
            card.exec
                .as_deref()
                .with_context(|| format!("{id} has no main program"))?,
        ),
    };
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let ops = env::plan(|k| std::env::var_os(k), &home, Path::exists);
    let mut cmd = Command::new(&program);
    cmd.args(args);
    env::apply(&mut cmd, &ops);
    for kv in extra_env {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("--env wants VAR=value, got {kv:?}"))?;
        cmd.env(k, v);
    }
    Ok(cmd)
}
