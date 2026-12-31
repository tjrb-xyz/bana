//! The daemon's side of the issues handed to Claude ([`crate::issue`]).
//!
//! The watcher takes them ([`Shared::take_issues`]): after each fetch, every
//! open issue with the label that may be worked on gets an `issue.json`, and
//! its label off, which is how GitHub shows bana has it. There it waits for a
//! session of Claude Desktop ([`crate::desk`]): the registry gives each the
//! issue asked for first on the machine ([`Daemon::start_issue`]), one at a
//! time, beside the build queue: Claude's rounds are builds like any fix's.
//! When Claude is done ([`Daemon::finish_issue`]) the branch is pushed and its
//! draft pull request opened, or Claude's last words are a comment.
//!
//! The session is not the daemon's: it goes on while bana restarts. One that
//! ends before Claude is done leaves the issue to the next, once.

use super::*;
use crate::desk;
use crate::issue::{self, Asked, Issue, State as Work};
use tokio::sync::OwnedSemaphorePermit;

/// The longest a session may take for an issue: then the next issue's turn
/// comes.
const RUN_MAX: i64 = 3 * 3600;
/// Settings written when an issue is taken reach a session that begins this
/// much later (seconds).
const SETTLE: i64 = 3;

/// A session of Claude Desktop that asks for an issue.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Who {
    pub session: String,
    /// bana's MCP server in it, and when that started (Unix seconds).
    pub pid: u32,
    pub since: i64,
}

/// What the watcher remembers of the issues while the daemon runs.
#[derive(Debug, Default)]
pub(super) struct Seen {
    /// Those left as they were, and when GitHub last said they changed: they
    /// keep their label, and the page says why.
    refused: BTreeMap<String, String>,
    /// The repository has the label.
    label: bool,
}

impl Daemon {
    /// bana's home, where the projects are.
    pub fn home(&self) -> &Path {
        self.0.home()
    }

    /// The issues taken here, the last asked for first, for the page.
    pub fn issues(&self) -> Vec<Value> {
        let s = &self.0.settings;
        issue::all(&s.dir)
            .into_iter()
            .map(|i| {
                let mut v = json!(i);
                v["fix"] = json!(issue::name(i.number));
                v["url"] = json!(format!("https://github.com/{}/issues/{}", s.repo, i.number));
                v
            })
            .collect()
    }

    /// The issue that waits longest: when it was asked for, and its number.
    pub fn next_issue(&self) -> Option<(i64, u64)> {
        issue::all(&self.0.settings.dir)
            .into_iter()
            .filter(|i| i.state == Work::Queued)
            .map(|i| (i.asked_at, i.number))
            .min()
    }

    /// The issue Claude works on here.
    pub fn running_issue(&self) -> Option<Issue> {
        issue::all(&self.0.settings.dir)
            .into_iter()
            .find(|i| i.state == Work::Running)
    }

    /// Whether a session that began at `since` has the settings for an issue
    /// asked for at `at`.
    pub fn in_time(at: i64, since: i64) -> bool {
        at + SETTLE <= since
    }

    /// Gives issue `n` to `who`: what Claude is told. None: it is not worked
    /// on, and GitHub says why. `turn` is held until Claude is done.
    pub async fn start_issue(&self, n: u64, who: Who, turn: OwnedSemaphorePermit) -> Option<Value> {
        let s = &self.0;
        match s.ready_issue(n, &who).await {
            Ok(v) => {
                eprintln!("bana daemon: issue #{n}: Claude works on it");
                tokio::spawn(s.clone().watch_issue(n, Some(turn)));
                Some(v)
            }
            Err(why) => {
                let label = s.settings.issue_label.as_deref().unwrap_or("");
                let said = format!(
                    "Claude did not work on this: {why}{}",
                    issue::ask_again(label)
                );
                let why = match s.say(n, &said, None).await {
                    Ok(()) => why,
                    Err(e) => format!("{why} (and no comment said so: {e})"),
                };
                s.end_issue(n, Some(why), |_| {});
                None
            }
        }
    }

    /// What Claude was told about the issue `session` has, again.
    pub fn told(&self, i: &Issue) -> Value {
        let state = issue::state_dir(&self.0.settings.dir, i.number);
        std::fs::read(state.join("told.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Claude stopped, in the session that has or had issue `n`: what came of
    /// it goes on GitHub. `failed`: what stopped it, when it was not done. What
    /// to tell the owner in the session; none when there is nothing new, as
    /// after a question they asked there later.
    pub async fn finish_issue(
        &self,
        n: u64,
        said: &str,
        failed: Option<String>,
    ) -> Result<Option<String>, String> {
        self.0.finish_issue(n, said, failed).await
    }

    /// Takes issue `n` from its session; what Claude committed is still pushed.
    pub async fn stop_issue(&self, n: u64) -> Result<(), String> {
        let s = &self.0;
        if !issue::running(&s.settings.dir, &issue::name(n)) {
            return Err(format!("Claude does not work on issue #{n} now"));
        }
        s.finish_issue(n, "", Some("the owner stopped it".into()))
            .await?;
        s.issue(n, |i| i.stopped = true);
        Ok(())
    }
}

impl Shared {
    // ---- the watcher's part ------------------------------------------------------------

    /// Takes each open issue labelled `label`, once Claude Desktop looks for
    /// them.
    pub(super) async fn take_issues(&self, label: &str, seen: &mut Seen) -> Result<(), String> {
        let s = &self.settings;
        if s.login.is_empty() {
            return Err(
                "gh's account is not known, so bana cannot tell whose issues are yours: bana daemon install"
                    .into(),
            );
        }
        if desk::looked(self.home()).is_none() {
            return Ok(()); // no session of Claude Desktop asks for them yet
        }
        if !seen.label {
            seen.label = self.make_label(label).await;
        }
        let left = issue::all(&s.dir).into_iter();
        for (n, l) in left.filter_map(|i| Some((i.number, i.label?))) {
            self.unlabel_issue(n, &l).await?;
        }
        // The label is a word (Settings::parse), so it needs no quoting here.
        let path = format!(
            "repos/{}/issues?state=open&labels={label}&sort=created&direction=asc&per_page=100",
            s.repo
        );
        let query = r#".[] | select(.pull_request | not) | "\(.number) \(.updated_at)""#;
        let listing = self.gh_api(&["--paginate", &path, "--jq", query]).await?;
        for (n, at) in listing.lines().filter_map(|l| l.split_once(' ')) {
            let Ok(number) = n.parse::<u64>() else {
                continue;
            };
            // Labelled again while Claude works: its turn comes after.
            let busy = issue::load(&s.dir, number)
                .is_some_and(|i| matches!(i.state, Work::Queued | Work::Running));
            if busy || seen.refused.get(n).is_some_and(|then| then == at) {
                continue;
            }
            match self.asked(number, label).await? {
                Err(why) => {
                    eprintln!("bana daemon: issue #{n} not taken: {why}");
                    seen.refused.insert(n.into(), at.into());
                    let place = format!("issue #{n}");
                    let mut inner = self.lock();
                    let inner = &mut *inner;
                    let said = |k: &Skipped| k.git_ref == place && k.why == why;
                    if !inner.state.skipped.iter().any(said) {
                        skipped(&mut inner.state, place, String::new(), &why);
                        self.save_state(&inner.state);
                        self.publish(inner);
                    }
                }
                Ok(asked) => self.take_issue(number, label, asked).await?,
            }
        }
        Ok(())
    }

    /// Makes the label in the repository, so the owner only has to pick it.
    /// Whether that is settled: GitHub has it, or will not have it from bana.
    async fn make_label(&self, label: &str) -> bool {
        let path = format!("repos/{}/labels", self.settings.repo);
        let name = format!("name={label}");
        let about = "description=Claude works on it, on the owner's machine (bana)";
        let args = [
            "-X",
            "POST",
            &path,
            "-f",
            &name,
            "-f",
            "color=d97757",
            "-f",
            about,
        ];
        // 422: it is there already.
        self.gh_api(&args)
            .await
            .map_or_else(|e| e.contains("HTTP 4"), |_| true)
    }

    /// Queues issue `n`, and says so on GitHub.
    async fn take_issue(&self, n: u64, label: &str, asked: Asked) -> Result<(), String> {
        let s = &self.settings;
        {
            let _inner = self.lock();
            let before = issue::load(&s.dir, n).unwrap_or_default();
            let i = Issue {
                number: n,
                title: asked.title,
                state: Work::Queued,
                asked_at: now(),
                label: Some(label.into()),
                pull: before.pull,
                tip: before.tip,
                ..Issue::default()
            };
            issue::save(&s.dir, &i)?;
        }
        self.write_desk()?;
        eprintln!("bana daemon: issue #{n} taken for Claude");
        let path = format!("repos/{}/issues/{n}/reactions", s.repo);
        let _ = self
            .gh_api(&["-X", "POST", &path, "-f", "content=eyes"])
            .await;
        self.unlabel_issue(n, label).await
    }

    async fn unlabel_issue(&self, n: u64, label: &str) -> Result<(), String> {
        self.unlabel(&n.to_string(), label).await?;
        self.issue(n, |i| i.label = None);
        Ok(())
    }

    /// What GitHub says of issue `n`: its text, or why it is not worked on.
    /// Err: GitHub did not say.
    async fn asked(&self, n: u64, label: &str) -> Result<Result<Asked, String>, String> {
        let s = &self.settings;
        let (owner, name) = s.repo.split_once('/').unwrap_or_default();
        let vars = [
            format!("query={}", issue::QUERY),
            format!("owner={owner}"),
            format!("name={name}"),
            format!("n={n}"),
        ];
        let [query, owner, name, number] = vars.each_ref().map(String::as_str);
        let said = self
            .gh_api(&[
                "graphql", "-f", query, "-f", owner, "-f", name, "-F", number,
            ])
            .await?;
        let v = serde_json::from_str(&said).map_err(|e| format!("issue #{n}: {e}"))?;
        Ok(issue::read(&v, &s.login, label))
    }

    /// Changes issue `n`'s file; its writers hold the lock.
    fn issue(&self, n: u64, change: impl FnOnce(&mut Issue)) -> Option<Issue> {
        let inner = self.lock();
        let mut i = issue::load(&self.settings.dir, n)?;
        change(&mut i);
        if let Err(e) = issue::save(&self.settings.dir, &i) {
            eprintln!("bana daemon: {e}");
        }
        self.publish(&inner);
        Some(i)
    }

    /// bana's folder for Claude Desktop, with this project's issues.
    pub(super) fn write_desk(&self) -> Result<(), String> {
        let manager = std::env::current_exe().map_err(|e| e.to_string())?;
        desk::write(self.home(), &manager, &self.home_dir())
    }

    fn home(&self) -> &Path {
        let dir = &self.settings.dir;
        dir.parent().unwrap_or(dir)
    }

    fn home_dir(&self) -> PathBuf {
        PathBuf::from(self.settings.env.get("HOME").cloned().unwrap_or_default())
    }

    // ---- a session's work --------------------------------------------------------------

    /// At the start: the issues whose session is still there stay its, and the
    /// others wait for the next.
    pub(super) async fn recover_issues(self: &Arc<Self>) {
        for i in issue::all(&self.settings.dir) {
            if i.state != Work::Running {
                continue;
            }
            tokio::spawn(self.clone().watch_issue(i.number, None));
        }
        if let Err(e) = self.write_desk() {
            eprintln!("bana daemon: {e}");
        }
    }

    /// Holds `turn` while issue `n` is its session's: until Claude is done, the
    /// session ends, or the time is up.
    async fn watch_issue(self: Arc<Self>, n: u64, mut turn: Option<OwnedSemaphorePermit>) {
        let mut stop = self.stop.subscribe();
        while !*stop.borrow() {
            if turn.is_none() {
                turn = self.turn.clone().try_acquire_owned().ok();
            }
            let Some(i) = issue::load(&self.settings.dir, n) else {
                break;
            };
            if i.state != Work::Running {
                break;
            }
            let why = if !self.has_session(&i).await {
                if i.attempts < 2 {
                    eprintln!("bana daemon: issue #{n}: its session ended; the next one goes on");
                    self.issue(n, |i| {
                        if i.state == Work::Running {
                            (i.state, i.session) = (Work::Queued, None);
                            (i.pid, i.pid_start) = (None, None);
                        }
                    });
                    break;
                }
                Some("its session in Claude Desktop ended, for the second time")
            } else if now() - i.started_at.unwrap_or_default() > RUN_MAX {
                Some("it took longer than 3 hours")
            } else {
                None
            };
            if let Some(why) = why {
                if let Err(e) = self.finish_issue(n, "", Some(why.into())).await {
                    eprintln!("bana daemon: issue #{n}: {e}");
                }
                break;
            }
            tokio::select! {
                _ = self.issues.notified() => {}
                _ = tokio::time::sleep(self.settings.recheck) => {}
                _ = stop.changed() => {}
            }
        }
        drop(turn);
    }

    /// Whether bana's MCP server in issue `i`'s session still runs.
    async fn has_session(&self, i: &Issue) -> bool {
        let (Some(pid), Some(start)) = (i.pid, &i.pid_start) else {
            return false;
        };
        if !alive(pid) {
            return false;
        }
        // Another program has the number since; ps may also have failed.
        let at = started(&self.settings.path, pid).await;
        at.is_empty() || at == *start
    }

    /// Issue `n`'s worktree and brief, for `who`: what Claude is told.
    async fn ready_issue(&self, n: u64, who: &Who) -> Result<Value, String> {
        let s = &self.settings;
        let label = s.issue_label.clone().unwrap_or_default();
        // Read again: it may have changed since it was taken.
        let asked = self.asked(n, &label).await??;
        let heads = self.lock().state.heads.clone();
        let head = heads
            .get(&format!("refs/heads/{}", asked.base))
            .cloned()
            .ok_or(format!("{} is not fetched yet", asked.base))?;
        let pull = match desk::work(&s.dir, n) {
            Some(f) => self.pull(&f.branch).await?,
            None => None,
        };
        let over = pull.is_some_and(|(open, _)| !open);
        let p = fix::Prepare::for_daemon(s, fix::Source::Issue(n)).map_err(|e| e.to_string())?;
        let ready = {
            let (asked, heads) = (asked.clone(), heads.clone());
            let pushed = move |b: &str| heads.get(&format!("refs/heads/{b}")).cloned();
            tokio::task::spawn_blocking(move || issue::prepare(&p, &asked, &head, pushed, over))
                .await
                .map_err(|e| format!("the worktree: {e}"))?
                .map_err(|e| e.to_string())?
        };
        let f = &ready.fix;
        let told = json!({
            "number": n,
            "repo": s.repo,
            "worktree": f.worktree,
            "branch": f.branch,
            "do": ready.how,
            "issue": ready.brief,
        });
        let file = issue::state_dir(&s.dir, n).join("told.json");
        write_json(&file, &told).map_err(|e| format!("{}: {e}", file.display()))?;
        // What GitHub has of the branch: what bana pushed last, or what it
        // fetched since; else where the branch began.
        let before = issue::load(&s.dir, n).unwrap_or_default().tip;
        let fetched = heads.get(&format!("refs/heads/{}", f.branch));
        let mut tip = (self.commits_since(f, &f.sha).await?, f.sha.clone());
        for sha in [Some(&before), fetched].into_iter().flatten() {
            if let (false, Ok(new)) = (sha.is_empty(), self.commits_since(f, sha).await) {
                tip = tip.min((new, sha.clone()));
            }
        }
        let start = started(&s.path, who.pid).await;
        self.issue(n, |i| {
            i.state = Work::Running;
            i.attempts += 1;
            i.started_at = Some(now());
            i.session = Some(who.session.clone());
            (i.pid, i.pid_start) = (Some(who.pid), Some(start));
            (i.title, i.base, i.tip) = (asked.title, asked.base, tip.1);
        });
        Ok(told)
    }

    async fn finish_issue(
        &self,
        n: u64,
        said: &str,
        failed: Option<String>,
    ) -> Result<Option<String>, String> {
        let _one = self.finishing.lock().await;
        let i = issue::load(&self.settings.dir, n).ok_or(format!("no issue #{n} here"))?;
        let running = i.state == Work::Running;
        if i.stopped || i.state == Work::Queued {
            return Ok(None);
        }
        let done = self.show_issue(&i, said, failed.as_deref()).await;
        let (mut why, tip, pull) = match done {
            Ok(None) => return Ok(None),
            Ok(Some((tip, pull))) => (failed, tip, pull),
            Err(e) => {
                let label = self.settings.issue_label.as_deref().unwrap_or("");
                let words = format!(
                    "Claude worked on this, and bana could not put it here: {e}{}",
                    issue::ask_again(label)
                );
                let e = match self.say(n, &words, None).await {
                    Ok(()) => e,
                    Err(also) => format!("{e} (and no comment said so: {also})"),
                };
                (Some(e), None, None)
            }
        };
        let message = match (&why, &pull) {
            (Some(why), _) => format!("Issue #{n} is not finished: {why}. GitHub has the rest."),
            (None, Some(url)) => format!("bana put it on GitHub: {url}"),
            (None, None) => format!("bana put the answer on issue #{n}."),
        };
        if !running {
            why = i.why;
        }
        self.end_issue(n, why, |i| {
            i.tip = tip.unwrap_or(std::mem::take(&mut i.tip));
            i.pull = pull.or(i.pull.take());
        });
        Ok(Some(message))
    }

    /// Issue `n` is done, or why it is not.
    fn end_issue(&self, n: u64, why: Option<String>, change: impl FnOnce(&mut Issue)) {
        let why = why.map(|w| fix::cut_words(&w, 300));
        if let Some(w) = &why {
            eprintln!("bana daemon: issue #{n}: {w}");
        }
        self.issue(n, |i| {
            i.state = match why {
                None => Work::Done,
                Some(_) => Work::Failed,
            };
            (i.pid, i.pid_start) = (None, None);
            i.ended_at = Some(now());
            i.why = why;
            change(i);
        });
        self.issues.notify_waiters();
    }

    /// Puts what came of issue `i` on GitHub: the commits not pushed yet and
    /// their pull request, or a comment. The branch's commit, and the pull
    /// request's page; none when a session whose work is done has nothing new.
    #[allow(clippy::type_complexity)]
    async fn show_issue(
        &self,
        i: &Issue,
        said: &str,
        failed: Option<&str>,
    ) -> Result<Option<(Option<String>, Option<String>)>, String> {
        let (s, n) = (&self.settings, i.number);
        let label = s.issue_label.as_deref().unwrap_or("");
        let f = desk::work(&s.dir, n).ok_or("its worktree's record is gone")?;
        let said = match failed {
            Some(why) => issue::stopped(why, said),
            None => said.to_string(),
        };
        let mut said = issue::public(&said, Some(&f), &self.home_dir());
        let new = self.commits_since(&f, &i.tip).await?;
        if new == 0 {
            if i.state != Work::Running {
                return Ok(None);
            }
            if said.is_empty() {
                said = "Claude ended without a word and without a change.".into();
            }
            if self.dirty(&f).await {
                said.push_str("\n\nIts changes so far passed no full CI run, so they are not pushed. They are on the owner's machine, and so is its session, in Claude Desktop.");
            }
            if failed.is_some() {
                said.push_str(&issue::ask_again(label));
            }
            self.say(n, &said, Some(&f)).await?;
            return Ok(Some((None, None)));
        }
        let open = self.pull(&f.branch).await?.filter(|(open, _)| *open);
        self.push_issue(&f).await?;
        let args = ["rev-parse", &format!("refs/heads/{}", f.branch)];
        let o = self
            .output(&s.git, &args, Path::new(&f.checkout), 60)
            .await?;
        let tip = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let url = match open {
            Some((_, url)) => {
                let commits = if new == 1 {
                    "a commit".to_string()
                } else {
                    format!("{new} commits")
                };
                let said = format!("{commits} more on {url}\n\n{said}");
                self.say(n, &said, Some(&f)).await?;
                url
            }
            None => self.open_pull(&f, i, &said).await?,
        };
        eprintln!("bana daemon: issue #{n}: {url}");
        // The push is built as any other.
        self.poll.notify_one();
        Ok(Some((Some(tip), Some(url))))
    }

    /// How many commits fix `f`'s branch has after `tip`.
    async fn commits_since(&self, f: &fix::Fix, tip: &str) -> Result<u64, String> {
        let s = &self.settings;
        let range = format!("{tip}..refs/heads/{}", f.branch);
        let args = ["rev-list", "--count", &range];
        let o = self
            .output(&s.git, &args, Path::new(&f.checkout), 60)
            .await?;
        if !o.status.success() {
            return Err(failure(&o));
        }
        let n = String::from_utf8_lossy(&o.stdout);
        n.trim().parse().map_err(|_| format!("git rev-list: {n}"))
    }

    /// Whether its worktree has changes not committed.
    async fn dirty(&self, f: &fix::Fix) -> bool {
        let (git, path) = (self.settings.git.clone(), self.settings.path.clone());
        let f = f.clone();
        tokio::task::spawn_blocking(move || {
            fix::check_worktree(&f).is_ok()
                && fix::run_git(
                    &git,
                    Some(&path),
                    Path::new(&f.worktree),
                    &["status", "--porcelain"],
                    60,
                )
                .is_ok_and(|o| !o.trim().is_empty())
        })
        .await
        .unwrap_or(false)
    }

    // ---- GitHub ------------------------------------------------------------------------

    /// The newest pull request of `branch`: whether it is open, and its page.
    async fn pull(&self, branch: &str) -> Result<Option<(bool, String)>, String> {
        let repo = &self.settings.repo;
        let owner = repo.split('/').next().unwrap_or("");
        let path = format!(
            "repos/{repo}/pulls?head={owner}:{}&state=all&sort=created&direction=desc&per_page=1",
            url_encode(branch)
        );
        let query = r#".[] | "\(.state) \(.html_url)""#;
        let said = self.gh_api(&[&path, "--jq", query]).await?;
        Ok(said
            .lines()
            .next()
            .and_then(|l| l.split_once(' '))
            .map(|(state, url)| (state == "open", url.to_string())))
    }

    /// Pushes fix `f`'s branch from the checkout, as the daemon fetches: with
    /// gh's sign-in, and without the owner's hooks, which may ask something.
    async fn push_issue(&self, f: &fix::Fix) -> Result<(), String> {
        let refs = format!("refs/heads/{0}:refs/heads/{0}", f.branch);
        let cred = self.credentials();
        let mut args: Vec<&str> = cred.iter().map(String::as_str).collect();
        args.extend([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "url.https://github.com/.insteadOf=git@github.com:",
            "-c",
            "url.https://github.com/.insteadOf=ssh://git@github.com/",
            "push",
            "-q",
            "origin",
            &refs,
        ]);
        let git = &self.settings.git;
        let o = self.output(git, &args, Path::new(&f.checkout), 300).await?;
        if o.status.success() {
            return Ok(());
        }
        Err(format!("{} could not be pushed: {}", f.branch, failure(&o)))
    }

    /// Opens the draft pull request; a plain one where the repository's plan
    /// has no drafts. Its page.
    async fn open_pull(&self, f: &fix::Fix, i: &Issue, said: &str) -> Result<String, String> {
        let path = format!("repos/{}/pulls", self.settings.repo);
        let title = fix::cut_words(&i.title, 200);
        let fields = [
            format!("title={title}"),
            format!("head={}", f.branch),
            format!("base={}", i.base),
            format!("body={}", issue::pull_text(i.number, said)),
        ];
        let mut args = vec!["-X", "POST", path.as_str(), "--jq", ".html_url"];
        for field in &fields {
            args.extend(["-f", field]);
        }
        let draft = [&args[..], &["-F", "draft=true"]].concat();
        let made = match self.gh_api(&draft).await {
            Err(e) if e.contains("Draft pull requests are not supported") => {
                self.gh_api(&args).await
            }
            made => made,
        };
        made.map(|url| url.trim().to_string())
            .map_err(|e| format!("{} is pushed, but no pull request: {e}", f.branch))
    }

    /// Comments on issue `n`, three tries.
    async fn say(&self, n: u64, said: &str, f: Option<&fix::Fix>) -> Result<(), String> {
        let path = format!("repos/{}/issues/{n}/comments", self.settings.repo);
        let said = issue::public(said, f, &self.home_dir());
        let body = format!("body={}", issue::comment(&said));
        let args = ["-X", "POST", &path, "-f", &body, "--jq", ".html_url"];
        let mut wait = self.settings.retry;
        for _ in 0..2 {
            if self.gh_api(&args).await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(wait).await;
            wait *= 4;
        }
        self.gh_api(&args).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tests::{finished, git, poll, snapshot, start_with, until, Project};
    use crate::registry::Registry;

    /// Stand-in `gh` for issues: `issues` lists the labelled ones (`12
    /// 2026-…` a line), `issue.12` is GitHub's answer about one, and `pulls`
    /// lists the branch's pull requests; taking the label off and opening a
    /// pull request change them. `gh-no-drafts`: the plan has none. What it is
    /// asked to write goes to `posts`, a blank line after each; making the
    /// label to `labels`.
    const GH: &str = r#"#!/bin/sh
ctl='CTL'
post() { for a in "$@"; do printf '%s\n' "$a"; done >>"$ctl/posts"; echo >>"$ctl/posts"; }
case "$*" in
  'auth token') echo gho_fromgh ;;
  'api graphql '*) echo graphql >>"$ctl/asked"; for a in "$@"; do case $a in n=*) cat "$ctl/issue.${a#n=}" ;; esac; done ;;
  *'/issues?'*'labels='*) cat "$ctl/issues" 2>/dev/null ;;
  *'/pulls?head='*) cat "$ctl/pulls" 2>/dev/null ;;
  *'-X DELETE '*'/labels/'*)
    post "$@"
    n=${4#*/issues/}; n=${n%%/*}
    grep -v "^$n " "$ctl/issues" >"$ctl/issues.new"; mv "$ctl/issues.new" "$ctl/issues" ;;
  *'-X POST repos/o/r/labels '*)
    echo "$*" >>"$ctl/labels"
    echo 'gh: Validation Failed (HTTP 422)' >&2; exit 1 ;;
  *'-X POST '*'/pulls '*)
    case "$*" in *draft=true*) [ -e "$ctl/gh-no-drafts" ] && {
      echo 'gh: Draft pull requests are not supported in this repository. (HTTP 422)' >&2; exit 1; } ;; esac
    post "$@"; u="https://github.com/o/r/pull/13"; echo "open $u" >"$ctl/pulls"; echo "$u" ;;
  *'-X POST '*) case "$*" in *statuses*) ;; *) post "$@" ;; esac ;;
esac
exit 0
"#;

    fn set_up(name: &str) -> (Project, Settings) {
        let p = Project::new(name);
        let ctl = p.flag("");
        let ctl = ctl.to_string_lossy();
        let path = p.root.join("bin/gh");
        std::fs::write(&path, GH.replace("CTL", ctl.trim_end_matches('/'))).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The owner's name on commit_fix's commits.
        for (k, v) in [("user.name", "Ada"), ("user.email", "ada@example.com")] {
            git(p.checkout(), &["config", k, v]);
        }
        let s = p.settings(&format!("checkout = {}\n", p.checkout().display()));
        // The owner made the scheduled task.
        desk::look(p.dir.parent().unwrap()).unwrap();
        (p, s)
    }

    /// A session of Claude Desktop: its MCP server is a `sleep`.
    struct Session {
        name: String,
        server: std::process::Child,
    }

    impl Session {
        fn new(name: &str) -> Self {
            Self {
                name: name.into(),
                server: std::process::Command::new("sleep")
                    .arg("600")
                    .spawn()
                    .unwrap(),
            }
        }

        /// next_issue, in this session.
        async fn next(&self, r: &Registry) -> Value {
            let who = Who {
                session: self.name.clone(),
                pid: self.server.id(),
                since: now() + SETTLE,
            };
            r.next_issue(who).await.unwrap()
        }

        /// Its Stop hook, with Claude's last words.
        async fn stop(&self, r: &Registry, said: &str) -> Option<String> {
            r.finish_issue(&self.name, said, None).await.unwrap()
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = self.server.kill();
            let _ = self.server.wait();
        }
    }

    /// Issue 12, by `author`, labelled by the owner, with their comments.
    fn ask(p: &Project, author: &str, comments: &[&str]) {
        let nodes: Vec<Value> = comments
            .iter()
            .map(|c| json!({"body": c, "createdAt": "2026-12-01T10:00:00Z", "author": {"login": "me"}, "editor": null}))
            .collect();
        let v = json!({"data": {"repository": {"defaultBranchRef": {"name": "main"}, "issue": {
            "title": "Add a dark theme", "body": "To the settings page.", "state": "OPEN",
            "author": {"login": author}, "editor": null, "comments": {"nodes": nodes},
            "timelineItems": {"nodes": [
                {"__typename": "LabeledEvent", "actor": {"login": "me"}, "label": {"name": "claude"}},
            ]},
        }}}});
        std::fs::write(p.flag("issue.12"), v.to_string()).unwrap();
        std::fs::write(p.flag("issues"), "12 2026-12-01T10:00:00Z\n").unwrap();
    }

    /// The watcher takes issue 12 (its labels come after its fetch).
    async fn taken(d: &Daemon) {
        poll(d).await;
        until("issue 12 to wait", || {
            issue::load(&d.settings().dir, 12)
                .is_some_and(|i| i.state == Work::Queued && i.label.is_none())
        })
        .await;
    }

    fn issue(d: &Daemon) -> Issue {
        issue::load(&d.settings().dir, 12).unwrap()
    }

    fn comments(p: &Project) -> usize {
        p.read("posts").matches("/issues/12/comments\n").count()
    }

    /// What run_jobs and commit_fix do for Claude.
    async fn test_and_commit(p: &Project, d: &Daemon, change: &str) -> (Record, String) {
        let wt = p.dir.join("fix/issue-12");
        std::fs::write(wt.join("theme"), change).unwrap();
        let snap = snapshot(p, &wt, "issue-12", "pass");
        let r = d
            .ask_round("issue-12", &snap, None, false)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let id = r["builds"][0]["id"].as_u64().unwrap();
        let rec = finished(d, id).await;
        let s = d.settings();
        let c = fix::commit_green(&s.dir, "issue-12", &s.git, None, "A dark theme", true);
        (rec, c.unwrap().commit)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_labelled_issue_becomes_a_draft_pull_request() {
        let (p, s) = set_up("issue");
        let d = start_with(s).await;
        let r = Registry::of(vec![d.clone()]);
        let base = git(p.checkout(), &["rev-parse", "HEAD"]);
        ask(&p, "me", &["Follow the system."]);
        assert_eq!(r.look().unwrap()["why"], "No issue waits for Claude.");
        taken(&d).await;

        // Taken: seen, its label off, and the task's next look goes on.
        let posts = p.read("posts");
        assert!(
            posts.contains("/issues/12/reactions\n-f\ncontent=eyes"),
            "{posts}"
        );
        assert!(
            posts.contains("-X\nDELETE\nrepos/o/r/issues/12/labels/claude"),
            "{posts}"
        );
        assert!(p.read("labels").contains("name=claude"));
        assert_eq!(r.look().unwrap()["why"], Value::Null);

        // A session that began before the issue came has no settings for it.
        let one = Session::new("one");
        let who = Who {
            session: "one".into(),
            pid: one.server.id(),
            since: issue(&d).asked_at,
        };
        let v = r.next_issue(who).await.unwrap();
        assert!(v["why"].as_str().unwrap().contains("too late"), "{v}");
        assert_eq!(issue(&d).state, Work::Queued);

        let told = one.next(&r).await;
        assert_eq!(
            (&told["number"], &told["repo"]),
            (&json!(12), &json!("o/r"))
        );
        for part in [
            "Add a dark theme",
            "To the settings page.",
            "Follow the system.",
        ] {
            assert!(told["issue"].as_str().unwrap().contains(part), "{told}");
        }
        for part in ["run_jobs", "5 such rounds", "issue #12 of o/r"] {
            assert!(
                told["do"].as_str().unwrap().contains(part),
                "{part}: {told}"
            );
        }
        assert_eq!(d.issues()[0]["state"], "running");
        // The worktree is main's commit, on its own branch.
        let wt = p.dir.join("fix/issue-12");
        assert_eq!(told["worktree"], json!(wt.canonicalize().unwrap()));
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base);
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            "refs/heads/bana/issue-12"
        );
        // The session gets it again; another waits, and so does the task.
        assert_eq!(one.next(&r).await, told);
        let two = Session::new("two");
        let busy = "Claude works on issue #12 of o/r now.";
        assert_eq!(two.next(&r).await["why"], busy);
        assert_eq!(r.look().unwrap()["why"], busy);
        assert_eq!(issue(&d).attempts, 1);
        // It cannot be dropped while Claude works there.
        let e = fix::drop_fix(&p.dir, "issue-12", "git", None, true, true).unwrap_err();
        assert!(e.to_string().contains("works on issue-12 now"), "{e}");

        // A round is every job of the tier: no -j; offline, as any round.
        let (rec, commit) = test_and_commit(&p, &d, "dark").await;
        assert_eq!(rec.build.state, BuildState::Success);
        assert_eq!(rec.request.git_ref, "refs/heads/bana/issue-12");
        let argv = p.read(&format!("argv.{}", rec.request.id));
        assert!(
            !argv.contains("-j\n") && argv.contains("--action-offline-mode"),
            "{argv}"
        );
        let said = format!(
            "The theme is in {}/theme.",
            told["worktree"].as_str().unwrap()
        );
        assert_eq!(
            one.stop(&r, &said).await.unwrap(),
            "bana put it on GitHub: https://github.com/o/r/pull/13"
        );

        let i = issue(&d);
        assert_eq!((i.state, &i.why), (Work::Done, &None));
        assert_eq!(i.pull.as_deref(), Some("https://github.com/o/r/pull/13"));
        let origin = p.root.join("origin.git");
        assert_eq!(
            git(&origin, &["rev-parse", "refs/heads/bana/issue-12"]),
            commit
        );
        let posts = p.read("posts");
        for part in [
            "repos/o/r/pulls\n",
            "title=Add a dark theme\n",
            "head=bana/issue-12\n",
            "base=main\n",
            "draft=true\n",
            "body=The theme is in theme.\n",
            "Closes #12\n",
        ] {
            assert!(posts.contains(part), "{part}: {posts}");
        }
        assert_eq!(comments(&p), 0, "the pull request says it all: {posts}");
        // The push is built as any other.
        until("the push's build", || {
            let inner = d.0.lock();
            inner
                .records
                .values()
                .any(|r| r.request.sha == commit && r.request.is_whole())
        })
        .await;

        // The owner goes on in the session: an answer stays there, and a new
        // commit goes to the pull request.
        assert_eq!(one.stop(&r, "It is the system's theme.").await, None);
        assert_eq!(p.read("posts"), posts);
        test_and_commit(&p, &d, "dark, and tidy").await;
        assert!(one.stop(&r, "Tidier.").await.is_some());
        assert!(p
            .read("posts")
            .contains("a commit more on https://github.com/o/r/pull/13\n\nTidier."));

        // Asked again: more commits on the same branch and pull request.
        ask(&p, "me", &["Follow the system.", "Darker."]);
        taken(&d).await;
        let told = two.next(&r).await;
        assert!(
            told["issue"].as_str().unwrap().contains("Darker."),
            "{told}"
        );
        assert!(
            told["do"]
                .as_str()
                .unwrap()
                .contains("2 commits of your earlier work"),
            "{told}"
        );
        let (_, more) = test_and_commit(&p, &d, "darker").await;
        two.stop(&r, "Darker now.").await.unwrap();
        assert_eq!(
            git(&origin, &["rev-parse", "refs/heads/bana/issue-12"]),
            more
        );
        let posts = p.read("posts");
        assert!(
            posts.contains("a commit more on https://github.com/o/r/pull/13\n\nDarker now."),
            "{posts}"
        );
        assert_eq!(posts.matches("repos/o/r/pulls\n").count(), 1);

        // Merged, and asked once more: a new branch from main.
        std::fs::write(p.flag("pulls"), "closed https://github.com/o/r/pull/13\n").unwrap();
        ask(&p, "me", &[]);
        p.set("gh-no-drafts", true);
        taken(&d).await;
        let three = Session::new("three");
        assert_eq!(three.next(&r).await["branch"], "bana/issue-12-2");
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            "refs/heads/bana/issue-12-2"
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base);
        test_and_commit(&p, &d, "light").await;
        three.stop(&r, "Light.").await.unwrap();
        let posts = p.read("posts");
        assert!(
            posts.contains("head=bana/issue-12-2\n"),
            "without drafts, a plain one: {posts}"
        );
        assert_eq!(p.read("labels").lines().count(), 1, "made once");
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_or_a_failure_is_a_comment() {
        let (p, s) = set_up("answer");
        let d = start_with(s).await;
        let r = Registry::of(vec![d.clone()]);
        ask(&p, "me", &[]);
        taken(&d).await;
        let one = Session::new("one");
        one.next(&r).await;
        let said = one.stop(&r, "It follows the system already.").await;
        assert_eq!(said.unwrap(), "bana put the answer on issue #12.");
        let i = issue(&d);
        assert_eq!((i.state, i.pull, i.why), (Work::Done, None, None));
        let posts = p.read("posts");
        assert!(
            posts.contains("repos/o/r/issues/12/comments\n-f\nbody=<!-- bana -->\nIt follows the system already.\n"),
            "{posts}"
        );
        assert!(!posts.contains("repos/o/r/pulls\n"));

        // Changes that passed no full run stay here, and the comment says so.
        ask(&p, "me", &[]);
        taken(&d).await;
        let two = Session::new("two");
        two.next(&r).await;
        std::fs::write(p.dir.join("fix/issue-12/theme"), "half").unwrap();
        let why = Some("rate_limit".to_string());
        let said = r.finish_issue("two", "", why).await.unwrap().unwrap();
        assert!(said.contains("is not finished: rate_limit"), "{said}");
        assert_eq!(issue(&d).state, Work::Failed);
        let posts = p.read("posts");
        for part in [
            "Claude stopped before it was done: rate_limit.",
            "passed no full CI run",
            "The label `claude` asks again.",
        ] {
            assert!(posts.contains(part), "{part}: {posts}");
        }

        // One that cannot be worked on any more: GitHub says why, and the
        // session is told that none is left.
        ask(&p, "me", &[]);
        taken(&d).await;
        ask(&p, "eve", &[]);
        let three = Session::new("three");
        let v = three.next(&r).await;
        assert_eq!(v["why"], "No issue is left that Claude can work on.");
        assert_eq!(issue(&d).state, Work::Failed);
        assert!(p
            .read("posts")
            .contains("Claude did not work on this: eve opened it"));
        assert_eq!(comments(&p), 3);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_issue_of_someone_elses_is_left_alone() {
        let (p, s) = set_up("stranger");
        let looked = desk::folder(p.dir.parent().unwrap()).join("looked");
        std::fs::remove_file(&looked).unwrap();
        let d = start_with(s).await;
        // No scheduled task yet: nothing is asked of GitHub.
        ask(&p, "me", &[]);
        poll(&d).await;
        poll(&d).await;
        assert!(d.issues().is_empty() && !p.flag("asked").exists() && !p.flag("labels").exists());

        ask(&p, "eve", &[]);
        let r = Registry::of(vec![d.clone()]);
        r.look().unwrap();
        for _ in 0..3 {
            poll(&d).await;
        }
        until("a word on why", || !d.skipped().is_empty()).await;
        assert_eq!(
            (d.skipped()[0].git_ref.as_str(), d.skipped()[0].why.as_str()),
            (
                "issue #12",
                "eve opened it, and Claude works only on issues me opened"
            )
        );
        assert_eq!(d.skipped().len(), 1);
        assert_eq!(p.read("posts"), "", "the label stays, and nobody is told");
        assert_eq!(
            p.read("asked").lines().count(),
            1,
            "asked once until it changes"
        );
        assert!(d.issues().is_empty());

        // Paused: the owner's own waits with its label. (A poll's labels come
        // after its fetch: the second poll says the first is through.)
        d.set_paused(true);
        poll(&d).await;
        poll(&d).await;
        ask(&p, "me", &[]);
        std::fs::write(p.flag("issues"), "12 2026-12-02T10:00:00Z\n").unwrap();
        poll(&d).await;
        poll(&d).await;
        assert!(d.issues().is_empty());
        d.set_paused(false);
        taken(&d).await;
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_outlives_bana_and_an_issue_its_session() {
        let (p, s) = set_up("restart");
        let d = start_with(s.clone()).await;
        ask(&p, "me", &[]);
        taken(&d).await;
        let one = Session::new("one");
        one.next(&Registry::of(vec![d.clone()])).await;
        d.shutdown().await;

        // bana starts again: the session still has its issue.
        let d = start_with(s).await;
        let r = Registry::of(vec![d.clone()]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(issue(&d).session.as_deref(), Some("one"));
        assert!(one.next(&r).await["do"].is_string());

        // It ends too early: the next goes on, and after that it is over.
        drop(one);
        until("the issue to wait again", || {
            issue(&d).state == Work::Queued
        })
        .await;
        assert_eq!(comments(&p), 0);
        let two = Session::new("two");
        assert!(two.next(&r).await["do"].is_string());
        assert_eq!(issue(&d).attempts, 2);
        drop(two);
        until("the issue to fail", || issue(&d).state == Work::Failed).await;
        assert!(p.read("posts").contains("for the second time"));

        // The owner stops one: its session has nothing to say any more.
        ask(&p, "me", &[]);
        taken(&d).await;
        let three = Session::new("three");
        three.next(&r).await;
        assert!(d.stop_issue(13).await.is_err());
        d.stop_issue(12).await.unwrap();
        let i = issue(&d);
        assert!(i.stopped && i.state == Work::Failed);
        assert!(i.why.unwrap().contains("the owner stopped it"));
        assert_eq!(comments(&p), 2);
        assert_eq!(three.stop(&r, "Done.").await, None);
        assert_eq!(comments(&p), 2);
        assert!(d.stop_issue(12).await.is_err(), "it is over");
        d.shutdown().await;
        p.remove();
    }
}
