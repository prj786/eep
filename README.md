# eep — ewe executable package

Apps the macOS way, on ewe: **applications live in `/Applications`.** Every
installed app is one folder there, `GIMP.eep`, holding the app's own files;
its libraries are pacman's, in the system, shared. Install it from Komble,
with `eep install`, or by dragging a card, an `.AppImage` or the app's
archive (`Antigravity.tar.gz`) into the folder; remove it and its bytes
are gone. Nothing is ever built on your
computer. The design: [docs/SOURCES.md](docs/SOURCES.md); the contract for
Files, Komble and the website: [docs/CARD.md](docs/CARD.md).

**Every app comes the fastest way that has it.** The catalog — 285 apps —
says which:

| | for | what is downloaded | where it lives |
|---|---|---|---|
| **Arch's repositories** | every app Arch packages (139) | the package (GIMP: 24 MB) and the libraries that are not here yet | `/Applications/GIMP.eep/`; links in `/usr`; libraries by pacman |
| **AppImage** | apps whose makers publish one (114) | one file | `/Applications/Zen Browser.eep/` |
| **Nix cache** | the rest: AUR-only apps, command-line apps (32) | the app's closure; updates as binary patches | `/nix/store`, a card in `/Applications` |

An app from Arch's repositories is **native**: a small pacman package,
`eep-gimp`, holds nothing but links from `/usr` into the app's folder and
depends on its libraries, so the app starts like any other, pacman's hooks
run, and after a system upgrade the folder is refreshed from the new
package. One root step does it (`eep-helper`, through polkit: a password to
install, a password to remove). pacman and Nix check every signature and
hash themselves — eep only ever hands them bytes.

**Every app gets a card**, not only eep's: apps already on the computer —
pacman packages, Steam games, your own launcher entries, ewe's apps — are
*found* and get a small card file (`source = "system"`), icon included.
Removing such a card **hides** the app from the launcher; restoring it
shows it again; nothing is uninstalled (`find_apps = false` in the config
turns it off).

**Installing shows.** eep says which apps it is fetching and how far each
is (`$XDG_RUNTIME_DIR/eep/activity.json`), so ewe Files and Komble draw a
ring. An install that fails for want of a network is tried again by
itself; one the person said no to (a closed password dialog) is not.

> Status: **0.6.0-beta** (see [PROTOTYPE.md](PROTOTYPE.md)).
> Tested in the ewe VM and the test container; the `eep` package (below)
> is opt-in. pacman stays the system's package manager (house rule 10;
> RFC-010 decides more).

## Layout

| Path | What |
|---|---|
| `crates/eep-core` | Shared formats: store paths, nix-base32, narinfo, `.ls` listings, index, card, catalog, patch manifest, desktop entries, GitHub releases, HTTP |
| `crates/eep` | The client CLI: `ops/` (the commands), `pacman.rs`, `appimage/`, `nix.rs` (the three ways an app comes), `system/` (apps found on the computer), `fetch.rs` (downloads) |
| `crates/eep-helper` | The one root step for a user: pacman installs / removes an app of the system's repositories (`/usr/lib/eep/eep-helper`, through polkit) |
| `crates/eep-build` | The server side: the index (one Nix eval; Arch's package lists; each AppImage's newest release), cards, patches |
| `catalog/apps.toml` | The apps eep offers, and which way each comes |
| `docs/` | [CARD.md](docs/CARD.md): the card, for Files, Komble and the website · [SOURCES.md](docs/SOURCES.md): where apps come from, the root step and what guards it |
| `test/` | `test/sandbox.sh`: all three sources for real in a bubblewrap sandbox (a throwaway Arch system; nothing of this computer changes) · container tests (Arch + `extra/nix`, podman): `test/run.sh e2e.sh`, `test/run.sh update.sh` |
| `packaging/` | The `eep` pacman package: PKGBUILD, install script, units, config |
| `vm/setup-guest.sh` | Guest setup for the ewe VM (the package's system side, by hand) |
| `bench/` | Benchmark scripts and `RESULTS.md` |
| `dist/` | Builder output (git-ignored), served as-is by any static web server |

## Server side

```sh
cargo build --release
eep-build releases                       # newest nixos-unstable releases
eep-build index --release <R>            # dist/<R>/index.json.zst + icons: one Nix eval; Arch's lists and
                                         # packages; GitHub (GITHUB_TOKEN) and each AppImage, once per version
                                         # (--no-files: a quick try of a catalog, nothing big downloaded)
eep-build patches --from <A> --to <R>    # dist/patches/<A>__<R>/ (zstd --patch-from, each one proven)
eep-build cards --release <R>            # dist/<R>/cards/<Name>.eep (icon inside) + catalog.json
eep-build publish --release <R>          # dist/channels/nixos-unstable.json → <R>
python3 -m http.server -d dist 8000      # the VM sees it at http://10.0.2.2:8000
```

The public server is **<https://prj786.github.io/eep>** (eep's default):
GitHub Pages of this repo, from a `gh-pages` branch that is one orphan
commit replaced on every publish, so patch files never pile up in history.
`.github/workflows/publish-index.yml` rebuilds it every day (newest
nixos-unstable release, what Arch's repositories and every AppImage's
releases have that day, the cards, patches from the previous release) and
keeps the newest few releases. A client uses another server with
`server = "…"` in `~/.config/eep/config.toml` (or `/etc/eep/config.toml`)
or `EEP_SERVER`.

Caches live in `~/.cache/eep-build` (narinfos, listings and evals forever;
NARs for patch building, safe to delete). Indexes are deterministic: the
same release and catalog give byte-identical output.

## Client

```sh
eep index update            # fetch the newest index (conditional GET)
eep available               # what can be installed
eep install gimp            # an app of Arch's repositories: eep downloads, polkit asks,
                            # → /Applications/GIMP.eep/ (its libraries by pacman)
eep install zen-browser     # an AppImage → /Applications/Zen Browser.eep/
eep install brave ripgrep   # from the Nix cache → a card, launcher entry, icon; rg on PATH
eep run brave               # what the launcher entry calls: clean env, exec
eep card ~/Downloads/GIMP.eep   # what a card is: installed? ready? how much to download?
eep add ~/Downloads/GIMP.eep    # Install: the card moves into /Applications, the app is fetched
eep add ~/Downloads/Obsidian-1.8.4.AppImage   # an AppImage becomes an app folder (so does one
                                              # dropped into /Applications): unpacked once
eep add ~/Downloads/Antigravity.tar.gz        # Make an app: an archive becomes an app folder
                                              # (--program <path> when eep asks which one starts it)
eep open [--ask] <card>     # start the app (install first; --ask: the Install window does it)
eep list [--all]            # eep's apps (--all: and every app found on the computer)
eep updates [--count]       # what an update costs, with and without patches
eep update [ids…]           # patches where possible, the rest upstream
eep rollback firefox        # the previous version, instantly (kept 7 days)
eep remove gimp             # the folder, its links, the libraries nothing else needs (polkit asks)
eep remove brave            # a Nix app: card, launcher entry, roots; disk freed by gc
eep remove sys-kitty        # a found app: hidden, not uninstalled (eep install sys-kitty shows it)
eep gc [--dry-run]          # the Nix store; also runs by itself
eep repair                  # rebuild everything from the cards
eep watch                   # follow /Applications (a systemd user service; the package enables it)
eep doctor                  # check the setup
sudo eep driver install     # /run/opengl-driver for Nix apps (the one root step)
```

An AppImage is unpacked once, by the user who asked, and copied into its
folder in `/Applications` by the helper (docs/SOURCES.md); `eep run` starts
it from the tree. An app the index lists gets its updates from the index;
a file of your own with a `repo` in its card, from that GitHub
repository's newest release (`eep updates`, `eep update`).

**An archive** (`.tar.gz`, `.tar.xz`, `.tar.zst`, `.zip`…) becomes an app the
same way, once eep has read what it holds — an Electron app's `app.asar`, a
JetBrains IDE's `product-info.json`, a launcher entry of its own, or its one
program — and checked that the computer has the libraries it needs (else it
names the packages to install). JetBrains Toolbox, which updates itself,
stays the user's; the IDEs it installs get cards named as Toolbox names them.
[docs/CARD.md](docs/CARD.md), "Apps made from archives".

## Package

`packaging/PKGBUILD` builds the `eep` pacman package (the client and its
helper): `/usr/bin/eep`; `/Applications` itself (a tmpfiles rule);
`/usr/lib/eep/eep-helper` and its polkit actions (install, adopt, remove:
an administrator's password — docs/SOURCES.md); `eep-refresh.service`,
started by a pacman hook after every upgrade and whenever `/Applications`
changes;
`/etc/eep/config.toml` (the server, `pacman_repos`); the driver timer
(system, started at install: no `sudo eep driver install`); the watcher
and the update timer for every desktop user (no `eep setup`); the card
file type and its handler; `~/.local/share/eep/bin` on PATH
(`/etc/profile.d/eep.sh`); the shared local cache `/var/cache/eep/local`
(sticky and world-writable like /tmp, a tmpfiles rule) and
`/etc/nix/eep.conf`, pulled into `/etc/nix/nix.conf` by one
`!include /etc/nix/eep.conf` line the package adds and removes. A tag
`v*` builds it in CI (`.github/workflows/release.yml`) and attaches it to
the GitHub release, where ewe-repo's publish picks it up.

Every command prints one JSON object and exits 0; errors are
`{"ok":false,"error":"…"}` (house rule 5), a mistyped command included.
`eep run` becomes the app.

`eep gc` (every few hours, from each user's update timer) is a
system-wide `nix-store --gc`: on a machine where someone also uses Nix by
hand, unrooted `nix-shell` results go with it, and an app another user just
moved to the Trash is kept only for that user. Fine for an ewe box with
one person; worth knowing on a shared one.

## Developing

```sh
cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test
test/sandbox.sh             # an app of every source for real — pacman, an AppImage, the Nix
                            # cache: install, Trash, restore, gc — in a bubblewrap sandbox
EEP_TEST_SERVER=0 EEP_TEST_FILES=<dir> test/sandbox.sh archives.sh
                            # apps made from archives, for real (real ones from <dir> too)
test/run.sh e2e.sh          # install / run / remove / gc / Trash restore, in a container
EEP_A=<A> EEP_B=<B> test/run.sh update.sh   # patched update, rollback, tamper test
```

Rules this code keeps: no `unsafe`; JSON on stdout only; every write that a
watcher or another process can see is atomic (temp file + rename); one eep
process changes state at a time (a lock file); nothing outside eep's own
files is touched (house rule 9) — the one exception is the system's
packages, changed by pacman alone, asked by `eep-helper` alone, after
polkit said yes; no partial upgrades (house rule 10: the helper never
refreshes the package lists).
