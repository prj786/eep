//! Where eep keeps things. Everything is per user except the apps folder,
//! the local binary cache and the driver link (see PROTOTYPE.md §5, "eep's
//! own places").

use std::path::{Path, PathBuf};

/// The apps folder of the computer, every user's (root's, mode 1777: anyone
/// may put a card in, only root takes root's out). The package makes it.
pub const SYSTEM_APPS: &str = "/Applications";

#[derive(Debug, Clone)]
pub struct Paths {
    /// `/Applications`: the cards and the apps that live there (one per
    /// app; the folder is the app list). `~/Applications` for an eep that
    /// was not installed from its package (no `/Applications`).
    pub apps: PathBuf,
    /// `~/Applications`: the cards' folder before `/Applications`. Card
    /// files in it move over once (`cards::migrate_old_folder`).
    pub home_apps: PathBuf,
    /// `/usr/share/applications`: where an app of Arch's repositories has its
    /// launcher entry (a link into its bundle, owned by its twin package).
    pub entries: PathBuf,
    /// Who an app's bundle in the apps folder must belong to: root. (A test
    /// names its own user: it can make no file of root's.)
    pub owner: u32,
    /// This user: a card file that names a program counts when it is
    /// theirs (or root's) — another user's would run here as this one.
    pub me: u32,
    /// `~/.cache/eep`: index, updates.json.
    pub cache: PathBuf,
    /// `~/.local/state/eep/roots`: GC roots, `<id>` and `<id>.prev`.
    pub roots: PathBuf,
    /// `~/.local/share/eep`: icons/, bin/, data/.
    pub data: PathBuf,
    /// `~/.local/share/applications`: launcher entries under the app's own
    /// file names, marked `X-Eep-Id=<id>`.
    pub launchers: PathBuf,
    /// `~/.config/eep`: config.toml.
    pub config: PathBuf,
    /// `/var/cache/eep/local`: the local binary cache for patched pieces.
    pub local_cache: PathBuf,
    /// `/var/lib/eep/opengl-driver`: the driver symlink farm.
    pub driver_farm: PathBuf,
    /// `$XDG_RUNTIME_DIR/eep` (gone at sign-out): what eep is doing right
    /// now, for whoever shows it (`activity.json`). Without a runtime
    /// directory (a bare container) it is the cache folder.
    pub runtime: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = env_path("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let xdg = |var: &str, dflt: &str| env_path(var).unwrap_or_else(|| home.join(dflt));
        let data_home = xdg("XDG_DATA_HOME", ".local/share");
        let cache = xdg("XDG_CACHE_HOME", ".cache").join("eep");
        Self {
            runtime: env_path("XDG_RUNTIME_DIR").map_or_else(|| cache.clone(), |d| d.join("eep")),
            apps: env_path("EEP_APPS_DIR").unwrap_or_else(|| {
                let system = Path::new(SYSTEM_APPS);
                if system.is_dir() {
                    system.to_path_buf()
                } else {
                    home.join("Applications")
                }
            }),
            home_apps: home.join("Applications"),
            entries: "/usr/share/applications".into(),
            owner: 0,
            me: my_uid(),
            cache,
            roots: xdg("XDG_STATE_HOME", ".local/state").join("eep/roots"),
            data: data_home.join("eep"),
            launchers: data_home.join("applications"),
            config: xdg("XDG_CONFIG_HOME", ".config").join("eep"),
            local_cache: env_path("EEP_LOCAL_CACHE")
                .unwrap_or_else(|| "/var/cache/eep/local".into()),
            driver_farm: "/var/lib/eep/opengl-driver".into(),
        }
    }

    pub fn root(&self, id: &str) -> PathBuf {
        self.roots.join(id)
    }

    pub fn prev_root(&self, id: &str) -> PathBuf {
        self.roots.join(format!("{id}.prev"))
    }

    pub fn icons(&self) -> PathBuf {
        self.data.join("icons")
    }

    pub fn bin(&self) -> PathBuf {
        self.data.join("bin")
    }

    /// `shims/<id>/<prog>` → eep: which app owns a PATH name.
    pub fn shims(&self) -> PathBuf {
        self.data.join("shims")
    }

    /// `~/.cache/eep/stage`: where an AppImage is downloaded and unpacked,
    /// as this user, before eep's helper copies it into its bundle.
    pub fn stage(&self) -> PathBuf {
        self.cache.join("stage")
    }

    pub fn index_file(&self) -> PathBuf {
        self.cache.join("index.json")
    }

    /// `~/.local/state/eep`: the lock, the crash journal, `found.json`.
    pub fn state_dir(&self) -> PathBuf {
        self.roots
            .parent()
            .map_or_else(|| self.roots.clone(), Path::to_path_buf)
    }

    /// What eep is fetching right now (see `activity.rs`, docs/CARD.md).
    pub fn activity_file(&self) -> PathBuf {
        self.runtime.join("activity.json")
    }

    /// `~/.local/share/eep/hidden`: the user's own launcher entries of
    /// hidden apps, put back when the card comes back.
    pub fn hidden(&self) -> PathBuf {
        self.data.join("hidden")
    }
}

/// The user eep runs as — the one its files are made by (the kernel says:
/// nothing is taken from the environment).
pub fn my_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|u| u.parse().ok())
        })
        .unwrap_or(u32::MAX)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Write via a hidden temp file + rename in the same directory, so a
/// watcher never sees half a file (`.Name.eep.<pid>.tmp` → `Name.eep`), and
/// durably: the data is synced before the rename and the directory after
/// it. Without that, a power cut soon after can leave a zero-length file
/// (seen in the VM: an empty tmpfiles rule after an unclean power-off).
pub fn write_atomic(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;
    let dir = path.parent().context("path without a directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("mkdir {}", dir.display()))?;
    let name = path
        .file_name()
        .context("path without a file name")?
        .to_string_lossy();
    // a temp file of this eep's own: in a folder every user writes to
    // (/Applications), another user's leftover of the same name could not
    // be replaced
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("write {}", tmp.display()))?;
    f.write_all(data)
        .and_then(|()| f.sync_all())
        .with_context(|| format!("write {}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("rename {}", path.display()))?;
    // The rename itself is only durable once the directory is synced.
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("sync {}", dir.display()))?;
    Ok(())
}

/// Like [`write_atomic`] (a reader never sees half a file) but not durable:
/// for state that is rewritten many times a second and means nothing after
/// a crash (the activity file).
pub fn write_quick(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // a temp file of this eep's own: two writers never fill the same one
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}
