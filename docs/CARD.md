# The eep card — for Files, Komble and the website

**Applications live in `/Applications`** (eep 0.5; it was `~/Applications`
before, and the card files there move over by themselves). What a file
manager finds there, all named `<Name>.eep`:

| | what it is | whose |
|---|---|---|
| a **folder** `GIMP.eep/` with a `card.toml` inside | an installed app: the app's own files are in the folder ([SOURCES.md](SOURCES.md)). Show it as ONE thing, the app — never open it as a folder | root's. **A folder that is not root's is not an app: never start anything from it** |
| a small **file** `Kitty.eep` (TOML, MIME type `application/x-eep`), `source = "system"` | an app pacman (or Steam, or the user) put on the computer: the card stands for its launcher entry | a user's |
| a small **file** with another `source`, or a `Something.AppImage` | a request: somebody dropped it there to have it installed. eep turns it into a folder (it asks for an administrator's password) | the one who dropped it |

The card — the file, or `card.toml` in the folder — is the same TOML either
way (fields below).

| The user… | What happens |
|---|---|
| drops a card or an `.AppImage` into `/Applications` (from Downloads, the website) | `eep watch` installs it — a password dialog comes — and says how far it is (see "While an app installs"). The dropped file becomes the app's folder |
| closes the password dialog | nothing is installed and the file stays. eep does not ask again by itself: a click on it, or `eep add <file>`, does |
| double-clicks an app in `/Applications` | it starts (`eep open <file or folder>`) |
| double-clicks a card anywhere else | the installer shows the app's icon and name over an **Install** button (`eep open --ask <file>` hands the card to Files); Install is `eep add <file>` |
| deletes an app's folder | a user can't: it is root's. **Delete on an app is `eep remove <id>`** (a password dialog): the folder goes, and its links in the system, and the libraries nothing else needs |
| moves the card FILE of a found app to Trash / restores it | the app leaves the launcher at once / comes back (it is hidden, never uninstalled) |
| renames it | nothing: the `id` inside counts |

**Three ways an app comes.** Every app is delivered the fastest way that
has it — Arch's own package, its makers' AppImage, the Nix cache for the
rest. A file manager or a store needs to know none of it. (An app from the
Nix cache is the one kind that is still a card FILE: its files are in
`/nix/store`, it is one user's, and its card's Trash removes it as before.)

**Which version gets installed.** A card whose app is not on this computer
yet is installed as eep's index has the app *today*: the current version,
with update patches, and never the store paths — or the AppImage file — a
downloaded card names. The card is rewritten to say what was installed.
Only an app the index does not have (another channel, a retired app, an
AppImage of your own) is fetched exactly as its card names it. A card whose
app is here already (back from the Trash) is used as it is, with no
download. An app of Arch's repositories has no version in its card to
install: pacman installs what this computer's package lists have.

## While an app installs (eep 0.3)

A card in `/Applications` is an app, but one that just arrived is not
there yet. Two things say so, and a file manager needs only these:

**Is it ready?**

- A **folder** that is root's and has a `card.toml`: the app is installed.
  (To be exact about "can start": for `source = "arch"`,
  `/usr/share/applications/<entry>` exists; for `source = "appimage"`,
  `<folder>/app/AppRun` does.) `eep card <folder>` says `ready`.
- A found app's card file (`source = "system"`) is always ready.
- A card FILE of an app from the Nix cache: eep keeps a link to every app
  it has fetched, `$XDG_STATE_HOME/eep/roots/<id>` (default
  `~/.local/state/eep/roots/`); the app can start when that link points at
  the card's `out`.
- Any other file (a dropped card, an `.AppImage`) is not an app yet.

**How far is it?** `$XDG_RUNTIME_DIR/eep/activity.json` (`~/.cache/eep/`
in a session without a runtime directory) lists what eep is fetching right
now. It is written a few times a second while something downloads, by
rename (never half a file), and removed when nothing is in flight:

```json
{ "eep_activity": 0, "updated": 1763895000, "apps": [
  { "id": "blender", "name": "Blender",
    "card": "/Applications/Blender.eep",
    "what": "install", "state": "downloading",
    "done": 1048576, "total": 8388608, "download": 2097152, "pid": 1234 } ] }
```

| Field | |
|---|---|
| `what` | `install` or `update` (an app that is updating still starts) |
| `state` | `waiting` (eep is busy with another app) → `downloading` → `finishing` (launcher entry, card); or `failed` with `error` in plain words |
| `done`, `total` | bytes unpacked so far and in all; 0 = not known yet. Apps fetched together share one count. Never goes backwards |
| `download` | bytes the whole fetch takes off the network (for "120 of 264 MB": `download × done ÷ total`) |
| `card` | the app's card (absent for an install from a store, until it is done) |
| `pid` | the eep that says so. **Ignore an entry whose pid is gone** (eep was killed); eep's next write drops it |

A card with no entry that is not ready is waiting for `eep watch` to start
(half a second), or for another eep to finish. `failed` entries stay while
`eep watch` runs: it tries again by itself (after 20 s, then less and less
often, and at once when anything in `/Applications` changes); `eep add
<card>` is "try again now". Taking the card out of `/Applications` while
its app downloads stops the download.

## Apps that were on the computer already (eep 0.2)

Every app in the launcher gets a card, not only eep's: pacman packages,
AppImages, Steam games, the user's own launcher entries. Such a card says
`source = "system"`, its id starts with `sys-`, and it names the app's
launcher entry instead of store paths:

```toml
eep = 0
id = "sys-gimp"              # sys- + the desktop file id
name = "GIMP"
kind = "gui"
source = "system"
from = "pacman"              # pacman | appimage | steam | flatpak | toolbox | local | system
entry = "gimp.desktop"       # the launcher entry it stands for
package = "gimp"             # pacman's package, when known
version = "3.2.8-1"          # pacman's version, when known
icon_type = "image/svg+xml"
icon_data = "…"
```

| The user… | What happens to a found app |
|---|---|
| moves its card to Trash / deletes it | it leaves the launcher at once (eep writes a `NoDisplay` copy of its entry marked `X-Eep-Hides`; file types still open with it) |
| restores the card | it is back in the launcher (the copy goes; a user's own entry comes back byte for byte) |
| uninstalls it (pacman, Komble) | its card goes by itself |
| double-clicks the card | the app starts (GIO launches its entry) |

### An app eep installed is not a found app

An app in a folder (`GIMP.eep/`) has its launcher entry in the system too
(a link into the folder). It gets no second, found card: the folder is its
card. `eep list` has it (`"bundle": true`); `eep list --all` adds the found
ones. An app of Arch's repositories that pacman itself installed (not eep)
is a found app like any other: `eep available` says `"by": "pacman"` for
it, and only pacman or Komble's own package page removes it.

An entry marked `X-Eep-Skip=true` is never found: another ewe app writes,
updates and deletes it itself (Mobile's phone apps,
`ewe-mobile-app-<package>.desktop`), so it shows in the launcher without a
card.

Nothing is downloaded or uninstalled for a found app. Stores that list
their own pacman/AppImage apps should skip `source = "system"` cards
(`eep list` leaves them out; `eep list --all` has them).

## AppImages (eep 0.4)

An app that comes as one `.AppImage` file is a card like the others
(`source = "appimage"`), and lives the same life: the card in
`/Applications` installs it, `eep remove` takes it out, eep says how far
the download is.

```toml
eep = 0
id = "obsidian"
name = "Obsidian"
kind = "gui"
source = "appimage"
version = "1.8.4"
url = "https://github.com/obsidianmd/obsidian-releases/releases/download/v1.8.4/Obsidian-1.8.4.AppImage"
repo = "obsidianmd/obsidian-releases"   # optional: where newer versions come from (GitHub releases)
sha256 = "…64 hex…"          # optional before it is installed; then eep writes it
size = 123456789
out = "appimage/obsidian/e8c1169c4af66c31"   # written by eep: where it is unpacked,
                                             # under ~/.local/share/eep/ (never a home path)
```

| The user… | What happens |
|---|---|
| drops such a card into `/Applications` | eep downloads the file from `url` (https only), checks it against `sha256` when the card names one, unpacks it once and adds the app to the launcher; the card is rewritten with the hash, the size and `out` |
| drops an `.AppImage` FILE into `/Applications` (or `eep add <file>`) | the file becomes a card: it is unpacked, the card is written, the file goes. Such a card has no `url`: it works on this computer, and says so on another one |
| drops a newer `.AppImage` of the same app | the same card moves to it |
| removes it (`eep remove <id>`, a store's Uninstall) | the folder and its launcher entry are gone at once |

**Since 0.5 an AppImage app is a folder in `/Applications`** like every
other: eep unpacks the file as the user who asked, and its helper copies
the tree into `<Name>.eep/app/` (root's). Its card (`card.toml`) keeps
`url`, `sha256`, `repo` and `version`; `icon` and `desktop` are paths
inside `app/`; there is no `out`. What is said below about files dropped
into the folder and about updates holds; "the Trash" does not (see the
table at the top), and nothing of it is per user any more.

**From the index.** eep's index lists AppImage apps too (`"source":
"appimage"` in `eep available`): `eep install zen-browser` writes the card
into `/Applications` first — it shows there, with its icon, while the file
downloads — and takes it out again if the download fails. For an app the
index lists, updates come from the index (the builder asks GitHub once a
day, for everybody; the file's sha256 is in it); only a card for an app the
index does not have asks its own `repo`.

What is different from an app out of the Nix cache, and worth saying in a
store: an AppImage brings everything it needs itself (nothing is shared
with other apps, an update is the whole file again), it is as trustworthy
as the address in its card (the `sha256` pins the exact file; a card
without one takes what the address gives — the Install dialog should show
where it comes from), and updates exist only for cards with a `repo`
(`eep updates` asks its newest release; `eep update` fetches it and only
then switches). No rollback.

An AppImage is run from its unpacked tree (`AppRun`, with `APPDIR` set and
no `APPIMAGE`: the app does not try to replace itself); one that will not
unpack runs as the file it is. Its launcher entry keeps the name the app
gave it and starts `eep run <id>`.

## Apps made from archives (eep 0.6)

Many apps come as an archive and nothing else: `Antigravity.tar.gz`, a
JetBrains IDE, `zed-linux-x86_64.tar.gz`. `eep add <archive>` — a file
manager's **Make an app**, or the archive dropped into `/Applications` —
makes one of them an app like any other. Archives eep takes: `.tar.gz`
`.tgz` `.tar.xz` `.txz` `.tar.zst` `.tzst` `.tar.bz2` `.tbz2` `.zip`.

eep unpacks it **as the person who asked** (never as root, nothing in it is
started) and reads what it holds, in this order:

| kind | how eep knows it | what it reads |
|---|---|---|
| an AppDir | an `AppRun` at the top | everything, as an unpacked AppImage |
| JetBrains Toolbox | `bin/jetbrains-toolbox` | see below: it stays the person's |
| a JetBrains IDE | `product-info.json` | name, version, program, window name, icon |
| an Electron app | `resources/app.asar` (or `resources/app/`) | `package.json`: name, version, window name, description; the icon inside |
| an app with an entry | a `.desktop` of its own (top, `bin/`, `share/applications/`) | name, program (its `Exec`), icon |
| one program | the only one at the top, in `bin/` or `usr/bin/` (helpers, libraries, updaters left out) | — |

Then it checks the program's libraries (read from the file: `DT_NEEDED`
against the app's own folder and `ldconfig`), writes an `AppRun` that starts
the program, a launcher entry and the icon into the folder, and from there
it is an AppImage app: `source = "appimage"`, its folder in `/Applications`
sealed by eep's helper (a password dialog), `archive` naming the file it
was made from. The archive goes to the Trash.

```toml
eep = 0
id = "antigravity"
name = "Antigravity"
source = "appimage"
version = "2.37.0"            # the app's, from package.json — never Electron's `version` file
archive = "Antigravity.tar.gz"
sha256 = "…"                  # of the archive
size = 214070235
desktop = "antigravity.desktop"
icon = ".eep-icon.png"        # taken out of app.asar
```

`eep add <archive>` answers one JSON line, as every command:

| answer | means | a file manager |
|---|---|---|
| `{"ok":true,"id","name","version","card","bundle","archive","trashed","how"}` | it is an app; `card` is its folder (`bundle:true`) or its card file; `trashed`: the archive went to the Trash | "Antigravity is in Applications", with Open |
| `{"ok":false,"error","name","choose":["alpha","bin/beta"]}` | several programs, none clearly the app | asks which, then `eep add <archive> --program <one of them>` |
| `{"ok":false,"error","name","missing":["libgtk-3.so.0"],"packages":["gtk3"]}` | the computer lacks libraries it needs; `packages` bring them (pacman's lists: what a package says it has, then the library's own name) | shows `error` (it names the packages) |
| `{"ok":false,"error"}` | not an app: nothing in it starts, or it holds an installer (`install.sh`, `setup`, a `.run`) | shows `error` |

Nothing is left of an archive that did not become an app; it stays where
it was. One dropped into `/Applications` that has several programs waits
for Make an app in Files (it is not asked about again until it changes).

**A newer archive of the same app** (same id) replaces the app's folder —
that is how such an app is updated: there is no `url` or `repo`, so `eep
updates` never lists it. Apps that update themselves do it in their own way
(Antigravity has its own updater); a sealed folder can't be written, so
such an app says it could not update and its new archive is the way.

### JetBrains Toolbox: an app that keeps itself

Toolbox installs the IDEs and updates itself in its own folder. Sealed into
`/Applications` it could not. So eep unpacks it **for the person**, in
`~/.local/share/eep/appimage/jetbrains-toolbox/<key>/` (writable, no
password), as eep 0.4 did with AppImages: its card is a FILE in
`/Applications` (`bundle:false`, `out` says where), its launcher entry is
`jetbrains-toolbox.desktop` — the name Toolbox gives its own, which it
writes over eep's on its first start (and an autostart entry). eep never
makes a found app of an entry that starts a program in a folder eep keeps,
and removing the card takes those entries with it. A Toolbox that is on the
computer already another way (pacman's `jetbrains-toolbox`) is left alone:
`eep add` says so.

### ewe's own apps and their old names

ewe's apps dropped "ewe" from their names on 2026-12-30 (`ewe Files` is
`Files`). A found app's card called `ewe <name>` whose package now says
`<name>` follows at the next look: name, icon and file (`ewe Files.eep` →
`Files.eep`). A card with a name of your own, or a file you renamed, keeps it.

### The IDEs Toolbox installs

They are found apps (`source = "system"`), with what Toolbox's own state
file (`~/.local/share/JetBrains/Toolbox/state.json`) says: `from =
"toolbox"`, `name = "RustRover"` (not the entry's `RustRover 2026.2.4`),
`version = "2026.2.4"`, and they follow when Toolbox updates them. A card
found before eep knew this is renamed (`RustRover 2026.2.4.eep` →
`RustRover.eep`; the new file is written before the old one goes). Toolbox
installs, updates and uninstalls them; the card's Trash hides one, as for
every found app.

## Fields a file manager or store needs

```toml
eep = 0                      # format version
id = "firefox"               # stable app id
name = "Firefox"             # show this, not the file name (no ".eep")
kind = "gui"                 # gui | cli | tool
version = "160.0.1"
icon_type = "image/png"      # or "image/svg+xml"; may be absent
icon_data = "iVBORw0KGgo…"   # base64 of the icon file (≤ 96 KB decoded); may be absent
```

Everything else in the card is eep's (store paths, release, previous
version). Read it with any TOML parser; ignore unknown fields; never write
a card yourself — let eep do it (`eep install <id>` writes one).

## Commands (JSON on stdout, exit 0; `{"ok":false,"error":…}` on failure)

| Need | Command |
|---|---|
| what can be installed (with `source`, `icon_url`, `installed`, `update`; `package` for an app of Arch's repositories) | `eep available` |
| install / uninstall, whichever way the app comes | `eep install <id>` · `eep remove <id>` (a `sys-` id: show / hide) |
| updates (badge: `--count`) | `eep updates` · `eep updates --count` · `eep update [ids…]`. `eep updates` also lists `moved`: apps installed one way that eep now offers another way (`installed_from`, `offered_from`) — they keep working but get no more updates; say so, and offer "remove, then install" |
| installed apps | `eep list` (eep's) · `eep list --all` (every card) |
| open a card | `eep open <file>` (becomes the app; installs it first if needed). `--ask`: when it is not installed, the installer (Files, or `$EEP_INSTALLER`) shows it instead |
| what a card file is, before installing | `eep card <file>` → `installed` (the card holding this app in Applications), `ready`, `inside`, `download` + `pieces` (what an install would fetch now); for a pacman app that is not here, `installable` |
| install an `.AppImage` file | `eep add <file.AppImage>`: it becomes a card in `/Applications` (`{"ok":true,"id","card"}`); the file goes |
| make an app of an archive | `eep add <archive> [--program <path>]` (eep 0.6): see "Apps made from archives" for its answers; the archive goes to the Trash |
| install from a card file | `eep add <file>`: moves it into `/Applications`, installs, answers when done (`{"ok":true,"id","card"}`); the app is not started |
| is eep set up here | `eep doctor` (`ready`: apps from the Nix cache; `pacman.ready`: apps from Arch's repositories; `pacman.behind`: system updates that have to come first) |

## Files

`/Applications` (made by the eep package: root's, sticky, anyone may drop a
file; `$EEP_APPS_DIR` overrides; an eep that was not installed from the
package falls back to `~/Applications`). Downloadable cards for a release:
`dist/<release>/cards/<Name>.eep`; their list: `dist/<release>/catalog.json`
(`eep-build cards --release <R>`).
