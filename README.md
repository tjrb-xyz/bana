# bana

<img src="docs/icon.svg" alt="bana's icon, with the tjrb.xyz mark on it" height="48"> <a href="https://tjrb.xyz">tjrb.xyz</a>

bana runs a project's GitHub Actions workflow on your own machines, for CI that is too long, too big or too
hardware-bound for GitHub's runners. It is small on purpose, and it works in three ways:

- **`bana daemon`: CI on push, on your Mac.** One daemon a machine serves every project you add with
  `bana add`: it fetches each repository, runs the workflow with [act](https://github.com/nektos/act) for each
  eligible push, one build at a time, and posts commit statuses to GitHub. 🧱 in the menu bar shows what it is
  doing, and a click opens its page with the build's live log. It keeps nothing awake while idle, and a push
  made while the Mac sleeps builds when it wakes.
- **`bana ci`: the same, by hand.** It runs the jobs with act in OrbStack's Docker: Linux jobs in containers,
  and on a Mac the macOS jobs on the Mac itself, with its real CoreAudio and USB devices. Nothing stays running.
  Use it before you push, and before you add the project to the daemon.
- **`bana up`: a runner pool, if you want it.** Your machines register as self-hosted runners and GitHub gives
  them the jobs from each push. That needs them awake and online, so it is opt-in, and `bana down` undoes it.
  A project uses the daemon or the pool, not both.

It runs on macOS (Apple silicon, the stock bash 3.2 and BSD tools, Xcode's command line tools) and on Debian or
Ubuntu. It was extracted from its first user, a project kept here as [the worked example](#the-worked-example),
`example`.

## CI on push: bana daemon

With act, OrbStack (running) and the GitHub CLI signed in (and Rust in a git checkout of bana, where cargo builds
the daemon the first time; a release has it built):

```sh
brew install act gh yq           # and OrbStack, for Docker
gh auth login
bana daemon install              # once a machine, anywhere: check, build, start; on a Mac it opens the page
cd ~/src/myproj                  # then in each project's checkout:
bana add                         # where each job runs here; bana.conf and workflow changes, if you say y; CI here
git add .github && git commit -m "bana as CI"   # the daemon builds commits, with their bana.conf
bana ci                          # once by hand: the workflow works under act
git push                         # builds on this Mac
```

Install checks the machine and starts the one daemon; it updates itself when bana has a new release, between two builds (`bana upgrade --auto off` stops that). `bana add` checks the
project and warns about what in the workflow would go wrong under the daemon
([below](#what-the-workflow-needs)), then adds it: the daemon builds it in its own clone,
`~/.bana/<prefix>/src`, never in your checkout, and starts from the branches as they are: the next push builds.
Its settings (bana.conf's `daemon.*` keys) are read at `bana add`, so run it again after changing them.

```sh
bana list                        # the projects added here: state, queue, last build, checkout, files
bana pause [PROJECT]             # no automatic builds of its pushes; Run now, fixes and releases still work
bana resume [PROJECT]            # the pushes that waited build
bana queue                       # what runs and what waits, in order (add, pending, all, clear: below)
bana remove [PROJECT] [--purge]  # its CI here goes; --purge also its clone, builds and state
```

PROJECT is a prefix `bana list` shows, by default the checkout's. A project's files (its clone, builds, fixes
and releases) are in `~/.bana/<prefix>/`, which `bana list` shows.

**How a push reaches it.** The daemon fetches every 30 seconds; that is one small git request, and it catches up
by itself after the Mac sleeps. A push from your checkout arrives at once: `bana add` adds a git hook there
(`reference-transaction`) that, when a push goes through, asks the daemon to fetch now. A push from elsewhere (a
merge on GitHub, another machine) waits for the next fetch. No webhook is needed, so nothing on your Mac is
reachable from the internet and no GitHub Actions minutes are spent. `bana add --no-hook` leaves the hook out,
and a hook of your own by that name is left alone.

**On GitHub** each build posts the statuses `bana` for the build and `bana/<job>` for each job that starts:
`running on mbp (quick)`, then `passed on mbp in 12m · 5 jobs` or `rust failed at "cargo clippy" · 3m40s on
mbp`. A nightly run by hand posts `bana nightly` instead. The *Details* link opens the build on the daemon's
page, at `http://127.0.0.1:8470/`, so it works only on the machine that ran it.

**In the menu bar**, bana's icon (🧱 here) alone is idle; `🧱 4m +2` is building for 4 minutes with 2 queued; `🧱 !` means the
last build failed; `🧱 paused`, `🧱 no Docker` (start OrbStack), `🧱 busy` (waiting for your `bana ci`) and
`🧱 !gh` (statuses not posted) say why builds wait; `🧱 v0.1.0?` asks whether to publish a release. With more
than one project the title names the one it is about (`🧱 wid 4m +2`). A left click opens the page; a right
click has a submenu for each project (*Cancel #N*, *Fix #N with Claude…*, *Publish v0.1.0…*, *Pause automatic
builds*) and *Quit bana*, which stops local CI until the next login.

**Several computers.** The page's *Computers* section shows each computer that builds, this one and those you add over
ssh: what it builds, what waits, its projects. Pause or resume them there, or cancel the build
([how](docs/DAEMON.md#computers)).

**The page**, *Local CI*, has a project picker (with two or more projects), the queue, the running build with
its jobs and live log, and the history. *Run now…* builds a branch at any tier, which is how a nightly runs, all
of its jobs or one; *Add to queue* builds all of them after what waits. *Pause automatic builds* holds the
pushes (the running build finishes, and Run now still builds); *Cancel* stops one; *Re-run…* builds the same
commit again; *Run JOB…* runs one job, at its ref's current head. *Run now…*, *Re-run…* and *Run JOB…* ask
first, saying what will run (and, for a split project, that it runs on the public repo's GitHub Actions). One
job means that job and the jobs it needs (`bana ci -j`): it posts their statuses but not `bana`, moves no green,
and leaves the commit's own build to come.

**Which pushes run:** branches matching `daemon.branches` (all but `dependabot/*` and `renovate/*`), tags
matching `daemon.tags` (none by default), and not a head commit with `[skip ci]` or another of GitHub's skip
markers. The rules come from the install, not from the pushed commit. A commit already built at that tier does
not run again, unless a tag names it: a tag's build is its release ([Releases](#releases)). A branch keeps one queued build, and a newer push replaces it; a running build finishes.

**A green build's files.** Every green build offers what its jobs made to download on the page, with nothing to set
up: programs, packages, Mac apps and web apps ([what bana keeps](docs/DAEMON.md#a-builds-files)). For files you
can release or install with `bana install`, upload them: what a green build's jobs upload with `actions/upload-artifact@v4` becomes its files,
in `~/.bana/<prefix>/builds/<id>/dist/`: each zip is checked against the digest its upload step printed, then
unpacked, and a `NAME.sha256` beside a file must match it. When they include archives
(`NAME-...-linux-x64.tar.gz`, [below](#the-projects-installer)), bana compiles the project's installer beside
them. The page lists them with *Download* and the command that installs the build here, `bana install <id>`,
in a terminal, where the project's hook can ask. They are kept a week, and the newest of each branch and tier
while the branch is there, so the latest nightly of main can always be installed. A failed build's uploads stay
as act left them, for a week; a problem with the files never changes a build's result.

**One queue, first in, first out.** The machine runs one build at a time, in the order they were queued,
whatever their project; *Run now* and *Re-run* go to the front. The queue is files on disk, so what waits is
there after a restart, in the same order. Pushes join it by themselves. To add the rest:

```sh
bana queue pending               # every branch a push would build and nobody built, such as those from before bana
bana queue all                   # queue all of them, the oldest commit first
bana queue add [BRANCH] [TIER]   # one branch's newest commit on GitHub (default: this checkout's)
bana queue clear [PROJECT]       # take out what waits
```

On the page these are *Queue all pending…* and *Add to queue*. From GitHub, or from Claude in the cloud: put the
label `bana` on an open pull request (`bana:nightly` for another tier). The daemon queues its branch at the next
fetch and takes the label off. Claude Code in the checkout has the tools `ci_queue` and `queue_build`. More in
[docs/DAEMON.md](docs/DAEMON.md#the-queue).

A branch that needs another first says so in the project's `BRANCH-DEP.md`, and its build waits until that one passed
or is merged ([how](docs/DAEMON.md#branches-that-depend-on-others)).

The daemon and `bana ci` share a lock: while the daemon builds, `bana ci` stops with *act is busy here*, and
while your `bana ci` runs, the daemon's builds wait.

**Sleep.** Nothing keeps the Mac awake while idle. While act runs, `caffeinate` stops idle sleep; closing the lid
still sleeps the Mac, and the build pauses until it wakes. After a wake the next fetch comes within 30 seconds
and queues one build for each branch that moved. A build cut short by a crash or a reboot runs again once, if
its branch has not moved.

**Trust.** A push runs its workflow as you on your Mac, macOS jobs outside any container, with your home, SSH
keys and Keychain in reach. Use the daemon only on a private repository, where write access is the gate. Jobs
get the GitHub CLI's token as `GITHUB_TOKEN` (`daemon.token = none`: an empty one).

```sh
bana daemon status               # whether it runs, and what each project builds and waits for
bana daemon log                  # its log (~/Library/Logs/bana/bana.log on a Mac)
bana daemon open [PROJECT]       # the page
bana daemon poke [PROJECT]       # fetch now (every project, outside a checkout)
bana daemon uninstall [--purge]  # stop it; the projects stay added (--purge: bana remove --purge each)
```

[docs/DAEMON.md](docs/DAEMON.md) has the rest: every setting, how cancels and timeouts work, the files it keeps,
running it on Linux, moving from the daemon a project of before, and the trust boundary in full.

### What the workflow needs

The daemon runs the workflow as `workflow_dispatch`, with an event shaped like the push (`github.ref`,
`github.sha`, `github.event.before` and the tier input as a push would have them). `bana add` warns about each
of these, and proposes the changes:

- GitHub itself runs nothing on a push: `on:` keeps only `workflow_dispatch`, or its root jobs are gated on a
  variable, `if: (github.event_name != 'push' && github.event_name != 'schedule') || vars.<PREFIX>_CI_AUTO != 'false'`,
  set to `false` (`gh variable set <PREFIX>_CI_AUTO --body false`); pull requests still run on GitHub. Otherwise,
  with no runner pool, GitHub queues self-hosted jobs that no runner ever takes.
- No checkout `ref:`: act builds the pushed commit only for a checkout without one.
- A step gated on `runner.environment == 'self-hosted'` also needs `|| env.ACT == 'true'`: act never sets
  `runner.environment`, so the step would be skipped. `$RUNNER_ENVIRONMENT` in a script is empty too.
- Every job has a place here: a runs-on label bana does not know is not run, and the build still passes
  (`act.platform.*`, below).

macOS jobs run in a fresh copy of the commit, without `target/` or other gitignored files, so they build from
scratch. Linux jobs run in fresh containers unless bana.conf has `act.args = --reuse`.

## bana ci: the workflow on this machine

```sh
brew install act                 # and OrbStack, for Docker
bana ci                          # every job, with the first tier (quick)
bana ci nightly                  # another tier
bana ci -j rust                  # one job, and the jobs it needs
bana ci -v                       # act's own output as it comes, not bana's view of it
bana ci --x64                    # Linux containers as x86_64 (Rosetta, on Apple silicon)
bana ci --list                   # the jobs
bana ci -- --reuse               # anything after -- goes to act; --reuse keeps containers, and their builds
```

| Job's `runs-on` | Where it runs |
|---|---|
| `<prefix>-linux`, `ubuntu-latest`, `ubuntu-24.04`, `ubuntu-22.04` | a container from `act.image` (default `catthehacker/ubuntu:act-24.04`) |
| `ubuntu-20.04` | a container from `catthehacker/ubuntu:act-20.04` |
| `<prefix>-macos`, `macos-latest` | on a Mac, on the Mac itself (act's host mode, in a copy of your working tree); elsewhere skipped |
| `<prefix>-systemd` | next, after the other jobs: each job in a container of `act.image` whose PID 1 is systemd, in act's host mode inside it, as a user with sudo (Docker 28 or later, not rootless: OrbStack or Docker Desktop on a Mac, Docker on Linux) |
| `ubuntu-18.04`, and any other label | not run (act has no image for 18.04), unless an `act.platform.<label>` key gives it a place |

A job takes the first of its labels that has a place, as act does. `act.platform.<label>` (lowercase) in
bana.conf is `linux` (a container from `act.image`), `mac` (the Mac itself; elsewhere not run), `systemd` (a
systemd container, below), `skip [reason]` (not run) or an image of its own; `bana add` asks and writes these. `self-hosted` and a label with `=` cannot
be keys. The run's view names each job that had no place as act skips it: *– JOB: not run here (no place here
for LABEL: see bana add)*; with `-v`, bana names them after the run: *not run here: JOB (runs-on: ...): see bana
add*.

The run uses your working tree, uncommitted changes included, and the workflow's tier input (`tiers`,
`tier_input` in bana.conf). Artifacts land in `~/.bana/act/artifacts/1/<name>/<name>.zip` (upload-artifact@v4:
one zip each), the last run's only: a run first removes the previous run's, which act would otherwise hand
to its download-artifact steps (every run is act's run 1). With the GitHub CLI signed in,
jobs get its token as `GITHUB_TOKEN`.

act's output also goes to `~/.bana/<prefix>/ci/last.log`, and what ran to `last.env` (commit, changed files,
tier, job, network, versions, exit status, and whether Ctrl-C stopped it), for `bana fix`, which a failed run
points to. `ci.log = no` skips it. The workflow's `vars.*` come from `~/.bana/<prefix>/vars` (`KEY=value`
lines) if you write one, as under the daemon.

The terminal shows bana's view of the run, not act's output: a line as each job starts (`▶ rust`) and ends
(`✓ rust`, or `✗ rust: cargo test --workspace` and that step's last 20 lines), a plan step's choice when it
prints a JSON line such as `{"tier":"quick","rust":true,"web":false}` (`plan (quick): runs rust · skips web`),
and why a job did not run: *not run here*, with its label's place (on Linux, `– macos: not run here
(example-macos: on a Mac only)`), or *skipped*, when its `if:` was false or a job it needs did not pass (act
prints nothing for those). A matrix's entries show as act names them (`✓ package-1`). bana's own lines and
act's errors come through. Then a count and the log's path (`4 passed, 1 skipped, 1 not run here · act's
output: ~/.bana/example/ci/last.log`). `-v` shows act's output as it comes instead, as does act's `-- --json`;
the log has all of it either way. A dry run (`-n`) and `ci.log = no` show act's output too, and `-v` does
nothing with `--remote`, whose lines come from GitHub.

### Jobs that need systemd

A job that runs `systemctl --user`, `loginctl` or a user service needs systemd, which act's containers lack.
Give it `runs-on: [self-hosted, <prefix>-systemd]` (or `act.platform.<label> = systemd` for a label of your
own; `act.platform.<prefix>-systemd = skip` opts out). bana ci runs act first, which skips those jobs, then
each of them in a fresh container of `act.image` whose PID 1 is systemd, one after the other, and each entry of
a matrix in one of its own (act's `--matrix` picks it; on GitHub each job has a machine of its own), unless a
job it needs has a matrix with one of those keys, which `--matrix` would cut down too: then all of them in one,
as act runs them. A systemd
job whose `if:` reads a need's outputs, which act's dry run cannot see, runs too, and so does one behind it whose
`runs-on` names `<prefix>-systemd`; one whose need failed is skipped, as act skips any job then. Inside, act runs
the job in host mode as `runner`, your uid (1001 for root), with passwordless sudo, lingering, its systemd user
manager running. bana's view says so before act starts (`→ background-linux: next, in a systemd container`),
then shows the job as any other.

The container is unprivileged: Docker's default capabilities, seccomp and AppArmor profile, a cgroup namespace
of its own (writable in its own subtree only, which needs Docker 28 or later and rootful Docker), no device, no
Docker socket, no namespace of the host's, and every mount read-only (the checkout, and a linked worktree's
repository; of act's cache, its cached actions alone; the event, secrets and vars files go in as copies). Its
network is the run's (`act.network`), `none` too, but never another's: with `host` or `container:…` it is on
Docker's bridge, and bana says so. Its uploads come back into act's artifact directory, checked as plain files.
Docker, ssh and the image's timers are masked. The act inside is the pinned Linux act 0.2.89 for the container's CPU,
downloaded once into `~/.bana/act-linux` and checked against its sha256. What it says goes to
`~/.bana/<prefix>/ci/last.systemd.log` (the daemon's: `systemd.log` in the build), and only the job's own lines
reach the run's log. Ctrl-C (or the daemon's cancel) reaches the act running then, once; the container goes
before the run ends, also when bana is killed.

How these runs differ from GitHub's:
- The jobs a systemd job needs run again inside its container, hidden, in host mode, as `runner` in
  `act.image` (an image-labelled need runs in `act.image` too). A need that fails there fails the systemd job,
  with the side log's path. A need on this machine itself (a Mac's job, in act's host mode) has no place there:
  the systemd job is *not run here (needs macos, which runs on this machine itself, not in a container)*.
- What the container holds, a systemd job reads, as root through sudo: the whole checkout as it is here,
  `.gitignore`d files too (act's own containers get a copy without them), the cached actions, and the run's
  secrets (`GITHUB_TOKEN`, gh's by default, or a `--secret-file`'s copy), which the act inside holds for the
  steps that ask for them. By hand that is your own code on your own machine: keep what you would not hand a
  job out of the checkout. The daemon's builds and bana split's runner build fresh clones.
- A job that needs a systemd job is not run (act runs a job with the jobs it needs): *not run here (needs
  background-linux, a systemd job)*. `bana add` names these; drop the need, or accept that.
- Without Docker 28, or with rootless Docker, systemd jobs are *not run here* with the reason, and the build
  still passes, as a macOS job does on Linux.
- Inside: no `DynamicUser=` system units (226/NAMESPACE), no `PrivateUsers=` user units (217/USER), other
  sandboxing options are skipped silently, `/run/user/<uid>` is `noexec`, and `systemd-run --user` and
  `busctl --user` need a step that installs `dbus-user-session` (`systemctl --user` works without it).
- LIVE-CHECK (not yet run on these): a Mac with OrbStack, and one with Docker Desktop, in a scratch
  repository whose `.github/workflows/ci.yml` is [tests/fixtures/systemd/ci.yml](tests/fixtures/systemd/ci.yml)
  (prefix `wid`; tests/systemd.sh runs only on Linux): `bana ci` passes `sd`, each entry of `sd2` and `gated`,
  and says `after` is not run here with its reason; uid 501 reads the checkout; Ctrl-C mid-job, and `kill -9`
  of `bana ci` mid-job, leave no `bana-systemd-*` container (`docker exec -i` holding the lifeline through the
  Mac's Docker engine); with the daemon (`bana add`, a push), a cancel from its page stops the job inside its
  container and ends the build; and `--x64` under Rosetta.

Limits worth knowing:
- act uses your working tree only for a checkout step without `ref:` (or with `ref:` equal to the current ref).
  A checkout with any other `ref:` clones from GitHub instead.
- act runs every Linux container at one architecture per run, so a matrix over CPUs needs `bana ci` and
  `bana ci --x64`.
- act reimplements GitHub's runner. Most actions work, but it is not bit-for-bit GitHub.
- On a Mac, macOS jobs run as you, but not in your working tree: the checkout step copies it into a fresh
  directory under act's cache (`~/.cache/act/<random>/hostexecutor`), leaving out gitignored files such as
  `target/`, so they build from scratch. act deletes the copy after the job (after a failed one only with
  `-- --rm`). bana's `keep-builds` does nothing under `bana ci`.

## Fix a failure with Claude Code

`bana fix` hands a failed run to [Claude Code](https://claude.com/claude-code), on a branch of its own:

```sh
bana fix                     # the newest failure here: the last bana ci, or the daemon's last failed build of this branch
bana fix 41                  # daemon build 41 (or Fix with Claude on the daemon's page, or in 🧱)
bana fix last                # the last bana ci here
pbpaste | bana fix --log -   # act's output from elsewhere (or --log FILE); the fix starts at HEAD
bana fix --open              # in a new terminal, through Claude Code's claude-cli:// link
bana fix --headless          # unattended, within fix.turns and fix.budget_usd
```

It makes `bana/fix-<sha7>` at the failing commit, as a git worktree of your checkout in
`~/.bana/<prefix>/fix/<sha7>`, writes a brief of what failed and how it ran (the failing tests with their file
and line, cargo's rerun command, each failed step's last lines, and what was bana's or act's rather than the
project's), and starts Claude Code there with a prompt that says so. Your working tree and branches stay as they
are, and a commit on the fix branch shows up in your checkout at once.

With the daemon, Claude tests through bana's tools (an MCP server that `bana add` registers with Claude Code
in your checkout; `--no-claude` leaves it out). `run_jobs` snapshots the worktree and has the daemon
run the failed jobs on it under act, the way CI ran them, at the front of its queue and without posting
statuses. A fix gets `fix.rounds` (5) such rounds, one at a time, plus round 0: the failed jobs again at the
unchanged commit, to tell a real failure from an environmental one. When a round is green, `commit_fix` (which
asks you) or *Keep* on the fix card commits exactly the tree that passed. A Stop hook holds Claude once when it
stops with changes no round tested. Claude works with your own Claude Code settings plus rules against
`git push` (a guard for Claude, not a lock). Pushing is yours:

```sh
bana fix list                              # the fixes: where each stands, rounds, branch, worktree
bana fix brief [FIX]                       # what failed, where and how it ran
bana fix open issue-12                     # the session of an issue Claude worked on (below), in Claude Desktop
bana fix push [FIX] [--pr]                 # push the branch (the daemon builds it); --pr opens a pull request
bana fix drop [FIX] [--force] [--delete-branch]   # remove the worktree and round builds; the branch stays while it has commits
```

The page's fix card has the same: the rounds, *Keep*, *Push*, *More rounds* and *Discard*. It needs
bana-manager: the daemon's (`bana daemon install`), else one bana builds with cargo the first time.
[docs/FIX.md](docs/FIX.md) has the rest, and a checklist to run once on a Mac.

## Hand Claude an issue

Open a GitHub issue that says what you want, and label it: with `issue.label = claude` in bana.conf, the daemon has
Claude Code work on it on this machine, on your own Claude sign-in, and a draft pull request comes back. A question
gets its answer as a comment.

```sh
gh label create claude                          # once in a repository; and issue.label = claude, then bana add
gh issue create --label claude                  # or on github.com, or on a phone
```

Comment and label it again to go on; *Open in Claude Desktop* on the page takes the session over. Only an issue you
opened and labelled yourself is taken, and Claude gets only your own words from it. It works in a worktree of its
own, in Claude Code's sandbox and without network, and only what passed your project's CI on this machine is pushed.
[docs/ISSUES.md](docs/ISSUES.md) has how to turn it on, its limits, and what it leaves open.

## The CI report

A report of how a run went, as percentages per standard, in Markdown:

```sh
bana report                  # the newer of the last bana ci here and the daemon's last build
bana report 41               # daemon build 41 (the build page's Report tab has it too)
bana report last             # the last bana ci here
pbpaste | bana report --log -   # act's output from elsewhere (or --log FILE)
bana report --json           # {markdown, standards}
```

A standard is a group of checks, named in bana.conf, in the order you want them; an `all` row comes last:

```
report.rust = rust                 # a job (its id, or a matrix entry's name: "package (*)")
report.web = "web/pnpm test" e2e   # JOB/STEP: some steps of a job
report.engine = test:real_*        # tests by name, wherever they ran (cargo's and nextest's; a::real_x too)
report.left_out = "*left out*"     # ::notice:: text that means a step did not check here
```

With no `report.*` key, each job is a standard. *Checks* are the project's own steps that passed or failed (not
bana's, not act's, not Pre or Post). *Tests* are the counts the test tools printed (cargo, nextest, vitest, jest,
node, pytest, unittest; go's packages apart): passed of those run, skipped apart. A run that stopped early (cargo at
its first failing binary, pytest `-x`, a bail, a step that never ended) reads `95% of 22 run (incomplete)`, nothing
counted reads `—`, and a job that did not run here (skipped, no platform, not planned at the tier, left out, or failed
before its first step) is listed as not run, never as a pass or a failure. Below the table come the failures (tests,
where they failed, the rerun command), what was bana's or act's, what did not run, and the steps' own summaries.
Each daemon build writes one when it ends, with its commit's standards (a fix round's: its failing commit's);
`bana ci` ends with the table and keeps the report in `~/.bana/<prefix>/ci/last.report.md`. Nothing goes to GitHub.
[docs/DAEMON.md](docs/DAEMON.md#the-ci-report) has results.jsonl, what the report is made from, for a builder other
than act.

## The project's installer

bana compiles an installer for the project's builds from its templates and bana.conf's `install.*` keys:
`install.sh` (POSIX sh: macOS and Linux, under dash, bash 3.2 and busybox) and `install.ps1` (Windows PowerShell
5.1 and PowerShell 7), with each archive's sha256 baked in, and `SHA256SUMS`, written last.

```sh
bana installer DIST --tag v1.2.0         # a release: the installers download from it (gh, else curl)
bana installer DIST --label nightly-abc  # a daemon build: its installer takes --from
bana install [BUILD]                     # a daemon build's files, here: sh DIST/install.sh --from DIST
sh install.sh [--yes] [--prefix DIR] [--bin-dir DIR] [--from FILE|DIR] [--force] [--no-hook]
sh install.sh --uninstall [--purge]
```

The archives are the build's files named `NAME-...-(linux|macos)-(x64|arm64).tar.gz` and
`NAME-...-windows-(x64|arm64).zip`, one per platform, each holding one directory (only a Windows zip: no
install.sh). A Linux archive is used on any libc, so build it static (a musl target, say) if it should run on
Alpine or other busybox systems. The installer picks this
machine's (arm64 under Rosetta too), checks its sha256 (no sha256sum, shasum or openssl: it stops), refuses an
archive with entries outside its directory, and unpacks it into `PREFIX/TAG` beside the installed version; then
`PREFIX/current` switches to it and the commands are linked into the bin directory. The previous version stays
(older ones go), a receipt in `PREFIX/receipt` says what is installed, and `--uninstall` removes only what it made:
the versions the receipt lists, `current` and the links, so PREFIX may be a directory with other things in it.
It never uses sudo and never edits your shell's rc files.

```
install.name = example                 # its directories and messages (default: prefix)
install.bins = exampled example-new    # the commands linked (default: every program in the archive's bin/)
install.hook = install-hook.sh         # the lifecycle hook, a path inside the archive
install.hook_ps1 = install-hook.ps1    # the same for Windows
install.prefix = ~/.local/share/example   # where versions go (--prefix, INSTALL_PREFIX)
install.bin = ~/.local/bin             # where commands are linked (--bin-dir, INSTALL_BIN)
install.config = ~/.config/example     # the settings: given to the hook, removed only by --purge
install.env.EXAMPLE_LOG_DIR = ~/Library/Logs/example   # given to the hook (~ is the home)
release.files = example-*.tar.gz example-*.deb         # the files that are the release (default *)
release.readme = docs/USERS.md                         # a release's README.md (default: the project's)
release.platforms = linux-arm64 linux-x64 macos-arm64  # the release's page lists those with no archive
```

The hook runs as `sh HOOK STAGE` from the archive: `pre-install` from the unpacked files before they are current
(failing: nothing changes), `post-install` once they are (failing: installed, and `--force` runs it again),
`pre-uninstall` (failing: nothing is removed) and `post-uninstall` (from a copy). An upgrade is pre-install and
post-install with `INSTALL_PREVIOUS` set. It gets `INSTALL_STAGE`, `DIR`, `TAG`, `PREVIOUS`, `PREVIOUS_DIR`,
`PREFIX`, `BIN`, `CONFIG`, `NAME`, `YES`, `OS` and `ARCH`, and the `install.env.*` keys; its stdin is the terminal,
even under `curl | sh`, so it can ask before it uses sudo (`--yes` answers for it). The example's
[install-hook.sh](examples/example/install-hook.sh) puts its audio devices in /Library/Audio/Plug-Ins/HAL that way.
The daemon runs `bana installer dist --label <tier>-<sha10>` (`--tag` for a tag) after each green build with
archives, from the built commit's bana.conf, and `bana install [BUILD]` runs that installer here.
`install.prefix`, `install.bin`, `install.config` and `install.bins` are install.sh's (install.prefix and
install.config are never `~` or `/` themselves); install.ps1 uses `%LOCALAPPDATA%\Programs\NAME`, puts all of
`current\bin` on your user PATH, and keeps settings in `%APPDATA%\NAME`. It also works as `irm URL | iex`: a
failure then returns to your prompt with `$LASTEXITCODE` 1.
Every value must be printable ASCII.

## Releases

Any build of the whole workflow that passed can be a release. Pick its version, read what it holds, then publish it, or not:

```sh
gh auth refresh -h github.com -s workflow  # once, before the first release: gh may need the workflow scope
bana release v0.1.0              # from the newest green build (bana release v0.1.0 57: from build #57)
```

The page's *Release…* button on a green build does the same. bana makes a package, one directory you can also
hand to someone as it is, and opens the release's card on its page:

| File | What |
|---|---|
| the build's files | what its jobs uploaded ([a build's files](docs/DAEMON.md#a-builds-files)), those `release.files` names |
| `README.md` | the project's, at the commit built (`release.readme` names another file); without one, a short one that lists the files and how to install them |
| `CHANGELOG.md` | the project's, with this version's notes on top (your repository's own stays as it is); without one, these notes and those of the releases before |
| `install.sh`, `install.ps1` | the installers, when the files hold archives they can install |
| `SHA256SUMS` | the checksums of all of them |

The notes come from git: every commit on the first-parent line since the previous release, as a pull request (a
merge or a squash, `Title (#12)`) or as another change. You edit them on the page, or ask Claude Code in the
checkout, where `bana add` registered bana's tools: *write the release notes for v0.1.0*. Claude reads the release
and the pull requests, writes notes for the project's users and saves them for you to review; it cannot publish.
`CHANGELOG.md` follows the notes.

*Publish v0.1.0* checks the files against `SHA256SUMS`, and that the previous release is still the one the notes
start from. Then it makes the git tag v0.1.0 (annotated, at the commit built), pushes it, and runs
`gh release create v0.1.0 --verify-tag` with the package's files and the notes, with a `## Tested` section (the CI
report's table) and an `## Install` section. A version with a `-` (`v0.2.0-rc1`) is a prerelease; a hotfix of an
older line never becomes Latest. Nothing is tagged or published without your click: not from the terminal or the
menu bar, not by Claude.

**From a tag.** With `daemon.tags = v*`, a tag you push yourself is a release candidate: bana builds it at
`daemon.tag_tier`, and when that build passes with its files, asks whether to publish it, with the same package.
bana never moves or deletes a tag.

```sh
git tag -a v0.1.0 -m "example 0.1.0" && git push origin v0.1.0
bana daemon poke                 # fetch now: the push hook covers branches, not tags
bana daemon status               # release v0.1.0: building (#57), then: waiting for your answer
bana daemon open                 # the Release card: the package, Tested, the notes; Publish v0.1.0 or Not now
```

People install a release with its installer, from GitHub:

```sh
curl -fsSL https://github.com/OWNER/REPO/releases/download/v0.1.0/install.sh | sh   # macOS, Linux
gh release download v0.1.0 -R OWNER/REPO -p install.sh -O - | sh            # a private repository
irm https://github.com/OWNER/REPO/releases/download/v0.1.0/install.ps1 | iex       # Windows
gh release download v0.1.0 -R OWNER/REPO -p install.ps1 -O - | Out-String | iex    # Windows, a private repository
```

[docs/DAEMON.md](docs/DAEMON.md#releases) has the rest: how the previous release is found, the checks before a
publish, Claude's tools, and the settings that keep Claude from publishing around bana.

## Private code, public CI and releases: bana split

`bana split on`, in the checkout of a project bana added, keeps its code in its private repository and builds it
on a second, public repository's GitHub Actions (free standard runners), where its releases are published too.
The wizard checks first, shows the plan and what becomes public, and takes your typed yes; it makes the public
repository with gh, or opens GitHub's new-repository page filled in. The public repository holds a README and
bana's own workflow, which fetches each pushed commit with a read-only deploy key, builds it with act, and prints
only its steps; the full output is encrypted to a key on your machine, and the daemon writes it to the code's
repository (a commit comment) and to its page, labelled as a remote run with a link to it. Jobs that need
systemd run there as `bana ci` runs them here, each in an unprivileged systemd container, which cannot see the
runner's processes (its memory holds the deploy key); macOS jobs do not run there.

```sh
bana split plan                  # what it would do; changes nothing
bana split on                    # the wizard (bana add --split adds the project and runs it)
bana split ci github|local       # where pushes build; fix rounds always build here
bana split logs private|public   # the public log: steps only, or the whole output too
bana split check                 # the public side as bana left it
bana split off                   # undo: the deploy key first; the repository stays
```

[docs/SPLIT.md](docs/SPLIT.md) has how it works, what is public, and what to check on GitHub before relying on it.

## bana up: a runner pool (optional)

| On | `bana up` makes | Labels |
|---|---|---|
| a Mac | a macOS runner as a LaunchAgent, so it runs in your login session: real CoreAudio, real USB devices | `<prefix>-macos`, `osx-arm64` |
| a Mac | Linux runners in two OrbStack machines: `bana` on the Mac's CPU, `bana-x64` (x86_64 through Rosetta) | `<prefix>-linux`, `<prefix>-systemd`, `linux-arm64` or `linux-x64` |
| Linux | Linux runners as systemd services (a Proxmox VM or container, any Debian/Ubuntu) | `<prefix>-linux`, `<prefix>-systemd`, `linux-<cpu>` |

Every runner also gets `self-hosted` and the machine's name, plus any `--label`. A machine with USB audio devices
adds `usb-audio` and `usb-<vid>-<pid>` for each (see [USB audio](#usb-audio)). `<prefix>` comes from your
bana.conf, so several projects can share one machine without their runners mixing.

A runner runs one job at a time. `--linux N` gives a machine more runners, and each one keeps its own build caches.
Jobs wait in GitHub's queue while no runner is online, so leave the pool (`bana down`) when you stop using it.

On a Mac, OrbStack's command line (`orb`) makes and runs the Linux machines. Without OrbStack, bana uses Lima
for the arm64 machine and makes no x86_64 one. A [Tart VM](#more-machines) is an optional extra.

## bana add: bana as the project's CI

```sh
bana add                         # the report, what it proposes (asked about on a terminal), then CI here
bana add --check                 # the report only, nothing added; exit 1 when a job would have no place here
bana add --diff | git apply      # only the workflow changes, as a patch
bana add --workflow test.yml     # another workflow in .github/workflows
bana add --no-hook --no-claude   # no push hook; bana's tools not registered with Claude Code
```

(`bana add` was `bana init`, which now says so and stops.) In the project's checkout, `bana add` has act
evaluate every job's `runs-on` (matrix entries one by one) and
says where each would run: here, under `bana ci` and the daemon, and in a pool of `bana up` runners. The
workflow is bana.conf's `workflow`, else `ci.yml`, else the only one with `workflow_dispatch`. A job whose
`runs-on` or matrix reads `needs.` is decided at run time. A label
bana does not know is asked about on a terminal (`linux`, `mac`, `systemd`, `skip` or an image) and becomes an
`act.platform.*` key; without a terminal it is proposed as `skip unknown label`. Notes follow, with the file and
line: a matrix whose entries go to different places here, a step that needs systemd on a job not on `<prefix>-systemd`, a job that needs a systemd job (not run here), a CPU a container cannot give, `$RUNNER_ENVIRONMENT`
in a script, a checkout `ref:`.

It then proposes `.github/bana.conf` (a new file, or an appended `# bana add DATE` block of the keys it lacks)
and a patch to the workflow: `workflow_dispatch:` in `on:`, the `env.ACT` and `RUNNER_ENVIRONMENT` gates, the
`vars.<PREFIX>_CI_AUTO` gate on pushes and nightlies of root jobs (and of jobs that run after skipped needs,
`always()`), and `runs-on`
a variable can move to a pool, `${{ fromJSON(vars.<PREFIX>_RUNNER_LINUX || '["self-hosted","<prefix>-linux"]') }}`.
It writes bana.conf and runs `git apply` only after you say y, and never on a workflow with uncommitted changes.
No branch, no commit: review with `git diff`. A second run asks only about what is new. It needs act, and
mikefarah's yq (else the one in `act.image`, through Docker); without them it only warns, and goes on.

Then, even off a terminal, it adds the project to the daemon here: it checks what the daemon needs of it (git
reads the repository through gh, `workflow_dispatch`, no pool runners here), writes its settings to
`~/.bana/<prefix>/daemon/settings`, clones it into `~/.bana/<prefix>/src`, adds the push hook and registers
bana's MCP server with Claude Code in this checkout. If the daemon runs, it starts the project at once and
prints its page; otherwise `bana daemon install` starts it. A prefix another repository has here already is
refused. `bana remove` undoes it all but the clone and builds (`--purge`: those too).

## Adopt bana in a project

`bana add` does steps 2 to 4 for you, or shows what they are.

**1. Add bana.** Pin it as a git submodule, so each checkout of your project has the bana it was tested with:

```sh
git submodule add https://github.com/tjrb-xyz/bana tools/bana
git -C tools/bana checkout <commit or tag>
```

Or install it per machine: a release in `~/.local/share/bana`, `bana` on your PATH in `~/.local/bin`, and
`bana upgrade` to update (it checks the release's install.sh against its SHA256SUMS, and moves the daemon first).
With the daemon (`bana daemon install`), it updates itself. A Mac's Terminal does not search `~/.local/bin`, so each
install and update also links `bana` in `/opt/homebrew/bin`, else `/usr/local/bin`, when it can write there without
sudo and no other `bana` is there (`BANA_LINK_DIRS` names other directories, empty for none; not with `--bin-dir`):

```sh
curl -fsSL https://github.com/tjrb-xyz/bana/releases/latest/download/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/tjrb-xyz/bana/main/install.sh | sh -s -- --git   # a git checkout instead
```

The second, bana's own install.sh, takes the newest release too (`sh -s -- vX.Y.Z`: that one), and a git checkout in
`~/.bana/src` with `--git [REF]` or while there is no release yet. A bana it installed in `~/.bana/src` before the
releases moves to them with `bana upgrade`; `~/.bana/src` stays until you remove it.

**2. Write `.github/bana.conf`** (or `bana.conf` at the root). `key = value` lines; `#` starts a comment line.
Every key can be overridden by `BANA_<KEY>` in the environment (`plan.path.rust` is `BANA_PLAN_PATH_RUST`).

| Key | Default | What |
|---|---|---|
| `repo` | git's `origin` | `owner/name`: where runners register, and what the daemon fetches |
| `prefix` | the repository's name | runner names and the `<prefix>-linux` / `<prefix>-macos` labels |
| `labels` | | more labels for every runner |
| `packages.linux` | | Debian packages every Linux machine gets (bana installs the runner's own) |
| `path` | | directories put first on the runners' and the daemon's PATH (`~/.cargo/bin`) |
| `hook.mac` | | a script run on a Mac before its macOS runner registers |
| `hook.linux` | | a script run in each Linux machine, as the runners' user, before they register |
| `vm`, `vm_x64` | `bana`, `bana-x64` | the OrbStack machines on a Mac (shared by projects) |
| `linux_user` | `bana` | who runners run as when `bana up` starts as root |
| `runner_version` | the newest | an actions/runner version to pin |
| `workflow`, `tiers`, `tier_input` | `ci.yml`, `quick nightly release`, `tier` | the workflow `bana ci`, the daemon and the manager's *Start a run* run, and its tier input |
| `act.image` | `catthehacker/ubuntu:act-24.04` | the image `bana ci` runs Linux jobs in |
| `act.network` | `bridge` | the Docker network of Linux jobs: `bridge` gives each job a localhost of its own, as on GitHub; `host` (act's default) shares the Docker host's between all of them |
| `act.args` | | more act options for `bana ci` and the daemon's builds (`--reuse`) |
| `act.platform.<label>` | see [bana ci](#bana-ci-the-workflow-on-this-machine) | where `bana ci` and the daemon run jobs with this runs-on label: `linux`, `mac`, `systemd`, `skip [reason]` or an image (`bana add` writes these) |
| `act.docker_config` | `~/.bana/docker` | the Docker config act pulls with: bana's own, without your logins, so macOS never asks for your Keychain password; `~/.docker` for private images |
| `ci.log` | `yes` | `bana ci` keeps act's output in `~/.bana/<prefix>/ci/last.log` for `bana fix`, through a pipe, so Linux jobs print without colours; `no` gives act your terminal, and keeps nothing |
| `daemon.*` | | which pushes the daemon builds, and how ([docs/DAEMON.md](docs/DAEMON.md#settings)) |
| `fix.*` | | a fix's rounds and their token ([docs/DAEMON.md](docs/DAEMON.md#settings)), and `bana fix --headless`'s limits ([docs/FIX.md](docs/FIX.md#headless)) |
| `issue.*` | | the label that hands an issue of yours to Claude Code, and its limits ([docs/ISSUES.md](docs/ISSUES.md#settings)) |
| `keep`, `keep_max_gb` | , `0` | what `keep-builds` keeps (git clean `-e` patterns), and the size that starts one over |
| `plan.*` | | how `plan` picks jobs ([Tiers and plan](#tiers-and-plan)) |
| `tart_name` | `bana-tart` | the Tart VM `bana tart up` makes ([More machines](#more-machines)) |

Hooks are paths relative to bana.conf. They get `BANA_DEDICATED`, `BANA_PREFIX`, `BANA_REPO` and
`BANA_MACHINE`, and a failing hook stops `up`.

**3. Point your jobs at your machines:**

```yaml
jobs:
  test:
    runs-on: [self-hosted, myproj-linux]         # any Linux runner
  mac:
    runs-on: [self-hosted, myproj-macos]
  build-x64:
    runs-on: [self-hosted, myproj-linux, linux-x64]
  hardware:
    runs-on: [self-hosted, myproj-linux, usb-1c75-af70]   # the machine that holds this device
```

Jobs see `BANA_MACHINE` and, on a machine joined with `--dedicated`, `BANA_DEDICATED=1`: use it to guard
invasive tests (installing drivers, restarting services) that should not run on someone's laptop.

Under `bana ci` and the daemon, act maps `<prefix>-linux` to a container and `<prefix>-macos` to the Mac; the
other labels matter only to a pool. To move jobs between the daemon's machines and a pool without editing the
workflow, take `runs-on` from a variable, as the worked example does:

```yaml
    runs-on: ${{ fromJSON(vars.MYPROJ_RUNNER_LINUX || '["self-hosted","myproj-linux"]') }}
```

**4. Run it:** `tools/bana/bin/bana ci` in the project's checkout. For CI on push, `bana daemon install` once a
machine, then `tools/bana/bin/bana add` in the checkout. For a pool instead, `tools/bana/bin/bana up` on each
machine ([Commands](#commands)).

### Reusable workflow pieces

Two composite actions, for workflows that want them:

```yaml
    steps:
      - uses: actions/checkout@v4
        with:
          clean: ${{ runner.environment != 'self-hosted' }}   # keep-builds cleans instead
      - uses: tjrb-xyz/bana/actions/keep-builds@<commit>      # keeps bana.conf's `keep`
      - id: plan
        uses: tjrb-xyz/bana/actions/plan@<commit>
        with:
          tier: ${{ inputs.tier || 'quick' }}
    # a job output: ${{ fromJSON(steps.plan.outputs.json).rust }}
```

Without actions, run the same commands in a step: `tools/bana/bin/bana changed "$BEFORE" "$BRANCH" |
tools/bana/bin/bana plan "$TIER" >> "$GITHUB_OUTPUT"`. That needs the submodule checked out in the job.

### Tiers and plan

`bana plan TIER` reads the files a push changed (from `bana changed`) and prints `key=true|false` lines for
`$GITHUB_OUTPUT` (or one JSON object with `--json`):

```ini
tiers = quick nightly release
plan.full_tiers = nightly release        # these run every path job (default: all tiers but the first)
plan.everything = ^(\.github/workflows/|Cargo\.lock$)   # a change here runs every path job
plan.path.rust = ^(crates/|Cargo\.toml$) # rust=true when a changed file matches
plan.path.web = ^web/
plan.tier.package = nightly release      # package=true on these tiers only
```

When the changes cannot be told (a new branch with no common history), every path job runs.

## The worked example

`example` is bana's first user: a Rust and web project with a macOS audio driver, Linux services and packages
for several CPUs. [examples/example](examples/example) has its `.github/bana.conf` and the two hooks beside it,
and `ci.yml`, its workflow trimmed to where the jobs run (`bana add`'s tests run on it). The mac hook installs
Homebrew's SCons, ragel and CMake and the project's audio driver, and checks for rustup. The linux hook installs
rustup and checks that sudo does not ask. Its `plan.*` keys are its path rules. Its `daemon.*` keys build every
branch but the bots', at `quick`, and `v*` tags at `release`, which it publishes from the daemon's page. Its `report.*` keys are its CI report's standards: toolchain,
rust, engine (the `real_*` tests), web, macos, streaming, sdk, linux_service and packaging. Its `install.*` keys
make its installer per-user, with `install-hook.sh` (shipped in each archive) asking before it installs the Mac's
audio devices with sudo.

On a Mac, `bana add --check` finds a place for every job of it, and still exits 1: `package`'s matrix splits
over machines (the Linux targets in containers, `osx-arm64` on the Mac itself). `background-linux`, which needs
systemd, runs on `example-systemd`, in a systemd container under bana ci. Its notes name `package`, which needs
`background-linux` and so is not run under bana (act runs a job with the jobs it needs), and a
`$RUNNER_ENVIRONMENT` check in a script. So as it is, the daemon's builds of the example make no package
archives, and a release build has no files to offer; with `background-linux` dropped from `package`'s needs,
`package` runs under bana, and act runs every Linux container at one CPU, so a run there builds only the arm64
targets.

### CI on push for the example

The daemon on a Mac is the example's push CI, and the pool is one variable away. These are the changes its
workflow made:

1. `on:` keeps `push`, `schedule` and tags, and the `plan` job, which every other job needs, runs only
   `if: vars.EXAMPLE_CI_AUTO != 'false' || github.event_name == 'workflow_dispatch'`. With
   `EXAMPLE_CI_AUTO=false` set on GitHub, GitHub queues nothing; the daemon's builds are `workflow_dispatch`
   under act, so they always run.
2. No checkout has a `ref:`: every job tests the run's own commit. Any `ref:` makes act clone from GitHub
   instead of building the pushed commit.
3. The three `if: runner.environment == 'self-hosted' || ...` gates in the macos job get `|| env.ACT == 'true'`,
   or the real-CoreAudio device, mix and cpal checks are skipped under bana. Every checkout has
   `clean: ${{ runner.environment != 'self-hosted' && env.ACT != 'true' }}`. `BANA_DEDICATED` stays unset on
   the laptop, so the driver install and LaunchAgent tests stay off.
4. The macos job's last step, `if: always()`, removes the `example mix · CI` aggregate device, so a cancel or a
   failure does not leave it on the Mac:
   `[[ -x target/release/example-coreaudio ]] && printf '{"id":1,"op":"destroy_aggregate","uid":"xyz.tjrb.example.agg.mix.ci"}\n' | target/release/example-coreaudio || true`.
5. `plan` uses bana's plan action (`tjrb-xyz/bana/actions/plan@<commit>`), whose `changed` falls back to
   `refs/remotes/origin/<branch>` when act's containers cannot fetch, and the jobs start with `keep-builds`.
6. Jobs that share a machine keep apart: pnpm/action-setup installs into `${{ runner.temp }}`, the end-to-end
   tests take a free port, and `background-linux`, which installs the user's one service, takes a per-user
   `flock`.
7. `package` checks the machine's CPU is its target's. Under act a target of another CPU is left out with a
   notice rather than built mislabelled; on a pool a mismatch fails the job.
8. `.github/bana.conf` has the `daemon.*` keys, and `install.*` and `release.files` for its releases
   (`daemon.tags = v*` when it releases from tags you push).

On the MacBook, in the example's checkout:

```sh
brew install act gh yq                       # and OrbStack, running; rustup is there already
gh auth login
curl -fsSL https://github.com/tjrb-xyz/bana/releases/latest/download/install.sh | sh   # bana on the PATH
bana add --check                             # every job has a place; exits 1 for package's SPLIT matrix
bana ci nightly                              # every job once, by hand; fix what fails
bana daemon install                          # once on the MacBook
bana add                                     # its warnings name what is left in ci.yml
gh variable set EXAMPLE_CI_AUTO --body false # GitHub queues nothing for a pool not there
git push                                     # 🧱 4m in the menu bar, then bana on the commit
```

A pull request's checks then show `bana` and `bana/<job>` from the MacBook. A nightly runs from the page:
*Run now*, a branch at `nightly`, which posts `bana nightly`.

Its first release, as a prerelease to try the whole path once (with `background-linux` dropped from `package`'s
`needs:` first: else the release build makes no files, and bana does not ask):

```sh
gh auth refresh -h github.com -s workflow
# on the page: Run now, main at release; when it is green:
bana release v0.1.0-rc1                      # read the notes (or ask Claude Code for better ones), then Publish
gh release view v0.1.0-rc1 -R tjrb-xyz/example   # its files, README, CHANGELOG, the installers and SHA256SUMS
gh release download v0.1.0-rc1 -R tjrb-xyz/example -p install.sh -O - | sh   # on the Mac, and on a Linux arm64 machine
```

### A runner pool for the example instead

If the example goes back to a pool (`bana up` on each machine), `EXAMPLE_CI_AUTO` goes (`gh variable delete
EXAMPLE_CI_AUTO`) and so does its CI on the daemon (`bana remove example`): the two must not both take its
pushes. The workflow stays as it is. Its jobs run on

```yaml
    runs-on: ${{ fromJSON(vars.EXAMPLE_RUNNER_LINUX || '["self-hosted","example-linux"]') }}
```

and `[self-hosted, example-macos]` and `[self-hosted, example-systemd]` (`background-linux`) likewise, and
packaging per CPU on `[self-hosted, example-linux, linux-x64]` and so on: bana makes the same labels.
`EXAMPLE_RUNNER_LINUX`, `EXAMPLE_RUNNER_MACOS` and `EXAMPLE_RUNNER_SYSTEMD` (JSON label lists) send the jobs
elsewhere without a change to the workflow.

## Commands

```sh
bana ci [TIER] [-j JOB] [-v] [--x64] [--list] [--event FILE] [-- ACT-OPTIONS]
bana fix [BUILD | last | --log FILE|-] [--open | --headless]   # and brief, list, push, drop: docs/FIX.md
bana report [BUILD | last | --log FILE|-] [--json]   # the CI report, per standard
bana installer DIST (--tag T | --label L)   # the project's install.sh, install.ps1 and SHA256SUMS
bana install [BUILD | --from FILE|DIR]     # a daemon build's files, on this machine
bana release VERSION [BUILD] [-p PROJECT] [--no-open]   # a release from a build that passed, to publish on the page
bana mcp             # bana's tools for Claude Code, by hand (an MCP server on stdio)
bana daemon install [--port N] [--no-tray | --tray] [--no-open] [--now]   # once a machine
bana daemon status|log|open|poke|run|uninstall   # docs/DAEMON.md
bana add [--check] [--diff] [--workflow F] [--no-hook] [--no-claude] [--split[=R]]   # a project's CI here
bana list            # the projects added here
bana remove [PROJECT] [--purge]   # a project's CI here goes
bana pause|resume [PROJECT]       # hold its automatic builds, or build them again
bana split [on | off | plan | check | ci github|local | logs private|public | sync | rekey]   # docs/SPLIT.md
bana up [--linux N] [--x64 N] [--no-mac] [--dedicated] [--label L] [--no-usb] [--token T]
bana status          # this machine's runners and USB audio devices, and the pool
bana usb             # the USB audio devices here, and the labels they give
bana relabel         # update runner labels after plugging a device in or out
bana start|stop NAME # one runner
bana down            # this machine's runners leave the pool
bana manager         # the page, at http://127.0.0.1:8470/#token=… (the daemon's, when it runs)
bana settings        # the settings in effect
bana version         # this bana (a release's, or a checkout's commit), and the daemon's if other
bana upgrade [vX.Y.Z] [--check] [--now] [--yes]   # the newest release, the daemon first (a downgrade asks)
bana upgrade --auto [on|off]   # whether the daemon does that by itself (it does, between two builds)
```

Run them from the project's checkout: that is where bana finds bana.conf. `bana daemon`, `bana list`, and
`remove`, `pause` and `resume` given a PROJECT run anywhere. `bana up` again is safe: registered
runners stay, and their labels are brought up to date.

**Tokens.** With the GitHub CLI signed in as a repository admin (`gh auth login`) nothing else is needed.
Otherwise pass `--token`: *Settings → Actions → Runners → New self-hosted runner*, the value after `--token`
(it is valid for an hour).

## The manager

The manager is the pool's page. While the daemon runs, `bana manager` opens the daemon's page, which
has the same sections under *Runner pool (optional)*. Otherwise it starts the release's manager (in a git
checkout of bana, cargo builds it: a minute the first time) and a page on `http://127.0.0.1:8470`:

- **this machine's runners**: *waiting for a job* (the listener runs), *running a job* (a worker runs too) or
  *stopped*, with Start and Stop; and its USB audio devices with their labels;
- **the pool**: every runner GitHub knows, online or not, and the job each busy one runs;
- **runs**: the latest ten, each job with the runner it landed on; *Start a run* and *Cancel*;
- **tasks**: what the page started, with its output.

*Join the pool* runs `bana up` without a terminal, so a hook that asks for a password (the example's driver install)
has to run once from a terminal first. It serves loopback only, behind a token kept in `~/.bana/manager-token`, and runs only `bana` and `gh`, with
arguments it checks, one runner change at a time. To see another machine's page:
`ssh -L 8471:127.0.0.1:8470 mac-mini.local`, then open `http://127.0.0.1:8471/#token=…` with that machine's token.

## More machines

- **A Mac mini for CI:** `bana up --dedicated`.
- **Proxmox:** a VM, or a container with *nesting* on (runners are systemd services), from Debian 13 or Ubuntu
  24.04. In it, clone your project and run `bana up`. Entered as root, bana makes a `bana` user for the runners
  (in the `audio` group). An x86_64 PC gives native `linux-x64` runners.
- **A Tart VM on a Mac** (optional; OrbStack is the default): `bana tart up` makes a Debian VM with
  [Tart](https://github.com/openai/tart), keeps it running with a LaunchAgent and joins it. `bana tart help` has
  the rest. Tart has no USB passthrough.

A Mac's Linux machines stop with the Mac. OrbStack → Settings → *Start at login* brings them back, and the
runners start with them.

## USB audio

`bana up` finds USB audio devices and labels the machine's first runner with `usb-audio` and
`usb-<vid>-<pid>` for each one (only the first runner, so two jobs never use a device at once). On a Mac it
reads the I/O Registry; on Linux, ALSA's USB cards whose `/dev/snd` node is present, so a container claims only
the devices it was given. On a Linux machine, `up` also makes sure the kernel has the USB audio driver (Debian's
cloud kernels and Ubuntu's virtual ones do not). [docs/USB.md](docs/USB.md) covers passing devices through on Proxmox, and why a Mac's
own devices reach only its macOS runner.

## Worth knowing

- **A runner runs whatever the workflow says, as its user.** So does the daemon, as you. Use bana with private
  repositories, or at least never let pull requests from forks run on these runners (the daemon never builds
  them).
- **Billing.** The daemon and self-hosted runners use no Actions minutes. An account GitHub has locked for a
  payment problem runs no Actions at all, self-hosted included.
- **Leave the pool** with `bana down`, or *Leave the pool…* in the manager. The OrbStack machines stay for
  other projects; `orb delete -f bana bana-x64` removes them.

## bana's own tests

`tests/run.sh` runs every command against stand-ins for the programs bana drives (`uname`, `orb`, `tart`,
`gh`, `ioreg`, `sudo`, `apt-get`, and the runner's own scripts), so the macOS paths run on Linux too.
`BASH_UNDER_TEST=/bin/bash` picks the shell under test. `tests/install.sh` runs the compiled installer (`SH=dash`,
bash, bash 3.2) through every stage of example's hook, `tests/install-ps1.sh` runs install.ps1 on pwsh, and
`tests/install-real.sh` runs install.sh on the machine's own tools (on a Mac: sysctl, BSD tar, /sbin/sha256sum and a
quarantined download). `.github/workflows/test.yml` runs them on Ubuntu and on
macOS (stock bash 3.2), plus shellcheck and the manager's tests. `.github/workflows/installer.yml` runs install.ps1 on Windows (PowerShell 5.1 and 7:
the junction, the user PATH, Unblock-File, the hook under a Restricted policy), only when the installer changes.
`BANA_E2E=1 tests/e2e-daemon.sh` runs the daemon with real act: a push uploads an archive per CPU, and the
green build's installer installs one under a scratch home; then a second project is added while it runs, paused,
resumed, and outlives the removal of the first. `BANA_E2E=1 tests/self-upgrade.sh` packs releases of this checkout
and has a release's daemon update itself under launchd or systemd, to one that works and one that does not start.

## Releasing bana

A merge into `main` is a release, and every bana that updates itself runs it minutes later. When what bana runs
changed (`bin/`, `lib/`, the manager), `.github/workflows/release.yml` runs the tests on Linux and a Mac, builds
bana-manager for linux-x64, linux-arm64, macos-arm64 and macos-x64, packs them, installs the release on both, and
publishes it through the `release` environment (*Settings → Environments* can require a reviewer). If anything
fails, nothing is published, and it tries again every six hours, or with the next merge.

- The version is the newest release's with the last number one up (`.github/release.sh next` says it). For a bigger
  step, `.github/release.sh bump X.Y.Z` in the pull request: that is the version then.
- *Actions → release → Run workflow* is a dry run of a branch: the same, up to the files as the artifact
  `bana-vX.Y.Z-dist`. It never publishes.
- A prerelease: bump to `X.Y.Z-rc.1`, merge, then `git tag vX.Y.Z-rc.1 && git push origin vX.Y.Z-rc.1`. No bana
  updates itself to one.
- A bad release: revert the pull request, and the next release undoes it. A daemon that does not start with it is
  back on the one before already; `bana upgrade vPREV` goes back by hand.

License: GPL-3.0-only.
