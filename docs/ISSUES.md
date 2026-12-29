# Issues for Claude: a GitHub issue becomes a pull request

Open an issue in your repository, say what you want, and put the label `claude` on it. The [daemon](DAEMON.md) on
your machine sees it, Claude Code works on it there, and a draft pull request comes back. A question gets its answer
as a comment. It uses your own Claude sign-in and your plan's limits: there is no API key.

## Turn it on

It is off until a project names a label.

1. [Claude Code](https://claude.com/claude-code) on the machine, 2.1.341 or newer. Run `claude` once in a terminal
   and sign in. (Claude Desktop alone does not bring the `claude` command.)
2. In `.github/bana.conf`:

   ```ini
   issue.label = claude
   ```

3. `gh label create claude` in the checkout, once, then `bana add`.

## Use it

- **Ask.** Open an issue and label it. Write it as for a colleague who knows the code and cannot ask you back.
  `gh issue create --label claude` does both, and so does the GitHub app on a phone.
- **bana has it** when the label is gone and 👀 is on the issue. The page lists it under *Issues for Claude*:
  waiting, working (with *Stop*), done or failed.
- **A change** comes back as a draft pull request that closes the issue when you merge it, with what Claude did and
  how it was tested. Its branch, `bana/issue-12`, is pushed as you, so its CI runs as for any push of yours.
- **An answer**, or why Claude did not finish, comes back as a comment.
- **Go on**: comment on the issue, then put the label on again. Claude reads the new comment and goes on, on the
  same branch and pull request. After that pull request is merged or closed, it starts a new one.
- **Take over**: *Open in Claude Desktop* on the page, or `bana fix open issue-12`. The session opens there with
  everything Claude read and did, in the issue's worktree.

Issues wait their turn, first in, first out, one at a time on the machine. What waits is on disk: a restart loses
nothing, and a run that a restart cut is started once more. bana does not [update itself](DAEMON.md#upgrades) while
Claude works.

## Why Claude Code, and not Claude Desktop

No other program can start work in Claude Desktop. Its links
([support.claude.com](https://support.claude.com/en/articles/14729294-open-claude-desktop-with-a-link)) fill in a
prompt and wait for you to send it. Claude Code's `claude -p` runs unattended, with the same sign-in, and
[draws on the same plan](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan).
Afterwards the session [opens in Claude Desktop](https://code.claude.com/docs/en/desktop), where you go on with it.

bana gives Claude Code none of its environment's keys (`ANTHROPIC_API_KEY` and the like), so it cannot end up on
API billing.

## Who may ask

Anyone can open an issue in a public repository, so its text is not to be trusted by itself. bana takes an issue only
if all of this is by you, the account gh is signed in with on the machine:

- you opened it, and nobody else edited it or changed its title last;
- you put the label on.

Of the comments, Claude gets only yours that nobody else edited. Another's issue is left alone, label and all, and
the page says why under *Pushes not built, issues not taken*. To hand one over, open an issue of your own that says
what you want from it.

So whoever can act as you on GitHub can have Claude work on your machine. Guard that account, with two factors.

## What Claude may do

- Claude reads and writes one git worktree, `~/.bana/<prefix>/fix/issue-12`. Your checkout stays as it is.
- Its commands run in [Claude Code's sandbox](https://code.claude.com/docs/en/sandboxing): no network, no writes
  outside the worktree, and nothing of your home directory but the toolchains (`~/.cargo`, `~/.rustup`, `~/.nvm` and
  the like, without cargo's credentials). If the sandbox cannot start, nothing runs. So Claude cannot install a new
  dependency: it says so, and you add it.
- It has no web, none of your connectors, and none of your own Claude Code settings; the repository's `CLAUDE.md`
  and `.claude/` count.
- It tests with bana's rounds, as in [a fix](FIX.md#the-loop): the project's CI at `daemon.tier`, on this machine.
  Only a round of all the jobs that passed can be committed, and only bana commits and pushes, to `bana/issue-N`.
- It stops after `issue.turns` turns, `issue.budget_usd` dollars (Claude Code's own estimate, also on a plan) or three
  hours.

What this leaves open:

- A round's macOS jobs run the code Claude wrote as you, outside any sandbox, before you have read it, like the jobs
  of [a push](DAEMON.md#trust). They get no GitHub token unless `fix.token = gh`.
- A sandbox is a guard and no proof against a program written to break out.
- Claude's last message is posted under your name, in public if the repository is. bana takes this machine's paths
  out of it.

## Settings

In bana.conf, taken at `bana add`:

| Key | Default | What |
|---|---|---|
| `issue.label` | none | the label that hands an issue of yours to Claude; `none`: no label |
| `issue.turns` | `100` | at most this many turns each time |
| `issue.budget_usd` | `10` | at most this many dollars each time |
| `fix.rounds` | `5` | the CI rounds Claude has each time |

bana looks for `claude` on the daemon's PATH (yours, as `bana daemon install` found it), then in `~/.local/bin`,
`/opt/homebrew/bin` and `/usr/local/bin`.

An issue's files are in `~/.bana/<prefix>/fix/issue-12.d/`: `issue.json` (where it stands), `brief.md` (the issue as
Claude got it), `prompt.txt`, and `claude.jsonl` (what Claude Code printed). `bana fix list` shows it among the
fixes, and `bana fix drop issue-12` removes it.
