# shellcheck shell=bash
# shellcheck disable=SC2154 # bin/bana sets os, prefix, base_home
# bana ci: the project's workflow on this machine with act (https://github.com/nektos/act),
# in OrbStack's Docker (or any Docker). No runners, no pool: a check before you push.
# Sourced by bin/bana.
#
#   bana ci [TIER] [options] [-- ACT-OPTIONS]
#     TIER             the workflow's tier input (default: the first of bana.conf's tiers)
#     -j JOB           only this job and the jobs it needs
#     --x64            Linux containers as x86_64 (on Apple silicon, through OrbStack's Rosetta)
#     --list           the jobs, without running them
#     -n, --dry-run    what would run
#     -v, --verbose    act's own output as it comes (by default: a line as each job starts and
#                      ends, a failed step's last lines, and why a job did not run)
#     --event FILE     run with this event (a push's payload), whose inputs carry the tier
#     --remote         HEAD, pushed, on the project's bana split repository (docs/SPLIT.md)
#   Linux jobs (<prefix>-linux, ubuntu-*) run in containers from bana.conf's act.image; on a
#   Mac, macOS jobs (<prefix>-macos) run on the Mac itself, with its CoreAudio and USB devices.
#   Jobs that need systemd (<prefix>-systemd) run next, each in a systemd container of act.image
#   (Docker 28 or later; lib/systemd.sh), and a job that needs one of them is not run here.
#   One act runs at a time on this machine: bana ci refuses while another one runs.
#   A run keeps act's output in ~/.bana/<prefix>/ci/last.log, and what ran in last.env, for
#   bana fix (bana.conf: ci.log = no runs act as before, which keeps its colours in containers).
#   With bana-manager here, it ends with the CI report's table (all of it in last.report.md).
#   bana.conf's act.args go to act too (e.g. --reuse to keep containers, and their builds).
#   Anything after -- goes to act, and wins over act.args.

act_usage() { awk '/^#   bana ci/, /^#   Anything/ { sub(/^# ?/, ""); print }' "$bana_root/lib/act.sh" >&2; exit 2; }

# shellcheck source=SCRIPTDIR/systemd.sh
source "$bana_root/lib/systemd.sh"

# act talks to Docker's socket; OrbStack's is found through the docker CLI's context.
act_docker() {
  command -v docker >/dev/null || die "Docker is needed: install OrbStack (https://orbstack.dev)"
  if [[ -z ${DOCKER_HOST:-} && ! -S /var/run/docker.sock ]]; then
    local h
    h=$(docker context inspect --format '{{.Endpoints.docker.Host}}' 2>/dev/null || true)
    [[ -z $h ]] || export DOCKER_HOST=$h
  fi
  docker info >/dev/null 2>&1 || die "Docker is not running: start OrbStack (or Docker), then try again"
}

# When PID started, as the lock's owner file has it (empty: no such process).
# act's own settings (act.*). A fix round runs Claude's snapshot, so they come from the
# failing commit's bana.conf, which the daemon saves and names in BANA_ROUND_CONF: the
# snapshot cannot loosen how act isolates its own jobs.
act_conf() { # KEY [DEFAULT]
  [[ -n ${round_conf:-} ]] || { conf "$@"; return; }
  # shellcheck disable=SC2034 # conf_lookup reads it
  local conf_file=$round_conf v
  if v=$(conf_lookup "$1"); then printf '%s\n' "$v"; else printf '%s\n' "${2:-}"; fi
}
act_conf_keys() { # PREFIX.
  [[ -n ${round_conf:-} ]] || { conf_keys "$1"; return; }
  # shellcheck disable=SC2034 # conf_keys reads it
  local conf_file=$round_conf
  conf_keys "$1"
}

# Where a job runs, by the first of its runs-on labels that has a place (act's rule): bana.conf's
# act.platform.<label> (lowercase) is linux (a container of act.image), mac (this Mac, in act's
# host mode; elsewhere the job is not run), systemd (a container of act.image whose PID 1 is
# systemd, the job in it in act's host mode, as a user with sudo: lib/systemd.sh), skip [reason]
# (not run), or an image of its own.
# LABEL<TAB>VALUE lines: the built-in ones, then bana.conf's, which win (but for self-hosted,
# which would take every self-hosted job, and a label with '=', which act cannot map).
act_platform_table() {
  local l v e
  {
    printf '%s\t%s\n' "$prefix-linux" linux ubuntu-latest linux ubuntu-24.04 linux ubuntu-22.04 linux \
      ubuntu-20.04 catthehacker/ubuntu:act-20.04 ubuntu-18.04 "skip no act image for 18.04" \
      "$prefix-macos" mac macos-latest mac "$prefix-systemd" systemd
    for l in $(act_conf_keys act.platform.); do printf '%s\t%s\n' "$l" "$(act_conf "act.platform.$l")"; done
  } | awk -F'\t' '{ l = tolower($1) } l == "self-hosted" || index(l, "=") { next } !(l in v) { o[++n] = l } { v[l] = $2 }
    END { for (i = 1; i <= n; i++) printf "%s\t%s\n", o[i], v[o[i]] }' |
    while IFS=$'\t' read -r l v; do
      # BANA_ACT_PLATFORM_<LABEL> overrides a built-in one too.
      e=$(env_name "act.platform.$l")
      [[ ! $e =~ ^[A-Za-z0-9_]+$ || -z ${!e+x} ]] || v=${!e}
      printf '%s\t%s\n' "$l" "$v"
    done
}

# The -P options for act_platform_table. A skipped label gets an empty image, so that act
# tries the job's next label, and its own defaults (node:16 for ubuntu-20.04) take nothing.
act_platforms() { # IMAGE
  local l v
  for l in $(act_conf_keys act.platform.); do
    case $(lower <<<"$l") in
    self-hosted) warn "act.platform.$l: left out: act would run every self-hosted job there" ;;
    *=*) warn "act.platform.$l: left out: act cannot map a label with '='" ;;
    esac
  done
  while IFS=$'\t' read -r l v; do
    case $v in
    linux) v=$1 ;;
    mac) if [[ $os == Darwin ]]; then v=-self-hosted; else v=; fi ;;
    # act skips these jobs; each runs next, in a systemd container (act_both).
    systemd | skip | "skip "*) v= ;;
    esac
    printf '%s\n' -P "$l=$v"
  done < <(act_platform_table)
}
act_started() { LC_ALL=C ps -o lstart= -p "$1" 2>/dev/null | awk '{ $1 = $1; print }'; }

# One act at a time on this machine, for bana ci and the daemon's builds: act names its
# containers without a run id (a second run removes the first one's), and its artifact
# server's port is fixed. The lock is ~/.bana/act.lock, a directory whose owner file has
# three lines: a pid, when that pid started, and a label. bana ci holds it until act ends,
# then frees it; where bana ci execs act, its pid becomes act's, so the lock holds while act
# runs. Once the pid is gone, or is another process (another start time), the lock is stale
# and the next taker removes it.
act_lock() { # LABEL
  local lock=$base_home/act.lock owner pid start tries=0
  mkdir -p "$base_home"
  until mkdir "$lock" 2>/dev/null; do
    tries=$((tries + 1))
    ((tries < 5)) || die "Cannot take $lock"
    # No owner file yet: its taker may be writing it.
    owner=$(cat "$lock/owner" 2>/dev/null) || { sleep 1; owner=$(cat "$lock/owner" 2>/dev/null || true); }
    pid=$(sed -n 1p <<<"$owner")
    start=$(sed -n 2p <<<"$owner")
    if [[ $pid =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null && [[ $(act_started "$pid") == "$start" ]]; then
      die "act is busy here: $(sed -n 3p <<<"$owner")"
    fi
    # Stale: it goes, unless someone took it over meanwhile.
    [[ $(cat "$lock/owner" 2>/dev/null || true) != "$owner" ]] || rm -rf "$lock"
  done
  # Until act ends, or starts through exec; if it cannot start, its pid is gone and the lock
  # stale anyway. (act_both's EXIT trap, act_exit, frees it too, after the container.)
  act_lock_mine=1
  trap 'rm -rf "$base_home/act.lock"' EXIT
  printf '%s\n' "$$" "$(act_started $$)" "$1" >"$lock/owner.$$"
  mv "$lock/owner.$$" "$lock/owner"
}

act_main() {
  local tier='' x64='' list='' dry='' event='' secrets='' remote='' verbose='' locked jobs=() pass=() args=() extra=()
  local wf own_wf root here tiers image arch net i o dc all=()
  while (($#)); do
    case $1 in
    -j | --job) jobs=(-j "${2:?-j JOB}"); shift ;;
    --x64) x64=1 ;;
    --list | -l) list=1 ;;
    -n | --dry-run) dry=1 ;;
    -v | --verbose) verbose=1 ;;
    --event) event=${2:?--event FILE}; shift ;;
    --remote) remote=1 ;;
    --) shift; pass=("$@"); break ;;
    -h | --help | help) act_usage ;;
    -*) act_usage ;;
    *) [[ -z $tier ]] || act_usage; tier=$1 ;;
    esac
    shift
  done
  command -v act >/dev/null || die "act is needed: brew install act (https://nektosact.com)"
  # BANA_PROJECT_ROOT: the checkout to run, when not the one here (the daemon's).
  if [[ -n ${BANA_PROJECT_ROOT:-} ]]; then
    root=$(cd "$BANA_PROJECT_ROOT" 2>/dev/null && pwd -P) || die "BANA_PROJECT_ROOT: no directory $BANA_PROJECT_ROOT"
  else
    root=$(git rev-parse --show-toplevel 2>/dev/null) || die "Run bana ci in the project's checkout"
  fi
  # Neither reaches act's jobs: a job's own bana works on the job's checkout.
  locked=${BANA_ACT_LOCKED:-}
  round_conf=${BANA_ROUND_CONF:-}
  wf=$root/.github/workflows/$(conf workflow ci.yml)
  [[ -f $wf ]] || die "No workflow $wf (bana.conf: workflow)"
  # The daemon's copy of it, with bana's step in each job (manager/src/outputs.rs).
  own_wf=$wf
  [[ -z ${BANA_BUILD_WORKFLOW:-} ]] || wf=$BANA_BUILD_WORKFLOW
  unset BANA_PROJECT_ROOT BANA_ACT_LOCKED BANA_ROUND_CONF BANA_BUILD_WORKFLOW
  if [[ -n $list ]]; then
    exec act -l -C "$root" -W "$wf"
  fi
  tiers=$(words "$(conf tiers "quick nightly release")")
  if [[ -n ${tiers// /} ]]; then
    tier=${tier:-${tiers%% *}}
    case " $tiers " in *" $tier "*) ;; *) die "tier: one of $tiers, not '$tier'" ;; esac
  elif [[ -n $tier ]]; then
    die "This workflow takes no tier (bana.conf: tiers)"
  fi
  [[ -z $event || -f $event ]] || die "--event: no file $event"
  # bana split: the daemon's build on the public repository's GitHub Actions (BANA_SPLIT_*), or
  # --remote's, by hand. act is not run here; act's lines come from there.
  if [[ -n ${BANA_SPLIT_REPO:-} || -n $remote ]]; then
    # shellcheck source=/dev/null # lib/split.sh, checked on its own (it sources this file)
    source "$bana_root/lib/split.sh"
    if [[ -n $remote ]]; then
      # shellcheck source=/dev/null # lib/daemon.sh, checked on its own
      source "$bana_root/lib/daemon.sh"
      split_ci_remote "$root" "$tier" "${jobs[1]:-}"
      exit
    fi
    for ((i = 0; i < ${#pass[@]}; i++)); do [[ ${pass[i]} != --artifact-server-path ]] || o=${pass[i + 1]:-}; done
    split_remote "$tier" "${jobs[1]:-}" "${o:-artifacts}"
    exit
  fi
  if [[ $locked != 1 ]]; then
    act_lock "bana ci${tier:+ $tier} ($prefix)"
    # Every run by hand is act's run 1, and download-artifact hands a run every artifact of
    # its run id: the last run's go, so a run gets only its own. (A dry run uploads nothing.)
    [[ -n $dry ]] || rm -rf "$base_home/act/artifacts"
  fi
  act_docker

  image=$(act_conf act.image catthehacker/ubuntu:act-24.04)
  args=(-C "$root" -W "$wf" --artifact-server-path "$base_home/act/artifacts")
  # Linux jobs in act.image, macOS jobs on this Mac (act's host mode; elsewhere act skips
  # them), and the rest as act.platform.* says.
  while IFS= read -r l; do args+=("$l"); done < <(act_platforms "$image")
  # vars.* as the daemon has them (its own --var-file comes later, and wins).
  [[ ! -f $home/vars ]] || args+=(--var-file "$home/vars")
  if [[ -n $x64 ]]; then arch=linux/amd64
  elif [[ $(cpu) == arm64 ]]; then arch=linux/arm64
  else arch=linux/amd64; fi
  args+=(--container-architecture "$arch")
  # Each job gets a localhost of its own, as on GitHub, where each job has its own machine:
  # act's default (host) gives all of a run's Linux jobs the Docker host's, so the servers
  # of jobs running side by side answer each other (act.network = host for that).
  net=$(act_conf act.network bridge)
  args+=(--network "$net")

  # act reads its files relative to -C: relative paths stay relative to where bana ci runs.
  here=$(pwd -P)
  if [[ -n $event ]]; then
    # act ignores --input once it has an event: the event's inputs carry the tier.
    [[ $event == /* ]] || event=$here/$event
    args+=(-e "$event")
  elif [[ -n $tier ]]; then
    args+=(--input "$(conf tier_input tier)=$tier")
  fi
  for ((i = 0; i < ${#pass[@]}; i++)); do
    o=${pass[i]}
    case $o in
    -e | --eventpath | -W | --workflows | --secret-file | --env-file | --var-file | --input-file)
      [[ ${pass[i + 1]:-/} == /* ]] || pass[i + 1]=$here/${pass[i + 1]} ;;
    --eventpath=* | --workflows=* | --secret-file=* | --env-file=* | --var-file=* | --input-file=*)
      [[ ${o#*=} == /* ]] || pass[i]=${o%%=*}=$here/${o#*=} ;;
    esac
    case $o in --secret-file | --secret-file=*) secrets=1 ;; esac
  done
  [[ -z $dry ]] || args+=(-n)
  # The token some jobs use (to read the repository's artifacts), from the GitHub CLI,
  # unless a --secret-file brings the secrets.
  if [[ -z $secrets ]]; then
    if [[ -z ${GITHUB_TOKEN:-} ]] && gh_ok; then
      GITHUB_TOKEN=$(gh auth token 2>/dev/null || true)
      export GITHUB_TOKEN
    fi
    [[ -z ${GITHUB_TOKEN:-} ]] || args+=(-s GITHUB_TOKEN)
  fi
  # act pulls with Docker's logins, which on a Mac sit in the Keychain: macOS then asks for
  # your password whenever act reads them. The images CI needs are public, so act gets a
  # Docker config of its own, without logins (act.docker_config = ~/.docker for yours).
  dc=$(act_conf act.docker_config)
  case $dc in
  '') dc=$base_home/docker; mkdir -p "$dc"; [[ -s $dc/config.json ]] || echo '{}' >"$dc/config.json" ;;
  "~"/*) dc=$HOME/${dc#\~/} ;;
  esac
  export DOCKER_CONFIG=$dc
  # The commit's own act options; those after -- come later, so they win.
  read -r -a extra <<<"$(act_conf act.args)" || true
  # They may name another network: act takes the last.
  all=(${extra[@]+"${extra[@]}"} ${pass[@]+"${pass[@]}"})
  for ((i = 0; i < ${#all[@]}; i++)); do
    case ${all[i]} in --network) net=${all[i + 1]:-$net} ;; --network=*) net=${all[i]#*=} ;; esac
  done
  say "act: ${tier:-the workflow} from $(basename "$wf"), Linux jobs in $image ($arch, network $net)$([[ $os == Darwin ]] && echo ", macOS jobs on this Mac")"
  args=(workflow_dispatch "${args[@]}" ${extra[@]+"${extra[@]}"} ${jobs[@]+"${jobs[@]}"} ${pass[@]+"${pass[@]}"})
  # A dry run neither probes for jobs that need systemd nor starts their containers.
  act_sys=''
  if [[ -z $dry ]]; then
    act_sd
    act_actions
    act_ignores "$sd_cache"
  fi
  if [[ -n $act_sys ]]; then
    # Jobs that need systemd: bash stays act's parent, and runs them after it (act_both). The
    # daemon reads their output as act's, through the same relays.
    if [[ $locked == 1 ]]; then
      act_both "${args[@]}" > >(act_relay) 2> >(act_relay >&2)
      exit
    elif [[ $(conf ci.log yes) == no ]]; then
      act_both "${args[@]}"
      exit
    fi
  else
    [[ -z ${act_sdtmp:-} ]] || rm -rf "$act_sdtmp"
    # The daemon reads act's output itself, through relays that outlive it (act_relay).
    [[ $locked != 1 ]] || exec act "${args[@]}" > >(act_relay) 2> >(act_relay >&2)
    # A dry run leaves the last run's log.
    [[ -z $dry && $(conf ci.log yes) != no ]] || exec act "${args[@]}"
  fi
  act_logged "${args[@]}"
}

# lib/systemd.sh's settings for this run (act_main's args, image, CPU and network): the labels
# whose place is systemd, but those act.args or act's own options map again (act takes the last
# -P); the containers' name and, under the daemon, its label (from the daemon's own act options,
# never bana.conf's: its sweep removes what has it); act's action cache and its artifact
# server's directory, as act has them here; and where the probe's entries and the containers'
# acts' output go (systemd.log in the daemon's build, else ~/.bana/<prefix>/ci/last.systemd.log).
# Uses act_main's locals.
act_sd() {
  local l v i a o=() again=' ' keep=' '
  sysd_docker=(docker) sysd_act=(act)
  sd_image=$image sd_arch=$arch sd_net=$net sd_root=$root sd_wf=$own_wf sd_life=1 sd_label='' sd_bin=''
  sd_stop='' sd_live='' sd_cache=${XDG_CACHE_HOME:-$HOME/.cache}/act sd_art='' act_sdtmp=''
  o=(${extra[@]+"${extra[@]}"} ${pass[@]+"${pass[@]}"})
  for ((i = 0; i < ${#o[@]}; i++)); do
    case ${o[i]} in
    -P | --platform) a=${o[i + 1]:-} ;;
    -P=* | --platform=*) a=${o[i]#*=} ;;
    -P?*) a=${o[i]#-P} ;;
    *) continue ;;
    esac
    [[ $a != *=* ]] || again="$again$(lower <<<"${a%%=*}") "
  done
  while IFS=$'\t' read -r l v; do
    [[ $v != systemd || $again == *" $l "* ]] || keep="$keep$l "
  done < <(act_platform_table)
  sd_labels=$keep
  for ((i = 0; i < ${#args[@]}; i++)); do
    case ${args[i]} in
    --action-cache-path) sd_cache=${args[i + 1]:-$sd_cache} ;;
    --action-cache-path=*) sd_cache=${args[i]#*=} ;;
    --artifact-server-path) sd_art=${args[i + 1]:-} ;;
    --artifact-server-path=*) sd_art=${args[i]#*=} ;;
    esac
  done
  [[ $sd_cache == /* ]] || sd_cache=$here/$sd_cache
  [[ -z $sd_art || $sd_art == /* ]] || sd_art=$here/$sd_art
  if [[ $locked == 1 ]]; then
    for a in ${pass[@]+"${pass[@]}"}; do
      case $a in "--container-options=--label xyz.tjrb.bana="*) v=${a#*xyz.tjrb.bana=} v=${v%% *} ;; *) continue ;; esac
      [[ ! $v =~ ^[a-z0-9-]+$ ]] || sd_label=$v
    done
    sd_log=$here/systemd.log
  else
    sd_log=$home/ci/last.systemd.log
  fi
  sd_name=bana-systemd-${sd_label:-$prefix}
}

# The workflow's actions, fetched before it runs, one job at a time (a dry run), and then
# used as they are (--action-offline-mode). Jobs that run together and use one action (a
# matrix) would each fetch it into act's one cache: one job's fetch rewrote the files another
# was copying into its container, and the job failed. A fix round (offline already) fetches
# nothing; what this cannot fetch, the run fetches as before.
# act's dry run still runs a host job's steps (-self-hosted): for it, every label goes to
# the image, where a dry run runs nothing (the last -P wins).
# With labels whose place is systemd, this dry run is lib/systemd.sh's probe (sd_probe), which
# also finds the job entries that run in systemd containers (act_sys: some do, or the workflow
# names a systemd label, so act_both runs); a fix round, offline already, still probes,
# fetching nothing.
act_actions() {
  local a i off='' dry=()
  for a in "${args[@]}"; do [[ $a != --action-offline-mode ]] || off=1; done
  if [[ -n ${sd_labels// /} ]]; then
    act_sdtmp=$(mktemp -d "${TMPDIR:-/tmp}/bana-sd.XXXXXX")
    sd_probe_file=$act_sdtmp/probe
    if sd_probe "$sd_probe_file" "${args[@]}"; then
      # A systemd job the probe found, or one it cannot (sd_named): act_both, whose sd_after
      # takes the latter from act's skip.
      if awk -F'\t' '$4 == 1 { f = 1 } END { exit !f }' "$sd_probe_file" || sd_named "$wf"; then act_sys=1; fi
    elif sd_named "$wf"; then
      # Said only when the workflow names a systemd label: the dry run fails for other reasons too.
      warn "act's dry run failed, so no job that needs systemd runs here"
    fi
    [[ -n $off ]] || args+=(--action-offline-mode)
    return 0
  fi
  [[ -z $off ]] || return 0
  for ((i = 0; i < ${#args[@]}; i++)); do
    case ${args[i]} in
    -P | --platform) a=${args[i + 1]:-} ;;
    -P=* | --platform=*) a=${args[i]#*=} ;;
    -P?*) a=${args[i]#-P} ;;
    *) continue ;;
    esac
    [[ $a != *=* ]] || dry+=(-P "${a%%=*}=$image")
  done
  act "${args[@]}" ${dry[@]+"${dry[@]}"} -n --concurrent-jobs 1 >/dev/null 2>&1 || true
  args+=(--action-offline-mode)
}

# act's cached actions, without their .gitignore for good. act removes it before it copies an
# action to a job, and its next checkout of the action, for any job, puts it back: of two jobs
# that run together and use one action, one found it gone halfway, and the build ended with
# "remove .../.gitignore: no such file or directory". act's checkouts leave a file alone that
# the index marks skip-worktree, as git's do. Before each run, for the actions it just fetched.
act_ignores() { # CACHE
  local a
  for a in "$1"/*@*/; do
    [[ -d $a.git ]] || continue
    if env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE git -C "$a" update-index --skip-worktree .gitignore 2>/dev/null; then
      rm -f "$a.gitignore"
    fi
  done
}

# act's output on its way to the daemon. If the daemon dies, its pipes close: act, a Go
# program, would die of SIGPIPE at its next line, and must run on (the daemon's next start
# stops it). This passes the lines on while it can and drops them after; SIGPIPE is ignored
# here only, so act and its steps keep the default, as on GitHub. A cancel's SIGINT (to the
# process group) leaves it running, for act's last lines.
act_relay() {
  trap '' PIPE INT
  local l
  while IFS= read -r l || [[ -n $l ]]; do printf '%s\n' "$l" 2>/dev/null || :; done
}

# act, then each job that needs systemd in a systemd container of its own (lib/systemd.sh):
# bana's line for each before act starts (next, or not run here and why: sd_next), act with
# their labels on no place (it skips those jobs), then sd_after. Its status: the first failure's.
# bash stays act's parent (and the lock's pid) until the last act ends. The acts run in process
# groups of their own: a terminal's Ctrl-C reaches bash and the view only, and bash passes each
# INT, TERM or HUP it gets on to the act running then, once (act_forward), so the daemon's
# cancel ladder (SIGINT, a second one, then SIGKILL) is as it was. A stop starts no other act.
# Its EXIT trap (act_exit) removes the container, then frees the lock when it is this shell's.
# Uses act_main's locals.
act_both() { # ACT-ARGUMENT...
  local mode=text a i m st=0 rc=0
  for a in "$@"; do case $a in --json | --json=[1tT]*) mode=json ;; esac; done
  act_stop='' act_child='' act_sd_on='' sd_stop='' sd_live='' sd_args=("$@")
  # A systemd container has the checkout, so its act runs the project's own workflow there.
  for ((i = 0; i < ${#sd_args[@]}; i++)); do [[ ${sd_args[i]} != "$wf" ]] || sd_args[i]=$own_wf; done
  trap act_exit EXIT
  trap act_forward INT TERM HUP
  mkdir -p "${sd_log%/*}"
  : >"$sd_log"
  # The Linux act each container runs, pinned (lib/split.sh); without one, sd_why says so.
  # shellcheck source=/dev/null # lib/split.sh, checked on its own (it sources this file)
  [[ -n ${split_act_version:-} ]] || source "$bana_root/lib/split.sh"
  act_linux "$sd_arch" || warn "jobs that need systemd: $sd_err"
  # A systemd container shares no other's network (sd_up): it says so when the run's is one.
  case $sd_net in host | container:*) warn "jobs that need systemd: on Docker's bridge, not network $sd_net" ;; esac
  sd_next "$mode"
  [[ -z $act_stop ]] || return 130
  # What act says also goes to 1 and 2 in act_sdtmp, for sd_after: .done marks each copy's end.
  m=$-
  set -m
  (
    trap - INT
    exec act "$@" </dev/null
  ) > >(trap '' INT; tee -i "$act_sdtmp/1"; : >"$act_sdtmp/1.done") 2> >(trap '' INT; tee -i "$act_sdtmp/2" >&2; : >"$act_sdtmp/2.done") &
  act_child=$!
  [[ $m == *m* ]] || set +m
  # (bash 3.2 says so on stderr when a job of set -m's dies of a signal: not here.)
  sd_wait "$act_child" 2>/dev/null || st=$?
  act_child=''
  sd_copied "$act_sdtmp/1" "$act_sdtmp/2"
  if [[ -n $act_stop ]]; then
    ((st)) || st=130
    return "$st"
  fi
  act_sd_on=1
  sd_after "$mode" "$act_sdtmp/1" "$act_sdtmp/2" || rc=$?
  ((st)) || st=$rc
  return "$st"
}

# An INT, TERM or HUP, on to the act running now, once: act's own (the first, here), or the one
# in a systemd container (sd_int). From then on, no other act starts.
act_forward() {
  act_stop=1 sd_stop=1
  if [[ -n ${act_child:-} ]]; then
    kill -INT "$act_child" 2>/dev/null || true
  else
    sd_int
  fi
}

# act_both's end, also an error's or a signal's: the container goes (its lifeline first), then
# act_both's files, then the lock, when this shell took it (by hand, act_both runs in
# act_logged's pipeline, whose shell frees it after the pipeline ends).
act_exit() {
  [[ -z ${act_sd_on:-} ]] || sd_down "$sd_name"
  [[ -z ${act_sdtmp:-} ]] || rm -rf "$act_sdtmp"
  [[ -z ${act_lock_mine:-} ]] || rm -rf "$base_home/act.lock"
}

# A run by hand keeps act's output, and what ran, for bana fix: in ~/.bana/<prefix>/ci,
# last.log and last.env. last.env's lines are KEY=VALUE (the rest of the line): sha, ref,
# dirty (the changed files, as git status names them: space-separated, C-quoted when a name
# has a space), tier, job, event (its file), network, act and bana (their versions), started
# and ended (Unix seconds), exit (act's), and stopped (1: Ctrl-C stopped it, so it did not
# fail). Both take their names when act ends (.part until then). act's output goes through
# tee, so bash stays, holding the lock, until act ends; its EXIT trap then frees the lock.
# The terminal gets act_view's lines, or with -v (or act's --json) act's output itself.
# Uses act_main's locals.
act_logged() { # ACT-ARGUMENT...
  local dir=$home/ci sha ref dirty v b='' started status stopped='' view=1 a
  [[ -z $verbose ]] || view=
  for a in "$@"; do case $a in --json | --json=[1tT]*) view= ;; esac; done
  mkdir -p "$dir"
  rm -f "$dir/last.report.md"
  sha=$(git -C "$root" rev-parse -q --verify HEAD 2>/dev/null) || true
  ref=$(git -C "$root" symbolic-ref -q HEAD 2>/dev/null) || true
  dirty=$(git -C "$root" -c core.quotePath=false status --porcelain 2>/dev/null |
    awk '{ p = substr($0, 4); i = index(p, " -> "); if (i) p = substr(p, i + 4); printf "%s%s", s, p; s = " " }') || true
  v=$(act --version 2>/dev/null | awk 'NR == 1 { print $NF }') || true
  # bana's own commit (a checkout's or a release's; none for a copy).
  b=$(bana_commit)
  started=$(date +%s)
  # Ctrl-C reaches act, which stops its jobs and ends; tee -i, the view and bash (trapping it)
  # wait for that, so the log ends as act's output does. With jobs that need systemd, act_both
  # in the pipeline passes it on to the act running then (its EXIT trap removes the container
  # before the pipeline ends, so before this shell frees the lock); last.systemd.log keeps all
  # that each container's act said.
  trap 'stopped=1' INT
  if [[ -n $act_sys ]]; then
    if {
      act_lock_mine=
      act_both "$@"
    } 2>&1 | tee -i "$dir/last.log.part" | act_view "$view"; then status=0; else status=${PIPESTATUS[0]}; fi
  elif act "$@" 2>&1 | tee -i "$dir/last.log.part" | act_view "$view"; then status=0; else status=${PIPESTATUS[0]}; fi
  trap - INT
  [[ -z ${act_sdtmp:-} ]] || rm -rf "$act_sdtmp"
  printf '%s\n' "sha=$sha" "ref=$ref" "dirty=$dirty" "tier=$tier" "job=${jobs[1]:-}" "event=$event" \
    "network=$net" "act=$v" "bana=$b" "started=$started" "ended=$(date +%s)" "exit=$status" \
    "stopped=${stopped:-0}" >"$dir/last.env.part"
  mv -f "$dir/last.log.part" "$dir/last.log"
  mv -f "$dir/last.env.part" "$dir/last.env"
  # The view said these already: each job without a place, and where act's output is.
  [[ -n $view ]] || act_unmapped "$dir/last.log"
  act_report "$dir"
  if ((status)) && [[ -z $stopped ]]; then
    [[ -n $view ]] || echo "act's output: $dir/last.log"
    say "bana fix: hand this failure to Claude Code on a fix branch"
  fi
  exit "$status"
}

# What bana ci shows by hand of act's text, all of which goes to last.log (lib/view.awk): a
# line as each job starts and ends, a failed step's last 20 lines, the plan's choice, why a job
# did not run (its label's place here, or its if:), bana's own lines and act's errors; then a
# count and the log's path. VIEW empty (-v, or act's --json): act's output as it comes. It
# ignores Ctrl-C, as tee -i does, so act's last lines still reach the terminal; and if the view
# cannot run, act's output goes on as it is (tee and act must never lose their reader).
# The last command of act_logged's pipeline, so a subshell of its own. Uses act_main's locals.
act_view() { # VIEW(1|'')
  local lf tf tty=''
  trap '' INT
  [[ -n $1 ]] || { cat; return; }
  [[ ! -t 1 ]] || tty=1
  lf=$(mktemp "${TMPDIR:-/tmp}/bana-view.XXXXXX") || { cat; return; }
  tf=$(mktemp "${TMPDIR:-/tmp}/bana-view.XXXXXX") || { rm -f "$lf"; cat; return; }
  # Neither may read the view's input, act's output.
  act -l -C "$root" -W "$wf" </dev/null >"$lf" 2>/dev/null || true
  act_platform_table </dev/null >"$tf" 2>/dev/null || true
  # (sd_awk: line by line, as act says them, also with mawk.)
  sd_awk -v list="$lf" -v table="$tf" -v only="${jobs[1]:-}" -v logfile="$dir/last.log" -v tty="$tty" \
    -f "$bana_root/lib/view.awk" || cat || true
  rm -f "$lf" "$tf"
}

# The CI report of the run (bana report last), when a bana-manager that makes one is here
# (none is built for it): last.report.md, and its table on the terminal.
act_report() { # DIR
  local b m='' opts=()
  for b in "$bana_root/bin/bana-manager" "$machine_dir/bana-manager" "${CARGO_TARGET_DIR:-$bana_root/manager/target}/release/bana-manager"; do
    if bm_has "$b" report; then m=$b; break; fi
  done
  [[ -n $m ]] || return 0
  [[ -z $conf_file ]] || opts+=(--conf "$conf_file")
  [[ -z $repo ]] || opts+=(--repo "$repo")
  if "$m" report --text "$1/last.log" --env "$1/last.env" ${opts[@]+"${opts[@]}"} --machine "$host" \
    >"$1/last.report.md.part" 2>/dev/null; then
    mv -f "$1/last.report.md.part" "$1/last.report.md"
    echo
    sed -n '/^| Standard |/,/^$/p' "$1/last.report.md"
    echo "The CI report: $1/last.report.md (bana report)"
  else
    rm -f "$1/last.report.md.part"
  fi
}

# The jobs act skipped for want of a place, when no act.platform key says so (a label bana
# does not know): a warning each, since the run still passes without them.
act_unmapped() { # LOG
  local keys job labels l known
  keys=" $(act_platform_table | cut -f1 | tr '\n' ' ') "
  # [workflow/job] ... Skipping unsupported platform -- Try running with `-P LABEL=...`
  # shellcheck disable=SC2016 # act's backquotes
  sed -n 's/^[^[]*\[\(.*\)\].*Skipping unsupported platform -- Try running with `-P \(.*\)=\.\.\.`.*/\1	\2/p' "$1" |
    awk -F'\t' '{ j = $1; sub(/.*\//, "", j); sub(/ +$/, "", j) } !(j in l) { o[++n] = j }
      !((j, $2) in s) { s[j, $2]; l[j] = l[j] (l[j] == "" ? "" : " ") $2 }
      END { for (i = 1; i <= n; i++) printf "%s\t%s\n", o[i], l[o[i]] }' |
    while IFS=$'\t' read -r job labels; do
      known=
      for l in $labels; do
        case $keys in *" $(lower <<<"$l") "*) known=1 ;; esac
      done
      [[ -n $known ]] || warn "not run here: $job (runs-on: $labels): see bana add"
    done
}
