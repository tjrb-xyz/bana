# Branch dependencies

The sketchpad for work in flight: what is being built on which branch, and which branches it needs first. Claude and
other agents keep it as they work; the owner reads it, and may change anything.
[bana's daemon](docs/DAEMON.md#branches-that-depend-on-others) reads the table: a branch's build waits until every
branch it depends on has passed, or is merged.

## Work in flight

| Branch | Depends on | Work |
|---|---|---|
| `claude/project-thread-hwecj4` | none | [PR 18](https://github.com/tjrb-xyz/bana/pull/18): the page's *Computers* section: see, pause and cancel builds on every computer that runs bana. |
| `claude/project-thread-on2jv6` | none | [PR 15](https://github.com/tjrb-xyz/bana/pull/15): every green build offers what its jobs made to download. Checks pass, ready to merge. |
| `claude/project-thread-1vedtm` | none | [PR 17](https://github.com/tjrb-xyz/bana/pull/17): a labelled issue is worked on in Claude Desktop, through a scheduled task there, in place of `claude -p`. |

## Notes

- 2026-12-31: `claude/project-thread-hwecj4` (*Computers*) changes `page.html`, `server.rs`, `registry.rs` and the docs
  too. It merges without conflicts with PR 15 and PR 17, in any order.
- 2026-12-29: PR 15 already has PR 14 (this file, and builds that wait for their dependencies) merged in, so it can go
  to `main` by itself.
- 2026-12-29: PR 15 and PR 17 both change `daemon.rs` and `page.html`; they merge
  without conflicts, in either order.

## How to keep it

**When.** Agents do this without being asked: a row when work on a branch starts, a change when a dependency turns up
or goes away, and the row out once the branch is merged or dropped. A branch depends on another when it uses code that
is not on `main` yet, when its pull request is based on that branch, or when it would conflict and the other goes
first. Say why in the last column.

**The table.** One row a branch: its name, the branches it needs separated by commas (`none` when there are none), then
the pull request and where the work stands. bana reads the first two columns of every table in this file, so keep this
the only one, and spell branches as on GitHub: a name that is not there holds nothing.

**The notes.** Anything worth knowing across branches: merge order, files two branches both change, what was found or
decided. Short dated bullets, never a table. Take them out when they no longer matter. The repository's readers see
this file, so no secrets and nothing private.

**Where.** On `main`, where the owner allows agents to commit this file there: this file alone in the commit, with
`[skip ci]` in its message, on top of the newest `main`. bana reads it at its next fetch, and no tests run and no
release is made. Otherwise in the feature's own pull request; its row then counts for that branch alone until it is
merged. A row on `main` wins over the branch's own.

**Before you build or merge** a branch in the table, look at the branches it depends on first: are they merged, and did
their builds pass? Merge them first. If the pull request's base is another branch, check that the base has not been
merged already, or the work misses `main`.

For example:

```
| `feature/page` | `feature/api`, `feature/login` | PR 21: uses the new endpoint |
```
