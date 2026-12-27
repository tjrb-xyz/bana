# shellcheck shell=bash
# shellcheck disable=SC2154 # bin/bana sets os, prefix, repo, bana_root
# bana queue: the daemon's one queue, for every project added here. First in, first out, one
# build at a time; it is kept on disk (~/.bana/<prefix>/state.json and builds/), so what waits
# is there after a restart, in the same order. Pushes join it by themselves; these commands,
# Claude (the queue_build tool) and a label on a pull request (daemon.label) add the rest.
# Sourced by bin/bana, after lib/daemon.sh.
#
#   bana queue                   what runs and what waits, of every project, in the order it runs
#   bana queue add [BRANCH] [TIER] [-p PROJECT]   a branch's newest commit on GitHub, at the back of
#                    the queue (default: the branch checked out here, at its pushes' tier)
#   bana queue pending [PROJECT]   what is on GitHub and was never built: each branch that a push
#                    would build, the oldest commit first (default: every project's)
#   bana queue all [PROJECT]     queue all of that
#   bana queue clear [PROJECT]   take out what waits (default: this checkout's; the running build stays)
#   PROJECT: a prefix bana list shows.

queue_usage() { awk '/^#   bana queue  /, /^#   PROJECT:/ { sub(/^# ?/, ""); print }' "$bana_root/lib/queue.sh" >&2; exit 2; }

# The daemon's answer to PATH, in q_body; fails when it refuses, with why in q_body. It fetches
# before it queues, so this waits longer than d_curl.
q_ask() { # PATH [CURL-OPTIONS...]
  local port path=$1 out
  shift
  port=$(d_port)
  out=$(printf 'Authorization: Bearer %s\n' "$(d_token)" |
    curl -sS --noproxy '*' --max-time 120 -H @- -w '\n%{http_code}' "$@" "http://127.0.0.1:$port$path" 2>/dev/null) ||
    die "The daemon does not answer on port $port: bana daemon status"
  q_body=${out%$'\n'*}
  [[ ${out##*$'\n'} != 200 ]] || return 0
  q_body=$(d_text "$(d_flat <<<"$q_body")" error)
  [[ ${out##*$'\n'} != 404 || -n $q_body ]] || die "The daemon runs an older bana, without this: bana daemon install"
  [[ -n $q_body ]] || q_body="the daemon answered ${out##*$'\n'}"
  return 1
}

# The rows of an answer (a JSON list, one object a line) as a table: HOW is queue or pending;
# a project's own rows (pending) say none, so PROJECT names it.
q_rows() { # HOW PROJECT < JSON
  d_flat | awk -v how="$1" -v project="$2" -v now="$(date +%s)" '
    function ago(t,   s) {
      s = now - t; if (s < 0) s = 0
      if (s < 90) return s " s"
      if (s < 5400) return int(s / 60) " min"
      if (s < 172800) return int(s / 3600) " h"
      return int(s / 86400) " days"
    }
    function why(k,   a, j) {
      a = v[k, "asked"]; j = v[k, "job"]
      j = (j == "" || j == "null") ? "" : ", job " j
      if (a ~ /^#/) return "label on " a j
      if (a != "" && a != "null") return "added by " a j
      return (v[k, "trigger"] == "queue" ? "added" : v[k, "trigger"]) j
    }
    function state(k,   w) {
      if (v[k, "state"] == "running") return "running"
      w = v[k, "waiting"]
      return w == "" || w == "null" ? "waits" : w
    }
    { i = index($0, "="); p = substr($0, 1, i - 1); j = index(p, "."); k = substr(p, 1, j - 1) }
    k !~ /^[0-9]+$/ { next }
    { if (!(k in seen)) { seen[k] = 1; at[++n] = k }; v[k, substr(p, j + 1)] = substr($0, i + 1) }
    END {
      for (i = 1; i <= n; i++) {
        k = at[i]; ref = v[k, "ref"]; sub(/^refs\/(heads|tags)\//, "", ref)
        sha = substr(v[k, "sha"], 1, 7); tier = v[k, "tier"] == "" ? "-" : v[k, "tier"]
        if (how == "queue")
          printf "%s\t#%s\t%s\t%s\t%s\t%s\t%s\t%s\n", v[k, "prefix"], v[k, "id"], ref, sha, tier, why(k), ago(v[k, "queued_at"]), state(k)
        else printf "%s\t%s\t%s\t%s\t%s\n", project, ref, sha, tier, ago(v[k, "at"])
      }
    }'
}

queue_list() {
  local rows
  q_ask /ci/v1/queue || die "$q_body"
  rows=$(q_rows queue '' <<<"$q_body")
  if [[ -z $rows ]]; then
    echo "Nothing runs or waits. bana queue pending lists what was never built."
  else
    printf 'PROJECT\tBUILD\tREF\tCOMMIT\tTIER\tWHY\tQUEUED\tSTATE\n%s\n' "$rows" | d_table
  fi
}

queue_add() {
  local branch='' tier='' other='' flat sha here=''
  while (($#)); do
    case $1 in
    -p | --project) [[ -n ${2:-} ]] || queue_usage; other=$2; shift ;;
    -*) queue_usage ;;
    *) if [[ -z $branch ]]; then branch=$1; elif [[ -z $tier ]]; then tier=$1; else queue_usage; fi ;;
    esac
    shift
  done
  if [[ -n $other && $other != "$prefix" ]]; then
    [[ -n $branch ]] || die "Which branch of $other? bana queue add BRANCH -p $other"
    pick_project "$other"
  fi
  d_need_added
  if [[ -z $branch ]]; then
    branch=$(git symbolic-ref -q --short HEAD 2>/dev/null) || die "Which branch? None is checked out here"
    here=$(git rev-parse HEAD)
  fi
  [[ $branch =~ ^[A-Za-z0-9_][A-Za-z0-9._/-]*$ ]] || die "Not a branch bana can build: $branch"
  [[ $tier =~ ^[A-Za-z0-9_-]*$ ]] || die "Not a tier: $tier"
  q_ask "/ci/v1/p/$prefix/queue" -X POST -H 'Content-Type: application/json' \
    --data "{\"ref\":\"$branch\"${tier:+,\"tier\":\"$tier\"}}" || die "$prefix: $q_body"
  flat=$(d_flat <<<"$q_body")
  sha=$(d_val "$flat" sha) tier=$(d_val "$flat" tier)
  if [[ $(d_val "$flat" already) == true ]]; then
    say "$prefix: $branch ${sha:0:7}${tier:+ ($tier)} waits or runs already: #$(d_val "$flat" build)"
  else
    say "$prefix: $branch ${sha:0:7}${tier:+ ($tier)} is queued: #$(d_val "$flat" build)"
  fi
  [[ -z $here || $here == "$sha" ]] ||
    warn "That is GitHub's newest: your checkout is at ${here:0:7}. A push builds by itself."
  [[ $(d_val "$flat" paused) != true ]] || warn "$prefix is paused: bana resume $prefix lets it build"
}

# Lists what nobody built, or queues it (ALL).
queue_pending() { # ALL [PROJECT]
  local all=$1 p rows='' new q how=()
  (($# <= 2)) || queue_usage
  p=${2:-}
  if [[ -n $p ]]; then pick_project "$p"; else p=$(d_prefixes); fi
  [[ -n $p ]] || die "No projects yet: bana add, in a project's checkout, adds one"
  [[ -z $all ]] || how=(-X POST)
  q=0
  for p in $p; do
    # A project that could not start says why; the others go on.
    q_ask "/ci/v1/p/$p/pending" ${how[@]+"${how[@]}"} || { warn "$p: $q_body"; q=1; continue; }
    new=$(q_rows pending "$p" <<<"$q_body")
    [[ -z $new ]] || rows+="$new"$'\n'
    [[ -z $all || -z $new || ! -e $(project_home "$p")/daemon/paused ]] ||
      warn "$p is paused: bana resume $p lets them build"
  done
  rows=${rows%$'\n'}
  if [[ -z $rows ]]; then
    echo "Nothing is pending: every branch bana builds was built, or waits."
  else
    printf 'PROJECT\tBRANCH\tCOMMIT\tTIER\tCOMMITTED\n%s\n' "$rows" | d_table
    if [[ -n $all ]]; then say "Queued $(($(wc -l <<<"$rows"))) (bana queue shows them; bana queue clear PROJECT takes them out)."
    else echo "bana queue all queues them."; fi
  fi
  return "$q"
}

queue_clear() {
  (($# <= 1)) || queue_usage
  [[ -z ${1:-} ]] || pick_project "$1"
  d_need_added
  q_ask "/ci/v1/p/$prefix/queue/clear" -X POST || die "$prefix: $q_body"
  say "$prefix: $(d_val "$(d_flat <<<"$q_body")" cleared) taken out of the queue"
}

queue_main() {
  local cmd=${1:-}
  shift || true
  case $cmd in
  '') queue_list ;;
  add) queue_add "$@" ;;
  pending) queue_pending '' "$@" ;;
  all) queue_pending 1 "$@" ;;
  clear) queue_clear "$@" ;;
  *) queue_usage ;;
  esac
}
