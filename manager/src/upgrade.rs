//! A newer bana, found and installed by the daemon itself. A minute after it
//! starts, then every five, `curl` asks `<releases>/latest` where it
//! redirects, with the settings' PATH (no API, no token). The tag after
//! `/tag/` is kept in memory while it is newer than this bana
//! ([`crate::registry::Registry::latest`]): the health, the page, the menu
//! bar, `bana list` and `bana daemon status` say so. A failure keeps what was
//! known, with one line in the log.
//!
//! Then the daemon takes the machine's one build slot, so no build runs, and
//! starts `bana upgrade TAG` ([`run`]) outside itself, since that restarts
//! it. If the new daemon does not come up, bana's install puts this one back,
//! and [`refused`] says not to try that release again. Any other failure is
//! tried again after [`RETRY`].
//!
//! `bana upgrade --auto off` leaves the installing to the owner
//! (`~/.bana/.no-auto-upgrade`). `~/.bana/.no-upgrade-check`, or
//! BANA_RELEASES=off, stops the asking too. BANA_RELEASES names another
//! releases page (a mirror, or tests).

use crate::daemon::{Machine, MACHINE_DIR};
use crate::notes;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::process::Command;

/// bana's releases.
pub const RELEASES: &str = "https://github.com/tjrb-xyz/bana/releases";
/// The first check, after the daemon starts.
const FIRST: Duration = Duration::from_secs(60);
/// Then this often.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// A release that could not be installed (no network, say) is tried again
/// after this.
pub const RETRY: Duration = Duration::from_secs(60 * 60);
/// An upgrade that takes longer holds the builds no more. It goes on, and
/// waits for a running build itself.
const LONGEST: Duration = Duration::from_secs(30 * 60);

/// Its file in bana's home turns the check off.
pub const OFF: &str = ".no-upgrade-check";
/// Its file in bana's home: a newer bana is only told, not installed.
pub const BY_HAND: &str = ".no-auto-upgrade";
/// In bana's home, the release the owner went back from (`bana upgrade
/// vOLDER`): not installed again by itself.
pub const WENT_BACK: &str = ".went-back-from";
/// In bana's home, the last upgrade the daemon started ([`Attempt`]).
const ATTEMPT: &str = "upgrade.json";
/// In bana's home, what that upgrade printed.
pub const LOG: &str = "upgrade.log";

/// How long until the first check, and between two: BANA_UPGRADE_EVERY
/// (seconds, for tests) is both.
pub fn waits(env: Option<&str>) -> (Duration, Duration) {
    match env.and_then(|e| e.parse().ok()) {
        Some(s) if s > 0 => (Duration::from_secs(s), Duration::from_secs(s)),
        _ => (FIRST, EVERY),
    }
}

/// The releases page to ask, from BANA_RELEASES; None when it is off.
pub fn releases(env: Option<&str>) -> Option<String> {
    match env {
        Some("off") => None,
        Some(r) if !r.is_empty() => Some(r.trim_end_matches('/').to_string()),
        _ => Some(RELEASES.to_string()),
    }
}

/// The check is off in bana's home `home`, or for BANA_RELEASES `env`.
pub fn off(home: &Path, env: Option<&str>) -> bool {
    home.join(OFF).exists() || releases(env).is_none()
}

/// `vX.Y.Z` (or `vX.Y.Z-pre`) after `/tag/` in where `latest` redirects.
/// None without one (no release yet: GitHub redirects to the releases).
pub fn tag_from_redirect(url: &str) -> Option<String> {
    let (_, tag) = url.trim().rsplit_once("/tag/")?;
    let (core, pre) = match tag.strip_prefix('v')?.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (tag.strip_prefix('v')?, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let pre_ok = pre.is_none_or(|p| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    });
    (parts.len() == 3 && parts.iter().all(number) && pre_ok).then(|| tag.to_string())
}

/// `tag` is a newer bana than version `current`.
pub fn newer(tag: &str, current: &str) -> bool {
    notes::version_cmp(tag, current) == Ordering::Greater
}

/// Asks `<releases>/latest` once, with `path` as PATH. Ok(Some(tag)) when a
/// newer bana than `current` is out, Ok(None) when not (or no release yet),
/// Err when curl failed.
pub async fn check(releases: &str, path: &str, current: &str) -> Result<Option<String>, String> {
    let latest = format!("{releases}/latest");
    let run = Command::new("curl")
        .args(["-fsS", "--max-time", "20", "-o", "/dev/null"])
        .args(["-w", "%{redirect_url}", &latest])
        .env("PATH", path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let o = match tokio::time::timeout(Duration::from_secs(30), run).await {
        Err(_) => return Err(format!("curl {latest}: took longer than 30 s")),
        Ok(Err(e)) => return Err(format!("curl: {e}")),
        Ok(Ok(o)) => o,
    };
    if !o.status.success() {
        let why = String::from_utf8_lossy(&o.stderr);
        return Err(format!("curl {latest}: {}", why.trim()));
    }
    let tag = tag_from_redirect(&String::from_utf8_lossy(&o.stdout));
    Ok(tag.filter(|t| newer(t, current)))
}

/// What a check found, into what is known: the newer tag, or none; a
/// failure keeps what was known. True when that changed.
pub fn remember(known: &Mutex<Option<String>>, found: &Result<Option<String>, String>) -> bool {
    let Ok(found) = found else { return false };
    let mut k = known.lock().unwrap_or_else(|e| e.into_inner());
    let changed = *k != *found;
    k.clone_from(found);
    changed
}

/// What the daemon wrote before it started an upgrade: the new daemon reads
/// that it updated itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub tag: String,
    /// The version before.
    pub from: String,
    /// When, in seconds.
    pub at: i64,
}

/// The upgrade that made this bana, `version`, when the daemon did it itself.
pub fn upgraded(home: &Path, version: &str) -> Option<Attempt> {
    let text = std::fs::read_to_string(home.join(ATTEMPT)).ok()?;
    let a: Attempt = serde_json::from_str(&text).ok()?;
    (a.tag.strip_prefix('v') == Some(version)).then_some(a)
}

/// The owner installs newer banas by hand: `bana upgrade --auto off`, or a
/// daemon that no service runs (`bana daemon run` says so in `env`,
/// BANA_AUTO_UPGRADE).
pub fn by_hand(home: &Path, env: Option<&str>) -> bool {
    env == Some("off") || home.join(BY_HAND).exists()
}

/// Why `tag` is not installed by itself, if it is not: its daemon did not come
/// up here (install kept it as daemon.d.bad), or the owner went back from it.
pub fn refused(home: &Path, tag: &str) -> Option<String> {
    let bad = home.join(format!("{MACHINE_DIR}.bad/bin/bana"));
    let bad = std::fs::read_to_string(bad).unwrap_or_default();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    if bad
        .lines()
        .any(|l| l.strip_prefix("BANA_VERSION=") == Some(version))
    {
        return Some(format!(
            "it did not start here, so bana stays as it is until the next release (why: {})",
            home.join(LOG).display()
        ));
    }
    let back = std::fs::read_to_string(home.join(WENT_BACK)).unwrap_or_default();
    let back = back.trim();
    if !back.is_empty() && !newer(tag, back.strip_prefix('v').unwrap_or(back)) {
        return Some("you went back from it: bana takes the next release, or bana upgrade".into());
    }
    None
}

/// Runs `command upgrade tag`, its output in [`LOG`], and waits for its end.
/// It restarts this daemon, so it must outlive it: in a session of its own
/// (launchd kills what is left of a job's process group), and under systemd in
/// a unit of its own (which kills what is left of the service's cgroup).
///
/// Returns only when this daemon was not replaced: why.
pub async fn run(command: &Path, tag: &str, m: &Machine, from: &str) -> String {
    let log = m.home.join(LOG);
    let attempt = Attempt {
        tag: tag.into(),
        from: from.into(),
        at: crate::daemon::now(),
    };
    let text = serde_json::to_string(&attempt).unwrap_or_default();
    // Install prints the page's link, with its token: the log is the owner's.
    let fresh = || {
        std::fs::write(m.home.join(ATTEMPT), text)?;
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true).mode(0o600);
        o.open(&log).map(drop)
    };
    if let Err(e) = fresh() {
        return format!("{}: {e}", m.home.display());
    }
    let mut env = vec![
        ("PATH".to_string(), m.path.clone()),
        ("BANA_UPGRADE_LOG".into(), log.display().to_string()),
    ];
    if m.home_set {
        env.push(("BANA_HOME".into(), m.home.display().to_string()));
    }
    if let Ok(r) = std::env::var("BANA_RELEASES") {
        env.push(("BANA_RELEASES".into(), r));
    }
    // systemd sets INVOCATION_ID for what a unit runs.
    let mut run = if cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some() {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--collect", "--quiet", "--wait"]);
        c.args(env.iter().map(|(k, v)| format!("--setenv={k}={v}")));
        c.arg("--").arg(command);
        c
    } else {
        let mut c = Command::new(command);
        // SAFETY: setsid is async-signal-safe, and the closure does nothing else.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            })
        };
        c
    };
    run.args(["upgrade", tag])
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let ended = match run.spawn() {
        Err(e) => return format!("{}: {e}", command.display()),
        Ok(mut c) => tokio::time::timeout(LONGEST, c.wait()).await,
    };
    match ended {
        Err(_) => format!("it takes longer than {} min", LONGEST.as_secs() / 60),
        Ok(Err(e)) => format!("{}: {e}", command.display()),
        Ok(Ok(_)) => last_line(&std::fs::read_to_string(&log).unwrap_or_default()),
    }
}

/// The line of an upgrade's output that says why it ended: the last, but
/// install.sh's own about the hook, which said why before.
fn last_line(log: &str) -> String {
    let line = log
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.contains("hook failed"));
    line.unwrap_or("it said nothing")
        .chars()
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn tag_from_redirect_accepts_and_rejects() {
        let r = "https://github.com/tjrb-xyz/bana/releases";
        for (url, want) in [
            (format!("{r}/tag/v0.2.0"), Some("v0.2.0")),
            (format!("{r}/tag/v1.10.3-rc.1\n"), Some("v1.10.3-rc.1")),
            (format!("{r}/tag/v0.2"), None),
            (format!("{r}/tag/0.2.0"), None),
            (format!("{r}/tag/v0.2.0-"), None),
            (format!("{r}/tag/v0.2.0;rm"), None),
            (format!("{r}/tag/v0.2.0/x"), None),
            (format!("{r}/tag/"), None),
            (r.to_string(), None),
            (String::new(), None),
        ] {
            assert_eq!(tag_from_redirect(&url).as_deref(), want, "{url}");
        }
    }

    #[test]
    fn newer_only_when_version_cmp_higher() {
        assert!(newer("v0.2.0", "0.1.0"));
        assert!(newer("v0.1.1", "0.1.0"));
        assert!(newer("v0.1.0", "0.1.0-rc.1"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("v0.1.0-rc.1", "0.1.0"));
        assert!(!newer("v0.0.9", "0.1.0"));
    }

    #[test]
    fn off_file_skips() {
        let home = std::env::temp_dir().join(format!("bana-upgrade-off-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        assert!(!off(&home, None));
        assert!(off(&home, Some("off")));
        assert!(!off(&home, Some("http://127.0.0.1:1/r")));
        std::fs::write(home.join(OFF), "").unwrap();
        assert!(off(&home, None));
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(releases(None).as_deref(), Some(RELEASES));
        assert_eq!(
            releases(Some("https://m/r/")).as_deref(),
            Some("https://m/r")
        );
    }

    /// A curl on PATH that answers `$ANSWER`, or fails.
    fn fake_curl(dir: &Path, answer: &str) -> String {
        std::fs::create_dir_all(dir).unwrap();
        let curl = dir.join("curl");
        let script = match answer {
            "fail" => "#!/bin/sh\necho 'curl: (6) no host' >&2\nexit 6\n".to_string(),
            a => format!("#!/bin/sh\nprintf '%s' '{a}'\n"),
        };
        std::fs::write(&curl, script).unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        format!("{}:/usr/bin:/bin", dir.display())
    }

    #[tokio::test]
    async fn check_with_fake_curl_sets_keeps_or_ignores() {
        let dir = std::env::temp_dir().join(format!("bana-upgrade-curl-{}", std::process::id()));
        let r = "https://example.test/o/r/releases";
        let known = Mutex::new(None);
        let path = fake_curl(&dir, &format!("{r}/tag/v9.9.9"));
        let found = check(r, &path, "0.1.0").await;
        assert_eq!(found, Ok(Some("v9.9.9".into())));
        assert!(remember(&known, &found), "set");
        let path = fake_curl(&dir, "fail");
        let found = check(r, &path, "0.1.0").await;
        assert!(found.as_ref().unwrap_err().contains("no host"), "{found:?}");
        assert!(!remember(&known, &found));
        assert_eq!(known.lock().unwrap().as_deref(), Some("v9.9.9"), "kept");
        let path = fake_curl(&dir, &format!("{r}/tag/v0.1.0"));
        let found = check(r, &path, "0.1.0").await;
        assert_eq!(found, Ok(None), "the same: not newer");
        assert!(remember(&known, &found));
        assert_eq!(*known.lock().unwrap(), None);
        let path = fake_curl(&dir, r);
        assert_eq!(check(r, &path, "0.1.0").await, Ok(None), "no release yet");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn home(name: &str) -> std::path::PathBuf {
        let h = std::env::temp_dir().join(format!("bana-upgrade-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(&h).unwrap();
        h
    }

    #[test]
    fn a_release_that_did_not_start_or_was_left_is_not_tried_again() {
        let h = home("refused");
        assert_eq!(refused(&h, "v0.2.0"), None);
        let bad = h.join("daemon.d.bad/bin");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("bana"), "#!/bin/bash\nBANA_VERSION=0.2.0\n").unwrap();
        assert!(refused(&h, "v0.2.0").unwrap().contains("did not start"));
        assert_eq!(refused(&h, "v0.2.1"), None, "the next one is");
        std::fs::remove_dir_all(h.join("daemon.d.bad")).unwrap();
        std::fs::write(h.join(WENT_BACK), "v0.2.1\n").unwrap();
        assert!(refused(&h, "v0.2.0").is_some(), "older than the one left");
        assert!(refused(&h, "v0.2.1").unwrap().contains("went back"));
        assert_eq!(refused(&h, "v0.2.2"), None);
        std::fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn by_hand_and_waits() {
        let h = home("by-hand");
        assert!(!by_hand(&h, None));
        assert!(by_hand(&h, Some("off")), "bana daemon run");
        std::fs::write(h.join(BY_HAND), "").unwrap();
        assert!(by_hand(&h, None));
        std::fs::remove_dir_all(&h).unwrap();
        assert_eq!(waits(None), (FIRST, EVERY));
        assert_eq!(waits(Some("0")), (FIRST, EVERY));
        let two = Duration::from_secs(2);
        assert_eq!(waits(Some("2")), (two, two));
    }

    /// `bana upgrade` runs apart from the daemon, with its PATH and home, and
    /// what it printed says why nothing came of it.
    #[tokio::test]
    async fn run_starts_the_command_in_its_own_session() {
        let h = home("run");
        let bana = h.join("bana");
        let script = "#!/bin/sh\nexec >\"$BANA_UPGRADE_LOG\"\n\
            echo \"$* $PATH $BANA_HOME $(($(ps -o sid= -p $$))) $$\" >\"$BANA_HOME/ran\"\n\
            echo 'could not download it: nothing changed'\n\
            echo 'bana installer: the pre-install hook failed; nothing changed'\nexit 1\n";
        std::fs::write(&bana, script).unwrap();
        std::fs::set_permissions(&bana, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(h.join(MACHINE_DIR)).unwrap();
        let settings = format!("home = {}\npath = /usr/bin:/bin\n", h.display());
        std::fs::write(h.join(MACHINE_DIR).join("settings"), settings).unwrap();
        let m = Machine::load(&h).unwrap();
        let why = run(&bana, "v0.2.0", &m, "0.1.0").await;
        assert_eq!(why, "could not download it: nothing changed");
        let mode = std::fs::metadata(h.join(LOG)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "it has the page's token");
        let ran = std::fs::read_to_string(h.join("ran")).unwrap();
        let ran: Vec<&str> = ran.split_whitespace().collect();
        let home = h.display().to_string();
        assert_eq!(ran[..4], ["upgrade", "v0.2.0", "/usr/bin:/bin", &home]);
        // macOS's ps has no sid: 0 there.
        assert!(ran[4] == ran[5] || cfg!(target_os = "macos"), "{ran:?}");
        // The daemon after it, when it is that version, did it itself.
        let a = upgraded(&h, "0.2.0").unwrap();
        assert_eq!((a.tag.as_str(), a.from.as_str()), ("v0.2.0", "0.1.0"));
        assert_eq!(upgraded(&h, "0.1.0"), None, "still the one before");
        let why = run(&h.join("gone"), "v0.2.0", &m, "0.1.0").await;
        assert!(why.contains("gone: "), "{why}");
        std::fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn last_line_says_why() {
        assert_eq!(last_line("a\nb: no\n\n"), "b: no");
        assert_eq!(
            last_line("why\nbana installer: the pre-install hook failed; nothing changed\n"),
            "why"
        );
        assert_eq!(last_line(""), "it said nothing");
    }
}
