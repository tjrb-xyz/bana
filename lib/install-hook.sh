#!/bin/sh
# bana's own installer hook (install.hook of bana's releases; .github/release.sh dist):
# sh lib/install-hook.sh STAGE, run by install.sh with INSTALL_DIR, INSTALL_BIN and the rest.
#
#   pre-install     the daemon, if one is installed here, moves to this bana first (bana daemon
#                   install from the new files); if it does not come up, install.sh stops and
#                   nothing changes. So does a bana command in INSTALL_BIN that is not the
#                   installer's, before the daemon moves. Then a bana command linked into ~/.bana/src (the old
#                   install.sh's checkout) makes way for this one; ~/.bana/.upgrade-from says
#                   where it pointed.
#   post-install    links bana in the first of BANA_LINK_DIRS it can write too: a Mac's Terminal
#                   does not search ~/.local/bin. Never with sudo, never over a file that is
#                   not bana's link, and not when INSTALL_BIN is a directory you chose
#   pre-uninstall   says that the daemon stays, and how to remove it
#   post-uninstall  removes post-install's link
#
# BANA_LINK_DIRS: directories on every Terminal's PATH, first the one to use (default
# "/opt/homebrew/bin /usr/local/bin"; empty: no link).
# BANA_UPGRADE_NOW=1: the daemon restarts at once, without waiting for a running build.
set -eu

home=${BANA_HOME:-$HOME/.bana}
link_dirs=${BANA_LINK_DIRS-/opt/homebrew/bin /usr/local/bin}

case ${1:-} in
pre-install)
  l=$INSTALL_BIN/bana
  src=$(cd "$home/src" 2>/dev/null && pwd -P) || src=$home/src
  if [ -f "$home/daemon.d/settings" ]; then
    # The command must become this bana too (the installer leaves one not its own alone),
    # or the daemon would run another bana than it: checked before the daemon moves.
    if [ -e "$l" ] || [ -L "$l" ]; then
      to=$(readlink "$l" 2>/dev/null) || to=''
      case $to in
      "$INSTALL_PREFIX/"* | "$home/src/"* | "$src/"*) ;;
      *)
        echo "$l is not this installer's: remove it, or install with --bin-dir DIR" >&2
        exit 1
        ;;
      esac
    fi
    # The command the daemon updates itself with, from here on: the one linked below.
    # shellcheck disable=SC2086 # no flag, or --now
    BANA_COMMAND=$l "$INSTALL_DIR/bin/bana" daemon install --no-open ${BANA_UPGRADE_NOW:+--now} || exit 1
  fi
  if [ -L "$l" ]; then
    to=$(readlink "$l")
    case $to in
    "$home/src/"* | "$src/"*)
      printf '%s\n' "$to" >"$home/.upgrade-from"
      rm -f "$l"
      echo "$l pointed into $home/src (the old install.sh's): now this bana's"
      ;;
    esac
  fi
  ;;
post-install)
  case $INSTALL_BIN in "$HOME/.local/bin" | "${XDG_BIN_HOME:-$HOME/.local/bin}") ;; *) exit 0 ;; esac
  for d in $link_dirs; do
    [ "$d" != "$INSTALL_BIN" ] || break
    [ -d "$d" ] && [ -w "$d" ] || continue
    l=$d/bana
    if [ -e "$l" ] || [ -L "$l" ]; then
      [ "$(readlink "$l" 2>/dev/null)" = "$INSTALL_BIN/bana" ] || echo "$l is not this bana's: left alone"
    elif ln -s "$INSTALL_BIN/bana" "$l"; then
      echo "bana is linked in $d too"
    fi
    break
  done
  ;;
pre-uninstall)
  [ ! -f "$home/daemon.d/settings" ] ||
    echo "The daemon keeps running, from $home/daemon.d: $home/daemon.d/bin/bana daemon uninstall removes it"
  ;;
post-uninstall)
  for d in $link_dirs; do
    [ "$(readlink "$d/bana" 2>/dev/null)" != "$INSTALL_BIN/bana" ] || rm -f "$d/bana" ||
      echo "$d/bana is left: remove it"
  done
  ;;
esac
