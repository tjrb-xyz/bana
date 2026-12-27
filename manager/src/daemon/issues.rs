//! The daemon's side of the issues handed to Claude Code ([`crate::issue`]).
//!
//! The watcher takes them ([`Shared::take_issues`]): after each fetch, every
//! open issue with the label that may be worked on gets an `issue.json`, and
//! its label off, which is how GitHub shows bana has it. The issuer
//! ([`Shared::issuer`]) works on them in the order they were asked for, one
//! Claude Code at a time on this machine, beside the build queue: Claude's
//! rounds are builds like any fix's. Then the branch is pushed and its draft
//! pull request opened, or Claude's last words are a comment.
//!
//! A run the daemon's end cut short starts once more at the next start.

use super::*;
use crate::issue::{self, Asked, Ended, Issue, Ready, State as Work};

/// The longest a run may take: its turns and budget end it long before.
const RUN_MAX: Duration = Duration::from_secs(3 * 3600);
/// Where Claude Code's installers put it, when it is not on the daemon's PATH.
const CLAUDE_AT: &[&str] = &[
    "~/.local/bin/claude",
    "/opt/homebrew/bin/claude",
    "/usr/local/bin/claude",
];

/// Why a run has nothing to show.
enum Cut {
    /// The daemon stops: the next one runs it again.
    Daemon,
    Failed(String),
}

impl From<String> for Cut {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl Daemon {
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

    /// Stops Claude Code on issue `n`; what it committed is still pushed.
    pub fn stop_issue(&self, n: u64) -> Result<(), String> {
        if !issue::running(&self.0.settings.dir, &issue::name(n)) {
            return Err(format!("Claude Code does not work on issue #{n} now"));
        }
        self.0.issue_stop.notify_waiters();
        Ok(())
    }

    /// Opens issue `n`'s session in Claude Desktop, in its worktree.
    pub async fn open_issue(&self, n: u64) -> Result<(), String> {
        let s = &self.0;
        let i = issue::load(&s.settings.dir, n).ok_or(format!("no issue #{n} here"))?;
        if i.state == Work::Running {
            return Err(format!("Claude Code still works on issue #{n}"));
        }
        let id = i
            .session
            .ok_or(format!("issue #{n} has no session to open"))?;
        let wt = s.settings.dir.join("fix").join(issue::name(n));
        if !wt.is_dir() {
            return Err(format!("{}: the worktree is gone", wt.display()));
        }
        let args = ["--desktop", "--resume", id.as_str()];
        let o = s.output(&s.claude()?, &args, &wt, 60).await?;
        if o.status.success() {
            Ok(())
        } else {
            Err(failure(&o))
        }
    }
}

impl Shared {
    // ---- the watcher's part ------------------------------------------------------------

    /// Takes each open issue labelled `label`. `refused` remembers, while the
    /// daemon runs, which it left as they were when GitHub last said they
    /// changed: those keep their label, and the page says why.
    pub(super) async fn take_issues(
        &self,
        label: &str,
        refused: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        let s = &self.settings;
        if s.login.is_empty() {
            return Err(
                "gh's account is not known, so bana cannot tell whose issues are yours: bana daemon install"
                    .into(),
            );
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
            if busy || refused.get(n).is_some_and(|then| then == at) {
                continue;
            }
            match self.asked(number, label).await? {
                Err(why) => {
                    eprintln!("bana daemon: issue #{n} not taken: {why}");
                    refused.insert(n.into(), at.into());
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

    /// Queues issue `n`, says so on GitHub, and wakes the issuer.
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
                session: before.session,
                ..Issue::default()
            };
            issue::save(&s.dir, &i)?;
        }
        eprintln!("bana daemon: issue #{n} taken for Claude Code");
        let path = format!("repos/{}/issues/{n}/reactions", s.repo);
        let _ = self
            .gh_api(&["-X", "POST", &path, "-f", "content=eyes"])
            .await;
        self.issues.notify_one();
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

    // ---- the issuer --------------------------------------------------------------------

    /// At the start: a Claude Code the last daemon left running is killed, and
    /// its issue queued again.
    pub(super) async fn recover_issues(&self) {
        for i in issue::all(&self.settings.dir) {
            if i.state != Work::Running {
                continue;
            }
            if let (Some(pid), Some(start)) = (i.pid, &i.pid_start) {
                if alive(pid)
                    && !start.is_empty()
                    && started(&self.settings.path, pid).await == *start
                {
                    self.kill_tree(pid).await;
                }
            }
            self.issue(i.number, |i| {
                (i.state, i.pid, i.pid_start) = (Work::Queued, None, None);
            });
        }
    }

    pub(super) async fn issuer(self: Arc<Self>) {
        let mut stop = self.stop.subscribe();
        while !*stop.borrow() {
            let next = issue::all(&self.settings.dir)
                .into_iter()
                .rfind(|i| i.state == Work::Queued);
            let Some(next) = next else {
                tokio::select! {
                    _ = self.issues.notified() => continue,
                    _ = stop.changed() => return,
                }
            };
            let _turn = tokio::select! {
                turn = self.turn.acquire() => turn,
                _ = stop.changed() => return,
            };
            self.work_on(next.number, &mut stop).await;
        }
    }

    /// Issue `n`, from Claude's start to what GitHub shows of it.
    async fn work_on(&self, n: u64, stop: &mut tokio::sync::watch::Receiver<bool>) {
        let begun = self.issue(n, |i| {
            i.state = Work::Running;
            i.attempts += 1;
            i.started_at = Some(now());
        });
        let Some(begun) = begun else { return };
        let done = if begun.attempts > 2 {
            Err("bana stopped twice while Claude Code worked on it"
                .to_string()
                .into())
        } else {
            self.run_issue(n, stop).await
        };
        let mut failed = match done {
            Err(Cut::Daemon) => return,
            Ok(why) => why,
            Err(Cut::Failed(why)) => {
                let label = self.settings.issue_label.as_deref().unwrap_or("");
                let again = issue::ask_again(&why, label);
                let said = format!("Claude Code did not work on this: {why}{again}");
                match self.say(n, &said, None).await {
                    Ok(()) => Some(why),
                    Err(e) => Some(format!("{why} (and no comment said so: {e})")),
                }
            }
        };
        if let Some(why) = &mut failed {
            *why = fix::cut_words(why, 300);
            eprintln!("bana daemon: issue #{n}: {why}");
        }
        self.issue(n, |i| {
            i.state = match failed {
                None => Work::Done,
                Some(_) => Work::Failed,
            };
            (i.pid, i.pid_start) = (None, None);
            i.ended_at = Some(now());
            i.why = failed;
        });
    }

    /// Runs Claude Code on issue `n` and puts what came of it on GitHub: why
    /// it did not finish, if it did not.
    async fn run_issue(
        &self,
        n: u64,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<Option<String>, Cut> {
        let s = &self.settings;
        let label = s.issue_label.clone().unwrap_or_default();
        let claude = self.claude()?;
        let v = self
            .output(&claude, &["--version"], &s.dir, 60)
            .await
            .map_err(|e| format!("Claude Code: {e}"))?;
        issue::version(&String::from_utf8_lossy(&v.stdout))?;
        // Read again: it may have changed since it was taken.
        let asked = self.asked(n, &label).await??;
        let heads = self.lock().state.heads.clone();
        let head = heads
            .get(&format!("refs/heads/{}", asked.base))
            .cloned()
            .ok_or(format!("{} is not fetched yet", asked.base))?;
        let had = fix::fixes(&s.dir)
            .into_iter()
            .find(|f| f.fix == issue::name(n));
        let pull = match &had {
            Some(f) => self.pull(&f.branch).await?,
            None => None,
        };
        let over = pull.as_ref().is_some_and(|(open, _)| !open);
        let p = fix::Prepare::for_daemon(s, fix::Source::Issue(n)).map_err(|e| e.to_string())?;
        let ready = {
            let asked = asked.clone();
            let pushed = move |b: &str| heads.get(&format!("refs/heads/{b}")).cloned();
            tokio::task::spawn_blocking(move || issue::prepare(&p, &asked, &head, pushed, over))
                .await
                .map_err(|e| format!("the worktree: {e}"))?
                .map_err(|e| e.to_string())?
        };
        let f = &ready.fix;
        let ended = self.claude_on(n, &claude, &ready, &asked.title, stop).await;
        // What it cost, however it went on.
        if let Ok(e) = &ended {
            self.issue(n, |i| {
                (i.turns, i.cost_usd) = (e.turns, e.cost_usd);
                i.session = e.session.clone().or(i.session.take());
            });
        }
        let ended = ended?;
        let home = self.home_dir();
        let mut said = issue::public(&ended.text, Some(f), &home);
        let failed = (!ended.ok).then(|| said.clone());
        let new = self.commits_since(f, &ready.tip).await?;
        if new == 0 {
            if self.dirty(f).await {
                said.push_str(&format!(
                    "\n\nIts changes so far passed no full CI run, so they are not pushed. `bana fix open {}` opens the session on the owner's machine.",
                    f.fix
                ));
            }
            if said.is_empty() {
                said = "Claude Code ended without a word and without a change.".into();
            }
            if !ended.ok {
                said.push_str(&issue::ask_again(&said, &label));
            }
            self.say(n, &said, Some(f)).await?;
            return Ok(failed);
        }
        self.push_issue(f).await?;
        let url = match pull.filter(|(open, _)| *open) {
            Some((_, url)) => {
                let commits = if new == 1 {
                    "a commit".to_string()
                } else {
                    format!("{new} commits")
                };
                let said = format!("{commits} more on {url}\n\n{said}");
                self.say(n, &said, Some(f)).await?;
                url
            }
            None => self.open_pull(n, f, &asked, &said).await?,
        };
        eprintln!("bana daemon: issue #{n}: {url}");
        self.issue(n, |i| i.pull = Some(url));
        // The push is built as any other.
        self.poll.notify_one();
        Ok(failed)
    }

    /// Claude Code, on this machine: the settings' (`claude`), the first on
    /// PATH, or where its installers put it.
    fn claude(&self) -> Result<String, String> {
        let s = &self.settings;
        if let Some(c) = &s.claude {
            return Ok(c.clone());
        }
        let home = self.home_dir();
        let on_path = std::env::split_paths(&s.path).map(|d| d.join("claude"));
        let known = CLAUDE_AT.iter().map(|p| match p.strip_prefix("~/") {
            Some(p) => home.join(p),
            None => PathBuf::from(p),
        });
        on_path
            .chain(known)
            .find(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| {
                "Claude Code (claude) is not installed on this machine: https://claude.com/claude-code, then run claude once and sign in".into()
            })
    }

    fn home_dir(&self) -> PathBuf {
        PathBuf::from(self.settings.env.get("HOME").cloned().unwrap_or_default())
    }

    /// Runs Claude Code to its end. Its environment is an allowlist: an API key
    /// in the daemon's would be used, and billed, instead of the owner's sign-in.
    async fn claude_on(
        &self,
        n: u64,
        claude: &str,
        r: &Ready,
        title: &str,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<Ended, Cut> {
        let s = &self.settings;
        let file = |name: &str| {
            let path = r.state.join(name);
            std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let (out, err) = (file("claude.jsonl")?, file("claude.err")?);
        let prompt = std::fs::File::open(r.state.join("prompt.txt")).map_err(|e| e.to_string())?;
        let manager = std::env::current_exe().map_err(|e| e.to_string())?;
        let mcp = crate::mcp::config(&manager, &s.dir);
        let mut cmd = Command::new(claude);
        cmd.args(issue::args(
            &r.fix,
            title,
            &mcp,
            &self.home_dir(),
            &s.issue_limits,
        ))
        .current_dir(&r.fix.worktree)
        .env_clear()
        .env("PATH", &s.path)
        .stdin(prompt)
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .kill_on_drop(true);
        for k in [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            if let Some(v) = s.env.get(k) {
                cmd.env(k, v);
            }
        }
        if s.home_set {
            cmd.env("BANA_HOME", &s.home);
        }
        let stopped = self.issue_stop.notified();
        tokio::pin!(stopped);
        stopped.as_mut().enable();
        let mut child = cmd.spawn().map_err(|e| format!("{claude}: {e}"))?;
        let pid = child.id().unwrap_or(0);
        let start = started(&s.path, pid).await;
        self.issue(n, |i| (i.pid, i.pid_start) = (Some(pid), Some(start)));
        eprintln!("bana daemon: issue #{n}: Claude Code works on it ({pid})");
        let cut = tokio::select! {
            _ = child.wait() => None,
            _ = tokio::time::sleep(RUN_MAX) => Some("it took longer than 3 hours"),
            _ = &mut stopped => Some("the owner stopped it"),
            _ = stop.changed() => Some(""),
        };
        if cut.is_some() {
            // Its commands and bana's server for it go too; asked first, it
            // writes its session.
            let tree = sweep::descendants(&s.path, pid).await;
            sweep::signal(pid, libc::SIGTERM);
            let _ = tokio::time::timeout(s.grace, child.wait()).await;
            for p in std::iter::once(pid).chain(tree) {
                sweep::signal(p, libc::SIGKILL);
            }
            let _ = child.wait().await;
        }
        if cut == Some("") {
            return Err(Cut::Daemon);
        }
        let log = std::fs::read(r.state.join("claude.jsonl")).unwrap_or_default();
        let mut e = issue::ended(&String::from_utf8_lossy(&log));
        if let Some(why) = cut {
            e.ok = false;
            e.text = issue::stopped(why, &e.text);
        } else if e.text.is_empty() && !e.ok {
            let err = std::fs::read(r.state.join("claude.err")).unwrap_or_default();
            let err = String::from_utf8_lossy(&err);
            let last = err.lines().map(str::trim).rfind(|l| !l.is_empty());
            e.text = issue::stopped(last.unwrap_or("it said nothing"), "");
        }
        Ok(e)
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
    async fn open_pull(
        &self,
        n: u64,
        f: &fix::Fix,
        asked: &Asked,
        said: &str,
    ) -> Result<String, String> {
        let path = format!("repos/{}/pulls", self.settings.repo);
        let title = fix::cut_words(&asked.title, 200);
        let fields = [
            format!("title={title}"),
            format!("head={}", f.branch),
            format!("base={}", asked.base),
            format!("body={}", issue::pull_text(n, said)),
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

    /// Stand-in `gh` for issues: `issues` lists the labelled ones (`12
    /// 2026-…` a line), `issue.12` is GitHub's answer about one, and `pulls`
    /// lists the branch's pull requests; taking the label off and opening a
    /// pull request change them. `gh-no-drafts`: the plan has none. What it is
    /// asked to write goes to `posts`, a blank line after each.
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
    [ -e "$ctl/label-stays" ] && { echo 'gh: Server Error (HTTP 502)' >&2; exit 1; }
    n=${4#*/issues/}; n=${n%%/*}
    grep -v "^$n " "$ctl/issues" >"$ctl/issues.new"; mv "$ctl/issues.new" "$ctl/issues" ;;
  *'-X POST '*'/pulls '*)
    case "$*" in *draft=true*) [ -e "$ctl/gh-no-drafts" ] && {
      echo 'gh: Draft pull requests are not supported in this repository. (HTTP 422)' >&2; exit 1; } ;; esac
    post "$@"; u="https://github.com/o/r/pull/13"; echo "open $u" >"$ctl/pulls"; echo "$u" ;;
  *'-X POST '*) case "$*" in *statuses*) ;; *) post "$@" ;; esac ;;
esac
exit 0
"#;

    /// Stand-in Claude Code: `claude.do` is what it does in the worktree, then
    /// it waits while `claude-hold` is there, and says `claude.says`.
    const CLAUDE: &str = r#"#!/bin/sh
ctl='CTL'
case $1 in
  --version) cat "$ctl/claude.version" 2>/dev/null || echo '2.1.358 (Claude Code)'; exit 0 ;;
  --desktop) echo "$* in $PWD" >"$ctl/desktop"; exit 0 ;;
esac
cat >"$ctl/prompt"
for a in "$@"; do printf '%s\n' "$a"; done >"$ctl/args"
env >"$ctl/env"
[ ! -e "$ctl/claude.do" ] || . "$ctl/claude.do"
echo '{"type":"system","subtype":"init","session_id":"5e55-10n"}'
echo $$ >>"$ctl/claude.pids"
while [ -e "$ctl/claude-hold" ]; do sleep 0.05; done
printf '{"type":"result","subtype":"success","is_error":false,"num_turns":3,"total_cost_usd":0.5,"session_id":"5e55-10n","result":"%s"}\n' "$(cat "$ctl/claude.says")"
"#;

    fn set_up(name: &str) -> (Project, Settings) {
        let p = Project::new(name);
        let ctl = p.flag("");
        let ctl = ctl.to_string_lossy();
        let ctl = ctl.trim_end_matches('/');
        for (file, body) in [("gh", GH), ("claude", CLAUDE)] {
            let path = p.root.join("bin").join(file);
            std::fs::write(&path, body.replace("CTL", ctl)).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The owner's name on commit_fix's commits.
        for (k, v) in [("user.name", "Ada"), ("user.email", "ada@example.com")] {
            git(p.checkout(), &["config", k, v]);
        }
        let mut s = p.settings(&format!(
            "checkout = {}\nclaude = {}\nissue.label = claude\n",
            p.checkout().display(),
            p.root.join("bin/claude").display()
        ));
        s.env
            .insert("ANTHROPIC_API_KEY".into(), "sk-ant-leak".into());
        std::fs::write(p.flag("claude.says"), "Done.").unwrap();
        (p, s)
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

    async fn ended(d: &Daemon, want: Work) -> Issue {
        let dir = d.settings().dir.clone();
        until("the issue to end", || {
            issue::load(&dir, 12).is_some_and(|i| matches!(i.state, Work::Done | Work::Failed))
        })
        .await;
        let i = issue::load(&dir, 12).unwrap();
        assert_eq!(i.state, want, "{i:?}");
        i
    }

    async fn at_work(p: &Project, times: usize) {
        until("Claude to work", || {
            p.read("claude.pids").lines().count() == times
        })
        .await;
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
        let base = git(p.checkout(), &["rev-parse", "HEAD"]);
        ask(&p, "me", &["Follow the system."]);
        p.set("claude-hold", true);
        poll(&d).await;
        at_work(&p, 1).await;

        // Taken: seen, and its label off.
        let posts = p.read("posts");
        assert!(
            posts.contains("/issues/12/reactions\n-f\ncontent=eyes"),
            "{posts}"
        );
        assert!(
            posts.contains("-X\nDELETE\nrepos/o/r/issues/12/labels/claude"),
            "{posts}"
        );
        assert_eq!(d.issues()[0]["state"], "running");
        // Claude has the issue on stdin, not among its arguments, and no API key.
        let prompt = p.read("prompt");
        for part in [
            "Add a dark theme",
            "To the settings page.",
            "Follow the system.",
            "run_jobs",
            "5 such rounds",
        ] {
            assert!(prompt.contains(part), "{part}: {prompt}");
        }
        assert!(!p.read("args").contains("settings page"));
        let env = p.read("env");
        assert!(
            !env.contains("sk-ant-leak") && !env.contains("ghp_leak"),
            "{env}"
        );
        assert!(env.contains("\nHOME=") || env.starts_with("HOME="), "{env}");
        // The worktree is main's commit, on its own branch.
        let wt = p.dir.join("fix/issue-12");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base);
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            "refs/heads/bana/issue-12"
        );
        // It cannot be dropped, or opened elsewhere, while Claude works there.
        let e = fix::drop_fix(&p.dir, "issue-12", "git", None, true, true).unwrap_err();
        assert!(
            e.to_string().contains("Claude Code works on issue-12 now"),
            "{e}"
        );
        assert!(d.open_issue(12).await.is_err());

        // A round is every job of the tier: no -j; offline, as any round.
        let (rec, commit) = test_and_commit(&p, &d, "dark").await;
        assert_eq!(rec.build.state, BuildState::Success);
        assert_eq!(rec.request.git_ref, "refs/heads/bana/issue-12");
        let argv = p.read(&format!("argv.{}", rec.request.id));
        assert!(
            !argv.contains("-j\n") && argv.contains("--action-offline-mode"),
            "{argv}"
        );
        std::fs::write(
            p.flag("claude.says"),
            format!(
                "The theme is in {}/theme.",
                wt.canonicalize().unwrap().display()
            ),
        )
        .unwrap();
        p.set("claude-hold", false);

        let i = ended(&d, Work::Done).await;
        assert_eq!(i.pull.as_deref(), Some("https://github.com/o/r/pull/13"));
        assert_eq!(
            (i.session.as_deref(), i.turns, i.cost_usd),
            (Some("5e55-10n"), Some(3), Some(0.5))
        );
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
        assert!(
            !posts.contains("/comments"),
            "the pull request says it all: {posts}"
        );
        // The push is built as any other, and the session opens in Desktop.
        until("the push's build", || {
            let inner = d.0.lock();
            inner
                .records
                .values()
                .any(|r| r.request.sha == commit && r.request.fix.is_none())
        })
        .await;
        d.open_issue(12).await.unwrap();
        let desktop = p.read("desktop");
        assert!(
            desktop.starts_with("--desktop --resume 5e55-10n in ")
                && desktop.trim_end().ends_with("fix/issue-12"),
            "{desktop}"
        );

        // Asked again: more commits on the same branch and pull request.
        ask(&p, "me", &["Follow the system.", "Darker."]);
        std::fs::write(p.flag("claude.says"), "Darker now.").unwrap();
        p.set("claude-hold", true);
        poll(&d).await;
        at_work(&p, 2).await;
        let prompt = p.read("prompt");
        assert!(
            prompt.contains("Darker.") && prompt.contains("1 commit of your earlier work"),
            "{prompt}"
        );
        let (_, more) = test_and_commit(&p, &d, "darker").await;
        p.set("claude-hold", false);
        ended(&d, Work::Done).await;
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
        p.set("claude-hold", true);
        poll(&d).await;
        at_work(&p, 3).await;
        assert_eq!(
            git(&wt, &["symbolic-ref", "HEAD"]),
            "refs/heads/bana/issue-12-2"
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base);
        test_and_commit(&p, &d, "light").await;
        p.set("claude-hold", false);
        ended(&d, Work::Done).await;
        let posts = p.read("posts");
        assert!(
            posts.contains("head=bana/issue-12-2\n"),
            "without drafts, a plain one: {posts}"
        );
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_or_a_failure_is_a_comment() {
        let (p, s) = set_up("answer");
        let d = start_with(s).await;
        ask(&p, "me", &[]);
        std::fs::write(p.flag("claude.says"), "It follows the system already.").unwrap();
        poll(&d).await;
        let i = ended(&d, Work::Done).await;
        assert_eq!((i.pull, i.why), (None, None));
        let posts = p.read("posts");
        assert!(
            posts.contains("repos/o/r/issues/12/comments\n-f\nbody=<!-- bana -->\nIt follows the system already.\n"),
            "{posts}"
        );
        assert!(!posts.contains("repos/o/r/pulls\n"));

        // Changes that passed no full run stay here, and the comment says so.
        ask(&p, "me", &[]);
        std::fs::write(p.flag("claude.do"), "echo half >theme\n").unwrap();
        poll(&d).await;
        until("the second answer", || {
            p.read("posts").matches("/comments").count() == 2
        })
        .await;
        ended(&d, Work::Done).await;
        assert!(p.read("posts").contains("`bana fix open issue-12`"));

        // An old Claude Code has no such sandbox: nothing runs.
        ask(&p, "me", &[]);
        std::fs::write(p.flag("claude.version"), "2.0.1 (Claude Code)\n").unwrap();
        poll(&d).await;
        until("the third comment", || {
            p.read("posts").matches("/comments").count() == 3
        })
        .await;
        let i = ended(&d, Work::Failed).await;
        assert!(
            i.why.as_deref().unwrap_or("").contains("claude update"),
            "{i:?}"
        );
        assert!(p.read("posts").contains("The label `claude` asks again."));
        assert_eq!(p.read("claude.pids").lines().count(), 2);
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_issue_of_someone_elses_is_left_alone() {
        let (p, s) = set_up("stranger");
        let d = start_with(s).await;
        ask(&p, "eve", &[]);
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
        assert!(d.issues().is_empty() && !p.flag("prompt").exists());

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
        poll(&d).await;
        ended(&d, Work::Done).await;
        d.shutdown().await;
        p.remove();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_ends_claude_and_a_restart_runs_it_once_more() {
        let (p, s) = set_up("restart");
        let d = start_with(s.clone()).await;
        ask(&p, "me", &[]);
        p.set("claude-hold", true);
        poll(&d).await;
        at_work(&p, 1).await;
        d.shutdown().await;
        let pid = p.read("claude.pids");
        assert!(
            crate::daemon::tests::gone(&pid),
            "Claude went with the daemon"
        );
        assert_eq!(p.read("posts").matches("/comments").count(), 0);

        let d = start_with(s).await;
        at_work(&p, 2).await;
        assert_eq!(issue::load(&p.dir, 12).unwrap().attempts, 2);
        assert!(d.stop_issue(13).is_err());
        d.stop_issue(12).unwrap();
        let i = ended(&d, Work::Failed).await;
        assert!(
            i.why
                .as_deref()
                .unwrap_or("")
                .contains("the owner stopped it"),
            "{i:?}"
        );
        assert_eq!(i.session.as_deref(), Some("5e55-10n"));
        assert!(p.read("posts").contains("the owner stopped it"));
        d.shutdown().await;
        p.remove();
    }
}
