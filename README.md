# gitstatus-rs

A Rust rewrite of `gitstatusd`, the daemon that makes the git segment of
[Powerlevel10k](https://github.com/romkatv/powerlevel10k) and other
[gitstatus](https://github.com/romkatv/gitstatus)-based prompts fast. It is built on
[gitoxide](https://github.com/GitoxideLabs/gitoxide) instead of a patched libgit2.

**Why it exists:** the original cannot open repositories that use SHA-256 object hashes
(`git init --object-format=sha256`) and shows no git status in them. This one can.

**What it is:** a drop-in replacement for the daemon binary only. It speaks the same
stdin/stdout protocol and takes the same flags as gitstatusd v1.5.5, so Powerlevel10k and the
upstream zsh and bash bindings drive it unchanged. You keep your prompt configuration and
point it at a different executable.

**How fast:** from a few thousand files up, roughly two to six times as fast as `git status` on a warm
request. Against the original it depends on the platform: on macOS this port is faster, on
Linux the original is one and a half to two times as fast. Details and caveats are under [Performance](#performance).

**macOS** (Apple M3 Pro): this port is the fastest of the three, for a reason explained
[below](#why-the-two-platforms-look-so-different).

![Milliseconds per status request against repository size on macOS, for git status, the original gitstatusd and this port](bench/scaling.svg)

**Linux** (x86_64, Threadripper 2950X): the original is ahead, and both are far ahead of
`git status`. Note the different scale.

![Milliseconds per status request against repository size on Linux, for git status, the original gitstatusd and this port](bench/scaling-linux.svg)

## Why the two platforms look so different

Almost all of a warm request is spent asking the kernel about every tracked file, on several
threads at once. How much extra threads help is very different on the two systems. This is
the time for one warm request in the 200,000-file repository with both daemons pinned to the
same number of scan threads (`bench/threads.py`):

| scan threads | macOS: original | macOS: this port | Linux: original | Linux: this port |
|---:|---:|---:|---:|---:|
| 1 | 262 | 242 | 334 | 519 |
| 2 | 157 | 154 | 176 | 296 |
| 4 | 100 | 91 | 97 | 156 |
| 5 | 86 | 80 | – | – |
| 8 | 167 | 115 | 70 | 83 |
| 16 | 190 | 170 | 37 | 50 |
| 32 | 194 | 176 | 23 | 46 |

* **One thread:** the Mac is the faster machine per file, and the two daemons are close on it.
  On Linux the original's leaner scan is already ahead.
* **Linux keeps scaling.** Every doubling of threads helps the original up to all 32 hardware
  threads. The port follows until about 16 and then flattens out.
* **macOS peaks early.** Both daemons are fastest at 5 threads, which is the number of
  performance cores in this M3 Pro, and get slower with every thread beyond that. At 16
  threads the original takes twice as long as at 5.

That last point explains the macOS chart. Powerlevel10k starts the daemon with twice as many
threads as there are cores, 22 on this Mac. The original uses all of them and lands on the slow
side of its curve at 186 ms. This port treats the requested number as an upper bound and uses
one thread per performance core on Apple silicon, which gives 81 ms. With the original pinned
to 5 threads the two are nearly level (86 ms and 80 ms), so most of the gap in the chart
comes from the thread count, not from the scan itself.

The charts show what you get with Powerlevel10k's defaults. The table shows what each daemon
can do when the thread count is tuned for the machine. The two machines also differ in core
count and filesystem, so the charts shouldn't be read as "Linux is faster than macOS".

`GITSTATUS_RS_SCAN_THREADS` sets this port's scan threads exactly, for experiments like this.

## Relationship to the original

gitstatus was written by Roman Perepelitsa, who has put it in maintenance mode: no new features,
most bugs unfixed. This project is an independent port and isn't affiliated with or endorsed by
him. It is a derived work, hence the same license (GPL-3.0-or-later), and it reuses:

* the wire protocol, command line flags and `--help` text;
* the behaviour of the original, quirks included, wherever a test could pin it down. For
  example, push remotes are resolved the way the original's libgit2 fork does it rather than
  the way `git` does.

It does not include the shell bindings or prompt scripts. Those still come from gitstatus or
Powerlevel10k.

## Status

New, and so far used by very few people. What backs it up is a test suite that compares it
with the original field by field across 32 repository scenarios ([Tests](#tests)); the places
where it knowingly differs are listed under
[Differences from the original](#differences-from-the-original).

* Developed on macOS (Apple silicon). On Linux (Debian 13, x86_64) it builds with nix and
  passes the full test suite against the original; nobody has used it there day to day yet.
* Most of the code was written by an AI assistant (Claude) working under human direction, and
  reviewed mainly through that test suite.
* If the prompt ever looks wrong, unset `GITSTATUS_DAEMON` to go back to the original, and
  please open an issue saying what `git status` shows.

## Quick start

You need an existing setup that uses gitstatus: Powerlevel10k, or the gitstatus zsh or bash
bindings.

**1. Build the daemon.** With nix:

```sh
git clone <this repository> gitstatus-rs && cd gitstatus-rs
nix build                 # result/bin/gitstatusd
```

Without nix you need Rust 1.95 or newer (a gitoxide requirement):

```sh
cargo build --release     # target/release/gitstatusd
```

**2. Point your shell at it.** Add this near the top of `~/.zshrc` (or `~/.bashrc`), before
Powerlevel10k's instant prompt block and before anything that loads the theme or gitstatus:

```zsh
export GITSTATUS_DAEMON=/absolute/path/to/gitstatus-rs/result/bin/gitstatusd
```

**3. Restart the shell** (`exec zsh`) and check which daemon is running:

```zsh
ps -eo command | grep '[g]itstatusd'
```

The path printed should be the one you set. Then `cd` into a SHA-256 repository: the git
segment of the prompt should appear.

### If the git segment disappears

* **Version mismatch.** The bindings start the daemon with `-G <version>` and refuse one whose
  `--version` differs. This port reports `v1.5.5`. Check what your bindings expect:

  ```zsh
  grep gitstatus_version ~/powerlevel10k/gitstatus/build.info   # adjust the path to your install
  ```

  If it says something else, rebuild with that version baked in:

  ```sh
  GITSTATUS_VERSION=v1.5.4 cargo build --release
  ```

* **gitstatus from nixpkgs.** That package hardcodes its own daemon path in its `install`
  script, which overrides `GITSTATUS_DAEMON`. Use bindings from an upstream checkout, or patch
  that line out.

* **Anything else.** Set `GITSTATUS_LOG_LEVEL=DEBUG` before the bindings load. They then keep the
  daemon's log in a file under `$TMPDIR` named `gitstatus.*.daemon.log`.

### Trying it without changing your prompt

The daemon can be queried by hand. `gitstatusd --help` lists the fields of the response.

```zsh
echo -nE id$'\x1f'$PWD$'\x1e' | ./result/bin/gitstatusd -v FATAL | {
  local resp
  IFS=$'\x1f' read -rd $'\x1e' -A resp && print -lr -- "${(@qq)resp}"
}
```

## Development

```sh
nix develop          # Rust toolchain, git, zsh, hyperfine and the original gitstatusd
```

## Tests

```sh
nix develop -c cargo test
```

`tests/compare.rs` builds repositories with plain `git` in 32 scenarios (dirty trees, conflicts,
rebases and other in-progress operations, upstreams and push remotes, tags, stashes, submodules,
linked worktrees, config switches, limits, cache invalidation, ...) and queries them through a long-lived daemon with
changes between queries. Each scenario is checked two ways:

* against the original gitstatusd on a SHA-1 repository, expecting identical responses;
* this daemon on a SHA-256 repository against itself on SHA-1, expecting identical responses
  apart from the commit hash.

The original is found via `$GITSTATUSD_ORIG` or `gitstatusd` on `$PATH` (the dev shell provides
it). Without it only the second comparison runs.

## Differences from the original

* **SHA-256 repositories work.**
* Where the two disagree, this port sides with `git status`. The test suite pins four such cases:
  * A tracked directory replaced by a file: the file counts as untracked.
  * A staged change that turns a directory into a file or back: every file of the old
    directory counts as deleted, as in `git diff --cached`. The original reports fewer changes.
  * A `.gitignore` in a subdirectory that un-ignores (`!pattern`) what one further up ignores:
    the un-ignored directory counts as untracked.
  * An index written by `git read-tree`, which has no file timestamps: unchanged files don't
    count as unstaged.
* A global ignore file (`core.excludesFile`, `~/.config/git/ignore`) created or edited while the
  daemon runs takes effect on the next request. The original only notices one that existed when
  it opened the repository.
* A submodule whose HEAD moved doesn't count as unstaged if it is configured with
  `ignore = all`, or if `diff.ignoreSubmodules` is `all`, as in `git status`.
* Loose tags in subdirectories (`refs/tags/foo/bar`) are found. The original only sees them once
  they are packed.
* The HEAD-vs-index comparison always runs to completion, so the counts of staged new and staged
  deleted files don't depend on where a capped scan happened to stop.
* Repositories owned by another user are opened with gitoxide's reduced trust, which ignores
  the parts of their configuration that could run commands.
* `--num-threads` is an upper bound. On Apple silicon the scan uses one thread per performance
  core, because more threads make it slower there; see
  [Why the two platforms look so different](#why-the-two-platforms-look-so-different).

Push remote detection deliberately follows the original's libgit2 fork rather than git's
`@{push}`: there is a push remote only if `branch.<name>.pushRemote` or `remote.pushDefault` is
set, and `push.default` isn't consulted.

When the scan stops early because the configured limits were reached, the number of unstaged
deleted files depends on the order in which threads report changes. That is true of both
implementations.

## Open issues in the original

The daemon-related issues open on [romkatv/gitstatus](https://github.com/romkatv/gitstatus/issues)
as of December 2026, and where this port stands on each. "Fixed" entries are covered by tests.

| Issue | What | Here |
|---|---|---|
| [#411](https://github.com/romkatv/gitstatus/issues/411) | SHA-256 repositories aren't recognised | Fixed |
| [#254](https://github.com/romkatv/gitstatus/issues/254) | Tags with slashes are ignored | Fixed |
| [#467](https://github.com/romkatv/gitstatus/pull/467) | No tag shown in linked worktrees | Fixed |
| [#438](https://github.com/romkatv/gitstatus/issues/438) | A negative fetch refspec hides the upstream | Fixed |
| [#419](https://github.com/romkatv/gitstatus/pull/419) | A split index makes the repository invisible | Fixed |
| [#356](https://github.com/romkatv/gitstatus/issues/356) | Submodules with `ignore = all` count as unstaged | Fixed, also for `diff.ignoreSubmodules = all` |
| [#455](https://github.com/romkatv/gitstatus/issues/455) | Repositories using reftable aren't recognised | Not fixed: gitoxide can't read reftable yet |
| [#474](https://github.com/romkatv/gitstatus/issues/474) | Unstaged files reported in a clean repository | Not reproduced. A file only counts as unstaged here after its content was compared, so it is unlikely |
| [#486](https://github.com/romkatv/gitstatus/issues/486) | Untracked overcount with nested `.gitignore` files | Not reproduced in either daemon with the reported steps |
| [#489](https://github.com/romkatv/gitstatus/issues/489) | `extensions.worktreeConfig` makes the repository invisible | Works here; not reproduced in the original 1.5.5 from nixpkgs either |
| [#299](https://github.com/romkatv/gitstatus/issues/299) | `core.excludesFile` is ignored | Works here, and in the original 1.5.5 from nixpkgs |

Issues about installing or downloading the original's prebuilt binaries don't apply.

## How it stays fast

A request has a few potentially expensive parts. Where possible each is skipped when its inputs
haven't changed. Tracked and untracked files are handled on separate threads at the same time.

* **Staged changes** (`src/staged.rs`). The index stores the tree hash of every directory. Where
  that hash equals HEAD's tree, the directory is skipped unread, so a clean index costs one hash
  comparison and `git add` costs only the directories on the way to the added files. The result
  is kept until HEAD or the index change.
* **Untracked files** (`src/untracked.rs`). Listing every directory is the slowest part of a
  request in a large repository. The count is reused for as long as no directory that isn't
  ignored has a new mtime, the index is the same, and no file with ignore rules has changed,
  which takes one `stat` per directory to check. A directory modified within the last two
  seconds isn't trusted, so for that long after a file is created, deleted or renamed every
  request lists the worktree. This relies on the filesystem updating directory mtimes; set
  `core.untrackedCache=false` in a repository where it doesn't.
* **Reading the index** happens again whenever it changes. Its checksum isn't verified, which
  would mean hashing the whole file, and it is decoded on several threads where possible.
* **Unstaged changes** are left to gitoxide: one `lstat` per tracked file on a few threads.
  Timestamps are compared with nanosecond precision so that files written in the same second
  as the index don't have to be re-hashed on every request.

Debug builds check the staged scan against gitoxide's full tree/index diff on every request, so
`cargo test` exercises that comparison in every scenario.

## Performance

Milliseconds per request, flags as Powerlevel10k passes them
(`-s -1 -u -1 -d -1 -c -1 -m -1 -t 22`), median of repeated requests to a warm daemon.

Real repositories, on an M3 Pro Mac (macOS, APFS):

| repository | files  | original | this port |
|------------|-------:|---------:|----------:|
| gitoxide   |  3,788 |      8.3 |       3.2 |
| ruff       |  9,180 |     10.7 |       7.7 |
| libgit2    | 11,951 |     45.4 |      13.3 |
| (private)  | 24,575 |     62.3 |      84.8 |

The last one has 19 modified files, and its profile shows files being read and hashed on every
request. gitoxide re-hashes a file whenever its timestamps differ from the index, whereas the
result could be remembered per file until its timestamps change again. That is the main known
opportunity left.

The same Mac, with a synthetic clean repository grown from 1,000 to 200,000 files, which is the
first chart at the top (`bench/scale.py` produces the numbers, `bench/render_chart.py` the
charts, and `bench/scaling.html` is an interactive version of the macOS one):

| files   | `git status` | original | this port |
|--------:|-------------:|---------:|----------:|
|   1,000 |          6.8 |      1.3 |       1.1 |
|  10,000 |         22.2 |      9.1 |       3.8 |
| 100,000 |        195.8 |     90.5 |      39.9 |
| 200,000 |        415.9 |    186.4 |      81.1 |

The first request after the daemon starts takes 252 ms at 200,000 files, against 230 ms for
the original. A request right after files were created or deleted lists the worktree again,
which costs about as much as a first request.

The same synthetic benchmark on Linux, which is the second chart at the top (Threadripper
2950X, Debian 13, ext4 on NVMe; numbers in `bench/scaling-linux.json`):

| files   | `git status` | original | this port |
|--------:|-------------:|---------:|----------:|
|   1,000 |          4.9 |      2.0 |       3.3 |
|  10,000 |         16.1 |      2.9 |       5.3 |
| 100,000 |        135.5 |     15.0 |      27.6 |
| 200,000 |        236.8 |     28.8 |      43.1 |

Here the original is about one and a half times as fast at 200,000 files and about twice as
fast at 10,000 to 30,000. Its hand-written scan spreads cheap `fstatat` calls, relative to an
open directory, over many threads, which Linux rewards far more than macOS does. A profile of
this port shows nearly all of a warm request inside gitoxide's check of tracked files, most of
it the kernel resolving a full path for every `lstat`.

The first request takes 249 ms against the original's 162 ms, and so does any request
right after files were created or deleted. Almost all of that is gitoxide's directory walk,
which runs on one thread. Splitting that walk across threads is the main opportunity left on
Linux.

Not measured: cold disk caches, and repositories above 200,000 files.

## License

GPL-3.0-or-later, the license of the original gitstatus, which this is derived from. See
[LICENSE](LICENSE). gitstatus is copyright 2019 Roman Perepelitsa.
