//! `eep doctor`: is everything eep needs in place?

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::Ctx;
use crate::paths::SYSTEM_APPS;
use crate::{cards, env, nix, state, system};

pub fn doctor(ctx: &Ctx, app: Option<&str>) -> Result<Value> {
    let p = &ctx.p;
    let cfg = state::config(p)?;
    let store = nix::ping();
    let driver_target = std::fs::read_link("/run/opengl-driver").ok();
    let path_ok =
        std::env::var_os("PATH").is_some_and(|v| std::env::split_paths(&v).any(|d| d == p.bin()));
    let local = &p.local_cache;
    let (good, bad) = cards::all(p);
    let index = state::load_index(p)
        .ok()
        .map(|i| json!({ "release": i.release, "released": i.released }));
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let mut v = json!({
        "ok": true,
        "server": cfg.server,
        "channel": cfg.channel,
        "index": index,
        "nix": {
            "store": store.as_ref().ok(),
            "error": store.as_ref().err().map(|e| format!("{e:#}")),
            "substituters": nix::config("substituters"),
            "narinfo_cache_negative_ttl": nix::config("narinfo-cache-negative-ttl"),
        },
        "local_cache": {
            "path": local,
            "ready": local.join("nix-cache-info").is_file(),
            "writable": dir_writable(local),
            // nix.conf's extra-substituters end up in `substituters`.
            "in_substituters": nix::config("substituters")
                .is_some_and(|s| s.contains(&format!("file://{}", local.display()))),
        },
        "driver": {
            "link": "/run/opengl-driver",
            "target": driver_target,
            "ok": Path::new("/run/opengl-driver").exists(),
        },
        "pacman": pacman_state(ctx, &cfg),
        "bin": { "dir": p.bin(), "on_path": path_ok },
        "apps_dir": p.apps,
        // every user's `/Applications`, where apps live in their own folders;
        // not so for an eep that was not installed from its package
        "apps_dir_system": p.apps == Path::new(SYSTEM_APPS),
        "bundles": good.iter().filter(|f| f.bundle).count(),
        "cards": good.len(),
        "found_apps": { "on": cfg.find_apps, "cards": good.iter().filter(|f| f.card.is_system()).count() },
        "bad_cards": bad.iter().map(|(f, e)| json!({ "card": f, "error": e })).collect::<Vec<_>>(),
        "env": env::to_json(&env::plan(|k| std::env::var_os(k), &home, Path::exists)),
    });
    // One answer for UIs (Komble's "eep apps: Ready"): can eep install and
    // run apps here? Patches (the local cache) only make updates smaller.
    v["ready"] = json!(store.is_ok() && v["index"].is_object() && v["driver"]["ok"] == true);
    // The same, per way an app can come — what a store asks before it
    // offers one (and which eep this is: one that has `sources` puts apps
    // into /Applications).
    v["eep"] = json!(env!("CARGO_PKG_VERSION"));
    v["sources"] = json!({
        "arch": v["pacman"]["ready"] == true && v["index"].is_object(),
        "appimage": v["pacman"]["ready"] == true && v["index"].is_object(),
        "nix": v["ready"],
    });
    // (and under each source's own name, where a store looks for it)
    v["appimage"] = json!({ "ready": v["sources"]["appimage"] });
    v["nix"]["ready"] = v["ready"].clone();
    if let Some(id) = app {
        let f = cards::find(p, id).with_context(|| format!("{id} is not installed"))?;
        v["app"] = if f.bundle {
            json!({
                "id": id, "bundle": f.file, "source": f.card.source,
                "present": super::ready(p, &f),
            })
        } else if f.card.is_system() {
            json!({ "id": id, "entry": system::entry_file(p, &f.card), "present": system::entry_file(p, &f.card).is_some() })
        } else {
            json!({ "id": id, "out": f.card.out, "present": Path::new(&f.card.out).exists() })
        };
    }
    Ok(v)
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".eep-probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Apps that live in `/Applications` (Arch's repositories, AppImages): can
/// they be installed here? The helper, pkexec to start it as root, pacman,
/// bsdtar to pack an app's twin package.
fn pacman_state(ctx: &Ctx, cfg: &state::Config) -> Value {
    let pm = &ctx.pm;
    let on_path = |tool: &str| {
        std::env::var_os("PATH")
            .is_some_and(|v| std::env::split_paths(&v).any(|d| d.join(tool).is_file()))
    };
    json!({
        "helper": pm.helper,
        "ready": pm.ready(),
        "polkit": on_path("pkexec"),
        "bsdtar": pm.bsdtar.is_file(),
        "repos": cfg.pacman_repos,
        // system updates waiting: an app is not installed before they are
        "behind": pm.behind(),
    })
}
