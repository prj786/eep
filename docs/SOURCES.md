# Applications live in /Applications — and how each app gets there

The design is the owner's, and it is simple (2026-11-30):

- **Applications live in `/Applications`.** One folder for the whole
  computer. Every installed app is a folder there, `GIMP.eep`, holding the
  app's own files. Delete the folder and the app's bytes are gone.
- **Libraries and dependencies do not.** pacman installs them into the
  system, as always, shared by every app that needs them.
- Installing and removing may ask for an administrator's password.
- eep and Komble do the same thing: Komble installs and removes through
  eep.
- An `.AppImage` dragged into `/Applications` is installed the same way.

```text
/Applications/
  GIMP.eep/                 the app: gimp's own files, root's
    card.toml               who it is (the card)
    usr/bin/gimp
    usr/share/gimp/…
  Zen Browser.eep/          an AppImage, unpacked
    card.toml
    app/AppRun …
  Kitty.eep                 a small card FILE: an app pacman already had

/usr/bin/gimp -> /Applications/GIMP.eep/usr/bin/gimp      links only
/usr/lib/libgegl…, babl, gtk…                             libraries: pacman's
```

## Three ways an app comes, one folder it lands in

The catalog (`catalog/apps.toml`) names, per app, the fastest way that has
it. Nothing is ever built on the person's computer.

| `source` | the app comes from | what is downloaded | where it lives |
|---|---|---|---|
| `arch` | Arch's own repositories (and ewe's) | the app's package, and the libraries that are not here yet | `/Applications/<Name>.eep/`; its libraries in `/usr`, pacman's |
| `appimage` | its makers' GitHub releases | one file | `/Applications/<Name>.eep/app/` |
| `nix` | cache.nixos.org | its closure; updates as binary patches | `/nix/store`; a card file in `/Applications` |

**The rule for the catalog:** an app that is in Arch's repositories is
`arch`; one that is not and whose makers publish an AppImage is
`appimage`; everything else — what Arch has only in the AUR, command-line
apps — is `nix`.

Why not the Nix cache for everything, as eep began: the first app brings
Nix's own userland with it (GIMP 367 MB against the package's 24), graphics
need a driver farm of their own that has no answer for NVIDIA yet, and
nothing of it lives in `/Applications`. ewe *is* an Arch system: the
system's own package is the fastest thing that can be delivered.

## An app from Arch's repositories

```text
eep install gimp            (Komble's Install; or a GIMP card dropped into /Applications)
  pacman -Sp                what it takes: the package and the libraries that
                            are not here — from this computer's own package
                            lists, which eep never refreshes. No root.
  eep downloads             the package files, 5 at once, saying how far it is
                            (activity.json), stopping when asked; a mirror
                            that moved on is followed by the next one and by
                            Arch's archive. No root.
  pkexec eep-helper         the one root step; polkit asks for a password.
    install …               1. pacman installs the LIBRARIES (as dependencies)
                            2. pacman fetches and checks gimp's own package
                            3. that package is unpacked into
                               /Applications/GIMP.eep/
                            4. a tiny pacman package, eep-gimp, is built and
                               installed: nothing in it but links from
                               /usr/… into the folder
```

**The twin package is what makes the app native.** `eep-gimp` holds a
symlink for every file of the app (`/usr/bin/gimp` → the folder) and
depends on gimp's libraries. So the app starts like any other — no sandbox,
the system's drivers, D-Bus, polkit, file types — and pacman does what it
is good at: its hooks run (icon cache, launcher database, settings
schemas), the libraries can't be taken for orphans, and
`pacman -Rns eep-gimp` takes the links and the libraries nothing else
needs.

**No partial upgrades**, by construction: the helper never runs
`pacman -Sy`; an app is installed from the package lists the system was
last upgraded with; a system that is behind its own lists is upgraded
first. After every system upgrade a pacman hook starts
`eep-refresh.service`: each app folder whose package has a newer version is
unpacked anew and its twin rebuilt, so apps move with the libraries they
were built for. `eep updates` never lists such an app: its updates are the
system's.

**Removing it** (`eep remove gimp`, Komble's Uninstall): the helper removes
`eep-gimp` — links, and libraries nothing else needs — and deletes the
folder. Apps that pacman itself installed are not eep's to remove: their
card's Trash hides them, as before.

## An AppImage

`eep install zen-browser`, or the file dragged into `/Applications`: eep
downloads it (the index has GitHub's sha256), unpacks it **as the user** —
an AppImage is a program from the internet and is never run as root — and
the helper copies the unpacked tree into `/Applications/<Name>.eep/app/`
(plain files, folders and links only; root's; no setuid bits), writes its
launcher entry itself, and installs a twin package that owns that entry.
Updates come from the index (the builder asks GitHub once a day, for
everybody); a card or file for an app the index lists is installed as the
index has it today.

## The root step, and what guards it

`/usr/lib/eep/eep-helper` (`crates/eep-helper`: one small file, no network
code) is the only part of eep that runs as root for a user. polkit
authorises the program and its first argument
(`packaging/io.github.prj786.eep.policy`): `install`, `adopt` and `remove`
each ask for an administrator's password, kept a few minutes. `refresh`
is the system's own (the service after an upgrade).

What the helper keeps to, whoever asks:

- a package is a plain name (`a-z 0-9 @ . _ + -`): no options, no paths,
  no files. A user's file is never handed to `pacman -U` — the only
  packages installed that way are the twins the helper built itself;
- the app, and everything that comes with it, only from the repositories
  `/etc/eep/config.toml` allows (`pacman_repos`);
- everything a user hands over is taken for hostile — the folder of
  downloaded packages, the unpacked AppImage, the card: only regular files
  of the caller's own, never through a link, never a pipe to wait on,
  never more bytes than expected; what lands in pacman's cache or in
  `/Applications` is root's and closed, whatever the caller's umask;
- downloaded packages are only copied into pacman's cache: pacman checks
  every checksum and signature itself, and the app is unpacked from the
  file pacman checked. *The bytes can come from anywhere; the engine checks
  them* — as for a patched piece handed to Nix;
- **a folder in `/Applications` is an app only when root owns it.**
  Anyone may drop a file there (the folder is like `/tmp`: sticky); a
  dropped file is a request to install, never a program to run.

A person who closes the password dialog said no: that request is held, and
the watcher does not ask again by itself — a click, `eep add` or
`eep install` does. The same when pacman said no after the password.

## What the builder does (`eep-build index`)

| source | asks | reads | for |
|---|---|---|---|
| `nix` | one Nix evaluation of the release | narinfos, `.ls` listings, bytes out of NARs | store paths, closures, entry, icon |
| `arch` | the repositories' package lists (one mirror) | each package file, once per version | version, description, launcher entry, icon |
| `appimage` | GitHub: `releases/latest` per repository | each file, once per release, unpacked in a sandbox | url, sha256, size, icon |

The index is named after the nixpkgs release of its Nix apps; the apps of
the other sources are as their own places have them on the day, and the
same release is republished when they move. GitHub not answering fails the
build — yesterday's index stays — rather than publishing a hundred apps as
gone.

**Two indexes, one pointer.** `channels/<channel>.json` names both: `index`
is the Nix apps alone in the format an eep older than 0.5 reads
(`index.v0.json.zst`), `full` is the whole index (format 1). An older eep
goes on working with the apps it understands.

**An app that changed its source.** Firefox was a Nix app in 0.4's catalog
and is Arch's package now. A card and an index entry that share an id but
not a source are two different apps: the Nix Firefox keeps working, gets no
more updates (`eep updates` lists it under `moved`), and is never moved
behind anybody's back.

## What a store needs to know

`eep available` says `source` for every app, `installed` (and `"by":
"pacman"` when pacman itself has the package, not eep) and `update`.
`eep install <id>` / `eep remove <id>` take the index's id for all three;
`eep add <file>` takes an `.AppImage` or a card. eep asks for the password
itself (polkit): a store never wraps it. `pacman.behind` in `eep doctor`
says the system has to be updated before an app of Arch's can be installed.
