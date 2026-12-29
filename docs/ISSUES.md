# Issues for Claude: a GitHub issue becomes a pull request

Open an issue in your repository, say what you want, and put the label `claude` on it. Claude works on it in Claude
Desktop, on your machine, and a draft pull request comes back. A question gets its answer as a comment. It uses your
own Claude sign-in and your plan's limits: there is no API key, and nothing to type in a terminal.

## Set it up

Once, for every project bana builds. You need [Claude Desktop](https://claude.com/download), signed in, on the machine
[bana's daemon](DAEMON.md) runs on.

1. On bana's page, under *Issues for Claude*, press **Set up in Claude Desktop**. A new session opens there, with the
   request typed.
2. Allow the folder (`~/.bana/issues.d`, bana's own), press send, and allow the scheduled task Claude makes.

That task, `bana-issues`, looks for an issue every 10 minutes while Claude Desktop is open and the machine is awake.
Its first look has bana make the label `claude` in each repository, so you only have to pick it. The page says when it
last looked.

You see and change the task under *Scheduled* in Claude Desktop. Without the task, bana leaves labelled issues as they
are.

## Use it

- **Ask.** Open an issue and label it, on github.com or in the GitHub app on a phone. Write it as for a colleague who
  knows the code and cannot ask you back.
- **bana has it** when the label is gone and 👀 is on the issue. The page lists it under *Issues for Claude*:
  waiting, working (with *Stop*), done or failed. *Start now* opens Claude Desktop with the words typed that take it at
  once.
- **Watch.** Each issue is a session of its own in Claude Desktop, among the task's runs. Read along, or write there.
- **A change** comes back as a draft pull request that closes the issue when you merge it, with what Claude did and
  how it was tested. Its branch, `bana/issue-12`, is pushed as you, so its CI runs as for any push of yours.
- **An answer**, or why Claude did not finish, comes back as a comment.
- **Go on** in the session: what Claude commits after that goes to the same pull request, and what it only says stays
  in the session. Or comment on the issue and put the label on again: a new session reads the comment and goes on,
  on the same branch and pull request. After that pull request is merged or closed, it starts a new one.

Issues wait their turn, first in, first out, one at a time on the machine. What waits is on disk. A session goes on
while bana restarts; an issue whose session ended before Claude was done goes to the next one, once. After three hours
bana takes an issue back. bana does not [update itself](DAEMON.md#upgrades) while Claude works.

## How it works

No other program can start work in Claude Desktop: a
[link](https://support.claude.com/en/articles/14729294-open-claude-desktop-with-a-link) only types a prompt for you.
Its own [scheduled tasks](https://code.claude.com/docs/en/desktop-scheduled-tasks) start by themselves, so bana has one
come and ask:

1. The daemon sees the label at its next look at GitHub, and keeps the issue on disk.
2. The task begins a session in `~/.bana/issues.d`. bana's hook there asks the daemon first: when no issue waits, the
   run ends before Claude is asked anything, so an empty look uses nothing of your plan.
3. Otherwise Claude calls bana's MCP tool `next_issue`, and gets the issue, a git worktree and what to do.
4. When Claude stops, the hook tells the daemon, which pushes the branch and opens the pull request, or comments.

bana writes that folder (`.mcp.json` and `.claude/settings.local.json`) and keeps it up to date.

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

- Claude writes in one git worktree for each issue, `~/.bana/<prefix>/fix/issue-12`. Your checkout stays as it is.
- Its commands run in [Claude Code's sandbox](https://code.claude.com/docs/en/sandboxing): no network, no writes
  outside the worktrees, and nothing of your home directory but the toolchains (`~/.cargo`, `~/.rustup`, `~/.nvm` and
  the like, without cargo's credentials). If the sandbox cannot start, nothing runs. So Claude cannot install a new
  dependency: it says so, and you add it.
- It has no web. Whatever else would ask you is refused while it works on an issue, since nobody is there to answer.
- It tests with bana's rounds, as in [a fix](FIX.md#the-loop): the project's CI at `daemon.tier`, on this machine.
  Only a round of all the jobs that passed can be committed, and only bana commits and pushes, to `bana/issue-N`.

What this leaves open:

- The sessions are yours: your own Claude settings and connectors are there too. A tool you allowed always, in every
  folder, is allowed here.
- A round's macOS jobs run the code Claude wrote as you, outside any sandbox, before you have read it, like the jobs
  of [a push](DAEMON.md#trust). They get no GitHub token unless `fix.token = gh`.
- A sandbox is a guard and no proof against a program written to break out.
- Claude's last message is posted under your name, in public if the repository is. bana takes this machine's paths
  out of it.

## Settings

In bana.conf, taken at `bana add`:

| Key | Default | What |
|---|---|---|
| `issue.label` | `claude` | the label that hands an issue of yours to Claude; `none`: this project takes no issues |
| `fix.rounds` | `5` | the CI rounds Claude has each time |

An issue's files are in `~/.bana/<prefix>/fix/issue-12.d/`: `issue.json` (where it stands), `brief.md` (the issue as
Claude got it) and `told.json` (all it was told). `bana fix list` shows it among the fixes, and
`bana fix drop issue-12` removes it.

## When nothing happens

- **The page says Claude Desktop last looked long ago.** It is closed, the machine slept, or the task is off or gone.
  Open Claude Desktop, and look under *Scheduled*; *Set up in Claude Desktop* makes the task again.
- **The label stays on.** The page says why under *Pushes not built, issues not taken*, or the project is paused.
- **A run says "bana does not answer".** The daemon is not running: `bana doctor` says why.
