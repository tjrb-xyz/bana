//! The daemon: bana's CI on push, on this machine. A project's [`Daemon`]
//! (in `~/.bana/<prefix>`) fetches the project's own clone, queues the pushes
//! the rules take ([`crate::watch`]), runs each through `bana ci` (act), one
//! build at a time, folds act's log into the build ([`crate::actlog`]) and
//! posts the commit statuses that say so through the GitHub CLI.
//!
//! Three tasks share one state: the watcher (fetch, list the heads, decide),
//! the runner (the gates, then one build; the registry's, for all the
//! projects, under `bana-manager daemon`) and the poster (statuses, in order,
//! the newest state per context). The page and the menu bar call [`Daemon`]'s
//! methods and read its [`Summary`] from a watch channel.
//!
//! A cancel (the page, the menu bar, daemon.timeout, a newer push, a stop)
//! climbs a ladder: SIGINT to act, 60 s, a second SIGINT, 30 s, then SIGKILL of
//! act's whole tree (20 s and 10 s when the daemon stops). After every build
//! the sweep ([`crate::sweep`]) ends the processes that carry its marker and
//! removes act's host workspaces, and after one that did not end on its own,
//! the job containers too. A build the daemon left running (a stop, a crash) is
//! ended at the next start, and run again once if nothing moved on.
//!
//! The owner makes a release from a build that passed
//! ([`Daemon::make_release`]), or pushes a tag, whose build at
//! `daemon.tag_tier` makes it. bana finds the previous release and the changes
//! since ([`crate::notes`]), makes its package ([`crate::package`]), asks, and
//! publishes on the owner's yes, never before ([`crate::release`]).
//!
//! A fix's rounds ([`crate::rounds`]) are builds too: one per failed job
//! (`bana ci <tier> -j <job>`), with the fix's ref and before, at the failing
//! commit (round 0, queued when the fix is made or registered) or at a
//! snapshot the MCP pushed to `refs/bana/fix/<sha7>/…` in src. They go to the
//! front of the queue, behind the running build, and post nothing: they count
//! as built nowhere, move no green head and are never superseded. act gets
//! `--action-offline-mode` and an empty GITHUB_TOKEN unless `fix.token = gh`,
//! since Claude's code runs in them. They are kept apart from the 100 builds,
//! until their fix goes or 14 days after its last round.
//!
//! Builds are also added at the back of the queue ([`Daemon::queue_build`]):
//! by `bana queue add`, by Claude, and by a label on a pull request, which the
//! watcher reads with gh after each fetch and takes off once the build is
//! queued. [`Daemon::queue_pending`] queues every branch nobody built.
//!
//! An issue of the owner's with the label `issue.label` goes to Claude Code,
//! unattended ([`issues`]): one at a time on the machine, beside the queue.
//!
//! One daemon serves every project on the machine ([`crate::registry`]):
//! each project added is one [`Daemon`], in `~/.bana/<prefix>`, and one
//! runner runs their builds, one at a time.
//!
//! Under the directory:
//! - `daemon/settings`: written by `bana add` (below); while it is there, the
//!   project is added;
//! - `daemon/paused`: there while the owner has paused the project's
//!   automatic builds (pushes);
//! - `src/`: the clone builds check out, with `refs/bana/green/*` pins;
//! - `state.json`: paused, the next id, the heads last seen, each ref's last
//!   green head, the queue (ids), whether GitHub takes our target_url, and the
//!   pushes not built;
//! - `builds/<id>/`: `build.json` ([`Record`]), `jobs.txt` (`act -l`),
//!   `event.json`, `act.jsonl` (act's lines, and bana's), `artifacts/`, and
//!   `secrets` (0600) while act runs; after a green build, `dist/`: what its
//!   jobs uploaded ([`crate::artifacts`]) with the project's installer, and
//!   `package/<tag>/`: a release's package. `workflow/` is the workflow act
//!   runs, with bana's step in each job, `out/` where those steps put what
//!   the jobs made, and `built/` what a green build keeps of it
//!   ([`crate::outputs`]);
//! - `act-cache/`: act's action cache;
//! - `daemon.lock`: locked (flock) while a daemon runs here;
//! - `vars`: optional, the owner's `KEY=value` lines for `vars.*`;
//! - `fix/`: the fixes Fix with Claude made in the owner's checkout
//!   ([`crate::fix`]): `<sha7>/`, the worktree, and `<sha7>.d/`, where the
//!   daemon keeps `rounds.json`.
//!   An issue handed to Claude ([`crate::issue`]) is one too, `issue-<n>`.
//! - `releases/`: `<tag>.json`, a release made from a build
//!   ([`crate::release`]); `<tag>.log`, what gh said when it was published,
//!   and `<tag>.notes.md`, what went on GitHub.
//!
//! JSON goes to a temporary file, is synced, then renamed over the old one.
//!
//! The settings are `key = value` lines; `#` starts a comment. A key not
//! below is an error. A project runs with the machine's file,
//! `~/.bana/daemon.d/settings` (`bana daemon install` writes it), then its
//! own, whose machine keys (port to command, but path) are left out
//! ([`settings_text`]).
//!
//! The project's:
//!
//!   repo              owner/repo (required)
//!   prefix            bana.conf's prefix (required)
//!   workflow          ci.yml
//!   tiers             quick nightly release (spaces or commas; empty: no tier)
//!   tier_input        tier
//!   daemon.branches   * !dependabot/* !renovate/*
//!   daemon.tags       (empty: no tags)
//!   daemon.tier       the first of tiers: branch pushes run it
//!   daemon.tag_tier   the last of tiers: tag pushes run it
//!   daemon.poll       30: seconds between fetches
//!   daemon.timeout    120: minutes of awake time a build may take (`90s`: seconds)
//!   daemon.supersede  queued, or running: a newer push cancels its ref's build
//!   daemon.token      gh (the jobs' GITHUB_TOKEN is gh's), or none (empty)
//!   daemon.label      bana: the label that queues a pull request's branch, at
//!                     daemon.tier or, as bana:nightly, another (none: no label)
//!   issue.label       the label that hands an issue of the owner's to Claude
//!                     Code ([`crate::issue`]; empty: no label does)
//!   issue.turns issue.budget_usd   100 and 10: where a run on an issue ends
//!   fix.rounds        5: rounds a fix may run after round 0 (More rounds adds as many)
//!   fix.token         none (rounds get an empty token and act's offline mode), or gh
//!   checkout          the owner's checkout (absolute), where Fix with Claude
//!                     makes its worktrees and branches (none: it cannot)
//!   path              PATH for its builds, when bana.conf sets one
//!   release.repo      owner/repo releases are published to (default: repo)
//!   split.repo        the public repository of `bana split` (docs/SPLIT.md),
//!                     which builds and releases a private repo (empty: off)
//!   split.ci          local (default), or github: builds but fix rounds run
//!                     on split.repo's GitHub Actions ([`Settings::remote`])
//!   split.logs        private (default): a remote run's public log has its
//!                     steps only; or public: its whole output too
//!   split.workflow    the git blob sha of split.repo's bana.yml
//!   split.key         the id of the deploy key split.repo reads repo with
//!
//! Only `bana split` writes the split.* keys and release.repo (`bana add`
//! keeps them): a commit's bana.conf never moves CI, logs or releases.
//!
//! The machine's:
//!
//!   port              8470: the page's port, which target_url links to
//!   host              this machine's name in descriptions (hostname -s)
//!   login             the GitHub user the daemon runs for (the event's sender)
//!   path              PATH for all it runs (default: its own PATH)
//!   tray              yes or no: the menu bar (yes on macOS)
//!   home              bana's home, where act.lock is (${BANA_HOME:-$HOME/.bana})
//!   git gh docker caffeinate bash   the programs (default: found on path)
//!   claude            Claude Code, when it is neither on path nor where its
//!                     installers put it
//!   script            the bin/bana builds run (daemon.d/bin/bana)
//!   bana_commit       the bana commit the snapshot is of, for a fix's brief
//!   command           a release's `bana` command: the daemon updates itself
//!                     with it (none for a checkout's daemon)
//!   retry recheck grace publish_timeout   seconds (`500ms`: milliseconds):
//!                     the first wait after a failed post (5), how often a held
//!                     queue looks again (10), between SIGTERM and SIGKILL (5),
//!                     and for `gh release create` (1800)
//!   ladder ladder_short   the cancel ladder's two waits (60 30; 20 10 when
//!                     the daemon stops)

use crate::actlog::{
    self, Build, BuildState, BuildView, Event, Report, Status, StatusState, Summary, Watcher,
};
use crate::deps;
use crate::fix;
use crate::notes;
use crate::package::{self, Package};
use crate::release::{self, Release};
use crate::rounds::{self, Ask, Round, RoundBuild, Rounds};
use crate::sweep;
use crate::watch::{
    self, Action, Built, Heads, Pending, Project, Pushed, Request, Rules, Supersede, Trigger,
};
use crate::{valid_repo, valid_tier, valid_workflow};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::task::JoinHandle;

mod issues;

/// Build directories kept; older ones go after each build. Fix rounds are
/// not counted.
const KEEP_BUILDS: usize = 100;
/// A fix's rounds are kept this long after its last one (seconds), or until
/// the fix goes.
const KEEP_ROUNDS: i64 = 14 * 86_400;
/// A round's long poll waits at most this long (seconds).
pub const ROUND_WAIT: u64 = 55;
/// A build's artifacts and files are kept this long (seconds), but for the
/// newest files of each branch and tier.
const KEEP_ARTIFACTS: i64 = 7 * 86_400;
/// How long `bana installer` may take.
const INSTALLER_TIMEOUT: u64 = 120;
/// The longest wait between tries to post statuses.
const RETRY_MAX: Duration = Duration::from_secs(300);
/// Pushes not built that state.json remembers.
const KEEP_SKIPPED: usize = 100;
/// A log page reads at most this much of act.jsonl.
const LOG_PAGE: u64 = 256 * 1024;
/// The label act's job containers carry, so a sweep finds them.
pub const LABEL: &str = "xyz.tjrb.bana";
/// Why a build stopped when the daemon did. The next start retries it once.
pub const INTERRUPTED: &str = "interrupted (bana restarted)";
/// Why the queue waits while the owner has paused the project's automatic
/// builds (and nothing else is queued).
pub const PAUSED: &str = "paused";

/// The labels are listed from this long (seconds) before the last listing:
/// GitHub's clock and this machine's may differ.
const LABEL_OVERLAP: i64 = 600;
/// How long a build added by hand waits for the fetch before it.
const FETCH_WAIT: Duration = Duration::from_secs(90);

/// The project's keys, in `<prefix>/daemon/settings` (`bana add`).
pub const PROJECT_KEYS: &[&str] = &[
    "repo",
    "prefix",
    "workflow",
    "tiers",
    "tier_input",
    "daemon.branches",
    "daemon.tags",
    "daemon.tier",
    "daemon.tag_tier",
    "daemon.poll",
    "daemon.timeout",
    "daemon.supersede",
    "daemon.token",
    "daemon.label",
    "issue.label",
    "issue.turns",
    "issue.budget_usd",
    "fix.rounds",
    "fix.token",
    "checkout",
    "path",
    "release.repo",
    "split.repo",
    "split.ci",
    "split.logs",
    "split.workflow",
    "split.key",
];

/// The machine's keys, in `daemon.d/settings` (`bana daemon install`).
pub const MACHINE_KEYS: &[&str] = &[
    "port",
    "host",
    "login",
    "path",
    "tray",
    "home",
    "git",
    "gh",
    "claude",
    "docker",
    "caffeinate",
    "bash",
    "script",
    "bana_commit",
    "command",
    "retry",
    "recheck",
    "ladder",
    "ladder_short",
    "grace",
    "publish_timeout",
];

/// Where the one daemon keeps its files, under bana's home: its settings,
/// its snapshot (`bana-manager`, `bin/`, `lib/`) and its daemon.lock. The dot
/// keeps it apart from the projects' prefixes.
pub const MACHINE_DIR: &str = "daemon.d";

/// The settings project `prefix` in `home` runs with: the machine's
/// (`daemon.d/settings`, none when missing), then the project's own without
/// the machine's keys (an older bana wrote them there), so its keys win.
pub fn settings_text(home: &Path, prefix: &str) -> Result<String, String> {
    let file = home.join(prefix).join("daemon/settings");
    let own = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let machine =
        std::fs::read_to_string(home.join(MACHINE_DIR).join("settings")).unwrap_or_default();
    Ok(merge_settings(&machine, &own))
}

/// `machine`'s lines, then `project`'s but those with a machine-only key.
pub fn merge_settings(machine: &str, project: &str) -> String {
    let mut text = machine.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for line in project.lines() {
        let key = line.split_once('=').map(|(k, _)| k.trim());
        if key.is_some_and(|k| MACHINE_KEYS.contains(&k) && !PROJECT_KEYS.contains(&k)) {
            continue;
        }
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The jobs' GITHUB_TOKEN (`daemon.token`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobToken {
    /// The GitHub CLI's token, as `bana ci` gives it.
    Gh,
    /// An empty one, so act does not ask gh itself.
    Empty,
}

/// Why a fix's round could not be asked for, or read.
#[derive(Debug, Clone, PartialEq)]
pub enum RoundError {
    /// No such fix, or round.
    Missing(String),
    /// The request does not say what to run.
    Bad(String),
    /// A limit, or the snapshot: `running` names a round that still runs.
    Refused { why: String, running: Option<u32> },
    /// git, or the disk, said no.
    Failed(String),
}

impl RoundError {
    fn refused(why: impl Into<String>) -> Self {
        Self::Refused {
            why: why.into(),
            running: None,
        }
    }
}

impl std::fmt::Display for RoundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(m) | Self::Bad(m) | Self::Failed(m) => f.write_str(m),
            Self::Refused { why, .. } => f.write_str(why),
        }
    }
}

impl From<fix::Error> for RoundError {
    fn from(e: fix::Error) -> Self {
        match e {
            fix::Error::Missing(m) => Self::Missing(m),
            fix::Error::NotFailed(m) | fix::Error::Refused(m) => Self::refused(m),
            fix::Error::Failed(m) => Self::Failed(m),
        }
    }
}

/// The daemon's settings file, read once at start.
#[derive(Debug, Clone)]
pub struct Settings {
    /// `~/.bana/<prefix>`.
    pub dir: PathBuf,
    pub repo: String,
    pub prefix: String,
    pub workflow: String,
    pub tiers: Vec<String>,
    pub tier_input: String,
    pub rules: Rules,
    pub poll: Duration,
    pub timeout: Duration,
    pub token: JobToken,
    /// `daemon.label`: the pull request label that queues a build.
    pub label: Option<String>,
    /// `issue.label`: the label that hands the owner's issue to Claude Code.
    pub issue_label: Option<String>,
    /// `issue.turns` and `issue.budget_usd`: where a run ends.
    pub issue_limits: crate::issue::Limits,
    /// `fix.rounds`: rounds a fix may run after round 0.
    pub fix_rounds: u32,
    /// `fix.token`: the rounds' GITHUB_TOKEN; an empty one also runs act offline.
    pub fix_token: JobToken,
    /// `release.repo`: where releases are published; `repo` when not set.
    pub release_repo: String,
    /// `split.repo`: the public repository that builds `repo` remotely.
    pub split_repo: Option<String>,
    /// `split.ci = github`: builds but fix rounds run on split.repo.
    pub split_github: bool,
    /// `split.logs`: `private` or `public`.
    pub split_logs: String,
    /// `split.workflow`: split.repo's bana.yml, as a git blob sha.
    pub split_workflow: Option<String>,
    /// `split.key`: the id of the deploy key split.repo reads repo with.
    pub split_key: Option<String>,
    pub port: u16,
    pub machine: String,
    pub login: String,
    pub path: String,
    pub tray: bool,
    /// bana's home: act.lock is here.
    pub home: PathBuf,
    /// The home was named (`home`, or BANA_HOME), so children get BANA_HOME.
    pub home_set: bool,
    pub git: String,
    pub gh: String,
    /// `claude`: Claude Code, when it is not found by itself.
    pub claude: Option<String>,
    pub docker: String,
    pub caffeinate: String,
    pub bash: String,
    pub script: PathBuf,
    /// The owner's checkout: fixes' worktrees and branches are made in it.
    pub checkout: Option<PathBuf>,
    /// The bana commit the snapshot is of.
    pub bana_commit: Option<String>,
    /// The environment the daemon started with; builds get only an allowlist of it.
    pub env: BTreeMap<String, String>,
    /// The first wait after a failed post; it doubles up to 5 minutes.
    pub retry: Duration,
    /// How often a queue held back by its gates looks again.
    pub recheck: Duration,
    /// The cancel ladder's waits: after the first SIGINT, then after the
    /// second, before act's whole tree is killed.
    pub ladder: [Duration; 2],
    /// The same when the daemon stops (launchd and systemd wait 60 s).
    pub ladder_short: [Duration; 2],
    /// How long the marker's processes have between SIGTERM and SIGKILL.
    pub grace: Duration,
    /// How long `gh release create` may take (it uploads every file).
    pub publish_timeout: Duration,
}

impl Settings {
    /// Project `prefix` in `home` (`~/.bana`): its settings on the machine's
    /// ([`settings_text`]), with the daemon's own environment.
    pub fn load(home: &Path, prefix: &str) -> Result<Self, String> {
        let text = settings_text(home, prefix)?;
        let s = Self::parse(&text, &home.join(prefix), std::env::vars().collect())?;
        if s.prefix != prefix {
            return Err(format!(
                "settings: prefix = {}, but the project is {prefix}",
                s.prefix
            ));
        }
        Ok(s)
    }

    pub fn parse(text: &str, dir: &Path, env: BTreeMap<String, String>) -> Result<Self, String> {
        let kv = pairs(text)?;
        let get = |k: &str| kv.get(k).copied();
        let or = |k: &str, d: &str| get(k).unwrap_or(d).to_string();
        let bad = |k: &str, what: &str| format!("settings: {k} = {what}");
        let repo = or("repo", "");
        if !valid_repo(&repo) {
            return Err(bad("repo", "owner/repo"));
        }
        let prefix = or("prefix", "");
        if !valid_tier(&prefix) {
            return Err(bad("prefix", "bana.conf's prefix"));
        }
        let workflow = or("workflow", "ci.yml");
        if !valid_workflow(&workflow) {
            return Err(bad("workflow", "a file in .github/workflows"));
        }
        let tiers = watch::patterns(get("tiers").unwrap_or("quick nightly release"));
        let tier_input = or("tier_input", "tier");
        if !tiers.iter().all(|t| valid_tier(t)) || !valid_tier(&tier_input) {
            return Err(bad("tiers and tier_input", "letters, digits, '_' and '-'"));
        }
        let tier = |k: &str, d: Option<&String>| {
            let t = get(k)
                .map(String::from)
                .or_else(|| d.cloned())
                .unwrap_or_default();
            if tiers.contains(&t) || tiers.is_empty() && t.is_empty() {
                Ok(t)
            } else {
                Err(bad(k, "one of tiers"))
            }
        };
        let rules = Rules {
            branches: watch::patterns(
                get("daemon.branches").unwrap_or("* !dependabot/* !renovate/*"),
            ),
            tags: watch::patterns(get("daemon.tags").unwrap_or("")),
            tier: tier("daemon.tier", tiers.first())?,
            tag_tier: tier("daemon.tag_tier", tiers.last())?,
            supersede: Supersede::parse(get("daemon.supersede").unwrap_or("queued"))
                .ok_or_else(|| bad("daemon.supersede", "queued or running"))?,
        };
        let poll = seconds(get("daemon.poll").unwrap_or("30"), 1)
            .ok_or_else(|| bad("daemon.poll", "seconds"))?;
        let timeout = match get("daemon.timeout").unwrap_or("120") {
            t if t.ends_with('s') => seconds(&t[..t.len() - 1], 1),
            t => seconds(t, 60),
        }
        .ok_or_else(|| bad("daemon.timeout", "minutes, or seconds with an s"))?;
        let token = match get("daemon.token").unwrap_or("gh") {
            "gh" => JobToken::Gh,
            "none" => JobToken::Empty,
            _ => return Err(bad("daemon.token", "gh or none")),
        };
        let label = match get("daemon.label").unwrap_or("bana") {
            "none" => None,
            l if valid_tier(l) => Some(l.to_string()),
            _ => return Err(bad("daemon.label", "letters, digits, '_' and '-', or none")),
        };
        let issue_label = match get("issue.label").unwrap_or("") {
            "" | "none" => None,
            l if valid_tier(l) => Some(l.to_string()),
            _ => return Err(bad("issue.label", "letters, digits, '_' and '-', or none")),
        };
        let issue_limits = crate::issue::Limits {
            turns: match get("issue.turns").unwrap_or("100").parse::<u32>() {
                Ok(n) if (1..=9999).contains(&n) => n,
                _ => return Err(bad("issue.turns", "a number from 1 to 9999")),
            },
            budget_usd: match get("issue.budget_usd").unwrap_or("10") {
                b if b.parse::<f64>().is_ok_and(|n| n > 0.0 && n < 10_000.0) => b.to_string(),
                _ => return Err(bad("issue.budget_usd", "dollars, like 10 or 2.50")),
            },
        };
        let fix_rounds = match get("fix.rounds").unwrap_or("5").parse::<u32>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => return Err(bad("fix.rounds", "a number from 1 to 100")),
        };
        let fix_token = match get("fix.token").unwrap_or("none") {
            "gh" => JobToken::Gh,
            "none" => JobToken::Empty,
            _ => return Err(bad("fix.token", "gh or none")),
        };
        let release_repo = match get("release.repo").unwrap_or("") {
            "" => repo.clone(),
            r if valid_repo(r) => r.to_string(),
            _ => return Err(bad("release.repo", "owner/repo")),
        };
        let split_repo = match get("split.repo").unwrap_or("") {
            "" => None,
            r if !valid_repo(r) => return Err(bad("split.repo", "owner/repo")),
            r if r.eq_ignore_ascii_case(&repo) => {
                return Err(bad("split.repo", "a public repository, not repo itself"))
            }
            r => Some(r.to_string()),
        };
        let split_github = match get("split.ci").unwrap_or("local") {
            "local" => false,
            "github" if split_repo.is_some() => true,
            "github" => return Err(bad("split.ci", "github needs split.repo")),
            _ => return Err(bad("split.ci", "local or github")),
        };
        let split_logs = match get("split.logs").unwrap_or("private") {
            l @ ("private" | "public") => l.to_string(),
            _ => return Err(bad("split.logs", "private or public")),
        };
        let hex40 =
            |v: &str| v.len() == 40 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let split_workflow = match get("split.workflow").unwrap_or("") {
            "" => None,
            w if hex40(w) => Some(w.to_string()),
            _ => return Err(bad("split.workflow", "a git blob sha")),
        };
        let split_key = get("split.key").filter(|k| !k.is_empty());
        if split_key.is_some_and(|k| !k.bytes().all(|b| b.is_ascii_digit())) {
            return Err(bad("split.key", "a deploy key's id"));
        }
        let Machine {
            port,
            machine,
            tray,
            home,
            home_set,
            recheck,
            path: _,
            command: _,
        } = Machine::from(&kv, &env)?;
        let wait = |k: &str, d: u64| {
            get(k)
                .map_or(Some(Duration::from_secs(d)), duration)
                .ok_or_else(|| bad(k, "seconds, or milliseconds with ms"))
        };
        let ladder = |k: &str, d: [u64; 2]| {
            let v: Vec<Duration> = match get(k) {
                Some(v) => v.split_whitespace().filter_map(duration).collect(),
                None => d.iter().map(|s| Duration::from_secs(*s)).collect(),
            };
            <[Duration; 2]>::try_from(v).map_err(|_| bad(k, "two waits, in seconds"))
        };
        let checkout = get("checkout").filter(|c| !c.is_empty()).map(PathBuf::from);
        if checkout.as_ref().is_some_and(|c| !c.is_absolute()) {
            return Err(bad("checkout", "an absolute path"));
        }
        let bana_commit = get("bana_commit").filter(|c| !c.is_empty());
        if bana_commit.is_some_and(|c| {
            !(7..=64).contains(&c.len()) || !c.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Err(bad("bana_commit", "a commit"));
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            repo,
            prefix,
            workflow,
            tiers,
            tier_input,
            rules,
            poll,
            timeout,
            token,
            label,
            issue_label,
            issue_limits,
            fix_rounds,
            fix_token,
            release_repo,
            split_repo,
            split_github,
            split_logs,
            split_workflow,
            split_key: split_key.map(String::from),
            port,
            machine,
            login: or("login", ""),
            path: get("path")
                .map(String::from)
                .or_else(|| env.get("PATH").cloned())
                .unwrap_or_else(|| "/usr/bin:/bin".into()),
            tray,
            home,
            home_set,
            git: or("git", "git"),
            gh: or("gh", "gh"),
            claude: get("claude").filter(|c| !c.is_empty()).map(String::from),
            docker: or("docker", "docker"),
            caffeinate: or("caffeinate", "caffeinate"),
            bash: or("bash", "bash"),
            script: get("script").map(PathBuf::from).unwrap_or_else(|| {
                dir.parent()
                    .unwrap_or(dir)
                    .join(MACHINE_DIR)
                    .join("bin/bana")
            }),
            checkout,
            bana_commit: bana_commit.map(String::from),
            env,
            retry: wait("retry", 5)?,
            recheck,
            ladder: ladder("ladder", [60, 30])?,
            ladder_short: ladder("ladder_short", [20, 10])?,
            grace: wait("grace", 5)?,
            publish_timeout: wait("publish_timeout", 30 * 60)?,
        })
    }

    /// The repository releases go to when it is not `repo` (`bana split`'s
    /// public one): their notes link nothing of `repo`.
    pub fn public_release(&self) -> Option<&str> {
        (!self.release_repo.eq_ignore_ascii_case(&self.repo)).then_some(self.release_repo.as_str())
    }

    /// Whether `tier` is one of the settings' (the empty one when they have none).
    fn known_tier(&self, tier: &str) -> Result<(), String> {
        if self.tiers.iter().any(|t| t == tier) || self.tiers.is_empty() && tier.is_empty() {
            Ok(())
        } else {
            Err(format!("tier: one of {}", self.tiers.join(", ")))
        }
    }

    /// Whether `req` builds on split.repo's GitHub Actions: `split.ci =
    /// github`, and not a fix round (Claude's snapshots build here alone).
    pub fn remote(&self, req: &Request) -> bool {
        self.split_github && self.split_repo.is_some() && !req.is_fix()
    }

    /// What `bana ci` needs to build `req` remotely (lib/split.sh
    /// split_remote): the repositories, the logs, what the guard checks,
    /// the seal key's directory, and the commit. None for a build here.
    fn split_env(&self, req: &Request) -> Vec<(String, String)> {
        let Some(public) = self.split_repo.as_ref().filter(|_| self.remote(req)) else {
            return Vec::new();
        };
        [
            ("BANA_SPLIT_REPO", public.clone()),
            ("BANA_SPLIT_PRIVATE", self.repo.clone()),
            ("BANA_SPLIT_LOGS", self.split_logs.clone()),
            (
                "BANA_SPLIT_WORKFLOW",
                self.split_workflow.clone().unwrap_or_default(),
            ),
            ("BANA_SPLIT_KEY", self.split_key.clone().unwrap_or_default()),
            (
                "BANA_SPLIT_HOME",
                self.dir.join("split").to_string_lossy().into_owned(),
            ),
            ("BANA_SPLIT_SHA", req.sha.clone()),
            ("BANA_SPLIT_REF", req.git_ref.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    /// What a build's `bana` runs with: nothing of the daemon's environment
    /// but this allowlist (act copies its whole environment into host jobs).
    fn child_env(&self, id: u64) -> Vec<(String, String)> {
        let mut env = vec![("PATH".to_string(), self.path.clone())];
        for k in [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "DOCKER_HOST",
        ] {
            if let Some(v) = self.env.get(k) {
                env.push((k.into(), v.clone()));
            }
        }
        if self.home_set {
            env.push(("BANA_HOME".into(), self.home.to_string_lossy().into()));
        }
        let src = self.dir.join("src").to_string_lossy().into_owned();
        env.push(("BANA_PROJECT_ROOT".into(), src));
        env.push(("BANA_ACT_LOCKED".into(), "1".into()));
        env.push(("BANA_BUILD".into(), format!("{}-{id}", self.prefix)));
        env
    }

    /// act's options for a build (after `bana ci … --`): no input from the pushed
    /// tree but the workflow, bana's secrets, and a label on every container.
    /// `out`: the directory bound into its containers ([`crate::outputs`]).
    fn act_flags(&self, id: u64, port: u16, out: Option<&Path>) -> Vec<String> {
        let vars = self.dir.join("vars");
        let vars = if vars.is_file() {
            vars.to_string_lossy().into_owned()
        } else {
            "/dev/null".into()
        };
        let cache = self.dir.join("act-cache").to_string_lossy().into_owned();
        // act splits these as a shell does. (lib/act.sh's act_sd reads the label.)
        let mut options = format!("--container-options=--label {LABEL}={}", self.prefix);
        if let Some(out) = out {
            let out = out.to_string_lossy().replace('\'', r"'\''");
            options.push_str(&format!(" --volume '{out}:{out}'"));
        }
        [
            "--json",
            "--rm",
            "--pull=false",
            "--secret-file",
            "secrets",
            "--env-file",
            "/dev/null",
            "--var-file",
            &vars,
            "--input-file",
            "/dev/null",
            "--container-daemon-socket",
            "-",
            &options,
            "--artifact-server-path",
            "artifacts",
            "--artifact-server-port",
            &port.to_string(),
            "--action-cache-path",
            &cache,
            "--env",
            &format!("GITHUB_RUN_ID={id}"),
            "--env",
            &format!("GITHUB_RUN_NUMBER={id}"),
            "--env",
            "BANA_DAEMON=1",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

fn seconds(s: &str, unit: u64) -> Option<Duration> {
    s.trim()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .map(|n| Duration::from_secs(n * unit))
}

/// `30` (seconds), or `500ms`.
fn duration(s: &str) -> Option<Duration> {
    match s.trim().strip_suffix("ms") {
        Some(ms) => ms
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Duration::from_millis),
        None => seconds(s, 1),
    }
}

/// The settings' `key = value` lines, the last of a key winning.
fn pairs(text: &str) -> Result<BTreeMap<&'static str, &str>, String> {
    let mut kv = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |what: String| format!("settings, line {}: {what}", n + 1);
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| at("not key = value".into()))?;
        let k = PROJECT_KEYS
            .iter()
            .chain(MACHINE_KEYS)
            .find(|x| **x == k.trim())
            .ok_or_else(|| at(format!("unknown key {}", k.trim())))?;
        kv.insert(*k, v.trim());
    }
    Ok(kv)
}

/// What the one daemon needs before any project: `daemon.d/settings`.
#[derive(Debug, Clone)]
pub struct Machine {
    pub port: u16,
    pub machine: String,
    pub tray: bool,
    /// bana's home: act.lock and the token are here.
    pub home: PathBuf,
    pub home_set: bool,
    /// How often a held queue looks again.
    pub recheck: Duration,
    /// PATH for what the daemon runs itself (the release check's curl, an
    /// upgrade).
    pub path: String,
    /// The release's `bana` command, which upgrades it ([`crate::upgrade`]).
    pub command: Option<PathBuf>,
}

impl Machine {
    /// `<home>/daemon.d/settings` (none: the defaults), with the daemon's
    /// own environment.
    pub fn load(home: &Path) -> Result<Self, String> {
        let file = home.join(MACHINE_DIR).join("settings");
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", file.display())),
        };
        let kv = pairs(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        Self::from(&kv, &std::env::vars().collect())
    }

    fn from(kv: &BTreeMap<&str, &str>, env: &BTreeMap<String, String>) -> Result<Self, String> {
        let get = |k: &str| kv.get(k).copied();
        let bad = |k: &str, what: &str| format!("settings: {k} = {what}");
        let port = match get("port").unwrap_or("8470").parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err(bad("port", "a port number")),
        };
        let tray = match get("tray").unwrap_or(if cfg!(target_os = "macos") {
            "yes"
        } else {
            "no"
        }) {
            "yes" | "true" | "1" => true,
            "no" | "false" | "0" => false,
            _ => return Err(bad("tray", "yes or no")),
        };
        let home_set = get("home").is_some() || env.contains_key("BANA_HOME");
        let home = get("home")
            .map(PathBuf::from)
            .or_else(|| env.get("BANA_HOME").map(PathBuf::from))
            .or_else(|| env.get("HOME").map(|h| Path::new(h).join(".bana")))
            .ok_or_else(|| bad("home", "a directory (no HOME here)"))?;
        let recheck = match get("recheck") {
            Some(r) => duration(r).ok_or_else(|| bad("recheck", "seconds"))?,
            None => Duration::from_secs(10),
        };
        Ok(Self {
            port,
            machine: get("host").map(String::from).unwrap_or_else(machine_name),
            tray,
            home,
            home_set,
            recheck,
            path: get("path")
                .map(String::from)
                .or_else(|| env.get("PATH").cloned())
                .unwrap_or_else(|| "/usr/bin:/bin".into()),
            command: get("command").filter(|c| !c.is_empty()).map(PathBuf::from),
        })
    }
}

/// This machine's short name, as descriptions say it (`mbp`).
pub fn machine_name() -> String {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this machine".into())
}

/// state.json's version: a change to it comes with a new one. A daemon
/// refuses a state.json of a newer bana (a downgrade) rather than drop what
/// it does not know.
pub const STATE_VERSION: u32 = 1;

/// state.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// [`STATE_VERSION`] when written.
    pub version: u32,
    /// The owner paused automatic builds: `daemon/paused` says so, and this
    /// mirrors it. Never written here; an older bana's is moved there.
    #[serde(skip_serializing)]
    pub paused: bool,
    pub next_id: u64,
    /// The heads last seen.
    pub heads: Heads,
    /// Each ref's last green head (pinned as [`watch::green_pin`] in src).
    pub green: Heads,
    /// Queued builds, the next first.
    pub queue: Vec<u64>,
    /// GitHub took a status with our target_url (or has not refused one yet).
    pub target_url_ok: bool,
    /// The heads were recorded once: the first start builds nothing.
    pub first_start_done: bool,
    /// Pushes not built, the newest last.
    pub skipped: Vec<Skipped>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            paused: false,
            next_id: 1,
            heads: Heads::new(),
            green: Heads::new(),
            queue: Vec::new(),
            target_url_ok: true,
            first_start_done: false,
            skipped: Vec::new(),
        }
    }
}

/// A push the rules left out: `skip marker`, or `no workflow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skipped {
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub sha: String,
    pub why: String,
    pub at: i64,
}

/// A status a build wants on GitHub, and whether it got there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Posting {
    pub state: StatusState,
    pub description: String,
    /// When it was wanted, across builds: statuses go out in this order.
    pub seq: u64,
    pub posted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// build.json: what was asked for, what act did, and the statuses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    #[serde(flatten)]
    pub request: Request,
    #[serde(flatten)]
    pub build: Build,
    /// `bana`, or `bana <tier>` ([`Report::new`]).
    pub context_prefix: String,
    /// `before` is not an ancestor of the commit.
    pub forced: bool,
    /// act's pid, and when it started (`ps -o lstart=`).
    pub pid: Option<u32>,
    pub pid_start: Option<String>,
    /// act's artifact server port.
    pub port: Option<u16>,
    /// By context.
    pub statuses: BTreeMap<String, Posting>,
    /// The CI report's rows (report.md's table), once the build ended.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub standards: Vec<crate::report::Row>,
    /// What a green build's jobs uploaded, in `dist/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dist: Option<Dist>,
    /// What a green build's jobs made, in `built/` ([`crate::outputs`]): no
    /// files when they made none; none when bana did not look, or the
    /// workflow uploads its own programs or packages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built: Option<Dist>,
    /// It built on `bana split`'s public repository: the run, from the
    /// builder's `remote.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<actlog::Remote>,
}

/// A build's `dist/`: the files its jobs uploaded, and the project's
/// installer for them. A problem never changes the build's result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dist {
    pub files: Vec<DistEntry>,
    /// Why nothing was collected, or why the installer is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Pruned: the build is more than a week old.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl Dist {
    /// Files there to download: none once removed.
    pub fn available(&self) -> &[DistEntry] {
        if self.removed {
            &[]
        } else {
            &self.files
        }
    }

    /// The files of a release: those SHA256SUMS lists, and itself.
    pub fn release_files(&self) -> impl Iterator<Item = &DistEntry> {
        self.available().iter().filter(|f| f.release)
    }

    /// It has files for a release: SHA256SUMS lists some.
    fn has_release(&self) -> bool {
        self.release_files().any(|f| f.name == "SHA256SUMS")
            && self.release_files().any(|f| f.name != "SHA256SUMS")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DistEntry {
    pub name: String,
    pub bytes: u64,
    /// `linux-x64`…: an archive the installer installs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// In SHA256SUMS: a release's file (release.files, and the installer).
    pub release: bool,
}

impl From<&DistEntry> for package::File {
    fn from(f: &DistEntry) -> Self {
        Self {
            name: f.name.clone(),
            bytes: f.bytes,
            platform: f.platform.clone(),
        }
    }
}

/// Lines of one build's log, from a byte offset in act.jsonl.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogPage {
    /// Where the next page starts.
    pub next: u64,
    pub lines: Vec<LogLine>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogLine {
    /// Unix seconds.
    pub t: Option<i64>,
    /// The job's key; none for bana's and act's own lines.
    pub job: Option<String>,
    pub step: Option<String>,
    pub msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

struct Running {
    id: u64,
    since: Instant,
    cancel: mpsc::UnboundedSender<String>,
}

struct Inner {
    state: State,
    records: BTreeMap<u64, Record>,
    running: Option<Running>,
    watcher: Watcher,
    /// Why the queue waits (paused, Docker, the lock), when no build runs.
    waiting: Option<String>,
    /// The last [`Posting::seq`] handed out.
    seq: u64,
    /// Each branch with the branches its builds wait for, as BRANCH-DEP.md
    /// says ([`Shared::read_deps`]): neither merged nor deleted ones.
    deps: deps::Table,
    /// The branches' own copies of that file, by head.
    dep_files: BTreeMap<String, deps::Table>,
    /// Fetches done, and whether one runs now ([`Daemon::fetch`]).
    polls: u64,
    polling: bool,
    stopping: bool,
    /// releases/<tag>.json, by tag ([`crate::release`]).
    releases: BTreeMap<String, Release>,
}

struct Shared {
    settings: Settings,
    inner: Mutex<Inner>,
    summary: tokio::sync::watch::Sender<Summary>,
    poll: Notify,
    /// Wakes the runner: this daemon's own, or the registry's, which all
    /// the projects share.
    run: Arc<Notify>,
    /// Counts the summaries published, the registry's across its projects
    /// (the menu bar follows it).
    changed: tokio::sync::watch::Sender<u64>,
    /// The first fetch waits this long (the registry staggers its projects').
    first_poll: Duration,
    post: Notify,
    post_now: Notify,
    /// Counts the changes to rounds.json files: a round's long poll waits on it.
    rounds: tokio::sync::watch::Sender<u64>,
    /// A release's previous release and changes are to be found.
    seed: Notify,
    /// Wakes the issuer; and stops the Claude Code it runs.
    issues: Notify,
    issue_stop: Notify,
    /// Claude Code runs with it, one at a time on the machine; the first to
    /// wait goes first. An upgrade of bana takes it too.
    turn: Arc<Semaphore>,
    /// One package is made at a time ([`Shared::make_package`]).
    packaging: tokio::sync::Mutex<()>,
    stop: tokio::sync::watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// daemon.lock, locked while this daemon runs ([`claim`]).
    claimed: Mutex<Option<std::fs::File>>,
}

/// The running daemon. The HTTP routes and the menu bar call these.
#[derive(Clone)]
pub struct Daemon(Arc<Shared>);

impl Daemon {
    /// Reads state.json and the builds, then starts the watcher, the runner and
    /// the poster. The clone (`src`) must exist: `bana add` makes it.
    pub async fn start(settings: Settings) -> Result<Self, String> {
        let d = Self::start_in(
            settings,
            Arc::new(Notify::new()),
            tokio::sync::watch::Sender::new(0),
            Arc::new(Semaphore::new(1)),
            Duration::ZERO,
        )
        .await?;
        let runner = tokio::spawn(d.0.clone().runner());
        d.0.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(runner);
        Ok(d)
    }

    /// As [`Self::start`], but with no runner of its own: the registry's
    /// runs its builds ([`Self::next_build`]), and `run` wakes it. `changed`
    /// counts its summaries; `turn` is the machine's one Claude Code at a time;
    /// its first fetch waits `first_poll`.
    pub async fn start_in(
        settings: Settings,
        run: Arc<Notify>,
        changed: tokio::sync::watch::Sender<u64>,
        turn: Arc<Semaphore>,
        first_poll: Duration,
    ) -> Result<Self, String> {
        let dir = settings.dir.clone();
        if !dir.join("src/.git").exists() {
            return Err(format!(
                "no clone at {}: run bana add in the project's checkout",
                dir.join("src").display()
            ));
        }
        for d in ["builds", "act-cache"] {
            std::fs::create_dir_all(dir.join(d)).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let claimed = claim(&dir).await?;
        let mut state: State = match std::fs::read(dir.join("state.json")) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("state.json: {e}"))?,
            Err(_) => State::default(),
        };
        if state.version > STATE_VERSION {
            return Err(format!(
                "state.json is a newer bana's (version {}, this bana reads {STATE_VERSION}): bana upgrade",
                state.version
            ));
        }
        // The pause is daemon/paused's; an older bana kept it in state.json.
        let flag = dir.join("daemon/paused");
        if state.paused && !flag.exists() {
            if let Err(e) = std::fs::write(&flag, "") {
                eprintln!("bana daemon: {}: {e}", flag.display());
            }
        }
        state.paused = flag.exists();
        let mut records = BTreeMap::new();
        for e in std::fs::read_dir(dir.join("builds"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Some(id) = e.file_name().to_str().and_then(|n| n.parse::<u64>().ok()) else {
                continue;
            };
            match std::fs::read(e.path().join("build.json"))
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Record>(&b).map_err(|e| e.to_string()))
            {
                Ok(r) if r.request.id == id => {
                    records.insert(id, r);
                }
                Ok(_) => eprintln!("bana daemon: builds/{id}/build.json: another id"),
                Err(e) => eprintln!("bana daemon: builds/{id}/build.json: {e}"),
            }
        }
        // A build is saved before state.json counts it (a crash between the two).
        if let Some(last) = records.keys().next_back() {
            state.next_id = state.next_id.max(last + 1);
        }
        let seq = records
            .values()
            .flat_map(|r| r.statuses.values().map(|p| p.seq))
            .max()
            .unwrap_or(0);
        // A publish the last daemon ran did not finish: Publish again cleans up.
        let mut releases = release::load(&dir);
        for r in releases.values_mut() {
            if release::interrupted(r) {
                eprintln!("bana daemon: publishing {} was interrupted", r.tag);
                release::save(&dir, r);
            }
            // bana split moved the releases since: bana's own notes are written again
            // for the repository they go to now (the owner's wait for Publish).
            let open = !matches!(
                r.state,
                release::State::Publishing | release::State::Published
            );
            let git = r.notes.as_ref().is_none_or(|n| n.source == "git");
            if open
                && git
                && release::moved(r, settings.public_release(), &settings.repo, now()).is_some()
            {
                eprintln!(
                    "bana daemon: {}'s notes are for {} now",
                    r.tag, settings.release_repo
                );
                release::save(&dir, r);
            }
        }
        let summary = tokio::sync::watch::Sender::new(Summary::default());
        let (stop, _) = tokio::sync::watch::channel(false);
        let shared = Arc::new(Shared {
            settings,
            inner: Mutex::new(Inner {
                state,
                records,
                running: None,
                watcher: Watcher {
                    docker: true,
                    ..Watcher::default()
                },
                waiting: None,
                seq,
                deps: deps::Table::new(),
                dep_files: BTreeMap::new(),
                polls: 0,
                polling: false,
                stopping: false,
                releases,
            }),
            summary,
            poll: Notify::new(),
            run,
            changed,
            first_poll,
            post: Notify::new(),
            post_now: Notify::new(),
            rounds: tokio::sync::watch::Sender::new(0),
            seed: Notify::new(),
            issues: Notify::new(),
            turn,
            issue_stop: Notify::new(),
            packaging: tokio::sync::Mutex::new(()),
            stop,
            tasks: Mutex::new(Vec::new()),
            claimed: Mutex::new(Some(claimed)),
        });
        let heads = shared.lock().state.heads.clone();
        shared.read_deps(&heads).await;
        shared.recover().await;
        shared.recover_issues().await;
        {
            let inner = shared.lock();
            shared.publish(&inner);
        }
        shared.post.notify_one();
        let tasks = vec![
            tokio::spawn(shared.clone().watcher()),
            tokio::spawn(shared.clone().poster()),
            tokio::spawn(shared.clone().seeder()),
            tokio::spawn(shared.clone().issuer()),
        ];
        *shared.tasks.lock().unwrap_or_else(|e| e.into_inner()) = tasks;
        Ok(Self(shared))
    }

    pub fn settings(&self) -> &Settings {
        &self.0.settings
    }

    /// The summary as it changes (the menu bar).
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<Summary> {
        self.0.summary.subscribe()
    }

    /// The summary last published (`GET /ci/v1/projects`).
    pub fn published(&self) -> Summary {
        self.0.summary.borrow().clone()
    }

    /// The summary now (`GET /ci/v1/local`).
    pub fn summary(&self) -> Summary {
        let inner = self.0.lock();
        self.0.publish(&inner);
        self.0.summary.borrow().clone()
    }

    /// The heads last fetched: the refs Run now may name.
    pub fn heads(&self) -> Heads {
        self.0.lock().state.heads.clone()
    }

    /// Pushes not built (skip markers, no workflow), the newest last.
    pub fn skipped(&self) -> Vec<Skipped> {
        self.0.lock().state.skipped.clone()
    }

    /// The history, newest first: builds older than `before` (all when none),
    /// at most `limit` (up to 100).
    pub fn builds(&self, before: Option<u64>, limit: usize) -> Vec<BuildView> {
        let inner = self.0.lock();
        inner
            .records
            .values()
            .rev()
            .filter(|r| before.is_none_or(|b| r.request.id < b))
            .take(limit.min(KEEP_BUILDS))
            .map(|r| self.0.view(&inner, r))
            .collect()
    }

    /// One build: build.json, with the jobs `act -l` listed and its compare link.
    pub fn build(&self, id: u64) -> Option<Value> {
        let mut v = serde_json::to_value(self.0.lock().records.get(&id)?).ok()?;
        let dir = self.0.build_dir(id);
        let list = std::fs::read_to_string(dir.join("jobs.txt")).unwrap_or_default();
        v["listed"] = json!(actlog::parse_list(&list));
        let event: Value = std::fs::read(dir.join("event.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        v["compare"] = event["compare"].clone();
        if v["dist"].is_object() {
            v["dist"]["dir"] = json!(dir.join("dist"));
        }
        Some(v)
    }

    /// A file of build `id`'s dist/ or built/, when its record lists it and it is
    /// still there; none for anything else.
    pub fn file(&self, id: u64, name: &str) -> Option<PathBuf> {
        let inner = self.0.lock();
        let rec = inner.records.get(&id)?;
        let has = |d: &Option<Dist>| {
            d.as_ref()
                .is_some_and(|d| d.available().iter().any(|f| f.name == name))
        };
        let of = match () {
            _ if has(&rec.dist) => "dist",
            _ if has(&rec.built) => "built",
            _ => return None,
        };
        let path = self.0.build_dir(id).join(of).join(name);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        meta.file_type().is_file().then_some(path)
    }

    /// A build's CI report, as its end wrote it: report.md and its rows.
    /// An ended build without one (it ended just now, or while the daemon
    /// was down, or before bana wrote reports) gets it written now. None
    /// for a build not there; `Some(None)` for one that has not ended.
    pub async fn ci_report(&self, id: u64) -> Option<Option<crate::report::Report>> {
        let ended = self.0.lock().records.get(&id)?.build.state.finished();
        let dir = self.0.build_dir(id);
        if let Some(r) = crate::report::read_written(&dir) {
            return Some(Some(r));
        }
        if ended {
            self.0.write_report(id).await;
        }
        Some(crate::report::read_written(&dir))
    }

    /// A build's log lines from byte `from` of act.jsonl: one job's (by key), or all.
    pub fn log(&self, id: u64, job: Option<&str>, from: u64) -> Result<LogPage, String> {
        if !self.0.lock().records.contains_key(&id) {
            return Err(format!("no build {id}"));
        }
        let path = self.0.build_dir(id).join("act.jsonl");
        let mut f = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(_) => {
                return Ok(LogPage {
                    next: 0,
                    lines: vec![],
                })
            }
        };
        f.seek(SeekFrom::Start(from)).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        Read::by_ref(&mut f)
            .take(LOG_PAGE)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        // Whole lines only; the rest comes with the next page.
        let whole = buf.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
        if whole == 0 && buf.len() as u64 == LOG_PAGE {
            // One line longer than a page: it is left out, or the log would
            // never get past it.
            let (mut n, mut chunk) = (0u64, vec![0; 64 * 1024]);
            let end = loop {
                let got = f.read(&mut chunk).map_err(|e| e.to_string())?;
                if got == 0 {
                    break false;
                }
                if let Some(i) = chunk[..got].iter().position(|&c| c == b'\n') {
                    n += i as u64 + 1;
                    break true;
                }
                n += got as u64;
            };
            if end {
                return Ok(LogPage {
                    next: from + LOG_PAGE + n,
                    lines: vec![LogLine {
                        t: None,
                        job: None,
                        step: None,
                        msg: format!("(a line of {} bytes, left out)", LOG_PAGE + n),
                        result: None,
                    }],
                });
            }
        }
        let text = String::from_utf8_lossy(&buf[..whole]);
        let lines = text
            .lines()
            .filter_map(|l| match actlog::parse_line(l) {
                Event::Job(l) if job.is_none_or(|j| j == l.key) => {
                    let marker = l.output
                        || l.step_result.is_some()
                        || l.job_result.is_some()
                        || l.msg.contains("⭐ Run ")
                        || l.level == "error";
                    marker.then(|| LogLine {
                        t: l.time,
                        job: Some(l.key.clone()),
                        step: l.step.clone(),
                        msg: l.msg.clone(),
                        result: l.step_result.clone().or(l.job_result.clone()),
                    })
                }
                Event::Text { msg, .. } if job.is_none() => Some(LogLine {
                    t: None,
                    job: None,
                    step: None,
                    msg,
                    result: None,
                }),
                Event::Cancel(msg) if job.is_none() => Some(LogLine {
                    t: None,
                    job: None,
                    step: None,
                    msg,
                    result: Some("cancelled".into()),
                }),
                _ => None,
            })
            .collect();
        Ok(LogPage {
            next: from + whole as u64,
            lines,
        })
    }

    /// Run now: `git_ref` (a head last fetched: `refs/heads/main`, or `main`)
    /// at `tier`, at the front of the queue; with `job`, only that job and the
    /// jobs it needs (`bana ci -j`).
    pub fn run_now(&self, git_ref: &str, tier: &str, job: Option<&str>) -> Result<u64, String> {
        self.0.settings.known_tier(tier)?;
        let mut inner = self.0.lock();
        let (git_ref, sha) = [
            git_ref.to_string(),
            format!("refs/heads/{git_ref}"),
            format!("refs/tags/{git_ref}"),
        ]
        .into_iter()
        .find_map(|r| inner.state.heads.get(&r).map(|sha| (r, sha.clone())))
        .ok_or_else(|| format!("no branch or tag {git_ref} here"))?;
        let id = self.0.enqueue(
            &mut inner,
            Request {
                trigger: Trigger::Manual,
                git_ref,
                sha,
                tier: tier.to_string(),
                job: job.map(str::to_string),
                ..Request::default()
            },
            true,
        );
        drop(inner);
        self.0.run.notify_one();
        Ok(id)
    }

    /// Fetches, and waits until that is done: a push made just before is seen.
    async fn fetch(&self) -> Result<(), String> {
        let want = {
            let inner = self.0.lock();
            // One that runs now may have asked GitHub before that push.
            inner.polls + 1 + u64::from(inner.polling)
        };
        self.0.poll.notify_one();
        let since = Instant::now();
        loop {
            {
                let inner = self.0.lock();
                if inner.polls >= want {
                    return match &inner.watcher.fetch_error {
                        Some(e) => Err(format!("cannot fetch {}: {e}", self.0.settings.repo)),
                        None => Ok(()),
                    };
                }
                if inner.stopping || since.elapsed() > FETCH_WAIT {
                    return Err(format!("{} was not fetched", self.0.settings.repo));
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Adds a build of `git_ref`'s head (`main`, or `refs/heads/main`), as
    /// fetched now, at the back of the queue: at `tier`, else the one its
    /// pushes run. It runs even if that commit was built; one that waits or
    /// runs already is given instead (`true`). `asked`: who asked, when not
    /// the owner here, for whom only the branches the rules take build.
    pub async fn queue_build(
        &self,
        git_ref: &str,
        tier: Option<&str>,
        asked: Option<&str>,
    ) -> Result<(u64, bool), String> {
        self.fetch().await?;
        let s = &self.0.settings;
        let mut inner = self.0.lock();
        let (git_ref, sha) = [
            git_ref.to_string(),
            format!("refs/heads/{git_ref}"),
            format!("refs/tags/{git_ref}"),
        ]
        .into_iter()
        .find_map(|r| inner.state.heads.get(&r).map(|sha| (r, sha.clone())))
        .ok_or_else(|| format!("no branch or tag {git_ref} on {}: push it first", s.repo))?;
        let rule = s.rules.tier_for(&git_ref);
        if asked.is_some() && (rule.is_none() || watch::is_tag(&git_ref)) {
            return Err(format!(
                "{} is not a branch daemon.branches builds here: only the owner can queue it",
                watch::short_ref(&git_ref)
            ));
        }
        let tier = match (tier, rule) {
            (Some(t), _) => t.to_string(),
            (None, Some(t)) => t.to_string(),
            (None, None) if watch::is_tag(&git_ref) => s.rules.tag_tier.clone(),
            (None, None) => s.rules.tier.clone(),
        };
        s.known_tier(&tier)?;
        let queued = self.0.queue_one(
            &mut inner,
            Request {
                trigger: Trigger::Queue,
                git_ref,
                sha,
                tier,
                asked: asked.map(String::from),
                ..Request::default()
            },
        );
        drop(inner);
        self.0.run.notify_one();
        Ok(queued)
    }

    /// The branches nobody built, the oldest head first ([`watch::pending`]),
    /// but not a head with a skip marker, or without the workflow.
    pub async fn pending(&self) -> Result<Vec<Pending>, String> {
        let s = &self.0;
        let format = format!("--format={}", watch::BRANCHES_FORMAT);
        let refs = "refs/remotes/origin";
        let listing = s
            .git(&["for-each-ref", "--sort=committerdate", &format, refs], 30)
            .await?;
        // A clone whose default branch is unknown leaves no branch out as merged.
        let head = "refs/remotes/origin/HEAD";
        let merged = format!("--merged={head}");
        let merged = s
            .git(&["for-each-ref", &merged, "--format=%(refname)", refs], 30)
            .await
            .unwrap_or_default();
        let default = s
            .git(&["symbolic-ref", "--quiet", head], 30)
            .await
            .unwrap_or_default();
        let default = default.trim().trim_start_matches("refs/remotes/origin/");
        let found = {
            let inner = s.lock();
            watch::pending(
                &listing,
                &merged,
                default,
                &s.settings.rules,
                &built(&inner.records),
                &busy(&inner),
            )
        };
        let mut out = Vec::new();
        for p in found {
            let head = s.read_head(&p.sha).await?;
            if head.workflow && !watch::has_skip_marker(&head.message) {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Queues every branch nobody built, as if it were pushed now, the oldest
    /// head first: a newer push replaces its build, and a pause holds it.
    pub async fn queue_pending(&self) -> Result<Vec<(u64, Pending)>, String> {
        let found = self.pending().await?;
        let mut inner = self.0.lock();
        let mut out = Vec::new();
        for p in found {
            // It moved, or was queued or built, while git was read.
            let still = inner.state.heads.get(&p.git_ref) == Some(&p.sha)
                && !built(&inner.records).contains(&p.sha, &p.tier)
                && !busy(&inner)
                    .iter()
                    .any(|q| q.is_whole() && q.sha == p.sha && q.tier == p.tier);
            if !still {
                continue;
            }
            let id = self.0.enqueue(
                &mut inner,
                Request {
                    git_ref: p.git_ref.clone(),
                    sha: p.sha.clone(),
                    tier: p.tier.clone(),
                    ..Request::default()
                },
                false,
            );
            out.push((id, p));
        }
        drop(inner);
        self.0.run.notify_one();
        Ok(out)
    }

    /// The queued builds in the order they run, each with what holds it: the
    /// project's pause, or a branch it depends on.
    pub fn line(&self) -> Vec<(Request, Option<String>)> {
        let inner = self.0.lock();
        inner
            .state
            .queue
            .iter()
            .filter_map(|id| inner.records.get(id))
            .map(|r| {
                let held = self.0.held(&inner, &r.request);
                (r.request.clone(), held)
            })
            .collect()
    }

    /// What build `id` was asked to build.
    pub fn request(&self, id: u64) -> Option<Request> {
        self.0.lock().records.get(&id).map(|r| r.request.clone())
    }

    /// The place of the build that would start next ([`Request::place`]).
    pub fn next_place(&self) -> Option<(u8, i64)> {
        let inner = self.0.lock();
        let id = self.0.next_up(&inner)?;
        inner.records.get(&id).map(|r| r.request.place())
    }

    /// A new build of a build's commit, tier, before and job (a one-job build's),
    /// at the front of the queue; it runs even if that commit was built.
    pub fn rerun(&self, id: u64) -> Result<u64, String> {
        let mut inner = self.0.lock();
        let r = inner
            .records
            .get(&id)
            .ok_or_else(|| format!("no build {id}"))?;
        if !r.build.state.finished() {
            return Err(format!("build {id} has not finished"));
        }
        if let Some(fix) = &r.request.fix {
            return Err(format!(
                "build {id} is a round of fix {fix}: its rounds run through Claude's run_jobs"
            ));
        }
        let req = Request {
            trigger: Trigger::Rerun,
            git_ref: r.request.git_ref.clone(),
            sha: r.request.sha.clone(),
            tier: r.request.tier.clone(),
            before: r.request.before.clone(),
            job: r.request.job.clone(),
            ..Request::default()
        };
        let new = self.0.enqueue(&mut inner, req, true);
        drop(inner);
        self.0.run.notify_one();
        Ok(new)
    }

    /// Removes a queued build, or cancels the running one with `reason`
    /// (`cancelled from the menu bar`).
    pub fn cancel(&self, id: u64, reason: &str) -> Result<(), String> {
        let mut inner = self.0.lock();
        if inner.state.queue.contains(&id) {
            self.0.unqueue(&mut inner, id);
            self.0.save_state(&inner.state);
            self.0.publish(&inner);
            return Ok(());
        }
        match &inner.running {
            Some(r) if r.id == id => {
                let _ = r.cancel.send(reason.to_string());
                Ok(())
            }
            _ => Err(format!("build {id} is not queued or running")),
        }
    }

    /// Pause or resume automatic builds (pushes, and their retries): they
    /// queue, and wait. Fetching goes on, and Run now, reruns and a fix's
    /// rounds still build. `daemon/paused` says so, for `bana pause`.
    pub fn set_paused(&self, paused: bool) {
        let flag = self.0.paused_flag();
        // The file and the state change together: a scan's read is not between.
        let mut inner = self.0.lock();
        let written = if paused {
            flag.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::write(&flag, ""))
        } else {
            std::fs::remove_file(&flag).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })
        };
        if let Err(e) = written {
            eprintln!("bana daemon: {}: {e}", flag.display());
        }
        inner.state.paused = paused;
        self.0.publish(&inner);
        drop(inner);
        self.0.run.notify_one();
    }

    /// Reads `daemon/paused` again: `bana pause` and `bana resume` change it.
    pub fn reload_paused(&self) {
        let mut inner = self.0.lock();
        let paused = self.0.paused_flag().exists();
        if inner.state.paused != paused {
            inner.state.paused = paused;
            self.0.publish(&inner);
            drop(inner);
            self.0.run.notify_one();
        }
    }

    /// Whether the owner paused automatic builds.
    pub fn paused(&self) -> bool {
        self.0.lock().state.paused
    }

    /// Fetch now, and try posting again now.
    pub fn poll_now(&self) {
        self.0.poll.notify_one();
        self.0.post_now.notify_one();
    }

    /// Drops every queued build; says how many.
    pub fn clear_queue(&self) -> usize {
        let mut inner = self.0.lock();
        let ids = inner.state.queue.clone();
        for id in &ids {
            self.0.unqueue(&mut inner, *id);
        }
        self.0.save_state(&inner.state);
        self.0.publish(&inner);
        ids.len()
    }

    /// Each build's statuses: how many were posted, and how many wait to be
    /// (not those a newer build of the commit took over). For the history.
    pub fn statuses(&self) -> BTreeMap<u64, (usize, usize)> {
        let inner = self.0.lock();
        let waiting = to_post(&inner);
        inner
            .records
            .iter()
            .map(|(id, r)| {
                let posted = r.statuses.values().filter(|p| p.posted).count();
                (
                    *id,
                    (posted, waiting.iter().filter(|(w, _)| w == id).count()),
                )
            })
            .collect()
    }

    /// The releases, the newest first: `GET /ci/v1/releases`.
    pub fn releases(&self) -> Vec<Value> {
        let inner = self.0.lock();
        let mut all: Vec<&Release> = inner.releases.values().collect();
        all.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        all.into_iter()
            .map(|r| {
                json!({"tag": r.tag, "state": r.state, "build": r.build, "sha": r.sha,
                    "reason": r.reason, "url": r.url, "updated_at": r.updated_at})
            })
            .collect()
    }

    /// All bana knows of release `tag`, without asking GitHub: the page's
    /// card, and Claude's release_context. `previous` is null until found,
    /// and its `tag` null for a first release; `files` are those a release
    /// uploads: the package's, in `dir`, or the build's own until it is made
    /// (`package`: whether it is, and why not); `tested` is the build's CI report
    /// table, as `## Tested` will have it; `title` is the one Publish gives.
    /// When git could not read the changes, local tags stood in for gh, or
    /// the package could not be made, a read asks again (at most once a
    /// minute).
    pub fn release(&self, tag: &str) -> Option<Value> {
        let s = &self.0.settings;
        let (mut v, build) = {
            let mut inner = self.0.lock();
            let r = inner.releases.get_mut(tag)?;
            let guessed = r
                .previous
                .as_ref()
                .is_some_and(|p| p.how.starts_with("tags"));
            let open = !matches!(
                r.state,
                release::State::Publishing | release::State::Published
            );
            let failed = r.package.as_ref().is_some_and(|p| p.error.is_some());
            let again = r.seed_error.is_some() || guessed;
            if open && !r.seed && (again || failed) && now() - r.retried_at >= 60 {
                (r.seed, r.retried_at) = (again, now());
                if failed {
                    r.package = None;
                }
                self.0.seed.notify_one();
            }
            let r = inner.releases.get(tag)?;
            let rec = inner.records.get(&r.build);
            let package = r.package.as_ref().filter(|p| p.error.is_none());
            let dir = self.0.package_dir(r.build, tag);
            let made = package.is_some() && dir.is_dir();
            let files: Vec<package::File> = match package.filter(|_| made) {
                Some(p) => p.files.clone(),
                None => rec
                    .and_then(|b| b.dist.as_ref())
                    .map(|d| d.release_files().map(package::File::from).collect())
                    .unwrap_or_default(),
            };
            let mut platforms: Vec<String> =
                files.iter().filter_map(|f| f.platform.clone()).collect();
            platforms.sort();
            platforms.dedup();
            let changes = r.changes.as_ref().map(|c| {
                let mut v = json!(c);
                let n = c.prs.len() + c.other.len();
                v["counts"] = json!({"commits": n as u64 + c.more, "prs": c.prs.len(), "other": c.other.len()});
                v
            });
            let check = r.check();
            let v = json!({
                "repo": s.repo, "public_repo": s.public_release(), "tag": r.tag, "sha": r.sha, "state": r.state,
                "reason": r.reason, "progress": r.progress, "url": r.url,
                "answered_at": r.answered_at, "updated_at": r.updated_at,
                "build": rec.map(|b| self.0.view(&inner, b)), "machine": s.machine,
                "previous": r.previous, "seeded": !r.seed, "seed_error": r.seed_error,
                "files": files, "not_built": release::not_built(&r.platforms, &platforms),
                "changes": changes, "notes": r.notes.clone().unwrap_or_default(),
                "title": r.notes.as_ref().and_then(|n| n.title.clone())
                    .or_else(|| r.title.clone())
                    .unwrap_or_else(|| format!("{} {}", s.prefix, r.tag)),
                "default_title": r.title.clone().unwrap_or_else(|| format!("{} {}", s.prefix, r.tag)),
                "check": {"missing_prs": check.missing, "outside_range": check.outside_range,
                    "duplicated": check.duplicated},
                "install": files.iter().any(|f| f.name == "install.sh")
                    .then(|| format!("bana install {}", r.build)),
                "makes_tag": r.makes_tag, "package": made,
                "package_error": r.package.as_ref().and_then(|p| p.error.clone()),
                "dir": if made { dir } else { self.0.build_dir(r.build).join("dist") },
                "page_url": format!("http://127.0.0.1:{}/#p={}&release={}", s.port, s.prefix, r.tag),
            });
            (v, r.build)
        };
        v["tested"] = json!(
            std::fs::read_to_string(self.0.build_dir(build).join("report.md"))
                .ok()
                .and_then(|m| release::tested(&m, s.public_release().is_some()))
        );
        Some(v)
    }

    /// Saves release `tag`'s notes over those at `rev` (`source`: `you`, the
    /// page, or `claude`): the new rev, and what they say of the range's pull
    /// requests. The page and Claude never write over each other: a save
    /// with another rev is refused.
    pub fn save_notes(
        &self,
        tag: &str,
        text: &str,
        title: Option<&str>,
        rev: u64,
        source: &str,
    ) -> Result<Value, release::Error> {
        let mut inner = self.0.lock();
        let inner = &mut *inner;
        let r = inner
            .releases
            .get_mut(tag)
            .ok_or_else(|| release::Error::Missing(format!("no release {tag}")))?;
        let rev = release::save_notes(r, text, title, rev, source, now())?;
        self.0.save_release(r);
        self.0.seed.notify_one();
        let check = r.check();
        self.0.publish(inner);
        Ok(json!({"tag": tag, "rev": rev, "missing_prs": check.missing,
            "outside_range": check.outside_range, "duplicated": check.duplicated,
            "page_url": format!("http://127.0.0.1:{}/#p={}&release={tag}",
                self.0.settings.port, self.0.settings.prefix)}))
    }

    /// The version `bana release` and the page offer: the one after the
    /// highest tag, or release made here.
    pub async fn next_version(&self) -> Result<String, String> {
        let tags = self.0.git(&["tag", "-l"], 30).await?;
        let inner = self.0.lock();
        let published = inner.releases.values();
        let published = published.filter(|r| r.state == release::State::Published);
        Ok(notes::next_version(
            tags.lines().chain(published.map(|r| r.tag.as_str())),
        ))
    }

    /// The owner makes release `tag` from a build that passed (`build`, else
    /// the newest with files, else the newest): bana asks about it, and
    /// finds its changes and makes its package ([`Shared::seeder`]). A build
    /// that uploaded nothing makes one of README.md and CHANGELOG.md. The
    /// tag itself is Publish's.
    pub async fn make_release(
        &self,
        tag: &str,
        build: Option<u64>,
    ) -> Result<Value, release::Error> {
        let there = format!("refs/tags/{tag}^{{commit}}");
        let there = if release::valid_tag(tag) {
            let args = ["rev-parse", "--quiet", "--verify", &there];
            self.0.git(&args, 30).await.ok()
        } else {
            None
        };
        let mut inner = self.0.lock();
        let inner = &mut *inner;
        let id = match build {
            Some(id) => id,
            None => {
                let ready: Vec<&Record> = inner
                    .records
                    .values()
                    .rev()
                    .filter(|r| releasable(r).is_ok())
                    .collect();
                let files = ready.iter().find(|r| r.dist.is_some());
                files
                    .or(ready.first())
                    .map(|r| r.request.id)
                    .ok_or_else(|| release::Error::Refused("no build here has passed yet".into()))?
            }
        };
        let rec = inner
            .records
            .get(&id)
            .ok_or_else(|| release::Error::Missing(format!("no build {id}")))?;
        releasable(rec).map_err(release::Error::Refused)?;
        let q = rec.request.clone();
        let mut r = release::from_build(inner.releases.get(tag), tag, &q.sha, id, now())?;
        if let Some(at) = there.filter(|at| at.trim() != q.sha) {
            return Err(release::Error::Refused(format!(
                "{tag} is a tag already, of commit {}, and build #{id} is of {}: pick the next version",
                at.trim().get(..7).unwrap_or(""),
                q.sha.get(..7).unwrap_or(&q.sha)
            )));
        }
        r.public_repo = self.0.settings.public_release().map(String::from);
        eprintln!("bana daemon: {tag} made from build {id}: asking to publish it");
        self.0.save_release(&r);
        inner.releases.insert(tag.to_string(), r);
        self.0.publish(inner);
        self.0.seed.notify_one();
        let s = &self.0.settings;
        Ok(
            json!({"tag": tag, "state": "asking", "build": id, "sha": q.sha, "tier": q.tier,
            "ref": watch::short_ref(&q.git_ref),
            "page_url": format!("http://127.0.0.1:{}/#p={}&release={tag}", s.port, s.prefix)}),
        )
    }

    /// A file of release `tag`'s package, to download: only a name it lists.
    pub fn package_file(&self, tag: &str, name: &str) -> Option<PathBuf> {
        let inner = self.0.lock();
        let r = inner.releases.get(tag)?;
        let listed = r.package.as_ref()?.files.iter().any(|f| f.name == name);
        listed.then(|| self.0.package_dir(r.build, tag).join(name))
    }

    /// Not now: bana stops asking about release `tag`.
    pub fn dismiss_release(&self, tag: &str) -> Result<Value, release::Error> {
        let mut inner = self.0.lock();
        let inner = &mut *inner;
        let r = inner
            .releases
            .get_mut(tag)
            .ok_or_else(|| release::Error::Missing(format!("no release {tag}")))?;
        release::dismiss(r, now())?;
        self.0.save_release(r);
        self.0.publish(inner);
        Ok(json!({"tag": tag, "state": "dismissed"}))
    }

    /// The owner's yes, with the rev of the notes they saw: the publish runs
    /// ([`Shared::publish_task`]), one at a time.
    pub fn publish_release(&self, tag: &str, rev: u64) -> Result<Value, release::Error> {
        let mut inner = self.0.lock();
        let inner = &mut *inner;
        if let Some(p) = inner
            .releases
            .values()
            .find(|r| r.state == release::State::Publishing)
        {
            return Err(release::Error::Refused(format!(
                "{} is publishing: one publish at a time",
                p.tag
            )));
        }
        let r = inner
            .releases
            .get_mut(tag)
            .ok_or_else(|| release::Error::Missing(format!("no release {tag}")))?;
        release::can_publish(r, rev)?;
        let files = match inner.records.get(&r.build) {
            Some(b) if r.makes_tag && b.dist.is_none() => true,
            Some(b) => b.dist.as_ref().is_some_and(Dist::has_release),
            None => false,
        };
        if !files {
            return Err(release::Error::Refused(format!(
                "build #{}'s files are gone: re-run it",
                r.build
            )));
        }
        (r.state, r.reason, r.updated_at) = (release::State::Publishing, None, now());
        r.progress = Some("starting".into());
        self.0.save_release(r);
        self.0.publish(inner);
        tokio::spawn(self.0.clone().publish_task(tag.to_string()));
        Ok(json!({"tag": tag, "state": "publishing", "rev": rev}))
    }

    /// Fix with Claude (the page, the menu bar): makes, or goes on with, the
    /// fix for failed build `id` in the owner's checkout ([`fix::prepare`]):
    /// its worktree on `bana/fix-<sha7>`, the brief and the prompt. A build
    /// that passed, ended in error (cancelled, timed out, could not start) or
    /// has not ended has none. git may take minutes (a fetch, submodules), so
    /// it runs off the runtime's threads.
    pub async fn fix(&self, id: u64) -> Result<fix::Prepared, fix::Error> {
        {
            let inner = self.0.lock();
            let Some(r) = inner.records.get(&id) else {
                return Err(fix::Error::Missing(format!("no build {id}")));
            };
            if let Some(fix) = &r.request.fix {
                return Err(fix::Error::NotFailed(format!(
                    "build {id} is a round of fix {fix}, not a push"
                )));
            }
            // Said before the checkout is asked for, as fix::prepare says it.
            let b = &r.build;
            let why = match b.state {
                BuildState::Failure => None,
                BuildState::Success => Some(format!("build {id} passed")),
                BuildState::Error => Some(format!("build {id} did not fail: {}", b.stop_reason())),
                BuildState::Queued | BuildState::Running => {
                    Some(format!("build {id} has not ended"))
                }
            };
            if let Some(why) = why {
                return Err(fix::Error::NotFailed(why));
            }
        }
        let p = fix::Prepare::for_daemon(&self.0.settings, fix::Source::Build(id))?;
        let made = tokio::task::spawn_blocking(move || fix::prepare(&p))
            .await
            .unwrap_or_else(|e| Err(fix::Error::Failed(format!("the fix: {e}"))))?;
        // The fix is made even if its recheck cannot run.
        if let Err(e) = self.recheck(&made.fix).await {
            eprintln!("bana daemon: fix {}: no round 0: {e}", made.fix);
        }
        Ok(made)
    }

    /// The fixes (their fix.json), the last prepared first, each with where
    /// it stands ([`fix::status`]): `state`, `rounds` ({limit, used, left}),
    /// `rounds_left` and `recheck` (round 0).
    pub async fn fixes(&self) -> Vec<Value> {
        let s = &self.0.settings;
        let (dir, git, path) = (s.dir.clone(), s.git.clone(), s.path.clone());
        tokio::task::spawn_blocking(move || {
            fix::fixes(&dir)
                .into_iter()
                .map(|f| {
                    let st = fix::status(&dir, &f, &git, Some(&path));
                    let mut v = json!(f);
                    v["state"] = json!(st.state);
                    v["rounds"] = json!({"limit": st.rounds_limit, "used": st.rounds_used, "left": st.rounds_left});
                    v["rounds_left"] = json!(st.rounds_left);
                    v["recheck"] = json!(st.rounds.as_ref().and_then(|rs| rs.get(0)));
                    v
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// One fix, by its sha7 (or another prefix of its commit): fix.json, how
    /// many commits its branch has on top of the failing one (`ahead`; none
    /// when the branch is gone), its brief, and the link that opens Claude
    /// Code in its worktree.
    pub async fn fix_state(&self, name: &str) -> Result<Value, fix::Error> {
        let s = &self.0.settings;
        let (dir, git, path) = (s.dir.clone(), s.git.clone(), s.path.clone());
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let sha7 = fix::find(&dir, Some(&name), None)?;
            let f = fix::fixes(&dir)
                .into_iter()
                .find(|f| f.fix == sha7)
                .ok_or_else(|| fix::Error::Missing(format!("no fix {name}")))?;
            let state = dir.join("fix").join(format!("{sha7}.d"));
            let read = |file: &str| std::fs::read_to_string(state.join(file)).unwrap_or_default();
            let prompt = read("prompt.txt");
            let st = fix::status(&dir, &f, &git, Some(&path));
            let mut v = json!(f);
            v["ahead"] = json!(st.commits);
            v["state"] = json!(st.state);
            v["changed_since_last_round"] = json!(st.changed_since_last_round);
            v["brief"] = json!(read("brief.md"));
            // An issue's session is already there to open (Daemon::open_issue).
            let link = !prompt.is_empty() && f.origin != fix::ISSUE;
            v["link"] = json!(link.then(|| fix::link(&f.worktree, &prompt)));
            v["dir"] = json!(state);
            Ok(v)
        })
        .await
        .unwrap_or_else(|e| Err(fix::Error::Failed(format!("the fix: {e}"))))
        .map(|mut v| {
            let rounds = self.rounds(v["fix"].as_str().unwrap_or(""));
            v["recheck"] = rounds["rounds"]
                .as_array()
                .and_then(|a| a.iter().find(|r| r["n"] == 0))
                .cloned()
                .unwrap_or(Value::Null);
            v["rounds_left"] = rounds["left"].clone();
            v["rounds"] = rounds;
            v
        })
    }

    /// The builds that are fixes' rounds: their fix, round and job.
    pub fn round_builds(&self) -> BTreeMap<u64, (String, Option<u32>, Option<String>)> {
        self.0
            .lock()
            .records
            .values()
            .filter_map(|r| {
                let q = &r.request;
                Some((q.id, (q.fix.clone()?, q.round, q.job.clone())))
            })
            .collect()
    }

    /// A fix's rounds.json, with how many rounds are used and left: none
    /// before its first round.
    pub fn rounds(&self, fix: &str) -> Value {
        let path = rounds::path(&self.0.settings.dir, fix);
        let rs = rounds::load(&path)
            .ok()
            .flatten()
            .unwrap_or_else(|| Rounds::new(self.0.settings.fix_rounds));
        json!({"limit": rs.limit, "used": rs.used(), "left": rs.left(), "rounds": rs.rounds})
    }

    /// Registers a fix that `bana fix` made in the owner's terminal (from a
    /// hand run, a pasted log, or a build), once it pushed the failing commit
    /// into src: its round 0 is queued, unless it has rounds already.
    pub async fn register(&self, name: &str) -> Result<Value, RoundError> {
        let f = self.find_fix(name)?;
        let recheck = self.recheck(&f.fix).await?;
        Ok(json!({"fix": f.fix, "recheck": recheck, "rounds": self.rounds(&f.fix)}))
    }

    /// run_jobs: a round of `jobs` (the fix's failed ones by default) at the
    /// snapshot `sha`, which must be under `refs/bana/fix/<sha7>/` in src and
    /// build on the failing commit. One build per job, at the front of the
    /// queue, within the limits ([`Rounds::ask`]); the same tree as the last
    /// finished round gets that round back, unless `repeat`.
    pub async fn ask_round(
        &self,
        name: &str,
        sha: &str,
        jobs: Option<Vec<String>>,
        repeat: bool,
    ) -> Result<Value, RoundError> {
        let s = &self.0;
        let f = self.find_fix(name)?;
        if !full_sha(sha) {
            return Err(RoundError::Bad("sha: a snapshot's full commit".into()));
        }
        let want = wanted(&f, jobs)?;
        let short = &sha[..7];
        let place = format!("refs/bana/fix/{}", f.fix);
        let refs = s
            .git(
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    &format!("--points-at={sha}"),
                    &place,
                ],
                30,
            )
            .await
            .unwrap_or_default();
        if refs.trim().is_empty() {
            return Err(RoundError::refused(format!(
                "{short} is not a snapshot of fix {} here: push it to {place}/{short} in {} first",
                f.fix,
                s.src().display()
            )));
        }
        let o = s
            .output(
                &s.settings.git,
                &["merge-base", "--is-ancestor", &f.sha, sha],
                &s.src(),
                30,
            )
            .await
            .map_err(RoundError::Failed)?;
        if !o.status.success() {
            return Err(RoundError::refused(format!(
                "{short} does not build on the commit fix {} started at",
                f.fix
            )));
        }
        let tree = s.tree(sha).await?;
        let mut inner = s.lock();
        let path = rounds::path(&s.settings.dir, &f.fix);
        let mut rs = rounds::load(&path)
            .map_err(RoundError::Failed)?
            .unwrap_or_else(|| Rounds::new(s.settings.fix_rounds));
        match rs.ask(&tree, &want, repeat, false) {
            Err(r) => Err(RoundError::Refused {
                why: r.why,
                running: r.running,
            }),
            Ok(Ask::Same(n)) => Ok(json!({
                "fix": f.fix, "round": n, "reused": true, "tree": tree, "rounds_left": rs.left(),
            })),
            Ok(Ask::New(n)) => {
                s.queue_round(&mut inner, &f, &mut rs, n, sha, &tree, &want, repeat);
                s.write_rounds(&path, &rs).map_err(RoundError::Failed)?;
                let round = rs.get(n).cloned().unwrap_or_default();
                Ok(json!({
                    "fix": f.fix, "round": n, "reused": false, "tree": tree,
                    "builds": round.builds, "rounds_left": rs.left(),
                }))
            }
        }
    }

    /// What run_jobs asks before it pushes a snapshot of `tree`: the finished
    /// round that answers for it (`reused`), or whether a new one may run.
    /// The limits refuse as [`Self::ask_round`] would; nothing is queued.
    pub fn check_round(
        &self,
        name: &str,
        tree: &str,
        jobs: Option<Vec<String>>,
        repeat: bool,
    ) -> Result<Value, RoundError> {
        let s = &self.0;
        let f = self.find_fix(name)?;
        if !full_sha(tree) {
            return Err(RoundError::Bad("tree: a snapshot's full tree".into()));
        }
        let want = wanted(&f, jobs)?;
        let rs = rounds::load(&rounds::path(&s.settings.dir, &f.fix))
            .map_err(RoundError::Failed)?
            .unwrap_or_else(|| Rounds::new(s.settings.fix_rounds));
        match rs.ask(tree, &want, repeat, false) {
            Err(r) => Err(RoundError::Refused {
                why: r.why,
                running: r.running,
            }),
            Ok(Ask::Same(n)) => Ok(json!({
                "fix": f.fix, "round": n, "reused": true, "tree": tree, "rounds_left": rs.left(),
            })),
            Ok(Ask::New(n)) => Ok(json!({
                "fix": f.fix, "round": n, "reused": false, "tree": tree, "rounds_left": rs.left(),
            })),
        }
    }

    /// One round: its builds, and once it ended, what failed in the brief's
    /// shape. It waits up to `wait` for the round to end (a long poll);
    /// `waiting` says why a queued round waits.
    pub async fn round(&self, name: &str, n: u32, wait: Duration) -> Result<Value, RoundError> {
        let fix = self.find_fix(name)?.fix;
        let path = rounds::path(&self.0.settings.dir, &fix);
        let mut changed = self.0.rounds.subscribe();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            changed.borrow_and_update();
            let rs = rounds::load(&path)
                .map_err(RoundError::Failed)?
                .unwrap_or_default();
            let round = rs
                .get(n)
                .cloned()
                .ok_or_else(|| RoundError::Missing(format!("fix {fix} has no round {n}")))?;
            if round.state.finished() || tokio::time::Instant::now() >= deadline {
                return Ok(self.0.round_view(&fix, &rs, &round).await);
            }
            let _ = tokio::time::timeout_at(deadline, changed.changed()).await;
        }
    }

    /// More rounds (the fix card): `fix.rounds` more.
    pub fn more_rounds(&self, name: &str) -> Result<Value, RoundError> {
        let s = &self.0;
        let fix = self.find_fix(name)?.fix;
        let path = rounds::path(&s.settings.dir, &fix);
        // rounds.json's writers hold the lock.
        let _inner = s.lock();
        let mut rs = rounds::load(&path)
            .map_err(RoundError::Failed)?
            .unwrap_or_else(|| Rounds::new(s.settings.fix_rounds));
        rs.limit += s.settings.fix_rounds;
        s.write_rounds(&path, &rs).map_err(RoundError::Failed)?;
        Ok(json!({"fix": fix, "limit": rs.limit, "rounds_left": rs.left()}))
    }

    /// A fix goes (Discard): its rounds' builds too, a running one cancelled
    /// (pruning takes it once it ends), and its refs in src. Says how many
    /// builds went.
    pub async fn forget_fix(&self, fix: &str) -> usize {
        let s = &self.0;
        let n = {
            let mut inner = s.lock();
            let inner = &mut *inner;
            let mine: Vec<u64> = inner
                .records
                .values()
                .filter(|r| r.request.fix.as_deref() == Some(fix))
                .map(|r| r.request.id)
                .collect();
            let mut n = 0;
            for id in mine {
                if inner.running.as_ref().is_some_and(|r| r.id == id) {
                    if let Some(r) = &inner.running {
                        let _ = r.cancel.send(format!("fix {fix} was dropped"));
                    }
                } else {
                    inner.state.queue.retain(|q| *q != id);
                    inner.records.remove(&id);
                    let _ = std::fs::remove_dir_all(s.build_dir(id));
                    n += 1;
                }
            }
            s.save_state(&inner.state);
            s.publish(inner);
            n
        };
        s.forget_refs(fix).await;
        n
    }

    /// The fix a name means (its sha7, or 4 to 64 hex digits of its commit).
    fn find_fix(&self, name: &str) -> Result<fix::Fix, RoundError> {
        let dir = &self.0.settings.dir;
        let sha7 = fix::find(dir, Some(name), None)?;
        fix::fixes(dir)
            .into_iter()
            .find(|f| f.fix == sha7)
            .ok_or_else(|| RoundError::Missing(format!("no fix {name}")))
    }

    /// Round 0, the recheck: the fix's failed jobs at the failing commit, as
    /// the fix is made or registered; pinned at `refs/bana/fix/<sha7>/base` in
    /// src. None when it has rounds already, or knows no failed job.
    async fn recheck(&self, fix: &str) -> Result<Option<u32>, RoundError> {
        let s = &self.0;
        let f = self.find_fix(fix)?;
        if f.jobs.is_empty() {
            return Ok(None);
        }
        let base = format!("refs/bana/fix/{}/base", f.fix);
        if s.git(&["cat-file", "-e", &format!("{}^{{commit}}", f.sha)], 30)
            .await
            .is_err()
        {
            return Err(RoundError::refused(format!(
                "{}: the failing commit is not in the daemon's clone: push it to {base} in {} first",
                f.fix,
                s.src().display()
            )));
        }
        s.git(&["update-ref", &base, &f.sha], 30)
            .await
            .map_err(RoundError::Failed)?;
        let tree = s.tree(&f.sha).await?;
        let mut inner = s.lock();
        let path = rounds::path(&s.settings.dir, &f.fix);
        let mut rs = rounds::load(&path)
            .map_err(RoundError::Failed)?
            .unwrap_or_else(|| Rounds::new(s.settings.fix_rounds));
        if !rs.rounds.is_empty() {
            return Ok(None);
        }
        let jobs = f.jobs.clone();
        s.queue_round(&mut inner, &f, &mut rs, 0, &f.sha, &tree, &jobs, false);
        s.write_rounds(&path, &rs).map_err(RoundError::Failed)?;
        Ok(Some(0))
    }

    /// Stops fetching and starting builds, stops the running build (the short
    /// ladder, then the sweeps) and waits for the tasks. The build is left
    /// unfinished, with nothing more to post: the next start decides.
    /// As if the process were killed (-9): the tasks just stop, and act runs on.
    #[cfg(test)]
    fn crash(&self) {
        for t in std::mem::take(&mut *self.0.tasks.lock().unwrap_or_else(|e| e.into_inner())) {
            t.abort();
        }
        // The kernel lets go of the lock when the process dies.
        self.0
            .claimed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // And its pid dies: act.lock, if still the daemon's (act's only once
        // act() has read act's start time), is stale to the next start. This
        // process lives on, so it would be held for good: it goes here.
        self.0.release_lock(&[std::process::id()]);
    }

    /// The registry's runner: the next build here, once its gates are open;
    /// it is now the running one ([`Shared::next_build`]).
    pub(crate) async fn next_build(&self) -> Option<(u64, mpsc::UnboundedReceiver<String>)> {
        self.0.next_build().await
    }

    /// The registry's runner: runs build `id` ([`Self::next_build`]'s) to its end.
    pub(crate) async fn run_build(&self, id: u64, cancel: mpsc::UnboundedReceiver<String>) {
        self.0.run_build(id, cancel).await
    }

    /// The registry's runner runs another project's build (`why`: `after
    /// <prefix> #N`): a queue here that could start says it waits for it.
    pub(crate) fn hold_for(&self, why: &str) {
        let mut inner = self.0.lock();
        if inner.running.is_none() && self.0.next_up(&inner).is_some() {
            inner.waiting = Some(why.to_string());
            self.0.publish(&inner);
        }
    }

    /// The build that runs now, if any: its id and ref.
    pub fn running(&self) -> Option<(u64, String)> {
        let inner = self.0.lock();
        let id = inner.running.as_ref()?.id;
        let r = inner.records.get(&id)?;
        Some((id, watch::short_ref(&r.request.git_ref).to_string()))
    }

    /// Whether a release's publish runs: bana is not restarted under it.
    pub(crate) fn publishing(&self) -> bool {
        let inner = self.0.lock();
        let mut all = inner.releases.values();
        all.any(|r| r.state == release::State::Publishing)
    }

    /// Whether `other` is this same daemon (not one started again).
    pub fn same(&self, other: &Daemon) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Stops: a running build ends (and runs again once at the next start),
    /// waiting two minutes at most for it, as the process exits after.
    pub async fn shutdown(&self) {
        self.stop(Some(Duration::from_secs(120)), INTERRUPTED).await
    }

    /// Stops, and waits for the running build to end however long its
    /// checkout takes: a daemon started again in this process only then
    /// takes its daemon.lock, state.json and builds.
    pub async fn stop_fully(&self) {
        self.stop(None, INTERRUPTED).await
    }

    /// Stops for good, as [`Daemon::stop_fully`], but a running build ends
    /// with `why`: under the same lock as the stop, so a build the runner
    /// starts meanwhile gets it too.
    pub async fn stop_with(&self, why: &str) {
        self.stop(None, why).await
    }

    async fn stop(&self, most: Option<Duration>, why: &str) {
        {
            let mut inner = self.0.lock();
            inner.stopping = true;
            if let Some(r) = &inner.running {
                let _ = r.cancel.send(why.into());
            }
        }
        let _ = self.0.stop.send(true);
        let tasks = std::mem::take(&mut *self.0.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        for t in tasks {
            let _ = tokio::time::timeout(Duration::from_secs(120), t).await;
        }
        // The registry's runner ends the build it runs here (the short ladder),
        // and a publish ends on its own (publish_timeout): a daemon started
        // again in this process would otherwise mark it interrupted under it.
        let since = Instant::now();
        let busy = |inner: &Inner| {
            inner.running.is_some()
                || inner
                    .releases
                    .values()
                    .any(|r| r.state == release::State::Publishing)
        };
        while busy(&self.0.lock()) && most.is_none_or(|m| since.elapsed() < m) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.0
            .claimed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn src(&self) -> PathBuf {
        self.settings.dir.join("src")
    }

    fn build_dir(&self, id: u64) -> PathBuf {
        self.settings.dir.join("builds").join(id.to_string())
    }

    /// `daemon/paused`: there while the owner has paused automatic builds.
    fn paused_flag(&self) -> PathBuf {
        self.settings.dir.join("daemon/paused")
    }

    fn lock_dir(&self) -> PathBuf {
        self.settings.home.join("act.lock")
    }

    fn save_state(&self, state: &State) {
        if let Err(e) = write_json(&self.settings.dir.join("state.json"), state) {
            eprintln!("bana daemon: state.json: {e}");
        }
    }

    fn save(&self, rec: &Record) {
        let dir = self.build_dir(rec.request.id);
        if let Err(e) =
            std::fs::create_dir_all(&dir).and_then(|_| write_json(&dir.join("build.json"), rec))
        {
            eprintln!("bana daemon: {}: {e}", dir.display());
        }
    }

    fn report(&self, rec: &Record) -> Report {
        Report {
            context: rec.context_prefix.clone(),
            // A remote build runs on GitHub's machines (the status says which repo).
            machine: match &rec.remote {
                Some(_) => "GitHub".into(),
                None => self.settings.machine.clone(),
            },
            tier: rec.request.tier.clone(),
            job: rec.request.job.clone().filter(|_| rec.request.is_partial()),
        }
    }

    fn view(&self, inner: &Inner, r: &Record) -> BuildView {
        let b = &r.build;
        let elapsed = match &inner.running {
            Some(run) if run.id == r.request.id => run.since.elapsed().as_secs(),
            _ => match (b.started_at, b.ended_at) {
                (Some(a), Some(z)) => (z - a).max(0) as u64,
                _ => 0,
            },
        };
        BuildView {
            id: r.request.id,
            git_ref: watch::short_ref(&r.request.git_ref).to_string(),
            sha: r.request.sha.clone(),
            tier: r.request.tier.clone(),
            trigger: r.request.trigger.as_str().to_string(),
            asked: r.request.asked.clone(),
            job: r.request.job.clone().filter(|_| r.request.is_partial()),
            attempt: r.request.attempt,
            state: b.state,
            reason: b.reason.clone(),
            started_at: b.started_at,
            ended_at: b.ended_at,
            elapsed,
            description: self
                .report(r)
                .describe(b)
                .map(|(_, d)| d)
                .unwrap_or_default(),
            jobs: b.chips(),
            tests: crate::report::chip(&r.standards),
            files: [&r.dist, &r.built]
                .into_iter()
                .flatten()
                .map(|d| d.available().len())
                .sum(),
            files_problem: [&r.dist, &r.built]
                .into_iter()
                .flatten()
                .any(|d| d.problem.is_some()),
            looked: r.built.is_some(),
            remote: r.remote.clone(),
        }
    }

    fn publish(&self, inner: &Inner) {
        let s = &self.settings;
        let running = inner
            .running
            .as_ref()
            .and_then(|r| inner.records.get(&r.id));
        let waiting = if running.is_none() {
            inner.waiting.clone()
        } else {
            None
        };
        let summary = Summary {
            repo: s.repo.clone(),
            prefix: s.prefix.clone(),
            machine: s.machine.clone(),
            now: now(),
            watcher: Watcher {
                paused: inner.state.paused,
                unposted: to_post(inner).len(),
                ..inner.watcher.clone()
            },
            running: running.map(|r| self.view(inner, r)),
            queue: inner
                .state
                .queue
                .iter()
                .filter_map(|id| inner.records.get(id))
                .map(|r| {
                    let held = self.held(inner, &r.request);
                    r.request.view(held.or(waiting.clone()))
                })
                .collect(),
            // A fix's rounds show on its card, not as the project's last build;
            // a one-job build says nothing of the whole workflow.
            last: inner
                .records
                .values()
                .rev()
                .find(|r| {
                    r.build.state.finished() && !r.request.is_fix() && !r.request.is_partial()
                })
                .map(|r| self.view(inner, r)),
            failed: newest_failed(&inner.records),
            release: release::shown(&inner.releases, now()).map(|r| actlog::ReleaseAsk {
                tag: r.tag.clone(),
                state: r.state.as_str().into(),
                build: r.build,
                reason: r.reason.clone(),
            }),
        };
        self.summary.send_replace(summary);
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Queues a build: at the back, or at the front (after the other builds
    /// asked for by hand). A fix's round goes before those, after the rounds
    /// already queued.
    fn enqueue(&self, inner: &mut Inner, mut req: Request, front: bool) -> u64 {
        let id = inner.state.next_id;
        inner.state.next_id += 1;
        req.id = id;
        req.attempt = req.attempt.max(1);
        req.queued_at = now();
        let rec = Record {
            context_prefix: Report::new(&req.tier, &self.settings.rules.tier, "").context,
            request: req,
            ..Record::default()
        };
        self.save(&rec);
        inner.records.insert(id, rec);
        let fix = inner.records[&id].request.is_fix();
        let at = if front {
            let records = &inner.records;
            inner
                .state
                .queue
                .iter()
                .position(|q| {
                    records.get(q).is_none_or(|r| {
                        if fix {
                            !r.request.is_fix()
                        } else {
                            matches!(r.request.trigger, Trigger::Push | Trigger::Queue)
                        }
                    })
                })
                .unwrap_or(inner.state.queue.len())
        } else {
            inner.state.queue.len()
        };
        inner.state.queue.insert(at, id);
        self.save_state(&inner.state);
        self.release_queued(inner, id);
        self.publish(inner);
        id
    }

    /// Queues `req` at the back, unless that ref's head waits or runs at that
    /// tier already: then that build's id, and true.
    fn queue_one(&self, inner: &mut Inner, req: Request) -> (u64, bool) {
        let there = busy(inner).into_iter().find(|q| {
            q.is_whole() && (&q.git_ref, &q.sha, &q.tier) == (&req.git_ref, &req.sha, &req.tier)
        });
        match there {
            Some(q) => (q.id, true),
            None => (self.enqueue(inner, req, false), false),
        }
    }

    /// Takes a queued build out: it never ran, so it leaves nothing behind. A
    /// retry that never runs leaves its interrupted build to say how it ended,
    /// or that build's pendings would stay on GitHub.
    fn unqueue(&self, inner: &mut Inner, id: u64) {
        inner.state.queue.retain(|q| *q != id);
        let Some(rec) = inner
            .records
            .get(&id)
            .filter(|r| r.build.state == BuildState::Queued)
        else {
            return;
        };
        let retry = (rec.request.trigger == Trigger::Retry).then(|| rec.request.clone());
        let fix = rec.request.fix.clone();
        inner.records.remove(&id);
        let _ = std::fs::remove_dir_all(self.build_dir(id));
        self.release_sync(inner, id);
        if let Some(req) = retry {
            self.settle_interrupted(inner, &req);
        }
        if let Some(fix) = fix {
            self.sync_rounds(inner, &fix);
        }
    }

    /// A retry (`req`) is over: the build it ran again says how it ended, for
    /// each of its statuses the retry did not take over (a job the retry never
    /// reached), or that job's pending would stay on GitHub.
    fn settle_interrupted(&self, inner: &mut Inner, req: &Request) {
        let Inner { records, seq, .. } = inner;
        let first = records.range_mut(..req.id).rev().map(|(_, r)| r).find(|r| {
            let q = &r.request;
            // A round's jobs share its commit: the job says which.
            (&q.git_ref, &q.sha, &q.tier, &q.fix, &q.job)
                == (&req.git_ref, &req.sha, &req.tier, &req.fix, &req.job)
                && r.build.reason.as_deref() == Some(INTERRUPTED)
        });
        if let Some(r) = first {
            let report = self.report(r);
            want_now(r, &report, seq);
            self.save(r);
            self.post.notify_one();
        }
    }

    /// After a restart: each build left running is ended. An act still running
    /// for it (its pid and start time match) is killed with its tree, and
    /// everything it left is swept. Its log is read again, so the jobs that
    /// finished keep their results. A cancel that was asked for ends it as
    /// cancelled. Otherwise it is queued again once, at the front (a retry,
    /// attempt 2), when its commit is still its ref's head (or it was a tag or
    /// asked for by hand); if not, it ends as interrupted, and that is posted.
    async fn recover(&self) {
        let running: Vec<Record> = {
            let mut inner = self.lock();
            let inner = &mut *inner;
            let records = &inner.records;
            inner.state.queue.retain(|id| {
                records
                    .get(id)
                    .is_some_and(|r| r.build.state == BuildState::Queued)
            });
            // Taken off the queue to start, then the daemon died before act
            // ran (the checkout, the job list): it goes back to the front.
            let lost: Vec<u64> = records
                .values()
                .filter(|r| r.build.state == BuildState::Queued)
                .map(|r| r.request.id)
                .filter(|id| !inner.state.queue.contains(id))
                .collect();
            for (i, id) in lost.iter().enumerate() {
                eprintln!("bana daemon: build {id} had not started; queued again");
                let _ = std::fs::remove_file(self.build_dir(*id).join("secrets"));
                inner.state.queue.insert(i, *id);
            }
            inner
                .records
                .values()
                .filter(|r| r.build.state == BuildState::Running)
                .cloned()
                .collect()
        };
        let mut ended = Vec::new();
        for rec in running {
            let id = rec.request.id;
            if let (Some(pid), Some(start)) = (rec.pid, &rec.pid_start) {
                if alive(pid)
                    && !start.is_empty()
                    && started(&self.settings.path, pid).await == *start
                {
                    eprintln!("bana daemon: build {id}: act ({pid}) still runs; killing it");
                    self.kill_tree(pid).await;
                }
            }
            self.sweep(id, true).await;
            let dir = self.build_dir(id);
            let list = std::fs::read_to_string(dir.join("jobs.txt")).unwrap_or_default();
            let mut build = Build::new(&actlog::parse_list(&list), 0);
            build.started_at = rec.build.started_at;
            if let Ok(log) = std::fs::read_to_string(dir.join("act.jsonl")) {
                build.fold_lines(&log, now());
            }
            if build.cancel_requested.is_none() {
                build.cancel_requested = rec.build.cancel_requested.clone();
            }
            let asked = build.cancel_requested.clone().filter(|r| r != INTERRUPTED);
            let mut inner = self.lock();
            let inner = &mut *inner;
            let retry = asked.is_none() && retry_eligible(&rec.request, &inner.state.heads);
            let Some(r) = inner.records.get_mut(&id) else {
                continue;
            };
            r.build = build;
            r.build
                .finish(None, Some(asked.as_deref().unwrap_or(INTERRUPTED)), now());
            if !retry {
                let report = self.report(r);
                want_now(r, &report, &mut inner.seq);
                ended.push(id);
            }
            self.save(r);
            if !retry && rec.request.trigger == Trigger::Retry {
                self.settle_interrupted(inner, &rec.request);
            }
            if !retry {
                self.release_sync(inner, id);
            }
            if retry {
                let req = Request {
                    trigger: Trigger::Retry,
                    attempt: 2,
                    label: None,
                    ..rec.request.clone()
                };
                let new = self.enqueue(inner, req, true);
                eprintln!("bana daemon: build {id} was interrupted; retried as build {new}");
                // The round waits for the retry: its job counts by it.
                if let (Some(fix), Some(n), Some(job)) =
                    (&rec.request.fix, rec.request.round, &rec.request.job)
                {
                    self.add_round_build(fix, n, new, job);
                }
            }
        }
        for id in ended {
            self.write_report(id).await;
        }
        self.clear_stale_lock().await;
        let inner = self.lock();
        let fixes: BTreeSet<String> = inner
            .records
            .values()
            .filter_map(|r| r.request.fix.clone())
            .collect();
        for fix in fixes {
            self.sync_rounds(&inner, &fix);
        }
        self.save_state(&inner.state);
    }

    // ---- releases --------------------------------------------------------------

    fn save_release(&self, r: &Release) {
        release::save(&self.settings.dir, r);
    }

    /// Build `id` was queued, or its tag moved while it waits: a build of a
    /// tag at the tag tier makes, or takes over, the tag's release, whose
    /// previous release and changes are then found ([`Self::seeder`]).
    fn release_queued(&self, inner: &mut Inner, id: u64) {
        let Some(q) = inner.records.get(&id).map(|r| &r.request) else {
            return;
        };
        // A one-job build (from the page) ran part of the workflow: it is no release's.
        if q.is_fix() || q.is_partial() || q.tier != self.settings.rules.tag_tier {
            return;
        }
        let Some(tag) = q
            .git_ref
            .strip_prefix("refs/tags/")
            .filter(|t| release::valid_tag(t))
        else {
            return;
        };
        let (tag, sha) = (tag.to_string(), q.sha.clone());
        if let Some(mut r) = release::queued(inner.releases.get(&tag), &tag, &sha, id, now()) {
            r.public_repo = self.settings.public_release().map(String::from);
            self.save_release(&r);
            inner.releases.insert(tag, r);
            self.seed.notify_one();
        }
    }

    /// Build `id` ended (its files collected, its report written), or left
    /// the queue: the release it builds asks, or says why it cannot.
    fn release_sync(&self, inner: &mut Inner, id: u64) {
        let Some(tag) = inner
            .releases
            .values()
            .find(|r| r.build == id && r.state == release::State::Building)
            .map(|r| r.tag.clone())
        else {
            return;
        };
        let outcome = match inner.records.get(&id) {
            None => Err(format!("build #{id} was taken off the queue")),
            Some(rec) => match release_outcome(rec) {
                Some(o) => o,
                None => return,
            },
        };
        if let Some(r) = inner.releases.get_mut(&tag) {
            if release::ended(r, id, outcome, now()) {
                match &r.reason {
                    None => {
                        eprintln!("bana daemon: {tag} passed with its files: asking to publish it")
                    }
                    Some(why) => eprintln!("bana daemon: {tag} cannot be published: {why}"),
                }
                self.save_release(r);
                self.seed.notify_one();
            }
        }
        self.publish(inner);
    }

    /// Finds each queued release's previous release and the changes since
    /// it, then makes the packages that are due, one at a time.
    async fn seeder(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        loop {
            if *stop.borrow() {
                return;
            }
            let due: Vec<(String, String)> = self
                .lock()
                .releases
                .values()
                .filter(|r| r.seed)
                .map(|r| (r.tag.clone(), r.sha.clone()))
                .collect();
            for (tag, sha) in due {
                let found = self.find_changes(&tag, &sha).await;
                if let Err(e) = &found {
                    eprintln!("bana daemon: {tag}: the changes: {e}");
                }
                let conf = self.conf_at(&sha).await;
                let title = Some(release::title(&conf, &self.settings.prefix, &tag));
                let platforms = release::platforms(&conf);
                let mut inner = self.lock();
                let inner = &mut *inner;
                if let Some(r) = inner.releases.get_mut(&tag) {
                    // bana split may have moved the releases since it was queued.
                    r.public_repo = self.settings.public_release().map(String::from);
                    let mut changed = release::seeded(r, &sha, found, &self.settings.repo, now());
                    if r.sha == sha && (r.title != title || r.platforms != platforms) {
                        (r.title, r.platforms, changed) = (title, platforms, true);
                    }
                    if changed {
                        self.save_release(r);
                    }
                }
                self.publish(inner);
            }
            let due: Vec<String> = {
                let inner = self.lock();
                let due = inner.releases.values().filter(|r| r.wants_package());
                due.map(|r| r.tag.clone()).collect()
            };
            for tag in due {
                self.package(&tag).await;
            }
            tokio::select! {
                _ = self.seed.notified() => {}
                _ = stop.changed() => return,
            }
        }
    }

    /// Release `tag`'s previous release (one `gh release list`, then the
    /// tags in src; [`notes::previous_release`]) and the first-parent
    /// commits since it up to `sha`.
    async fn find_changes(
        &self,
        tag: &str,
        sha: &str,
    ) -> Result<(notes::Previous, notes::Changes), String> {
        let s = &self.settings;
        let args = notes::list_args(&s.release_repo);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let list = match self.output(&s.gh, &args, &self.src(), 30).await {
            Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
            Ok(o) => Err(format!("gh release list: {}", failure(&o))),
            Err(e) => Err(e),
        };
        let tags: Vec<String> = self
            .git(&["tag", "-l"], 30)
            .await
            .map_err(|e| format!("git tag: {e}"))?
            .lines()
            .filter(|t| !t.is_empty())
            .map(String::from)
            .collect();
        let (git, path, src) = (s.git.clone(), s.path.clone(), self.src());
        let (tag_, sha_) = (tag.to_string(), sha.to_string());
        let previous = tokio::task::spawn_blocking(move || {
            let run = |args: &[&str]| {
                std::process::Command::new(&git)
                    .args(args)
                    .current_dir(&src)
                    .env("PATH", &path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
            };
            notes::previous_release(
                list.as_deref().map_err(String::as_str),
                &tags,
                &tag_,
                |t| {
                    run(&[
                        "merge-base",
                        "--is-ancestor",
                        &format!("refs/tags/{t}"),
                        &sha_,
                    ])
                    .is_some()
                },
                |t| {
                    run(&["rev-list", "--count", &format!("refs/tags/{t}..{sha_}")])
                        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
                },
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        let args = notes::log_args(previous.tag.as_deref(), sha);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let log = self
            .git(&args, 60)
            .await
            .map_err(|e| format!("git log: {e}"))?;
        let mut changes = notes::parse_range(&log);
        if changes.more > 0 {
            let range = match &previous.tag {
                Some(p) => format!("refs/tags/{p}..{sha}"),
                None => sha.to_string(),
            };
            let n = self
                .git(&["rev-list", "--first-parent", "--count", &range], 60)
                .await
                .ok()
                .and_then(|n| n.trim().parse::<u64>().ok());
            if let Some(n) = n {
                changes.more = n.saturating_sub(notes::LOG_LIMIT as u64).max(changes.more);
            }
        }
        Ok((previous, changes))
    }

    /// `builds/<id>/package/<tag>/`: what release `tag` publishes.
    fn package_dir(&self, build: u64, tag: &str) -> PathBuf {
        self.build_dir(build).join("package").join(tag)
    }

    /// Makes release `tag`'s package before anyone publishes it, so it can be
    /// looked at, or taken elsewhere; the record says what is in it, or why
    /// it could not be made.
    async fn package(&self, tag: &str) {
        let Some((build, rev)) = self.lock().releases.get(tag).map(|r| (r.build, r.rev())) else {
            return;
        };
        let made = self.make_package(tag).await;
        let mut inner = self.lock();
        let inner = &mut *inner;
        // Another build or newer notes since: the next round makes theirs.
        if let Some(r) = inner
            .releases
            .get_mut(tag)
            .filter(|r| (r.build, r.rev()) == (build, rev))
        {
            r.package = Some(match made {
                Ok(m) => self.packaged(build, rev, tag, &m),
                Err(e) => {
                    eprintln!("bana daemon: {tag}: the package: {e}");
                    r.retried_at = now();
                    Package {
                        build,
                        rev,
                        error: Some(e),
                        ..Package::default()
                    }
                }
            });
            self.save_release(r);
        }
        self.publish(inner);
    }

    fn packaged(&self, build: u64, rev: u64, tag: &str, manifest: &[(String, String)]) -> Package {
        let dir = self.package_dir(build, tag);
        let file = |(_, name): &(String, String)| package::File {
            bytes: std::fs::metadata(dir.join(name)).map_or(0, |m| m.len()),
            platform: crate::artifacts::platform(name),
            name: name.clone(),
        };
        Package {
            build,
            rev,
            files: manifest.iter().map(file).collect(),
            error: None,
        }
    }

    /// Release `tag`'s package ([`crate::package`]), made afresh: the build's
    /// release files, each still as SHA256SUMS says; the installers for `tag`
    /// from the built commit's bana.conf; README.md and CHANGELOG.md with the
    /// notes; SHA256SUMS. Each file's sha256 and name, SHA256SUMS last.
    async fn make_package(&self, tag: &str) -> Result<Vec<(String, String)>, String> {
        let _one = self.packaging.lock().await;
        let s = &self.settings;
        let (sha, build, first, text, title, day) = {
            let inner = self.lock();
            let r = inner.releases.get(tag).ok_or("the release is gone")?;
            let n = r.notes.clone().unwrap_or_default();
            let first = r.previous.as_ref().is_some_and(|p| p.tag.is_none());
            let day = r.day.clone().unwrap_or_else(today);
            (r.sha.clone(), r.build, first, n.text, n.title, day)
        };
        let dir = self.build_dir(build);
        let conf = self.conf_at(&sha).await;
        let part = dir.join("package").join(format!("{tag}.part"));
        let (dist, to) = (dir.join("dist"), part.clone());
        let names = tokio::task::spawn_blocking(move || copy_release(&dist, &to, build))
            .await
            .map_err(|e| e.to_string())??;
        if names
            .iter()
            .any(|n| crate::artifacts::platform(n).is_some())
        {
            let at = dir.join("package/bana.conf");
            std::fs::write(&at, &conf).map_err(|e| format!("{}: {e}", at.display()))?;
            let env = [
                ("BANA_CONFIG", at.to_string_lossy().into_owned()),
                ("BANA_REPO", s.repo.clone()),
                ("BANA_PREFIX", s.prefix.clone()),
            ];
            let into = format!("package/{tag}.part");
            let how = ["--tag".to_string(), tag.to_string()];
            self.installer(build, &into, &how, &env).await?;
        }

        // The texts, but for those the build itself uploaded.
        let mut files: Vec<package::File> = dist_entries(&part)
            .iter()
            .filter(|f| f.name != "SHA256SUMS")
            .map(package::File::from)
            .collect();
        let has = |name: &str| files.iter().any(|f| f.name == name);
        let public = s.public_release().is_some();
        let changelog = if has("CHANGELOG.md") {
            None
        } else {
            let own = match public {
                false => self.first_at(&sha, &package::CHANGELOGS).await,
                true => None,
            };
            let past = if own.is_some() || first {
                vec![]
            } else {
                let json = self
                    .output(
                        &s.gh,
                        &["api", &package::past_path(&s.release_repo)],
                        &dir,
                        60,
                    )
                    .await?;
                if !json.status.success() {
                    return Err(format!("the earlier releases: {}", failure(&json)));
                }
                package::past(&String::from_utf8_lossy(&json.stdout), tag)?
            };
            let own = own.as_ref().map(|(_, text)| text.as_str());
            Some(package::changelog(own, &past, tag, &day, &text))
        };
        let readme = if files.iter().any(|f| f.name.starts_with("README")) {
            None
        } else {
            let own = match package::readme_path(&conf) {
                Some(path) => Some(self.first_at(&sha, &[&path]).await.ok_or_else(|| {
                    format!(
                        "release.readme: no {path} at {}",
                        sha.get(..7).unwrap_or("")
                    )
                })?),
                None if public => None,
                None => self.first_at(&sha, &package::READMES).await,
            };
            Some(match own {
                Some((path, text)) => (package::readme_name(&path), text),
                None => {
                    let title = title.unwrap_or_else(|| release::title(&conf, &s.prefix, tag));
                    let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
                    let install = release::install(&s.release_repo, tag, &names, &[]);
                    (
                        "README.md".into(),
                        package::readme(&title, &files, install.as_deref()),
                    )
                }
            })
        };
        let texts = changelog.map(|t| ("CHANGELOG.md".to_string(), t));
        for (name, text) in texts.into_iter().chain(readme) {
            std::fs::write(part.join(&name), text).map_err(|e| format!("{name}: {e}"))?;
            files.push(package::File {
                name,
                ..package::File::default()
            });
        }
        let to = self.package_dir(build, tag);
        let names: Vec<String> = files.into_iter().map(|f| f.name).collect();
        tokio::task::spawn_blocking(move || {
            let mut manifest = write_sums(&part, names)?;
            let own = crate::artifacts::sha256(&part.join("SHA256SUMS"))?;
            manifest.push((own, "SHA256SUMS".into()));
            let _ = std::fs::remove_dir_all(&to);
            std::fs::rename(&part, &to).map_err(|e| format!("{}: {e}", to.display()))?;
            Ok(manifest)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// The first of `paths` that commit `sha` has: its path and text.
    async fn first_at(&self, sha: &str, paths: &[&str]) -> Option<(String, String)> {
        for path in paths {
            if let Ok(text) = self.git(&["show", &format!("{sha}:{path}")], 30).await {
                return Some((path.to_string(), text));
            }
        }
        None
    }

    /// Makes `tag`, annotated, at `sha`, and pushes it to origin: the clone's
    /// own tag of that name, if any, never reached GitHub.
    async fn make_tag(&self, tag: &str, sha: &str, title: &str) -> Result<(), String> {
        // Not signed: a passphrase prompt would have no terminal here.
        let args = ["tag", "--annotate", "--force", "--no-sign", "-m", title];
        self.git(&[&args[..], &[tag, sha]].concat(), 30)
            .await
            .map_err(|e| format!("git tag {tag}: {e}"))?;
        let cred = self.credentials();
        let mut args: Vec<&str> = cred.iter().map(String::as_str).collect();
        let name = format!("refs/tags/{tag}");
        args.extend(["push", "--quiet", "origin", &name]);
        self.git(&args, 120)
            .await
            .map(|_| ())
            .map_err(|e| format!("git push of {tag}: {e}; nothing was published"))
    }

    /// What the publish of `tag` does now, on its record and the page.
    fn progress(&self, tag: &str, what: &str) {
        let mut inner = self.lock();
        if let Some(r) = inner.releases.get_mut(tag) {
            r.progress = Some(what.to_string());
            self.save_release(r);
        }
        self.publish(&inner);
    }

    /// Publishes release `tag` ([`Self::publish_steps`]): published, with its
    /// URL, or failed, with why, and bana asks again.
    async fn publish_task(self: Arc<Self>, tag: String) {
        let end = self.publish_steps(&tag).await;
        let mut inner = self.lock();
        let inner = &mut *inner;
        if let Some(r) = inner.releases.get_mut(&tag) {
            match end {
                Ok(url) => {
                    eprintln!("bana daemon: {tag} is published: {url}");
                    (r.state, r.url, r.reason) = (release::State::Published, Some(url), None);
                    r.answered_at = Some(now());
                }
                Err(e) => {
                    eprintln!("bana daemon: publishing {tag} failed: {e}");
                    (r.state, r.reason) = (release::State::Failed, Some(e));
                }
            }
            (r.progress, r.updated_at) = (None, now());
            self.save_release(r);
            self.seed.notify_one();
        }
        self.publish(inner);
    }

    /// The publish: the package made afresh, every file still as the build
    /// left it ([`Self::make_package`]); the tag on origin still at the built
    /// commit, or not there yet for a release made from a build, whose tag is
    /// made last of all; the previous release still the notes' one
    /// ([`release::rebased`]); on GitHub, a release already published with
    /// these files (by their digests) is taken as this one, and a draft a
    /// killed gh left is deleted (never with --cleanup-tag), but no other
    /// draft; then `gh release create --verify-tag` from the package with the
    /// notes, `## Tested` and `## Install`, the files and SHA256SUMS. The
    /// release's URL, or why not.
    async fn publish_steps(&self, tag: &str) -> Result<String, String> {
        let s = &self.settings;
        let notes_file = s.dir.join("releases").join(format!("{tag}.notes.md"));
        // What a killed gh release create of bana's left: the notes it sent.
        let sent = std::fs::read_to_string(&notes_file).ok();
        let (sha, build, text, title, makes_tag) = {
            let mut inner = self.lock();
            let r = inner.releases.get_mut(tag).ok_or("the release is gone")?;
            // bana split moved the releases since it was made: its notes were for the other.
            if let Some(why) = release::moved(r, s.public_release(), &s.repo, now()) {
                self.save_release(r);
                return Err(why);
            }
            // Once gh was sent notes, GitHub may have the files: CHANGELOG.md keeps its day.
            if sent.is_none() || r.day.is_none() {
                r.day = Some(today());
                self.save_release(r);
            }
            let n = r.notes.clone().unwrap_or_default();
            (r.sha.clone(), r.build, n.text, n.title, r.makes_tag)
        };
        // A public release: what the owner wrote first, as CHANGELOG.md holds it too.
        let holds = |what: &str, t: &str| {
            match s.public_release() {
            Some(public) => match release::leak(t.as_bytes(), &self.needles()) {
                Some(found) => Err(format!(
                    "the release's {what} {found}, and {public} is public: nothing was published (edit them on bana's page)"
                )),
                None => Ok(()),
            },
            None => Ok(()),
        }
        };
        holds("title holds", title.as_deref().unwrap_or(""))?;
        holds("notes hold", &text)?;
        let dist = self.package_dir(build, tag);
        let log = s.dir.join("releases").join(format!("{tag}.log"));

        self.progress(tag, "making the package");
        let manifest = self.make_package(tag).await?;
        {
            let mut inner = self.lock();
            if let Some(r) = inner.releases.get_mut(tag) {
                r.package = Some(self.packaged(build, r.rev(), tag, &manifest));
                self.save_release(r);
            }
        }
        let upload: Vec<String> = manifest.iter().map(|(_, n)| n.clone()).collect();
        let files = &upload[..upload.len() - 1];

        if let Some(public) = s.public_release() {
            // bana split: the private repo's name, or a build's paths, in a file
            // stop a publish to the public repo.
            self.progress(
                tag,
                "looking in the files for the private repo's name and paths",
            );
            let needles = self.needles();
            let (at, names, path) = (dist.clone(), upload.clone(), s.path.clone());
            let scratch = self.build_dir(build).join("scan.tmp");
            let found = tokio::task::spawn_blocking(move || {
                crate::scan::scan(&at, &names, &needles, &path, &scratch)
            })
            .await
            .map_err(|e| e.to_string())?;
            if let Some((name, what)) = found {
                return Err(format!(
                    "{name} holds {what}, and {public} is public: nothing was published (docs/SPLIT.md: Releases)"
                ));
            }
        }

        self.progress(tag, "checking the tag on origin");
        let cred = self.credentials();
        let (plain, deref) = (format!("refs/tags/{tag}"), format!("refs/tags/{tag}^{{}}"));
        let mut args: Vec<&str> = cred.iter().map(String::as_str).collect();
        args.extend(["ls-remote", "origin", &plain, &deref]);
        let listed = self
            .git(&args, 60)
            .await
            .map_err(|e| format!("git ls-remote: {e}"))?;
        let tagged = match release::peeled(&listed, tag) {
            Some(at) if at == sha => true,
            Some(_) if makes_tag => {
                return Err(format!(
                    "{tag} is on GitHub already, at another commit than build #{build}'s: nothing was published"
                ))
            }
            Some(_) => {
                return Err(format!(
                    "{tag} moved since build #{build}: nothing was published"
                ))
            }
            None if makes_tag => false,
            None => return Err(format!("{tag} is not on origin: nothing was published")),
        };

        self.progress(tag, "checking the previous release");
        match self.find_changes(tag, &sha).await {
            Ok(found) => {
                let mut inner = self.lock();
                let inner = &mut *inner;
                if let Some(r) = inner.releases.get_mut(tag) {
                    let why = release::rebased(r, &sha, found, &s.repo, now());
                    self.save_release(r);
                    if let Some(why) = why {
                        return Err(why);
                    }
                }
            }
            Err(e) => eprintln!("bana daemon: {tag}: the previous release: {e}"),
        }

        let mut deleted = 0;
        loop {
            self.progress(tag, "looking for the release on GitHub");
            let view = self
                .gh(
                    &log,
                    &[
                        "release",
                        "view",
                        tag,
                        "-R",
                        &s.release_repo,
                        "--json",
                        release::VIEW_FIELDS,
                    ],
                    60,
                )
                .await;
            match release::existing(view.as_deref().map_err(String::as_str))? {
                release::Existing::None => break,
                release::Existing::Draft { body, assets }
                    if !release::orphan(&body, &assets, sent.as_deref(), &upload) =>
                {
                    return Err(format!(
                        "a draft {tag} is on GitHub (not bana's): publish or delete it there; nothing was published"
                    ))
                }
                release::Existing::Draft { .. } if deleted < 5 => {
                    self.progress(tag, "deleting a draft an earlier publish left");
                    self.gh(
                        &log,
                        &["release", "delete", tag, "-R", &s.release_repo, "--yes"],
                        60,
                    )
                    .await
                    .map_err(|e| format!("gh release delete: {e}"))?;
                    deleted += 1;
                }
                release::Existing::Draft { .. } => {
                    return Err(format!(
                        "drafts of {tag} are still on GitHub after 5 deletes"
                    ))
                }
                release::Existing::Published { url, assets } => {
                    return if release::same_files(&assets, &manifest) {
                        Ok(url)
                    } else {
                        Err(format!(
                            "a release {tag} is on GitHub already, with other files: {url}"
                        ))
                    };
                }
            }
        }

        let flags = if notes::is_prerelease(tag) || notes::version(tag).is_none() {
            release::flags(tag, Err(""))
        } else {
            let args = release::finals_args(&s.release_repo);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let finals = self.gh(&log, &args, 60).await;
            release::flags(tag, finals.as_deref().map_err(String::as_str))
        };
        let conf = self.conf_at(&sha).await;
        let title = title.unwrap_or_else(|| release::title(&conf, &s.prefix, tag));
        let tested = std::fs::read_to_string(self.build_dir(build).join("report.md"))
            .ok()
            .and_then(|m| release::tested(&m, s.public_release().is_some()));
        let mut platforms: Vec<String> = files
            .iter()
            .filter_map(|f| crate::artifacts::platform(f))
            .collect();
        platforms.sort();
        let install = release::install(&s.release_repo, tag, files, &platforms);
        let body = release::body(&text, tested.as_deref(), install.as_deref());
        // The rest of the release's page, as gh sends it.
        holds("title holds", &title)?;
        holds("notes hold", &body)?;
        if !tagged {
            self.progress(tag, &format!("making the tag {tag}"));
            self.make_tag(tag, &sha, &title).await?;
        }
        std::fs::write(&notes_file, body).map_err(|e| format!("{}: {e}", notes_file.display()))?;
        let public = s.public_release().is_some();
        let args = release::create_args(
            &s.release_repo,
            public,
            tag,
            &title,
            &notes_file,
            &flags,
            &upload,
        );
        self.progress(
            tag,
            &format!("gh release create: uploading {} files", upload.len()),
        );
        let out = self.create(&args, &dist, &log).await?;
        Ok(out
            .lines()
            .map(str::trim)
            .rfind(|l| l.starts_with("https://"))
            .map(String::from)
            .unwrap_or_else(|| format!("https://github.com/{}/releases/tag/{tag}", s.release_repo)))
    }

    /// What a public release must not hold ([`release::leak`]): the private
    /// repository's name, GitHub's runner's paths and this machine's checkouts.
    fn needles(&self) -> Vec<(String, bool)> {
        let s = &self.settings;
        let mut needles = vec![
            (s.repo.clone(), true),
            ("/home/runner/work/".to_string(), false),
            (self.src().to_string_lossy().into_owned(), false),
        ];
        if let Some(c) = &s.checkout {
            needles.push((c.to_string_lossy().into_owned(), false));
        }
        needles
    }

    /// gh in src, its words in the release's log: its stdout, or its last
    /// lines when it failed.
    async fn gh(&self, log: &Path, args: &[&str], secs: u64) -> Result<String, String> {
        let o = self
            .output(&self.settings.gh, args, &self.src(), secs)
            .await;
        let o = match o {
            Ok(o) => o,
            Err(e) => {
                append(log, &format!("$ gh {}\n{e}\n", args.join(" ")));
                return Err(e);
            }
        };
        let (out, err) = (
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        );
        append(log, &format!("$ gh {}\n{out}{err}", args.join(" ")));
        if o.status.success() {
            Ok(out)
        } else {
            Err(match release::tail(&err) {
                t if t.is_empty() => format!("gh exited with {}", o.status.code().unwrap_or(-1)),
                t => t,
            })
        }
    }

    /// `gh release create` from the package, kept awake on macOS, stopped after
    /// the publish timeout (Publish again cleans up the draft it leaves).
    async fn create(&self, args: &[String], dist: &Path, log: &Path) -> Result<String, String> {
        let s = &self.settings;
        append(log, &format!("$ gh {}\n", args.join(" ")));
        let child = Command::new(&s.gh)
            .args(args)
            .current_dir(dist)
            .env("PATH", &s.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("{}: {e}", s.gh))?;
        if cfg!(target_os = "macos") {
            if let Some(pid) = child.id() {
                let _ = Command::new(&s.caffeinate)
                    .args(["-i", "-w", &pid.to_string()])
                    .env("PATH", &s.path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }
        let o = match tokio::time::timeout(s.publish_timeout, child.wait_with_output()).await {
            Err(_) => {
                let why = format!(
                    "gh release create took longer than {}: it was stopped (Publish again deletes the draft it left)",
                    minutes(s.publish_timeout)
                );
                append(log, &format!("{why}\n"));
                return Err(why);
            }
            Ok(Err(e)) => return Err(format!("{}: {e}", s.gh)),
            Ok(Ok(o)) => o,
        };
        let (out, err) = (
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        );
        append(log, &format!("{out}{err}"));
        if o.status.success() {
            Ok(out)
        } else {
            Err(match release::tail(&err) {
                t if t.is_empty() => format!(
                    "gh release create exited with {}",
                    o.status.code().unwrap_or(-1)
                ),
                t => t,
            })
        }
    }

    // ---- fix rounds ----------------------------------------------------------

    /// A fix's refs in src (`refs/bana/fix/<sha7>/…`: its base and its
    /// snapshots) go, once its rounds have.
    async fn forget_refs(&self, fix: &str) {
        let refs = self
            .git(
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    &format!("refs/bana/fix/{fix}"),
                ],
                30,
            )
            .await
            .unwrap_or_default();
        for r in refs.lines().filter(|r| !r.is_empty()) {
            let _ = self.git(&["update-ref", "-d", r], 30).await;
        }
    }

    /// A commit's tree, in src.
    async fn tree(&self, sha: &str) -> Result<String, RoundError> {
        self.git(&["rev-parse", "--verify", &format!("{sha}^{{tree}}")], 30)
            .await
            .map(|t| t.trim().to_string())
            .map_err(|e| RoundError::Failed(format!("{}: {e}", &sha[..7.min(sha.len())])))
    }

    /// Queues round `n` of fix `f`: one build per job at `sha`, with the fix's
    /// ref, tier and before, at the front of the queue. The caller writes
    /// `rs`.
    #[allow(clippy::too_many_arguments)]
    fn queue_round(
        &self,
        inner: &mut Inner,
        f: &fix::Fix,
        rs: &mut Rounds,
        n: u32,
        sha: &str,
        tree: &str,
        jobs: &[String],
        repeat: bool,
    ) {
        let s = &self.settings;
        // The tier the failure ran at, if the daemon has it; else its pushes'.
        let tier = f
            .tier
            .clone()
            .filter(|t| s.tiers.contains(t))
            .unwrap_or_else(|| s.rules.tier.clone());
        let git_ref = f
            .git_ref
            .clone()
            .filter(|r| r.starts_with("refs/"))
            .unwrap_or_else(|| format!("refs/heads/{}", f.branch));
        let before = f.before.clone().unwrap_or_else(|| watch::zeros(sha));
        let mut builds = Vec::new();
        for job in jobs {
            let req = Request {
                trigger: Trigger::Fix,
                git_ref: git_ref.clone(),
                sha: sha.to_string(),
                tier: tier.clone(),
                before: Some(before.clone()),
                fix: Some(f.fix.clone()),
                job: Some(job.clone()),
                round: Some(n),
                ..Request::default()
            };
            let id = self.enqueue(inner, req, true);
            builds.push(RoundBuild {
                id,
                job: job.clone(),
                state: BuildState::Queued,
            });
        }
        eprintln!(
            "bana daemon: fix {} round {n}: builds {:?}",
            f.fix,
            builds.iter().map(|b| b.id).collect::<Vec<_>>()
        );
        rs.rounds.push(Round {
            n,
            sha: sha.to_string(),
            tree: tree.to_string(),
            jobs: jobs.to_vec(),
            builds,
            state: BuildState::Queued,
            repeat,
            queued_at: now(),
            ended_at: None,
        });
        self.run.notify_one();
    }

    /// rounds.json, whole; a round's long poll looks again.
    fn write_rounds(&self, path: &Path, rs: &Rounds) -> Result<(), String> {
        rounds::save(path, rs)?;
        self.rounds.send_modify(|n| *n += 1);
        Ok(())
    }

    /// Brings `fix`'s unfinished rounds up to date with their builds: running,
    /// or how they ended. A build that is gone (cancelled while queued) ended
    /// in error.
    fn sync_rounds(&self, inner: &Inner, fix: &str) {
        let path = rounds::path(&self.settings.dir, fix);
        let mut rs = match rounds::load(&path) {
            Ok(Some(rs)) => rs,
            Ok(None) => return,
            Err(e) => {
                eprintln!("bana daemon: {e}");
                return;
            }
        };
        let running = inner.running.as_ref().map(|r| r.id);
        let mut changed = false;
        for round in rs.rounds.iter_mut().filter(|r| !r.state.finished()) {
            for b in &mut round.builds {
                let state = match inner.records.get(&b.id) {
                    _ if running == Some(b.id) => BuildState::Running,
                    Some(r) => r.build.state,
                    None => BuildState::Error,
                };
                changed |= b.state != state;
                b.state = state;
            }
            let state = rounds::state_of(&round.builds);
            if state != round.state {
                (round.state, changed) = (state, true);
                if state.finished() {
                    round.ended_at = Some(now());
                }
            }
        }
        if changed {
            if let Err(e) = self.write_rounds(&path, &rs) {
                eprintln!("bana daemon: {e}");
            }
        }
    }

    /// The same for build `id`'s fix, if it is a round's.
    fn sync_rounds_of(&self, inner: &Inner, id: u64) {
        if let Some(fix) = inner.records.get(&id).and_then(|r| r.request.fix.clone()) {
            self.sync_rounds(inner, &fix);
        }
    }

    /// A retry joins its round: its job counts by it from now on.
    fn add_round_build(&self, fix: &str, n: u32, id: u64, job: &str) {
        let path = rounds::path(&self.settings.dir, fix);
        let Ok(Some(mut rs)) = rounds::load(&path) else {
            return;
        };
        if let Some(r) = rs.get_mut(n) {
            r.builds.push(RoundBuild {
                id,
                job: job.to_string(),
                state: BuildState::Queued,
            });
            if let Err(e) = self.write_rounds(&path, &rs) {
                eprintln!("bana daemon: {e}");
            }
        }
    }

    /// Why a round that has not started waits, when nothing runs ahead of
    /// it: the paused daemon, Docker, or the owner's `bana ci` (its lock).
    fn round_waiting(&self, inner: &Inner, r: &Round) -> Option<String> {
        // A pause holds pushes only: never a round.
        if r.state != BuildState::Queued || inner.running.is_some() {
            None
        } else {
            inner.waiting.clone().filter(|w| w != PAUSED)
        }
    }

    /// A round as GET …/rounds/{n} says it: its builds, each job's last one
    /// with why it stopped, why it waits (`waiting`), and once it ended, what
    /// failed (each failed build's act.jsonl, folded).
    async fn round_view(&self, fix: &str, rs: &Rounds, r: &Round) -> Value {
        let mut last: BTreeMap<String, u64> = BTreeMap::new();
        for b in &r.builds {
            last.insert(b.job.clone(), b.id);
        }
        let (builds, waiting): (Vec<Value>, Option<String>) = {
            let inner = self.lock();
            let builds = r
                .builds
                .iter()
                .map(|b| {
                    let rec = inner.records.get(&b.id);
                    json!({
                        "id": b.id,
                        "job": b.job,
                        "state": b.state,
                        "attempt": rec.map_or(1, |x| x.request.attempt),
                        "reason": rec.and_then(|x| x.build.reason.clone()),
                        "last": last.get(&b.job) == Some(&b.id),
                    })
                })
                .collect();
            (builds, self.round_waiting(&inner, r))
        };
        let failed: Vec<u64> = r
            .builds
            .iter()
            .filter(|b| last.get(&b.job) == Some(&b.id))
            .filter(|b| matches!(b.state, BuildState::Failure | BuildState::Error))
            .map(|b| b.id)
            .collect();
        let dir = self.settings.dir.join("builds");
        let (failures, errors) = tokio::task::spawn_blocking(move || {
            let (mut failures, mut errors) = (Vec::new(), Vec::new());
            for id in failed {
                let log =
                    std::fs::read(dir.join(id.to_string()).join("act.jsonl")).unwrap_or_default();
                let (f, e) =
                    rounds::failures(&crate::results::fold_json(&String::from_utf8_lossy(&log)));
                let from = |mut x: Value| {
                    x["build"] = json!(id);
                    x
                };
                failures.extend(f.into_iter().map(from));
                errors.extend(e.into_iter().map(from));
            }
            (failures, errors)
        })
        .await
        .unwrap_or_default();
        json!({
            "fix": fix,
            "n": r.n,
            "state": r.state,
            "green": r.state == BuildState::Success,
            "sha": r.sha,
            "tree": r.tree,
            "jobs": r.jobs,
            "repeat": r.repeat,
            "queued_at": r.queued_at,
            "ended_at": r.ended_at,
            "builds": builds,
            "waiting": waiting,
            "failures": failures,
            "errors": errors,
            "limit": rs.limit,
            "rounds_left": rs.left(),
        })
    }

    // ---- running programs ----------------------------------------------------

    /// `program args` in `cwd`, with the daemon's PATH.
    async fn output(
        &self,
        program: &str,
        args: &[&str],
        cwd: &Path,
        secs: u64,
    ) -> Result<std::process::Output, String> {
        output(program, args, cwd, &self.settings.path, secs).await
    }

    /// git in src: its output, or what it said went wrong.
    async fn git(&self, args: &[&str], secs: u64) -> Result<String, String> {
        let o = self
            .output(&self.settings.git, args, &self.src(), secs)
            .await?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            Err(failure(&o))
        }
    }

    /// `-c` options that make gh git's only credential helper.
    fn credentials(&self) -> [String; 4] {
        [
            "-c".into(),
            "credential.helper=".into(),
            "-c".into(),
            format!(
                "credential.helper=!{} auth git-credential",
                sh_quote(&self.settings.gh)
            ),
        ]
    }

    // ---- the watcher -----------------------------------------------------------

    async fn watcher(self: Arc<Self>) {
        let first = tokio::time::Instant::now() + self.first_poll;
        let mut tick = tokio::time::interval_at(first, self.settings.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut stop = self.stop.subscribe();
        // When the labels were last listed: only what changed since is asked for.
        let mut listed = None;
        // The issues left as they are, and when each last changed.
        let mut refused = BTreeMap::new();
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.poll.notified() => {}
                _ = stop.changed() => return,
            }
            self.lock().polling = true;
            self.poll_once().await;
            let fetched = {
                let mut inner = self.lock();
                (inner.polling, inner.polls) = (false, inner.polls + 1);
                inner.watcher.fetch_error.is_none() && !inner.stopping
            };
            if !fetched {
                continue;
            }
            let mut said = Vec::new();
            if let Some(label) = &self.settings.label {
                let at = now();
                match self.take_labels(label, listed).await {
                    Ok(()) => listed = Some(at),
                    Err(e) => said.push(e),
                }
            }
            // A pause leaves the issues with their label.
            if let (Some(label), false) = (&self.settings.issue_label, self.paused_flag().exists())
            {
                let done = self.take_issues(label, &mut refused).await;
                said.extend(done.err().map(|e| format!("issues: {e}")));
            }
            let said = (!said.is_empty()).then(|| said.join("; "));
            let mut inner = self.lock();
            if inner.watcher.label_error != said {
                if let Some(e) = &said {
                    eprintln!("bana daemon: {}: labels: {e}", self.settings.prefix);
                }
                inner.watcher.label_error = said;
                self.publish(&inner);
            }
        }
    }

    /// The jobs asked for on GitHub: each open pull request labelled `label`
    /// (its branch at `daemon.tier`) or `label:TIER` has its head queued, then
    /// the label goes, which is how the pull request shows bana took it. Until
    /// GitHub says it is gone, the build remembers it ([`Request::label`]), so
    /// a restart in between queues nothing twice. A label bana cannot take (a
    /// fork's branch, one `daemon.branches` leaves out, no such tier) stays,
    /// and *Pushes not built* says why. `listed`: when the labels were last
    /// listed (none: every open pull request is asked for).
    async fn take_labels(&self, label: &str, listed: Option<i64>) -> Result<(), String> {
        let left: Vec<(String, String)> = {
            let inner = self.lock();
            let marked = |r: &Record| Some((r.request.asked.clone()?, r.request.label.clone()?));
            inner.records.values().filter_map(marked).collect()
        };
        for (pull, name) in left {
            self.unlabel(pull.trim_start_matches('#'), &name).await?;
        }
        let repo = &self.settings.repo;
        let mut path =
            format!("repos/{repo}/issues?state=open&sort=updated&direction=desc&per_page=100");
        if let Some(at) = listed {
            path.push_str(&format!("&since={}", actlog::utc(at - LABEL_OVERLAP)));
        }
        // The label is a word (Settings::parse), so it needs no quoting here.
        let query = format!(
            ".[] | select(.pull_request) | .number as $n | .labels[].name | select(. == \"{label}\" or startswith(\"{label}:\")) | \"\\($n) \\(.)\""
        );
        let listing = self.gh_api(&["--paginate", &path, "--jq", &query]).await?;
        for line in listing.lines() {
            if let Some((pull, name)) = line.split_once(' ') {
                self.take_label(label, pull, name).await?;
            }
        }
        Ok(())
    }

    /// Queues what label `name` on pull request `pull` asks for, then takes it off.
    async fn take_label(&self, label: &str, pull: &str, name: &str) -> Result<(), String> {
        let s = &self.settings;
        let path = format!("repos/{}/pulls/{pull}", s.repo);
        let query = r#""\(.head.repo.full_name) \(.head.sha) \(.head.ref)""#;
        let head = self.gh_api(&[&path, "--jq", query]).await?;
        let mut head = head.trim().splitn(3, ' ');
        let (Some(from), Some(sha), Some(branch)) = (head.next(), head.next(), head.next()) else {
            return Err(format!("#{pull}: GitHub named no head"));
        };
        let git_ref = format!("refs/heads/{branch}");
        let tier = name
            .strip_prefix(label)
            .and_then(|t| t.strip_prefix(':'))
            .unwrap_or(&s.rules.tier);
        let why = if !from.eq_ignore_ascii_case(&s.repo) {
            Some("from a fork".to_string())
        } else if s.rules.tier_for(&git_ref).is_none() {
            Some("not in daemon.branches".to_string())
        } else {
            s.known_tier(tier).err()
        };
        {
            let mut inner = self.lock();
            let inner = &mut *inner;
            if let Some(why) = why {
                let why = format!("label {name} on #{pull}: {why}");
                let said = |k: &Skipped| k.why == why && k.sha == sha;
                if !inner.state.skipped.iter().any(said) {
                    skipped(&mut inner.state, git_ref, sha.to_string(), &why);
                    self.save_state(&inner.state);
                    self.publish(inner);
                }
                return Ok(());
            }
            // Pushed to since the fetch: the next one has it, and the label waits.
            if inner.state.heads.get(&git_ref).map(String::as_str) != Some(sha) {
                return Ok(());
            }
            let (id, there) = self.queue_one(
                inner,
                Request {
                    trigger: Trigger::Queue,
                    git_ref,
                    sha: sha.to_string(),
                    tier: tier.to_string(),
                    asked: Some(format!("#{pull}")),
                    label: Some(name.to_string()),
                    ..Request::default()
                },
            );
            if !there {
                eprintln!("bana daemon: build {id} queued: label {name} on #{pull}");
            }
        }
        self.run.notify_one();
        self.unlabel(pull, name).await
    }

    /// Takes label `name` off pull request `pull`; its builds forget it once
    /// GitHub says it is gone (now, or before).
    async fn unlabel(&self, pull: &str, name: &str) -> Result<(), String> {
        let path = format!(
            "repos/{}/issues/{pull}/labels/{}",
            self.settings.repo,
            url_encode(name)
        );
        match self.gh_api(&["-X", "DELETE", &path]).await {
            Err(e) if !e.contains("HTTP 404") => {
                return Err(format!("{name} stays on #{pull}: {e}"));
            }
            _ => {}
        }
        let asked = format!("#{pull}");
        let mut inner = self.lock();
        for r in inner.records.values_mut() {
            let q = &mut r.request;
            if q.asked.as_ref() == Some(&asked) && q.label.as_deref() == Some(name) {
                q.label = None;
                self.save(r);
            }
        }
        Ok(())
    }

    /// `gh api args`: what it printed, or what it said went wrong.
    async fn gh_api(&self, args: &[&str]) -> Result<String, String> {
        let s = &self.settings;
        let args = [&["api"], args].concat();
        let o = self.output(&s.gh, &args, &s.dir, 30).await?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            Err(failure(&o))
        }
    }

    async fn poll_once(&self) {
        let cred = self.credentials();
        let mut fetch: Vec<&str> = cred.iter().map(String::as_str).collect();
        fetch.extend([
            "fetch",
            "--prune",
            "--quiet",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
            "+refs/tags/*:refs/tags/*",
        ]);
        let format = format!("--format={}", watch::REFS_FORMAT);
        let listed = match self.git(&fetch, 60).await {
            Ok(_) => {
                self.git(
                    &["for-each-ref", &format, "refs/remotes/origin", "refs/tags"],
                    30,
                )
                .await
            }
            Err(e) => Err(format!("fetch: {e}")),
        };
        // Only a listing that worked is compared: an empty one reads as every
        // ref deleted.
        let listing = match listed {
            Ok(l) => l,
            Err(e) => {
                let mut inner = self.lock();
                inner.watcher.fetch_error = Some(e);
                self.publish(&inner);
                return;
            }
        };
        let now_heads = watch::parse_refs(&listing);
        // Before the new heads queue: a build never starts ahead of its dependencies.
        if self.lock().state.heads != now_heads {
            self.read_deps(&now_heads).await;
        }
        let (saved, changes) = {
            let mut inner = self.lock();
            inner.watcher.fetched_at = Some(now());
            inner.watcher.fetch_error = None;
            if !inner.state.first_start_done {
                // The first start: a baseline, nothing is built.
                inner.state.heads = now_heads;
                inner.state.first_start_done = true;
                self.save_state(&inner.state);
                self.publish(&inner);
                return;
            }
            let changes = watch::diff(Some(&inner.state.heads), &now_heads);
            (inner.state.heads.clone(), changes)
        };
        if changes.is_empty() {
            self.publish(&self.lock());
            return;
        }
        let mut pushed = Vec::new();
        let mut unread = Vec::new();
        for sha in watch::to_read(&changes, &self.settings.rules) {
            match self.read_head(&sha).await {
                Ok(p) => pushed.push(p),
                Err(e) => {
                    eprintln!("bana daemon: cannot read {sha}: {e}");
                    unread.push(sha);
                }
            }
        }
        // A head git could not read now is read again next time: its ref keeps
        // its old head, so it still differs then.
        let mut heads = now_heads;
        let changes: Vec<_> = changes
            .into_iter()
            .filter(|c| {
                let skip = c.head().is_some_and(|h| unread.iter().any(|u| u == h));
                if skip {
                    match saved.get(c.git_ref()) {
                        Some(old) => heads.insert(c.git_ref().to_string(), old.clone()),
                        None => heads.remove(c.git_ref()),
                    };
                }
                !skip
            })
            .collect();
        let mut unpin = Vec::new();
        {
            let mut inner = self.lock();
            let inner = &mut *inner;
            let built = built(&inner.records);
            let queue: Vec<Request> = inner
                .state
                .queue
                .iter()
                .filter_map(|id| inner.records.get(id).map(|r| r.request.clone()))
                .collect();
            let running = inner
                .running
                .as_ref()
                .and_then(|r| inner.records.get(&r.id))
                .map(|r| r.request.clone());
            let rules = &self.settings.rules;
            for a in watch::decide(&changes, rules, &pushed, &built, &queue, running.as_ref()) {
                match a {
                    // The tag Publish made: its release has its build already.
                    Action::Enqueue { git_ref, sha, .. }
                        if git_ref
                            .strip_prefix("refs/tags/")
                            .and_then(|t| inner.releases.get(t))
                            .is_some_and(|r| r.makes_tag && r.sha == sha) => {}
                    Action::Enqueue { git_ref, sha, tier } => {
                        self.enqueue(
                            inner,
                            Request {
                                git_ref,
                                sha,
                                tier,
                                ..Request::default()
                            },
                            false,
                        );
                    }
                    Action::Replace { id, sha } => {
                        if let Some(r) = inner.records.get_mut(&id) {
                            r.request.sha = sha;
                            self.save(r);
                        }
                        // A tag pushed again while its build waits: its release follows.
                        self.release_queued(inner, id);
                    }
                    Action::Drop { id, why } => {
                        eprintln!("bana daemon: build {id} dropped: {why}");
                        self.unqueue(inner, id);
                    }
                    Action::SupersedeRunning { id, reason } => {
                        if let Some(r) = inner.running.as_ref().filter(|r| r.id == id) {
                            let _ = r.cancel.send(reason);
                        }
                    }
                    Action::SkippedMarker { git_ref, sha } => {
                        skipped(&mut inner.state, git_ref, sha, "skip marker")
                    }
                    Action::NoWorkflow { git_ref, sha } => {
                        skipped(&mut inner.state, git_ref, sha, "no workflow")
                    }
                    Action::Forget { git_ref } => {
                        inner.state.green.remove(&git_ref);
                        unpin.push(watch::green_pin(&git_ref));
                    }
                }
            }
            inner.state.heads = heads;
            self.save_state(&inner.state);
            self.publish(inner);
        }
        for pin in unpin {
            let _ = self.git(&["update-ref", "-d", &pin], 30).await;
        }
        self.run.notify_one();
    }

    /// What the rules need of a new head: its message, and whether the
    /// workflow is in it. An error means git could not read it now.
    async fn read_head(&self, sha: &str) -> Result<Pushed, String> {
        let message = self.git(&["log", "-1", "--format=%B", sha], 30).await?;
        let wf = format!(".github/workflows/{}", self.settings.workflow);
        let tree = self
            .git(&["ls-tree", "--name-only", sha, "--", &wf], 30)
            .await?;
        Ok(Pushed {
            sha: sha.to_string(),
            message,
            workflow: !tree.trim().is_empty(),
        })
    }

    // ---- the runner --------------------------------------------------------------

    async fn runner(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        loop {
            if *stop.borrow() {
                return;
            }
            match self.next_build().await {
                Some((id, cancel)) => self.run_build(id, cancel).await,
                None => tokio::select! {
                    _ = self.run.notified() => {}
                    _ = tokio::time::sleep(self.settings.recheck) => {}
                    _ = stop.changed() => return,
                },
            }
        }
    }

    /// The queued build to start next: the first that nothing holds.
    fn next_up(&self, inner: &Inner) -> Option<u64> {
        inner.state.queue.iter().copied().find(|id| {
            inner
                .records
                .get(id)
                .is_some_and(|r| self.held(inner, &r.request).is_none())
        })
    }

    /// Why a queued build may not start whatever else is free: the owner
    /// paused automatic builds, or its branch depends on one that has not
    /// passed. Neither holds what was asked to run now, nor a fix's round.
    fn held(&self, inner: &Inner, r: &Request) -> Option<String> {
        if !r.is_held_by_pause() {
            return None;
        }
        if inner.state.paused {
            return Some(PAUSED.into());
        }
        let branch = r.git_ref.strip_prefix("refs/heads/")?;
        let deps = inner.deps.get(branch)?;
        deps.iter().find_map(|d| self.dependency(inner, d))
    }

    /// Why a build waits for `branch`, which it depends on; none once that
    /// branch's head passed at its pushes' tier, or when no push of it builds
    /// (its rules, a skip marker), or it is gone.
    fn dependency(&self, inner: &Inner, branch: &str) -> Option<String> {
        let git_ref = format!("refs/heads/{branch}");
        let sha = inner.state.heads.get(&git_ref)?;
        let tier = self.settings.rules.tier_for(&git_ref)?;
        let whole = |q: &Request| q.is_whole() && q.sha == *sha && q.tier == tier;
        let ended = inner.records.values().rev().find(|r| {
            whole(&r.request) && matches!(r.build.state, BuildState::Success | BuildState::Failure)
        });
        let passed = match ended {
            Some(r) => r.build.state == BuildState::Success,
            // Its build may have left the history.
            None => inner.state.green.get(&git_ref) == Some(sha),
        };
        if passed {
            return None;
        }
        if busy(inner).iter().any(whole) {
            return Some(format!("after its dependency {branch}"));
        }
        if ended.is_some() {
            return Some(format!("its dependency {branch} failed"));
        }
        let left_out = |k: &Skipped| k.git_ref == git_ref && k.sha == *sha;
        if inner.state.skipped.iter().any(left_out) {
            return None;
        }
        Some(format!("its dependency {branch} was not built"))
    }

    /// Reads BRANCH-DEP.md ([`deps`]) at `heads`, as fetched. When git cannot
    /// say, what was read before stays.
    async fn read_deps(&self, heads: &Heads) {
        let (table, files) = match self.dep_table(heads).await {
            Ok(t) => t,
            Err(e) => {
                eprintln!("bana daemon: {}: {}: {e}", self.settings.prefix, deps::FILE);
                return;
            }
        };
        let mut inner = self.lock();
        (inner.deps, inner.dep_files) = (table, files);
    }

    async fn dep_table(
        &self,
        heads: &Heads,
    ) -> Result<(deps::Table, BTreeMap<String, deps::Table>), String> {
        let origin = "refs/remotes/origin/";
        // A clone that does not know its default branch has the branches' own copies alone.
        let head = "refs/remotes/origin/HEAD";
        let find = ["rev-parse", "--verify", "--quiet", head];
        let (merged, default) = if self.git(&find, 30).await.is_ok() {
            // The default branch is in the list too: nothing waits for it.
            let merged = format!("--merged={head}");
            let args = ["for-each-ref", &merged, "--format=%(refname)", origin];
            (self.git(&args, 30).await?, self.dep_file(head).await?)
        } else {
            Default::default()
        };
        let merged: BTreeSet<&str> = merged
            .lines()
            .filter_map(|l| l.trim().strip_prefix(origin))
            .collect();
        let known = self.lock().dep_files.clone();
        let mut files = BTreeMap::new();
        let mut own = Vec::new();
        for (git_ref, sha) in heads {
            let Some(branch) = git_ref.strip_prefix("refs/heads/") else {
                continue;
            };
            if merged.contains(branch) {
                continue;
            }
            if !files.contains_key(sha) {
                let table = match known.get(sha) {
                    Some(t) => t.clone(),
                    None => self.dep_file(sha).await?,
                };
                files.insert(sha.clone(), table);
            }
            own.push((branch, sha));
        }
        let own = own.into_iter().map(|(b, sha)| (b, &files[sha]));
        let mut table = deps::without_cycles(&deps::effective(&default, own));
        for on in table.values_mut() {
            on.retain(|d| {
                !merged.contains(d.as_str()) && heads.contains_key(&format!("refs/heads/{d}"))
            });
        }
        table.retain(|_, on| !on.is_empty());
        Ok((table, files))
    }

    /// The file at `commit`; an empty table when it is not there.
    async fn dep_file(&self, commit: &str) -> Result<deps::Table, String> {
        let there = ["ls-tree", "--name-only", commit, "--", deps::FILE];
        if self.git(&there, 30).await?.trim().is_empty() {
            return Ok(deps::Table::new());
        }
        let blob = format!("{commit}:{}", deps::FILE);
        Ok(deps::parse(
            &self.git(&["cat-file", "-p", &blob], 30).await?,
        ))
    }

    /// Marks the queue as waiting, and why.
    fn hold(&self, why: Option<&str>) {
        let mut inner = self.lock();
        inner.waiting = why.map(String::from);
        self.publish(&inner);
    }

    /// The next build, once its gates are open (not a push while paused,
    /// Docker up, the lock ours): it is now the running one, and the lock is
    /// held for it. The registry's runner asks the project whose build is next in line first.
    async fn next_build(&self) -> Option<(u64, mpsc::UnboundedReceiver<String>)> {
        let id = {
            let mut inner = self.lock();
            let built = built(&inner.records);
            let done: Vec<u64> = inner
                .state
                .queue
                .iter()
                .copied()
                .filter(|id| {
                    inner
                        .records
                        .get(id)
                        .is_none_or(|r| r.request.already_built(&built))
                })
                .collect();
            for id in &done {
                self.unqueue(&mut inner, *id);
            }
            if !done.is_empty() {
                self.save_state(&inner.state);
            }
            if inner.state.queue.is_empty() {
                (inner.waiting, inner.watcher.lock_holder) = (None, None);
                self.publish(&inner);
                return None;
            }
            if inner.stopping {
                return None;
            }
            // Paused, or behind a branch it depends on: that build waits, the
            // rest may pass it.
            let Some(id) = self.next_up(&inner) else {
                inner.waiting = inner.state.paused.then(|| PAUSED.into());
                self.publish(&inner);
                return None;
            };
            id
        };
        // A build on split.repo's GitHub Actions needs neither Docker nor act
        // here: it holds the build slot alone.
        let remote = {
            let inner = self.lock();
            let r = &inner.records.get(&id)?.request;
            self.settings.remote(r)
        };
        if !remote {
            let docker = self
                .output(&self.settings.docker, &["info"], &self.settings.dir, 30)
                .await
                .is_ok_and(|o| o.status.success());
            self.lock().watcher.docker = docker;
            if !docker {
                self.hold(Some("waiting for Docker"));
                return None;
            }
        }
        let label = {
            let inner = self.lock();
            let r = &inner.records.get(&id)?.request;
            format!(
                "bana daemon: build {id}, {} {} ({})",
                watch::short_ref(&r.git_ref),
                r.sha.get(..7).unwrap_or(&r.sha),
                self.settings.prefix
            )
        };
        if !remote {
            if let Err(holder) = self.take_lock(&label).await {
                self.lock().watcher.lock_holder = Some(holder);
                self.hold(Some("waiting for your bana ci"));
                return None;
            }
        }
        let mut inner = self.lock();
        inner.watcher.lock_holder = None;
        inner.waiting = None;
        // It may have been cancelled, or the project paused, meanwhile.
        if self.next_up(&inner) != Some(id) || inner.stopping {
            drop(inner);
            self.release_lock(&[std::process::id()]);
            self.run.notify_one();
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        inner.state.queue.retain(|q| *q != id);
        inner.running = Some(Running {
            id,
            since: Instant::now(),
            cancel: tx,
        });
        self.save_state(&inner.state);
        self.sync_rounds_of(&inner, id);
        self.publish(&inner);
        Some((id, rx))
    }

    async fn run_build(&self, id: u64, cancel: mpsc::UnboundedReceiver<String>) {
        match self.prepare(id).await {
            Ok(list) => self.act(id, list, cancel).await,
            Err(why) => {
                self.could_not_start(id, &why);
                self.write_report(id).await;
            }
        }
        let _ = std::fs::remove_file(self.build_dir(id).join("secrets"));
        let pid = self.lock().records.get(&id).and_then(|r| r.pid);
        self.release_lock(&[std::process::id(), pid.unwrap_or(0)]);
        let forgotten = {
            let mut inner = self.lock();
            inner.running = None;
            let retried = inner
                .records
                .get(&id)
                .filter(|r| r.request.trigger == Trigger::Retry && r.build.state.finished())
                .map(|r| r.request.clone());
            if let Some(req) = retried {
                self.settle_interrupted(&mut inner, &req);
            }
            self.sync_rounds_of(&inner, id);
            // Its files are collected and its report written: its release may ask.
            self.release_sync(&mut inner, id);
            let forgotten = self.prune(&mut inner);
            self.save_state(&inner.state);
            self.publish(&inner);
            forgotten
        };
        self.post.notify_one();
        for fix in forgotten {
            self.forget_refs(&fix).await;
        }
    }

    /// Everything before act: the checkout, the job list, the event and the
    /// secrets. An error is why the build could not start.
    async fn prepare(&self, id: u64) -> Result<Vec<(u32, String)>, String> {
        let s = &self.settings;
        let req = self
            .lock()
            .records
            .get(&id)
            .map(|r| r.request.clone())
            .ok_or("no such build")?;
        let dir = self.build_dir(id);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let short = req.sha.get(..7).unwrap_or(&req.sha).to_string();
        self.git(
            &["checkout", "--quiet", "--force", "--detach", &req.sha],
            120,
        )
        .await
        .map_err(|e| format!("checkout {short}: {e}"))?;
        self.git(&["clean", "-ffdxq"], 120).await?;
        if self.src().join(".gitmodules").exists() {
            let cred = self.credentials();
            let mut args: Vec<&str> = cred.iter().map(String::as_str).collect();
            args.extend([
                "-c",
                "url.https://github.com/.insteadOf=git@github.com:",
                "submodule",
                "update",
                "--init",
                "--recursive",
                "--force",
            ]);
            self.git(&args, 600)
                .await
                .map_err(|e| format!("submodules: {e}"))?;
        }

        let script = s.script.to_string_lossy().into_owned();
        let list = Command::new(&s.bash)
            .args([script.as_str(), "ci", "--list"])
            .env_clear()
            .envs(s.child_env(id))
            .current_dir(&dir)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let list = match tokio::time::timeout(Duration::from_secs(120), list).await {
            Err(_) => return Err("bana ci --list took longer than 120 s".into()),
            Ok(Err(e)) => return Err(format!("{}: {e}", s.bash)),
            Ok(Ok(o)) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(Ok(o)) => return Err(failure(&o)),
        };
        std::fs::write(dir.join("jobs.txt"), &list).map_err(|e| e.to_string())?;

        let green = self.lock().state.green.clone();
        let mut before = watch::before_for(&req, &green);
        let mut forced = false;
        if !watch::is_zeros(&before) {
            let o = self
                .output(
                    &s.git,
                    &["merge-base", "--is-ancestor", &before, &req.sha],
                    &self.src(),
                    30,
                )
                .await?;
            match o.status.code() {
                Some(0) => {}
                Some(1) => forced = true,
                // `before` is not in the clone: diff as for a new ref.
                _ => before = watch::zeros(&req.sha),
            }
        }
        let text = self
            .git(
                &[
                    "log",
                    "-1",
                    &format!("--format={}", watch::COMMIT_FORMAT),
                    &req.sha,
                ],
                30,
            )
            .await?;
        let head =
            watch::parse_commit(&text).ok_or_else(|| format!("cannot read commit {short}"))?;
        let default_branch = self
            .git(
                &[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    "refs/remotes/origin/HEAD",
                ],
                30,
            )
            .await
            .map(|b| b.trim().trim_start_matches("origin/").to_string())
            .unwrap_or_default();
        let project = Project {
            repo: s.repo.clone(),
            default_branch,
            login: s.login.clone(),
            tier_input: s.tier_input.clone(),
        };
        let event = watch::event_payload(&project, &req, &before, forced, &head);
        write_json(&dir.join("event.json"), &event).map_err(|e| e.to_string())?;

        let token = match if req.is_fix() { s.fix_token } else { s.token } {
            JobToken::Gh => self
                .output(&s.gh, &["auth", "token"], &dir, 30)
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default(),
            JobToken::Empty => String::new(),
        };
        write_secret(&dir.join("secrets"), &format!("GITHUB_TOKEN={token}\n"))
            .map_err(|e| format!("secrets: {e}"))?;
        if let Some(fix) = &req.fix {
            // A round runs Claude's snapshot, whose bana.conf could loosen act
            // (act.args, act.network): act.sh takes those from the failing
            // commit's instead (BANA_ROUND_CONF). None found: act's defaults.
            let text = self.base_conf(fix).await;
            std::fs::write(dir.join("round.conf"), text).map_err(|e| format!("round.conf: {e}"))?;
        }

        let mut inner = self.lock();
        if let Some(r) = inner.records.get_mut(&id) {
            r.request.before = Some(before);
            r.forced = forced;
            self.save(r);
        }
        Ok(actlog::parse_list(&list))
    }

    /// The bana.conf of fix `fix`'s failing commit, in src (empty if none).
    async fn base_conf(&self, fix: &str) -> String {
        let Some(f) = fix::fixes(&self.settings.dir)
            .into_iter()
            .find(|f| f.fix == fix)
        else {
            return String::new();
        };
        self.conf_at(&f.sha).await
    }

    /// The bana.conf of commit `sha`, in src, where bana looks for it (empty if none).
    async fn conf_at(&self, sha: &str) -> String {
        for name in ["bana.conf", ".github/bana.conf"] {
            if let Ok(text) = self.git(&["show", &format!("{sha}:{name}")], 30).await {
                return text;
            }
        }
        String::new()
    }

    /// At the build's end: results.jsonl and report.md in its directory, with
    /// the standards of the built commit's bana.conf, and the report's rows in
    /// build.json (the history's chip).
    async fn write_report(&self, id: u64) {
        let Some(rec) = self.lock().records.get(&id).cloned() else {
            return;
        };
        // A round's standards are the failing commit's, as its act settings
        // are (round.conf): Claude's snapshot could relabel what failed.
        let conf = match &rec.request.fix {
            Some(fix) => match std::fs::read_to_string(self.build_dir(id).join("round.conf")) {
                Ok(text) => text,
                Err(_) => self.base_conf(fix).await,
            },
            None => self.conf_at(&rec.request.sha).await,
        };
        let s = &self.settings;
        let version = self
            .output("act", &["--version"], &self.src(), 10)
            .await
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let out = String::from_utf8_lossy(&o.stdout).into_owned();
                out.lines()
                    .next()?
                    .split_whitespace()
                    .last()
                    .map(String::from)
            });
        let machine = match &rec.remote {
            Some(r) => format!("{}'s GitHub Actions ({})", r.repo, r.label()),
            None => s.machine.clone(),
        };
        let (repo, bana) = (s.repo.clone(), s.bana_commit.clone());
        let dir = self.build_dir(id);
        let made = tokio::task::spawn_blocking(move || {
            // What a builder's own results.jsonl says stays.
            crate::report::write_build(&dir, id, &conf, |b| {
                b.repo = b.repo.take().or(Some(repo));
                b.machine = b.machine.take().or(Some(machine));
                b.bana = b.bana.take().or(bana);
                if let (Some(v), "act") = (version, b.builder.as_str()) {
                    b.builder = format!("act {v}");
                }
            })
        })
        .await;
        match made {
            Ok(Ok(rows)) => {
                let mut inner = self.lock();
                if let Some(rec) = inner.records.get_mut(&id) {
                    rec.standards = rows;
                    self.save(rec);
                }
                self.publish(&inner);
            }
            Ok(Err(e)) => eprintln!("bana daemon: build {id}: report: {e}"),
            Err(e) => eprintln!("bana daemon: build {id}: report: {e}"),
        }
    }

    fn could_not_start(&self, id: u64, why: &str) {
        eprintln!("bana daemon: build {id} could not start: {why}");
        let mut inner = self.lock();
        let inner = &mut *inner;
        let Some(rec) = inner.records.get_mut(&id) else {
            return;
        };
        let old = rec.build.clone();
        if rec.build.state == BuildState::Queued {
            rec.build = Build::new(&[], now());
        }
        rec.build.last_error = Some(why.to_string());
        rec.build.finish(Some(1), None, now());
        let updates = actlog::status_updates(&old, &rec.build, &self.report(rec));
        want(rec, updates, &mut inner.seq);
        self.save(rec);
    }

    /// Runs act (`bana ci`), streams its log into the build, and ends it.
    async fn act(
        &self,
        id: u64,
        list: Vec<(u32, String)>,
        mut cancel: mpsc::UnboundedReceiver<String>,
    ) {
        let s = &self.settings;
        let dir = self.build_dir(id);
        let (tier, job, is_round, split_env, whole) = {
            let mut inner = self.lock();
            let inner = &mut *inner;
            let Some(rec) = inner.records.get_mut(&id) else {
                return;
            };
            let old = rec.build.clone();
            rec.build = Build::new(&list, now());
            let split_env = s.split_env(&rec.request);
            rec.remote = s
                .split_repo
                .clone()
                .filter(|_| !split_env.is_empty())
                .map(|repo| actlog::Remote {
                    repo,
                    ..actlog::Remote::default()
                });
            if let Ok(reason) = cancel.try_recv() {
                if inner.stopping && reason == INTERRUPTED {
                    // The daemon stops before act ran: it is queued again as it was.
                    rec.build = Build::default();
                    self.save(rec);
                    inner.state.queue.insert(0, id);
                    self.save_state(&inner.state);
                    return;
                }
                // Cancelled while it was being checked out (or its project
                // removed): nothing ran, nothing is posted.
                rec.build.finish(None, Some(&reason), now());
                self.save(rec);
                return;
            }
            let updates = actlog::status_updates(&old, &rec.build, &self.report(rec));
            want(rec, updates, &mut inner.seq);
            self.save(rec);
            let tier = rec.request.tier.clone();
            let job = rec.request.job.clone();
            let is_round = rec.request.is_fix();
            let whole = rec.request.is_whole() && split_env.is_empty();
            self.publish(inner);
            (tier, job, is_round, split_env, whole)
        };
        let remote = !split_env.is_empty();
        // The workflow with bana's step in each job, which keeps what it made.
        let outputs = if whole { self.outputs(id).await } else { None };
        self.post.notify_one();

        let port = free_port().unwrap_or(34567);
        let mut cmd = Command::new(&s.bash);
        cmd.arg(&s.script).arg("ci");
        if !tier.is_empty() {
            cmd.arg(&tier);
        }
        if let Some(job) = job.as_deref().filter(|j| *j != rounds::ALL) {
            cmd.args(["-j", job]);
        }
        cmd.args(["--event", "event.json", "--"]).args(s.act_flags(
            id,
            port,
            outputs.as_ref().map(|(_, out)| out.as_path()),
        ));
        // A round runs Claude's code: without a token, act does not fetch
        // actions either, and uses those the daemon's builds cached.
        if is_round && s.fix_token == JobToken::Empty {
            cmd.arg("--action-offline-mode");
        }
        cmd.env_clear().envs(s.child_env(id)).envs(split_env);
        if is_round {
            cmd.env("BANA_ROUND_CONF", dir.join("round.conf"));
        }
        if let Some((workflow, _)) = &outputs {
            cmd.env("BANA_BUILD_WORKFLOW", workflow);
        }
        cmd.current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // A daemon started in the background (`&`) ignores SIGINT, and act
        // would inherit that: the cancel's SIGINT must reach it.
        // SAFETY: only signal(), which is async-signal-safe, between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                {
                    let mut inner = self.lock();
                    let inner = &mut *inner;
                    if let Some(rec) = inner.records.get_mut(&id) {
                        let old = rec.build.clone();
                        rec.build.last_error = Some(format!("{}: {e}", s.bash));
                        rec.build.finish(Some(1), None, now());
                        let updates = actlog::status_updates(&old, &rec.build, &self.report(rec));
                        want(rec, updates, &mut inner.seq);
                        self.save(rec);
                    }
                }
                self.write_report(id).await;
                return;
            }
        };
        let pid = child.id().unwrap_or(0);
        // `bana ci` execs act, or, with jobs that need systemd, stays act's
        // parent until the last act (in a systemd container) ends: either way
        // this pid holds the lock while act runs, even if the daemon dies.
        let start = started(&s.path, pid).await;
        if !remote {
            let label = self.lock_label();
            self.write_owner(pid, &start, &label);
        }
        {
            let mut inner = self.lock();
            if let Some(rec) = inner.records.get_mut(&id) {
                (rec.pid, rec.pid_start, rec.port) = (Some(pid), Some(start), Some(port));
                self.save(rec);
            }
        }
        if cfg!(target_os = "macos") {
            // Keeps the Mac from idle sleep while act runs; exits with act.
            let _ = Command::new(&s.caffeinate)
                .args(["-i", "-w", &pid.to_string()])
                .env("PATH", &s.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }

        let (tx, mut lines) = mpsc::unbounded_channel();
        let readers = [
            tokio::spawn(read_lines(child.stdout.take(), tx.clone())),
            tokio::spawn(read_lines(child.stderr.take(), tx)),
        ];
        let mut log = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("act.jsonl"))
        {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("bana daemon: act.jsonl: {e}");
                None
            }
        };
        let deadline = tokio::time::Instant::now() + s.timeout;
        let far = deadline + Duration::from_secs(86_400 * 365);
        let (mut exit, mut drain_until) = (None, None);
        // The cancel ladder: the rung reached (1: SIGINT sent, 2: the second
        // one, 3: the tree killed), and when the next one is due.
        let mut ladder: Option<(u8, tokio::time::Instant)> = None;
        loop {
            tokio::select! {
                line = lines.recv() => match line {
                    Some(l) => self.fold_line(id, log.as_mut(), &l),
                    None => break,
                },
                status = child.wait(), if exit.is_none() => {
                    exit = Some(status.ok().and_then(|s| s.code()));
                    let _ = std::fs::remove_file(dir.join("secrets"));
                    // Something act left behind may hold its pipes open.
                    drain_until = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                }
                _ = tokio::time::sleep_until(drain_until.unwrap_or(far)), if drain_until.is_some() => break,
                Some(reason) = cancel.recv(), if exit.is_none() => match ladder {
                    None => {
                        self.begin_cancel(id, log.as_mut(), &reason, pid);
                        ladder = Some((1, tokio::time::Instant::now() + self.waits()[0]));
                    }
                    // The daemon stops during a cancel: the short waits from here.
                    Some((rung @ 1..=2, due)) if self.lock().stopping => {
                        let short = tokio::time::Instant::now() + s.ladder_short[rung as usize - 1];
                        ladder = Some((rung, due.min(short)));
                    }
                    Some(_) => {}
                },
                _ = tokio::time::sleep_until(ladder.map_or(far, |(_, due)| due)), if exit.is_none() && ladder.is_some_and(|(r, _)| r < 3) => {
                    let rung = ladder.map_or(0, |(r, _)| r);
                    if rung == 1 {
                        // act's force cancel: it stops waiting for its steps.
                        eprintln!("bana daemon: build {id}: act is still running; a second SIGINT");
                        sweep::signal(pid, libc::SIGINT);
                        ladder = Some((2, tokio::time::Instant::now() + self.waits()[1]));
                    } else {
                        eprintln!("bana daemon: build {id}: act is still running; killing it");
                        self.kill_tree(pid).await;
                        ladder = Some((3, far));
                    }
                }
                _ = tokio::time::sleep_until(deadline), if ladder.is_none() && exit.is_none() => {
                    let reason = format!("timed out after {}", minutes(s.timeout));
                    self.begin_cancel(id, log.as_mut(), &reason, pid);
                    ladder = Some((1, tokio::time::Instant::now() + self.waits()[0]));
                }
            }
        }
        for r in &readers {
            r.abort();
        }
        let code = match exit {
            Some(code) => code,
            None => child.wait().await.ok().and_then(|s| s.code()),
        };
        let _ = std::fs::remove_file(dir.join("secrets"));
        // Containers are left behind only when act did not end on its own.
        self.sweep(id, ladder.is_some() || code.is_none()).await;
        if remote {
            self.remote_run(id);
        }

        let (pin, green) = {
            let mut inner = self.lock();
            let inner = &mut *inner;
            let Some(rec) = inner.records.get_mut(&id) else {
                return;
            };
            if inner.stopping {
                // Nothing final is posted: the next start retries it, or ends it.
                self.save(rec);
                return;
            }
            let old = rec.build.clone();
            let state = rec.build.finish(code, None, now());
            let updates = actlog::status_updates(&old, &rec.build, &self.report(rec));
            want(rec, updates, &mut inner.seq);
            self.save(rec);
            let (git_ref, sha) = (rec.request.git_ref.clone(), rec.request.sha.clone());
            // Green says the ref's pushes passed up to here: only a build at the
            // tier its pushes run says so (a nightly may run other jobs).
            let rules = &self.settings.rules;
            let push_tier = if watch::is_tag(&git_ref) {
                &rules.tag_tier
            } else {
                &rules.tier
            };
            // A one-job build ran part of the workflow: it says nothing of the rest.
            let green =
                state == BuildState::Success && !rec.request.is_fix() && !rec.request.is_partial();
            let pin = (green && rec.request.tier == *push_tier).then(|| {
                inner.state.green.insert(git_ref.clone(), sha.clone());
                self.save_state(&inner.state);
                (git_ref, sha)
            });
            (pin, green)
        };
        // src is still at the built commit: the next build checks out its own,
        // and the installer is made from this one's bana.conf.
        if green {
            self.collect(id).await;
            self.keep_built(id).await;
        } else if self
            .lock()
            .records
            .get(&id)
            .is_some_and(|r| r.request.is_fix() || r.request.is_partial())
        {
            // A fix's round keeps nothing it uploaded, nor does a one-job build:
            // neither is ever collected.
            let _ = std::fs::remove_dir_all(dir.join("artifacts"));
        }
        let _ = std::fs::remove_dir_all(dir.join("out"));
        self.write_report(id).await;
        if remote {
            self.comment(id).await;
        }
        if let Some((git_ref, sha)) = pin {
            if let Err(e) = self
                .git(&["update-ref", &watch::green_pin(&git_ref), &sha], 30)
                .await
            {
                eprintln!("bana daemon: pin {git_ref}: {e}");
            }
        }
    }

    /// A green build's uploads into its `dist/` ([`crate::artifacts`]), then
    /// the project's installer for them (`bana installer dist --label
    /// <tier>-<sha10>`, or `--tag` for a tag), from the built commit's
    /// bana.conf; files without an archive to install get SHA256SUMS alone,
    /// over those release.files takes. Once that is made, the zips go: each file is kept once.
    /// A problem is the build's `dist.problem`, never its result.
    async fn collect(&self, id: u64) {
        let dir = self.build_dir(id);
        if !dir.join("artifacts").join(id.to_string()).is_dir() {
            return;
        }
        let Some(req) = self.lock().records.get(&id).map(|r| r.request.clone()) else {
            return;
        };
        let at = dir.clone();
        let c = match tokio::task::spawn_blocking(move || crate::artifacts::collect(&at, id)).await
        {
            Ok(c) => c,
            Err(e) => crate::artifacts::Collection {
                problem: Some(e.to_string()),
                ..Default::default()
            },
        };
        if c.artifacts.is_empty() && c.problem.is_none() {
            return;
        }
        let mut dist = Dist {
            problem: c.problem.clone(),
            ..Dist::default()
        };
        if c.problem.is_none() && !c.files.is_empty() {
            // Archives an installer can install: else the files are just files.
            let made = if c.files.iter().any(|f| f.platform.is_some()) {
                self.installer(id, "dist", &installer_for(&req), &[]).await
            } else {
                let conf = self.conf_at(&req.sha).await;
                let globs = release::conf_value(&conf, "release.files").unwrap_or("*".into());
                let globs = watch::patterns(&globs);
                let names = c.files.iter().map(|f| f.name.clone());
                let names: Vec<String> = names.filter(|n| watch::matches(&globs, n)).collect();
                let at = dir.join("dist");
                match names.is_empty() {
                    true => Ok(()),
                    false => tokio::task::spawn_blocking(move || write_sums(&at, names))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map(|_| ())),
                }
            };
            if let Err(e) = made {
                eprintln!("bana daemon: build {id}: {e}");
                dist.problem = Some(e);
            }
            dist.files = dist_entries(&dir.join("dist"));
            if dist.problem.is_none() {
                let zips = dir.join("artifacts").join(id.to_string());
                for a in c.artifacts.iter().filter(|a| a.problem.is_none()) {
                    let _ = std::fs::remove_dir_all(zips.join(&a.name));
                }
                let _ = std::fs::remove_dir(&zips);
                let _ = std::fs::remove_dir(dir.join("artifacts"));
            }
        }
        if let Some(p) = &c.problem {
            eprintln!("bana daemon: build {id}: files not collected: {p}");
        }
        if let Err(e) = crate::artifacts::record(&dir, &c.artifacts) {
            eprintln!("bana daemon: build {id}: {e}");
        }
        if dist.files.is_empty() && dist.problem.is_none() {
            return;
        }
        let mut inner = self.lock();
        if let Some(rec) = inner.records.get_mut(&id) {
            rec.dist = Some(dist);
            self.save(rec);
        }
        self.publish(&inner);
    }

    /// The workflow build `id` runs, `workflow/<its name>`, with bana's step in
    /// each job, and the directory those put their files in. None when bana
    /// cannot add it, or act does not list the same jobs in it: the build then
    /// runs its workflow as it is.
    async fn outputs(&self, id: u64) -> Option<(PathBuf, PathBuf)> {
        let s = &self.settings;
        // Absolute, as containers have it.
        let dir = std::fs::canonicalize(self.build_dir(id)).ok()?;
        let (out, to) = (dir.join("out"), dir.join("workflow"));
        // A volume's own separator.
        if out.to_str()?.contains(':') {
            return None;
        }
        let from = self.src().join(".github/workflows").join(&s.workflow);
        let project = s.repo.rsplit('/').next().unwrap_or(&s.prefix);
        let text = crate::outputs::with_step(&std::fs::read_to_string(from).ok()?, &out, project)?;
        for d in [&out, &to] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).ok()?;
        }
        let path = to.join(&s.workflow);
        std::fs::write(&path, text).ok()?;
        let list = Command::new(&s.bash)
            .arg(&s.script)
            .args(["ci", "--list"])
            .env_clear()
            .envs(s.child_env(id))
            .env("BANA_BUILD_WORKFLOW", &path)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let same = match tokio::time::timeout(Duration::from_secs(60), list).await {
            Ok(Ok(o)) => {
                // The jobs alone: act lists a stage's in any order, and may say
                // more (an empty line, once, with a notice of a newer act).
                let jobs = |text: &str| {
                    let mut l = actlog::parse_list(text);
                    l.sort();
                    l
                };
                let was = std::fs::read_to_string(dir.join("jobs.txt")).unwrap_or_default();
                o.status.success() && jobs(&was) == jobs(&String::from_utf8_lossy(&o.stdout))
            }
            _ => false,
        };
        if !same {
            eprintln!("bana daemon: build {id}: runs its workflow without bana's step");
            let _ = std::fs::remove_dir_all(&out);
            return None;
        }
        Some((path, out))
    }

    /// What a green build's jobs made into its `built/`, unless the workflow
    /// uploads programs or packages of its own. Never changes its result.
    async fn keep_built(&self, id: u64) {
        let dir = self.build_dir(id);
        if !dir.join("out").is_dir() {
            return;
        }
        let own = self.lock().records.get(&id).is_some_and(|r| {
            let d = r.dist.as_ref();
            d.is_some_and(|d| d.files.iter().any(|f| crate::outputs::is_binary(&f.name)))
        });
        if own {
            return;
        }
        let got = tokio::task::spawn_blocking(move || crate::outputs::collect(&dir))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let built = match got {
            Ok(files) => Dist {
                files: files
                    .into_iter()
                    .map(|(name, bytes)| DistEntry {
                        platform: crate::artifacts::platform(&name),
                        name,
                        bytes,
                        release: false,
                    })
                    .collect(),
                ..Dist::default()
            },
            Err(e) => {
                eprintln!("bana daemon: build {id}: what its jobs made: {e}");
                Dist {
                    problem: Some(e),
                    ..Dist::default()
                }
            }
        };
        let mut inner = self.lock();
        if let Some(rec) = inner.records.get_mut(&id) {
            rec.built = Some(built);
            self.save(rec);
        }
        self.publish(&inner);
    }

    /// `bana installer <into> …` in the build's directory, as `bana ci` runs.
    /// The bana.conf is src's, checked out at the build's commit, unless
    /// `env` names another.
    async fn installer(
        &self,
        id: u64,
        into: &str,
        how: &[String; 2],
        env: &[(&str, String)],
    ) -> Result<(), String> {
        let s = &self.settings;
        // The release repo is the daemon's, never the built commit's bana.conf's.
        let run = Command::new(&s.bash)
            .arg(&s.script)
            .args(["installer", into])
            .args(how)
            .env_clear()
            .envs(s.child_env(id))
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env("BANA_RELEASE_REPO", &s.release_repo)
            .current_dir(self.build_dir(id))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(Duration::from_secs(INSTALLER_TIMEOUT), run).await {
            Err(_) => Err(format!(
                "bana installer took longer than {INSTALLER_TIMEOUT} s"
            )),
            Ok(Err(e)) => Err(format!("{}: {e}", s.bash)),
            Ok(Ok(o)) if o.status.success() => Ok(()),
            Ok(Ok(o)) => Err(failure(&o)),
        }
    }

    /// A remote build's run, from its builder's `remote.json` (lib/split.sh
    /// split_remote): the page's chip, its statuses' link, the comment.
    fn remote_run(&self, id: u64) {
        let Ok(text) = std::fs::read_to_string(self.build_dir(id).join("remote.json")) else {
            return;
        };
        let Ok(found) = serde_json::from_str::<actlog::Remote>(&text) else {
            return;
        };
        let mut inner = self.lock();
        let Some(rec) = inner.records.get_mut(&id) else {
            return;
        };
        let Some(r) = rec.remote.as_mut() else { return };
        if (r.run, &r.url) == (found.run, &found.url) {
            return;
        }
        (r.run, r.url) = (found.run, found.url.filter(|u| u.starts_with("https://")));
        self.save(rec);
        self.publish(&inner);
    }

    /// A remote build's details, on the private repository: a commit comment
    /// with its CI report, labelled with its public run. Comments make no
    /// push, branch or workflow run there. A failure only says so.
    async fn comment(&self, id: u64) {
        let Some(rec) = self.lock().records.get(&id).cloned() else {
            return;
        };
        let Some(remote) = &rec.remote else { return };
        let s = &self.settings;
        let dir = self.build_dir(id);
        let report = std::fs::read_to_string(dir.join("report.md")).unwrap_or_default();
        let body = remote_comment(remote, &rec, &report, &s.machine);
        let file = dir.join("comment.md");
        if let Err(e) = std::fs::write(&file, body) {
            eprintln!("bana daemon: build {id}: comment.md: {e}");
            return;
        }
        let api = format!("repos/{}/commits/{}/comments", s.repo, rec.request.sha);
        let at = format!("body=@{}", file.display());
        match self
            .output(&s.gh, &["api", "-X", "POST", &api, "-F", &at], &dir, 60)
            .await
        {
            Ok(o) if o.status.success() => {}
            Ok(o) => eprintln!(
                "bana daemon: build {id}: the comment on {}: {}",
                s.repo,
                failure(&o)
            ),
            Err(e) => eprintln!("bana daemon: build {id}: the comment on {}: {e}", s.repo),
        }
    }

    /// The ladder's waits: short while the daemon stops.
    fn waits(&self) -> [Duration; 2] {
        if self.lock().stopping {
            self.settings.ladder_short
        } else {
            self.settings.ladder
        }
    }

    /// SIGKILL to act and to all it runs, found first (the parent links go
    /// once act is gone).
    async fn kill_tree(&self, pid: u32) {
        let tree = sweep::descendants(&self.settings.path, pid).await;
        for p in std::iter::once(pid).chain(tree) {
            sweep::signal(p, libc::SIGKILL);
        }
    }

    /// After a build: the processes with its marker get SIGTERM, then SIGKILL
    /// after the grace; with `docker`, the containers labelled for this prefix
    /// and their volumes go (under the lock nothing else of ours runs); act's
    /// host workspaces go; so does the secrets file.
    async fn sweep(&self, id: u64, docker: bool) {
        let s = &self.settings;
        let marker = format!("{}-{id}", s.prefix);
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let me = std::process::id();
        let find = || async {
            let mut pids = sweep::marker_pids(&s.path, uid, &marker).await;
            pids.retain(|p| *p != me);
            pids
        };
        let pids = find().await;
        if !pids.is_empty() {
            eprintln!("bana daemon: build {id}: stopping {pids:?}, left with its marker");
            for p in &pids {
                sweep::signal(*p, libc::SIGTERM);
            }
            let until = Instant::now() + s.grace;
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let left = find().await;
                if left.is_empty() {
                    break;
                }
                if Instant::now() >= until {
                    for p in &left {
                        sweep::signal(*p, libc::SIGKILL);
                    }
                    break;
                }
            }
        }
        if docker {
            match sweep::docker_sweep(&s.docker, &s.path, &s.prefix).await {
                Ok(0) => {}
                Ok(n) => eprintln!("bana daemon: build {id}: removed {n} job container(s)"),
                Err(e) => eprintln!("bana daemon: build {id}: docker sweep: {e}"),
            }
        }
        let gone = sweep::act_cache_sweep(&s.dir.join("act-cache"));
        if !gone.is_empty() {
            eprintln!("bana daemon: build {id}: removed act workspaces {gone:?}");
        }
        let _ = std::fs::remove_file(self.build_dir(id).join("secrets"));
    }

    /// One line act (or bana) printed: into act.jsonl, and into the build.
    fn fold_line(&self, id: u64, log: Option<&mut std::fs::File>, raw: &str) {
        if raw.trim().is_empty() {
            return;
        }
        let line = actlog::log_line(raw);
        if let Some(f) = log {
            let _ = writeln!(f, "{line}");
        }
        // bana split's builder found its run: remote.json has it.
        if line.starts_with(r#"{"bana":"remote""#) {
            self.remote_run(id);
        }
        let ev = actlog::parse_line(&line);
        if ev == Event::Other {
            return;
        }
        self.fold(id, &ev);
    }

    fn fold(&self, id: u64, ev: &Event) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let Some(rec) = inner.records.get_mut(&id) else {
            return;
        };
        let old = rec.build.clone();
        rec.build.fold(ev, now());
        if rec.build == old {
            return;
        }
        // While the daemon stops, nothing more is wanted: the next start
        // decides what the build says.
        let updates = if inner.stopping {
            Vec::new()
        } else {
            actlog::status_updates(&old, &rec.build, &self.report(rec))
        };
        let jobs_moved = old.jobs.len() != rec.build.jobs.len()
            || old
                .jobs
                .iter()
                .zip(&rec.build.jobs)
                .any(|(a, b)| a.state != b.state);
        let post = !updates.is_empty();
        want(rec, updates, &mut inner.seq);
        if post || jobs_moved || rec.build.cancel_requested != old.cancel_requested {
            self.save(rec);
        }
        self.publish(inner);
        if post {
            self.post.notify_one();
        }
    }

    /// A cancel begins: the mark goes into act.jsonl (so jobs that end from now
    /// on were cancelled, also when read again), then act gets SIGINT, its
    /// graceful stop (post and always() steps run, --rm removes containers).
    /// act() climbs the rest of the ladder.
    fn begin_cancel(&self, id: u64, log: Option<&mut std::fs::File>, reason: &str, pid: u32) {
        if self
            .lock()
            .records
            .get(&id)
            .is_some_and(|r| r.build.cancel_requested.is_some())
        {
            return;
        }
        let mark = actlog::cancel_mark(reason);
        if let Some(f) = log {
            let _ = writeln!(f, "{mark}");
        }
        self.fold(id, &Event::Cancel(reason.to_string()));
        sweep::signal(pid, libc::SIGINT);
    }

    // ---- the lock ---------------------------------------------------------------

    fn lock_label(&self) -> String {
        let inner = self.lock();
        match inner
            .running
            .as_ref()
            .and_then(|r| inner.records.get(&r.id))
        {
            Some(r) => format!(
                "bana daemon: build {}, {} {} ({})",
                r.request.id,
                watch::short_ref(&r.request.git_ref),
                r.request.sha.get(..7).unwrap_or(&r.request.sha),
                self.settings.prefix
            ),
            None => format!("bana daemon ({})", self.settings.prefix),
        }
    }

    /// Takes ~/.bana/act.lock, as `bana ci` does (lib/act.sh act_lock): a live
    /// owner keeps it (the error is its label); a stale one is taken over.
    async fn take_lock(&self, label: &str) -> Result<(), String> {
        let lock = self.lock_dir();
        let _ = std::fs::create_dir_all(&self.settings.home);
        for _ in 0..5 {
            if std::fs::create_dir(&lock).is_ok() {
                let me = std::process::id();
                let start = started(&self.settings.path, me).await;
                self.write_owner(me, &start, label);
                return Ok(());
            }
            let read = || std::fs::read_to_string(lock.join("owner")).unwrap_or_default();
            let mut owner = read();
            if owner.is_empty() {
                // Its taker may be writing it.
                tokio::time::sleep(Duration::from_secs(1)).await;
                owner = read();
            }
            let mut f = owner.lines();
            let (pid, start, holder) = (
                f.next().and_then(|p| p.trim().parse::<u32>().ok()),
                f.next().unwrap_or("").to_string(),
                f.next().unwrap_or("").to_string(),
            );
            if let Some(pid) = pid {
                if alive(pid) && started(&self.settings.path, pid).await == start {
                    return Err(holder);
                }
            }
            // Stale: it goes, unless someone took it over meanwhile.
            if read() == owner {
                let _ = std::fs::remove_dir_all(&lock);
            }
        }
        Err(format!("cannot take {}", lock.display()))
    }

    /// The owner file: pid, its start time, a label; written whole (a
    /// temporary file, then a rename).
    fn write_owner(&self, pid: u32, start: &str, label: &str) {
        let lock = self.lock_dir();
        let tmp = lock.join(format!("owner.{}", std::process::id()));
        let r = std::fs::write(&tmp, format!("{pid}\n{start}\n{label}\n"))
            .and_then(|_| std::fs::rename(&tmp, lock.join("owner")));
        if let Err(e) = r {
            eprintln!("bana daemon: {}: {e}", lock.display());
        }
    }

    /// Removes the lock when its owner is gone (dead, or its pid reused): after
    /// a crash, an orphaned act held it until it was killed.
    async fn clear_stale_lock(&self) {
        let lock = self.lock_dir();
        let owner = std::fs::read_to_string(lock.join("owner")).unwrap_or_default();
        let mut f = owner.lines();
        let Some(pid) = f.next().and_then(|p| p.trim().parse::<u32>().ok()) else {
            return;
        };
        let start = f.next().unwrap_or("");
        if alive(pid) && started(&self.settings.path, pid).await == start {
            return;
        }
        if std::fs::read_to_string(lock.join("owner")).unwrap_or_default() == owner {
            eprintln!("bana daemon: removing a stale {}", lock.display());
            let _ = std::fs::remove_dir_all(&lock);
        }
    }

    /// Removes the lock if one of `pids` owns it.
    fn release_lock(&self, pids: &[u32]) {
        let lock = self.lock_dir();
        let owner = std::fs::read_to_string(lock.join("owner")).unwrap_or_default();
        let pid = owner
            .lines()
            .next()
            .and_then(|p| p.trim().parse::<u32>().ok());
        if pid.is_some_and(|p| p != 0 && pids.contains(&p)) {
            let _ = std::fs::remove_dir_all(&lock);
        }
    }

    // ---- the poster ---------------------------------------------------------------

    async fn poster(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        let mut wait = Duration::ZERO;
        loop {
            let pause = if wait.is_zero() {
                Duration::from_secs(3600)
            } else {
                wait
            };
            tokio::select! {
                _ = self.post.notified(), if wait.is_zero() => {}
                _ = self.post_now.notified() => {}
                _ = tokio::time::sleep(pause) => {}
                _ = stop.changed() => return,
            }
            wait = if self.post_all().await {
                Duration::ZERO
            } else if wait.is_zero() {
                self.settings.retry
            } else {
                (wait * 2).min(RETRY_MAX)
            };
        }
    }

    /// Posts what is waiting, oldest first; false when GitHub (or gh) said no.
    async fn post_all(&self) -> bool {
        loop {
            let next = {
                let inner = self.lock();
                to_post(&inner).first().and_then(|(id, context)| {
                    let rec = inner.records.get(id)?;
                    let mut p = rec.statuses.get(context)?.clone();
                    // A remote build's status says so, and links its public run.
                    if let Some(r) = &rec.remote {
                        p.description = actlog::cut(
                            &format!("remote {}: {}", r.repo, p.description),
                            actlog::DESCRIPTION_MAX,
                        );
                    }
                    let remote_url = rec.remote.as_ref().and_then(|r| r.url.clone());
                    let url = remote_url.or_else(|| {
                        inner.state.target_url_ok.then(|| {
                            let s = &self.settings;
                            let mut u =
                                format!("http://127.0.0.1:{}/#p={}&build={id}", s.port, s.prefix);
                            if let Some(key) = context
                                .strip_prefix(&rec.context_prefix)
                                .and_then(|k| k.strip_prefix('/'))
                            {
                                u += &format!("&job={}", url_encode(key));
                            }
                            u
                        })
                    });
                    Some((*id, context.clone(), rec.request.sha.clone(), p, url))
                })
            };
            let Some((id, context, sha, p, url)) = next else {
                let mut inner = self.lock();
                if inner.watcher.post_error.take().is_some() {
                    self.publish(&inner);
                }
                return true;
            };
            let result = self.post_one(&sha, &context, &p, url.as_deref()).await;
            let mut inner = self.lock();
            let inner = &mut *inner;
            match result {
                Ok(()) => {
                    if let Some(rec) = inner.records.get_mut(&id) {
                        if let Some(q) = rec.statuses.get_mut(&context).filter(|q| q.seq == p.seq) {
                            (q.posted, q.error) = (true, None);
                        }
                        self.save(rec);
                    }
                    self.publish(inner);
                }
                Err(e) if url.is_some() && e.contains("422") && e.contains("target_url") => {
                    // GitHub does not take a loopback link: post without one from now on.
                    eprintln!("bana daemon: GitHub refused target_url; statuses go without it");
                    inner.state.target_url_ok = false;
                    self.save_state(&inner.state);
                }
                Err(e) if e.contains("(HTTP 422)") => {
                    // GitHub will never take this one (no such commit on GitHub,
                    // too many statuses): it is given up, or it would hold back
                    // every status after it.
                    eprintln!("bana daemon: build {id}: {context} not posted: {e}");
                    if let Some(rec) = inner.records.get_mut(&id) {
                        if let Some(q) = rec.statuses.get_mut(&context).filter(|q| q.seq == p.seq) {
                            (q.posted, q.error) = (true, Some(e));
                        }
                        self.save(rec);
                    }
                    self.publish(inner);
                }
                Err(e) => {
                    if let Some(q) = inner
                        .records
                        .get_mut(&id)
                        .and_then(|r| r.statuses.get_mut(&context))
                    {
                        q.error = Some(e.clone());
                    }
                    inner.watcher.post_error = Some(e);
                    self.publish(inner);
                    return false;
                }
            }
        }
    }

    async fn post_one(
        &self,
        sha: &str,
        context: &str,
        p: &Posting,
        url: Option<&str>,
    ) -> Result<(), String> {
        let s = &self.settings;
        let status = Status {
            context: context.to_string(),
            state: p.state,
            description: p.description.clone(),
        };
        post_status(&s.gh, &s.path, &s.dir, &s.repo, sha, &status, url).await
    }

    // ---- pruning ------------------------------------------------------------------

    /// Keeps the newest builds, a fix's rounds while it lasts, a week of
    /// artifacts and files, and the newest files of each branch and tier.
    /// Says which fixes lost their last round build: their snapshots' refs in
    /// src go too ([`Self::forget_refs`]).
    fn prune(&self, inner: &mut Inner) -> Vec<String> {
        let busy = |id: u64| {
            inner.state.queue.contains(&id) || inner.running.as_ref().is_some_and(|r| r.id == id)
        };
        let fixes = self.settings.dir.join("fix");
        let gone = |fix: &str| !fixes.join(format!("{fix}.d/fix.json")).exists();
        let mut keep = kept_files(&inner.records, &inner.state.heads);
        keep.extend(release::kept_builds(&inner.releases, now()));
        let old = to_prune(&inner.records, &keep, busy, gone, now());
        let mut forgotten: Vec<String> = Vec::new();
        for id in old {
            if let Some(fix) = inner.records.remove(&id).and_then(|r| r.request.fix) {
                if !forgotten.contains(&fix) {
                    forgotten.push(fix);
                }
            }
            let _ = std::fs::remove_dir_all(self.build_dir(id));
        }
        forgotten.retain(|fix| {
            !inner
                .records
                .values()
                .any(|r| r.request.fix.as_deref() == Some(fix.as_str()))
        });
        for id in stale_files(&inner.records, &keep, now()) {
            let dir = self.build_dir(id);
            let _ = std::fs::remove_dir_all(dir.join("artifacts"));
            let _ = std::fs::remove_dir_all(dir.join("dist"));
            let _ = std::fs::remove_dir_all(dir.join("package"));
            let _ = std::fs::remove_dir_all(dir.join("built"));
            let _ = std::fs::remove_dir_all(dir.join("out"));
            if let Some(rec) = inner.records.get_mut(&id) {
                let mut gone = false;
                for d in [&mut rec.dist, &mut rec.built].into_iter().flatten() {
                    if !d.removed && !d.files.is_empty() {
                        d.removed = true;
                        gone = true;
                    }
                }
                if gone {
                    self.save(rec);
                }
            }
        }
        forgotten
    }
}

/// The builds whose files are kept past the week: the newest that can be
/// installed (its installer made, no problem) of each branch (or tag) and
/// tier, and the newest whose jobs' own files bana kept, while the branch is
/// there, so the latest nightly of main can always be installed.
fn kept_files(records: &BTreeMap<u64, Record>, heads: &Heads) -> BTreeSet<u64> {
    let mut seen = BTreeSet::new();
    let mut keep = BTreeSet::new();
    for r in records.values().rev() {
        let has = r.dist.as_ref().is_some_and(|d| {
            d.problem.is_none()
                && d.available()
                    .iter()
                    .any(|f| f.name == "install.sh" || f.name == "install.ps1")
        });
        let key = (r.request.git_ref.as_str(), r.request.tier.as_str());
        let built = r.built.as_ref().is_some_and(|d| !d.available().is_empty());
        for (what, has) in [("dist", has), ("built", built)] {
            if has && heads.contains_key(&r.request.git_ref) && seen.insert((what, key)) {
                keep.insert(r.request.id);
            }
        }
    }
    keep
}

/// The ended builds whose artifacts and files go: those that ended
/// [`KEEP_ARTIFACTS`] ago, but for `keep`.
fn stale_files(records: &BTreeMap<u64, Record>, keep: &BTreeSet<u64>, now: i64) -> Vec<u64> {
    records
        .values()
        .filter(|r| r.build.ended_at.is_some_and(|t| t < now - KEEP_ARTIFACTS))
        .filter(|r| !keep.contains(&r.request.id))
        .map(|r| r.request.id)
        .collect()
}

/// The builds pruning removes: those past the newest [`KEEP_BUILDS`], not
/// counting fix rounds or those whose files are kept (`keep`), and a fix's
/// rounds once the fix is `gone` or its last round ended [`KEEP_ROUNDS`] ago.
/// A `busy` build (queued, running) stays.
fn to_prune(
    records: &BTreeMap<u64, Record>,
    keep: &BTreeSet<u64>,
    busy: impl Fn(u64) -> bool,
    gone: impl Fn(&str) -> bool,
    now: i64,
) -> Vec<u64> {
    let mut out: Vec<u64> = records
        .values()
        .rev()
        .filter(|r| !r.request.is_fix() && !busy(r.request.id) && !keep.contains(&r.request.id))
        .skip(KEEP_BUILDS)
        .map(|r| r.request.id)
        .collect();
    let mut last: BTreeMap<&str, i64> = BTreeMap::new();
    for r in records.values() {
        if let Some(fix) = &r.request.fix {
            let at = r.build.ended_at.unwrap_or(r.request.queued_at);
            let l = last.entry(fix.as_str()).or_insert(at);
            *l = (*l).max(at);
        }
    }
    for r in records.values() {
        let Some(fix) = r.request.fix.as_deref() else {
            continue;
        };
        if !busy(r.request.id) && (gone(fix) || last[fix] < now - KEEP_ROUNDS) {
            out.push(r.request.id);
        }
    }
    out
}

/// What `dir` (a build's dist/) holds, by name: a file named in its
/// SHA256SUMS is the release's.
fn dist_entries(dir: &Path) -> Vec<DistEntry> {
    let sums = std::fs::read_to_string(dir.join("SHA256SUMS")).unwrap_or_default();
    let listed: Vec<&str> = sums
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(|n| n.trim_start_matches('*'))
        .collect();
    let mut out: Vec<DistEntry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            Some(DistEntry {
                bytes: e.metadata().map(|m| m.len()).unwrap_or(0),
                platform: crate::artifacts::platform(&name),
                release: name == "SHA256SUMS" || listed.contains(&name.as_str()),
                name,
            })
        })
        .filter(|f| !f.name.starts_with('.') && !f.name.ends_with(".part"))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Records the statuses a build wants now; each gets the next sequence number.
fn want(rec: &mut Record, updates: Vec<Status>, seq: &mut u64) {
    // A fix's round: its commit is not on GitHub, and it is not a push.
    if rec.request.is_fix() {
        return;
    }
    for s in updates {
        // A one-job build: its jobs' statuses, not the build's (the whole workflow's).
        if rec.request.is_partial() && s.context == rec.context_prefix {
            continue;
        }
        *seq += 1;
        rec.statuses.insert(
            s.context,
            Posting {
                state: s.state,
                description: s.description,
                seq: *seq,
                posted: false,
                error: None,
            },
        );
    }
}

/// Wants each status the build has now that it did not want already.
fn want_now(rec: &mut Record, report: &Report, seq: &mut u64) {
    let updates = actlog::statuses(&rec.build, report)
        .into_iter()
        .filter(|s| {
            rec.statuses
                .get(&s.context)
                .is_none_or(|p| p.state != s.state || p.description != s.description)
        })
        .collect();
    want(rec, updates, seq);
}

/// The statuses to post, in the order they were wanted: (build, context). A
/// newer build of the same commit that wants the same context wins; the
/// older one's is never posted.
fn to_post(inner: &Inner) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, u64, String)> = Vec::new();
    for rec in inner.records.values() {
        for (context, p) in rec.statuses.iter().filter(|(_, p)| !p.posted) {
            let newer = inner
                .records
                .range(rec.request.id + 1..)
                .any(|(_, r)| r.request.sha == rec.request.sha && r.statuses.contains_key(context));
            if !newer {
                out.push((p.seq, rec.request.id, context.clone()));
            }
        }
    }
    out.sort();
    out.into_iter().map(|(_, id, c)| (id, c)).collect()
}

/// The newest build that failed, unless one since passed: what the menu bar
/// offers to fix. A build that ended in error (cancelled, timed out) says
/// nothing either way, nor does a one-job build (a passing one never hides a
/// full build's failure).
fn newest_failed(records: &BTreeMap<u64, Record>) -> Option<u64> {
    records
        .values()
        .rev()
        .filter(|r| !r.request.is_fix() && !r.request.is_partial())
        .find(|r| matches!(r.build.state, BuildState::Success | BuildState::Failure))
        .filter(|r| r.build.state == BuildState::Failure)
        .map(|r| r.request.id)
}

/// What `bana installer` makes for a build: a tag's own, else one labelled
/// `<tier>-<sha10>`.
fn installer_for(req: &Request) -> [String; 2] {
    if let Some(tag) = req.git_ref.strip_prefix("refs/tags/") {
        return ["--tag".into(), tag.into()];
    }
    let sha: String = req.sha.chars().take(10).collect();
    let label = match req.tier.as_str() {
        "" => sha,
        t => format!("{t}-{sha}"),
    };
    ["--label".into(), label]
}

/// SHA256SUMS in `dir` over `names`, by name, as `bana installer` writes it:
/// each one's sha256 and name.
fn write_sums(dir: &Path, mut names: Vec<String>) -> Result<Vec<(String, String)>, String> {
    names.sort();
    let (mut manifest, mut text) = (Vec::new(), String::new());
    for name in names {
        let sum = crate::artifacts::sha256(&dir.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        text.push_str(&format!("{sum}  {name}\n"));
        manifest.push((sum, name));
    }
    let part = dir.join("SHA256SUMS.part");
    std::fs::write(&part, text)
        .and_then(|()| std::fs::rename(&part, dir.join("SHA256SUMS")))
        .map_err(|e| format!("SHA256SUMS: {e}"))?;
    Ok(manifest)
}

/// A build's release files (its SHA256SUMS lists them) into `to`, made anew,
/// but for its installers: each checked, and hard-linked where it can be. The
/// names; none for a build that uploaded nothing.
fn copy_release(dist: &Path, to: &Path, build: u64) -> Result<Vec<String>, String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    if !dist.is_dir() {
        return Ok(vec![]);
    }
    let sums = std::fs::read_to_string(dist.join("SHA256SUMS"))
        .map_err(|e| format!("build #{build}'s SHA256SUMS: {e}"))?;
    let mut names = Vec::new();
    for (hash, name) in release::manifest(&sums)? {
        let from = dist.join(&name);
        let got = crate::artifacts::sha256(&from).map_err(|e| format!("{name}: {e}"))?;
        if got != hash {
            return Err(format!(
                "{name} changed since build #{build}: nothing was published"
            ));
        }
        if name == "install.sh" || name == "install.ps1" {
            continue;
        }
        let into = to.join(&name);
        std::fs::hard_link(&from, &into)
            .or_else(|_| std::fs::copy(&from, &into).map(|_| ()))
            .map_err(|e| format!("{name}: {e}"))?;
        names.push(name);
    }
    Ok(names)
}

fn today() -> String {
    package::day(&actlog::utc(now())).to_string()
}

/// Whether the owner can make a release from a build: every job of the
/// workflow's, it passed, and what it uploaded, if anything, is there with its
/// SHA256SUMS.
fn releasable(rec: &Record) -> Result<(), String> {
    let id = rec.request.id;
    if rec.request.is_fix() {
        return Err(format!("build #{id} is a fix's round: push the fix first"));
    }
    if !rec.request.is_whole() {
        return Err(format!(
            "build #{id} ran one job: a release needs every job of the workflow"
        ));
    }
    match (release_outcome(rec), &rec.dist) {
        (None, _) => Err(format!("build #{id} has not ended yet")),
        (Some(_), None) if rec.build.state == BuildState::Success => Ok(()),
        (Some(outcome), _) => outcome,
    }
}

/// What a build of a release's tag says for it, once it has ended: Ok when
/// it passed with files for a release (SHA256SUMS lists them), else why not.
fn release_outcome(rec: &Record) -> Option<Result<(), String>> {
    let id = rec.request.id;
    Some(match rec.build.state {
        BuildState::Queued | BuildState::Running => return None,
        BuildState::Success => match &rec.dist {
            None => Err("no files: the workflow uploads no v4 artifacts".into()),
            Some(d) if d.removed => Err(format!("build #{id}'s files were removed")),
            Some(d) if d.problem.is_some() => Err(format!(
                "files not collected: {}",
                d.problem.as_deref().unwrap_or_default()
            )),
            Some(d) if d.has_release() => Ok(()),
            Some(_) => Err(
                "no files for a release: no SHA256SUMS (release.files in bana.conf names them)"
                    .into(),
            ),
        },
        BuildState::Failure => {
            let at = rec
                .build
                .chips()
                .into_iter()
                .find(|j| j.state == actlog::JobState::Failure)
                .map(|j| format!(" at {}", j.key))
                .unwrap_or_default();
            Err(format!("build #{id} failed{at}"))
        }
        BuildState::Error => Err(format!(
            "build #{id}: {}",
            rec.build
                .reason
                .as_deref()
                .or(rec.build.last_error.as_deref())
                .unwrap_or("ended in error")
        )),
    })
}

/// Appends to a log file; a log that cannot be written is left out.
fn append(path: &Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(text.as_bytes());
    }
}

fn built(records: &BTreeMap<u64, Record>) -> Built {
    let mut b = Built::default();
    // A one-job build leaves the commit's own build to come.
    for r in records
        .values()
        .filter(|r| !r.request.is_fix() && !r.request.is_partial())
    {
        b.add(&r.request.sha, &r.request.tier, r.build.state);
    }
    b
}

fn skipped(state: &mut State, git_ref: String, sha: String, why: &str) {
    state.skipped.push(Skipped {
        git_ref,
        sha,
        why: why.into(),
        at: now(),
    });
    let extra = state.skipped.len().saturating_sub(KEEP_SKIPPED);
    state.skipped.drain(..extra);
}

async fn read_lines<R: AsyncRead + Unpin>(r: Option<R>, tx: mpsc::UnboundedSender<String>) {
    let Some(r) = r else { return };
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                    return;
                }
            }
        }
    }
}

/// When `pid` started, as `ps -o lstart=` says it with single spaces (the
/// lock's owner file; lib/act.sh act_started). Empty when it is gone.
async fn started(path: &str, pid: u32) -> String {
    let o = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("PATH", path)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .await;
    match o {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    (r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
        && !sweep::zombie(pid as u32)
}

/// Locks `<dir>/daemon.lock` (flock, which the kernel releases when the process
/// ends): a second daemon for the same directory would take the first one's
/// running build for an orphan and kill it. A process forking a child shares
/// the lock until the child execs, so a lock just let go is tried for a second.
async fn claim(dir: &Path) -> Result<std::fs::File, String> {
    use std::os::fd::AsRawFd;
    let path = dir.join("daemon.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    for _ in 0..20 {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(f);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!(
        "another bana daemon runs in {} (an older bana's? bana daemon install stops it)",
        dir.display()
    ))
}

/// A build interrupted by a restart runs again when nothing moved on: its
/// first attempt, and its commit still its ref's head (a tag's, a fix's round,
/// or one asked for by hand, always).
fn retry_eligible(r: &Request, heads: &Heads) -> bool {
    r.attempt < 2
        && (matches!(
            r.trigger,
            Trigger::Manual | Trigger::Rerun | Trigger::Fix | Trigger::Queue
        ) || watch::is_tag(&r.git_ref)
            || heads.get(&r.git_ref) == Some(&r.sha))
}

/// What waits in the queue, and what runs.
fn busy(inner: &Inner) -> Vec<Request> {
    let running = inner.running.as_ref().map(|r| &r.id);
    let ids = inner.state.queue.iter().chain(running);
    ids.filter_map(|id| Some(inner.records.get(id)?.request.clone()))
        .collect()
}

/// A full commit or tree id: 40 or 64 hex digits.
fn full_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The jobs a round runs: those asked for (each once), else the fix's failed
/// ones (the project's).
fn wanted(f: &fix::Fix, jobs: Option<Vec<String>>) -> Result<Vec<String>, RoundError> {
    let mut want: Vec<String> = Vec::new();
    for j in jobs
        .filter(|j| !j.is_empty())
        .unwrap_or_else(|| f.jobs.clone())
    {
        if !rounds::valid_job(&j) && !(j == rounds::ALL && f.jobs.contains(&j)) {
            return Err(RoundError::Bad(format!("jobs: {j:?} is not a job id")));
        }
        if !want.contains(&j) {
            want.push(j);
        }
    }
    if want.is_empty() {
        return Err(RoundError::Bad(
            "no jobs to run: no job of the project's failed, so name them (jobs)".into(),
        ));
    }
    Ok(want)
}

/// A commit comment's limit is 65,536 characters; bana's stays under this.
const COMMENT_MAX: usize = 60_000;

/// The commit comment of remote build `rec`: a header naming its public run,
/// then its CI report (cut to [`COMMENT_MAX`]), then where the rest is.
fn remote_comment(remote: &actlog::Remote, rec: &Record, report: &str, machine: &str) -> String {
    let id = rec.request.id;
    let result = match rec.build.state {
        BuildState::Success => "passed",
        BuildState::Failure => "failed",
        _ => "did not finish",
    };
    let run = match (&remote.url, remote.run) {
        (Some(u), Some(n)) => format!("[run {n}]({u})"),
        (Some(u), None) => format!("[its run]({u})"),
        _ => "its run".to_string(),
    };
    // A one-job build ran that job and the jobs it needs, not the workflow.
    let only = match &rec.request.job {
        Some(j) if rec.request.is_partial() => format!(", job {j} only"),
        _ => String::new(),
    };
    let head = format!(
        "### bana: {}, {result}\n\nBuild #{id} of {} at `{}`{only}, built on GitHub's machines \
         from {} ({run}), dispatched by bana on {machine}.\n\n",
        remote.label(),
        watch::short_ref(&rec.request.git_ref),
        rec.request.sha.get(..10).unwrap_or(&rec.request.sha),
        remote.repo,
    );
    let foot = format!(
        "\n\nAll of its output: bana's page on {machine} (build #{id}), or `bana report {id}` there.\n"
    );
    let room = COMMENT_MAX.saturating_sub(head.len() + foot.len() + 80);
    let mut body = report.trim_end().to_string();
    if body.len() > room {
        let mut at = room;
        while !body.is_char_boundary(at) {
            at -= 1;
        }
        body.truncate(at);
        body.push_str("\n\n… (cut here: the rest is on bana's page)");
    }
    format!("{head}{body}{foot}")
}

/// Posts one commit status to `repo`'s `sha` with the GitHub CLI (`gh api`),
/// as the poster does. An error is what went wrong; it has `target_url` in it
/// when GitHub's answer named the link. `bana-manager post-status` runs this
/// alone: bana's own CI asks GitHub whether it takes a loopback link.
pub async fn post_status(
    gh: &str,
    path: &str,
    cwd: &Path,
    repo: &str,
    sha: &str,
    status: &Status,
    url: Option<&str>,
) -> Result<(), String> {
    let api = format!("repos/{repo}/statuses/{sha}");
    let fields = [
        format!("state={}", status.state.as_str()),
        format!("context={}", status.context),
        format!("description={}", status.description),
    ];
    let mut args = vec!["api", "-X", "POST", api.as_str()];
    for f in &fields {
        args.extend(["-f", f.as_str()]);
    }
    let url = url.map(|u| format!("target_url={u}"));
    if let Some(u) = &url {
        args.extend(["-f", u.as_str()]);
    }
    let o = output(gh, &args, cwd, path, 30).await?;
    if o.status.success() {
        return Ok(());
    }
    // gh prints GitHub's answer on stdout, and its own note on stderr.
    let body = String::from_utf8_lossy(&o.stdout);
    let e = failure(&o);
    Err(
        if body.contains("target_url") && !e.contains("target_url") {
            format!("{e} (target_url)")
        } else {
            e
        },
    )
}

/// `program args` in `cwd`, with `path` as PATH: its output, unless it
/// could not run, or took longer than `secs`.
async fn output(
    program: &str,
    args: &[&str],
    cwd: &Path,
    path: &str,
    secs: u64,
) -> Result<std::process::Output, String> {
    let run = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("PATH", path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(secs), run).await {
        Err(_) => Err(format!("{program} took longer than {secs} s")),
        Ok(Err(e)) => Err(format!("{program}: {e}")),
        Ok(Ok(o)) => Ok(o),
    }
}

/// A port nobody listens on now, for act's artifact server (its default is
/// fatal when taken, and 0 makes act announce ':0').
fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("0.0.0.0:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .ok()
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `120m`, or `90s` under a minute.
fn minutes(d: Duration) -> String {
    match d.as_secs() {
        s if s < 60 => format!("{s}s"),
        s => format!("{}m", s / 60),
    }
}

/// What a program said when it failed: the last line of its stderr (without
/// colours), else its exit.
fn failure(o: &std::process::Output) -> String {
    let e = String::from_utf8_lossy(&o.stderr);
    let Some(last) = e.lines().map(str::trim).rfind(|l| !l.is_empty()) else {
        return match o.status.code() {
            Some(n) => format!("exited with {n}"),
            None => "killed".into(),
        };
    };
    let msg = match actlog::parse_line(last) {
        Event::Text { msg, .. } => msg,
        _ => last.to_string(),
    };
    actlog::cut(&msg, 300)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Percent-encoding for a job key in the page's URL fragment.
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// JSON, whole or not at all: a temporary file, synced, then renamed.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let mut text = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    text.push(b'\n');
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(&text)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// A file only its owner can read, made new.
fn write_secret(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(text.as_bytes())
}

/// server.rs's tests use its project and stand-ins too.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command as Std;

    pub(crate) const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/act");
    /// tests/stand-ins/gh, whose release store the daemon's gh uses.
    const STANDIN_GH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/stand-ins/gh");

    /// Stand-in `bana`: `ci --list` prints the fixture's `act -l`; `ci …`
    /// records its arguments, environment, secrets and pid, waits while `hold`
    /// exists, then replays the fixture act printed (named by the commit's
    /// `fixture` file) with small delays. SIGINT ends it, unless the `mode`
    /// file says `stubborn` (the first SIGINT is ignored) or `deaf` (all are).
    /// With `orphans`, it first leaves two sleeps that are not its children
    /// (setsid, nohup), carrying the marker, and records their pids. While
    /// `stall` exists, it stops after a job's first line. The `files` fixture
    /// (build 10 of the artifacts fixtures) leaves that build's uploads in
    /// `artifacts/<id>/`, as does any fixture while `artifacts` exists, and
    /// `plain` leaves files without an archive to install.
    /// `installer` records its arguments (`installer.<id>`, or `packager.<id>`
    /// for a release's package), then writes an install.sh and a
    /// SHA256SUMS of it and the tar.gz, or fails while `installer-fails` exists.
    const BANA: &str = r#"ctl='CTL'; fx='FX'
if [[ $1 == installer ]]; then
  b=${BANA_BUILD##*-}
  if [[ $2 == dist ]]; then to=installer; else to=packager; fi
  printf '%s\n' "$@" "$BANA_PROJECT_ROOT" "$PWD" >"$ctl/$to.$b"
  printf '%s\n' "${BANA_RELEASE_REPO-unset}" >"$ctl/$to-release.$b"
  [[ -z ${BANA_CONFIG:-} ]] || cp "$BANA_CONFIG" "$ctl/$to-conf.$b"
  [[ ! -e $ctl/installer-fails ]] || { echo "bana installer: install.name: not 'a b'" >&2; exit 1; }
  echo '#!/bin/sh' >"$2/install.sh"
  (cd "$2" && { sha256sum install.sh *.tar.gz 2>/dev/null || shasum -a 256 install.sh *.tar.gz; }) >"$2/SHA256SUMS"
  exit 0
fi
[[ $1 == ci ]] || exit 2
shift
f=$(cat "$BANA_PROJECT_ROOT/fixture")
if [[ $1 == --list ]]; then
  grep -v '^time=' "$fx/$f.list"
  # act's notice of a newer version leaves an empty line, the first time only.
  [[ -n ${BANA_BUILD_WORKFLOW:-} ]] || echo
  grep '^time=' "$fx/$f.list" >&2
  exit 0
fi
b=${BANA_BUILD##*-}
printf '%s\n' "$@" >"$ctl/argv.$b"
env >"$ctl/env.$b"
ls -l secrets | cut -c1-10 >"$ctl/secrets-mode.$b"
cat secrets >"$ctl/secrets.$b"
cp event.json "$ctl/event.$b"
if [[ -n ${BANA_SPLIT_REPO:-} ]]; then
  u=https://github.com/$BANA_SPLIT_REPO/actions/runs/4242
  printf '{"repo": "%s", "run": 4242, "url": "%s", "logs": "%s"}\n' "$BANA_SPLIT_REPO" "$u" "$BANA_SPLIT_LOGS" >remote.json
  echo "{\"bana\":\"remote\",\"msg\":\"remote run in public repo $BANA_SPLIT_REPO: $u (logs: $BANA_SPLIT_LOGS)\"}"
fi
mode=$(cat "$ctl/mode" 2>/dev/null)
n=0
case $mode in
  *stubborn*) trap 'n=$((n+1)); echo "bana: SIGINT $n" >&2; [[ $n -lt 2 ]] || exit 130' INT ;;
  *deaf*) trap 'echo "bana: SIGINT ignored" >&2' INT ;;
  *) trap 'echo "bana: interrupted" >&2; exit 130' INT ;;
esac
if [[ $mode == *orphans* ]]; then
  s=$(command -v setsid || true)
  ($s sleep 1000 </dev/null >/dev/null 2>&1 & echo $! >"$ctl/orphan-setsid.$b")
  (nohup sleep 1000 </dev/null >/dev/null 2>&1 & echo $! >"$ctl/orphan-nohup.$b")
fi
echo $$ >"$ctl/pid.$b"
while [[ -e $ctl/hold ]]; do sleep 0.05; done
sleep 0.2
while IFS= read -r line; do
  case $line in '{'*) printf '%s\n' "$line" ;; *) printf '%s\n' "$line" >&2 ;; esac
  case $line in *'"jobID"'*) while [[ -e $ctl/stall ]]; do sleep 0.05; done ;; esac
  sleep 0.01
done <"$fx/$f.jsonl"
if [[ $f == files || -e $ctl/artifacts ]]; then
  mkdir -p "artifacts/$b"
  cp -R "$fx/../artifacts/b10/artifacts/10/." "artifacts/$b/"
elif [[ $f == plain ]]; then
  mkdir -p "artifacts/$b"
  cp -R "$fx/../artifacts/plain/artifacts/12/." "artifacts/$b/"
fi
# bana's step in each job, when the daemon added it: `builds` says what it keeps.
if [[ -n ${BANA_BUILD_WORKFLOW:-} && -e $ctl/builds ]]; then
  cp "$BANA_BUILD_WORKFLOW" "$ctl/workflow.$b"
  for x in $(cat "$ctl/builds"); do echo "$x" >"out/$x"; done
fi
case $f in fail | syntax) exit 1 ;; esac
exit 0
"#;

    /// Stand-in `gh`: answers `auth token` and logs each `api` call (its
    /// arguments, tab-separated). `gh-down` makes calls fail; `gh-no-url`
    /// refuses a target_url as GitHub would (422); `gh-422` refuses statuses
    /// for the commit it names. `release …` goes to tests/stand-ins/gh, with
    /// its releases in `releases/` and its log in `gh-release.log`; `gh-fail-at`
    /// and `gh-slow` say its FAKE_GH_FAIL_AT and FAKE_GH_SLOW. The open pull
    /// requests' labels are `labels` (`7 bana` a line), and `pull.7` is
    /// request 7's head (`o/r <sha> <branch>`); `gh-labels-stay` refuses to
    /// take one off. Those calls go to `gh-labels.log`. `releases.json` is
    /// the API's list of releases.
    const GH: &str = "#!/bin/sh
ctl='CTL'
if [ \"$1 $2\" = 'auth token' ]; then echo gho_fromgh; exit 0; fi
if [ -e \"$ctl/gh-down\" ]; then echo 'error connecting to api.github.com' >&2; exit 1; fi
if [ \"$1\" = release ]; then
  FAKE_LOG=\"$ctl/gh-release.log\" FAKE_RELEASE_STORE=\"$ctl/releases\" \\
    FAKE_GH_FAIL_AT=$(cat \"$ctl/gh-fail-at\" 2>/dev/null) FAKE_GH_SLOW=$(cat \"$ctl/gh-slow\" 2>/dev/null) \\
    exec 'STANDIN' \"$@\"
fi
if [ -e \"$ctl/gh-422\" ]; then case \"$*\" in *\"$(cat \"$ctl/gh-422\")\"*)
  echo 'gh: No commit found for SHA: x (HTTP 422)' >&2; exit 1 ;; esac; fi
case \"$*\" in *target_url=*)
  if [ -e \"$ctl/gh-no-url\" ]; then
    echo '{\"message\":\"Validation Failed\",\"errors\":[{\"resource\":\"Status\",\"field\":\"target_url\",\"code\":\"invalid\"}]}'
    echo 'gh: Validation Failed (HTTP 422)' >&2
    exit 1
  fi ;;
esac
case \"$*\" in
  *'/releases?'*) cat \"$ctl/releases.json\" 2>/dev/null || echo '[]'; exit 0 ;;
  *'/issues?'*) echo \"$*\" >>\"$ctl/gh-labels.log\"; cat \"$ctl/labels\" 2>/dev/null; exit 0 ;;
  */pulls/*) n=${2##*/}; cat \"$ctl/pull.$n\"; exit ;;
  *'-X DELETE '*/labels/*)
    echo \"$*\" >>\"$ctl/gh-labels.log\"
    [ -e \"$ctl/gh-labels-stay\" ] && { echo 'gh: Server Error (HTTP 502)' >&2; exit 1; }
    n=${4#*/issues/}; n=${n%%/*}; l=$(echo \"${4##*/}\" | sed 's/%3A/:/')
    grep -qx \"$n $l\" \"$ctl/labels\" || { echo 'gh: Label does not exist (HTTP 404)' >&2; exit 1; }
    grep -vx \"$n $l\" \"$ctl/labels\" >\"$ctl/labels.new\"
    mv \"$ctl/labels.new\" \"$ctl/labels\"; echo '[]'; exit 0 ;;
esac
line=
for a in \"$@\"; do line=\"$line$a\t\"; done
printf '%s\\n' \"$line\" >>\"$ctl/gh.log\"
echo '{}'
";

    /// Stand-in `docker`: `docker-down` makes it fail. It logs each call but
    /// `info`, and `ps` lists the `containers` file.
    const DOCKER: &str = "#!/bin/sh
[ -e 'CTL/docker-down' ] && { echo 'Cannot connect to the Docker daemon' >&2; exit 1; }
[ \"$1\" = info ] && exit 0
echo \"$*\" >>'CTL/docker.log'
[ \"$1\" = ps ] && cat 'CTL/containers' 2>/dev/null
exit 0
";

    /// git, except that `log` fails while `git-log-fails` exists.
    const GIT: &str = "#!/bin/sh
if [ \"$1\" = log ] && [ -e 'CTL/git-log-fails' ]; then echo 'fatal: flaky' >&2; exit 1; fi
exec git \"$@\"
";

    /// A project on a local origin, a clone of it where the daemon keeps
    /// one (`<dir>/src`), and the stand-ins.
    pub(crate) struct Project {
        /// Its own, so one test's sweep never meets another's builds.
        pub(crate) prefix: String,
        pub(crate) root: PathBuf,
        pub(crate) ctl: PathBuf,
        pub(crate) work: PathBuf,
        pub(crate) dir: PathBuf,
    }

    pub(crate) fn git(cwd: &Path, args: &[&str]) -> String {
        let o = Std::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    impl Project {
        pub(crate) fn new(name: &str) -> Self {
            Self::make(name, None)
        }

        /// One of the projects in `home`, in `<home>/<prefix>` as bana adds
        /// them (its settings are the test's to write).
        pub(crate) fn new_in(name: &str, home: &Path) -> Self {
            Self::make(name, Some(home))
        }

        fn make(name: &str, home: Option<&Path>) -> Self {
            let root =
                std::env::temp_dir().join(format!("bana-daemon-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (ctl, bin) = (root.join("ctl"), root.join("bin"));
            for d in [&ctl, &bin, &root.join("h")] {
                std::fs::create_dir_all(d).unwrap();
            }
            let ctl_s = ctl.to_string_lossy();
            for (file, body) in [("bana", BANA), ("gh", GH), ("docker", DOCKER), ("git", GIT)] {
                let path = bin.join(file);
                let body = body.replace("CTL", &ctl_s).replace("FX", FIXTURES);
                std::fs::write(&path, body.replace("STANDIN", STANDIN_GH)).unwrap();
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            git(&root, &["clone", "-q", "origin.git", "work"]);
            let prefix = format!("{name}{}", std::process::id());
            let dir = match home {
                Some(h) => h.join(&prefix),
                None => root.join("home/p"),
            };
            let p = Self {
                prefix,
                work: root.join("work"),
                root,
                ctl,
                dir,
            };
            p.commit("pass", "the start");
            p.push("main");
            std::fs::create_dir_all(&p.dir).unwrap();
            let origin = format!("file://{}", p.root.join("origin.git").display());
            git(&p.dir, &["clone", "-q", &origin, "src"]);
            git(
                &p.dir.join("src"),
                &["remote", "set-head", "origin", "--auto"],
            );
            p
        }

        pub(crate) fn settings(&self, extra: &str) -> Settings {
            let bin = self.root.join("bin");
            let text = format!(
                "# as bana daemon install writes it\nrepo = o/r\nprefix = {}\ntiers = quick nightly\nhost = t\nlogin = me\nhome = {}\npath = {}\ngit = {b}/git\ngh = {b}/gh\ndocker = {b}/docker\nscript = {b}/bana\ndaemon.poll = 3600\n{extra}",
                self.prefix,
                self.root.join("bana-home").display(),
                std::env::var("PATH").unwrap(),
                b = bin.display(),
            );
            let env = [
                ("HOME", self.root.join("h").to_string_lossy().into_owned()),
                ("USER", "me".into()),
                ("LANG", "C".into()),
                ("PATH", "/nowhere".into()),
                ("GITHUB_TOKEN", "ghp_leak".into()),
                ("SSH_AUTH_SOCK", "/tmp/agent".into()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
            let mut s = Settings::parse(&text, &self.dir, env).unwrap();
            (s.retry, s.recheck) = (Duration::from_millis(50), Duration::from_millis(50));
            s.grace = Duration::from_millis(500);
            s.ladder = [Duration::from_millis(400); 2];
            s.ladder_short = [Duration::from_millis(200); 2];
            s
        }

        /// A commit whose `bana ci` replays `fixture`.
        pub(crate) fn commit(&self, fixture: &str, message: &str) -> String {
            let wf = self.work.join(".github/workflows");
            std::fs::create_dir_all(&wf).unwrap();
            std::fs::write(wf.join("ci.yml"), "on: workflow_dispatch\n").unwrap();
            std::fs::write(self.work.join("fixture"), fixture).unwrap();
            std::fs::write(self.work.join("change"), message).unwrap();
            git(&self.work, &["add", "-A"]);
            git(&self.work, &["commit", "-q", "-m", message]);
            git(&self.work, &["rev-parse", "HEAD"])
        }

        /// The checkout's HEAD again, as committed at `at` (Unix seconds).
        fn dated(&self, at: i64) -> String {
            let ok = Std::new("git")
                .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
                .args(["commit", "-q", "--amend", "--no-edit"])
                .current_dir(&self.work)
                .env("GIT_COMMITTER_DATE", format!("{at} +0000"))
                .status()
                .unwrap();
            assert!(ok.success());
            git(&self.work, &["rev-parse", "HEAD"])
        }

        /// Puts label `name` on pull request `n`, for `branch` at `sha` in `from`.
        fn label(&self, n: u64, name: &str, from: &str, branch: &str, sha: &str) {
            let labels = self.read("labels") + &format!("{n} {name}\n");
            std::fs::write(self.ctl.join("labels"), labels).unwrap();
            let head = format!("{from} {sha} {branch}\n");
            std::fs::write(self.ctl.join(format!("pull.{n}")), head).unwrap();
        }

        /// Tags the checkout's HEAD (annotated), or moves the tag there, and pushes it.
        pub(crate) fn tag(&self, name: &str) {
            git(&self.work, &["tag", "-f", "-a", "-m", name, name]);
            let to = format!("refs/tags/{name}");
            git(&self.work, &["push", "-q", "--force", "origin", &to]);
        }

        pub(crate) fn push(&self, branch: &str) {
            let to = format!("HEAD:refs/heads/{branch}");
            git(&self.work, &["push", "-q", "--force", "origin", &to]);
        }

        /// The owner's checkout, which commits and pushes.
        pub(crate) fn checkout(&self) -> &Path {
            &self.work
        }

        pub(crate) fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.ctl.join(name)).unwrap_or_default()
        }

        /// Turns a stand-in's behavior on or off (`hold`: act runs until it
        /// is off).
        pub(crate) fn flag(&self, flag: &str) -> PathBuf {
            self.ctl.join(flag)
        }

        pub(crate) fn set(&self, flag: &str, on: bool) {
            if on {
                std::fs::write(self.ctl.join(flag), "").unwrap();
            } else {
                let _ = std::fs::remove_file(self.ctl.join(flag));
            }
        }

        fn lock(&self) -> PathBuf {
            self.root.join("bana-home/act.lock")
        }

        /// A test that passed leaves nothing behind; one that failed keeps its files.
        pub(crate) fn remove(self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }

        fn posts(&self) -> Vec<Post> {
            self.read("gh.log")
                .lines()
                .filter(|l| l.contains("/statuses/"))
                .map(|l| {
                    let a: Vec<&str> = l.trim_end_matches('\t').split('\t').collect();
                    let f = |k: &str| a.iter().find_map(|x| x.strip_prefix(k)).map(String::from);
                    Post {
                        sha: a[3].rsplit('/').next().unwrap().to_string(),
                        state: f("state=").unwrap(),
                        context: f("context=").unwrap(),
                        description: f("description=").unwrap(),
                        url: f("target_url="),
                    }
                })
                .collect()
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    struct Post {
        sha: String,
        state: String,
        context: String,
        description: String,
        url: Option<String>,
    }

    pub(crate) async fn until(what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..1500 {
            if ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("waited 30 s for {what}");
    }

    pub(crate) async fn poll(d: &Daemon) {
        let want = {
            let inner = d.0.lock();
            // One that runs now may have listed the refs before the test's push.
            inner.polls + 1 + u64::from(inner.polling)
        };
        d.poll_now();
        until("a poll", || d.0.lock().polls >= want).await;
    }

    pub(crate) async fn finished(d: &Daemon, id: u64) -> Record {
        until(&format!("build {id} to finish"), || {
            let inner = d.0.lock();
            inner
                .records
                .get(&id)
                .is_some_and(|r| r.build.state.finished())
                && inner.running.as_ref().is_none_or(|r| r.id != id)
        })
        .await;
        d.0.lock().records[&id].clone()
    }

    async fn posted(d: &Daemon) {
        until("statuses posted", || d.summary().watcher.unposted == 0).await;
    }

    pub(crate) async fn start(p: &Project, extra: &str) -> Daemon {
        start_with(p.settings(extra)).await
    }

    pub(crate) async fn start_with(s: Settings) -> Daemon {
        let d = Daemon::start(s).await.unwrap();
        until("the first fetch", || d.0.lock().polls > 0).await;
        d
    }

    /// Gone, or a zombie nobody reaped yet.
    pub(crate) fn gone(pid: &str) -> bool {
        !alive(pid.trim().parse().unwrap())
    }

    /// The live processes that carry build `id`'s marker.
    async fn marked(p: &Project, id: u64) -> Vec<u32> {
        let marker = format!("{}-{id}", p.prefix);
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let path = std::env::var("PATH").unwrap();
        let mut pids = sweep::marker_pids(&path, uid, &marker).await;
        pids.retain(|p| alive(*p));
        pids
    }

    fn waiting(d: &Daemon) -> Option<String> {
        d.summary().queue.first().and_then(|q| q.waiting.clone())
    }

    #[test]
    fn settings_have_defaults_and_refuse_keys_they_do_not_know() {
        let env: BTreeMap<String, String> = [("HOME", "/home/me"), ("PATH", "/usr/bin")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let dir = Path::new("/x/wid");
        let s = Settings::parse(
            "# bana daemon install\nrepo = o/r\n\nprefix = wid\n",
            dir,
            env.clone(),
        )
        .unwrap();
        assert_eq!(s.tiers, ["quick", "nightly", "release"]);
        assert_eq!(
            (s.rules.tier.as_str(), s.rules.tag_tier.as_str()),
            ("quick", "release")
        );
        assert_eq!(s.rules.branches, ["*", "!dependabot/*", "!renovate/*"]);
        assert!(s.rules.tags.is_empty() && s.rules.supersede == Supersede::Queued);
        assert_eq!(
            (s.poll, s.timeout),
            (Duration::from_secs(30), Duration::from_secs(7200))
        );
        assert_eq!(
            (s.token, s.port, s.workflow.as_str()),
            (JobToken::Gh, 8470, "ci.yml")
        );
        assert_eq!(
            (s.home.as_path(), s.home_set),
            (Path::new("/home/me/.bana"), false)
        );
        assert_eq!(
            (s.path.as_str(), s.git.as_str(), s.gh.as_str()),
            ("/usr/bin", "git", "gh")
        );
        assert_eq!(s.script, Path::new("/x/daemon.d/bin/bana"));
        assert!(s.checkout.is_none() && s.bana_commit.is_none(), "{s:?}");
        assert_eq!(
            (s.retry, s.recheck, s.grace, s.publish_timeout),
            (
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(5),
                Duration::from_secs(1800)
            )
        );
        assert_eq!(
            (s.ladder, s.ladder_short),
            (
                [Duration::from_secs(60), Duration::from_secs(30)],
                [Duration::from_secs(20), Duration::from_secs(10)]
            )
        );
        let text = "repo = o/r\nprefix = wid\nrecheck = 50ms\nladder = 1 500ms\n";
        let s = Settings::parse(text, dir, env.clone()).unwrap();
        assert_eq!(
            (s.recheck, s.ladder),
            (
                Duration::from_millis(50),
                [Duration::from_secs(1), Duration::from_millis(500)]
            )
        );

        // What Fix with Claude needs, as install writes it.
        let text =
            "repo = o/r\nprefix = w\ncheckout = /Users/me/src/example\nbana_commit = b1df450\n";
        let s = Settings::parse(text, dir, env.clone()).unwrap();
        assert_eq!(
            (s.checkout.as_deref(), s.bana_commit.as_deref()),
            (Some(Path::new("/Users/me/src/example")), Some("b1df450"))
        );

        let text = "repo=o/r\nprefix=wid\ntiers=\ndaemon.timeout = 90s\ndaemon.token = none\nhome = /h\ndaemon.supersede = running\ndaemon.tags = v*\n";
        let mut env2 = env.clone();
        env2.insert("GITHUB_TOKEN".into(), "ghp_leak".into());
        env2.insert("LANG".into(), "C".into());
        let s = Settings::parse(text, dir, env2).unwrap();
        assert!(s.tiers.is_empty() && s.rules.tier.is_empty());
        assert_eq!(
            (s.timeout, s.token),
            (Duration::from_secs(90), JobToken::Empty)
        );
        assert_eq!(
            (s.rules.supersede, s.rules.tags.clone()),
            (Supersede::Running, vec!["v*".to_string()])
        );
        assert_eq!(s.label.as_deref(), Some("bana"));
        for (label, want) in [("none", None), ("ci-mac", Some("ci-mac"))] {
            let text = format!("repo = o/r\nprefix = w\ndaemon.label = {label}\n");
            let s = Settings::parse(&text, dir, env.clone()).unwrap();
            assert_eq!(s.label.as_deref(), want);
        }
        let child: BTreeMap<String, String> = s.child_env(7).into_iter().collect();
        assert_eq!(child.get("BANA_BUILD").map(String::as_str), Some("wid-7"));
        assert_eq!(child.get("BANA_HOME").map(String::as_str), Some("/h"));
        assert_eq!(
            child.get("BANA_PROJECT_ROOT").map(String::as_str),
            Some("/x/wid/src")
        );
        assert_eq!(child.get("LANG").map(String::as_str), Some("C"));
        assert!(!child.contains_key("GITHUB_TOKEN"), "{child:?}");
        let flags = s.act_flags(7, 4242, None).join(" ");
        assert!(
            flags.contains("--container-options=--label xyz.tjrb.bana=wid")
                && flags.contains("--artifact-server-port 4242")
                && flags.contains("--var-file /dev/null")
                && flags.contains("--secret-file secrets")
                && flags.contains("--action-cache-path /x/wid/act-cache")
                && flags.contains("--env GITHUB_RUN_ID=7"),
            "{flags}"
        );

        for (text, why) in [
            (
                "repo = o/r\nprefix = w\ncolour = red\n",
                "line 3: unknown key colour",
            ),
            (
                "repo = o/r\nprefix = w\njust words\n",
                "line 3: not key = value",
            ),
            ("prefix = w\n", "repo"),
            ("repo = o/r\n", "prefix"),
            (
                "repo = o/r\nprefix = w\ndaemon.tier = weekly\n",
                "daemon.tier",
            ),
            (
                "repo = o/r\nprefix = w\ndaemon.token = pat\n",
                "daemon.token",
            ),
            ("repo = o/r\nprefix = w\ndaemon.poll = 0\n", "daemon.poll"),
            ("repo = o/r\nprefix = w\nport = 70000\n", "port"),
            (
                "repo = o/r\nprefix = w\ndaemon.supersede = always\n",
                "daemon.supersede",
            ),
            (
                "repo = o/r\nprefix = w\ndaemon.label = please build\n",
                "daemon.label",
            ),
            (
                "repo = o/r\nprefix = w\ncheckout = src/example\n",
                "checkout",
            ),
            (
                "repo = o/r\nprefix = w\nbana_commit = main\n",
                "bana_commit",
            ),
            (
                "repo = o/r\nprefix = w\nbana_commit = b1df\n",
                "bana_commit",
            ),
            ("repo = o/r\nprefix = w\nladder = 60\n", "ladder"),
            ("repo = o/r\nprefix = w\ngrace = 0\n", "grace"),
            ("repo = o/r\nprefix = w\nrelease.repo = r\n", "release.repo"),
            ("repo = o/r\nprefix = w\nsplit.repo = o/r b\n", "split.repo"),
            ("repo = o/r\nprefix = w\nsplit.repo = O/R\n", "split.repo"),
            ("repo = o/r\nprefix = w\nsplit.ci = github\n", "split.ci"),
            (
                "repo = o/r\nprefix = w\nsplit.repo = o/p\nsplit.ci = cloud\n",
                "split.ci",
            ),
            ("repo = o/r\nprefix = w\nsplit.logs = all\n", "split.logs"),
            (
                "repo = o/r\nprefix = w\nsplit.workflow = ABC\n",
                "split.workflow",
            ),
            ("repo = o/r\nprefix = w\nsplit.key = k1\n", "split.key"),
        ] {
            let e = Settings::parse(text, dir, env.clone()).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
    }

    #[test]
    fn bana_split_keys_and_the_release_repo() {
        let env: BTreeMap<String, String> = [("HOME", "/home/me")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let dir = Path::new("/x/wid");
        let s = Settings::parse("repo = o/r\nprefix = wid\n", dir, env.clone()).unwrap();
        assert_eq!(
            (
                s.release_repo.as_str(),
                s.public_release(),
                s.split_repo.as_deref()
            ),
            ("o/r", None, None)
        );
        assert_eq!((s.split_github, s.split_logs.as_str()), (false, "private"));
        let text =
            "repo = o/r\nprefix = wid\nrelease.repo = o/r-releases\nsplit.repo = o/r-releases\n\
                    split.ci = github\nsplit.logs = public\nsplit.key = 1234\n\
                    split.workflow = 0123456789abcdef0123456789abcdef01234567\n";
        let s = Settings::parse(text, dir, env.clone()).unwrap();
        assert_eq!(s.public_release(), Some("o/r-releases"));
        assert_eq!(
            (
                s.split_repo.as_deref(),
                s.split_github,
                s.split_logs.as_str()
            ),
            (Some("o/r-releases"), true, "public")
        );
        assert_eq!(
            s.split_workflow.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        // Releases alone (split.ci = local): private code, public releases.
        let text = "repo = o/r\nprefix = wid\nrelease.repo = o/r-releases\nsplit.repo = o/r-releases\nsplit.ci = local\n";
        let s = Settings::parse(text, dir, env).unwrap();
        assert_eq!(
            (s.public_release(), s.split_github),
            (Some("o/r-releases"), false)
        );
    }

    #[test]
    fn a_project_runs_with_the_machines_settings_and_its_own() {
        let home = std::env::temp_dir().join(format!("bana-daemon-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let put = |file: &str, text: &str| {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        // A lone project file (no machine's yet) is read as it is.
        put(
            "wid/daemon/settings",
            "repo = o/r\nprefix = wid\nport = 8471\nhost = old\n",
        );
        let s = Settings::load(&home, "wid").unwrap();
        assert_eq!((s.repo.as_str(), s.port), ("o/r", 8470), "{s:?}");
        assert_eq!(s.script, home.join("daemon.d/bin/bana"));
        // The machine's keys are the machine's: an older bana's in the
        // project's file are left out, but its path wins.
        put(
            "daemon.d/settings",
            "port = 8472\nhost = mbp\npath = /usr/bin\nscript = /s/bana\n",
        );
        put(
            "wid/daemon/settings",
            "repo = o/r\nprefix = wid\nport = 8471\nhost = old\ndaemon.poll = 7\n",
        );
        let s = Settings::load(&home, "wid").unwrap();
        assert_eq!(
            (s.port, s.machine.as_str(), s.path.as_str(), s.poll),
            (8472, "mbp", "/usr/bin", Duration::from_secs(7))
        );
        assert_eq!(s.script, Path::new("/s/bana"));
        put(
            "wid/daemon/settings",
            "repo = o/r\nprefix = wid\npath = /opt/bin:/usr/bin\n",
        );
        let s = Settings::load(&home, "wid").unwrap();
        assert_eq!(s.path, "/opt/bin:/usr/bin");
        let m = Machine::load(&home).unwrap();
        assert_eq!((m.port, m.machine.as_str()), (8472, "mbp"));
        // fix and the MCP read the same.
        let kv = fix::daemon_settings(&home.join("wid"));
        assert_eq!(
            (kv["port"].as_str(), kv["path"].as_str()),
            ("8472", "/opt/bin:/usr/bin")
        );
        // The directory is the project: its prefix must say so.
        put("other/daemon/settings", "repo = o/r\nprefix = wid\n");
        let e = Settings::load(&home, "other").unwrap_err();
        assert!(e.contains("the project is other"), "{e}");
        assert!(Settings::load(&home, "none").is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn statuses_go_out_oldest_first_and_a_newer_build_of_a_commit_wins() {
        let rec = |id: u64, sha: &str, statuses: &[(&str, u64, bool)]| Record {
            request: Request {
                id,
                sha: sha.into(),
                ..Request::default()
            },
            statuses: statuses
                .iter()
                .map(|(c, seq, posted)| {
                    (
                        c.to_string(),
                        Posting {
                            state: StatusState::Pending,
                            description: String::new(),
                            seq: *seq,
                            posted: *posted,
                            error: None,
                        },
                    )
                })
                .collect(),
            ..Record::default()
        };
        let records = [
            rec(
                1,
                "a",
                &[
                    ("bana", 5, false),
                    ("bana/rust", 2, false),
                    ("bana/web", 3, true),
                ],
            ),
            rec(2, "b", &[("bana", 4, false)]),
            rec(3, "a", &[("bana/rust", 6, false)]),
        ];
        let inner = Inner {
            state: State::default(),
            records: records.into_iter().map(|r| (r.request.id, r)).collect(),
            running: None,
            watcher: Watcher::default(),
            waiting: None,
            seq: 6,
            deps: deps::Table::new(),
            dep_files: BTreeMap::new(),
            polls: 0,
            polling: false,
            stopping: false,
            releases: BTreeMap::new(),
        };
        assert_eq!(
            to_post(&inner),
            [
                (2, "bana".to_string()),
                (1, "bana".into()),
                (3, "bana/rust".into())
            ]
        );
        assert_eq!(
            url_encode("package (linux-arm64)"),
            "package%20%28linux-arm64%29"
        );
        assert_eq!(sh_quote("/a b/it's"), r"'/a b/it'\''s'");
        assert_eq!(
            (
                minutes(Duration::from_secs(7200)),
                minutes(Duration::from_secs(5))
            ),
            ("120m".into(), "5s".into())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_push_is_built_and_its_statuses_posted_in_order() {
        let p = Project::new("push");
        let start_sha = git(&p.work, &["rev-parse", "HEAD"]);
        let d = start(&p, "").await;
        // The first start only records the heads.
        assert_eq!(d.heads().get("refs/heads/main"), Some(&start_sha));
        assert!(d.builds(None, 10).is_empty() && p.posts().is_empty());

        let sha = p.commit("pass", "a change");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 1).await;
        posted(&d).await;
        assert_eq!(rec.build.state, BuildState::Success, "{rec:?}");
        assert_eq!(
            (rec.request.sha.as_str(), rec.request.trigger),
            (sha.as_str(), Trigger::Push)
        );
        assert_eq!(
            rec.request.before,
            Some(watch::zeros(&sha)),
            "no green head yet"
        );

        let posts = p.posts();
        assert!(posts.iter().all(|x| x.sha == sha), "{posts:?}");
        let first = &posts[0];
        assert_eq!(
            (
                first.context.as_str(),
                first.state.as_str(),
                first.description.as_str()
            ),
            ("bana", "pending", "running on t (quick)")
        );
        let page = format!("http://127.0.0.1:8470/#p={}&build=1", p.prefix);
        assert_eq!(first.url.as_deref(), Some(page.as_str()));
        let last = posts.last().unwrap();
        assert_eq!(
            (last.context.as_str(), last.state.as_str()),
            ("bana", "success")
        );
        assert!(last.description.starts_with("passed on t in "), "{last:?}");
        for job in ["plan", "rust"] {
            let context = format!("bana/{job}");
            let mine: Vec<&Post> = posts.iter().filter(|x| x.context == context).collect();
            let states: Vec<&str> = mine.iter().map(|x| x.state.as_str()).collect();
            assert_eq!(states.last(), Some(&"success"), "{context}: {posts:?}");
            assert!(
                states[..states.len() - 1].iter().all(|s| *s == "pending"),
                "{states:?}"
            );
            let url = format!("{page}&job={job}");
            assert_eq!(mine[0].url.as_deref(), Some(url.as_str()));
        }

        // What bana ci ran with.
        let argv: Vec<String> = p.read("argv.1").lines().map(String::from).collect();
        assert_eq!(argv[..4], ["quick", "--event", "event.json", "--"]);
        let label = format!("--container-options=--label xyz.tjrb.bana={}", p.prefix);
        for flag in [
            "--json",
            "--rm",
            "--secret-file",
            "--container-daemon-socket",
            &label,
            "GITHUB_RUN_ID=1",
            "BANA_DAEMON=1",
        ] {
            assert!(argv.iter().any(|a| a == flag), "{flag}: {argv:?}");
        }
        let at = argv
            .iter()
            .position(|a| a == "--artifact-server-port")
            .unwrap();
        assert_eq!(argv[at + 1].parse::<u16>().ok(), rec.port);
        // Its environment: the allowlist, the marker, and no token.
        let env = p.read("env.1");
        let has = |k: &str| env.lines().any(|l| l.starts_with(&format!("{k}=")));
        let is = |kv: &str| env.lines().any(|l| l == kv);
        assert!(!has("GITHUB_TOKEN") && !has("SSH_AUTH_SOCK"), "{env}");
        assert!(
            is(&format!("BANA_BUILD={}-1", p.prefix)) && is("BANA_ACT_LOCKED=1"),
            "{env}"
        );
        assert!(is(&format!(
            "BANA_PROJECT_ROOT={}",
            p.dir.join("src").display()
        )));
        assert!(is(&format!("HOME={}", p.root.join("h").display())) && is("USER=me"));
        assert!(
            is(&format!("PATH={}", std::env::var("PATH").unwrap())),
            "the settings' path"
        );
        // The job token: in a 0600 file, only while act ran.
        assert_eq!(p.read("secrets-mode.1").trim(), "-rw-------");
        assert_eq!(p.read("secrets.1").trim(), "GITHUB_TOKEN=gho_fromgh");
        let build = p.dir.join("builds/1");
        assert!(!build.join("secrets").exists());
        // The event act ran with.
        let event: Value = serde_json::from_str(&p.read("event.1")).unwrap();
        assert_eq!(
            (event["after"].as_str(), event["ref"].as_str()),
            (Some(sha.as_str()), Some("refs/heads/main"))
        );
        assert_eq!(
            (&event["deleted"], &event["created"]),
            (&json!(false), &json!(true))
        );
        assert_eq!(event["inputs"], json!({"tier": "quick"}));
        assert_eq!(event["repository"]["default_branch"], "main");
        assert_eq!(event["sender"]["login"], "me");
        // Its log and job list, kept.
        let lines = std::fs::read_to_string(build.join("act.jsonl")).unwrap();
        let replayed = std::fs::read_to_string(format!("{FIXTURES}/pass.jsonl")).unwrap();
        assert_eq!(lines.lines().count(), replayed.lines().count());
        assert!(std::fs::read_to_string(build.join("jobs.txt"))
            .unwrap()
            .contains("rust"));
        let page = d.log(1, Some("rust"), 0).unwrap();
        assert!(page.lines.iter().all(|l| l.job.as_deref() == Some("rust")));
        assert!(page
            .lines
            .iter()
            .any(|l| l.result.as_deref() == Some("success")));
        let again = d.log(1, None, page.next).unwrap();
        assert!(again.lines.is_empty() && again.next == page.next);
        assert_eq!(
            d.build(1).unwrap()["listed"],
            json!([[0, "plan"], [1, "rust"]])
        );
        // Green, pinned; the lock let go.
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&sha));
        let pin = git(
            &p.dir.join("src"),
            &["rev-parse", "refs/bana/green/heads/main"],
        );
        assert_eq!(pin, sha);
        assert!(!p.lock().exists());
        let s = d.summary();
        assert!(s.running.is_none() && s.queue.is_empty() && s.watcher.post_error.is_none());
        assert_eq!(
            s.last.map(|b| (b.id, b.state)),
            Some((1, BuildState::Success))
        );

        // A restart keeps it all, and builds nothing again.
        d.shutdown().await;
        let d = start(&p, "").await;
        poll(&d).await;
        assert_eq!(d.builds(None, 10).len(), 1);
        assert!(d.summary().queue.is_empty());
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_systemd_job_run_in_its_container_through_the_daemon() {
        // bana ci's lines for a systemd job (tests/fixtures/act/systemd): bana's
        // next, act's run that skips it, bana's line for the job that needs it,
        // then its own lines from act in its container.
        let p = Project::new("systemd");
        let d = start(&p, "").await;
        let a = p.commit("systemd", "a systemd job");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 1).await;
        assert_eq!(rec.build.state, BuildState::Success);
        posted(&d).await;
        let posts: Vec<(String, String, String)> = p
            .posts()
            .into_iter()
            .filter(|x| x.sha == a)
            .map(|x| (x.context, x.state, x.description))
            .collect();
        let last = |c: &str| posts.iter().rfind(|x| x.0 == c).cloned();
        assert_eq!(
            last("bana/sd").map(|x| (x.1, x.2)),
            Some(("success".into(), "passed in 0s".into())),
            "{posts:?}"
        );
        assert_eq!(
            last("bana/plan").map(|x| x.1),
            Some("success".into()),
            "{posts:?}"
        );
        assert!(posts.iter().all(|x| x.0 != "bana/after"), "{posts:?}");
        let own = last("bana").unwrap();
        assert_eq!(own.1, "success");
        assert!(
            own.2
                .ends_with(" · 2 jobs; not run here: after (needs sd, a systemd job)"),
            "{own:?}"
        );
        let read =
            |name: &str| std::fs::read_to_string(p.dir.join(format!("builds/1/{name}"))).unwrap();
        // act.jsonl keeps bana's lines as they came, in act's shape.
        let log = read("act.jsonl");
        assert!(
            log.lines().any(|l| l.starts_with(r#"{"level":"info","job":"ci/after","jobID":"after","matrix":{},"msg":"bana: not run here: needs sd, a systemd job""#)),
            "{log}"
        );
        let r = crate::results::Results::from_jsonl(&read("results.jsonl"));
        let jobs: Vec<(&str, &str, Option<&str>)> = r
            .jobs
            .iter()
            .map(|j| (j.key.as_str(), j.result.as_str(), j.elsewhere.as_deref()))
            .collect();
        assert_eq!(
            jobs,
            [
                ("plan", "success", None),
                ("sd", "success", None),
                ("after", "unsupported", Some("needs sd, a systemd job"))
            ]
        );
        assert!(
            read("report.md").contains("\n## Not run here\n\n- after: needs sd, a systemd job\n"),
            "{}",
            read("report.md")
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_ends_with_its_ci_report() {
        let p = Project::new("report");
        let d = start(&p, "bana_commit = b1df450\n").await;
        // Each build's standards are its own commit's.
        let conf = p.work.join(".github/bana.conf");
        std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
        std::fs::write(&conf, "# the checks\nreport.planning = plan\n").unwrap();
        let a = p.commit("pass", "passes");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        std::fs::write(
            &conf,
            "report.lint = lint\nreport.left_out = \"*left out*\"\n",
        )
        .unwrap();
        p.commit("fail", "fails");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 2).await;
        assert_eq!(rec.build.state, BuildState::Failure);

        let read = |id: u64, name: &str| {
            std::fs::read_to_string(p.dir.join(format!("builds/{id}/{name}"))).unwrap()
        };
        let md = read(1, "report.md");
        let mut lines = md.lines();
        assert_eq!(
            lines.next(),
            Some(format!("# CI report: o/r · main {} · quick · passed", &a[..7]).as_str()),
            "{md}"
        );
        assert!(
            // act is not on PATH here, so no version, and no `act` alone.
            lines.nth(1).unwrap().starts_with("Build #1 on t · bana "),
            "{md}"
        );
        assert!(md.contains("\n| planning | 100% (2/2) | — | |\n"), "{md}");
        let r = crate::results::Results::from_jsonl(&read(1, "results.jsonl"));
        assert_eq!(
            (
                r.build.repo.as_deref(),
                r.build.machine.as_deref(),
                r.build.bana.as_deref()
            ),
            (Some("o/r"), Some("t"), Some("b1df450"))
        );
        assert_eq!(r.build.result, "success");

        let md = read(2, "report.md");
        assert!(md.contains(" · quick · failed\n"), "{md}");
        assert!(md.contains("\n| lint | 66% (2/3) | — | |\n"), "{md}");
        assert!(
            md.contains("\n## Failures\n\n**lint › cargo clippy**\n"),
            "{md}"
        );
        assert!(
            !md.contains("planning"),
            "the built commit's standards: {md}"
        );
        let rows = d.0.lock().records[&2].standards.clone();
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["lint", "all"]
        );
        let written = crate::report::read_written(&p.dir.join("builds/2")).unwrap();
        assert_eq!((&written.markdown, &written.standards), (&md, &rows));
        assert_eq!(d.ci_report(2).await, Some(Some(written)));
        assert_eq!(d.ci_report(9).await, None);
        // Nothing counted as tests: no chip in the history.
        assert!(d.builds(None, 10).iter().all(|b| b.tests.is_none()));
        // A builder other than act wrote results.jsonl: the report is its,
        // with build.json's ref, commit and tier; written when asked for.
        std::fs::remove_file(p.dir.join("builds/2/report.md")).unwrap();
        std::fs::write(
            p.dir.join("builds/2/results.jsonl"),
            "{\"kind\":\"build\",\"schema\":1,\"builder\":\"make 4.3\",\"result\":\"success\"}\n\
             {\"kind\":\"job\",\"key\":\"lint\",\"job\":\"lint\",\"result\":\"success\"}\n\
             {\"kind\":\"step\",\"key\":\"lint\",\"step\":\"make lint\",\"stage\":\"Main\",\"result\":\"success\"}\n\
             {\"kind\":\"tests\",\"key\":\"lint\",\"step\":\"make lint\",\"tool\":\"cargo\",\"passed\":3}\n",
        )
        .unwrap();
        let md = d.ci_report(2).await.unwrap().unwrap().markdown;
        assert!(
            md.contains(" · quick · passed\n\nBuild #2 on t · make 4.3 · bana "),
            "{md}"
        );
        assert!(
            md.contains("\n| lint | 100% (1/1) | 100% (3/3) | |\n"),
            "{md}"
        );
        assert_eq!(read(2, "report.md"), md);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_green_build_keeps_what_its_jobs_made() {
        let p = Project::new("built");
        let d = start(&p, "").await;
        let wf = p.work.join(".github/workflows/ci.yml");
        let jobs = "on: workflow_dispatch\njobs:\n  a:\n    steps:\n      - run: make\n";
        let push = |fixture: &str, message: &str| {
            p.commit(fixture, message);
            std::fs::write(&wf, jobs).unwrap();
            git(&p.work, &["commit", "-q", "-am", "jobs"]);
            p.push("main");
        };
        let names = |d: &Option<Dist>| -> Option<Vec<String>> {
            let d = d.as_ref()?;
            Some(d.available().iter().map(|f| f.name.clone()).collect())
        };
        let tar = "wid-linux-x64.tar.gz";
        std::fs::write(p.flag("builds"), tar).unwrap();
        push("pass", "builds");
        poll(&d).await;
        let rec = finished(&d, 1).await;
        // Its own files: not the workflow's uploads, so not a release's.
        assert_eq!(rec.dist, None);
        assert_eq!(names(&rec.built).unwrap(), [tar]);
        let f = &rec.built.as_ref().unwrap().files[0];
        assert_eq!(
            (f.platform.as_deref(), f.release),
            (Some("linux-x64"), false)
        );
        let dir = p.dir.join("builds/1");
        assert_eq!(d.file(1, tar), Some(dir.join("built").join(tar)));
        assert_eq!(d.file(1, "../build.json"), None);
        assert_eq!(d.builds(None, 1)[0].files, 1);
        assert!(!dir.join("out").exists() && !p.flag("installer.1").exists());
        assert!(p.read("workflow.1").contains(crate::outputs::STEP));
        let out = std::fs::canonicalize(&dir).unwrap().join("out");
        let volume = format!(" --volume '{o}:{o}'", o = out.display());
        assert!(p.read("argv.1").contains(&volume), "{}", p.read("argv.1"));

        // Nothing made: it says so (an empty list), and is no release's lack.
        std::fs::write(p.flag("builds"), "").unwrap();
        push("pass", "tests only");
        poll(&d).await;
        let rec = finished(&d, 2).await;
        assert_eq!(names(&rec.built).unwrap(), Vec::<String>::new());
        assert_eq!(releasable(&rec), Ok(()));

        // A build that fails keeps nothing.
        std::fs::write(p.flag("builds"), tar).unwrap();
        push("fail", "fails");
        poll(&d).await;
        let rec = finished(&d, 3).await;
        assert_eq!((rec.build.state, rec.built), (BuildState::Failure, None));
        assert!(!p.dir.join("builds/3/out").exists());

        // The workflow uploads its own packages: those, alone.
        push("files", "uploads");
        poll(&d).await;
        let rec = finished(&d, 4).await;
        assert!(rec.dist.is_some() && rec.built.is_none());

        // The branch's newest are kept past the week; the others go.
        push("pass", "builds again");
        poll(&d).await;
        finished(&d, 5).await;
        {
            let mut inner = d.0.lock();
            for r in inner.records.values_mut() {
                r.build.ended_at = Some(1);
            }
            d.0.prune(&mut inner);
        }
        assert!(!dir.join("built").exists() && p.dir.join("builds/5/built").exists());
        assert_eq!(d.file(1, tar), None);
        assert!(d.0.lock().records[&1].built.as_ref().unwrap().removed);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_green_builds_files_are_kept_with_their_installer() {
        let p = Project::new("files");
        let d = start(&p, "").await;
        let a = p.commit("files", "packages");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 1).await;
        assert_eq!(rec.build.state, BuildState::Success);
        let dir = p.dir.join("builds/1");
        let dist = rec.dist.clone().expect("collected");
        assert_eq!(dist.problem, None);
        let names: Vec<(&str, Option<&str>, bool)> = dist
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.platform.as_deref(), f.release))
            .collect();
        assert_eq!(
            names,
            [
                ("SHA256SUMS", None, true),
                (
                    "demo-nightly-abc123-linux-x64.tar.gz",
                    Some("linux-x64"),
                    true
                ),
                (
                    "demo_0.0.0.nightly202609290728.gabc123_amd64.deb",
                    None,
                    false
                ),
                ("install.sh", None, true),
            ],
            "{dist:?}"
        );
        // The installer of the built commit's bana.conf, labelled for the build.
        let src = p.dir.join("src");
        assert_eq!(
            p.read("installer.1"),
            format!(
                "installer\ndist\n--label\nquick-{}\n{}\n{}\n",
                &a[..10],
                src.display(),
                // $PWD, which bash reads with getcwd: resolved (on a Mac /var is /private/var).
                std::fs::canonicalize(&dir).unwrap().display()
            )
        );
        // The zips it took are gone; the upload-artifact@v3 one is not a zip.
        assert!(!dir.join("artifacts/1/demo-nightly-linux-x64").exists());
        assert!(dir.join("artifacts/1/old-style/a.txt").exists());
        let md = std::fs::read_to_string(dir.join("report.md")).unwrap();
        assert!(
            md.contains(
                "\n## Artifacts\n\n- `demo-nightly-linux-x64` (package (linux-x64), 1.1 KB): "
            ),
            "{md}"
        );
        let view = d.builds(None, 1).remove(0);
        assert_eq!((view.files, view.files_problem), (4, false));
        let tar = "demo-nightly-abc123-linux-x64.tar.gz";
        assert_eq!(d.file(1, tar), Some(dir.join("dist").join(tar)));
        for name in ["../build.json", "dist", "", "a.txt", "SHA256SUMS.part"] {
            assert_eq!(d.file(1, name), None, "{name}");
        }
        let detail = d.build(1).unwrap();
        assert_eq!(detail["dist"]["dir"], json!(dir.join("dist")));
        let said = |id: u64| {
            d.0.lock().records[&id]
                .statuses
                .iter()
                .map(|(c, s)| (c.clone(), s.state, s.description.clone()))
                .collect::<Vec<_>>()
        };
        let green = said(1);

        // A failed build's uploads stay where act put them.
        p.set("artifacts", true);
        p.commit("fail", "fails");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 2).await;
        assert_eq!((rec.build.state, rec.dist), (BuildState::Failure, None));
        let two = p.dir.join("builds/2");
        assert!(two.join("artifacts/2/demo-nightly-linux-x64").is_dir());
        assert!(!two.join("dist").exists() && !p.flag("installer.2").exists());

        // An installer that fails: the files stay, with the problem; the build
        // stays green, and says the same as build 1.
        p.set("artifacts", false);
        p.set("installer-fails", true);
        p.commit("files", "packages again");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 3).await;
        assert_eq!(rec.build.state, BuildState::Success);
        let dist = rec.dist.clone().unwrap();
        assert_eq!(
            dist.problem.as_deref(),
            Some("bana installer: install.name: not 'a b'")
        );
        assert_eq!(dist.files.len(), 2, "{dist:?}");
        let three = p.dir.join("builds/3");
        assert!(three.join("artifacts/3/demo-nightly-linux-x64").is_dir());
        let view = d.builds(None, 1).remove(0);
        assert_eq!((view.files, view.files_problem), (2, true));
        posted(&d).await;
        let strip = |v: Vec<(String, StatusState, String)>| {
            v.into_iter().map(|(c, s, _)| (c, s)).collect::<Vec<_>>()
        };
        assert_eq!(strip(said(3)), strip(green));
        assert!(said(3).iter().all(|(_, _, d)| !d.contains("install")));
        // Past the week, build 1's files are the ones kept: 3 has no installer.
        let keep = {
            let inner = d.0.lock();
            kept_files(&inner.records, &inner.state.heads)
        };
        assert!(keep.contains(&1) && !keep.contains(&3), "{keep:?}");
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_ref_keeps_one_queued_build_and_green_moves_only_on_success() {
        let p = Project::new("queue");
        let d = start(&p, "").await;
        p.set("hold", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("build 1 to start", || !p.read("pid.1").is_empty()).await;

        // The daemon holds the lock from the checkout on; once act runs, act's
        // pid (bana ci execs it) holds it, so it stays held if the daemon dies.
        let pid = p.read("pid.1").trim().to_string();
        let read_owner = || std::fs::read_to_string(p.lock().join("owner")).unwrap_or_default();
        let me = std::process::id().to_string();
        assert!([me.as_str(), pid.as_str()].contains(&read_owner().lines().next().unwrap_or("")));
        until("act's pid in the lock", || {
            read_owner().starts_with(&format!("{pid}\n"))
        })
        .await;
        let owner = read_owner();
        let owner: Vec<&str> = owner.lines().collect();
        let lstart = started(&std::env::var("PATH").unwrap(), pid.parse().unwrap()).await;
        assert_eq!(owner[..2], [pid.as_str(), lstart.as_str()]);
        assert!(
            owner[2].starts_with("bana daemon: build 1, main "),
            "{owner:?}"
        );
        assert_eq!(d.0.lock().records[&1].pid.map(|p| p.to_string()), Some(pid));

        // Two pushes while it runs: one queued build, of the newest.
        let _b = p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        let c = p.commit("fail", "c");
        p.push("main");
        poll(&d).await;
        let s = d.summary();
        assert_eq!(s.queue.len(), 1, "{s:?}");
        assert_eq!(
            (
                s.queue[0].id,
                s.queue[0].sha.as_str(),
                s.queue[0].waiting.clone()
            ),
            (2, c.as_str(), None)
        );
        // A [skip ci] push is not built, and posts nothing.
        let x = p.commit("pass", "docs\n\n[skip ci]");
        p.push("docs");
        poll(&d).await;
        assert_eq!(d.summary().queue.len(), 1);
        assert_eq!(
            d.skipped()
                .iter()
                .map(|k| (k.sha.as_str(), k.why.as_str()))
                .collect::<Vec<_>>(),
            [(x.as_str(), "skip marker")]
        );

        p.set("hold", false);
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        let r2 = finished(&d, 2).await;
        assert_eq!(
            (r2.build.state, r2.request.sha.as_str()),
            (BuildState::Failure, c.as_str())
        );
        assert_eq!(
            r2.request.before.as_deref(),
            Some(a.as_str()),
            "diffs against the last green"
        );
        posted(&d).await;
        let posts = p.posts();
        assert!(posts.iter().all(|x| x.sha == a || x.sha == c), "{posts:?}");
        let fin = posts
            .iter()
            .rev()
            .find(|x| x.context == "bana" && x.sha == c)
            .unwrap();
        assert_eq!(fin.state, "failure");
        assert!(
            fin.description
                .starts_with("lint failed at \"cargo clippy\" · "),
            "{fin:?}"
        );
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&a));

        // The next push still diffs against a, and turns main green.
        let e = p.commit("pass", "e");
        p.push("main");
        poll(&d).await;
        let r3 = finished(&d, 3).await;
        assert_eq!(
            (r3.build.state, r3.request.before.as_deref()),
            (BuildState::Success, Some(a.as_str()))
        );
        let event: Value = serde_json::from_str(&p.read("event.3")).unwrap();
        assert_eq!(
            (event["before"].as_str(), event["forced"].as_bool()),
            (Some(a.as_str()), Some(false))
        );
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&e));
        assert_eq!(
            git(
                &p.dir.join("src"),
                &["rev-parse", "refs/bana/green/heads/main"]
            ),
            e
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn builds_wait_while_paused_without_docker_or_behind_bana_ci() {
        let p = Project::new("gates");
        let d = start(&p, "").await;
        d.set_paused(true);
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("paused", || waiting(&d).as_deref() == Some("paused")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(d.summary().running.is_none() && p.read("pid.1").is_empty());
        assert_eq!(
            actlog::tray_view(&[d.summary()], &[]).title,
            format!("{} paused", actlog::BRICK)
        );

        p.set("docker-down", true);
        d.set_paused(false);
        until("Docker", || {
            waiting(&d).as_deref() == Some("waiting for Docker")
        })
        .await;
        assert!(!d.summary().watcher.docker);

        // A live bana ci holds the lock.
        std::fs::create_dir_all(p.lock()).unwrap();
        let me = std::process::id();
        let lstart = started(&std::env::var("PATH").unwrap(), me).await;
        std::fs::write(
            p.lock().join("owner"),
            format!("{me}\n{lstart}\nbana ci quick (p)\n"),
        )
        .unwrap();
        p.set("docker-down", false);
        until("the lock", || {
            waiting(&d).as_deref() == Some("waiting for your bana ci")
        })
        .await;
        let s = d.summary();
        assert!(s.watcher.docker);
        assert_eq!(s.watcher.lock_holder.as_deref(), Some("bana ci quick (p)"));
        assert!(p.read("pid.1").is_empty());

        // Its owner is gone: the lock is stale, and taken over.
        let mut gone = Std::new("true").spawn().unwrap();
        gone.wait().unwrap();
        std::fs::write(
            p.lock().join("owner"),
            format!(
                "{}\nMon Jan  1 00:00:00 2024\nbana ci quick (p)\n",
                gone.id()
            ),
        )
        .unwrap();
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        assert!(d.summary().watcher.lock_holder.is_none());
        assert!(!p.lock().exists());
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_split_build_runs_on_the_public_repo_and_says_so() {
        let p = Project::new("remote");
        // Docker is down, and a live bana ci holds act's lock: neither holds a remote build.
        p.set("docker-down", true);
        std::fs::create_dir_all(p.lock()).unwrap();
        let mut ci = Std::new("sleep").arg("60").spawn().unwrap();
        let lstart = started(&std::env::var("PATH").unwrap(), ci.id()).await;
        let owner = format!("{}\n{lstart}\nbana ci quick (p)\n", ci.id());
        std::fs::write(p.lock().join("owner"), &owner).unwrap();
        let d = start(
            &p,
            "split.repo = o/r-releases\nsplit.ci = github\nsplit.logs = private\nsplit.key = 77\n\
             split.workflow = 0123456789abcdef0123456789abcdef01234567\nrelease.repo = o/r-releases\n",
        )
        .await;
        let a = p.commit("fail", "on GitHub");
        p.push("main");
        poll(&d).await;
        let rec = finished(&d, 1).await;
        assert_eq!(rec.build.state, BuildState::Failure);
        assert_eq!(
            rec.remote,
            Some(actlog::Remote {
                repo: "o/r-releases".into(),
                run: Some(4242),
                url: Some("https://github.com/o/r-releases/actions/runs/4242".into()),
            })
        );
        assert_eq!(
            std::fs::read_to_string(p.lock().join("owner")).unwrap(),
            owner,
            "act's lock is not taken, nor written"
        );
        let env = p.read("env.1");
        for want in [
            "BANA_SPLIT_REPO=o/r-releases\n".to_string(),
            "BANA_SPLIT_PRIVATE=o/r\n".into(),
            "BANA_SPLIT_LOGS=private\n".into(),
            "BANA_SPLIT_KEY=77\n".into(),
            "BANA_SPLIT_WORKFLOW=0123456789abcdef0123456789abcdef01234567\n".into(),
            format!("BANA_SPLIT_HOME={}\n", p.dir.join("split").display()),
            format!("BANA_SPLIT_SHA={a}\n"),
            "BANA_SPLIT_REF=refs/heads/main\n".into(),
        ] {
            assert!(env.contains(&want), "{want}: {env}");
        }
        // Its statuses, on the private repo alone, say where it ran and link the run.
        posted(&d).await;
        let posts = p.posts();
        assert!(!posts.is_empty());
        for post in &posts {
            assert_eq!(post.sha, a);
            assert!(
                post.description.starts_with("remote o/r-releases: "),
                "{post:?}"
            );
        }
        assert_eq!(
            posts[0].description,
            "remote o/r-releases: running on GitHub (quick)"
        );
        // Once the run is found, they link it (the first, before, links the page).
        assert_eq!(
            posts.last().unwrap().url.as_deref(),
            Some("https://github.com/o/r-releases/actions/runs/4242")
        );
        // The details, on the private repo: a commit comment, its CI report under the run's name.
        let log = p.read("gh.log");
        let comment = format!("api\t-X\tPOST\trepos/o/r/commits/{a}/comments\t-F\tbody=@");
        assert!(log.contains(&comment), "{log}");
        assert!(
            !log.contains("repos/o/r-releases"),
            "nothing written on the public repo: {log}"
        );
        let body = std::fs::read_to_string(p.dir.join("builds/1/comment.md")).unwrap();
        assert!(
            body.starts_with("### bana: remote run 4242 in public repo o/r-releases, failed\n\n"),
            "{body}"
        );
        assert!(body.contains("([run 4242](https://github.com/o/r-releases/actions/runs/4242))"));
        assert!(body.contains("\n# CI report: o/r"), "{body}");
        assert!(body.ends_with("or `bana report 1` there.\n"), "{body}");
        let report = std::fs::read_to_string(p.dir.join("builds/1/report.md")).unwrap();
        assert!(
            report.contains(
                "on o/r-releases's GitHub Actions (remote run 4242 in public repo o/r-releases)"
            ),
            "{report}"
        );
        let last = d.summary().last.unwrap();
        assert_eq!(
            last.remote.as_ref().map(|r| r.repo.as_str()),
            Some("o/r-releases")
        );

        // While one runs, the menu says where.
        p.set("hold", true);
        p.commit("pass", "again");
        p.push("main");
        poll(&d).await;
        until("build 2 runs", || {
            d.summary()
                .running
                .as_ref()
                .is_some_and(|b| b.remote.as_ref().and_then(|r| r.run) == Some(4242))
        })
        .await;
        let line = &actlog::tray_view(&[d.summary()], &[]).projects[0].status_line;
        assert!(line.ends_with(" remotely on o/r-releases"), "{line}");
        p.set("hold", false);
        finished(&d, 2).await;
        d.shutdown().await;
        let _ = ci.kill();
        let _ = ci.wait();
        p.remove();
    }

    #[test]
    fn fix_rounds_and_builds_here_are_never_remote() {
        let env: BTreeMap<String, String> = [("HOME", "/home/me")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let text = "repo = o/r\nprefix = wid\nsplit.repo = o/p\nsplit.ci = github\n";
        let s = Settings::parse(text, Path::new("/x/wid"), env.clone()).unwrap();
        let push = Request {
            sha: "a".repeat(40),
            git_ref: "refs/heads/main".into(),
            ..Request::default()
        };
        assert!(s.remote(&push));
        assert_eq!(s.split_env(&push).len(), 8);
        let round = Request {
            fix: Some("abc1234".into()),
            job: Some("rust".into()),
            ..push.clone()
        };
        assert!(
            round.is_fix() && !s.remote(&round),
            "Claude's snapshots build here"
        );
        assert!(s.split_env(&round).is_empty());
        let text = "repo = o/r\nprefix = wid\nsplit.repo = o/p\nsplit.ci = local\n";
        let s = Settings::parse(text, Path::new("/x/wid"), env).unwrap();
        assert!(!s.remote(&push) && s.split_env(&push).is_empty());
        // build.json keeps where it ran.
        let rec = Record {
            remote: Some(actlog::Remote {
                repo: "o/p".into(),
                run: Some(9),
                url: Some("https://github.com/o/p/actions/runs/9".into()),
            }),
            ..Record::default()
        };
        let back: Record = serde_json::from_str(&serde_json::to_string(&rec).unwrap()).unwrap();
        assert_eq!(back.remote, rec.remote);
        assert_eq!(
            rec.remote.unwrap().label(),
            "remote run 9 in public repo o/p"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pause_holds_pushes_and_tags_but_not_what_the_owner_asks_for() {
        let p = Project::new("pause");
        let s = p.settings("daemon.tags = v*\n");
        let d = start_with(s.clone()).await;
        p.commit("pass", "side");
        p.push("side");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);

        // Paused: a push and a tag queue, and wait.
        let flag = p.dir.join("daemon/paused");
        d.set_paused(true);
        assert!(d.paused() && flag.exists());
        p.commit("pass", "a");
        p.push("main");
        p.tag("v1.0.0");
        poll(&d).await;
        let pushes: Vec<u64> = d.summary().queue.iter().map(|q| q.id).collect();
        assert_eq!(pushes.len(), 2, "{:?}", d.summary().queue);
        until("paused", || waiting(&d).as_deref() == Some(PAUSED)).await;
        // Run now and a rerun pass them.
        let manual = d.run_now("side", "nightly", None).unwrap();
        assert_eq!(finished(&d, manual).await.build.state, BuildState::Success);
        let rerun = d.rerun(1).unwrap();
        assert_eq!(finished(&d, rerun).await.build.state, BuildState::Success);
        let queue: Vec<u64> = d.summary().queue.iter().map(|q| q.id).collect();
        assert_eq!(queue, pushes, "the push and the tag still wait");
        assert_eq!(waiting(&d).as_deref(), Some(PAUSED));
        assert!(p.read(&format!("pid.{}", pushes[0])).is_empty());

        // bana resume takes the file away; the rescan reads it.
        std::fs::remove_file(&flag).unwrap();
        d.reload_paused();
        assert!(!d.paused());
        for id in &pushes {
            assert_eq!(finished(&d, *id).await.build.state, BuildState::Success);
        }
        d.shutdown().await;

        // A newer bana's state.json is refused, and left as it is.
        let file = p.dir.join("state.json");
        let kept = std::fs::read(&file).unwrap();
        let mut newer: Value = serde_json::from_slice(&kept).unwrap();
        assert_eq!(newer["version"], json!(STATE_VERSION));
        newer["version"] = json!(STATE_VERSION + 1);
        newer["later"] = json!("a newer bana's");
        write_json(&file, &newer).unwrap();
        let newer = std::fs::read(&file).unwrap();
        let e = Daemon::start(s.clone()).await.err().unwrap();
        assert!(
            e.contains("state.json is a newer bana's") && e.ends_with("bana upgrade"),
            "{e}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), newer);
        std::fs::write(&file, &kept).unwrap();

        // An older bana kept the pause in state.json: it moves to the file.
        let mut state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(state.get("paused").is_none(), "{state}");
        state["paused"] = json!(true);
        write_json(&file, &state).unwrap();
        let d = start_with(s.clone()).await;
        assert!(d.paused() && flag.exists());
        let state: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(state.get("paused").is_none(), "{state}");
        d.set_paused(false);
        assert!(!flag.exists() && !d.paused());
        // bana pause while the daemon is down.
        d.shutdown().await;
        std::fs::write(&flag, "").unwrap();
        let d = start_with(s).await;
        assert!(d.paused());
        d.shutdown().await;
        p.remove();
    }

    /// The queue, in order: each build's id, ref, tier, trigger and who asked.
    fn queue(d: &Daemon) -> Vec<(u64, String, String, String, Option<String>)> {
        let q = d.summary().queue;
        q.into_iter()
            .map(|q| (q.id, q.git_ref, q.tier, q.trigger, q.asked))
            .collect()
    }

    fn queued(
        id: u64,
        r: &str,
        tier: &str,
        trigger: &str,
        asked: Option<&str>,
    ) -> (u64, String, String, String, Option<String>) {
        let asked = asked.map(String::from);
        (id, r.into(), tier.into(), trigger.into(), asked)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_added_to_the_queue_waits_its_turn() {
        let p = Project::new("add");
        let extra = "daemon.branches = * !scratch/*\ndaemon.tags = v*\n";
        let d = start(&p, extra).await;
        d.set_paused(true);
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;

        // A push made just before: the fetch is part of adding it.
        let side = p.commit("pass", "side");
        p.push("side");
        p.push("scratch/x");
        p.tag("v1.0.0");
        assert_eq!(
            d.queue_build("side", Some("nightly"), None).await,
            Ok((4, false))
        );
        // The tag's build and the pushes came with that fetch; the nightly is last.
        let q = queue(&d);
        assert_eq!(q.last(), Some(&queued(4, "side", "nightly", "queue", None)));
        assert_eq!(q[0], queued(1, "main", "quick", "push", None), "{q:?}");
        assert_eq!(q.len(), 4, "{q:?}");
        assert_eq!(d.0.lock().records[&4].request.sha, side);

        // Twice is once, whoever asks; the pushes' tier is the default.
        let claude = Some("Claude");
        assert_eq!(
            d.queue_build("refs/heads/side", Some("nightly"), claude)
                .await,
            Ok((4, true))
        );
        assert_eq!(d.queue_build("main", None, claude).await, Ok((1, true)));
        assert_eq!(
            d.queue_build("main", Some("nightly"), claude).await,
            Ok((5, false))
        );
        // The owner may queue what the rules leave out. Claude may not, nor a tag.
        assert_eq!(d.queue_build("scratch/x", None, None).await, Ok((6, false)));
        for r in ["scratch/x", "v1.0.0"] {
            let e = d.queue_build(r, None, claude).await.unwrap_err();
            assert!(e.contains(r) && e.contains("only the owner"), "{e}");
        }
        let e = d.queue_build("nope", None, None).await.unwrap_err();
        assert!(e.contains("no branch or tag nope on o/r"), "{e}");
        let e = d
            .queue_build("main", Some("weekly"), None)
            .await
            .unwrap_err();
        assert_eq!(e, "tier: one of quick, nightly");

        // All of them wait for the pause; Run now goes before them, and runs.
        let line = d.line();
        assert_eq!(line.len(), 6);
        assert!(line.iter().all(|(_, held)| held.as_deref() == Some(PAUSED)));
        assert_eq!(d.next_place(), None);
        let now = d.run_now("side", "quick", None).unwrap();
        assert_eq!(finished(&d, now).await.build.state, BuildState::Success);
        // side's push is built now; what was added at that commit is not dropped.
        let left: Vec<u64> = d.line().iter().map(|(r, _)| r.id).collect();
        assert_eq!(left, [1, 3, 4, 5, 6]);
        d.set_paused(false);
        let last = finished(&d, 5).await;
        assert_eq!(last.build.state, BuildState::Success);
        assert_eq!(last.request.asked.as_deref(), claude);
        let last = finished(&d, 6).await;
        assert_eq!(last.request.trigger, Trigger::Queue);
        // A commit built already runs again when it is added.
        assert_eq!(
            d.queue_build("side", Some("nightly"), None).await,
            Ok((8, false))
        );
        assert_eq!(finished(&d, 8).await.build.state, BuildState::Success);
        // One job of it that runs is not the commit's build.
        p.set("hold", true);
        assert_eq!(d.run_now("side", "quick", Some("plan")), Ok(9));
        until("the one-job build", || d.running().is_some()).await;
        let whole = d.queue_build("side", Some("quick"), None).await;
        assert_eq!(whole, Ok((10, false)));
        p.set("hold", false);
        assert_eq!(finished(&d, 10).await.build.state, BuildState::Success);

        // GitHub does not answer: nothing is queued on what was fetched before.
        let origin = p.root.join("origin.git");
        std::fs::rename(&origin, p.root.join("away.git")).unwrap();
        let e = d.queue_build("main", None, None).await.unwrap_err();
        assert!(e.starts_with("cannot fetch o/r: "), "{e}");
        assert!(d.line().is_empty());
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_branch_waits_for_the_branches_it_depends_on() {
        let p = Project::new("deps");
        let table = |rows: &str| {
            let head = "| Branch | Depends on |\n|---|---|\n";
            std::fs::write(p.work.join(deps::FILE), format!("{head}{rows}")).unwrap();
        };
        let why = |d: &Daemon, r: &str| {
            let q = d.summary().queue;
            let q = q.into_iter().find(|q| q.git_ref == r);
            q.unwrap_or_else(|| panic!("{r} is not queued")).waiting
        };
        let d = start(&p, "").await;

        // `api` is queued ahead of `zed` by its name; its own copy says it needs zed.
        p.set("hold", true);
        p.commit("fail", "zed");
        p.push("zed");
        table("| `api` | `zed` |\n| zed | api, gone |\n");
        p.commit("pass", "api");
        p.push("api");
        poll(&d).await;
        // Only the row of the branch itself counts there, so zed waits for nothing.
        until("zed to build", || d.running().is_some()).await;
        assert_eq!(d.running().unwrap().1, "zed");
        let after = Some("after its dependency zed".to_string());
        assert_eq!(why(&d, "api"), after);
        assert_eq!(d.line()[0].1, after);
        let (zed, api) = (d.running().unwrap().0, d.line()[0].0.id);
        p.set("hold", false);

        // zed failed: api waits on, and other branches pass it.
        assert_eq!(finished(&d, zed).await.build.state, BuildState::Failure);
        until("the failure", || {
            why(&d, "api").as_deref() == Some("its dependency zed failed")
        })
        .await;
        git(&p.work, &["checkout", "-q", "--detach", "origin/main"]);
        p.commit("pass", "other");
        p.push("other");
        poll(&d).await;
        assert_eq!(finished(&d, 3).await.request.git_ref, "refs/heads/other");
        assert_eq!(d.next_place(), None);
        // Run now does not wait.
        let now = d.run_now("api", "nightly", None).unwrap();
        assert_eq!(finished(&d, now).await.build.state, BuildState::Success);
        // A restart does not forget.
        d.shutdown().await;
        let d = start(&p, "").await;
        assert_eq!(why(&d, "api").as_deref(), Some("its dependency zed failed"));

        // A push that fixes zed builds, then api.
        git(&p.work, &["checkout", "-q", "--detach", "origin/zed"]);
        p.commit("pass", "zed again");
        p.push("zed");
        poll(&d).await;
        let built = finished(&d, api).await;
        assert_eq!(built.build.state, BuildState::Success);
        let zed = d.builds(None, 50).into_iter().find(|b| b.git_ref == "zed");
        assert_eq!(zed.unwrap().state, BuildState::Success);

        // A row on the default branch counts for any branch. bana never built
        // `old`, so `page` waits; merged, it holds nothing.
        d.set_paused(true);
        git(&p.work, &["checkout", "-q", "--detach", "origin/main"]);
        table("| page | old |\n");
        p.commit("pass", "the table");
        p.push("main");
        p.commit("pass", "old");
        p.push("old");
        git(&p.work, &["checkout", "-q", "--detach", "HEAD~1"]);
        p.commit("pass", "page");
        p.push("page");
        poll(&d).await;
        assert_eq!(why(&d, "page").as_deref(), Some(PAUSED));
        let old = d
            .line()
            .into_iter()
            .find(|(r, _)| r.git_ref.ends_with("/old"));
        d.cancel(old.unwrap().0.id, "test").unwrap();
        d.set_paused(false);
        until("old", || {
            why(&d, "page").as_deref() == Some("its dependency old was not built")
        })
        .await;
        let page = d
            .line()
            .into_iter()
            .find(|(r, _)| r.git_ref.ends_with("/page"));
        let page = page.unwrap().0.id;
        git(
            &p.work,
            &["push", "-q", "origin", "origin/old:refs/heads/main"],
        );
        poll(&d).await;
        assert_eq!(finished(&d, page).await.build.state, BuildState::Success);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_pending_branch_is_queued_the_oldest_first() {
        let p = Project::new("pending");
        // All there before bana: the first fetch only records them.
        p.commit("pass", "merged work");
        p.push("merged");
        p.push("main");
        let mut want = Vec::new();
        for (branch, message, at) in [
            ("newer", "newer", 1_790_000_300),
            ("older", "older", 1_790_000_100),
            ("scratch/x", "left out by the rules", 1_790_000_050),
            ("wip", "wip [skip ci]", 1_790_000_060),
            ("middle", "middle", 1_790_000_200),
        ] {
            git(&p.work, &["checkout", "-q", "--detach", "origin/main"]);
            p.commit("pass", message);
            let sha = p.dated(at);
            p.push(branch);
            want.push((at, branch, sha));
        }
        git(&p.work, &["checkout", "-q", "--detach", "origin/main"]);
        git(&p.work, &["rm", "-q", "-r", ".github"]);
        git(&p.work, &["commit", "-q", "-m", "no workflow"]);
        p.push("bare");
        p.tag("v0.1.0");
        let extra = "daemon.branches = * !scratch/*\ndaemon.tags = v*\n";
        let s = p.settings(extra);
        let d = start_with(s.clone()).await;
        assert!(d.line().is_empty());
        d.set_paused(true);

        want.retain(|(_, b, _)| ["older", "middle", "newer"].contains(b));
        want.sort();
        let names = |l: &[Pending]| -> Vec<(i64, String, String)> {
            l.iter()
                .map(|p| {
                    assert_eq!(p.tier, "quick");
                    (
                        p.at,
                        watch::short_ref(&p.git_ref).to_string(),
                        p.sha.clone(),
                    )
                })
                .collect()
        };
        let mut found = names(&d.pending().await.unwrap());
        // main's own head was never built either; it was committed now.
        let main = found.pop().unwrap();
        assert_eq!(main.1, "main");
        let want: Vec<(i64, String, String)> = want
            .into_iter()
            .map(|(at, b, sha)| (at, b.to_string(), sha))
            .collect();
        assert_eq!(found, want);

        let made = d.queue_pending().await.unwrap();
        assert_eq!(made.iter().map(|m| m.0).collect::<Vec<_>>(), [1, 2, 3, 4]);
        let order = [
            queued(1, "older", "quick", "push", None),
            queued(2, "middle", "quick", "push", None),
            queued(3, "newer", "quick", "push", None),
            queued(4, "main", "quick", "push", None),
        ];
        assert_eq!(queue(&d), order);
        // Nothing is left to queue, and nothing is queued twice.
        assert_eq!(d.pending().await.unwrap(), []);
        assert_eq!(d.queue_pending().await.unwrap(), []);

        // The daemon dies with them waiting, and one more comes meanwhile:
        // the next one has them all, in the same order, and runs them in it.
        d.crash();
        git(&p.work, &["checkout", "-q", "--detach", "origin/older"]);
        p.commit("pass", "older, again");
        p.push("later");
        let d = start_with(s).await;
        let mut line = order.to_vec();
        line.push(queued(5, "later", "quick", "push", None));
        assert_eq!(queue(&d), line);
        d.set_paused(false);
        let mut started = Vec::new();
        for id in 1..=5 {
            let r = finished(&d, id).await;
            assert_eq!(r.build.state, BuildState::Success);
            started.push(r.build.started_at);
        }
        assert!(started.is_sorted(), "{started:?}");
        assert_eq!(d.pending().await.unwrap(), []);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_label_on_a_pull_request_queues_its_branch_once() {
        let p = Project::new("label");
        let s = p.settings("daemon.branches = * !scratch/*\n");
        let d = start_with(s.clone()).await;
        d.set_paused(true);
        let a = p.commit("pass", "a");
        p.push("side");
        p.push("scratch/x");
        poll(&d).await;
        let push = queued(1, "side", "quick", "push", None);
        assert_eq!(queue(&d), std::slice::from_ref(&push));

        // One that waits already, one at another tier, and three that stay.
        p.label(7, "bana", "o/r", "side", &a);
        p.label(8, "bana:nightly", "o/r", "side", &a);
        p.label(9, "bana", "fork/r", "side", &a);
        p.label(10, "bana", "o/r", "scratch/x", &a);
        p.label(11, "bana:weekly", "o/r", "side", &a);
        poll(&d).await;
        until("two labels to go", || p.read("labels").lines().count() == 3).await;
        until("the refusals", || d.skipped().len() == 3).await;
        let nightly = queued(2, "side", "nightly", "queue", Some("#8"));
        assert_eq!(queue(&d), [push.clone(), nightly.clone()]);
        until("the label forgotten", || {
            d.0.lock().records[&2].request.label.is_none()
        })
        .await;
        let mut whys: Vec<String> = d.skipped().into_iter().map(|s| s.why).collect();
        whys.sort();
        assert_eq!(
            whys,
            [
                "label bana on #10: not in daemon.branches",
                "label bana on #9: from a fork",
                "label bana:weekly on #11: tier: one of quick, nightly",
            ]
        );
        // Said once, and only what changed since is asked for after the first.
        let listings = || p.read("gh-labels.log").matches("/issues?").count();
        let n = listings();
        poll(&d).await;
        until("another listing", || listings() > n).await;
        assert_eq!(d.skipped().len(), 3);
        let log = p.read("gh-labels.log");
        let lists: Vec<&str> = log.lines().filter(|l| l.contains("/issues?")).collect();
        assert!(!lists[0].contains("since="), "{lists:?}");
        assert!(lists.last().unwrap().contains("&since=20"), "{lists:?}");

        // GitHub keeps the label on, and the daemon dies: its build is there
        // after the restart, once, and the label goes then.
        p.set("gh-labels-stay", true);
        let b = p.commit("pass", "b");
        p.push("other");
        p.label(12, "bana:nightly", "o/r", "other", &b);
        poll(&d).await;
        until("the label's error", || {
            d.summary().watcher.label_error.is_some()
        })
        .await;
        let e = d.summary().watcher.label_error.unwrap();
        assert!(e.contains("bana:nightly stays on #12"), "{e}");
        let line = [
            push,
            nightly,
            queued(3, "other", "quick", "push", None),
            queued(4, "other", "nightly", "queue", Some("#12")),
        ];
        assert_eq!(queue(&d), line);
        d.crash();
        p.set("gh-labels-stay", false);
        let d = start_with(s).await;
        until("the label to go", || !p.read("labels").contains("12 ")).await;
        until("the label forgotten", || {
            d.0.lock().records[&4].request.label.is_none()
        })
        .await;
        assert_eq!(queue(&d), line);
        assert_eq!(d.summary().watcher.label_error, None);
        d.set_paused(false);
        let r = finished(&d, 4).await;
        assert_eq!(
            (r.build.state, r.request.sha.as_str()),
            (BuildState::Success, b.as_str())
        );
        // Put on again, it builds again.
        p.label(12, "bana:nightly", "o/r", "other", &b);
        poll(&d).await;
        assert_eq!(finished(&d, 5).await.request.asked.as_deref(), Some("#12"));
        d.shutdown().await;

        // No label at all: GitHub is not asked.
        let n = p.read("gh-labels.log").lines().count();
        let d = start(&p, "daemon.label = none\n").await;
        poll(&d).await;
        poll(&d).await;
        assert_eq!(p.read("gh-labels.log").lines().count(), n);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_rerun_and_run_now() {
        let p = Project::new("cancel");
        let d = start(&p, "").await;
        p.set("hold", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("build 1 to start", || !p.read("pid.1").is_empty()).await;

        // Run now goes to the front of the queue; a queued build is just removed.
        assert!(
            d.run_now("main", "weekly", None).is_err() && d.run_now("nope", "quick", None).is_err()
        );
        let m = d.run_now("main", "nightly", None).unwrap();
        assert_eq!(
            d.summary()
                .queue
                .iter()
                .map(|q| (q.id, q.trigger.as_str()))
                .collect::<Vec<_>>(),
            [(m, "manual")]
        );
        d.cancel(m, "cancelled from the page").unwrap();
        assert!(d.summary().queue.is_empty() && !p.dir.join(format!("builds/{m}")).exists());

        // The running build: the mark in its log, SIGINT to act, and an error.
        d.cancel(1, "cancelled from the page").unwrap();
        let r = finished(&d, 1).await;
        assert_eq!(
            (r.build.state, r.build.reason.as_deref()),
            (BuildState::Error, Some("cancelled from the page"))
        );
        let log = std::fs::read_to_string(p.dir.join("builds/1/act.jsonl")).unwrap();
        assert!(
            log.contains(&actlog::cancel_mark("cancelled from the page")),
            "{log}"
        );
        assert!(
            log.contains(r#"{"bana":"stderr","msg":"bana: interrupted"}"#)
                || log.contains("bana: interrupted"),
            "{log}"
        );
        assert!(d.cancel(1, "again").is_err());
        posted(&d).await;
        let last = p.posts().pop().unwrap();
        assert_eq!(
            (
                last.context.as_str(),
                last.state.as_str(),
                last.description.as_str()
            ),
            ("bana", "error", "cancelled from the page")
        );
        assert!(!p.lock().exists());

        // A re-run: the same commit, tier and before, and it runs.
        p.set("hold", false);
        let n = d.rerun(1).unwrap();
        let r = finished(&d, n).await;
        assert_eq!(
            (r.build.state, r.request.trigger),
            (BuildState::Success, Trigger::Rerun)
        );
        assert_eq!(
            (r.request.sha.as_str(), r.request.tier.as_str()),
            (a.as_str(), "quick")
        );
        assert_eq!(r.request.before, Some(watch::zeros(&a)));

        // Run now at another tier posts under its own contexts.
        let m = d.run_now("refs/heads/main", "nightly", None).unwrap();
        let r = finished(&d, m).await;
        assert_eq!(
            (r.build.state, r.request.trigger),
            (BuildState::Success, Trigger::Manual)
        );
        assert_eq!(
            r.request.before,
            Some(watch::zeros(&a)),
            "main is green at a"
        );
        posted(&d).await;
        let posts: Vec<Post> = p
            .posts()
            .into_iter()
            .filter(|x| x.context.starts_with("bana nightly"))
            .collect();
        assert_eq!(posts[0].description, "running on t (nightly)");
        assert_eq!(
            (
                posts.last().unwrap().context.as_str(),
                posts.last().unwrap().state.as_str()
            ),
            ("bana nightly", "success")
        );
        assert_eq!(p.read(&format!("argv.{m}")).lines().next(), Some("nightly"));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn statuses_wait_for_gh_and_go_out_once() {
        let p = Project::new("gh");
        p.set("gh-down", true);
        let d = start(&p, "").await;
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        finished(&d, 1).await;
        until("the poster to give up", || {
            d.summary().watcher.post_error.is_some()
        })
        .await;
        assert!(p.posts().is_empty());
        assert_eq!(
            d.summary().watcher.unposted,
            3,
            "bana, bana/plan, bana/rust"
        );
        assert!(actlog::tray_view(&[d.summary()], &[])
            .title
            .ends_with("!gh"));

        // GitHub is back, but refuses a loopback link: the statuses go without one.
        p.set("gh-down", false);
        p.set("gh-no-url", true);
        d.poll_now();
        posted(&d).await;
        let posts = p.posts();
        let mut contexts: Vec<&str> = posts.iter().map(|x| x.context.as_str()).collect();
        contexts.sort();
        assert_eq!(
            contexts,
            ["bana", "bana/plan", "bana/rust"],
            "each once: {posts:?}"
        );
        assert!(
            posts
                .iter()
                .all(|x| x.state == "success" && x.url.is_none()),
            "{posts:?}"
        );
        assert_eq!(
            posts.last().unwrap().context,
            "bana",
            "the build's own status last"
        );
        assert!(d.summary().watcher.post_error.is_none());
        let state: State =
            serde_json::from_slice(&std::fs::read(p.dir.join("state.json")).unwrap()).unwrap();
        assert!(!state.target_url_ok);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_head_git_could_not_read_is_read_again() {
        let p = Project::new("flaky");
        let d = start(&p, "").await;
        let old = d.heads()["refs/heads/main"].clone();
        p.set("git-log-fails", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.heads()["refs/heads/main"], old, "not recorded as seen");
        assert!(d.summary().queue.is_empty() && d.skipped().is_empty());
        p.set("git-log-fails", false);
        poll(&d).await;
        let r = finished(&d, 1).await;
        assert_eq!(
            (r.build.state, r.request.sha.as_str()),
            (BuildState::Success, a.as_str())
        );
        assert_eq!(d.heads()["refs/heads/main"], a);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_climbs_the_ladder_and_the_sweep_takes_what_is_left() {
        let p = Project::new("ladder");
        let cache = p.dir.join("act-cache");
        for d in ["0123456789abcdef/hostexecutor", "actions-checkout@v4"] {
            std::fs::create_dir_all(cache.join(d)).unwrap();
        }
        std::fs::write(p.ctl.join("containers"), "c0ffee act-ci-yml-rust-5d1e\n").unwrap();
        let d = start(&p, "").await;

        // A build that ends on its own: its workspaces go, Docker is left alone.
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        assert!(!cache.join("0123456789abcdef").exists());
        assert!(cache.join("actions-checkout@v4").exists());
        assert_eq!(p.read("docker.log"), "", "no sweep after a normal end");

        // act takes a second SIGINT to stop, and left two sleeps that are not
        // its children: gone with their marker, and the containers swept.
        p.set("hold", true);
        std::fs::write(p.ctl.join("mode"), "stubborn orphans").unwrap();
        let b = p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        until("build 2 and its orphans", || !p.read("pid.2").is_empty()).await;
        let orphans = [p.read("orphan-setsid.2"), p.read("orphan-nohup.2")];
        assert!(orphans.iter().all(|o| !gone(o)), "{orphans:?}");
        // Each carries the marker (once the sleeps are through their execs).
        let want: Vec<u32> = [&p.read("pid.2"), &orphans[0], &orphans[1]]
            .iter()
            .map(|x| x.trim().parse().unwrap())
            .collect();
        let mut found = Vec::new();
        for _ in 0..100 {
            found = marked(&p, 2).await;
            if want.iter().all(|x| found.contains(x)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(want.iter().all(|x| found.contains(x)), "{want:?} {found:?}");
        std::fs::create_dir_all(cache.join("fedcba9876543210")).unwrap();
        d.cancel(2, "cancelled from the page").unwrap();
        let r = finished(&d, 2).await;
        assert_eq!(
            (r.build.state, r.build.reason.as_deref()),
            (BuildState::Error, Some("cancelled from the page"))
        );
        let log = std::fs::read_to_string(p.dir.join("builds/2/act.jsonl")).unwrap();
        assert!(
            log.contains("bana: SIGINT 1") && log.contains("bana: SIGINT 2"),
            "{log}"
        );
        assert!(orphans.iter().all(|o| gone(o)), "{orphans:?}");
        assert!(marked(&p, 2).await.is_empty());
        let docker = p.read("docker.log");
        assert!(docker.contains(&format!("ps -a --filter label=xyz.tjrb.bana={}", p.prefix)));
        assert!(docker.contains("rm -f c0ffee\n"), "{docker}");
        assert!(
            docker.contains("volume rm -f act-ci-yml-rust-5d1e act-ci-yml-rust-5d1e-env\n"),
            "{docker}"
        );
        assert!(!cache.join("fedcba9876543210").exists());
        assert!(!p.lock().exists() && !p.dir.join("builds/2/secrets").exists());

        // act ignores SIGINT altogether: its whole tree is killed.
        std::fs::write(p.ctl.join("mode"), "deaf orphans").unwrap();
        std::fs::remove_file(p.ctl.join("docker.log")).unwrap();
        let c = p.commit("pass", "c");
        p.push("main");
        poll(&d).await;
        until("build 3", || !p.read("orphan-nohup.3").is_empty()).await;
        until("build 3", || !p.read("pid.3").is_empty()).await;
        let bana = p.read("pid.3");
        d.cancel(3, "cancelled from the menu bar").unwrap();
        let r = finished(&d, 3).await;
        assert_eq!(
            (r.build.state, r.build.reason.as_deref()),
            (BuildState::Error, Some("cancelled from the menu bar"))
        );
        assert!(gone(&bana) && gone(&p.read("orphan-setsid.3")) && gone(&p.read("orphan-nohup.3")));
        assert!(marked(&p, 3).await.is_empty());
        assert!(p.read("docker.log").contains("rm -f c0ffee\n"));
        posted(&d).await;
        let last = |sha: &str| {
            p.posts()
                .into_iter()
                .rev()
                .find(|x| x.context == "bana" && x.sha == sha)
                .map(|x| (x.state, x.description))
        };
        assert_eq!(
            last(&b),
            Some(("error".into(), "cancelled from the page".into()))
        );
        assert_eq!(
            last(&c),
            Some(("error".into(), "cancelled from the menu bar".into()))
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_that_runs_too_long_times_out() {
        let p = Project::new("timeout");
        let d = start(&p, "daemon.timeout = 1s\n").await;
        p.set("hold", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        let r = finished(&d, 1).await;
        assert_eq!(
            (r.build.state, r.build.reason.as_deref()),
            (BuildState::Error, Some("timed out after 1s"))
        );
        let started = r.build.started_at.unwrap();
        assert!(r.build.ended_at.unwrap() - started >= 1);
        posted(&d).await;
        let last = p.posts().pop().unwrap();
        assert_eq!(
            (last.sha, last.context, last.state, last.description),
            (
                a,
                "bana".into(),
                "error".into(),
                "timed out after 1s".into()
            )
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_cut_short_by_a_restart_runs_again_once() {
        let p = Project::new("restart");
        let mut s = p.settings("");
        // A cancel from the page would wait long; a stop does not.
        s.ladder = [Duration::from_secs(60); 2];
        let d = start_with(s.clone()).await;
        p.set("hold", true);
        std::fs::write(p.ctl.join("mode"), "deaf").unwrap();
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("build 1", || !p.read("pid.1").is_empty()).await;

        // The daemon stops: act is killed, and the build is left for the next start.
        d.shutdown().await;
        assert!(gone(&p.read("pid.1")) && !p.lock().exists());
        let on_disk: Record =
            serde_json::from_slice(&std::fs::read(p.dir.join("builds/1/build.json")).unwrap())
                .unwrap();
        assert_eq!(on_disk.build.state, BuildState::Running);
        assert_eq!(on_disk.build.cancel_requested.as_deref(), Some(INTERRUPTED));
        assert!(
            p.posts().iter().all(|x| x.state == "pending"),
            "no final post"
        );

        // The next start runs it again, once, at the front: attempt 2.
        let d = start_with(s.clone()).await;
        until("build 2", || !p.read("pid.2").is_empty()).await;
        let (one, two) = {
            let inner = d.0.lock();
            (inner.records[&1].clone(), inner.records[&2].clone())
        };
        assert_eq!(
            (one.build.state, one.build.reason.as_deref()),
            (BuildState::Error, Some(INTERRUPTED))
        );
        assert_eq!(
            (
                two.request.trigger,
                two.request.attempt,
                two.request.sha.as_str()
            ),
            (Trigger::Retry, 2, a.as_str())
        );
        assert_eq!(two.request.before, one.request.before);
        assert!(one.request.before.is_some());

        // Killed (-9) while its retry runs: act lives on, holding the lock.
        let act = p.read("pid.2");
        until("act's pid in the lock", || {
            std::fs::read_to_string(p.lock().join("owner")).is_ok_and(|o| o.starts_with(&act))
        })
        .await;
        d.crash();
        assert!(!gone(&act));
        // The next start kills that act, and, a second time interrupted, the build
        // ends in error: posted, not run again.
        let d = start_with(s.clone()).await;
        assert!(gone(&act), "the orphaned act is killed");
        assert!(marked(&p, 2).await.is_empty() && !p.lock().exists());
        let two = d.0.lock().records[&2].clone();
        assert_eq!(
            (two.build.state, two.build.reason.as_deref()),
            (BuildState::Error, Some(INTERRUPTED))
        );
        let md = std::fs::read_to_string(p.dir.join("builds/2/report.md")).unwrap();
        assert!(
            md.starts_with("# CI report: "),
            "its report, when it ended: {md}"
        );
        assert!(d.summary().queue.is_empty() && d.0.lock().records.len() == 2);
        posted(&d).await;
        let errors: Vec<Post> = p
            .posts()
            .into_iter()
            .filter(|x| x.context == "bana" && x.state != "pending")
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(
            (
                errors[0].sha.as_str(),
                errors[0].state.as_str(),
                errors[0].description.as_str()
            ),
            (a.as_str(), "error", INTERRUPTED)
        );

        // A cancel that was asked for before the crash is a cancel.
        let b = p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        until("build 3", || !p.read("pid.3").is_empty()).await;
        d.cancel(3, "cancelled from the page").unwrap();
        until("the cancel on disk", || {
            std::fs::read_to_string(p.dir.join("builds/3/build.json"))
                .is_ok_and(|j| j.contains("\"cancel_requested\": \"cancelled from the page\""))
        })
        .await;
        let act = p.read("pid.3");
        d.crash();
        let d = start_with(s).await;
        assert!(gone(&act));
        let three = d.0.lock().records[&3].clone();
        assert_eq!(
            (three.build.state, three.build.reason.as_deref()),
            (BuildState::Error, Some("cancelled from the page"))
        );
        assert!(d.summary().queue.is_empty() && d.0.lock().records.len() == 3);
        posted(&d).await;
        let last = p.posts().pop().unwrap();
        assert_eq!(
            (last.sha, last.context, last.state, last.description),
            (
                b,
                "bana".into(),
                "error".into(),
                "cancelled from the page".into()
            )
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_build_at_the_push_tier_moves_green() {
        let p = Project::new("green-tier");
        let d = start(&p, "").await;
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&a));
        // b's push build waits; a nightly of b, asked for by hand, passes.
        d.set_paused(true);
        p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.clear_queue(), 1);
        let id = d.run_now("main", "nightly", None).unwrap();
        d.set_paused(false);
        assert_eq!(finished(&d, id).await.build.state, BuildState::Success);
        // It says nothing of b's quick jobs: the next push still diffs from a.
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&a));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_job_build_of_a_tag_takes_over_no_release() {
        let p = Project::new("one-job-tag");
        let d = start(&p, "daemon.tags = v*\n").await;
        p.set("hold", true);
        p.commit("pass", "a");
        p.push("main");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").expect("the tag is queued");
        assert_eq!(rel(&d, "v0.1.0").expect("its release").build, id);
        let tier = d.0.settings.rules.tag_tier.clone();
        let one = d.run_now("v0.1.0", &tier, Some("plan")).unwrap();
        assert_ne!(one, id);
        assert_eq!(
            rel(&d, "v0.1.0").unwrap().build,
            id,
            "still the tag's own build"
        );
        p.set("hold", false);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_job_build_posts_its_jobs_but_moves_no_green_nor_counts_as_built() {
        let p = Project::new("one-job");
        let d = start(&p, "").await;
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        posted(&d).await;
        // b's push build waits; one job of b, asked for by hand, passes.
        d.set_paused(true);
        let b = p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.clear_queue(), 1);
        assert!(d.run_now("main", "quick", Some("plan")).is_ok());
        let id = d.summary().queue[0].id;
        d.set_paused(false);
        let r = finished(&d, id).await;
        assert_eq!(r.build.state, BuildState::Success);
        assert_eq!(r.request.job.as_deref(), Some("plan"));
        let argv: Vec<String> = p
            .read(&format!("argv.{id}"))
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(argv[..3], ["quick", "-j", "plan"], "{argv:?}");
        assert!(
            !argv.iter().any(|a| a == "--action-offline-mode"),
            "{argv:?}"
        );
        // Green stays at a, and b is not built at quick: its push build is still to come.
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&a));
        assert!(!built(&d.0.lock().records).contains(&b, "quick"));
        // It posts its job's status, not the build's.
        posted(&d).await;
        let of_b: Vec<String> = p
            .posts()
            .into_iter()
            .filter(|x| x.sha == b)
            .map(|x| x.context)
            .collect();
        assert!(of_b.iter().any(|c| c == "bana/plan"), "{of_b:?}");
        assert!(!of_b.iter().any(|c| c == "bana"), "{of_b:?}");
        let view = d.builds(None, 10).into_iter().find(|v| v.id == id).unwrap();
        assert_eq!(view.job.as_deref(), Some("plan"));
        assert!(
            view.description.contains(" · job plan only ("),
            "{}",
            view.description
        );
        // Nor is it a release's: a's build is the newest that can be.
        let e = d.make_release("v0.1.0", Some(id)).await.unwrap_err();
        let why = format!("build #{id} ran one job: a release needs every job of the workflow");
        assert_eq!(e.to_string(), why);
        let v = d.make_release("v0.1.0", None).await.unwrap();
        assert_eq!((&v["build"], &v["sha"]), (&json!(1), &json!(a)));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_rerun_keeps_its_job() {
        let p = Project::new("one-job-rerun");
        let d = start(&p, "").await;
        let one = d.run_now("main", "quick", Some("plan")).unwrap();
        assert_eq!(finished(&d, one).await.build.state, BuildState::Success);
        p.set("hold", true);
        let n = d.rerun(one).unwrap();
        // Queued, and running, it says its job.
        let q = d.summary().queue.into_iter().find(|q| q.id == n);
        assert!(
            q.is_none_or(|q| q.job.as_deref() == Some("plan")),
            "queued: its job"
        );
        until("the re-run to start", || {
            !p.read(&format!("pid.{n}")).is_empty()
        })
        .await;
        let running = d.summary().running.expect("the re-run runs");
        assert_eq!((running.id, running.job.as_deref()), (n, Some("plan")));
        p.set("hold", false);
        let r = finished(&d, n).await;
        assert_eq!(
            (r.request.trigger, r.request.job.as_deref(), r.build.state),
            (Trigger::Rerun, Some("plan"), BuildState::Success)
        );
        let argv = p.read(&format!("argv.{n}"));
        assert!(argv.starts_with("quick\n-j\nplan\n"), "{argv}");
        // A whole build's re-run stays whole.
        let whole = d.run_now("main", "quick", None).unwrap();
        finished(&d, whole).await;
        let again = d.rerun(whole).unwrap();
        let r = finished(&d, again).await;
        assert_eq!(r.request.job, None);
        assert!(!p.read(&format!("argv.{again}")).contains("\n-j\n"));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_passing_one_job_build_keeps_the_full_failures_fix_offer() {
        let p = Project::new("one-job-fix");
        let d = start(&p, "").await;
        p.commit("fail", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Failure);
        assert_eq!(d.summary().failed, Some(1));
        // b's push build waits; one job of b passes.
        d.set_paused(true);
        p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.clear_queue(), 1);
        let one = d.run_now("main", "quick", Some("plan")).unwrap();
        assert_eq!(finished(&d, one).await.build.state, BuildState::Success);
        let s = d.summary();
        assert_eq!(s.failed, Some(1), "still offered to fix");
        assert_eq!(s.last.map(|l| l.id), Some(1), "the last whole build");
        // A one-job build that fails is not offered either: it says nothing of the rest.
        p.commit("fail", "c");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.clear_queue(), 1);
        let bad = d.run_now("main", "quick", Some("lint")).unwrap();
        assert_eq!(finished(&d, bad).await.build.state, BuildState::Failure);
        assert_eq!(d.summary().failed, Some(1));
        // A whole build that passes still clears it.
        p.commit("pass", "d");
        p.push("main");
        d.set_paused(false);
        let whole = d.0.lock().state.next_id;
        poll(&d).await;
        let r = finished(&d, whole).await;
        assert_eq!(
            (r.request.trigger, r.build.state),
            (Trigger::Push, BuildState::Success)
        );
        assert_eq!(d.summary().failed, None);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_job_builds_artifacts_are_removed() {
        let p = Project::new("one-job-files");
        let d = start(&p, "").await;
        // A commit whose jobs upload files; its push build waits.
        d.set_paused(true);
        p.commit("files", "packages");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.clear_queue(), 1);
        let one = d.run_now("main", "quick", Some("package")).unwrap();
        let rec = finished(&d, one).await;
        assert_eq!((rec.build.state, rec.dist), (BuildState::Success, None));
        let dir = p.dir.join(format!("builds/{one}"));
        assert!(!dir.join("artifacts").exists(), "never collected: removed");
        assert!(!dir.join("dist").exists());
        assert!(!p.flag(&format!("installer.{one}")).exists());
        // The same commit's whole build collects them into dist/.
        let whole = d.run_now("main", "quick", None).unwrap();
        let rec = finished(&d, whole).await;
        assert_eq!(rec.build.state, BuildState::Success);
        let dist = rec.dist.expect("collected");
        assert!(dist.problem.is_none() && !dist.files.is_empty(), "{dist:?}");
        assert!(p.flag(&format!("installer.{whole}")).exists());
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_job_build_of_a_split_project_passes_its_job() {
        let p = Project::new("one-job-split");
        let d = start(
            &p,
            "split.repo = o/r-releases\nsplit.ci = github\nsplit.logs = private\nsplit.key = 77\n\
             split.workflow = 0123456789abcdef0123456789abcdef01234567\nrelease.repo = o/r-releases\n",
        )
        .await;
        let a = p.commit("pass", "on GitHub");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        posted(&d).await;
        let before = p.posts().len();
        let one = d.run_now("main", "quick", Some("rust")).unwrap();
        let rec = finished(&d, one).await;
        assert_eq!(rec.build.state, BuildState::Success);
        assert_eq!(
            rec.remote.as_ref().map(|r| r.repo.as_str()),
            Some("o/r-releases")
        );
        // bana ci gets -j, and the split's environment: lib/split.sh dispatches it as job=rust.
        let argv = p.read(&format!("argv.{one}"));
        assert!(argv.starts_with("quick\n-j\nrust\n"), "{argv}");
        let env = p.read(&format!("env.{one}"));
        for want in [
            "BANA_SPLIT_REPO=o/r-releases\n".to_string(),
            "BANA_SPLIT_PRIVATE=o/r\n".into(),
            format!("BANA_SPLIT_SHA={a}\n"),
            "BANA_SPLIT_REF=refs/heads/main\n".into(),
        ] {
            assert!(env.contains(&want), "{want}: {env}");
        }
        // Its comment says so; its statuses are its jobs', not the build's.
        let body = std::fs::read_to_string(p.dir.join(format!("builds/{one}/comment.md"))).unwrap();
        assert!(
            body.contains(&format!(
                "Build #{one} of main at `{}`, job rust only, built on",
                &a[..10]
            )),
            "{body}"
        );
        posted(&d).await;
        let mine: Vec<(String, String)> = p.posts()[before..]
            .iter()
            .map(|x| (x.context.clone(), x.state.clone()))
            .collect();
        assert!(
            mine.contains(&("bana/rust".into(), "success".into())),
            "{mine:?}"
        );
        assert!(!mine.iter().any(|(c, _)| c == "bana"), "{mine:?}");
        d.shutdown().await;
        p.remove();
    }

    #[test]
    fn the_remote_comment_names_the_job() {
        let remote = actlog::Remote {
            repo: "o/p".into(),
            run: Some(9),
            url: Some("https://github.com/o/p/actions/runs/9".into()),
        };
        let mut rec = Record {
            request: Request {
                id: 4,
                git_ref: "refs/heads/main".into(),
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                job: Some("rust".into()),
                ..Request::default()
            },
            ..Record::default()
        };
        rec.build.state = BuildState::Success;
        let body = remote_comment(&remote, &rec, "# CI report: o/r\n", "mbp");
        assert!(
            body.starts_with(
                "### bana: remote run 9 in public repo o/p, passed\n\nBuild #4 of main at `0123456789`, \
                 job rust only, built on GitHub's machines from o/p ([run 9](https://github.com/o/p/actions/runs/9)), \
                 dispatched by bana on mbp.\n\n"
            ),
            "{body}"
        );
        // A whole build's names none; a round's job is no one-job build.
        rec.request.job = None;
        let whole = remote_comment(&remote, &rec, "", "mbp");
        assert!(whole.contains("at `0123456789`, built on"), "{whole}");
        rec.request.job = Some("rust".into());
        rec.request.fix = Some("abc1234".into());
        assert!(!remote_comment(&remote, &rec, "", "mbp").contains("job rust"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ids_are_never_given_twice_after_a_crash() {
        let p = Project::new("ids");
        let s = p.settings("");
        let d = start_with(s.clone()).await;
        d.set_paused(true);
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.summary().queue.len(), 1);
        d.crash();
        // As if it died between build 1's build.json and state.json.
        let file = p.dir.join("state.json");
        let mut state: State = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        (state.queue, state.next_id) = (vec![], 1);
        write_json(&file, &state).unwrap();
        let d = start_with(s).await;
        assert_eq!(d.summary().queue.len(), 1, "build 1 is queued again");
        let b = p.commit("pass", "b");
        p.push("other");
        poll(&d).await;
        let queue: Vec<u64> = d.summary().queue.iter().map(|q| q.id).collect();
        assert_eq!(queue, [1, 2]);
        assert_eq!(d.0.lock().records[&2].request.sha, b);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_retry_that_never_reaches_a_job_ends_that_jobs_pending() {
        let p = Project::new("retry-pending");
        let s = p.settings("");
        let d = start_with(s.clone()).await;
        // Build 1's first job starts (its pending is posted), then the daemon stops.
        p.set("stall", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("plan's pending", || {
            d.0.lock()
                .records
                .get(&1)
                .is_some_and(|r| r.statuses.contains_key("bana/plan"))
        })
        .await;
        posted(&d).await;
        d.shutdown().await;
        p.set("stall", false);
        // Its retry cannot start: plan never runs in it.
        p.set("git-log-fails", true);
        let d = start_with(s).await;
        let two = finished(&d, 2).await;
        assert_eq!(
            (two.request.trigger, two.build.state),
            (Trigger::Retry, BuildState::Error)
        );
        posted(&d).await;
        let last = |context: &str| {
            p.posts()
                .into_iter()
                .rfind(|x| x.sha == a && x.context == context)
        };
        assert_eq!(last("bana").map(|x| x.state), Some("error".into()));
        let plan = last("bana/plan").unwrap();
        assert_eq!(
            (plan.state.as_str(), plan.description.as_str()),
            ("error", INTERRUPTED),
            "no pending is left"
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_during_a_cancel_takes_the_short_ladder() {
        let p = Project::new("stop");
        let mut s = p.settings("");
        s.ladder = [Duration::from_secs(60); 2];
        let d = start_with(s.clone()).await;
        p.set("hold", true);
        std::fs::write(p.ctl.join("mode"), "deaf").unwrap();
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        until("build 1", || !p.read("pid.1").is_empty()).await;
        d.cancel(1, "cancelled from the page").unwrap();
        until("the first SIGINT", || {
            std::fs::read_to_string(p.dir.join("builds/1/act.jsonl"))
                .is_ok_and(|l| l.contains("SIGINT ignored"))
        })
        .await;
        let t = Instant::now();
        d.shutdown().await;
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(gone(&p.read("pid.1")) && !p.lock().exists());
        // The cancel stands at the next start.
        let d = start_with(s).await;
        let r = d.0.lock().records[&1].clone();
        assert_eq!(
            (r.build.state, r.build.reason.as_deref()),
            (BuildState::Error, Some("cancelled from the page"))
        );
        assert!(d.summary().queue.is_empty());
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_lost_or_left_pending_across_restarts() {
        let p = Project::new("lost");
        let s = p.settings("");
        let d = start_with(s.clone()).await;
        // One daemon per directory: a second one would kill the first one's act.
        let e = Daemon::start(s.clone()).await.err().unwrap();
        assert!(e.contains("another bana daemon"), "{e}");

        // Build 1 was taken off the queue to start, and the daemon died during
        // its checkout: the next start queues it again.
        d.set_paused(true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(d.summary().queue.len(), 1);
        d.crash();
        let file = p.dir.join("state.json");
        let mut state: State = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        state.queue = vec![];
        write_json(&file, &state).unwrap();
        std::fs::remove_file(p.dir.join("daemon/paused")).unwrap();
        // GitHub refuses build 1's statuses for good; the ones after still go.
        std::fs::write(p.ctl.join("gh-422"), &a).unwrap();
        let d = start_with(s.clone()).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);

        // A line longer than a log page is left out; the log goes on after it.
        let log = p.dir.join("builds/1/act.jsonl");
        let size = std::fs::metadata(&log).unwrap().len();
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "{}", actlog::log_line(&"x".repeat(300_000))).unwrap();
        writeln!(f, "{}", actlog::log_line("after the long line")).unwrap();
        let page = d.log(1, None, size).unwrap();
        assert!(page.lines[0].msg.contains("left out"), "{page:?}");
        let page = d.log(1, None, page.next).unwrap();
        let msgs: Vec<&str> = page.lines.iter().map(|l| l.msg.as_str()).collect();
        assert_eq!(msgs, ["after the long line"]);

        // Build 2 is cut short by a stop while paused: its retry waits, and is
        // cleared. Build 2 then says it was interrupted, not pending.
        p.set("hold", true);
        let b = p.commit("pass", "b");
        p.push("main");
        poll(&d).await;
        until("build 2", || !p.read("pid.2").is_empty()).await;
        d.set_paused(true);
        d.shutdown().await;
        p.set("hold", false);
        let d = start_with(s).await;
        assert_eq!(d.summary().queue.len(), 1);
        posted(&d).await;
        assert!(p
            .posts()
            .iter()
            .filter(|x| x.sha == b)
            .all(|x| x.state == "pending"));
        assert_eq!(d.clear_queue(), 1);
        posted(&d).await;
        let last = p.posts().pop().unwrap();
        assert_eq!(
            (last.sha, last.context, last.state, last.description),
            (b, "bana".into(), "error".into(), INTERRUPTED.into())
        );
        assert!(p.posts().iter().all(|x| x.sha != a));
        let one = d.0.lock().records[&1].clone();
        assert!(
            one.statuses
                .values()
                .all(|q| q.posted && q.error.as_ref().is_some_and(|e| e.contains("422"))),
            "{:?}",
            one.statuses
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fix_with_claude_makes_a_worktree_at_the_failing_commit() {
        let p = Project::new("fix");
        let work = p.checkout();
        let extra = format!("checkout = {}\nbana_commit = b1df450\n", work.display());
        let d = start(&p, &extra).await;
        p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        assert_eq!(d.summary().failed, None);
        let c = p.commit("fail", "c");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 2).await.build.state, BuildState::Failure);
        assert_eq!(d.summary().failed, Some(2));
        assert_eq!(
            actlog::project_view(&d.summary()).fix_line.as_deref(),
            Some("Fix #2 with Claude…")
        );
        // The owner goes on working: the fix is at the failing commit anyway.
        let later = p.commit("pass", "later, not pushed");

        let made = d.fix(2).await.unwrap();
        let sha7 = &c[..7];
        let wt = std::fs::canonicalize(p.dir.join("fix").join(sha7)).unwrap();
        assert_eq!(
            (made.fix.as_str(), made.branch.clone(), made.reused),
            (sha7, format!("bana/fix-{sha7}"), false)
        );
        assert_eq!(Path::new(&made.worktree), wt);
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), c);
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            format!("refs/heads/bana/fix-{sha7}")
        );
        let local = std::fs::read_to_string(wt.join(".claude/settings.local.json")).unwrap();
        assert!(local.contains("Bash(git push:*)"), "{local}");
        assert_eq!(git(&wt, &["status", "--porcelain"]), "");
        assert_eq!(
            git(work, &["rev-parse", "HEAD"]),
            later,
            "the checkout stays"
        );
        assert_eq!(git(work, &["symbolic-ref", "HEAD"]), "refs/heads/main");
        let state = Path::new(&made.dir);
        let prompt = std::fs::read_to_string(state.join("prompt.txt")).unwrap();
        assert!(prompt.contains("lint › cargo clippy"), "{prompt}");
        assert!(made.link.starts_with("claude-cli://open?cwd="), "{made:?}");
        let brief = std::fs::read_to_string(state.join("brief.md")).unwrap();
        assert!(
            brief.contains("daemon build 2") && brief.contains("b1df450"),
            "{brief}"
        );

        // Round 0, the recheck: the failed job again at the failing commit.
        let r0 = finished(&d, 3).await;
        let q = &r0.request;
        assert_eq!(
            (q.trigger, q.fix.as_deref(), q.job.as_deref(), q.round),
            (Trigger::Fix, Some(sha7), Some("lint"), Some(0))
        );
        assert_eq!(
            (q.sha.as_str(), r0.build.state),
            (c.as_str(), BuildState::Failure)
        );
        let rs = d.rounds(sha7);
        assert_eq!(
            (
                &rs["rounds"][0]["n"],
                &rs["rounds"][0]["state"],
                &rs["left"]
            ),
            (&json!(0), &json!("failure"), &json!(5))
        );
        assert_eq!(d.summary().failed, Some(2), "a round is no build of main");

        // A second click goes on with it.
        let again = d.fix(2).await.unwrap();
        assert_eq!(
            (again.fix.as_str(), again.worktree.as_str(), again.reused),
            (sha7, made.worktree.as_str(), true)
        );
        assert_eq!(d.0.lock().records.len(), 3, "round 0 is not queued again");
        let fixes = d.fixes().await;
        assert_eq!(fixes.len(), 1);
        assert_eq!(
            (&fixes[0]["build"], &fixes[0]["jobs"]),
            (&json!(2), &json!(["lint"]))
        );
        assert_eq!(
            (
                &fixes[0]["state"],
                &fixes[0]["rounds"],
                &fixes[0]["recheck"]["n"]
            ),
            (
                &json!("open"),
                &json!({"limit": 5, "used": 0, "left": 5}),
                &json!(0)
            ),
            "round 0 failed again; nothing of Claude's ran yet"
        );
        let v = d.fix_state(&c).await.unwrap();
        assert_eq!(
            (&v["fix"], &v["ahead"], &v["link"]),
            (&json!(sha7), &json!(0), &json!(again.link))
        );
        assert!(again.link.contains("earlier%20failure"), "{again:?}");
        let brief = std::fs::read_to_string(state.join("brief.md")).unwrap();
        assert_eq!(v["brief"], json!(brief));

        // Builds that did not fail, and none at all.
        let e = d.fix(1).await.unwrap_err();
        assert_eq!(e, fix::Error::NotFailed("build 1 passed".into()));
        assert_eq!(
            d.fix(9).await.unwrap_err(),
            fix::Error::Missing("no build 9".into())
        );
        let other = if c.starts_with("ffff") {
            "0000"
        } else {
            "ffff"
        };
        assert!(matches!(
            d.fix_state(other).await,
            Err(fix::Error::Missing(_))
        ));
        p.commit("syntax", "d");
        p.push("main");
        poll(&d).await;
        let r4 = finished(&d, 4).await;
        assert_eq!(r4.build.state, BuildState::Error);
        match d.fix(4).await {
            Err(fix::Error::NotFailed(why)) => {
                assert!(
                    why.starts_with("build 4 did not fail: could not start"),
                    "{why}"
                )
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            d.summary().failed,
            Some(2),
            "an error says nothing either way"
        );
        p.commit("pass", "e");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 5).await.build.state, BuildState::Success);
        assert_eq!(d.summary().failed, None, "a pass since");
        match d.fix(3).await {
            Err(fix::Error::NotFailed(why)) => assert!(why.contains("a round of fix"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(actlog::project_view(&d.summary()).fix_line, None);

        // A daemon installed before fixes names no checkout.
        let e = fix::Prepare::for_daemon(&p.settings(""), fix::Source::Build(2)).unwrap_err();
        assert!(e.to_string().contains("bana add in it again"), "{e}");
        d.shutdown().await;
        p.remove();
    }

    /// What run_jobs does: a snapshot of the worktree `wt` after it wrote
    /// `fixture` (without touching its index), pushed into src for fix `sha7`.
    pub(crate) fn snapshot(p: &Project, wt: &Path, sha7: &str, fixture: &str) -> String {
        std::fs::write(wt.join("fixture"), fixture).unwrap();
        git(wt, &["add", "-A"]);
        let tree = git(wt, &["write-tree"]);
        let snap = git(wt, &["commit-tree", &tree, "-p", "HEAD", "-m", "snapshot"]);
        git(wt, &["reset", "-q"]);
        let src = p.dir.join("src");
        let to = format!("{snap}:refs/bana/fix/{sha7}/{}", &snap[..7]);
        git(
            wt,
            &["push", "-q", "--no-verify", &src.to_string_lossy(), &to],
        );
        snap
    }

    /// A failed push build of main and its fix, whose round 0 is left to run.
    async fn failed_and_fixed(p: &Project, d: &Daemon) -> (String, fix::Prepared) {
        let a = p.commit("pass", "a");
        p.push("main");
        poll(d).await;
        assert_eq!(finished(d, 1).await.build.state, BuildState::Success);
        let c = p.commit("fail", "c");
        p.push("main");
        poll(d).await;
        assert_eq!(finished(d, 2).await.build.state, BuildState::Failure);
        assert_eq!(d.0.lock().state.green.get("refs/heads/main"), Some(&a));
        (c, d.fix(2).await.unwrap())
    }

    fn refused(r: Result<Value, RoundError>) -> (String, Option<u32>) {
        match r {
            Err(RoundError::Refused { why, running }) => (why, running),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_fixs_rounds_run_its_jobs_first_offline_and_post_nothing() {
        let p = Project::new("rounds");
        let extra = format!("checkout = {}\nfix.rounds = 2\n", p.checkout().display());
        let d = start(&p, &extra).await;
        // Every build uploads: a fix's round keeps nothing, a failed build all.
        p.set("artifacts", true);
        let (c, made) = failed_and_fixed(&p, &d).await;
        let sha7 = &c[..7];
        let wt = PathBuf::from(&made.worktree);
        let r0 = finished(&d, 3).await;
        assert_eq!(r0.request.round, Some(0));
        assert!(!p.dir.join("builds/3/artifacts").exists());
        assert!(p.dir.join("builds/2/artifacts/2").is_dir());
        // Build 1's log has no upload step for them: refused, and still green.
        let one = d.0.lock().records[&1].clone();
        assert_eq!(one.build.state, BuildState::Success);
        assert!(
            one.dist
                .and_then(|d| d.problem)
                .is_some_and(|p| p.contains("no upload-artifact step")),
            "{:?}",
            d.0.lock().records[&1].dist
        );
        p.set("artifacts", false);
        posted(&d).await;
        let posts = p.posts().len();

        // Round 0 ran lint alone, at the failing commit, with main's ref and
        // before, offline and without a token.
        let argv: Vec<String> = p.read("argv.3").lines().map(String::from).collect();
        assert_eq!(argv[..3], ["quick", "-j", "lint"], "{argv:?}");
        assert!(
            argv.iter().any(|a| a == "--action-offline-mode"),
            "{argv:?}"
        );
        assert_eq!(p.read("secrets.3").trim(), "GITHUB_TOKEN=");
        // act's settings come from the failing commit's bana.conf, not the
        // snapshot's (this project has none).
        assert_eq!(
            std::fs::read_to_string(p.dir.join("builds/3/round.conf")).unwrap(),
            ""
        );
        let event: Value = serde_json::from_str(&p.read("event.3")).unwrap();
        let before2 = d.0.lock().records[&2].request.before.clone().unwrap();
        assert_eq!(
            (&event["after"], &event["ref"], &event["before"]),
            (&json!(c), &json!("refs/heads/main"), &json!(before2))
        );
        let v = d.round(sha7, 0, Duration::ZERO).await.unwrap();
        assert_eq!(
            (&v["state"], &v["green"]),
            (&json!("failure"), &json!(false))
        );
        assert_eq!(v["failures"][0]["job"], "lint", "{v}");
        assert!(
            v["failures"][0]["step"]
                .as_str()
                .unwrap()
                .contains("cargo clippy"),
            "{v}"
        );

        // A snapshot that was not pushed, or that is not the fix's, is refused.
        let (why, _) = refused(d.ask_round(sha7, &"a".repeat(40), None, false).await);
        assert!(why.contains("is not a snapshot of fix"), "{why}");
        let bad = d.ask_round(sha7, "abc", None, false).await.unwrap_err();
        assert!(matches!(bad, RoundError::Bad(_)), "{bad:?}");
        let bad = d.ask_round(sha7, &c, Some(vec!["x;y".into()]), false).await;
        assert!(matches!(bad, Err(RoundError::Bad(_))), "{bad:?}");
        assert!(matches!(
            d.ask_round("0000000", &c, None, false).await,
            Err(RoundError::Missing(_))
        ));

        // Round 1 waits behind a running push build, then goes before a queued one.
        p.set("hold", true);
        let e = p.commit("pass", "e");
        p.push("other");
        poll(&d).await;
        until("build 4", || !p.read("pid.4").is_empty()).await;
        // Standards of Claude's own, which the round's report does not take.
        std::fs::create_dir_all(wt.join(".github")).unwrap();
        std::fs::write(wt.join(".github/bana.conf"), "report.claude = *\n").unwrap();
        let snap = snapshot(&p, &wt, sha7, "pass");
        let r1 = d.ask_round(sha7, &snap, None, false).await.unwrap();
        assert_eq!(
            (&r1["round"], &r1["reused"]),
            (&json!(1), &json!(false)),
            "{r1}"
        );
        assert_eq!(r1["builds"][0]["id"], 5);
        let (why, running) = refused(d.ask_round(sha7, &snap, None, true).await);
        assert_eq!(running, Some(1), "{why}");
        p.commit("pass", "f");
        p.push("third");
        poll(&d).await;
        let queue: Vec<u64> = d.summary().queue.iter().map(|q| q.id).collect();
        assert_eq!(queue, [5, 6]);
        assert_eq!(d.0.lock().running.as_ref().map(|r| r.id), Some(4));
        // The long poll waits, and ends with the round.
        let waiting = {
            let d = d.clone();
            let sha7 = sha7.to_string();
            tokio::spawn(async move { d.round(&sha7, 1, Duration::from_secs(30)).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!waiting.is_finished());
        p.set("hold", false);
        let v = waiting.await.unwrap().unwrap();
        assert_eq!(
            (&v["state"], &v["green"]),
            (&json!("success"), &json!(true)),
            "{v}"
        );
        assert_eq!((&v["sha"], &v["rounds_left"]), (&json!(snap), &json!(1)));
        assert_eq!(
            finished(&d, 4).await.build.state,
            BuildState::Success,
            "not cancelled"
        );
        assert_eq!(finished(&d, 5).await.request.round, Some(1));
        let md = d.ci_report(5).await.unwrap().unwrap().markdown;
        assert!(md.contains("\n| rust | ") && !md.contains("claude"), "{md}");
        assert_eq!(finished(&d, 6).await.build.state, BuildState::Success);

        // Rounds post nothing, count as built nowhere and move no green head.
        posted(&d).await;
        let shas: Vec<String> = p.posts()[posts..].iter().map(|x| x.sha.clone()).collect();
        assert!(!shas.contains(&snap) && !shas.contains(&c), "{shas:?}");
        assert!(shas.contains(&e));
        assert!(!built(&d.0.lock().records).contains(&snap, "quick"));
        let green = d.0.lock().state.green.clone();
        assert!(green.values().all(|g| *g != snap && *g != c), "{green:?}");
        assert_eq!(d.summary().last.map(|l| l.id), Some(6));
        assert!(d.rerun(5).is_err());

        // The same tree again gets its result back, unless repeat.
        let again = d.ask_round(sha7, &snap, None, false).await.unwrap();
        assert_eq!(
            (&again["round"], &again["reused"]),
            (&json!(1), &json!(true))
        );
        let tree = rounds::load(&rounds::path(&p.dir, sha7))
            .unwrap()
            .unwrap()
            .rounds[1]
            .tree
            .clone();
        let v = d.check_round(sha7, &tree, None, false).unwrap();
        assert_eq!((&v["round"], &v["reused"]), (&json!(1), &json!(true)));
        // Not for jobs that round never ran; asking queues nothing.
        let v = d.check_round(sha7, &tree, Some(vec!["web".into()]), false);
        assert_eq!(
            (
                &v.as_ref().unwrap()["round"],
                &v.as_ref().unwrap()["reused"]
            ),
            (&json!(2), &json!(false))
        );
        assert!(d.check_round(sha7, "abc", None, false).is_err());
        let r2 = d.ask_round(sha7, &snap, Some(vec!["lint".into(), "web".into()]), false);
        let r2 = r2.await.unwrap();
        assert_eq!(r2["round"], 2);
        let v = d.round(sha7, 2, Duration::from_secs(30)).await.unwrap();
        assert_eq!(
            (&v["state"], &v["jobs"]),
            (&json!("success"), &json!(["lint", "web"]))
        );
        assert_eq!(
            p.read("argv.8")[..].lines().take(3).collect::<Vec<_>>(),
            ["quick", "-j", "web"]
        );

        // Rounds run out, and the owner gives more; a pause holds pushes only.
        let other = snapshot(&p, &wt, sha7, "fail");
        let (why, running) = refused(d.ask_round(sha7, &other, None, false).await);
        assert!(
            why.starts_with("all 2 rounds of this fix are used"),
            "{why}"
        );
        assert_eq!(running, None);
        let more = d.more_rounds(sha7).unwrap();
        assert_eq!(
            (&more["limit"], &more["rounds_left"]),
            (&json!(4), &json!(2))
        );
        d.set_paused(true);
        p.commit("pass", "h");
        p.push("fourth");
        poll(&d).await;
        let push = *d.0.lock().records.keys().last().unwrap();
        let r3 = d.ask_round(sha7, &other, None, false).await.unwrap();
        let v = d.round(
            sha7,
            r3["round"].as_u64().unwrap() as u32,
            Duration::from_secs(30),
        );
        let v = v.await.unwrap();
        assert_eq!(v["state"], "failure", "{v}");
        assert_eq!(d.summary().queue[0].id, push, "the push waits");
        // The runner says why once it looks again, after the round's build.
        until("the push waits, paused", || {
            d.summary().queue[0].waiting.as_deref() == Some(PAUSED)
        })
        .await;
        d.set_paused(false);
        assert_eq!(finished(&d, push).await.build.state, BuildState::Success);
        assert_eq!(d.fix_state(sha7).await.unwrap()["rounds_left"], 1);
        let on_disk = rounds::load(&rounds::path(&p.dir, sha7)).unwrap().unwrap();
        assert_eq!(
            on_disk.rounds.iter().map(|r| r.n).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        // A registered fix with rounds already queues no round 0.
        let reg = d.register(sha7).await.unwrap();
        assert_eq!(reg["recheck"], Value::Null);
        d.shutdown().await;

        // With fix.token = gh, a round gets gh's token and fetches actions.
        let d = start(&p, &format!("{extra}fix.token = gh\n")).await;
        let n = d.ask_round(sha7, &other, None, true).await.unwrap();
        let id = n["builds"][0]["id"].as_u64().unwrap();
        finished(&d, id).await;
        assert_eq!(
            p.read(&format!("secrets.{id}")).trim(),
            "GITHUB_TOKEN=gho_fromgh"
        );
        assert!(!p
            .read(&format!("argv.{id}"))
            .contains("--action-offline-mode"));

        // A fix that goes takes its rounds along at the next prune.
        let dir = PathBuf::from(&made.dir);
        std::fs::remove_dir_all(&dir).unwrap();
        p.commit("pass", "g");
        p.push("main");
        poll(&d).await;
        let last = *d.0.lock().records.keys().last().unwrap();
        finished(&d, last).await;
        let left: Vec<u64> =
            d.0.lock()
                .records
                .values()
                .filter(|r| r.request.is_fix())
                .map(|r| r.request.id)
                .collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(!p.dir.join("builds/3").exists());
        // Its refs in src too: the base and each snapshot.
        until("the fix's refs to go", || {
            git(
                &p.dir.join("src"),
                &["for-each-ref", &format!("refs/bana/fix/{sha7}")],
            )
            .is_empty()
        })
        .await;
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_round_cut_short_by_a_crash_is_retried_and_its_long_poll_says_how() {
        let p = Project::new("round-crash");
        let extra = format!("checkout = {}\n", p.checkout().display());
        let s = p.settings(&extra);
        let d = start_with(s.clone()).await;
        p.set("hold", true);
        let a = p.commit("pass", "a");
        p.push("main");
        poll(&d).await;
        p.set("hold", false);
        finished(&d, 1).await;
        let c = p.commit("fail", "c");
        p.push("main");
        poll(&d).await;
        finished(&d, 2).await;
        let sha7 = &c[..7];
        p.set("hold", true);
        d.fix(2).await.unwrap();
        until("round 0", || !p.read("pid.3").is_empty()).await;
        d.crash();

        let d = start_with(s).await;
        until("the retry", || !p.read("pid.4").is_empty()).await;
        let four = d.0.lock().records[&4].request.clone();
        assert_eq!(
            (
                four.trigger,
                four.fix.as_deref(),
                four.job.as_deref(),
                four.round
            ),
            (Trigger::Retry, Some(sha7), Some("lint"), Some(0))
        );
        let waiting = {
            let d = d.clone();
            let sha7 = sha7.to_string();
            tokio::spawn(async move { d.round(&sha7, 0, Duration::from_secs(30)).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!waiting.is_finished(), "the round waits for its retry");
        p.set("hold", false);
        let v = waiting.await.unwrap().unwrap();
        assert_eq!(v["state"], "failure", "{v}");
        let builds: Vec<(u64, bool)> = v["builds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (b["id"].as_u64().unwrap(), b["last"].as_bool().unwrap()))
            .collect();
        assert_eq!(builds, [(3, false), (4, true)]);
        assert_eq!(v["builds"][0]["reason"], INTERRUPTED);
        assert!(v["failures"]
            .as_array()
            .is_some_and(|f| f.iter().all(|x| x["build"] == 4)));
        posted(&d).await;
        assert!(p.posts().iter().all(|x| x.sha == a || x.sha == c));
        assert!(
            p.posts()
                .iter()
                .filter(|x| x.sha == c)
                .all(|x| x.description != INTERRUPTED),
            "a round's retry posts nothing"
        );

        // A fix bana fix made in a terminal is registered: its round 0 is queued.
        std::fs::remove_file(rounds::path(&p.dir, sha7)).unwrap();
        let reg = d.register(sha7).await.unwrap();
        assert_eq!(reg["recheck"], 0, "{reg}");
        let v = d.round(sha7, 0, Duration::from_secs(30)).await.unwrap();
        assert_eq!(
            (&v["state"], &v["builds"][0]["id"]),
            (&json!("failure"), &json!(5))
        );
        assert!(matches!(
            d.register("0000000").await,
            Err(RoundError::Missing(_))
        ));
        d.shutdown().await;
        p.remove();
    }

    #[test]
    fn rounds_are_pruned_with_their_fix_not_with_the_builds() {
        let rec = |id: u64, fix: Option<&str>, ended: i64| Record {
            request: Request {
                id,
                fix: fix.map(String::from),
                ..Request::default()
            },
            build: Build {
                ended_at: Some(ended),
                ..Build::default()
            },
            ..Record::default()
        };
        let now = 1_790_000_000;
        let mut records = BTreeMap::new();
        records.insert(1, rec(1, Some("aaaaaaa"), now - KEEP_ROUNDS - 10));
        records.insert(2, rec(2, Some("aaaaaaa"), now - 10));
        records.insert(3, rec(3, Some("bbbbbbb"), now - KEEP_ROUNDS - 10));
        records.insert(4, rec(4, Some("ccccccc"), now));
        for id in 10..10 + KEEP_BUILDS as u64 + 2 {
            records.insert(id, rec(id, None, now));
        }
        let idle = |_: u64| false;
        let none = BTreeSet::new();
        let mut out = to_prune(&records, &none, idle, |f| f == "ccccccc", now);
        out.sort();
        // a's last round is recent; b's is old; c's fix is gone; two pushes are past the cap.
        assert_eq!(out, [3, 4, 10, 11]);
        let busy = |id: u64| id == 4 || id == 10;
        let out = to_prune(&records, &none, busy, |f| f == "ccccccc", now);
        assert!(
            !out.contains(&4) && !out.contains(&10),
            "busy builds stay: {out:?}"
        );
    }

    #[test]
    fn the_newest_files_of_each_branch_and_tier_are_kept() {
        let rec = |id: u64, git_ref: &str, tier: &str, ended: i64, files: bool| Record {
            request: Request {
                id,
                git_ref: git_ref.into(),
                tier: tier.into(),
                ..Request::default()
            },
            build: Build {
                ended_at: Some(ended),
                ..Build::default()
            },
            dist: files.then(|| Dist {
                files: ["demo-linux-x64.tar.gz", "install.sh"]
                    .map(|name| DistEntry {
                        name: name.into(),
                        ..DistEntry::default()
                    })
                    .to_vec(),
                ..Dist::default()
            }),
            ..Record::default()
        };
        let now = 1_790_000_000;
        let old = now - KEEP_ARTIFACTS - 10;
        let mut records = BTreeMap::new();
        // Two nightlies of main with files, a month ago; one of a branch since
        // deleted; then 105 quick builds of main, the first with files.
        records.insert(1, rec(1, "refs/heads/main", "nightly", old, true));
        records.insert(2, rec(2, "refs/heads/main", "nightly", old, true));
        records.insert(3, rec(3, "refs/heads/gone", "nightly", old, true));
        for id in 10..115 {
            records.insert(id, rec(id, "refs/heads/main", "quick", old, id == 10));
        }
        let heads: Heads = [("refs/heads/main".to_string(), "a".repeat(40))].into();
        let keep = kept_files(&records, &heads);
        assert_eq!(keep, [2, 10].into(), "the newest per (branch, tier)");
        let mut out = to_prune(&records, &keep, |_| false, |_| false, now);
        out.sort();
        // The kept two are not counted: 100 of the other 106 stay.
        assert_eq!(out, [1, 3, 11, 12, 13, 14]);
        let stale = stale_files(&records, &keep, now);
        assert!(!stale.contains(&2) && !stale.contains(&10), "{stale:?}");
        assert!(stale.contains(&1) && stale.contains(&3) && stale.contains(&50));
        // A removed dist has nothing to keep: the next newest is kept.
        records.get_mut(&2).unwrap().dist.as_mut().unwrap().removed = true;
        assert_eq!(kept_files(&records, &heads), [1, 10].into());
        assert!(stale_files(&records, &keep, old + 10).is_empty(), "a week");
        // Files the installer could not use (it failed, or no archive): not
        // the kept ones; the newest that installs is.
        let mut failed = rec(4, "refs/heads/main", "nightly", old, true);
        failed.dist.as_mut().unwrap().problem = Some("no".into());
        let mut no_installer = rec(5, "refs/heads/main", "nightly", old, true);
        no_installer.dist.as_mut().unwrap().files.pop();
        records.insert(4, failed);
        records.insert(5, no_installer);
        assert_eq!(kept_files(&records, &heads), [1, 10].into());
    }

    // ---- releases ----------------------------------------------------------

    fn rel(d: &Daemon, tag: &str) -> Option<Release> {
        d.0.lock().releases.get(tag).cloned()
    }

    /// The newest build of `tag`.
    fn tag_build(d: &Daemon, tag: &str) -> Option<u64> {
        let want = format!("refs/tags/{tag}");
        let inner = d.0.lock();
        let found = inner
            .records
            .values()
            .rev()
            .find(|r| r.request.git_ref == want);
        found.map(|r| r.request.id)
    }

    async fn rel_in(d: &Daemon, tag: &str, state: release::State) -> Release {
        until(&format!("{tag} {}", state.as_str()), || {
            rel(d, tag).is_some_and(|r| r.state == state && !r.seed)
        })
        .await;
        rel(d, tag).unwrap()
    }

    /// Its package, once it is made (or was not: `error`).
    async fn packaged(d: &Daemon, tag: &str) -> Package {
        until(&format!("{tag}'s package"), || {
            rel(d, tag).is_some_and(|r| !r.seed && r.package.is_some() && !r.wants_package())
        })
        .await;
        rel(d, tag).unwrap().package.unwrap()
    }

    /// Publish, with `rev`, until it has ended.
    async fn publish_now(d: &Daemon, tag: &str, rev: u64) -> Release {
        d.publish_release(tag, rev).unwrap();
        until(&format!("{tag}'s publish"), || {
            rel(d, tag).is_some_and(|r| r.state != release::State::Publishing)
        })
        .await;
        rel(d, tag).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_tag_build_asks_and_is_published_only_on_the_owners_yes() {
        use release::State;
        let p = Project::new("release");
        let d = start(&p, "daemon.tags = v*\n").await;
        p.set("hold", true);
        let first = git(&p.work, &["rev-parse", "HEAD"]);
        std::fs::write(
            p.work.join(".github/bana.conf"),
            "install.name = example\nrelease.platforms = linux-arm64, linux-x64 macos-arm64\n",
        )
        .unwrap();
        let a = p.commit("files", "packages");
        p.push("main");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").expect("the tag is queued");
        let r = rel(&d, "v0.1.0").expect("its release");
        assert_eq!(
            (r.state, r.build, r.sha.as_str()),
            (State::Building, id, a.as_str())
        );
        assert!(p.dir.join("releases/v0.1.0.json").is_file());
        let ask = d.summary().release.unwrap();
        assert_eq!((ask.state.as_str(), ask.build), ("building", id));
        // While it builds: the previous release (none: the first) and bana's notes.
        let r = rel_in(&d, "v0.1.0", State::Building).await;
        assert_eq!(
            r.previous,
            Some(notes::Previous {
                tag: None,
                how: "gh release list".into()
            })
        );
        let n = r.notes.unwrap();
        assert_eq!((n.rev, n.source.as_str()), (1, "git"));
        assert_eq!(
            n.text,
            format!(
                "## Other changes\n\n- packages ({})\n- the start ({})\n\n**Full changelog**: https://github.com/o/r/commits/v0.1.0\n",
                &a[..7],
                &first[..7]
            )
        );
        p.set("hold", false);
        assert_eq!(finished(&d, id).await.build.state, BuildState::Success);
        let r = rel_in(&d, "v0.1.0", State::Asking).await;
        assert_eq!((r.build, r.reason), (id, None));
        let ask = d.summary().release.unwrap();
        assert_eq!((ask.tag.as_str(), ask.state.as_str()), ("v0.1.0", "asking"));
        assert_eq!(actlog::tray_view(&[d.summary()], &[]).title, "🧱 v0.1.0?");
        // Nothing was written on GitHub: one list, for the previous release.
        assert_eq!(
            p.read("gh-release.log"),
            "gh release list -R o/r --exclude-drafts -L 100 --json tagName,isPrerelease\n"
        );

        packaged(&d, "v0.1.0").await;
        let v = d.release("v0.1.0").unwrap();
        let tar = "demo-nightly-abc123-linux-x64.tar.gz";
        let names: Vec<&str> = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["CHANGELOG.md", "README.md", tar, "install.sh", "SHA256SUMS"],
            "{v}"
        );
        assert_eq!(v["not_built"], json!(["linux-arm64", "macos-arm64"]));
        assert_eq!(
            (&v["title"], &v["default_title"]),
            (&json!("example v0.1.0"), &json!("example v0.1.0"))
        );
        assert_eq!(v["install"], json!(format!("bana install {id}")));
        assert!(
            v["tested"].as_str().unwrap().contains("| Standard |"),
            "{v}"
        );
        assert_eq!(
            v["changes"]["counts"],
            json!({"commits": 2, "prs": 0, "other": 2})
        );
        assert_eq!(
            (&v["build"]["id"], &v["notes"]["rev"]),
            (&json!(id), &json!(1))
        );

        // The owner's edit over the rev they saw; then their yes, with that rev.
        let stale = d.save_notes("v0.1.0", "x", None, 0, "you");
        assert!(
            matches!(stale, Err(release::Error::Refused(_))),
            "{stale:?}"
        );
        let saved = d.save_notes(
            "v0.1.0",
            "Packages for everyone.\n",
            Some("Example 0.1"),
            1,
            "you",
        );
        assert_eq!(saved.unwrap()["rev"], 2);
        assert_eq!(d.release("v0.1.0").unwrap()["title"], "Example 0.1");
        assert!(matches!(
            d.publish_release("v0.1.0", 1),
            Err(release::Error::Refused(_))
        ));
        assert!(matches!(
            d.publish_release("v9", 2),
            Err(release::Error::Missing(_))
        ));
        let r = publish_now(&d, "v0.1.0", 2).await;
        assert_eq!((r.state, r.reason.as_deref()), (State::Published, None));
        assert_eq!(
            r.url.as_deref(),
            Some("https://github.com/o/r/releases/tag/v0.1.0")
        );
        let store = p.flag("releases/v0.1.0");
        let notes_file = p.dir.join("releases/v0.1.0.notes.md");
        assert_eq!(
            std::fs::read_to_string(store.join("argv")).unwrap(),
            format!(
                "release\ncreate\nv0.1.0\n-R\no/r\n--verify-tag\n--title\nExample 0.1\n--notes-file\n{}\n--latest\nCHANGELOG.md\nREADME.md\n{tar}\ninstall.sh\nSHA256SUMS\n",
                notes_file.display()
            )
        );
        // Every file SHA256SUMS lists, and SHA256SUMS.
        let sums =
            std::fs::read_to_string(p.dir.join(format!("builds/{id}/package/v0.1.0/SHA256SUMS")))
                .unwrap();
        let mut listed: Vec<&str> = sums
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        listed.push("SHA256SUMS");
        let assets = std::fs::read_to_string(store.join("assets")).unwrap();
        assert_eq!(assets.lines().collect::<Vec<_>>(), listed);
        let body = std::fs::read_to_string(store.join("notes")).unwrap();
        assert!(
            body.starts_with("Packages for everyone.\n\n## Tested\n\n"),
            "{body}"
        );
        assert!(
            body.contains("\n| Standard | Checks | Tests | Not run here |\n"),
            "{body}"
        );
        assert!(
            body.ends_with(
                "\n\n## Install\n\n```sh\ncurl -fsSL https://github.com/o/r/releases/download/v0.1.0/install.sh | sh\n\
                 gh release download v0.1.0 -R o/r -p install.sh -O - | sh   # a private repository\n```\n\n\
                 Platforms: linux-x64. SHA256SUMS lists every file.\n"
            ),
            "{body}"
        );
        let log = p.read("gh-release.log");
        assert!(
            log.contains("gh release view v0.1.0 -R o/r --json isDraft,url,body,assets\n"),
            "{log}"
        );
        assert!(log.contains("gh release list -R o/r --exclude-drafts --exclude-pre-releases -L 100 --json tagName\n"));
        assert_eq!(
            (
                log.matches("release create").count(),
                log.contains("release delete")
            ),
            (1, false)
        );
        assert!(std::fs::read_to_string(p.dir.join("releases/v0.1.0.log"))
            .unwrap()
            .contains("$ gh release create v0.1.0"));
        // The ask is over; the release stays as it is.
        assert_eq!(d.summary().release, None);
        assert!(matches!(
            d.publish_release("v0.1.0", 2),
            Err(release::Error::Refused(_))
        ));
        assert!(matches!(
            d.save_notes("v0.1.0", "y", None, 2, "claude"),
            Err(release::Error::Refused(_))
        ));
        let again = d.rerun(id).unwrap();
        finished(&d, again).await;
        let r = rel(&d, "v0.1.0").unwrap();
        assert_eq!(
            (r.state, r.build),
            (State::Published, id),
            "a re-run leaves it"
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_owner_makes_a_release_from_a_build_and_publish_makes_its_tag() {
        use release::State;
        let p = Project::new("made");
        let d = start(&p, "daemon.tags = v*\n").await;
        let src = p.dir.join("src");
        git(&src, &["config", "user.name", "Ada"]);
        git(&src, &["config", "user.email", "ada@example.com"]);
        assert!(matches!(
            d.make_release("v0.1.0", None).await,
            Err(release::Error::Refused(_))
        ));
        std::fs::write(p.work.join("README.md"), "# Wid\n").unwrap();
        let log = "# Changelog\n\n## v0.0.9\n\n- before bana\n";
        std::fs::write(p.work.join("CHANGELOG.md"), log).unwrap();
        let conf = "install.name = wid\n";
        std::fs::write(p.work.join(".github/bana.conf"), conf).unwrap();
        let a = p.commit("files", "Packages (#3)");
        p.push("main");
        poll(&d).await;
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        // A later build, which failed, and one that passed with no files.
        p.commit("fail", "broken");
        p.push("main");
        poll(&d).await;
        finished(&d, 2).await;
        p.commit("pass", "no files");
        std::fs::remove_file(p.work.join("README.md")).unwrap();
        std::fs::remove_file(p.work.join("CHANGELOG.md")).unwrap();
        let c = p.commit("pass", "no texts");
        p.push("main");
        poll(&d).await;
        finished(&d, 3).await;

        assert_eq!(d.next_version().await.unwrap(), "v0.1.0");
        for (tag, build, why) in [
            (
                "latest",
                None,
                "\"latest\" is not a version: v0.2.0, or v0.2.0-rc1 for a prerelease",
            ),
            (
                "../v1.0",
                None,
                "\"../v1.0\" is not a version: v0.2.0, or v0.2.0-rc1 for a prerelease",
            ),
            ("v0.1.0", Some(9), "no build 9"),
        ] {
            let e = d.make_release(tag, build).await.unwrap_err();
            assert_eq!(e.to_string(), why);
        }
        let e = d.make_release("v0.1.0", Some(2)).await.unwrap_err();
        assert!(e.to_string().starts_with("build #2 failed"), "{e}");

        // The newest build with files, though a newer one passed.
        let v = d.make_release("v0.1.0", None).await.unwrap();
        assert_eq!(
            (&v["build"], &v["sha"], &v["ref"], &v["state"]),
            (&json!(1), &json!(a), &json!("main"), &json!("asking"))
        );
        let made = packaged(&d, "v0.1.0").await;
        assert_eq!((made.build, made.rev, made.error), (1, 1, None));
        let dir = p.dir.join("builds/1/package/v0.1.0");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let tar = "demo-nightly-abc123-linux-x64.tar.gz";
        let names: Vec<&str> = made.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["CHANGELOG.md", "README.md", tar, "install.sh", "SHA256SUMS"]
        );
        assert_eq!(made.files[2].platform.as_deref(), Some("linux-x64"));
        assert_eq!(read("README.md"), "# Wid\n");
        let day = today();
        let section = format!("## v0.1.0 - {day}\n\n### Pull requests\n\n- Packages (#3)\n");
        let text = read("CHANGELOG.md");
        assert!(
            text.starts_with(&format!("# Changelog\n\n{section}")),
            "{text}"
        );
        assert!(text.ends_with("\n\n## v0.0.9\n\n- before bana\n"), "{text}");
        // The installer is the version's, of the built commit's bana.conf,
        // though src is at another commit now.
        assert!(p.read("packager.1").contains("\n--tag\nv0.1.0\n"));
        assert_eq!(p.read("packager-conf.1"), conf);
        for (hash, name) in release::manifest(&read("SHA256SUMS")).unwrap() {
            assert_eq!(crate::artifacts::sha256(&dir.join(&name)).unwrap(), hash);
        }
        // The build's own files are as they were, and one of the package downloads.
        assert!(!p.dir.join("builds/1/dist/README.md").exists());
        assert_eq!(
            d.package_file("v0.1.0", "README.md"),
            Some(dir.join("README.md"))
        );
        for bad in ["../bana.conf", "nope", ""] {
            assert_eq!(d.package_file("v0.1.0", bad), None, "{bad}");
        }
        let v = d.release("v0.1.0").unwrap();
        assert_eq!(
            (&v["dir"], &v["package"], &v["makes_tag"], &v["title"]),
            (
                &json!(dir),
                &json!(true),
                &json!(true),
                &json!("wid v0.1.0")
            )
        );
        assert_eq!(actlog::tray_view(&[d.summary()], &[]).title, "🧱 v0.1.0?");

        // Newer notes: the package's CHANGELOG.md has them.
        d.save_notes("v0.1.0", "Packages for all.\n", None, 1, "you")
            .unwrap();
        assert_eq!(packaged(&d, "v0.1.0").await.rev, 2);
        assert!(read("CHANGELOG.md").contains(&format!("## v0.1.0 - {day}\n\nPackages for all.\n")));

        // Nothing is on GitHub yet: no tag, no release. A create that fails
        // leaves the tag, and Publish again takes it.
        let tags = || git(&p.work, &["ls-remote", "--tags", "origin"]);
        assert_eq!(tags(), "");
        assert!(!p.read("gh-release.log").contains("release create"));
        std::fs::write(p.flag("gh-fail-at"), "create").unwrap();
        let r = publish_now(&d, "v0.1.0", 2).await;
        assert_eq!(r.state, State::Failed);
        assert!(
            tags().contains(&format!("{a}\trefs/tags/v0.1.0^{{}}")),
            "{}",
            tags()
        );
        p.set("gh-fail-at", false);
        // The tag it made starts no build of its own.
        poll(&d).await;
        assert_eq!(tag_build(&d, "v0.1.0"), None);
        let before = tags();
        let r = publish_now(&d, "v0.1.0", 2).await;
        assert_eq!((r.state, r.reason.as_deref()), (State::Published, None));
        assert_eq!(tags(), before, "the same tag");
        let argv = std::fs::read_to_string(p.flag("releases/v0.1.0/argv")).unwrap();
        assert!(argv.contains("\n--verify-tag\n"), "{argv}");
        assert!(
            argv.ends_with(&format!(
                "\n--latest\nCHANGELOG.md\nREADME.md\n{tar}\ninstall.sh\nSHA256SUMS\n"
            )),
            "{argv}"
        );
        let subject = ["tag", "-l", "--format=%(contents:subject)", "v0.1.0"];
        assert_eq!(git(&src, &subject), "wid v0.1.0");

        // Published, or a tag of another commit: the next version.
        for build in [1, 3] {
            let e = d.make_release("v0.1.0", Some(build)).await.unwrap_err();
            assert_eq!(e.to_string(), "v0.1.0 is published: pick the next version");
        }
        git(&p.work, &["tag", "-a", "-m", "x", "v0.1.1", &a]);
        git(&p.work, &["push", "-q", "origin", "refs/tags/v0.1.1"]);
        git(&src, &["fetch", "-q", "--tags"]);
        let e = d.make_release("v0.1.1", Some(3)).await.unwrap_err();
        assert!(
            e.to_string()
                .starts_with("v0.1.1 is a tag already, of commit "),
            "{e}"
        );

        // A build with no files: a README and a CHANGELOG, bana's own here,
        // over the earlier releases' notes from GitHub.
        assert_eq!(d.next_version().await.unwrap(), "v0.2.0");
        std::fs::write(
            p.flag("releases.json"),
            r#"[{"tag_name":"v0.1.0","body":"Packages for all.\n\n## Tested\n\n| Standard |\n","published_at":"2026-10-02T04:39:03Z"}]"#,
        )
        .unwrap();
        let v = d.make_release("v0.2.0", Some(3)).await.unwrap();
        assert_eq!((&v["build"], &v["sha"]), (&json!(3), &json!(c)));
        let made = packaged(&d, "v0.2.0").await;
        assert_eq!(made.error, None);
        let names: Vec<&str> = made.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["CHANGELOG.md", "README.md", "SHA256SUMS"]);
        let dir = p.dir.join("builds/3/package/v0.2.0");
        let text = std::fs::read_to_string(dir.join("CHANGELOG.md")).unwrap();
        assert!(
            text.starts_with(&format!("# Changelog\n\n## v0.2.0 - {day}\n"))
                && text.ends_with("\n\n## v0.1.0 - 2026-10-02\n\nPackages for all.\n"),
            "{text}"
        );
        let text = std::fs::read_to_string(dir.join("README.md")).unwrap();
        assert!(
            text.starts_with("# wid v0.2.0\n\n## Check the files\n"),
            "{text}"
        );
        assert!(!p.flag("packager.3").exists(), "nothing to install");
        let r = publish_now(&d, "v0.2.0", 1).await;
        assert_eq!((r.state, r.reason.as_deref()), (State::Published, None));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn files_without_an_archive_are_a_release_too() {
        use release::State;
        let p = Project::new("plain");
        let d = start(&p, "daemon.tags = v*\n").await;
        let conf = "release.files = *.dmg\nrelease.readme = docs/GET.txt\n";
        std::fs::write(p.work.join(".github/bana.conf"), conf).unwrap();
        p.commit("plain", "an app");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").unwrap();
        let rec = finished(&d, id).await;
        let files = rec.dist.unwrap().files;
        let listed: Vec<(&str, bool)> =
            files.iter().map(|f| (f.name.as_str(), f.release)).collect();
        assert_eq!(
            listed,
            [
                ("Demo.dmg", true),
                ("SHA256SUMS", true),
                ("build.log", false)
            ]
        );
        assert!(!p.flag(&format!("installer.{id}")).exists());
        rel_in(&d, "v0.1.0", State::Asking).await;
        // release.readme names a file the commit lacks: said, and not published.
        let made = packaged(&d, "v0.1.0").await;
        let why = made.error.unwrap();
        assert!(
            why.starts_with("release.readme: no docs/GET.txt at "),
            "{why}"
        );
        assert_eq!(d.release("v0.1.0").unwrap()["package_error"], json!(why));
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!((r.state, r.reason.clone()), (State::Failed, Some(why)));
        std::fs::create_dir_all(p.work.join("docs")).unwrap();
        std::fs::write(p.work.join("docs/GET.txt"), "Open it.\n").unwrap();
        p.commit("plain", "an app, and how to get it");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").unwrap();
        finished(&d, id).await;
        rel_in(&d, "v0.1.0", State::Asking).await;
        let made = packaged(&d, "v0.1.0").await;
        let names: Vec<&str> = made.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["CHANGELOG.md", "Demo.dmg", "README.txt", "SHA256SUMS"]
        );
        let r = publish_now(&d, "v0.1.0", r.rev() + 1).await;
        assert_eq!((r.state, r.reason.as_deref()), (State::Published, None));
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_split_projects_release_goes_to_its_public_repo() {
        use release::State;
        let p = Project::new("public");
        let d = start(
            &p,
            "daemon.tags = v*\nrelease.repo = o/r-releases\nsplit.repo = o/r-releases\n",
        )
        .await;
        let first = git(&p.work, &["rev-parse", "HEAD"]);
        std::fs::write(p.work.join("README.md"), "the secret plan\n").unwrap();
        let a = p.commit("files", "Packages for all (#7)");
        p.push("main");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").unwrap();
        assert_eq!(finished(&d, id).await.build.state, BuildState::Success);
        let r = rel_in(&d, "v0.1.0", State::Asking).await;
        assert_eq!(r.public_repo.as_deref(), Some("o/r-releases"));
        // Notes for the public: no #7, no commit, no link to the private repo.
        let n = r.notes.clone().unwrap();
        assert_eq!(
            n.text,
            "## Pull requests\n\n- Packages for all\n\n## Other changes\n\n- the start\n"
        );
        assert!(!n.text.contains(&a[..7]) && !n.text.contains(&first[..7]));
        let v = d.release("v0.1.0").unwrap();
        assert_eq!(
            (&v["public_repo"], &v["check"]["missing_prs"]),
            (&json!("o/r-releases"), &json!([]))
        );
        // The private README and changelog stay private: bana's own go out.
        assert_eq!(packaged(&d, "v0.1.0").await.error, None);
        let readme = p.dir.join(format!("builds/{id}/package/v0.1.0/README.md"));
        let readme = std::fs::read_to_string(readme).unwrap();
        assert!(!readme.contains("secret"), "{readme}");
        // The installer downloads from the public repo: the daemon says so, not bana.conf.
        assert_eq!(p.read(&format!("installer-release.{id}")), "o/r-releases\n");
        // A file that names the private repo (or a build's path) stops the publish.
        let dist = p.dir.join(format!("builds/{id}/dist"));
        let sums = std::fs::read_to_string(dist.join("SHA256SUMS")).unwrap();
        std::fs::write(
            dist.join("NOTICE.txt"),
            "built from https://github.com/o/r\n",
        )
        .unwrap();
        let h = crate::artifacts::sha256(&dist.join("NOTICE.txt")).unwrap();
        std::fs::write(dist.join("SHA256SUMS"), format!("{sums}{h}  NOTICE.txt\n")).unwrap();
        let r = publish_now(&d, "v0.1.0", n.rev).await;
        assert_eq!(r.state, State::Failed);
        assert_eq!(
            r.reason.as_deref(),
            Some("NOTICE.txt holds o/r, and o/r-releases is public: nothing was published (docs/SPLIT.md: Releases)")
        );
        assert_eq!(
            p.read("gh-release.log").matches("release create").count(),
            0
        );
        std::fs::remove_file(dist.join("NOTICE.txt")).unwrap();
        std::fs::write(dist.join("SHA256SUMS"), sums).unwrap();
        // The notes, and the title, are read too (a merge's subject names the private repo).
        let merge = "- Merge branch 'main' of github.com:o/r\n";
        let v = d.save_notes("v0.1.0", merge, None, n.rev, "you").unwrap();
        let r = publish_now(&d, "v0.1.0", v["rev"].as_u64().unwrap()).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("the release's notes hold o/r, and o/r-releases is public: nothing was published (edit them on bana's page)")
        );
        let v = d
            .save_notes("v0.1.0", &n.text, Some("o/r v0.1.0"), r.rev(), "you")
            .unwrap();
        let r = publish_now(&d, "v0.1.0", v["rev"].as_u64().unwrap()).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("the release's title holds o/r, and o/r-releases is public: nothing was published (edit them on bana's page)")
        );
        assert_eq!(
            p.read("gh-release.log").matches("release create").count(),
            0
        );
        let v = d
            .save_notes("v0.1.0", &n.text, None, r.rev(), "you")
            .unwrap();
        let r = publish_now(&d, "v0.1.0", v["rev"].as_u64().unwrap()).await;
        assert_eq!(
            (r.state, r.url.as_deref()),
            (
                State::Published,
                Some("https://github.com/o/r-releases/releases/tag/v0.1.0")
            )
        );
        let log = p.read("gh-release.log");
        assert!(
            log.lines().count() >= 3 && log.lines().all(|l| l.contains(" -R o/r-releases ")),
            "{log}"
        );
        // gh makes the tag on the public repo, which has none of the private commits.
        let argv = std::fs::read_to_string(p.flag("releases/v0.1.0").join("argv")).unwrap();
        assert!(
            argv.starts_with("release\ncreate\nv0.1.0\n-R\no/r-releases\n--title\n"),
            "{argv}"
        );
        assert!(!argv.contains("--verify-tag"), "{argv}");
        let body = std::fs::read_to_string(p.flag("releases/v0.1.0").join("notes")).unwrap();
        assert!(
            body.contains("curl -fsSL https://github.com/o/r-releases/releases/download/v0.1.0/install.sh | sh"),
            "{body}"
        );
        // `## Tested` names no machine of the owner's: the table alone.
        assert!(body.contains("## Tested\n\n| Standard |"), "{body}");
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_release_made_before_split_on_is_written_again_for_the_public_repo() {
        use release::State;
        let p = Project::new("moved");
        let d = start(&p, "daemon.tags = v*\n").await;
        let a = p.commit("files", "Packages for all (#7)");
        p.push("main");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").unwrap();
        assert_eq!(finished(&d, id).await.build.state, BuildState::Success);
        let r = rel_in(&d, "v0.1.0", State::Asking).await;
        assert_eq!(r.public_repo, None);
        let private = r.notes.clone().unwrap();
        assert!(private.text.contains("(#7)"), "{}", private.text);
        d.shutdown().await;
        // bana split on: the releases go to the public repo from here on.
        let s = p
            .settings("daemon.tags = v*\nrelease.repo = o/r-releases\nsplit.repo = o/r-releases\n");
        let d = start_with(s).await;
        let r = rel(&d, "v0.1.0").unwrap();
        assert_eq!(
            r.public_repo.as_deref(),
            Some("o/r-releases"),
            "as it loads"
        );
        let n = r.notes.clone().unwrap();
        assert_eq!(n.rev, private.rev + 1);
        assert!(
            !n.text.contains("#7") && !n.text.contains(&a[..7]),
            "{}",
            n.text
        );
        // Publish with the rev the owner saw before: refused, as for any other rev.
        assert!(d.publish_release("v0.1.0", private.rev).is_err());
        d.shutdown().await;
        // The owner's own notes, written before: Publish stops once, to have them read again.
        let mut r = release::load(&p.dir).remove("v0.1.0").unwrap();
        r.public_repo = None;
        r.notes = Some(release::Notes {
            text: "Fixes #7 in o/r.\n".into(),
            source: "you".into(),
            rev: n.rev + 1,
            ..release::Notes::default()
        });
        release::save(&p.dir, &r);
        let s = p
            .settings("daemon.tags = v*\nrelease.repo = o/r-releases\nsplit.repo = o/r-releases\n");
        let d = start_with(s).await;
        assert_eq!(
            rel(&d, "v0.1.0").unwrap().public_repo,
            None,
            "the owner's notes wait"
        );
        let r = publish_now(&d, "v0.1.0", n.rev + 1).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("the releases go to o/r-releases now, not where they went when its notes were written: read them (a public repository's must name nothing private), then Publish again; nothing was published")
        );
        assert_eq!(r.public_repo.as_deref(), Some("o/r-releases"));
        let r = publish_now(&d, "v0.1.0", n.rev + 1).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("the release's notes hold o/r, and o/r-releases is public: nothing was published (edit them on bana's page)")
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_publish_checks_before_it_writes_and_asks_again_when_it_fails() {
        use release::State;
        let p = Project::new("publish");
        let mut s = p.settings("daemon.tags = v*\n");
        s.publish_timeout = Duration::from_secs(1);
        let d = start_with(s).await;
        let a = p.commit("files", "packages");
        p.tag("v0.1.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.0").unwrap();
        finished(&d, id).await;
        rel_in(&d, "v0.1.0", State::Asking).await;
        packaged(&d, "v0.1.0").await;
        let lines = || p.read("gh-release.log").lines().count();
        let creates = || p.read("gh-release.log").matches("release create").count();

        // A file changed since the build: nothing reaches GitHub, and bana asks again.
        let sh = p.dir.join(format!("builds/{id}/dist/install.sh"));
        let original = std::fs::read(&sh).unwrap();
        std::fs::write(&sh, "#!/bin/sh\necho other\n").unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        let why = format!("install.sh changed since build #{id}: nothing was published");
        assert_eq!(
            (r.state, r.reason.as_deref()),
            (State::Failed, Some(why.as_str()))
        );
        assert_eq!(lines(), 1, "the list only");
        assert_eq!(actlog::tray_view(&[d.summary()], &[]).title, "🧱 v0.1.0?");
        std::fs::write(&sh, &original).unwrap();

        // The tag moved on origin since the build.
        p.commit("pass", "later");
        p.tag("v0.1.0");
        let r = publish_now(&d, "v0.1.0", 1).await;
        let why = format!("v0.1.0 moved since build #{id}: nothing was published");
        assert_eq!(r.reason.as_deref(), Some(why.as_str()));
        assert_eq!(lines(), 1);
        git(&p.work, &["tag", "-f", "-a", "-m", "back", "v0.1.0", &a]);
        git(
            &p.work,
            &["push", "-q", "--force", "origin", "refs/tags/v0.1.0"],
        );

        // A draft that is not bana's (written on GitHub, release-drafter's)
        // stays, and nothing is published.
        std::fs::create_dir_all(p.flag("releases/v0.1.0")).unwrap();
        p.set("releases/v0.1.0/draft", true);
        std::fs::write(p.flag("releases/v0.1.0/notes"), "## Next\n\n- drafted\n").unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("a draft v0.1.0 is on GitHub (not bana's): publish or delete it there; nothing was published")
        );
        assert!(p.flag("releases/v0.1.0/draft").exists());
        assert!(!p.read("gh-release.log").contains("release delete"));
        std::fs::remove_dir_all(p.flag("releases/v0.1.0")).unwrap();

        // A create that fails: gh's words, and bana asks again.
        std::fs::write(p.flag("gh-fail-at"), "create").unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!(r.state, State::Failed);
        assert!(
            r.reason
                .as_deref()
                .unwrap()
                .ends_with("\ngh auth refresh -h github.com -s workflow"),
            "{r:?}"
        );
        assert_eq!(d.summary().release.map(|r| r.state), Some("failed".into()));

        // One publish at a time; a create that takes too long is stopped.
        p.set("gh-fail-at", false);
        std::fs::write(p.flag("gh-slow"), "3").unwrap();
        d.publish_release("v0.1.0", 1).unwrap();
        assert_eq!(
            actlog::tray_view(&[d.summary()], &[]).title,
            "🧱 publishing"
        );
        let second = d.publish_release("v0.1.0", 1);
        assert!(
            matches!(&second, Err(release::Error::Refused(m)) if m.contains("one publish at a time")),
            "{second:?}"
        );
        until("the timeout", || {
            rel(&d, "v0.1.0").is_some_and(|r| r.state == State::Failed)
        })
        .await;
        assert_eq!(
            rel(&d, "v0.1.0").unwrap().reason.as_deref(),
            Some("gh release create took longer than 1s: it was stopped (Publish again deletes the draft it left)")
        );
        p.set("gh-slow", false);
        // The killed gh left its draft, as gh would; Publish again deletes it,
        // never with the tag (here, then a create that fails).
        assert!(p.flag("releases/v0.1.0/draft").exists());
        std::fs::write(p.flag("gh-fail-at"), "create").unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!(r.state, State::Failed);
        let log = p.read("gh-release.log");
        assert!(
            log.contains("gh release delete v0.1.0 -R o/r --yes\n"),
            "{log}"
        );
        assert!(!log.contains("cleanup-tag") && !p.flag("releases/v0.1.0").exists());
        p.set("gh-fail-at", false);

        // On GitHub already with other files: refused; with these names but
        // other bytes (or no digests), too. With these files: it is this one,
        // published by a run that was never recorded; no create.
        std::fs::create_dir_all(p.flag("releases/v0.1.0")).unwrap();
        std::fs::write(p.flag("releases/v0.1.0/assets"), "other.tar.gz\n").unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        let url = "https://github.com/o/r/releases/tag/v0.1.0";
        let why = format!("a release v0.1.0 is on GitHub already, with other files: {url}");
        assert_eq!(r.reason.as_deref(), Some(why.as_str()));
        let n = creates();
        let tar = "demo-nightly-abc123-linux-x64.tar.gz";
        std::fs::write(
            p.flag("releases/v0.1.0/assets"),
            format!("CHANGELOG.md\nREADME.md\nSHA256SUMS\n{tar}\ninstall.sh\n"),
        )
        .unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!(r.reason.as_deref(), Some(why.as_str()), "no digests");
        let dist = p.dir.join(format!("builds/{id}/package/v0.1.0"));
        let digest = |name: &str| {
            let h = crate::artifacts::sha256(&dist.join(name)).unwrap();
            format!("{name} sha256:{h}\n")
        };
        let other = format!("{tar} sha256:{}\n", "0".repeat(64));
        let right = ["CHANGELOG.md", "README.md", "SHA256SUMS", "install.sh", tar].map(digest);
        std::fs::write(
            p.flag("releases/v0.1.0/digests"),
            format!("{}{other}", right[..4].concat()),
        )
        .unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!(r.reason.as_deref(), Some(why.as_str()), "other bytes");
        std::fs::write(p.flag("releases/v0.1.0/digests"), right.concat()).unwrap();
        let r = publish_now(&d, "v0.1.0", 1).await;
        assert_eq!((r.state, r.url.as_deref()), (State::Published, Some(url)));
        assert_eq!(creates(), n, "no create");
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn latest_goes_to_the_newest_final_and_blocked_releases_say_why() {
        use release::State;
        let p = Project::new("latest");
        let d = start(&p, "daemon.tags = v*\n").await;
        // v0.2.0 is on GitHub (published elsewhere): v0.1.1 is a hotfix below it.
        std::fs::create_dir_all(p.flag("releases/v0.2.0")).unwrap();
        p.commit("files", "packages");
        p.tag("v0.1.1");
        poll(&d).await;
        let id = tag_build(&d, "v0.1.1").unwrap();
        finished(&d, id).await;
        rel_in(&d, "v0.1.1", State::Asking).await;
        // An empty draft someone made on GitHub stays: no body is bana's.
        std::fs::create_dir_all(p.flag("releases/v0.1.1")).unwrap();
        p.set("releases/v0.1.1/draft", true);
        let r = publish_now(&d, "v0.1.1", 1).await;
        assert_eq!(r.state, State::Failed, "{r:?}");
        assert!(p.flag("releases/v0.1.1/draft").exists());
        std::fs::remove_dir_all(p.flag("releases/v0.1.1")).unwrap();
        let r = publish_now(&d, "v0.1.1", 1).await;
        assert_eq!(r.state, State::Published, "{r:?}");
        assert!(!p.read("gh-release.log").contains("release delete"));
        let argv = std::fs::read_to_string(p.flag("releases/v0.1.1/argv")).unwrap();
        assert!(
            argv.contains(&format!("\n--title\n{} v0.1.1\n", p.prefix)),
            "{argv}"
        );
        assert!(
            argv.contains("\n--latest=false\n") && !argv.contains("\n--latest\n"),
            "{argv}"
        );

        // A prerelease of the same commit: --prerelease, no latest; its notes
        // start from v0.1.1, published and an ancestor.
        p.tag("v0.3.0-rc1");
        poll(&d).await;
        let id = tag_build(&d, "v0.3.0-rc1").unwrap();
        finished(&d, id).await;
        let r = rel_in(&d, "v0.3.0-rc1", State::Asking).await;
        assert_eq!(r.previous.unwrap().tag.as_deref(), Some("v0.1.1"));
        assert_eq!(
            r.notes.unwrap().text,
            "**Full changelog**: https://github.com/o/r/compare/v0.1.1...v0.3.0-rc1\n"
        );
        publish_now(&d, "v0.3.0-rc1", 1).await;
        let argv = std::fs::read_to_string(p.flag("releases/v0.3.0-rc1/argv")).unwrap();
        assert!(
            argv.contains("\n--prerelease\n") && !argv.contains("--latest"),
            "{argv}"
        );
        assert!(p.flag("releases/v0.3.0-rc1/prerelease").exists());

        // A green build with no files, and a failed one: blocked, and why.
        p.commit("pass", "no files");
        p.tag("v0.4.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.4.0").unwrap();
        finished(&d, id).await;
        let r = rel_in(&d, "v0.4.0", State::Blocked).await;
        assert_eq!(
            r.reason.as_deref(),
            Some("no files: the workflow uploads no v4 artifacts")
        );
        assert_eq!(d.summary().release.map(|r| r.state), Some("blocked".into()));
        assert_eq!(
            actlog::tray_view(&[d.summary()], &[]).title,
            actlog::BRICK,
            "bana does not ask"
        );
        p.commit("fail", "broken");
        p.tag("v0.5.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.5.0").unwrap();
        finished(&d, id).await;
        let r = rel_in(&d, "v0.5.0", State::Blocked).await;
        assert!(r
            .reason
            .unwrap()
            .starts_with(&format!("build #{id} failed at ")));
        // A re-run takes over.
        let again = d.rerun(id).unwrap();
        assert_eq!(
            rel(&d, "v0.5.0").map(|r| (r.state, r.build)),
            Some((State::Building, again))
        );
        finished(&d, again).await;
        let r = rel_in(&d, "v0.5.0", State::Blocked).await;
        assert!(r
            .reason
            .unwrap()
            .starts_with(&format!("build #{again} failed")));
        // A queued build taken off the queue says so.
        p.set("hold", true);
        let held = d.rerun(id).unwrap();
        let queued = d.rerun(id).unwrap();
        until("the held build", || {
            d.0.lock().running.as_ref().is_some_and(|r| r.id == held)
        })
        .await;
        d.cancel(queued, "cancelled from the page").unwrap();
        let why = format!("build #{queued} was taken off the queue");
        assert_eq!(
            rel(&d, "v0.5.0").unwrap().reason.as_deref(),
            Some(why.as_str())
        );
        p.set("hold", false);
        finished(&d, held).await;
        let lines = p.read("gh-release.log");
        assert_eq!(lines.matches("release create").count(), 2, "{lines}");

        // While gh fails, local tags stand in for the previous release: v0.5.0
        // was never published. A read asks gh again, and gives v0.1.1.
        std::fs::write(p.flag("gh-fail-at"), "list").unwrap();
        p.commit("files", "more packages");
        p.tag("v0.6.0");
        poll(&d).await;
        let id = tag_build(&d, "v0.6.0").unwrap();
        finished(&d, id).await;
        let r = rel_in(&d, "v0.6.0", State::Asking).await;
        let prev = r.previous.unwrap();
        assert!(
            prev.tag.as_deref() == Some("v0.5.0") && prev.how.starts_with("tags (gh failed"),
            "{prev:?}"
        );
        p.set("gh-fail-at", false);
        d.release("v0.6.0").unwrap();
        until("gh's previous release", || {
            rel(&d, "v0.6.0").is_some_and(|r| {
                !r.seed
                    && r.previous
                        .is_some_and(|p| p.tag.as_deref() == Some("v0.1.1"))
            })
        })
        .await;
        assert_eq!(rel(&d, "v0.6.0").unwrap().rev(), 2, "git's notes again");
        // v0.5.0 is published elsewhere before the owner's yes: Publish stops,
        // and the notes start from it.
        std::fs::create_dir_all(p.flag("releases/v0.5.0")).unwrap();
        let r = publish_now(&d, "v0.6.0", 2).await;
        assert_eq!(
            (r.state, r.reason.as_deref()),
            (State::Failed, Some("the previous release is now v0.5.0 (the notes started from v0.1.1): bana wrote them again from it, read them, then Publish again; nothing was published"))
        );
        assert!(r.notes.unwrap().text.contains("/compare/v0.5.0...v0.6.0"));
        assert!(!p.read("gh-release.log").contains("create v0.6.0"));
        let r = publish_now(&d, "v0.6.0", 3).await;
        assert_eq!(r.state, State::Published, "{r:?}");

        // A publish the daemon did not see end fails at the next start.
        d.shutdown().await;
        let path = p.dir.join("releases/v0.4.0.json");
        let mut r: Release = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        r.state = State::Publishing;
        write_json(&path, &r).unwrap();
        let d = start(&p, "daemon.tags = v*\n").await;
        let r = rel(&d, "v0.4.0").unwrap();
        assert_eq!(
            (r.state, r.reason.as_deref()),
            (State::Failed, Some(release::INTERRUPTED))
        );

        // A daemon stopped for a restart in this process waits for a publish
        // to end: the new one would mark it interrupted while it runs.
        d.0.lock().releases.get_mut("v0.4.0").unwrap().state = State::Publishing;
        let stopping = tokio::spawn({
            let d = d.clone();
            async move { d.stop_fully().await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!stopping.is_finished(), "it waits for the publish");
        d.0.lock().releases.get_mut("v0.4.0").unwrap().state = State::Published;
        tokio::time::timeout(Duration::from_secs(5), stopping)
            .await
            .expect("it stops once the publish ended")
            .unwrap();
        p.remove();
    }
}
