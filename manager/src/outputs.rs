//! What a build's jobs made, kept without the project asking for it.
//!
//! act removes a job's workspace (its container, or on a Mac its directory)
//! when the job ends, so a job's own last step has to keep its files. For a
//! build of the whole workflow, the daemon runs a copy of the workflow with
//! that step added to each job ([`with_step`]): `outputs.sh`, which finds the
//! programs, packages and web apps the job made and puts them in
//! `builds/<id>/out/`, bound into act's containers at the same path. Once the
//! build is green, [`collect`] takes them into `builds/<id>/built/`.
//!
//! The step cannot fail its job (`continue-on-error`, ten minutes at most).
//! These files are for whoever wants to try the build. They are never a
//! release's: those are what the workflow uploads ([`crate::artifacts`]).

use std::path::Path;

const SCRIPT: &str = include_str!("outputs.sh");
/// The added step's name.
pub const STEP: &str = "bana: keep what this job built";

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Neither blank nor a comment.
fn says(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && !t.starts_with('#')
}

/// The key of a `key:` line that a block follows; none for any other line.
fn opens(line: &str) -> Option<&str> {
    let (k, rest) = line.trim().split_once(':')?;
    let rest = rest.trim();
    (rest.is_empty() || rest.starts_with('#')).then(|| k.trim_matches(['"', '\'']))
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `workflow` with bana's step after the last one of each job, keeping files
/// in `out`; none when no job's steps are a plain block list. A job written
/// another way (steps in brackets, or a reusable workflow's) stays as it is.
/// The caller checks that act lists the same jobs in it.
pub fn with_step(workflow: &str, out: &Path, project: &str) -> Option<String> {
    let lines: Vec<&str> = workflow.lines().collect();
    let out = out.to_str()?;
    let start = lines
        .iter()
        .position(|l| indent(l) == 0 && opens(l) == Some("jobs"))?;
    // The lines the steps go after, with their indent and job.
    let mut at: Vec<(usize, usize, String)> = Vec::new();
    let (mut job_in, mut key_in) = (None, None);
    let mut job = String::new();
    let mut i = start + 1;
    while i < lines.len() {
        let (l, n) = (lines[i], indent(lines[i]));
        i += 1;
        if !says(l) {
            continue;
        }
        if n == 0 {
            break;
        }
        let j = *job_in.get_or_insert(n);
        if n <= j {
            job = opens(l).unwrap_or_default().to_string();
            key_in = None;
            continue;
        }
        if n != *key_in.get_or_insert(n) || opens(l) != Some("steps") || job.is_empty() {
            continue;
        }
        let Some(first) = lines[i..].iter().find(|l| says(l)) else {
            break;
        };
        let item = indent(first);
        if item < n || !first.trim_start().starts_with("- ") {
            continue;
        }
        let mut last = i;
        while i < lines.len() {
            let (l, m) = (lines[i], indent(lines[i]));
            if m > item || m == item && l[m..].starts_with('-') {
                if !l.trim().is_empty() {
                    last = i;
                }
            } else if says(l) {
                break;
            }
            i += 1;
        }
        at.push((last, item, job.clone()));
    }
    if at.is_empty() {
        return None;
    }
    let mut text = String::new();
    let mut at = at.into_iter().peekable();
    for (i, l) in lines.iter().enumerate() {
        text.push_str(l);
        text.push('\n');
        if let Some((_, n, job)) = at.next_if(|(last, ..)| *last == i) {
            let pad = " ".repeat(n);
            text.push_str(&format!(
                "{pad}- name: {}\n{pad}  shell: sh\n{pad}  working-directory: ${{{{ github.workspace }}}}\n\
                 {pad}  continue-on-error: true\n{pad}  timeout-minutes: 10\n{pad}  env:\n\
                 {pad}    BANA_OUT: {}\n{pad}    BANA_JOB: {}\n{pad}    BANA_PROJECT: {}\n{pad}  run: |\n",
                quoted(STEP),
                quoted(out),
                quoted(&job),
                quoted(project),
            ));
            for s in SCRIPT.lines() {
                if s.is_empty() {
                    text.push('\n');
                } else {
                    text.push_str(&format!("{pad}    {s}\n"));
                }
            }
        }
    }
    Some(text)
}

/// Whether an uploaded file is a program or a package, so that the workflow
/// chose what it offers and bana adds nothing to it.
pub fn is_binary(name: &str) -> bool {
    const PACKAGES: [&str; 14] = [
        ".dmg",
        ".pkg",
        ".deb",
        ".rpm",
        ".appimage",
        ".msi",
        ".exe",
        ".apk",
        ".aab",
        ".ipa",
        ".whl",
        ".jar",
        ".vsix",
        ".tar.gz",
    ];
    let name = name.to_ascii_lowercase();
    crate::artifacts::platform(&name).is_some() || PACKAGES.iter().any(|p| name.ends_with(p))
}

/// Moves the jobs' files from `dir/out` to `dir/built`, made anew: plain
/// files with plain names only. Their names and sizes, by name.
pub fn collect(dir: &Path) -> Result<Vec<(String, u64)>, String> {
    let (out, built) = (dir.join("out"), dir.join("built"));
    let _ = std::fs::remove_dir_all(&built);
    std::fs::create_dir_all(&built).map_err(|e| format!("{}: {e}", built.display()))?;
    let mut files = Vec::new();
    for e in std::fs::read_dir(&out).map_err(|e| format!("{}: {e}", out.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let Some(name) = e.file_name().to_str().map(String::from) else {
            continue;
        };
        // DirEntry's metadata does not follow links.
        let meta = e.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file()
            || meta.len() == 0
            || name.starts_with(['.', '-'])
            || crate::artifacts::normalize(&name) != name
        {
            continue;
        }
        std::fs::rename(e.path(), built.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        files.push((name, meta.len()));
    }
    files.sort();
    if files.is_empty() {
        let _ = std::fs::remove_dir(&built);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WF: &str = "name: ci
on: workflow_dispatch
jobs:
  # the first
  linux:
    runs-on: ubuntu-latest
    env:
      TEXT: |
        steps:
          - not a step
    steps:
      - uses: actions/checkout@v4
      - name: last
        run: |
          echo one

          # a comment of the script's
  # the next job
  mac:
    runs-on: macos-latest
    steps:
    - run: make
    timeout-minutes: 5
  reuse:
    uses: ./.github/workflows/other.yml
  flow:
    runs-on: ubuntu-latest
    steps: [{ run: make }]
env:
  A: b
";

    #[test]
    fn the_step_comes_last_in_each_job_and_nothing_else_changes() {
        let got = with_step(WF, Path::new("/h/it's here/out"), "wid").unwrap();
        let name = format!("- name: '{STEP}'");
        assert_eq!(got.matches(&name).count(), 2);
        assert!(got.contains(&format!(
            "          # a comment of the script's\n      {name}\n        shell: sh\n"
        )));
        assert!(got.contains(&format!("    - run: make\n    {name}\n      shell: sh\n")));
        assert!(got.contains("exit 0\n    timeout-minutes: 5\n"));
        assert!(got.contains("BANA_OUT: '/h/it''s here/out'\n"));
        assert!(got.contains("BANA_JOB: 'linux'\n") && got.contains("BANA_JOB: 'mac'\n"));
        // Without the added lines, it is the workflow.
        let mut kept = Vec::new();
        let mut skip = None;
        for l in got.lines() {
            if l.trim_start() == name {
                skip = Some(indent(l));
                continue;
            }
            if let Some(n) = skip {
                if l.is_empty() || indent(l) > n {
                    continue;
                }
                skip = None;
            }
            kept.push(l);
        }
        assert_eq!(kept.join("\n") + "\n", WF);
    }

    #[test]
    fn a_workflow_with_no_plain_steps_is_left_alone() {
        for wf in [
            "on: workflow_dispatch\n",
            "jobs:\n  a:\n    uses: ./x.yml\n",
            "jobs: { a: { steps: [] } }\n",
            "jobs:\n  a:\n    steps:\n",
            "jobs:\n  a:\n    steps:\n      [{ run: x }]\n",
        ] {
            assert_eq!(with_step(wf, Path::new("/o"), "p"), None, "{wf}");
        }
    }

    #[test]
    fn only_plain_files_are_taken() {
        let d = std::env::temp_dir().join(format!("bana-outputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(collect(&d).is_err());
        std::fs::create_dir_all(d.join("out/dir")).unwrap();
        for (n, t) in [
            ("b.tar.gz", "bb"),
            ("a.dmg", "a"),
            ("empty", ""),
            (".x", "x"),
            ("a b", "x"),
        ] {
            std::fs::write(d.join("out").join(n), t).unwrap();
        }
        std::os::unix::fs::symlink("/etc/passwd", d.join("out/link")).unwrap();
        let got = collect(&d).unwrap();
        assert_eq!(got, [("a.dmg".to_string(), 1), ("b.tar.gz".to_string(), 2)]);
        assert_eq!(std::fs::read_dir(d.join("built")).unwrap().count(), 2);
        // Again, with nothing new: none, and no directory.
        std::fs::remove_file(d.join("built/a.dmg")).unwrap();
        assert_eq!(collect(&d).unwrap(), []);
        assert!(!d.join("built").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_upload_that_is_a_program_or_a_package() {
        for n in [
            "demo-linux-x64.tar.gz",
            "Demo.DMG",
            "a.whl",
            "w-windows-x64.zip",
        ] {
            assert!(is_binary(n), "{n}");
        }
        for n in ["shot.png", "report.zip", "SHA256SUMS", "log.txt"] {
            assert!(!is_binary(n), "{n}");
        }
    }
}
