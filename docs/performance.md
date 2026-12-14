# Performance

How fast gitstatus-rs is, why, and how that was measured. The short version is in the
[README](../README.md).

All times are milliseconds for one status request to a daemon that is already running and has
seen the repository before ("warm"), unless stated otherwise.

**macOS** (Apple M3 Pro): this port is the fastest of the three, for a reason explained
[below](#why-the-two-platforms-look-so-different).

![Milliseconds per status request against repository size on macOS, for git status, the original gitstatusd and this port](../bench/scaling.svg)

**Linux** (x86_64, Threadripper 2950X): the original is ahead, and both are far ahead of
`git status`. Note the different scale.

![Milliseconds per status request against repository size on Linux, for git status, the original gitstatusd and this port](../bench/scaling-linux.svg)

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

## Measurements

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
macOS chart above (`bench/scale.py` produces the numbers, `bench/render_chart.py` the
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

The same synthetic benchmark on Linux, which is the Linux chart above (Threadripper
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

## How it stays fast

A request has a few potentially expensive parts. Where possible each is skipped when its inputs
haven't changed. Tracked and untracked files are handled on separate threads at the same time.

* **Staged changes** ([`src/staged.rs`](../src/staged.rs)). The index stores the tree hash of every directory. Where
  that hash equals HEAD's tree, the directory is skipped unread, so a clean index costs one hash
  comparison and `git add` costs only the directories on the way to the added files. The result
  is kept until HEAD or the index change.
* **Untracked files** ([`src/untracked.rs`](../src/untracked.rs)). Listing every directory is the slowest part of a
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
