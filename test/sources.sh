#!/usr/bin/env bash
# Inside test/sandbox.sh: an app of every source installs, runs natively and
# leaves, for real — pacman and the twin package, an AppImage, the Nix cache.
. /test/lib.sh
eep() { /eep/eep "$@"; }
helper() { /eep/eep-helper "$@"; }
apps=/Applications
gal="$apps/Galculator.eep"
fly="$apps/Flycast.eep"

# what an earlier run left
pacman -Rns --noconfirm eep-galculator eep-flycast >/dev/null 2>&1 || true
pacman -Rns --noconfirm galculator >/dev/null 2>&1 || true
find "$apps" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
rm -rf ~/.local ~/.cache ~/.config/eep
# an empty package cache: what eep installs, eep has to download
find /var/cache/pacman/pkg -mindepth 1 -delete

check "the index" '.ok' "$(eep index update)"
check "three sources on offer" '[.apps[].source] | unique == ["appimage", "arch", "nix"]' "$(eep available)"
check "the system folder, pacman ready" \
  '.apps_dir == "/Applications" and .pacman.ready and .pacman.behind == 0' "$(eep doctor)"

# ── an app of Arch's repositories ────────────────────────────────────────
check "arch: what it takes, asked with no root" \
  '.download_now > 0 and .pieces_now >= 1 and .installed == null' "$(eep info galculator)"
check "arch: installed" '.ok' "$(eep install galculator)"
# the app lives in /Applications; /usr has links; the libraries are pacman's
[[ -f "$gal/card.toml" && -x "$gal/usr/bin/galculator" ]]
[[ "$(readlink /usr/bin/galculator)" == "$gal/usr/bin/galculator" ]]
[[ "$(readlink /usr/share/applications/galculator.desktop)" == "$gal/usr/share/applications/galculator.desktop" ]]
pacman -Q eep-galculator >/dev/null
! pacman -Q galculator >/dev/null 2>&1
pacman -Qi eep-galculator | grep -q '^Packager *: eep'
pacman -Qi eep-galculator | grep '^Depends On' | grep -q gtk3
[[ "$(pacman -Qi gtk3 | sed -n 's/^Install Reason *: //p')" == *dependency* ]]
# it starts as any program does: every library it needs is found
! ldd /usr/bin/galculator | grep -q 'not found'
echo "ok   arch: files in /Applications, links in /usr, libraries by pacman"; pass=$((pass + 1))
check "arch: its card says so" '.ready and .source == "arch" and .bundle' "$(eep card "$gal")"
check "arch: listed as an eep app" \
  '[.apps[] | select(.id == "galculator")] | length == 1 and .[0].bundle' "$(eep list)"
check "arch: the store sees it installed, by eep" \
  '.apps[] | select(.id == "galculator") | .installed != null and .by != "pacman" and .update == false' "$(eep available)"
check "arch: asking again changes nothing" '.ok' "$(eep install galculator)"
# its launcher entry is the bundle's: no second, "found" card for it
check "arch: a pass after" '.ok' "$(eep repair)"
[[ "$(find "$apps" -maxdepth 1 -iname '*galculator*' | wc -l)" == 1 ]]

# after a system upgrade the folder follows its package: an older folder is made anew
sed -i 's/^version = .*/version = "0.old-1"/' "$gal/card.toml"
check "arch: refreshed after an upgrade" '.ok and (.refreshed | index("galculator")) != null and .failed == []' "$(helper refresh)"
! grep -q '0.old' "$gal/card.toml"
[[ "$(readlink /usr/bin/galculator)" == "$gal/usr/bin/galculator" && -x "$gal/usr/bin/galculator" ]]

check "arch: removed" '.ok' "$(eep remove galculator)"
[[ ! -e "$gal" && ! -e /usr/bin/galculator && ! -L /usr/bin/galculator ]]
! pacman -Q eep-galculator >/dev/null 2>&1
! pacman -Q gtk3 >/dev/null 2>&1
echo "ok   arch: the folder, the links and the libraries nothing else needs are gone"; pass=$((pass + 1))

# pacman checks the bytes eep hands it: a damaged file in its cache never becomes an app
pkg="$(ls /var/cache/pacman/pkg/galculator-*.pkg.tar.zst | head -1)"
printf 'eep' | dd of="$pkg" bs=1 seek=4096 conv=notrunc status=none
check "arch: a damaged package is refused" '.ok == false' "$(eep install galculator)"
[[ ! -e "$gal" ]]
! pacman -Q eep-galculator >/dev/null 2>&1
rm -f "$pkg" "$pkg.sig"

# a card from the website, dropped into /Applications: the same install
cp "/dist/$EEP_RELEASE/cards/Galculator.eep" "$gal"
check "arch: a dropped card says what it takes" '.installable and (.ready | not)' "$(eep card "$gal")"
check "arch: a dropped card installs" '.ok' "$(eep add "$gal")"
[[ -d "$gal" && -x "$gal/usr/bin/galculator" ]]
pacman -Q eep-galculator >/dev/null
check "arch: removed again" '.ok' "$(eep remove galculator)"
[[ ! -e "$gal" ]]

# ── an AppImage ──────────────────────────────────────────────────────────
check "appimage: installed as the index has it" '.ok' "$(eep install flycast)"
[[ -f "$fly/card.toml" && ( -x "$fly/app/AppRun" || -x "$fly/app/app.AppImage" ) ]]
pacman -Q eep-flycast >/dev/null
entry="$(find /usr/share/applications -lname "$fly/*" | head -1)"
[[ -n "$entry" ]] && grep -q '^Exec=/usr/bin/eep run flycast' "$entry"
grep -q '^sha256 = ' "$fly/card.toml"
check "appimage: ready" '.ready and .source == "appimage"' "$(eep card "$fly")"
check "appimage: nothing newer" '.ok and .count == 0' "$(eep updates)"
check "appimage: the store sees it installed" \
  '.apps[] | select(.id == "flycast") | .installed != null and .update == false' "$(eep available)"
check "appimage: removed" '.ok' "$(eep remove flycast)"
[[ ! -e "$fly" && -z "$(find /usr/share/applications -lname "$fly/*")" ]]
! pacman -Q eep-flycast >/dev/null 2>&1

# the file itself, dragged into /Applications: the same app
url="$(jq -r '.apps.flycast.url' "/dist/$EEP_RELEASE/index.json")"
curl -sfL -o "$apps/Flycast-download.AppImage" "$url"
check "appimage: a dropped file installs" '.ok' "$(eep add "$apps/Flycast-download.AppImage")"
[[ ! -e "$apps/Flycast-download.AppImage" ]]
dropped="$(grep -ls 'source = "appimage"' "$apps"/*.eep/card.toml | head -1)"
[[ -n "$dropped" && -x "$(dirname "$dropped")/app/AppRun" ]]
id="$(sed -n 's/^id = "\(.*\)"/\1/p' "$dropped")"
check "appimage: and leaves like any other" '.ok' "$(eep remove "$id")"
[[ ! -e "$(dirname "$dropped")" ]]

# ── an app of the Nix cache ──────────────────────────────────────────────
r="$(eep install ripgrep)"
check "nix: installed from the cache" \
  '.ok and (.out | startswith("/nix/store/")) and .pieces_new > 0' "$r"
~/.local/share/eep/bin/rg --version | grep -q ripgrep
check "nix: removed" '.ok' "$(eep remove ripgrep)"
check "nix: its disk is given back" '.ok and .nix_error == null and .freed > 0' "$(eep gc)"

echo "all $pass checks passed"
