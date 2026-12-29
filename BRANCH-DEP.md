# Branch dependencies

Which branch needs which other branches first. People and agents both keep this file up to date, and
[bana's daemon](docs/DAEMON.md#branches-that-depend-on-others) reads it: a branch's build waits until every
branch it depends on has passed, or is merged.

| Branch | Depends on | Notes |
|---|---|---|

No open branch depends on another now (2026-12-29).

## How to keep it

- One row a branch: its name, then the branches it needs, separated by commas. The notes are for people.
- Add the row on the dependent branch, in the change that makes it depend on the other. It goes to `main` with
  that branch.
- A row on `main` wins over the branch's own. `none` under *Depends on* there lets the branch build.
- Take a row out once its branch is merged or deleted. One left behind does no harm.
- Before you build or merge a branch in the table, look at the branches it depends on first: are they merged, and
  did their builds pass? Merge them first. If the pull request's base is another branch, check that the base has not
  been merged already, or the work misses `main`.

For example:

```
| `feature/page` | `feature/api`, `feature/login` | uses the new endpoint, PR 21 |
```
