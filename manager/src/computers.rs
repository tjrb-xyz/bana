//! The computers that take part in the builds: this one, and others that run
//! bana's daemon, reached over ssh. The page's *Computers* section shows what
//! each does ([`Computers::rows`]) and pauses, resumes or cancels there.
//!
//! No daemon listens beyond loopback for this. `ssh HOST sh -s` runs a small
//! script there, which asks that machine's own daemon on its loopback with the
//! token kept there: whoever may log in there may already do that, and the
//! token never leaves that machine. ssh never asks anything (`BatchMode`): a
//! host key not accepted yet or a missing key is an error the page shows.
//!
//! The others' hosts are lines of `~/.bana/computers.conf` (the dot keeps it
//! apart from the projects' directories). What a computer said is kept in
//! memory and asked again when the page looks and it is older than [`FRESH`]:
//! nothing is asked while nobody looks.

use crate::registry::valid_prefix;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// How long an answer is shown before the computer is asked again.
const FRESH: Duration = Duration::from_secs(10);
/// How long one ssh may take, its login included.
const SSH_SECS: u64 = 40;
/// As many computers as the page can add.
const MOST: usize = 32;
/// Starts each answer in the script's output: a login's own words before it are left out.
const MARK: &str = "@@bana ";

/// The start of what runs there: `ask NAME METHOD PATH [JSON]` prints a mark,
/// the answer and its HTTP code. The token goes in on stdin, where ps does not
/// show it.
const SCRIPT: &str = r#"h=${BANA_HOME:-$HOME/.bana}
command -v curl >/dev/null 2>&1 || { echo "@@bana none"; echo "curl is not installed there"; exit 0; }
[ -f "$h/daemon.d/settings" ] || { echo "@@bana none"; echo "bana's daemon is not installed there: run bana daemon install on it"; exit 0; }
p=$(sed -n 's/^[[:space:]]*port[[:space:]]*=[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$h/daemon.d/settings" | tail -n 1)
ask() {
  n=$1 m=$2 u=$3
  echo "@@bana $n"
  if [ $# -gt 3 ]; then set -- -H 'Content-Type: application/json' -d "$4"; else set --; fi
  printf 'Authorization: Bearer %s\n' "$(cat "$h/manager-token" 2>/dev/null)" |
    curl -sS --noproxy '*' --max-time 10 -H @- -X "$m" -w '\n%{http_code}\n' "$@" "http://127.0.0.1:${p:-8470}/ci/v1$u" 2>&1
}
"#;
const LOOK: &str = "ask health GET /health\nask projects GET /projects\nask queue GET /queue\n";

/// What a computer said last.
#[derive(Default)]
struct Known {
    /// When the answer kept was asked for.
    asked: Option<Instant>,
    asking: bool,
    /// Unix seconds of its last answer.
    seen: Option<u64>,
    said: Option<Result<Value, String>>,
}

pub struct Computers {
    file: PathBuf,
    /// The PATH ssh is found on, and the program.
    path: String,
    ssh: String,
    known: Mutex<BTreeMap<String, Known>>,
    /// One change of the file at a time.
    writing: Mutex<()>,
}

/// What the page asks of a computer.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// One project's automatic builds, or every project's.
    Pause {
        project: Option<String>,
        paused: bool,
    },
    Cancel {
        project: String,
        id: u64,
    },
}

/// `[user@]host` as ssh takes it, or a name of ~/.ssh/config: never an option.
pub fn valid_host(h: &str) -> bool {
    let name = |s: &str| {
        !s.is_empty()
            && s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    h.len() <= 200
        && match h.split_once('@') {
            Some((user, host)) => name(user) && name(host),
            None => name(h),
        }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Computers {
    /// `ssh` is [`Computers::new`]'s, but in tests.
    pub fn with_ssh(home: &Path, path: &str, ssh: &str) -> Arc<Self> {
        Arc::new(Self {
            file: home.join("computers.conf"),
            path: path.into(),
            ssh: ssh.into(),
            known: Mutex::new(BTreeMap::new()),
            writing: Mutex::new(()),
        })
    }

    pub fn new(home: &Path, path: &str) -> Arc<Self> {
        Self::with_ssh(home, path, "ssh")
    }

    /// The others' hosts, in the order they were added.
    fn hosts(&self) -> Result<Vec<String>, String> {
        let text = match std::fs::read_to_string(&self.file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", self.file.display())),
        };
        let mut hosts: Vec<String> = Vec::new();
        for l in text.lines().map(str::trim) {
            if valid_host(l) && !hosts.iter().any(|h| h == l) {
                hosts.push(l.into());
            }
        }
        Ok(hosts)
    }

    fn write(&self, hosts: &[String]) -> Result<(), String> {
        let text: String = std::iter::once(
            "# Other computers on bana's page, a line each: [user@]host, as ssh takes it.\n".into(),
        )
        .chain(hosts.iter().map(|h| format!("{h}\n")))
        .collect();
        let new = self.file.with_extension("conf.new");
        std::fs::write(&new, text)
            .and_then(|_| std::fs::rename(&new, &self.file))
            .map_err(|e| format!("{}: {e}", self.file.display()))
    }

    /// Adds `host`, once its daemon has answered.
    pub async fn add(&self, host: &str) -> Result<(), String> {
        if !valid_host(host) {
            return Err("a computer: [user@]host, as ssh takes it".into());
        }
        let check = |hosts: &[String]| {
            if hosts.iter().any(|h| h == host) {
                Err(format!("{host} is here already"))
            } else if hosts.len() >= MOST {
                Err(format!("at most {MOST} computers"))
            } else {
                Ok(())
            }
        };
        check(&self.hosts()?)?;
        let start = Instant::now();
        let said = self.look(host).await?;
        {
            let _one = locked(&self.writing);
            let mut hosts = self.hosts()?;
            check(&hosts)?;
            hosts.push(host.into());
            self.write(&hosts)?;
        }
        self.keep(host, start, Ok(said));
        Ok(())
    }

    /// Takes `host` off the page. Nothing changes there.
    pub fn remove(&self, host: &str) -> Result<(), String> {
        let _one = locked(&self.writing);
        let mut hosts = self.hosts()?;
        let n = hosts.len();
        hosts.retain(|h| h != host);
        if hosts.len() == n {
            return Err(format!("no computer {host}"));
        }
        self.write(&hosts)?;
        locked(&self.known).remove(host);
        Ok(())
    }

    /// A row a computer, at once, from what each said last; those not asked for
    /// a while are asked meanwhile, and the next look shows it.
    pub fn rows(self: &Arc<Self>) -> Result<Vec<Value>, String> {
        let hosts = self.hosts()?;
        let mut known = locked(&self.known);
        Ok(hosts
            .into_iter()
            .map(|host| {
                let k = known.entry(host.clone()).or_default();
                if !k.asking && k.asked.is_none_or(|t| t.elapsed() >= FRESH) {
                    k.asking = true;
                    let (all, host) = (self.clone(), host.clone());
                    tokio::spawn(async move {
                        let start = Instant::now();
                        let said = all.look(&host).await;
                        all.keep(&host, start, said);
                    });
                }
                let mut v = json!({"host": host, "here": false, "seen_at": k.seen,
                    "state": "asking", "error": null, "projects": [], "queue": []});
                match &k.said {
                    None => {}
                    Some(Err(e)) => (v["state"], v["error"]) = (json!("offline"), json!(e)),
                    Some(Ok(said)) => {
                        v["state"] = json!("online");
                        for key in ["machine", "version", "projects", "queue"] {
                            v[key] = said[key].clone();
                        }
                    }
                }
                v
            })
            .collect())
    }

    /// Keeps what `host` said when asked at `start`, unless it was asked later
    /// too: an answer from before a pause never shows after it.
    fn keep(&self, host: &str, start: Instant, said: Result<Value, String>) {
        let mut known = locked(&self.known);
        let k = known.entry(host.into()).or_default();
        k.asking = false;
        if k.asked.is_some_and(|t| t > start) {
            return;
        }
        k.asked = Some(start);
        if said.is_ok() {
            k.seen = Some(now());
        }
        k.said = Some(said);
    }

    /// Does `action` on `host`, then asks it what it does now.
    pub async fn act(&self, host: &str, action: &Action) -> Result<(), String> {
        if !self.hosts()?.iter().any(|h| h == host) {
            return Err(format!("no computer {host}"));
        }
        let mut script = String::new();
        let mut asks = 0;
        let mut ask = |path: String, body: Option<Value>| {
            asks += 1;
            script.push_str(&format!("ask answer POST {path}"));
            if let Some(b) = body {
                script.push_str(&format!(" '{b}'"));
            }
            script.push('\n');
        };
        match action {
            Action::Cancel { project, id } => {
                ask(format!("/p/{}/builds/{id}/cancel", prefix(project)?), None)
            }
            Action::Pause { project, paused } => {
                let projects = match project {
                    Some(p) => vec![p.clone()],
                    None => running_projects(&self.look(host).await?["projects"]),
                };
                for p in &projects {
                    ask(
                        format!("/p/{}/daemon", prefix(p)?),
                        Some(json!({ "paused": paused })),
                    );
                }
            }
        }
        if asks == 0 {
            return Err(format!("no project on {host} to change"));
        }
        let done = self.ssh(host, &script).await;
        let start = Instant::now();
        let said = self.look(host).await;
        self.keep(host, start, said);
        let answers = sections(&done?);
        let mut wrong: Vec<String> = answers
            .iter()
            .filter_map(|(_, text)| answer(text).err())
            .collect();
        if answers.len() < asks {
            wrong.push("it did not answer to the end".into());
        }
        match wrong.is_empty() {
            true => Ok(()),
            false => Err(format!("{host}: {}", wrong.join("; "))),
        }
    }

    /// What `host`'s daemon says: `{machine, version, projects, queue}`.
    async fn look(&self, host: &str) -> Result<Value, String> {
        let found = sections(&self.ssh(host, LOOK).await?);
        let part = |name: &str| {
            let (_, text) = found
                .iter()
                .find(|(n, _)| n == name)
                .ok_or("it did not answer to the end")?;
            answer(text)
        };
        let health = part("health")?;
        if health["service"] != "ci" || health["global"] != true {
            return Err("what answers on bana's port there is not a daemon this one knows".into());
        }
        let list = |v: Value| if v.is_array() { v } else { json!([]) };
        Ok(
            json!({"machine": health["machine"], "version": health["version"],
            "projects": list(part("projects")?), "queue": list(part("queue")?)}),
        )
    }

    /// The script's output from `host`, after its first mark.
    async fn ssh(&self, host: &str, asks: &str) -> Result<String, String> {
        let mut child = Command::new(&self.ssh)
            .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
            .args(["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2"])
            // A LocalForward of ~/.ssh/config is another session's.
            .args(["-o", "ClearAllForwardings=yes"])
            .args([host, "sh", "-s"])
            .env("PATH", &self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("ssh: {e}"))?;
        let stdin = child.stdin.take();
        let text = format!("{SCRIPT}{asks}");
        let run = async {
            if let Some(mut i) = stdin {
                // A login refused closes it early: ssh's own words say why.
                let _ = i.write_all(text.as_bytes()).await;
            }
            child.wait_with_output().await
        };
        let o = match tokio::time::timeout(Duration::from_secs(SSH_SECS), run).await {
            Err(_) => return Err(format!("no answer in {SSH_SECS} s")),
            Ok(Err(e)) => return Err(format!("ssh: {e}")),
            Ok(Ok(o)) => o,
        };
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if let Some((_, why)) = sections(&out).iter().find(|(n, _)| n == "none") {
            return Err(why.trim().into());
        }
        match o.status.success() || out.contains(MARK) {
            true => Ok(out),
            false => Err(ssh_error(host, &String::from_utf8_lossy(&o.stderr))),
        }
    }
}

fn prefix(p: &str) -> Result<&str, String> {
    match valid_prefix(p) {
        true => Ok(p),
        false => Err("not a project".into()),
    }
}

/// The prefixes of a daemon's projects that could start.
fn running_projects(projects: &Value) -> Vec<String> {
    projects
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["error"].is_null())
        .filter_map(|p| Some(p["prefix"].as_str()?.to_string()))
        .collect()
}

/// The script's answers: each mark's name, and the text up to the next.
fn sections(out: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for l in out.lines() {
        if let Some(name) = l.strip_prefix(MARK) {
            all.push((name.trim().into(), String::new()));
        } else if let Some((_, text)) = all.last_mut() {
            text.push_str(l);
            text.push('\n');
        }
    }
    all
}

/// One answer: the JSON, then a line with its HTTP code; else why not.
fn answer(text: &str) -> Result<Value, String> {
    let (body, code) = text.trim_end().rsplit_once('\n').unwrap_or(("", text));
    let v = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
    match code.trim() {
        "200" if !v.is_null() => Ok(v),
        "000" => Err("bana's daemon does not answer there: bana daemon status on it".into()),
        code => Err(v["error"]
            .as_str()
            .map_or(format!("its daemon answered {code}"), String::from)),
    }
}

/// ssh's last words, and what to do about the usual ones.
fn ssh_error(host: &str, stderr: &str) -> String {
    let last = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("ssh failed");
    if stderr.contains("Host key verification failed") {
        format!("its host key is new here, or changed: run ssh {host} in a terminal to check it")
    } else if stderr.contains("Permission denied") {
        format!("it did not take this computer's ssh key: ssh-copy-id {host} in a terminal")
    } else {
        last.chars().take(300).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_is_never_an_option_or_a_command() {
        for ok in ["mini", "lilly@mini.local", "10.0.0.4", "build_box-2"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "a@-oX",
            "@mini",
            "a@",
            "a b",
            "a;b",
            "a\nb",
            "a@b@c",
            "$(x)",
        ] {
            assert!(!valid_host(bad), "{bad:?}");
        }
    }

    #[test]
    fn answers_are_read_after_the_logins_own_words() {
        let s = sections(
            "Welcome!\n@@bana health\n{\"ok\":true}\n200\n@@bana projects\n[\n{}\n]\n\n200\n",
        );
        assert_eq!(s.len(), 2);
        assert_eq!(answer(&s[0].1).unwrap()["ok"], true);
        assert_eq!(answer(&s[1].1).unwrap(), json!([{}]));
        assert_eq!(
            answer("{\"error\":\"build 3 is not queued or running\"}\n409\n").unwrap_err(),
            "build 3 is not queued or running"
        );
        assert!(answer("curl: (7) refused\n\n000\n")
            .unwrap_err()
            .contains("does not answer"));
        assert!(ssh_error("mini", "x\nHost key verification failed.\n").contains("run ssh mini"));
        assert!(ssh_error("mini", "a@mini: Permission denied (publickey).").contains("ssh-copy-id"));
        assert_eq!(ssh_error("mini", "ssh: no route\n\n"), "ssh: no route");
    }
}
