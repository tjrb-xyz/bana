# shellcheck shell=sh
# What bana adds as the last step of each job of a build by the daemon (outputs.rs): the
# programs, packages and web apps the job made, into BANA_OUT, a directory of the build's.
# A job in an image of its own (container:) or a systemd container does not have BANA_OUT,
# and keeps nothing. sh, not bash: the image may have no bash. It never fails the job.
#   BANA_OUT       where the files go    BANA_JOB   the job's id
#   BANA_PROJECT   the project's name, for an archive of several programs
[ -d "${BANA_OUT:-}" ] && [ -w "$BANA_OUT" ] || { echo "bana: this job's container has no place for its files"; exit 0; }
case $(uname -s) in Darwin) plat=macos ;; *) plat=linux ;; esac
case $(uname -m) in x86_64 | amd64) plat=$plat-x64 ;; arm64 | aarch64) plat=$plat-arm64 ;; *) plat=$plat-$(uname -m) ;; esac
export COPYFILE_DISABLE=1 # no ._ files from a Mac's tar
tmp=$(mktemp -d "${TMPDIR:-/tmp}/bana-out.XXXXXX") || exit 0
trap 'rm -rf "$tmp"' EXIT
max=1048576 # KiB: a file larger than 1 GiB is left out

# Committed: the repository's own, not something the job made.
tracked() { # PATH
  [ -n "$(git -c safe.directory='*' -C "$(dirname "$1")" ls-files -- "$(basename "$1")" 2>/dev/null | head -n 1)" ]
}
# FILE as STEM SUFFIX in BANA_OUT; a name another job took gets this job's in it.
put() { # FILE STEM SUFFIX
  if [ "$(du -k "$1" | cut -f1)" -gt "$max" ]; then echo "bana: $2$3 is over 1 GiB: left out"; return; fi
  stem=$(printf '%s' "$2" | tr -c 'A-Za-z0-9._-' '.' | sed 's/^[.-]*//')
  for n in "$stem$3" "$stem-$BANA_JOB$3" "$stem-$BANA_JOB-2$3" "$stem-$BANA_JOB-3$3" "$stem-$BANA_JOB-4$3"; do
    # Made only when it is not there: jobs run side by side.
    (set -C && : >"$BANA_OUT/$n") 2>/dev/null || continue
    if cp "$1" "$BANA_OUT/$n" && chmod 644 "$BANA_OUT/$n"; then echo "bana: kept $n"; else rm -f "$BANA_OUT/$n"; fi
    return
  done
  echo "bana: $2$3: no name left for it"
}
pack() { # STEM SUFFIX DIR WHAT...
  stem_=$1 suffix_=$2 dir_=$3
  shift 3
  tar -czf "$tmp/pack" -C "$dir_" "$@" && put "$tmp/pack" "$stem_" "$suffix_"
  rm -f "$tmp/pack"
}
# find, but not in dependencies, tools or what a compiler keeps for itself.
look() { # FIND-EXPRESSION...
  find . \( -type d \( -name node_modules -o -name venv -o -name vendor -o -name CMakeFiles -o -name __pycache__ \
    -o \( -name '.?*' ! -name .build ! -name .output \) -o -path '*/.build/checkouts' \
    -o -path '*/target/*/deps' -o -path '*/target/*/build' -o -path '*/target/*/examples' \
    -o -path '*/target/*/incremental' -o -path '*/target/tests' \) -prune \) -o "$@" 2>/dev/null
}
# The programs: files that can run and that Linux, macOS or Windows would load (not scripts).
programs() {
  look -type d -name '*.app' -prune -o -type f -perm -100 ! -name '*.so' ! -name '*.so.*' ! -name '*.dylib' ! -name '*.node' -print |
    while IFS= read -r f; do
      case $(od -An -tx1 -N4 "$f" | tr -d ' \n') in
      7f454c46 | cffaedfe | cafebabe) tracked "$f" || printf '%s\n' "$f" ;;
      esac
    done
}

programs >"$tmp/programs"
# A job that only tested a Rust program compiled all of it but the program: link that too.
if [ ! -s "$tmp/programs" ] && [ -f Cargo.toml ] && command -v cargo >/dev/null &&
  [ -n "$(find target/debug -name '*.rlib' 2>/dev/null | head -n 1)" ]; then
  echo "bana: cargo build, for the program these tests are of"
  cargo build || echo "bana: cargo build failed: no program kept"
  programs >"$tmp/programs"
fi
# One archive (it keeps them executable), and another of those only a debug build made.
mkdir "$tmp/bin" "$tmp/debug"
grep -v /debug/ "$tmp/programs" | while IFS= read -r f; do
  [ -e "$tmp/bin/${f##*/}" ] || cp "$f" "$tmp/bin/"
done
grep /debug/ "$tmp/programs" | while IFS= read -r f; do
  [ -e "$tmp/bin/${f##*/}" ] || [ -e "$tmp/debug/${f##*/}" ] || cp "$f" "$tmp/debug/"
done
for d in bin debug; do
  set -- "$tmp/$d"/*
  [ -e "$1" ] || continue
  if [ $# = 1 ]; then name=${1##*/}; else name=$BANA_PROJECT; fi
  [ $d = bin ] || name=$name-debug
  pack "$name" "-$plat.tar.gz" "$tmp/$d" .
done

look -type d -name '*.app' -print -prune >"$tmp/apps"
while IFS= read -r f; do
  tracked "$f" || pack "$(basename "$f")" "-$plat.tar.gz" "$(dirname "$f")" "$(basename "$f")"
done <"$tmp/apps"

look -type d -name '*.app' -prune -o -type f \( -name '*.dmg' -o -name '*.pkg' -o -name '*.deb' -o -name '*.rpm' \
  -o -name '*.AppImage' -o -name '*.msi' -o -name '*.exe' -o -name '*.apk' -o -name '*.aab' -o -name '*.ipa' \
  -o -name '*.whl' -o -name '*.jar' -o -name '*.vsix' -o -path '*/dist/*.tar.gz' -o -path '*/dist/*.zip' \) -print >"$tmp/found"
: >"$tmp/packages"
while IFS= read -r f; do
  tracked "$f" && continue
  printf '%s\n' "$f" >>"$tmp/packages"
  b=${f##*/}
  case $b in *.tar.gz) e=.tar.gz ;; *) e=.${b##*.} ;; esac
  put "$f" "${b%"$e"}" "$e"
done <"$tmp/found"

# A web app or a library: what its build left beside its package.json.
look -type f -name package.json -print >"$tmp/found"
while IFS= read -r f; do
  p=$(dirname "$f")
  for d in dist build out .output; do
    [ -d "$p/$d" ] && [ -n "$(ls -A "$p/$d")" ] || continue
    case $d in build | out) [ -f "$p/$d/index.html" ] || continue ;; esac
    # Its packages or programs are kept already (Electron's dist).
    ! cat "$tmp/packages" "$tmp/apps" "$tmp/programs" | grep -qF "$p/$d/" || continue
    tracked "$p/$d" && continue
    if [ "$p" = . ]; then name=$BANA_PROJECT; else name=$(basename "$p"); fi
    pack "$name-${d#.}" .tar.gz "$p" "$d"
  done
done <"$tmp/found"
[ -n "$(ls -A "$BANA_OUT")" ] || echo "bana: this job made no program, package or web app"
exit 0
