//! The one daemon's projects. A project is added while
//! `~/.bana/<prefix>/daemon/settings` is there (`bana add` writes it, `bana
//! remove` removes it): each is a [`Daemon`], with its own routes
//! ([`crate::server::project_router`]), watcher and poster. One runner runs
//! their builds, one at a time on the machine, first in, first out whatever
//! the project ([`Registry::queue`]).
//!
//! The files are the truth. A scan reads them at start, on `POST
//! /ci/v1/projects` (bana add, remove, pause and resume send it) and every
//! minute: it starts a project added, starts again one whose settings
//! changed (or that could not start), stops one removed, and reads each
//! project's `daemon/paused` again.
//!
//! A project that cannot start (no clone, bad settings, its daemon.lock held
//! by an older bana's daemon) is kept as its error, shown by `bana list`, and
//! the others run on.

use crate::daemon::{Daemon, Machine, Settings, Who, MACHINE_DIR};
use crate::desk;
use crate::issue::State;
use crate::upgrade;
use axum::Router;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;

/// How often the files are read again, without a poke.
const RESCAN: Duration = Duration::from_secs(60);
/// The projects' first fetches at start are this far apart.
const STAGGER: Duration = Duration::from_secs(3);
/// Why a build stops when its project is removed: never run again.
pub const REMOVED: &str = "project removed";

/// One project: its daemon, or why it could not start.
struct Entry {
    daemon: Result<Daemon, String>,
    router: Option<Router>,
    /// Its settings file as the daemon started with it.
    stamp: String,
}

pub struct Registry {
    /// bana's home: `<home>/<prefix>` are the projects.
    home: PathBuf,
    machine: Machine,
    /// The other computers the page shows.
    computers: Arc<crate::computers::Computers>,
    /// Wakes the runner; every project's daemon has it.
    run: Arc<Notify>,
    /// Counts the changes: any project's summary, or the projects.
    changed: watch::Sender<u64>,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// One scan at a time.
    scanning: tokio::sync::Mutex<()>,
    stop: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// A newer bana's tag, when one is out ([`upgrade`]).
    latest: Mutex<Option<String>>,
    /// What bana does about it, for people ([`Registry::latest_note`]).
    note: Mutex<Option<String>>,
    /// The machine's one build slot: the runner has it from picking a build to
    /// its end, and an upgrade while it runs.
    slot: tokio::sync::Mutex<()>,
    /// The machine's one issue at a time that Claude works on; an upgrade has it
    /// too, before the slot, as Claude's own rounds need builds.
    turn: Arc<Semaphore>,
}

/// A prefix, as bana.conf takes it: `^[a-z0-9][a-z0-9-]*$`.
pub fn valid_prefix(p: &str) -> bool {
    p.len() <= 40
        && p.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && p.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Registry {
    fn new(home: &Path, machine: Machine) -> Self {
        Self {
            home: home.to_path_buf(),
            computers: crate::computers::Computers::new(home, &machine.path),
            machine,
            run: Arc::new(Notify::new()),
            changed: watch::Sender::new(0),
            entries: Mutex::new(BTreeMap::new()),
            scanning: tokio::sync::Mutex::new(()),
            stop: watch::Sender::new(false),
            tasks: Mutex::new(Vec::new()),
            latest: Mutex::new(None),
            note: Mutex::new(None),
            slot: tokio::sync::Mutex::new(()),
            turn: Arc::new(Semaphore::new(1)),
        }
    }

    /// Starts every project added in `home` (each recovers what the last
    /// daemon left), then the runner and the minute's rescan.
    pub async fn start(home: &Path, machine: Machine) -> Arc<Self> {
        let r = Arc::new(Self::new(home, machine));
        r.scan_with(STAGGER).await;
        let tasks = vec![
            tokio::spawn(r.clone().runner()),
            tokio::spawn(r.clone().rescan()),
            tokio::spawn(r.clone().upgrade_check()),
        ];
        *locked(&r.tasks) = tasks;
        r
    }

    /// The daemons given, each running its own builds (tests).
    #[cfg(test)]
    pub(crate) fn of(daemons: Vec<Daemon>) -> Arc<Self> {
        let s = daemons[0].settings();
        let home = s.dir.parent().unwrap_or(&s.dir).to_path_buf();
        let machine = Machine {
            port: s.port,
            machine: s.machine.clone(),
            tray: false,
            home: s.home.clone(),
            home_set: s.home_set,
            recheck: s.recheck,
            path: s.path.clone(),
            command: None,
        };
        let r = Self::new(&home, machine);
        for d in daemons {
            let name = d.settings().dir.file_name().unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
            let entry = Entry {
                router: Some(crate::server::project_router(d.clone())),
                daemon: Ok(d),
                stamp: String::new(),
            };
            locked(&r.entries).insert(name, entry);
        }
        Arc::new(r)
    }

    /// Its other computers reached through `ssh`, a stand-in (tests).
    #[cfg(test)]
    pub(crate) fn with_ssh(self: Arc<Self>, ssh: &str) -> Arc<Self> {
        let mut r = Arc::into_inner(self).expect("not shared yet");
        r.computers = crate::computers::Computers::with_ssh(&r.home, &r.machine.path, ssh);
        Arc::new(r)
    }

    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    pub fn computers(&self) -> &Arc<crate::computers::Computers> {
        &self.computers
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Changes as they come: any project's summary, or the projects.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The projects' prefixes.
    pub fn prefixes(&self) -> Vec<String> {
        locked(&self.entries).keys().cloned().collect()
    }

    /// The projects that run, in order.
    pub fn daemons(&self) -> Vec<(String, Daemon)> {
        locked(&self.entries)
            .iter()
            .filter_map(|(p, e)| Some((p.clone(), e.daemon.as_ref().ok()?.clone())))
            .collect()
    }

    /// The projects that could not start (or start again now), and why.
    pub fn errors(&self) -> Vec<(String, String)> {
        locked(&self.entries)
            .iter()
            .filter_map(|(p, e)| Some((p.clone(), e.daemon.as_ref().err()?.clone())))
            .collect()
    }

    pub fn daemon(&self, prefix: &str) -> Option<Daemon> {
        locked(&self.entries)
            .get(prefix)?
            .daemon
            .as_ref()
            .ok()
            .cloned()
    }

    /// Project `prefix`'s routes: none for a project not added, its error
    /// for one that could not start.
    pub fn routes(&self, prefix: &str) -> Option<Result<Router, String>> {
        let entries = locked(&self.entries);
        let e = entries.get(prefix)?;
        Some(match (&e.daemon, &e.router) {
            (Ok(_), Some(r)) => Ok(r.clone()),
            (Err(why), _) => Err(why.clone()),
            (Ok(_), None) => Err("starting".into()),
        })
    }

    /// One row per project: what `bana list` and the page's picker show.
    pub fn rows(&self) -> Vec<Value> {
        locked(&self.entries)
            .iter()
            .map(|(prefix, e)| match &e.daemon {
                Ok(d) => {
                    let (s, sum) = (d.settings(), d.published());
                    json!({
                        "prefix": prefix, "repo": s.repo, "checkout": s.checkout,
                        "paused": sum.watcher.paused, "error": null, "queue": sum.queue.len(),
                        "running": sum.running.map(|b| json!({"id": b.id, "ref": b.git_ref})),
                        "last": sum.last.map(|b| json!({"id": b.id, "state": b.state, "ended_at": b.ended_at})),
                    })
                }
                Err(why) => {
                    let dir = self.home.join(prefix);
                    let kv = crate::fix::daemon_settings(&dir);
                    let get = |k: &str| kv.get(k).filter(|v| !v.is_empty()).cloned();
                    json!({
                        "prefix": prefix, "repo": get("repo"), "checkout": get("checkout"),
                        "paused": dir.join("daemon/paused").exists(), "error": why, "queue": 0,
                        "running": null, "last": null,
                    })
                }
            })
            .collect()
    }

    /// Reads the files again: starts a project added, starts again one whose
    /// settings changed or that could not start, stops one removed (its
    /// running build cancelled, not to run again), and reads each pause.
    pub async fn scan(&self) {
        self.scan_with(Duration::ZERO).await
    }

    /// `stagger`: how far apart the new projects' first fetches are.
    async fn scan_with(&self, stagger: Duration) {
        let _one = self.scanning.lock().await;
        let found = self.found();
        let gone: Vec<(String, Entry)> = {
            let mut entries = locked(&self.entries);
            let names: Vec<String> = entries
                .keys()
                .filter(|p| !found.contains_key(*p))
                .cloned()
                .collect();
            names
                .into_iter()
                .filter_map(|p| entries.remove(&p).map(|e| (p, e)))
                .collect()
        };
        for (prefix, e) in gone {
            if let Ok(d) = e.daemon {
                remove(&d).await;
                eprintln!("bana daemon: {prefix} was removed");
            }
        }
        let mut first = Duration::ZERO;
        for (prefix, text) in found {
            let old = {
                let mut entries = locked(&self.entries);
                match entries.get(&prefix) {
                    Some(e) if e.stamp == text && e.daemon.is_ok() => continue,
                    // Still listed while it starts again: its routes say so.
                    Some(_) => entries.insert(prefix.clone(), restarting()),
                    None => None,
                }
            };
            // Its settings changed: as a restart, its build is run again once,
            // by the new daemon only once the old one's build has ended.
            let said = match old {
                Some(Entry { daemon: Ok(d), .. }) => {
                    d.stop_fully().await;
                    None
                }
                Some(Entry {
                    daemon: Err(why), ..
                }) => Some(why),
                None => None,
            };
            let entry = self.open(&prefix, text, first, said.as_deref()).await;
            first += stagger;
            locked(&self.entries).insert(prefix, entry);
        }
        for (_, d) in self.daemons() {
            d.reload_paused();
        }
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        self.run.notify_one();
    }

    /// The projects' settings files: `<home>/<prefix>/daemon/settings`.
    fn found(&self) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        for e in std::fs::read_dir(&self.home)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == MACHINE_DIR || !valid_prefix(&name) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(e.path().join("daemon/settings")) {
                found.insert(name, text);
            }
        }
        found
    }

    /// `said`: why it could not start last time, not logged again.
    async fn open(
        &self,
        prefix: &str,
        stamp: String,
        first_poll: Duration,
        said: Option<&str>,
    ) -> Entry {
        let daemon = match Settings::load(&self.home, prefix) {
            Ok(s) => {
                let (run, changed) = (self.run.clone(), self.changed.clone());
                Daemon::start_in(s, run, changed, self.turn.clone(), first_poll).await
            }
            Err(e) => Err(e),
        };
        match &daemon {
            Ok(d) => eprintln!(
                "bana daemon: {prefix}: CI on push for {}",
                d.settings().repo
            ),
            Err(e) if said != Some(e.as_str()) => eprintln!("bana daemon: {prefix}: {e}"),
            Err(_) => {}
        }
        Entry {
            router: daemon
                .as_ref()
                .ok()
                .map(|d| crate::server::project_router(d.clone())),
            daemon,
            stamp,
        }
    }

    /// The projects, the one whose next build comes first in the machine's
    /// queue first ([`crate::watch::Request::place`]), those with none last.
    fn in_line(&self) -> Vec<(String, Daemon)> {
        let mut all = self.daemons();
        all.sort_by_cached_key(|(_, d)| {
            let place = d.next_place();
            (place.is_none(), place)
        });
        all
    }

    /// The machine's one queue: the build that runs, then every project's
    /// queued builds in the order they run, then those a pause or a branch
    /// they depend on holds. Each is
    /// the project's own row ([`crate::actlog::QueuedView`]) with its
    /// `prefix` and `state` (`running`, `queued` or `held`).
    pub fn queue(&self) -> Vec<Value> {
        let row = |prefix: &str, state: &str, view: Value| {
            let mut v = view;
            v["prefix"] = json!(prefix);
            v["state"] = json!(state);
            v
        };
        let mut rows = Vec::new();
        let (mut lines, mut held) = (Vec::new(), Vec::new());
        for (prefix, d) in self.daemons() {
            let sum = d.published();
            if let Some(b) = &sum.running {
                let queued_at = d.request(b.id).map(|r| r.queued_at);
                rows.push(row(
                    &prefix,
                    "running",
                    json!({"id": b.id, "ref": b.git_ref, "sha": b.sha, "tier": b.tier,
                        "trigger": b.trigger, "asked": b.asked, "job": b.job, "queued_at": queued_at,
                        "waiting": null}),
                ));
            }
            let mut line = VecDeque::new();
            for (r, held_by) in d.line() {
                if held_by.is_some() {
                    let view = json!(r.view(held_by));
                    held.push((r.queued_at, row(&prefix, "held", view)));
                } else {
                    let why = sum.queue.iter().find(|q| q.id == r.id);
                    let view = json!(r.view(why.and_then(|q| q.waiting.clone())));
                    line.push_back((r.place(), row(&prefix, "queued", view)));
                }
            }
            lines.push(line);
        }
        // Each project keeps its own order: the next is the first of the heads.
        while let Some(line) = lines
            .iter_mut()
            .filter(|l| !l.is_empty())
            .min_by_key(|l| l[0].0)
        {
            rows.extend(line.pop_front().map(|(_, v)| v));
        }
        held.sort_by_key(|(at, _)| *at);
        rows.extend(held.into_iter().map(|(_, v)| v));
        rows
    }

    /// Why no issue can be given out now: none waits, or Claude has one.
    fn no_issue(&self) -> Option<String> {
        for (_, d) in self.daemons() {
            if let Some(i) = d.running_issue() {
                let repo = &d.settings().repo;
                return Some(format!(
                    "Claude works on issue #{} of {repo} now.",
                    i.number
                ));
            }
        }
        if self.turn.available_permits() == 0 {
            return Some("bana is busy with an update of itself.".into());
        }
        let none = self.daemons().iter().all(|(_, d)| d.next_issue().is_none());
        none.then(|| "No issue waits for Claude.".into())
    }

    /// Claude Desktop's scheduled task looks for an issue ([`desk::hook`]):
    /// `why` there is none for it. Its first look has the projects read
    /// GitHub's labels at once.
    pub fn look(&self) -> Result<Value, String> {
        let first = desk::looked(&self.home).is_none();
        desk::look(&self.home)?;
        if first {
            for (_, d) in self.daemons() {
                d.poll_now();
            }
        }
        Ok(json!({ "why": self.no_issue() }))
    }

    /// Gives `who` the issue asked for first on the machine: what Claude is
    /// told, or `why` there is none. The session that has one gets it again.
    pub async fn next_issue(&self, who: Who) -> Result<Value, String> {
        if who.session.is_empty() {
            return Err("which session of Claude Desktop is this?".into());
        }
        if let Some((d, i)) = self.issue_of(&who.session) {
            if i.state == State::Running {
                return Ok(d.told(&i));
            }
        }
        let mut late = false;
        loop {
            let turn = self.turn.clone().try_acquire_owned();
            let next = self
                .daemons()
                .into_iter()
                .filter_map(|(_, d)| d.next_issue().map(|(at, n)| (at, n, d)))
                .min_by_key(|(at, n, _)| (*at, *n));
            let (Ok(turn), Some((at, n, d))) = (turn, next) else {
                let why = match late {
                    true => Some("No issue is left that Claude can work on.".into()),
                    false => self.no_issue(),
                };
                return Ok(json!({ "why": why.unwrap_or("Another session was faster.".into()) }));
            };
            if !Daemon::in_time(at, who.since) {
                return Ok(
                    json!({"why": "An issue came in after this session began, too late for its settings: the next session takes it."}),
                );
            }
            if let Some(told) = d.start_issue(n, who.clone(), turn).await {
                return Ok(told);
            }
            late = true;
        }
    }

    /// Claude stopped in `session` ([`Daemon::finish_issue`]): what to tell the
    /// owner there.
    pub async fn finish_issue(
        &self,
        session: &str,
        said: &str,
        failed: Option<String>,
    ) -> Result<Option<String>, String> {
        match self.issue_of(session) {
            Some((d, i)) => d.finish_issue(i.number, said, failed).await,
            None => Ok(None),
        }
    }

    /// The issue `session` has, or had last, and its project.
    fn issue_of(&self, session: &str) -> Option<(Daemon, crate::issue::Issue)> {
        let (dir, i) = desk::find(&self.home, session)?;
        let mut all = self.daemons().into_iter();
        let (_, d) = all.find(|(_, d)| d.settings().dir == dir)?;
        Some((d, i))
    }

    /// Runs the projects' builds one at a time, first in, first out: the
    /// first project in line whose queue may start runs its next build to
    /// its end, while the others' queues say they wait for it.
    async fn runner(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        loop {
            if *stop.borrow() {
                return;
            }
            // Held by an upgrade, which may restart bana.
            let slot = tokio::select! {
                s = self.slot.lock() => s,
                _ = stop.changed() => return,
            };
            let all = self.in_line();
            let mut ran = false;
            for (prefix, d) in &all {
                if *stop.borrow() {
                    return;
                }
                let Some((id, cancel)) = d.next_build().await else {
                    continue;
                };
                let why = format!("after {prefix} #{id}");
                let build = d.run_build(id, cancel);
                tokio::pin!(build);
                loop {
                    for (p, other) in self.daemons() {
                        if p != *prefix {
                            other.hold_for(&why);
                        }
                    }
                    tokio::select! {
                        _ = &mut build => break,
                        _ = self.run.notified() => {}
                    }
                }
                ran = true;
                break;
            }
            drop(slot);
            if !ran {
                tokio::select! {
                    _ = self.run.notified() => {}
                    _ = tokio::time::sleep(self.machine.recheck) => {}
                    _ = stop.changed() => return,
                }
            }
        }
    }

    async fn rescan(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(RESCAN) => {}
                _ = stop.changed() => return,
            }
            self.scan().await;
        }
    }

    /// A newer bana's tag (`v0.2.0`), when one is out.
    pub fn latest(&self) -> Option<String> {
        locked(&self.latest).clone()
    }

    /// What a release check found ([`upgrade::remember`]); the page and the
    /// menu bar hear of a change.
    pub fn found_latest(&self, found: &Result<Option<String>, String>) {
        if upgrade::remember(&self.latest, found) {
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// What bana does about the newer bana, or where it is stuck: `it installs
    /// itself once the build that runs ends`. None: the owner upgrades it.
    pub fn latest_note(&self) -> Option<String> {
        locked(&self.note).clone()
    }

    fn set_note(&self, note: Option<&str>) {
        // In JSON the shell reads with sed: no quote and no backslash.
        let note = note.map(|n| n.replace(['"', '\\'], "'"));
        if *locked(&self.note) != note {
            *locked(&self.note) = note;
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    /// Whether bana installs newer banas itself: a release's daemon, unless
    /// the owner turned it off.
    pub fn upgrades_itself(&self) -> bool {
        let env = |k| std::env::var(k).ok();
        let home = &self.machine.home;
        self.machine.command.is_some()
            && !upgrade::off(home, env("BANA_RELEASES").as_deref())
            && !upgrade::by_hand(home, env("BANA_AUTO_UPGRADE").as_deref())
    }

    /// Asks whether a newer bana is out ([`upgrade::waits`]), and installs it.
    /// A failure to ask is one line in the log, until it answers again.
    async fn upgrade_check(self: Arc<Self>) {
        if let Some(a) = upgrade::upgraded(&self.machine.home, env!("CARGO_PKG_VERSION")) {
            eprintln!("bana daemon: updated itself to {} (was {})", a.tag, a.from);
        }
        let every = std::env::var("BANA_UPGRADE_EVERY").ok();
        let (mut wait, every) = upgrade::waits(every.as_deref());
        let env = std::env::var("BANA_RELEASES").ok();
        let Some(releases) = upgrade::releases(env.as_deref()) else {
            return;
        };
        let mut stop = self.stop.subscribe();
        let mut said = None;
        let mut failed: Option<(String, Instant)> = None;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stop.changed() => return,
            }
            wait = every;
            if upgrade::off(&self.machine.home, env.as_deref()) {
                self.set_note(None);
                continue;
            }
            let found =
                upgrade::check(&releases, &self.machine.path, env!("CARGO_PKG_VERSION")).await;
            let error = found.as_ref().err().cloned();
            if let Some(e) = error.as_ref().filter(|_| said.is_none()) {
                eprintln!("bana daemon: is a newer bana out? {e}");
            }
            said = error;
            self.found_latest(&found);
            let Some(tag) = self.latest() else {
                self.set_note(None);
                continue;
            };
            let waits = |(t, at): &(String, Instant)| *t == tag && at.elapsed() < upgrade::RETRY;
            if !self.upgrades_itself() {
                self.set_note(None);
            } else if let Some(why) = upgrade::refused(&self.machine.home, &tag) {
                self.set_note(Some(&why));
            } else if !failed.as_ref().is_some_and(waits) {
                tokio::select! {
                    // Stopping: by the upgrade, or by the owner.
                    _ = stop.changed() => return,
                    why = self.upgrade(&tag) => if let Some(why) = why {
                        eprintln!("bana daemon: {tag} did not install itself: {why}");
                        self.set_note(Some(&format!("it did not install itself ({why}): bana tries again within the hour")));
                        failed = Some((tag, Instant::now()));
                    },
                }
            }
        }
    }

    /// Installs `tag` between two builds, and not while Claude works on an
    /// issue: takes the build slot (the queue waits, on disk), then runs `bana upgrade`, which restarts this daemon.
    /// Why, when it did not; None when the owner turned it off meanwhile.
    async fn upgrade(&self, tag: &str) -> Option<String> {
        let command = self.machine.command.as_deref()?;
        let _turn = match self.turn.try_acquire() {
            Ok(turn) => turn,
            Err(_) => {
                self.set_note(Some(
                    "it installs itself once Claude is done with the issue it works on",
                ));
                self.turn.acquire().await.ok()?
            }
        };
        self.set_note(Some("it installs itself once the build that runs ends"));
        let _slot = self.slot.lock().await;
        while self.daemons().iter().any(|(_, d)| d.publishing()) {
            self.set_note(Some("it installs itself once a release is published"));
            tokio::time::sleep(self.machine.recheck).await;
        }
        if !self.upgrades_itself() {
            self.set_note(None);
            return None;
        }
        self.set_note(Some("it installs itself now"));
        for (_, d) in self.daemons() {
            d.hold_for(&format!("bana installs {tag}"));
        }
        eprintln!("bana daemon: installing {tag}");
        Some(upgrade::run(command, tag, &self.machine, env!("CARGO_PKG_VERSION")).await)
    }

    /// Stops every project (a running build ends, and runs again once at
    /// the next start), then the runner.
    pub async fn shutdown(&self) {
        let _ = self.stop.send(true);
        let stopping: Vec<JoinHandle<()>> = self
            .daemons()
            .into_iter()
            .map(|(_, d)| tokio::spawn(async move { d.shutdown().await }))
            .collect();
        for s in stopping {
            let _ = s.await;
        }
        let tasks = std::mem::take(&mut *locked(&self.tasks));
        for t in tasks {
            let _ = tokio::time::timeout(Duration::from_secs(10), t).await;
        }
    }
}

/// A project removed: its running build ends as removed (so a later add does
/// not run it again), then it lets go of its daemon.lock once that build has
/// ended.
async fn remove(d: &Daemon) {
    d.stop_with(REMOVED).await;
}

/// A project between its old daemon and its new one.
fn restarting() -> Entry {
    Entry {
        daemon: Err("restarting".into()),
        router: None,
        stamp: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actlog::BuildState;
    use crate::daemon::tests::{finished, poll, until, Project, FIXTURES};

    /// Stand-in `bana` for all the projects: logs each build's start and
    /// end (`<prefix>-<id>`), waits while `hold` exists, replays the fixture.
    /// Its `--list` says so in `listing`, and waits while `holdlist` exists.
    const BANA: &str = r#"ctl='CTL'; fx='FX'
[[ $1 == ci ]] || exit 0
shift
f=$(cat "$BANA_PROJECT_ROOT/fixture")
if [[ $1 == --list ]]; then
  echo "$BANA_BUILD" >>"$ctl/listing"
  while [[ -e $ctl/holdlist ]]; do sleep 0.05; done
  grep -v '^time=' "$fx/$f.list"; exit 0; fi
trap 'echo "end $BANA_BUILD" >>"$ctl/order"; exit 130' INT
echo "start $BANA_BUILD" >>"$ctl/order"
while [[ -e $ctl/hold ]]; do sleep 0.05; done
while IFS= read -r line; do
  case $line in '{'*) printf '%s\n' "$line" ;; *) printf '%s\n' "$line" >&2 ;; esac
done <"$fx/$f.jsonl"
echo "end $BANA_BUILD" >>"$ctl/order"
"#;

    /// A home with projects added, and the machine's settings: the first
    /// project's stand-ins, but `bana`, which is theirs together.
    struct Home {
        home: PathBuf,
        ctl: PathBuf,
        p: Vec<Project>,
    }

    impl Home {
        fn new(name: &str, projects: &[&str]) -> Self {
            let home =
                std::env::temp_dir().join(format!("bana-registry-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            let ctl = home.join("ctl");
            std::fs::create_dir_all(home.join(MACHINE_DIR)).unwrap();
            std::fs::create_dir_all(&ctl).unwrap();
            let p: Vec<Project> = projects.iter().map(|n| Project::new_in(n, &home)).collect();
            let script = ctl.join("bana");
            let body = BANA
                .replace("CTL", &ctl.to_string_lossy())
                .replace("FX", FIXTURES);
            std::fs::write(&script, body).unwrap();
            let bin = p[0].root.join("bin");
            let machine = format!(
                "host = t\nlogin = me\nhome = {h}\npath = {path}\ngit = {b}/git\ngh = {b}/gh\ndocker = {b}/docker\nscript = {s}\nretry = 50ms\nrecheck = 50ms\ngrace = 500ms\nladder = 400ms 400ms\nladder_short = 200ms 200ms\n",
                h = home.display(),
                path = std::env::var("PATH").unwrap(),
                b = bin.display(),
                s = script.display(),
            );
            std::fs::write(home.join(MACHINE_DIR).join("settings"), machine).unwrap();
            let h = Self { home, ctl, p };
            for i in 0..h.p.len() {
                h.add(i, "");
            }
            h
        }

        /// `bana add`: the project's settings.
        fn add(&self, i: usize, extra: &str) {
            let p = &self.p[i];
            std::fs::create_dir_all(p.dir.join("daemon")).unwrap();
            let text = format!(
                "repo = o/r\nprefix = {}\ntiers = quick nightly\ndaemon.poll = 3600\n{extra}",
                p.prefix
            );
            std::fs::write(p.dir.join("daemon/settings"), text).unwrap();
        }

        async fn start(&self) -> Arc<Registry> {
            Registry::start(&self.home, Machine::load(&self.home).unwrap()).await
        }

        fn hold(&self, on: bool) {
            let hold = self.ctl.join("hold");
            if on {
                std::fs::write(hold, "").unwrap();
            } else {
                let _ = std::fs::remove_file(hold);
            }
        }

        fn order(&self) -> Vec<String> {
            std::fs::read_to_string(self.ctl.join("order"))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect()
        }

        fn remove(self) {
            let _ = std::fs::remove_dir_all(&self.home);
            for p in self.p {
                p.remove();
            }
        }
    }

    const TOKEN: &str = "ci0123456789abcdef0123456789abcd";

    /// One request to the daemon's router: its status and body.
    async fn call(app: &Router, method: &str, path: &str, token: bool) -> (u16, String) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let mut b = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8470");
        if token {
            b = b.header("authorization", format!("Bearer {TOKEN}"));
        }
        let r = app
            .clone()
            .oneshot(b.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let code = r.status().as_u16();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        (code, String::from_utf8_lossy(&body).into_owned())
    }

    fn row<'a>(rows: &'a [Value], prefix: &str) -> &'a Value {
        rows.iter().find(|r| r["prefix"] == prefix).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_build_at_a_time_first_in_first_out() {
        let h = Home::new("line", &["ta", "tb"]);
        let r = h.start().await;
        let (pa, pb) = (&h.p[0], &h.p[1]);
        assert_eq!(r.prefixes(), [pa.prefix.clone(), pb.prefix.clone()]);
        let (a, b) = (r.daemon(&pa.prefix).unwrap(), r.daemon(&pb.prefix).unwrap());
        // The first fetches only record the heads.
        poll(&a).await;
        poll(&b).await;

        // Queued times are in seconds: a push in each of four.
        let later = || tokio::time::sleep(Duration::from_millis(1100));
        h.hold(true);
        pa.commit("pass", "a1");
        pa.push("main");
        poll(&a).await;
        until("a's first build", || a.running().is_some()).await;
        later().await;
        pa.commit("pass", "a2");
        pa.push("side");
        poll(&a).await;
        later().await;
        pb.commit("pass", "b1");
        pb.push("main");
        poll(&b).await;
        later().await;
        pa.commit("pass", "a3");
        pa.push("more");
        poll(&a).await;
        let after = format!("after {} #1", pa.prefix);
        until("b to wait for a", || {
            b.published().queue.first().and_then(|q| q.waiting.clone()) == Some(after.clone())
        })
        .await;
        let rows = r.rows();
        assert_eq!(row(&rows, &pa.prefix)["running"]["id"], 1, "{rows:?}");
        assert_eq!(row(&rows, &pb.prefix)["queue"], 1, "{rows:?}");
        let line = |r: &Registry| -> Vec<(String, u64, String)> {
            let text = |v: &Value| v.as_str().unwrap().to_string();
            r.queue()
                .iter()
                .map(|v| {
                    (
                        text(&v["prefix"]),
                        v["id"].as_u64().unwrap(),
                        text(&v["state"]),
                    )
                })
                .collect()
        };
        let at = |p: &Project, id: u64, state: &str| (p.prefix.clone(), id, state.to_string());
        assert_eq!(
            line(&r),
            [
                at(pa, 1, "running"),
                at(pa, 2, "queued"),
                at(pb, 1, "queued"),
                at(pa, 3, "queued")
            ]
        );
        // Run now goes to the front, of every project's; a pause holds the
        // pushes of the project it is on, and no other's.
        let now = b.run_now("main", "nightly", None).unwrap();
        a.set_paused(true);
        assert_eq!(
            line(&r),
            [
                at(pa, 1, "running"),
                at(pb, now, "queued"),
                at(pb, 1, "queued"),
                at(pa, 2, "held"),
                at(pa, 3, "held")
            ]
        );
        a.set_paused(false);
        h.hold(false);
        for (d, id) in [(&a, 1), (&a, 2), (&a, 3), (&b, 1), (&b, now)] {
            assert_eq!(finished(d, id).await.build.state, BuildState::Success);
        }
        // Never two at once, and in the order they came.
        let order = h.order();
        let who: Vec<&str> = order
            .iter()
            .filter_map(|l| l.strip_prefix("start "))
            .collect();
        let want = [(pa, 1), (pb, now), (pa, 2), (pb, 1), (pa, 3)]
            .map(|(p, id)| format!("{}-{id}", p.prefix));
        assert_eq!(who, want, "{order:?}");
        for pair in order.chunks(2) {
            let started = pair[0].strip_prefix("start ").unwrap();
            assert_eq!(pair[1], format!("end {started}"), "{order:?}");
        }
        assert!(r.queue().is_empty());
        r.shutdown().await;
        h.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_upgrade_runs_between_two_builds_and_the_queue_goes_on_after_one_that_failed() {
        use std::os::unix::fs::PermissionsExt;
        let h = Home::new("upgrade", &["ua"]);
        // `bana upgrade`, as it fails: in the order file, while `holdup` exists.
        let command = h.ctl.join("command");
        let script = format!(
            "#!/bin/bash\necho \"$1 $2\" >>'{c}/order'\nwhile [[ -e '{c}/holdup' ]]; do sleep 0.05; done\necho 'say \"no\"' >\"$BANA_UPGRADE_LOG\"\necho 'end upgrade' >>'{c}/order'\n",
            c = h.ctl.display()
        );
        std::fs::write(&command, script).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        let settings = h.home.join(MACHINE_DIR).join("settings");
        let text = std::fs::read_to_string(&settings).unwrap();
        std::fs::write(
            &settings,
            format!("{text}command = {}\n", command.display()),
        )
        .unwrap();
        let r = h.start().await;
        assert!(r.upgrades_itself());
        let p = &h.p[0];
        let d = r.daemon(&p.prefix).unwrap();
        poll(&d).await;
        h.hold(true);
        for (branch, name) in [("main", "u1"), ("side", "u2")] {
            p.commit("pass", name);
            p.push(branch);
            poll(&d).await;
        }
        until("the first build", || d.running().is_some()).await;

        std::fs::write(h.ctl.join("holdup"), "").unwrap();
        // Claude works on an issue: its rounds still build, so it goes first.
        let claude = r.turn.clone().acquire_owned().await.unwrap();
        let up = tokio::spawn({
            let r = r.clone();
            async move { r.upgrade("v9.9.9").await }
        });
        until("the upgrade to wait", || r.latest_note().is_some()).await;
        assert!(r.latest_note().unwrap().contains("once Claude"));
        drop(claude);
        until("the upgrade to wait for the build", || {
            r.latest_note().unwrap().contains("once the build")
        })
        .await;
        h.hold(false);
        assert_eq!(finished(&d, 1).await.build.state, BuildState::Success);
        until("the upgrade", || {
            r.latest_note().unwrap() == "it installs itself now"
        })
        .await;
        // The next build waits for it, and says so.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(d.running().is_none());
        let why = d.published().queue[0].waiting.clone();
        assert_eq!(why.as_deref(), Some("bana installs v9.9.9"));
        std::fs::remove_file(h.ctl.join("holdup")).unwrap();
        assert_eq!(up.await.unwrap().as_deref(), Some("say \"no\""));
        assert_eq!(finished(&d, 2).await.build.state, BuildState::Success);
        let id = |n: u64| format!("{}-{n}", p.prefix);
        assert_eq!(
            h.order(),
            [
                format!("start {}", id(1)),
                format!("end {}", id(1)),
                "upgrade v9.9.9".into(),
                "end upgrade".into(),
                format!("start {}", id(2)),
                format!("end {}", id(2)),
            ]
        );
        r.set_note(Some("say \"no\" \\"));
        assert_eq!(r.latest_note().as_deref(), Some("say 'no' '"), "for sed");
        // Turned off meanwhile: nothing runs.
        std::fs::write(h.home.join(upgrade::BY_HAND), "").unwrap();
        assert!(!r.upgrades_itself());
        assert_eq!(r.upgrade("v9.9.9").await, None);
        assert_eq!(r.latest_note(), None);
        assert_eq!(h.order().len(), 6);
        r.shutdown().await;
        h.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn projects_come_and_go_and_one_that_cannot_start_stops_no_other() {
        let h = Home::new("scan", &["sa", "sb"]);
        // Added, but its clone is gone.
        let broken = h.home.join("sc");
        std::fs::create_dir_all(broken.join("daemon")).unwrap();
        std::fs::write(broken.join("daemon/settings"), "repo = o/c\nprefix = sc\n").unwrap();
        std::fs::write(broken.join("daemon/paused"), "").unwrap();
        let r = h.start().await;
        let (pa, pb) = (&h.p[0], &h.p[1]);
        let rows = r.rows();
        let c = row(&rows, "sc");
        assert!(c["error"].as_str().unwrap().contains("no clone"), "{c}");
        assert_eq!((&c["repo"], &c["paused"]), (&json!("o/c"), &json!(true)));
        assert!(r.daemon("sc").is_none());
        let errors = r.errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].0 == "sc" && errors[0].1.contains("no clone"),
            "{errors:?}"
        );
        assert!(matches!(r.routes("sc"), Some(Err(_))) && r.routes("sd").is_none());
        assert_eq!(row(&rows, &pb.prefix)["error"], Value::Null);

        let b = r.daemon(&pb.prefix).unwrap();
        poll(&b).await;
        pb.commit("pass", "b1");
        pb.push("main");
        poll(&b).await;
        assert_eq!(finished(&b, 1).await.build.state, BuildState::Success);

        // A changed settings file starts its project again; the rest stay.
        let a = r.daemon(&pa.prefix).unwrap();
        h.add(0, "daemon.poll = 3599\n");
        r.scan().await;
        assert!(!r.daemon(&pa.prefix).unwrap().same(&a));
        assert!(r.daemon(&pb.prefix).unwrap().same(&b));
        // A pause from the shell is read at the scan.
        std::fs::write(pb.dir.join("daemon/paused"), "").unwrap();
        r.scan().await;
        assert!(b.paused());
        std::fs::remove_file(pb.dir.join("daemon/paused")).unwrap();
        r.scan().await;
        assert!(!b.paused());

        // Removed mid-build: cancelled, never run again, its lock let go.
        h.hold(true);
        pb.commit("pass", "b2");
        pb.push("main");
        poll(&b).await;
        let started = format!("start {}-2", pb.prefix);
        until("b's build", || h.order().contains(&started)).await;
        std::fs::remove_file(pb.dir.join("daemon/settings")).unwrap();
        r.scan().await;
        assert!(r.daemon(&pb.prefix).is_none());
        assert!(!r.prefixes().contains(&pb.prefix));
        h.hold(false);
        h.add(1, "");
        r.scan().await;
        let b = r.daemon(&pb.prefix).expect("its daemon.lock is free");
        let rec = finished(&b, 2).await;
        assert_eq!(
            (rec.build.state, rec.build.reason.as_deref()),
            (BuildState::Error, Some(REMOVED))
        );
        let s = b.published();
        assert!(s.queue.is_empty() && s.running.is_none(), "{s:?}");
        assert_eq!(s.last.map(|l| l.id), Some(2));
        r.shutdown().await;
        h.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removed_before_act_ran_is_not_run_again() {
        let h = Home::new("prep", &["pa"]);
        let r = h.start().await;
        let p = &h.p[0];
        let d = r.daemon(&p.prefix).unwrap();
        poll(&d).await;
        let holdlist = h.ctl.join("holdlist");
        std::fs::write(&holdlist, "").unwrap();
        p.commit("pass", "a1");
        p.push("main");
        poll(&d).await;
        let listing = h.ctl.join("listing");
        until("its bana ci --list", || listing.exists()).await;
        std::fs::remove_file(p.dir.join("daemon/settings")).unwrap();
        let scan = tokio::spawn({
            let r = r.clone();
            async move { r.scan().await }
        });
        // Its cancel, then the stop, go in the same turn as it leaves the list.
        until("the removal", || r.daemon(&p.prefix).is_none()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::remove_file(&holdlist).unwrap();
        scan.await.unwrap();
        assert!(r.daemon(&p.prefix).is_none() && r.prefixes().is_empty());
        h.add(0, "");
        r.scan().await;
        let d = r.daemon(&p.prefix).unwrap();
        let rec = finished(&d, 1).await;
        assert_eq!(
            (rec.build.state, rec.build.reason.as_deref()),
            (BuildState::Error, Some(REMOVED))
        );
        let s = d.published();
        assert!(s.queue.is_empty() && s.running.is_none(), "{s:?}");
        assert!(h.order().is_empty(), "act never ran: {:?}", h.order());
        r.shutdown().await;
        h.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_project_starting_again_waits_for_its_build_and_stays_listed() {
        let h = Home::new("again", &["ga"]);
        let r = h.start().await;
        let p = &h.p[0];
        let access = Arc::new(crate::guard::Access::loopback(TOKEN, 8470, &["/ci/v1/"]));
        let app = crate::server::daemon_router(r.clone(), access);
        let d = r.daemon(&p.prefix).unwrap();
        poll(&d).await;
        let holdlist = h.ctl.join("holdlist");
        std::fs::write(&holdlist, "").unwrap();
        p.commit("pass", "a1");
        p.push("main");
        poll(&d).await;
        let listing = h.ctl.join("listing");
        until("its bana ci --list", || listing.exists()).await;
        // Its settings change while its build is checked out.
        h.add(0, "daemon.poll = 3599\n");
        let scan = tokio::spawn({
            let r = r.clone();
            async move { r.scan().await }
        });
        until("the restart", || r.daemon(&p.prefix).is_none()).await;
        let rows = r.rows();
        assert_eq!(row(&rows, &p.prefix)["error"], "restarting", "{rows:?}");
        let (code, v) = call(&app, "GET", &format!("/ci/v1/p/{}/local", p.prefix), true).await;
        assert_eq!(code, 503, "{v}");
        assert!(v.contains("restarting"), "{v}");
        // The old daemon holds on until its build has ended.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!scan.is_finished());
        assert!(d.running().is_some());
        std::fs::remove_file(&holdlist).unwrap();
        scan.await.unwrap();
        let d2 = r.daemon(&p.prefix).unwrap();
        assert!(!d2.same(&d));
        // Queued again as it was, and run once, by the new daemon.
        let rec = finished(&d2, 1).await;
        assert_eq!(rec.build.state, BuildState::Success);
        let started = format!("start {}-1", p.prefix);
        let order = h.order();
        assert_eq!(
            order.iter().filter(|l| **l == started).count(),
            1,
            "{order:?}"
        );
        r.shutdown().await;
        h.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn each_projects_routes_are_under_its_prefix() {
        let h = Home::new("routes", &["ra", "rb"]);
        let broken = h.home.join("rc");
        std::fs::create_dir_all(broken.join("daemon")).unwrap();
        std::fs::write(broken.join("daemon/settings"), "repo = o/c\nprefix = rc\n").unwrap();
        let r = h.start().await;
        let access = Arc::new(crate::guard::Access::loopback(TOKEN, 8470, &["/ci/v1/"]));
        let app = crate::server::daemon_router(r.clone(), access);
        let (pa, pb) = (&h.p[0].prefix, &h.p[1].prefix);
        let a = r.daemon(pa).unwrap();
        poll(&a).await;
        h.p[0].commit("pass", "a1");
        h.p[0].push("main");
        poll(&a).await;
        finished(&a, 1).await;

        let get = |path: String, token: bool| {
            let app = app.clone();
            async move { call(&app, "GET", &path, token).await }
        };
        let (code, v) = get(format!("/ci/v1/p/{pa}/builds/1"), true).await;
        assert_eq!(code, 200, "{v}");
        assert_eq!(serde_json::from_str::<Value>(&v).unwrap()["id"], 1);
        assert_eq!(get(format!("/ci/v1/p/{pb}/builds/1"), true).await.0, 404);
        let (_, v) = get(format!("/ci/v1/p/{pa}/builds?limit=0"), true).await;
        let v: Value = serde_json::from_str(&v).unwrap();
        assert_eq!(v["builds"], json!([]), "the query goes along");
        let (_, v) = get(format!("/ci/v1/p/{pb}/local"), true).await;
        let v: Value = serde_json::from_str(&v).unwrap();
        assert_eq!((&v["prefix"], &v["port"]), (&json!(pb), &json!(8470)));
        let (code, v) = get("/ci/v1/p/nope/local".into(), true).await;
        assert_eq!(code, 404);
        assert!(v.contains("no project nope"), "{v}");
        let (code, v) = get("/ci/v1/p/rc/local".into(), true).await;
        assert_eq!(code, 503);
        assert!(v.contains("rc: no clone"), "{v}");
        assert_eq!(get(format!("/ci/v1/p/{pa}/builds/1"), false).await.0, 401);
        assert_eq!(get("/ci/v1/projects".into(), false).await.0, 401);

        let (code, v) = get("/ci/v1/health".into(), false).await;
        assert_eq!(code, 200);
        let v: Value = serde_json::from_str(&v).unwrap();
        assert_eq!(
            (&v["daemon"], &v["global"], &v["port"], &v["projects"]),
            (
                &json!(true),
                &json!(true),
                &json!(8470),
                &json!([pa, pb, "rc"])
            )
        );
        // One project a line, for the shell.
        let (code, text) = get("/ci/v1/projects".into(), true).await;
        assert_eq!(code, 200);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!((lines.len(), lines[0], lines[4]), (5, "[", "]"), "{text}");
        let a: Value = serde_json::from_str(lines[1].trim_end_matches(',')).unwrap();
        assert_eq!(
            (
                &a["prefix"],
                &a["repo"],
                &a["paused"],
                &a["queue"],
                &a["error"]
            ),
            (
                &json!(pa),
                &json!("o/r"),
                &json!(false),
                &json!(0),
                &Value::Null
            )
        );
        assert_eq!(
            (&a["last"]["id"], &a["last"]["state"]),
            (&json!(1), &json!("success"))
        );
        assert_eq!(a["running"], Value::Null);
        // A rescan, then the rows: rc is removed.
        std::fs::remove_dir_all(&broken).unwrap();
        let (code, text) = call(&app, "POST", "/ci/v1/projects", true).await;
        assert_eq!(code, 200);
        let rows: Vec<Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(rows.len(), 2, "{text}");
        r.shutdown().await;
        h.remove();
    }
}
