#!/usr/bin/env bash
# bana updating itself, for real: a release's daemon under the machine's own service manager
# (launchd on a Mac, systemd's user manager on Linux) finds a newer release and installs it, stays
# on it after one that does not start, and leaves a release alone that you went back from.
#
#   BANA_E2E=1 tests/self-upgrade.sh     (it installs the daemon's service for a minute: for CI)
#
# Two releases, 8.0.0 and 8.0.1, are packed from this checkout, and 8.0.2 with a daemon that
# exits; a curl on PATH serves them as https://releases.test/bana/releases. gh, act and docker are
# stand-ins. With no systemd user manager (a container), a systemctl here starts the unit and
# kills its process group when it stops, as launchd does.
#
# It builds in manager/target (CARGO_TARGET_DIR elsewhere): bana-manager there is 8.0.1's after.
set -euo pipefail

[[ ${BANA_E2E:-} == 1 ]] || { echo "tests/self-upgrade.sh installs bana's service: BANA_E2E=1 runs it"; exit 0; }
root=$(cd "$(dirname "$0")/.." && pwd)
T=$(cd "$(mktemp -d)" && pwd -P)
port=8479 n=0 fails=0
R=https://releases.test/bana/releases
export BANA_HOME=$T/bana PATH=$T/bin:$PATH
unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_BIN_HOME BANA_DAEMON_BIN BANA_RELEASES INVOCATION_ID
mkdir -p "$T/bin" "$T/releases"
p=$T/p b=$T/b

check() { # NAME COMMAND...: passes when COMMAND succeeds
  local name=$1
  shift
  n=$((n + 1))
  if "$@"; then echo "ok   $name"; else echo "FAIL $name"; fails=$((fails + 1)); fi
}
same() { [[ $1 == "$2" ]] || { printf '  want: %s\n  got:  %s\n' "$2" "$1" >&2; return 1; }; }
has() { [[ $1 == *"$2"* ]] || { printf '  no: %s\n  in: %s\n' "$2" "$1" >&2; return 1; }; }
health() { curl -fsS --noproxy '*' --max-time 3 "http://127.0.0.1:$port/ci/v1/health" 2>/dev/null || true; }
field() { health | sed -n "s/.*\"$1\":\"\{0,1\}\([^\",}]*\).*/\1/p"; } # KEY
await() { # SECONDS KEY TEXT: until the health's KEY has TEXT
  local k
  for ((k = 0; k < $1 * 2; k++)); do
    [[ $(field "$2") != *"$3"* ]] || return 0
    sleep 0.5
  done
  echo "  $2 is '$(field "$2")' after $1 s, not '$3'" >&2
  sed 's/^/  | /' "$BANA_HOME/upgrade.log" 2>/dev/null >&2 || true
  return 1
}

# ---- the tools on PATH -----------------------------------------------------------------------
tool() { cat >"$T/bin/$1" && chmod +x "$T/bin/$1"; } # NAME < SCRIPT
real=$(command -v curl)
tool curl <<SH
#!/bin/bash
url=\${*: -1} out=/dev/stdout
case \$url in "$R"/*) ;; *) exec "$real" "\$@" ;; esac
while ((\$#)); do [[ \$1 != -o ]] || out=\$2; shift; done
case \$url in
*/latest) printf '%s/tag/%s' "$R" "\$(cat "$T/releases/latest")" ;;
*) cat "$T/releases/\${url#"$R/download/"}" >"\$out" ;;
esac
SH
tool gh <<'SH'
#!/bin/sh
case "$1 $2" in
'api user') echo me ;;
'auth token') exit 1 ;;
'release create') echo '--verify-tag --latest' ;;
esac
SH
tool act <<'SH'
#!/bin/sh
echo 'act version 0.0.0'
SH
tool docker <<'SH'
#!/bin/sh
exit 0
SH

# ---- the service manager, and what the daemon's environment gets from it ------------------------
serve=("BANA_RELEASES=$R" BANA_UPGRADE_EVERY=2 BANA_DAEMON_STEP=0.2)
if [[ $(uname -s) == Darwin ]]; then
  manager=launchd
  export HOME=$T/home
  mkdir -p "$HOME"
  for v in "${serve[@]}"; do launchctl setenv "${v%%=*}" "${v#*=}"; done
elif command systemctl --user show-environment >/dev/null 2>&1; then
  # Its user manager reads units from the real home.
  manager=systemd
  [[ ! -e $HOME/.config/systemd/user/bana.service ]] || { echo "bana's service is installed here: not over it" >&2; exit 1; }
  systemctl --user set-environment "${serve[@]}"
else
  manager='a stand-in for systemd'
  export HOME=$T/home USER=${USER:-$(id -un)}
  mkdir -p "$HOME"
  printf '%s\n' "${serve[@]}" >"$T/serve"
  tool systemctl <<SH
#!/bin/bash
unit=\$HOME/.config/systemd/user/bana.service
up() { [[ -f $T/pid ]] && kill -0 "\$(cat "$T/pid")" 2>/dev/null; }
stop() {
  up || return 0
  p=\$(cat "$T/pid") && kill -TERM "\$p"
  while kill -0 "\$p" 2>/dev/null; do sleep 0.1; done
  kill -KILL -- "-\$p" 2>/dev/null
  rm -f "$T/pid"
}
start() {
  exec=\$(sed -n 's/^ExecStart=//p' "\$unit")
  env=\$(sed -n 's/^Environment=//p' "\$unit" | tr '\n' ' ')
  eval "setsid env \$(tr '\n' ' ' <"$T/serve") \$env sh -c 'echo \\\$\\\$ >$T/pid; exec \"\\\$@\"' sh \$exec" >>"$T/daemon.log" 2>&1 </dev/null &
  sleep 0.3
}
case "\$*" in
*is-active*) up ;;
*'enable --now'*) up || start ;;
*restart*) stop; start ;;
*'disable --now'*) stop ;;
esac
SH
fi
cleanup() {
  set +e
  "$b/bana" daemon uninstall --purge >/dev/null 2>&1
  case $manager in
  launchd) for v in "${serve[@]}"; do launchctl unsetenv "${v%%=*}"; done ;;
  systemd) for v in "${serve[@]}"; do systemctl --user unset-environment "${v%%=*}"; done ;;
  esac
  rm -rf "$T"
}
trap cleanup EXIT

# ---- the releases ------------------------------------------------------------------------------
case $(uname -s)-$(uname -m) in
Darwin-arm64) plat=macos-arm64 ;; Darwin-*) plat=macos-x64 ;; *-aarch64) plat=linux-arm64 ;; *) plat=linux-x64 ;;
esac
target=${CARGO_TARGET_DIR:-$root/manager/target}
release() { # VERSION [MANAGER]: packed as .github/release.sh does; MANAGER, else built
  local c=$T/src d=$T/releases/v$1
  rm -rf "$c" && mkdir -p "$c/manager" "$d"
  cp -R "$root/bin" "$root/lib" "$root/.github" "$root/LICENSE" "$root/README.md" "$c/"
  cp -R "$root/manager/src" "$root/manager/tests" "$root/manager"/Cargo.* "$c/manager/"
  bash "$c/.github/release.sh" bump "$1" >/dev/null
  if [[ -z ${2:-} ]]; then
    cargo build -q --locked --manifest-path "$c/manager/Cargo.toml" --target-dir "$target"
    cp "$target/debug/bana-manager" "$T/manager"
  else
    cp "$2" "$T/manager"
  fi
  GITHUB_SHA=0123456789abcdef0123456789abcdef01234567 bash "$c/.github/release.sh" pack "$T/manager" "$1" "$plat" "$d" >/dev/null
  bash "$c/.github/release.sh" dist "$d" "$1" >/dev/null
}
release 8.0.0
release 8.0.1
tool bad <<'SH'
#!/bin/sh
[ "$1" != version ] || { echo 8.0.2; exit 0; }
echo "this one does not start" >&2
exit 1
SH
release 8.0.2 "$T/bin/bad"
echo v8.0.0 >"$T/releases/latest"

# ---- a release's daemon, and the next release --------------------------------------------------
echo "The service manager: $manager"
sh "$T/releases/v8.0.0/install.sh" --from "$T/releases/v8.0.0" --prefix "$p" --bin-dir "$b" --yes
"$b/bana" daemon install --port "$port" --no-tray --no-open
check "8.0.0's daemon runs" same "$(field version)" 8.0.0
check "it updates itself" same "$(field upgrades_itself)" true
pid=$(field pid)

echo v8.0.1 >"$T/releases/latest"
check "8.0.1 is out: the daemon becomes it" await 60 version 8.0.1
check "as another process" test "$(field pid)" != "$pid"
check "that says what it did" has "$(health)" '"upgraded":{"at":'
# The daemon went first: the command is next, by the upgrade that outlived the daemon.
for _ in 1 2 3 4 5 6 7 8 9 10; do [[ $(readlink "$p/current") != v8.0.1 ]] || break; sleep 1; done
sleep 1
check "the command is 8.0.1 too" same "$("$b/bana" version)" "bana 8.0.1 (release v8.0.1)"
check "and keeps updating itself" same "$(field upgrades_itself)" true
check "bana daemon status says so" has "$("$b/bana" daemon status)" "(last from 8.0.0 to 8.0.1)"

# ---- a release whose daemon does not start -----------------------------------------------------
echo v8.0.2 >"$T/releases/latest"
check "8.0.2 does not start: 8.0.1 is back, and says so" await 120 latest_note "it did not start here"
check "it is 8.0.1" same "$(field version)" 8.0.1
check "the command is still 8.0.1" same "$("$b/bana" version)" "bana 8.0.1 (release v8.0.1)"
log=$(ls -l "$BANA_HOME/upgrade.log") pid=$(field pid)
sleep 5
check "and 8.0.2 is not tried again" same "$(ls -l "$BANA_HOME/upgrade.log") $(field pid)" "$log $pid"

# ---- back to the one before, by hand, and off ----------------------------------------------------
echo v8.0.1 >"$T/releases/latest"
(export "${serve[@]}" && "$b/bana" upgrade v8.0.0 --yes) >"$T/out" 2>&1 || { cat "$T/out"; false; }
check "back to 8.0.0" same "$(field version)" 8.0.0
check "8.0.1 is left alone" await 20 latest_note "you went back from it"
rm "$BANA_HOME/.went-back-from"
"$b/bana" upgrade --auto off
sleep 5
check "off: it only says that 8.0.1 is out" same "$(field version) $(field latest) $(field upgrades_itself)" "8.0.0 v8.0.1 false"
"$b/bana" upgrade --auto on
check "on: it installs it" await 60 version 8.0.1

echo
echo "$n checks, $fails failed"
((fails == 0))
