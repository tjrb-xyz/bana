//! A release's package: one directory to publish, or to hand to someone, made
//! from a green build ([`crate::daemon`] writes it in
//! `builds/<id>/package/<tag>/`):
//!
//! - the build's release files, and the installers for its archives;
//! - `README.md`: the project's at the built commit (`release.readme` names
//!   another file), else a short one ([`readme`]);
//! - `CHANGELOG.md`: this version's notes over what came before
//!   ([`changelog`]);
//! - `SHA256SUMS` over all of them.
//!
//! A file of those names that the build itself uploaded is the package's.
//!
//! A public release repository of private code (`bana split`) gets only what
//! was written for it: the project's own README and CHANGELOG.md stay out,
//! unless `release.readme` names one.
//!
//! This module is the pure part; the daemon reads git and gh, and writes.

use crate::notes;
use crate::release;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Where a project's README may be, when `release.readme` names none.
pub const READMES: [&str; 5] = [
    "README.md",
    "readme.md",
    "Readme.md",
    ".github/README.md",
    "README",
];
/// Where its changelog may be.
pub const CHANGELOGS: [&str; 3] = ["CHANGELOG.md", "changelog.md", "Changelog.md"];

/// A file of the package.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct File {
    pub name: String,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// What the daemon made for a release's notes at `rev`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Package {
    pub build: u64,
    pub rev: u64,
    pub files: Vec<File>,
    /// Why it could not be made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `release.readme`: a path in the repository, never out of it.
pub fn readme_path(conf: &str) -> Option<String> {
    release::conf_value(conf, "release.readme").filter(|p| {
        !p.is_empty() && !p.starts_with(['/', '-', ':']) && !p.split('/').any(|s| s == "..")
    })
}

/// The name a README at `path` gets in the package: `README.md`, or `README`
/// with another extension than Markdown's.
pub fn readme_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    match file.rsplit_once('.') {
        Some((_, ext)) if !ext.eq_ignore_ascii_case("md") => format!("README.{ext}"),
        None => "README".into(),
        _ => "README.md".into(),
    }
}

/// The README of a project without one: what the files are, how to install
/// them and how to check them. `install` is [`release::install`]'s.
pub fn readme(title: &str, files: &[File], install: Option<&str>) -> String {
    let mut s = format!("# {title}\n\n");
    if !files.is_empty() {
        s.push_str("| File | For |\n|---|---|\n");
        for f in files {
            s.push_str(&format!(
                "| `{}` | {} |\n",
                f.name,
                f.platform.as_deref().unwrap_or("")
            ));
        }
        s.push('\n');
    }
    if let Some(i) = install {
        s.push_str(&format!("## Install\n\n{}\n\n", i.trim()));
    }
    s.push_str(
        "## Check the files\n\n```sh\nshasum -a 256 -c SHA256SUMS   # sha256sum -c on Linux\n```\n\n\
         [CHANGELOG.md](CHANGELOG.md) says what changed.\n",
    );
    s
}

/// A release published earlier, for a project without a changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Past {
    pub tag: String,
    /// `2026-12-27`.
    pub day: String,
    pub notes: String,
}

/// `gh api` for [`past`]: the newest hundred releases.
pub fn past_path(repo: &str) -> String {
    format!("repos/{repo}/releases?per_page=100")
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
}

/// The versions published before `tag`, the highest first, with their notes
/// as written: without the `## Tested` and `## Install` bana put below them.
/// Prereleases are left out of a final version's.
pub fn past(json: &str, tag: &str) -> Result<Vec<Past>, String> {
    let listed: Vec<Listed> =
        serde_json::from_str(json).map_err(|e| format!("GitHub printed no releases: {e}"))?;
    let mut out: Vec<Past> = listed
        .into_iter()
        .filter(|l| !l.draft && notes::version(&l.tag_name).is_some())
        .filter(|l| notes::version_cmp(&l.tag_name, tag) == Ordering::Less)
        .filter(|l| notes::is_prerelease(tag) || !notes::is_prerelease(&l.tag_name))
        .map(|l| Past {
            day: day(l.published_at.as_deref().unwrap_or("")).to_string(),
            notes: written(&l.body.unwrap_or_default()),
            tag: l.tag_name,
        })
        .collect();
    out.sort_by(|a, b| notes::version_cmp(&b.tag, &a.tag));
    Ok(out)
}

/// `2026-12-27` of `2026-12-27T14:08:14Z`.
pub fn day(utc: &str) -> &str {
    utc.split('T').next().unwrap_or("")
}

/// A release's body without what [`release::body`] added below the notes.
fn written(body: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let mut end = body.len();
    for head in ["\n## Install\n", "\n## Tested\n"] {
        if let Some(i) = body[..end].rfind(head) {
            // Its last sections only: a heading after it is the owner's text.
            if !body[i + head.len()..end].contains("\n## ") {
                end = i;
            }
        }
    }
    body[..end].trim().to_string()
}

/// CHANGELOG.md with `tag`'s section. In the project's own (`file`) it goes
/// over the newest version's, below the introduction and an *Unreleased*
/// section; a file that has the version already stays as it is. Without one,
/// the earlier releases' notes (`past`) follow it.
pub fn changelog(file: Option<&str>, past: &[Past], tag: &str, day: &str, notes: &str) -> String {
    let new = section(tag, day, notes);
    let Some(file) = file else {
        let mut s = format!("# Changelog\n\n{new}");
        for p in past {
            s.push('\n');
            s.push_str(&section(&p.tag, &p.day, &p.notes));
        }
        return s;
    };
    let file = file.replace("\r\n", "\n");
    let heads: Vec<(usize, &str)> = headings(&file)
        .into_iter()
        .filter(|(_, l)| l.starts_with("## ") || l.starts_with("# "))
        .collect();
    if heads.iter().any(|(_, l)| names(l, tag)) {
        return file;
    }
    let at = heads
        .iter()
        .find(|(_, l)| l.starts_with("## ") && !l.to_ascii_lowercase().contains("unreleased"))
        .map_or(file.len(), |(i, _)| *i);
    let (before, after) = (file[..at].trim_end(), &file[at..]);
    let mut s = String::new();
    if !before.is_empty() {
        s.push_str(before);
        s.push_str("\n\n");
    }
    s.push_str(&new);
    if !after.is_empty() {
        s.push('\n');
        s.push_str(after);
    }
    s
}

fn section(tag: &str, day: &str, notes: &str) -> String {
    let day = if day.is_empty() {
        String::new()
    } else {
        format!(" - {day}")
    };
    format!("## {tag}{day}\n\n{}\n", under(notes.trim()))
}

/// The heading lines outside code fences, and where each starts.
fn headings(text: &str) -> Vec<(usize, &str)> {
    let (mut out, mut at, mut fenced) = (Vec::new(), 0, false);
    for line in text.split_inclusive('\n') {
        let l = line.trim_end();
        if is_fence(l) {
            fenced = !fenced;
        } else if !fenced && level(l).is_some() {
            out.push((at, l));
        }
        at += line.len();
    }
    out
}

fn is_fence(line: &str) -> bool {
    let l = line.trim_start();
    l.starts_with("```") || l.starts_with("~~~")
}

/// A heading's level: `## x` is 2.
fn level(line: &str) -> Option<usize> {
    let n = line.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&n) && line[n..].starts_with(' ')).then_some(n)
}

/// Whether a heading is `tag`'s: `## [0.2.0] - 2026-12-27`, `## v0.2.0`.
fn names(heading: &str, tag: &str) -> bool {
    let bare = |t: &str| t.strip_prefix('v').unwrap_or(t).to_string();
    heading
        .trim_start_matches('#')
        .split(|c: char| c.is_whitespace() || "[]():,".contains(c))
        .filter(|w| !w.is_empty())
        .any(|w| bare(w) == bare(tag))
}

/// Notes as the text of a `## version` section: their headings go below it.
fn under(notes: &str) -> String {
    let top = headings(notes)
        .iter()
        .filter_map(|(_, l)| level(l))
        .min()
        .unwrap_or(3);
    let more = 3usize.saturating_sub(top);
    if more == 0 {
        return notes.to_string();
    }
    let (mut out, mut fenced) = (String::new(), false);
    for line in notes.split_inclusive('\n') {
        if is_fence(line) {
            fenced = !fenced;
        } else if let Some(n) = level(line.trim_end()).filter(|_| !fenced) {
            out.push_str(&"#".repeat(more.min(6 - n)));
        }
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_changelog_takes_the_version_over_the_newest() {
        let file = "# Changelog\n\nAll of it.\n\n## [Unreleased]\n\n- soon\n\n## [0.1.0] - 2026-10-02\n\n- first\n";
        let got = changelog(
            Some(file),
            &[],
            "v0.2.0",
            "2026-12-27",
            "## Pull requests\n\n- Queue (#7)\n",
        );
        assert_eq!(
            got,
            "# Changelog\n\nAll of it.\n\n## [Unreleased]\n\n- soon\n\n## v0.2.0 - 2026-12-27\n\n### Pull requests\n\n- Queue (#7)\n\n## [0.1.0] - 2026-10-02\n\n- first\n"
        );
        // Its own section for the version is the project's to write.
        for tag in ["v0.1.0", "0.1.0"] {
            assert_eq!(changelog(Some(file), &[], tag, "2026-12-27", "x"), file);
        }
        assert_ne!(
            changelog(Some(file), &[], "v0.1.0-rc1", "2026-12-27", "x"),
            file
        );
        // No version yet: at the end. A heading in a code fence is not one.
        assert_eq!(
            changelog(
                Some("# Log\n\n```\n## v0.2.0\n```\n"),
                &[],
                "v0.2.0",
                "",
                "x"
            ),
            "# Log\n\n```\n## v0.2.0\n```\n\n## v0.2.0\n\nx\n"
        );
        assert_eq!(changelog(Some(""), &[], "v1.0", "", "x"), "## v1.0\n\nx\n");
    }

    #[test]
    fn without_one_the_earlier_releases_follow() {
        let json = r###"[
          {"tag_name": "v0.3.0", "body": "later", "published_at": "2026-12-28T00:00:00Z"},
          {"tag_name": "v0.2.0", "body": "this one", "published_at": "2026-12-27T00:00:00Z"},
          {"tag_name": "v0.1.0", "published_at": "2026-10-02T04:39:03Z", "body":
           "# First\r\n\r\n- it runs\r\n\r\n## Tested\r\n\r\n| Standard |\r\n\r\n## Install\r\n\r\n```sh\r\nx\r\n```\r\n"},
          {"tag_name": "v0.1.1", "published_at": "2026-10-03T00:00:00Z", "body": "## Install\n\nBy hand.\n\n## More\n\ny"},
          {"tag_name": "v0.2.0-rc1", "prerelease": true, "body": "rc", "published_at": "2026-12-01T00:00:00Z"},
          {"tag_name": "v0.1.2", "draft": true, "body": "draft"},
          {"tag_name": "nightly", "body": "n"}
        ]"###;
        let old = past(json, "v0.2.0").unwrap();
        assert_eq!(
            old.iter().map(|p| p.tag.as_str()).collect::<Vec<_>>(),
            ["v0.1.1", "v0.1.0"]
        );
        assert_eq!(
            changelog(None, &old, "v0.2.0", "2026-12-27", "- new\n"),
            "# Changelog\n\n## v0.2.0 - 2026-12-27\n\n- new\n\n## v0.1.1 - 2026-10-03\n\n### Install\n\nBy hand.\n\n### More\n\ny\n\n## v0.1.0 - 2026-10-02\n\n### First\n\n- it runs\n"
        );
        // A prerelease's lists the prereleases before it.
        let old = past(json, "v0.2.0-rc2").unwrap();
        assert_eq!(old[0].tag, "v0.2.0-rc1");
        assert!(past("{}", "v1").is_err());
    }

    #[test]
    fn a_readme_for_a_project_without_one() {
        let files = [
            File {
                name: "wid-linux-x64.tar.gz".into(),
                bytes: 3,
                platform: Some("linux-x64".into()),
            },
            File {
                name: "Wid.dmg".into(),
                ..File::default()
            },
        ];
        let s = readme("wid v0.2.0", &files, Some("sh install.sh\n"));
        assert!(
            s.starts_with(
                "# wid v0.2.0\n\n| File | For |\n|---|---|\n| `wid-linux-x64.tar.gz` | linux-x64 |\n| `Wid.dmg` |  |\n\n## Install\n\nsh install.sh\n\n## Check the files\n"
            ),
            "{s}"
        );
        assert!(!readme("wid v1", &[], None).contains("| File"));
    }

    #[test]
    fn which_readme() {
        assert_eq!(
            readme_path("release.readme = docs/RELEASE.md\n").as_deref(),
            Some("docs/RELEASE.md")
        );
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "-x"] {
            assert_eq!(readme_path(&format!("release.readme = {bad}\n")), None);
        }
        assert_eq!(readme_path("prefix = p\n"), None);
        for (path, name) in [
            ("docs/RELEASE.md", "README.md"),
            ("Readme.MD", "README.md"),
            ("README.rst", "README.rst"),
            ("README", "README"),
        ] {
            assert_eq!(readme_name(path), name);
        }
    }
}
