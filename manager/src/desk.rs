//! Claude Desktop, where Claude works on the owner's GitHub issues
//! ([`crate::issue`]).
//!
//! No program can start work in Claude Desktop, but its scheduled tasks start
//! by themselves: the owner has one, made once with the page's link
//! ([`setup_link`]), which runs in bana's folder `~/.bana/issues.d` and says
//! [`TASK`]. [`write`] keeps in that folder what its sessions need:
//!
//! - `.mcp.json`: bana's MCP server, `bana-manager mcp --home`, whose
//!   `next_issue` gives the session an issue ([`crate::mcp`]);
//! - `.claude/settings.local.json`: the sandbox its commands run in, the
//!   issues' worktrees, and bana's hooks;
//! - `looked`: when the task last looked for an issue.
//!
//! The hooks ([`hook`], `bana-manager issue-hook`) end the task's run before
//! Claude is asked anything when no issue waits, so a look costs nothing;
//! answer for the owner, who is not there, what Claude Code would ask them;
//! and at the end hand Claude's last words to the daemon, which pushes the
//! branch and opens the pull request.

use crate::daemon::{write_json, Machine, MACHINE_DIR};
use crate::fix::{self, Fix};
use crate::issue::{self, Issue, State};
use crate::mcp::Link;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// bana's folder for Claude Desktop, in bana's home. No project's prefix has
/// a dot.
const DIR: &str = "issues.d";
/// What the scheduled task says to Claude.
pub const TASK: &str = "Work on the next GitHub issue bana holds: call the next_issue tool of the MCP server bana, and do what it says. If there is none, say so in one line and stop.";
/// The words of [`TASK`] the hook knows it by.
const TASK_IS: &str = "the next GitHub issue bana holds";
/// How [`setup_link`]'s request begins, which says [`TASK`] too.
const SETUP_IS: &str = "Create a scheduled task on this computer";
/// How often the task looks (minutes): a look that finds nothing asks no Claude.
pub const EVERY: u32 = 10;
/// How long the daemon may take to push a branch and open its pull request.
const FINISH_SECS: u64 = 900;
/// Where toolchains live in the home directory, and git's settings: Claude's
/// commands may read these.
const READ: &[&str] = &[
    ".asdf",
    ".bun",
    ".cargo",
    ".config/git",
    ".deno",
    ".gitconfig",
    ".nvm",
    ".pyenv",
    ".rbenv",
    ".rustup",
    ".volta",
    "go",
];
/// Secrets inside those.
const SECRETS: &[&str] = &[
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".config/git/credentials",
];
/// Claude Code's own tools a run has no use for: the web, and those that wait
/// for someone or for later.
const NOT: &[&str] = &[
    "AskUserQuestion",
    "CronCreate",
    "EnterPlanMode",
    "EnterWorktree",
    "ScheduleWakeup",
    "WebFetch",
    "WebSearch",
];

pub fn folder(home: &Path) -> PathBuf {
    home.join(DIR)
}

// ---- the task ------------------------------------------------------------------------------

/// The task looks for an issue now.
pub fn look(home: &Path) -> Result<(), String> {
    let file = folder(home).join("looked");
    std::fs::create_dir_all(folder(home))
        .and_then(|_| std::fs::write(&file, format!("{}\n", fix::now())))
        .map_err(|e| format!("{}: {e}", file.display()))
}

/// When the task last looked (Unix seconds); none: the owner has not made it.
pub fn looked(home: &Path) -> Option<i64> {
    let at = std::fs::read_to_string(folder(home).join("looked")).ok()?;
    at.trim().parse().ok()
}

/// Opens a session of Claude Desktop in bana's folder, `prompt` typed: the
/// owner allows the folder and sends it.
fn link(home: &Path, prompt: &str) -> String {
    format!(
        "claude://code/new?folder={}&q={}",
        fix::url_encode(&folder(home).to_string_lossy()),
        fix::url_encode(prompt)
    )
}

/// Has Claude make the scheduled task: another program cannot.
pub fn setup_link(home: &Path) -> String {
    link(
        home,
        &format!(
            "{SETUP_IS} (a local one, not in the cloud). If one with this name is there already, update it.\n\n- Name: bana-issues\n- Description: Works on the GitHub issues you label for Claude\n- Folder: this one\n- Schedule: every {EVERY} minutes\n- Permission mode: Accept edits\n- Instructions, word for word: {TASK}\n\nThen tell me in one line that it is set up. Do not work on an issue now."
        ),
    )
}

/// A session that takes the next issue at once.
pub fn start_link(home: &Path) -> String {
    link(home, TASK)
}

// ---- its folder ----------------------------------------------------------------------------

/// The projects in `home`: their directories.
fn projects(home: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            name != MACHINE_DIR && crate::registry::valid_prefix(&name.to_string_lossy())
        })
        .map(|e| e.path())
        .filter(|d| d.join("fix").is_dir())
        .collect();
    all.sort();
    all
}

/// Issue `n`'s worktree, there or not yet.
pub fn worktree(dir: &Path, n: u64) -> PathBuf {
    let fixes = dir.join("fix");
    std::fs::canonicalize(&fixes)
        .unwrap_or(fixes)
        .join(issue::name(n))
}

/// Writes the folder: for the issues of every project in `home` that wait, are
/// worked on, or still have their worktree. A session has the settings from
/// when it began, so an issue is given only to one that began after it was
/// taken ([`crate::registry::Registry::next_issue`]). `user`: the owner's home
/// directory.
pub fn write(home: &Path, manager: &Path, user: &Path) -> Result<(), String> {
    let dir = folder(home);
    std::fs::create_dir_all(dir.join(".claude")).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Each project's daemon writes it.
    let _lock = fix::lock(&dir.join(".lock")).map_err(|e| e.to_string())?;
    let mut work = Vec::new();
    for p in projects(home) {
        let checkout = fix::daemon_settings(&p)
            .get("checkout")
            .filter(|c| !c.is_empty())
            .map(PathBuf::from);
        for i in issue::all(&p) {
            let wt = worktree(&p, i.number);
            if matches!(i.state, State::Queued | State::Running) || wt.is_dir() {
                work.push((wt, checkout.clone()));
            }
        }
    }
    work.sort();
    let server = json!({"mcpServers": {"bana": {
        "type": "stdio",
        "command": manager.to_string_lossy(),
        "args": ["mcp", "--home", home.to_string_lossy()],
    }}});
    let real = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    for (file, v) in [
        (".mcp.json", server),
        (
            ".claude/settings.local.json",
            settings(home, &real, manager, user, &work),
        ),
    ] {
        let path = dir.join(file);
        let same = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|old| old == v);
        if !same {
            write_json(&path, &v).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// Claude Code's settings in the folder. Claude's commands run in the sandbox
/// or not at all: no network; of the home directory, the worktrees and the
/// toolchains to read; and git's directories to read only, since bana's git,
/// outside the sandbox, trusts what is in them. Not
/// `blockReadsOutsideWorkingDirectories`: Claude Code does not count
/// directories a folder's own settings add. `deniedDomains`, since a host that
/// is only not allowed is asked about, which no hook can answer.
fn settings(
    home: &Path,
    dir: &Path,
    manager: &Path,
    user: &Path,
    work: &[(PathBuf, Option<PathBuf>)],
) -> Value {
    let at = |names: &[&str]| -> Vec<PathBuf> { names.iter().map(|n| user.join(n)).collect() };
    let wts: Vec<&PathBuf> = work.iter().map(|(wt, _)| wt).collect();
    let mut gits: Vec<PathBuf> = work
        .iter()
        .filter_map(|(_, c)| c.as_ref())
        .map(|c| fix::common_dir(c).unwrap_or_else(|| c.join(".git")))
        .collect();
    gits.sort();
    gits.dedup();
    let mut allow = vec!["mcp__bana__*".to_string()];
    let mut deny: Vec<String> = NOT.iter().map(|t| t.to_string()).collect();
    deny.push(format!("Edit(/{}/**)", dir.display()));
    let (mut read, mut fixed) = (at(READ), vec![dir.to_path_buf()]);
    for wt in &wts {
        allow.push(format!("Edit(/{}/**)", wt.display()));
        deny.extend(fix::own_files(wt));
        read.push(wt.to_path_buf());
        fixed.extend([wt.join(".git"), wt.join(".claude")]);
    }
    read.extend(gits.iter().cloned());
    fixed.extend(gits);
    let mut unread = vec![user.to_path_buf()];
    unread.extend(at(SECRETS));
    let run = format!(
        "{} issue-hook --home {}",
        fix::sh_quote(&manager.to_string_lossy()),
        fix::sh_quote(&home.to_string_lossy())
    );
    let hook =
        json!([{"hooks": [{"type": "command", "command": run, "timeout": FINISH_SECS + 60}]}]);
    json!({
        "enabledMcpjsonServers": ["bana"],
        "permissions": {
            "defaultMode": "acceptEdits",
            "additionalDirectories": wts,
            "allow": allow,
            "deny": deny,
        },
        "sandbox": {
            "enabled": true,
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": true,
            "allowUnsandboxedCommands": false,
            "network": {"allowedDomains": [], "deniedDomains": ["*"]},
            "filesystem": {
                "allowRead": read,
                "denyRead": unread,
                "allowWrite": wts,
                "denyWrite": fixed,
            },
        },
        "hooks": {
            "UserPromptSubmit": hook,
            "PermissionRequest": hook,
            "Stop": hook,
            "StopFailure": hook,
        },
    })
}

// ---- its sessions --------------------------------------------------------------------------

/// The issue session `session` works on, or worked on last: its project's
/// directory, and it.
pub fn find(home: &Path, session: &str) -> Option<(PathBuf, Issue)> {
    projects(home)
        .into_iter()
        .flat_map(|d| issue::all(&d).into_iter().map(move |i| (d.clone(), i)))
        .filter(|(_, i)| !session.is_empty() && i.session.as_deref() == Some(session))
        .max_by_key(|(_, i)| i.started_at)
}

/// The fix of issue `n`: its worktree and branch.
pub fn work(dir: &Path, n: u64) -> Option<Fix> {
    let name = issue::name(n);
    fix::fixes(dir).into_iter().find(|f| f.fix == name)
}

/// The daemon of `home`, with its routes for the whole machine.
pub fn daemon(home: &Path) -> Link {
    Link {
        port: Machine::load(home).map_or(8470, |m| m.port),
        token_file: home.join("manager-token"),
        base: "/ci/v1".into(),
    }
}

/// bana's hook: what it answers to `input`, Claude Code's JSON about the
/// event, if anything. `ask` is the daemon: a POST, and its answer or why not.
pub fn hook(
    home: &Path,
    input: &Value,
    ask: &dyn Fn(&str, &Value) -> Result<Value, String>,
) -> Option<Value> {
    let session = input["session_id"].as_str().unwrap_or("");
    let event = input["hook_event_name"].as_str().unwrap_or("");
    if event == "UserPromptSubmit" {
        // Only the task's words: whatever else the owner writes here goes on.
        let prompt = input["prompt"].as_str().unwrap_or("");
        if !prompt.contains(TASK_IS) || prompt.contains(SETUP_IS) {
            return None;
        }
        let why = match ask("/ci/v1/issues/look", &json!({})) {
            Ok(v) if v["why"].is_null() => return None,
            Ok(v) => v["why"].as_str().unwrap_or("").to_string(),
            Err(e) => format!("bana does not answer: {e}"),
        };
        return Some(json!({
            "decision": "block",
            "reason": why,
            "hookSpecificOutput": {"hookEventName": event, "suppressOriginalPrompt": true},
        }));
    }
    let (dir, i) = find(home, session)?;
    let running = i.state == State::Running;
    let failed = match event {
        "PermissionRequest" if running => {
            return Some(json!({"hookSpecificOutput": {
                "hookEventName": event,
                "decision": {"behavior": "deny", "message": "Nobody is here to allow this: work without it, or stop and say what you need."},
            }}));
        }
        "Stop" => {
            // Something it left running wakes Claude again when it ends.
            let waits = input["background_tasks"].as_array();
            if running && waits.is_some_and(|w| !w.is_empty()) {
                return None;
            }
            if let (true, Some(f)) = (running && !i.stopped, work(&dir, i.number)) {
                let gate = fix::gate(&dir, Path::new(&f.worktree), "git", None);
                if let fix::Gate::Block(why) = gate {
                    return Some(json!({"decision": "block", "reason": why}));
                }
            }
            None
        }
        "StopFailure" => {
            let why = |k: &str| input[k].as_str().filter(|w| !w.is_empty());
            why("last_assistant_message")
                .or(why("error"))
                .or(Some("an error"))
        }
        _ => return None,
    };
    let said = match failed {
        Some(_) => "",
        None => input["last_assistant_message"].as_str().unwrap_or(""),
    };
    let done = ask(
        "/ci/v1/issues/finish",
        &json!({"session": session, "said": said, "failed": failed}),
    );
    let message = match done {
        Ok(v) => v["message"].as_str()?.to_string(),
        Err(e) => format!("bana could not put this on GitHub: {e}"),
    };
    Some(json!({"systemMessage": message}))
}

/// [`hook`]'s daemon.
pub fn ask(link: &Link, path: &str, body: &Value) -> Result<Value, String> {
    match link.call("POST", path, Some(body), FINISH_SECS) {
        Ok((200, v)) => Ok(v),
        Ok((code, v)) => Err(v["error"]
            .as_str()
            .map_or_else(|| format!("the daemon answered {code}"), String::from)),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SID: &str = "5e55-10n";

    /// A home with issue 12 of project `web` in `state`, in session [`SID`].
    fn home(name: &str, state: State) -> PathBuf {
        let home = std::env::temp_dir().join(format!("bana-desk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("web/daemon")).unwrap();
        let home = std::fs::canonicalize(&home).unwrap();
        std::fs::write(home.join("web/daemon/settings"), "checkout = /code/web\n").unwrap();
        let i = Issue {
            number: 12,
            state,
            session: Some(SID.into()),
            ..Issue::default()
        };
        issue::save(&home.join("web"), &i).unwrap();
        home
    }

    #[test]
    fn the_folder_has_what_a_session_needs() {
        let home = home("folder", State::Queued);
        // Issue 9's work is over and its worktree gone.
        let done = Issue {
            number: 9,
            state: State::Done,
            ..Issue::default()
        };
        issue::save(&home.join("web"), &done).unwrap();
        let (manager, user) = (Path::new("/opt/b's/bana-manager"), Path::new("/Users/me"));
        write(&home, manager, user).unwrap();
        let read = |f: &str| -> Value {
            serde_json::from_slice(&std::fs::read(folder(&home).join(f)).unwrap()).unwrap()
        };
        let mcp = &read(".mcp.json")["mcpServers"]["bana"];
        assert_eq!(mcp["command"], json!(manager));
        assert_eq!(mcp["args"], json!(["mcp", "--home", home]));

        let s = read(".claude/settings.local.json");
        let wt = home.join("web/fix/issue-12");
        assert_eq!(s["permissions"]["additionalDirectories"], json!([wt]));
        let has = |at: &str, what: String| {
            let list = s.pointer(at).and_then(Value::as_array).unwrap();
            assert!(list.contains(&json!(what)), "{at}: no {what} in {list:?}");
        };
        has("/permissions/allow", "mcp__bana__*".into());
        has("/permissions/allow", format!("Edit(/{}/**)", wt.display()));
        has("/permissions/deny", "WebFetch".into());
        // Claude cannot change the hooks and rules it works under.
        let dir = folder(&home).display().to_string();
        has("/permissions/deny", format!("Edit(/{dir}/**)"));
        let fs = "/sandbox/filesystem";
        has(&format!("{fs}/denyWrite"), dir);
        has(&format!("{fs}/denyWrite"), "/code/web/.git".into());
        has(&format!("{fs}/denyRead"), "/Users/me".into());
        has(
            &format!("{fs}/denyRead"),
            "/Users/me/.cargo/credentials.toml".into(),
        );
        has(&format!("{fs}/allowRead"), "/Users/me/.cargo".into());
        has(&format!("{fs}/allowRead"), wt.display().to_string());
        assert_eq!(s["sandbox"]["filesystem"]["allowWrite"], json!([wt]));
        for (at, want) in [
            ("/sandbox/enabled", json!(true)),
            ("/sandbox/failIfUnavailable", json!(true)),
            ("/sandbox/allowUnsandboxedCommands", json!(false)),
            ("/sandbox/network/deniedDomains", json!(["*"])),
        ] {
            assert_eq!(s.pointer(at), Some(&want), "{at}");
        }
        let run = s["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            run.starts_with(r"'/opt/b'\''s/bana-manager' issue-hook --home "),
            "{run}"
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_links_open_the_folder_with_the_words_typed() {
        let home = Path::new("/Users/me/.bana");
        let start = "claude://code/new?folder=%2FUsers%2Fme%2F.bana%2Fissues.d&q=";
        for l in [setup_link(home), start_link(home)] {
            let words = l.strip_prefix(start).unwrap();
            assert!(
                words.contains(&fix::url_encode(TASK)) && !words.contains([' ', '&', '"']),
                "{l}"
            );
        }
        assert!(TASK.contains(TASK_IS) && !TASK.contains(SETUP_IS));
        assert!(setup_link(home).contains(&fix::url_encode(SETUP_IS)));
    }

    #[test]
    fn a_look_that_finds_nothing_ends_before_claude_is_asked() {
        let home = home("look", State::Queued);
        let asked = RefCell::new(0);
        let say = |prompt: &str, answer: Result<Value, String>| {
            let input = json!({"hook_event_name": "UserPromptSubmit", "session_id": "new", "prompt": prompt});
            hook(&home, &input, &|path, _| {
                assert_eq!(path, "/ci/v1/issues/look");
                *asked.borrow_mut() += 1;
                answer.clone()
            })
        };
        let none = Ok(json!({"why": "No issue waits for Claude."}));
        let v = say(TASK, none.clone()).unwrap();
        assert_eq!(
            (&v["decision"], &v["reason"]),
            (&json!("block"), &json!("No issue waits for Claude."))
        );
        // An issue waits: Claude is asked.
        assert_eq!(say(TASK, Ok(json!({"why": null}))), None);
        let v = say(TASK, Err("connection refused".into())).unwrap();
        assert_eq!(v["reason"], "bana does not answer: connection refused");
        assert_eq!(*asked.borrow(), 3);
        // The request that makes the task, and whatever else the owner writes.
        let setup = format!("{SETUP_IS}.\n- Instructions, word for word: {TASK}");
        assert_eq!(say(&setup, none.clone()), None);
        assert_eq!(say("Make it blue.", none), None);
        assert_eq!(*asked.borrow(), 3);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_session_with_an_issue_is_answered_and_told_what_came_of_it() {
        let home = home("hook", State::Running);
        let sent = RefCell::new(Vec::new());
        let ask = |path: &str, body: &Value| {
            sent.borrow_mut().push((path.to_string(), body.clone()));
            Ok(json!({"message": "bana put it on GitHub: URL"}))
        };
        let run = |event: &str, session: &str, more: Value| {
            let mut input = json!({"hook_event_name": event, "session_id": session});
            input
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            hook(&home, &input, &ask)
        };
        let v = run("PermissionRequest", SID, json!({"tool_name": "Bash"})).unwrap();
        let decision = &v["hookSpecificOutput"]["decision"];
        assert_eq!(decision["behavior"], "deny");
        // The owner's own sessions there are theirs.
        assert_eq!(run("PermissionRequest", "other", json!({})), None);
        assert_eq!(run("Stop", "other", json!({})), None);

        let bg = json!({"background_tasks": [{"id": "b1"}], "last_assistant_message": "Soon."});
        assert_eq!(run("Stop", SID, bg), None);
        assert!(sent.borrow().is_empty());

        let v = run("Stop", SID, json!({"last_assistant_message": "Done."})).unwrap();
        assert_eq!(v["systemMessage"], "bana put it on GitHub: URL");
        let limit =
            json!({"error": "rate_limit", "last_assistant_message": "You've hit your limit"});
        run("StopFailure", SID, limit);
        let want = |said: &str, failed: Value| {
            let body = json!({"session": SID, "said": said, "failed": failed});
            ("/ci/v1/issues/finish".to_string(), body)
        };
        assert_eq!(
            *sent.borrow(),
            [
                want("Done.", Value::Null),
                want("", json!("You've hit your limit"))
            ]
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn looked_is_when_the_task_last_looked() {
        let home = home("looked", State::Queued);
        assert_eq!(looked(&home), None);
        look(&home).unwrap();
        assert!((fix::now() - looked(&home).unwrap()).abs() < 60);
        std::fs::remove_dir_all(home).unwrap();
    }
}
