#!/usr/bin/env bash
# packaging/eep-refresh.path and .service under a real systemd: many cards
# written at once must not stop the path unit (0.6.0: 27 cards at the first
# login ran into systemd's start limit, and it was dead until the next boot).
#
#   sudo test/refresh-path.sh     the system's manager, as eep has it (CI)
#   test/refresh-path.sh          your own user manager
#
# The units run under a name of their own, look at a temporary folder and only
# write a line down; /Applications and the real units are never touched.
# EEP_UNITS=<dir> tests another copy of the two units.
set -u
cd "$(dirname "$0")/.." || exit 1
UNITS="${EEP_UNITS:-packaging}"
if [ "$(id -u)" = 0 ]; then SC=(systemctl); DIR=/run/systemd/system
else SC=(systemctl --user); DIR="${XDG_RUNTIME_DIR:?no session}/systemd/user"; fi
"${SC[@]}" show -p Version >/dev/null 2>&1 || { echo "skip  no systemd here"; exit 0; }

N="eep-test-refresh-$$"
T="$(mktemp -d)"; mkdir "$T/apps" "$T/log"; : > "$T/log/runs"
fail=0
ok() { echo "ok    $*"; }
no() { echo "FAIL  $*"; fail=1; }
cleanup() {
  "${SC[@]}" stop "$N.path" "$N.service" 2>/dev/null
  rm -f "$DIR/$N.path" "$DIR/$N.service"
  "${SC[@]}" daemon-reload
  "${SC[@]}" reset-failed "$N.path" "$N.service" 2>/dev/null
  rm -rf "$T"
}
trap cleanup EXIT

mkdir -p "$DIR"
sed "s|^PathChanged=.*|PathChanged=$T/apps|" "$UNITS/eep-refresh.path" > "$DIR/$N.path"
sed "s|^ExecStart=.*|ExecStart=/bin/sh -c 'echo run >> $T/log/runs'|" "$UNITS/eep-refresh.service" > "$DIR/$N.service"
"${SC[@]}" daemon-reload
"${SC[@]}" start "$N.path" || { no "the path unit does not start"; exit 1; }
runs() { wc -l < "$T/log/runs"; }
state() { "${SC[@]}" show "$N.path" -p ActiveState -p Result | tr '\n' ' '; }

# the first login: a card for every app on the computer
for i in $(seq 1 27); do : > "$T/apps/App $i.eep"; sleep 0.1; done
sleep 3
case "$(state)" in *ActiveState=active*) ok "27 cards at once: still looking" ;; *) no "27 cards at once: $(state)" ;; esac
n="$(runs)"
[ "$n" -ge 1 ] && [ "$n" -le 4 ] && ok "…looked at in $n goes, not 27" || no "…looked at in $n goes"

# and afterwards: a folder deleted by hand is noticed
rm "$T/apps/App 7.eep"; sleep 4
[ "$(runs)" -gt "$n" ] && ok "a change after that is noticed" || no "a change after that is not noticed: $(state)"
exit $fail
