# shellcheck shell=bash
# shellcheck disable=SC2154 # bin/bana sets os, prefix, home, bana_root; q_ask sets q_body
# bana release: a release from a build that passed. The daemon makes its package (the
# build's files, README.md, CHANGELOG.md, the installer and SHA256SUMS, in one directory)
# and writes its notes; you read them on bana's page and publish it there, or not. Publish
# makes the tag at the commit built, pushes it, and makes the GitHub release.
# Sourced by bin/bana, after lib/daemon.sh and lib/queue.sh.
#
#   bana release VERSION [BUILD] [-p PROJECT] [--no-open]
#     VERSION: v0.2.0; v0.2.0-rc1 is a prerelease (none: says which comes next)
#     BUILD: a build that passed (default: the newest with files, else the newest)
#     It publishes nothing: the page's Publish does.
# bana.conf, all optional:
#   release.files = GLOBS    the build's files that are the release (default *)
#   release.readme = FILE    the package's README, a path in the repository (default: the
#                            project's README, else a short one bana writes)
# A CHANGELOG.md in the repository gets the version on top, in the package only; without one,
# the package's is made of the earlier releases' notes.

release_usage() { awk '/^#   bana release VERSION/, /^#     It publishes/ { sub(/^# ?/, ""); print }' "$bana_root/lib/release.sh" >&2; exit 2; }

release_main() {
  local tag='' build='' other='' open=1 flat dir='' err='' n=0 url
  while (($#)); do
    case $1 in
    -p | --project) [[ -n ${2:-} ]] || release_usage; other=$2; shift ;;
    --no-open) open='' ;;
    -*) release_usage ;;
    *) if [[ -z $tag ]]; then tag=$1; elif [[ -z $build ]]; then build=${1#\#}; else release_usage; fi ;;
    esac
    shift
  done
  [[ -z $other ]] || pick_project "$other"
  d_need_added
  if [[ -z $tag ]]; then
    q_ask "/ci/v1/p/$prefix/next-version" || die "$prefix: $q_body"
    tag=$(d_val "$(d_flat <<<"$q_body")" tag)
    die "Which version? The next one is $tag: bana release $tag"
  fi
  [[ $tag =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || die "Not a version: $tag"
  [[ $build =~ ^[0-9]*$ ]] || die "Not a build's number: $build"
  q_ask "/ci/v1/p/$prefix/releases" -X POST -H 'Content-Type: application/json' \
    --data "{\"tag\":\"$tag\"${build:+,\"build\":$build}}" || die "$prefix: $q_body"
  flat=$(d_flat <<<"$q_body")
  build=$(d_val "$flat" sha)
  say "$prefix $tag, from build #$(d_val "$flat" build) ($(d_val "$flat" ref) ${build:0:7}, $(d_val "$flat" tier))"
  # Its changes are found and its package made in a few seconds: gh, git, and checksums.
  while ((n++ < 120)); do
    q_ask "/ci/v1/p/$prefix/releases/$tag" || die "$prefix: $q_body"
    flat=$(d_flat <<<"$q_body")
    if [[ $(d_val "$flat" package) == true ]]; then dir=$(d_text "$flat" dir); break; fi
    err=$(d_text "$flat" package_error)
    [[ -n $err && $err != null ]] || err=$(d_text "$flat" seed_error)
    [[ -z $err || $err == null ]] || break
    sleep 0.5
  done
  if [[ -n $dir ]]; then
    echo "$dir:"
    (cd "$dir" && printf '  %s\n' *)
  elif [[ -n $err && $err != null ]]; then warn "No package yet: $err"
  else warn "Its package is still being made: the page shows it"; fi
  url=$(d_url "$(d_port)" "p=$prefix&release=$tag")
  if [[ -n $open ]] && d_browse "$url"; then echo "Read it on the page, then Publish $tag there."
  else printf 'Read it, then publish it:\n  %s\n' "$url"; fi
}
