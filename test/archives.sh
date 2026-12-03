#!/usr/bin/env bash
# Inside test/sandbox.sh (EEP_TEST_SERVER=0): apps made from archives, for
# real — sealed into /Applications by eep's helper, with their twin
# package, or kept for this user (JetBrains Toolbox). Real archives in
# EEP_TEST_FILES (Antigravity.tar.gz, jetbrains-toolbox-*.tar.gz) are tried
# too when they are there.
. /test/lib.sh
eep() { /eep/eep "$@"; }
apps=/Applications
work=/root/work

# what an earlier run left
for t in $(pacman -Qq | grep '^eep-' || true); do pacman -Rns --noconfirm "$t" >/dev/null 2>&1 || true; done
find "$apps" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
rm -rf ~/.local ~/.cache ~/.config/eep ~/.config/autostart "$work"
mkdir -p "$work/src"

# a small app: its programs and an icon, no launcher entry of its own
mkapp() { # mkapp <folder> <program>…
  local d="$work/src/$1"; shift
  mkdir -p "$d/bin"
  for prog in "$@"; do
    printf '#!/bin/sh\necho "%s $*"\n' "$prog" >"$d/$prog"
    chmod 755 "$d/$prog"
  done
  printf '<svg xmlns="http://www.w3.org/2000/svg"/>' >"$d/hello.svg"
}
pack() { (cd "$work/src" && bsdtar -a -cf "../$2" "$1"); }

# ── an archive becomes an app ────────────────────────────────────────────
mkapp hello-1.2.0 bin/hello
pack hello-1.2.0 hello-1.2.0.tar.gz
r="$(eep add "$work/hello-1.2.0.tar.gz")"
check "an archive becomes an app" \
  '.ok and .id == "hello" and .name == "Hello" and .version == "1.2.0" and .bundle and .archive == "hello-1.2.0.tar.gz"' "$r"
hello="$apps/Hello.eep"
[[ -f "$hello/card.toml" && -x "$hello/app/AppRun" && -x "$hello/app/bin/hello" ]]
grep -q '^archive = "hello-1.2.0.tar.gz"' "$hello/card.toml"
grep -q '^source = "appimage"' "$hello/card.toml"
[[ "$(stat -c %U "$hello/app/bin/hello")" == root ]]
pacman -Q eep-hello >/dev/null
entry="$(find /usr/share/applications -lname "$hello/*" | head -1)"
[[ -n "$entry" ]]
grep -q '^Exec=/usr/bin/eep run hello' "$entry"
grep -q "^Icon=$hello/app/hello.svg" "$entry"
echo "ok   its folder is root's, its entry and icon are in the system"; pass=$((pass + 1))
[[ "$(eep run hello one two)" == "bin/hello one two" ]]
echo "ok   it starts"; pass=$((pass + 1))
check "it is ready" '.ready and .source == "appimage"' "$(eep card "$hello")"
[[ ! -e "$work/hello-1.2.0.tar.gz" ]]
find ~/.local/share/Trash/files -name 'hello-1.2.0.tar.gz' | grep -q .
echo "ok   the archive went to the Trash"; pass=$((pass + 1))

# a newer archive of the same app: the same folder, the new version
mkapp hello-1.3.0 bin/hello
pack hello-1.3.0 hello-1.3.0.tar.gz
check "a newer archive updates it" '.ok and .id == "hello" and .version == "1.3.0"' \
  "$(eep add "$work/hello-1.3.0.tar.gz")"
grep -q '^version = "1.3.0"' "$hello/card.toml"
[[ "$(find "$apps" -maxdepth 1 -iname '*hello*' | wc -l)" == 1 ]]
check "removed like any app" '.ok' "$(eep remove hello)"
[[ ! -e "$hello" ]]
! pacman -Q eep-hello >/dev/null 2>&1

# ── several programs: the person says which ──────────────────────────────
mkapp tools-1.0 alpha beta
pack tools-1.0 tools-1.0.tar.xz
r="$(eep add "$work/tools-1.0.tar.xz")"
check "several programs: eep asks" '.ok == false and .choose == ["alpha", "beta"]' "$r"
[[ -f "$work/tools-1.0.tar.xz" && ! -e "$apps/Tools.eep" ]]
check "a program from outside the archive is refused" '.ok == false' \
  "$(eep add "$work/tools-1.0.tar.xz" --program ../../../bin/sh)"
check "the one the person chose" '.ok and .id == "tools"' \
  "$(eep add "$work/tools-1.0.tar.xz" --program beta)"
[[ "$(eep run tools x)" == "beta x" ]]
eep remove tools >/dev/null

# ── what is no app ───────────────────────────────────────────────────────
mkdir -p "$work/src/photos" && echo x >"$work/src/photos/a.jpg"
pack photos photos.zip
check "photos are no app" '.ok == false and (.error | contains("No app inside photos.zip"))' \
  "$(eep add "$work/photos.zip")"
[[ -f "$work/photos.zip" ]]
mkdir -p "$work/src/driver" && printf '#!/bin/sh\n' >"$work/src/driver/install.sh"
chmod 755 "$work/src/driver/install.sh"
pack driver driver.tar.gz
check "an installer is no app" '.ok == false and (.error | contains("installer (install.sh)"))' \
  "$(eep add "$work/driver.tar.gz")"

# ── dropped into /Applications ───────────────────────────────────────────
pack hello-1.2.0 hello-1.2.0.tar.gz
cp "$work/hello-1.2.0.tar.gz" "$apps/"
touch -d '1 minute ago' "$apps/hello-1.2.0.tar.gz"
check "a dropped archive: the watcher's pass" '.ok' "$(eep repair)"
[[ -f "$hello/card.toml" && ! -e "$apps/hello-1.2.0.tar.gz" ]]
echo "ok   a dropped archive became its app"; pass=$((pass + 1))
eep remove hello >/dev/null

# ── a real Electron app, on a bare system ────────────────────────────────
if [[ -f /files/Antigravity.tar.gz ]]; then
  cp /files/Antigravity.tar.gz "$work/"
  r="$(eep add "$work/Antigravity.tar.gz")"
  check "electron: the libraries it lacks, and their packages" \
    '.ok == false and (.missing | length) > 0 and (.packages | index("gtk3")) != null and (.packages | index("nss")) != null' "$r"
  [[ -f "$work/Antigravity.tar.gz" ]]
  echo "     (missing: $(jq -c .missing <<<"$r"); packages: $(jq -c .packages <<<"$r"))"
  for _ in 1 2 3; do
    pkgs="$(jq -r '.packages[]?' <<<"$r")"
    [[ -z "$pkgs" ]] && break
    # shellcheck disable=SC2086
    pacman -S --noconfirm --needed --asdeps $pkgs >/dev/null
    r="$(eep add "$work/Antigravity.tar.gz")"
    jq -e '.ok' >/dev/null <<<"$r" && break
  done
  check "electron: made, once its packages are here" \
    '.ok and .id == "antigravity" and .name == "Antigravity" and .version == "2.37.0" and .how == "electron"' "$r"
  ag="$apps/Antigravity.eep"
  [[ -x "$ag/app/AppRun" && -x "$ag/app/antigravity" && -f "$ag/app/.eep-icon.png" ]]
  entry="$(find /usr/share/applications -lname "$ag/*" | head -1)"
  grep -q '^StartupWMClass=antigravity' "$entry"
  grep -q "^Icon=$ag/app/.eep-icon.png" "$entry"
  grep -q '^icon_type = "image/png"' "$ag/card.toml"
  echo "ok   electron: its window name, its own icon, in the card too"; pass=$((pass + 1))
  check "electron: removed" '.ok' "$(eep remove antigravity)"
  [[ ! -e "$ag" ]]
fi

# ── JetBrains Toolbox: it keeps itself, so it stays the user's ───────────
tb="$(find /files -maxdepth 1 -name 'jetbrains-toolbox-*.tar.gz' | head -1)"
if [[ -n "$tb" ]]; then
  cp "$tb" "$work/"
  r="$(eep add "$work/$(basename "$tb")")"
  check "toolbox: made, for this user" \
    '.ok and .id == "jetbrains-toolbox" and .bundle == false and .how == "toolbox"' "$r"
  card="$(jq -r .card <<<"$r")"
  [[ -f "$card" && ! -d "$card" ]]
  out="$(sed -n 's/^out = "\(.*\)"/\1/p' "$card")"
  tree=~/.local/share/eep/"$out"
  [[ -x "$tree/AppRun" && -x "$tree/bin/jetbrains-toolbox" && -w "$tree/bin" ]]
  ! pacman -Q eep-jetbrains-toolbox >/dev/null 2>&1
  launcher=~/.local/share/applications/jetbrains-toolbox.desktop
  grep -q '^X-Eep-Id=jetbrains-toolbox' "$launcher"
  echo "ok   toolbox: its folder is the user's (it updates itself), no password"; pass=$((pass + 1))
  check "toolbox: ready" '.ready' "$(eep card "$card")"
  # its first start writes its own entry over eep's: still one app, one card
  printf '[Desktop Entry]\nType=Application\nName=JetBrains Toolbox\nExec=%s/bin/jetbrains-toolbox %%u\n' "$tree" >"$launcher"
  mkdir -p ~/.config/autostart && cp "$launcher" ~/.config/autostart/
  check "toolbox: its own entry is no second app" '.ok' "$(eep repair)"
  [[ "$(grep -l 'jetbrains-toolbox' "$apps"/*.eep 2>/dev/null | wc -l)" == 1 ]]
  # the card goes: so do its entries
  rm "$card"
  check "toolbox: removed with its card" '.ok' "$(eep repair)"
  [[ ! -e "$launcher" && ! -e ~/.config/autostart/jetbrains-toolbox.desktop ]]
  echo "ok   toolbox: its own entries went with it"; pass=$((pass + 1))
fi

echo "all $pass checks passed"
