#!/usr/bin/env bash
# eep's three sources for real, with nothing of this computer changed.
#
#   test/sandbox.sh [script]      (default: sources.sh)
#
# Where test/run.sh needs podman, this needs only what an ewe machine has:
# bubblewrap, pacman, nix (for the one evaluation of the test catalog), jq.
#
# It makes a throwaway Arch system in a folder — pacman installs `base`,
# nix and jq there, from this computer's package cache where that has the
# files — and enters it with bubblewrap as its root. Inside, eep runs as
# root of that system: eep-helper needs no polkit, pacman installs into the
# folder, apps land in the folder's own /Applications, Nix (single-user) in
# its own empty /nix, and HOME is its /root. This computer's packages, its
# Nix store and its /Applications are never touched.
#
#   EEP_TEST_FRESH=1   start from a new system (otherwise it is kept in
#                      ~/.cache/eep-test, so the first run is the slow one)
#   EEP_TEST_ROOT=…    where that system lives (a real disk, not /tmp)
#   EEP_TEST_SERVER=0  no index and no server (a script that needs neither:
#                      archives.sh)
#   EEP_TEST_FILES=…   a folder of this computer's, read-only at /files
#                      inside (archives.sh: real archives to make apps of)
set -euo pipefail
cd "$(dirname "$0")/.."
script="${1:-sources.sh}"
port="${EEP_TEST_PORT:-8787}"
base="${EEP_TEST_ROOT:-${XDG_CACHE_HOME:-$HOME/.cache}/eep-test}"
root="$base/root"
dist="$base/dist"

if [[ "${EEP_TEST_FRESH:-0}" == 1 && -d "$base" ]]; then
  chmod -R u+rwX "$base" 2>/dev/null || true
  rm -rf "$base"
fi
cargo build --release -q

# This user as root of a namespace of its own: enough for pacman to
# install into a folder this user owns.
as_root() { bwrap --unshare-user --uid 0 --gid 0 --cap-add ALL --bind / / --dev-bind /dev /dev --proc /proc "$@"; }

if [[ ! -e "$root/.ready" ]]; then
  echo "sandbox: making a throwaway Arch system in $root" >&2
  mkdir -p "$root"/{var/lib/pacman/sync,var/cache/pacman/pkg,etc/pacman.d/gnupg}
  # this computer's package lists: what its package cache matches
  cp /var/lib/pacman/sync/*.db "$root/var/lib/pacman/sync/"
  cp /etc/pacman.d/mirrorlist "$root/etc/pacman.d/"
  for f in pubring.gpg trustdb.gpg gpg.conf; do
    cp "/etc/pacman.d/gnupg/$f" "$root/etc/pacman.d/gnupg/" 2>/dev/null || true
  done
  # one user id in here: pacman can't switch to its download user, and
  # only the official repositories are needed
  awk '/^\[options\]/ { print; print "DisableSandbox"; next }
       /^DownloadUser/ { next }
       /^\[ewe\]/ { skip = 1 } /^\[/ && !/^\[ewe\]/ { skip = 0 }
       !skip' /etc/pacman.conf > "$root/etc/pacman.conf"
  as_root pacman -r "$root" -b "$root/var/lib/pacman" --config "$root/etc/pacman.conf" \
    --gpgdir "$root/etc/pacman.d/gnupg" \
    --cachedir "$root/var/cache/pacman/pkg" --cachedir /var/cache/pacman/pkg \
    -S --noconfirm --needed base nix jq zstd desktop-file-utils >&2
  # an empty package cache: what eep installs, eep has to download
  rm -rf "$root/var/cache/pacman/pkg" && mkdir -p "$root/var/cache/pacman/pkg"
  # (the certificates come from this computer: the hook that would make
  # the new system's own can't run in here)
  mkdir -p "$root"/{eep,test,dist,nix,root,var/lib/eep,etc/eep}
  touch "$root/.ready"
fi

# what the eep package makes on a real system (packaging/eep.tmpfiles)
mkdir -p "$root/Applications" "$root/var/lib/eep/twins"
chmod 1777 "$root/Applications"
chmod 700 "$root/var/lib/eep/twins"

# The test's own server: an index of test/catalog.toml, its cards, a pointer.
if [[ "${EEP_TEST_SERVER:-1}" == 0 ]]; then
  release=none
  mkdir -p "$dist"
else
release="${EEP_TEST_RELEASE:-$(target/release/eep-build releases --count 1 | jq -r '.releases[-1].release')}"
build() {
  local out
  out="$(GITHUB_TOKEN="${GITHUB_TOKEN:-$(gh auth token 2>/dev/null || true)}" \
    target/release/eep-build "$@")"
  jq -e '.ok == true' >/dev/null <<<"$out" || { echo "eep-build $1 failed: $out" >&2; exit 1; }
}
build index --release "$release" --catalog test/catalog.toml --dist "$dist"
build cards --release "$release" --dist "$dist"
build publish --release "$release" --dist "$dist"

python3 -m http.server -d "$dist" "$port" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null || true' EXIT
fi
files="${EEP_TEST_FILES:-$PWD/test/files}"
mkdir -p "$files"

# (root's capabilities, within this namespace: Nix moves read-only folders)
bwrap --unshare-user --uid 0 --gid 0 --cap-add ALL --unshare-pid --unshare-ipc --die-with-parent \
  --bind "$root" / --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
  --ro-bind /etc/resolv.conf /etc/resolv.conf \
  --ro-bind "$(realpath /etc/ssl/certs/ca-certificates.crt)" /ca.pem \
  --ro-bind "$PWD/target/release" /eep --ro-bind "$PWD/test" /test --ro-bind "$dist" /dist \
  --ro-bind "$files" /files \
  --clearenv --setenv HOME /root --setenv PATH /eep:/usr/bin --setenv LANG C.UTF-8 \
  --setenv EEP_SERVER "http://127.0.0.1:$port" --setenv EEP_HELPER /eep/eep-helper \
  --setenv EEP_RELEASE "$release" \
  --setenv NIX_REMOTE local --setenv NIX_SSL_CERT_FILE /ca.pem --setenv SSL_CERT_FILE /ca.pem \
  --setenv NIX_CONFIG $'build-users-group =\nsandbox = false\nexperimental-features = nix-command' \
  --chdir /root bash "/test/$script"
