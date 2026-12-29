//! BRANCH-DEP.md: which branch depends on which others, as a table in the
//! project's repository that people and agents edit. A branch's automatic
//! build waits for the branches it depends on ([`crate::daemon`]).
//!
//! Pure. The daemon reads the default branch's file, whose rows count for every
//! branch, and each branch's own copy, where only the row of that branch
//! counts ([`effective`]): a branch can hold back its own build and no other's.

use std::collections::{BTreeMap, BTreeSet};

/// The file, at the repository's root.
pub const FILE: &str = "BRANCH-DEP.md";

/// Each branch (`feature/b`) with the branches it depends on.
pub type Table = BTreeMap<String, Vec<String>>;

/// The rows of the file's Markdown tables: the first cell is the branch, the
/// second what it depends on, separated by commas or spaces (`none`, `-` or
/// nothing: no branch). Later cells are notes. The header and what is in a
/// code block are left out; a branch with two rows has both.
pub fn parse(text: &str) -> Table {
    let mut out = Table::new();
    let mut code = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with("```") || line.starts_with("~~~") {
            code = !code;
            continue;
        }
        let Some(row) = line.strip_prefix('|').filter(|_| !code) else {
            continue;
        };
        let mut cells = row.split('|').map(names);
        let (Some(branch), Some(on)) = (cells.next(), cells.next()) else {
            continue;
        };
        let [branch] = &branch[..] else { continue };
        let rule = branch.chars().all(|c| matches!(c, '-' | ':'));
        if rule || branch.eq_ignore_ascii_case("branch") {
            continue;
        }
        let deps = out.entry(branch.clone()).or_default();
        for d in on {
            if d != "-" && !d.eq_ignore_ascii_case("none") && !deps.contains(&d) {
                deps.push(d);
            }
        }
    }
    out
}

/// The names in a cell, without their backticks.
fn names(cell: &str) -> Vec<String> {
    cell.split(|c: char| c == ',' || c.is_whitespace())
        .map(|n| n.trim_matches('`'))
        .filter(|n| !n.is_empty())
        .map(String::from)
        .collect()
}

/// The table that counts: the default branch's rows, and for a branch without
/// one there, its row in its own copy (`own`: each branch's copy).
pub fn effective<'a>(
    default: &Table,
    own: impl IntoIterator<Item = (&'a str, &'a Table)>,
) -> Table {
    let mut out = default.clone();
    for (branch, table) in own {
        if let (false, Some(deps)) = (out.contains_key(branch), table.get(branch)) {
            out.insert(branch.to_string(), deps.clone());
        }
    }
    out
}

/// `table` without what would wait forever: a branch that depends on itself,
/// straight or through others, does not wait for that one.
pub fn without_cycles(table: &Table) -> Table {
    table
        .iter()
        .map(|(branch, deps)| {
            let deps = deps.iter().filter(|d| !reaches(table, d, branch));
            (branch.clone(), deps.cloned().collect())
        })
        .collect()
}

/// Whether `from` is `to`, or depends on it.
fn reaches(table: &Table, from: &str, to: &str) -> bool {
    let (mut seen, mut next) = (BTreeSet::new(), vec![from]);
    while let Some(b) = next.pop() {
        if b == to {
            return true;
        }
        if seen.insert(b) {
            next.extend(table.get(b).into_iter().flatten().map(String::as_str));
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[(&str, &[&str])]) -> Table {
        rows.iter()
            .map(|(b, d)| (b.to_string(), d.iter().map(|d| d.to_string()).collect()))
            .collect()
    }

    #[test]
    fn rows_of_the_table() {
        let text = "# Branches\n\n| Branch | Depends on | Notes |\n|:---|---|---|\n\
            | `b` | `a` | see PR 9, after a |\n|c|a, `b`|\n  | d | none | |\n| e | - |\n| f | |\n\
            | b | x a | twice |\n| two words | a |\n| lone\ntext | g | a |\n\
            ```\n| `ex` | `a` | an example |\n```\n| z/1 | y/2 | |\r\n";
        assert_eq!(
            parse(text),
            table(&[
                ("b", &["a", "x"]),
                ("c", &["a", "b"]),
                ("d", &[]),
                ("e", &[]),
                ("f", &[]),
                ("z/1", &["y/2"]),
            ])
        );
        assert_eq!(parse(""), Table::new());
    }

    #[test]
    fn banas_own_file_reads() {
        let t = parse(include_str!("../../BRANCH-DEP.md"));
        assert!(!t.contains_key("feature/page"), "the example: {t:?}");
    }

    #[test]
    fn a_branch_speaks_for_itself_and_the_default_branch_for_all() {
        let default = table(&[("b", &[]), ("c", &["a"])]);
        let b = table(&[("b", &["a"]), ("d", &["a"])]);
        let d = table(&[("d", &["b"]), ("c", &["d"])]);
        assert_eq!(
            effective(&default, [("b", &b), ("d", &d)]),
            table(&[("b", &[]), ("c", &["a"]), ("d", &["b"])])
        );
    }

    #[test]
    fn a_circle_waits_for_nothing() {
        let t = table(&[
            ("a", &["b", "x"]),
            ("b", &["c"]),
            ("c", &["a"]),
            ("d", &["a", "d"]),
        ]);
        assert_eq!(
            without_cycles(&t),
            table(&[("a", &["x"]), ("b", &[]), ("c", &[]), ("d", &["a"])])
        );
    }
}
