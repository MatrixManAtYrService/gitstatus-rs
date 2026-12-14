//! Computes the response to a single request.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::remote::Direction;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};

use crate::Res;
use crate::log;
use crate::options::{Limits, Options};
use crate::protocol::Request;
use crate::repo_cache::{RepoCache, StagedCache, StagedCounts, TagCache};
use crate::untracked::{Plan, UntrackedCache};

#[derive(Default, Debug)]
struct IndexStats {
    index_size: usize,
    num_staged: usize,
    num_unstaged: usize,
    num_conflicted: usize,
    num_untracked: usize,
    num_staged_new: usize,
    num_staged_deleted: usize,
    num_unstaged_deleted: usize,
    num_skip_worktree: usize,
    num_assume_unchanged: usize,
}

/// Logs how long each phase of a request took when debug logging is on.
struct Phases {
    last: std::time::Instant,
}

impl Phases {
    fn new() -> Self {
        Phases {
            last: std::time::Instant::now(),
        }
    }

    fn done(&mut self, phase: &str) {
        let now = std::time::Instant::now();
        log!(Debug, "Timing for: {phase}: {:?}", now - self.last);
        self.last = now;
    }
}

/// A remote tracking branch, either the upstream or the push destination.
struct Tracking {
    /// Remote name, or "." if the branch tracks another local branch.
    remote_name: BString,
    /// Branch name on the remote, e.g. "main".
    branch: BString,
    url: BString,
    /// What the tracking ref points to.
    target: Option<ObjectId>,
}

/// Returns the response fields that follow the "1", or `None` if `req.dir` isn't in a repository
/// that has a worktree.
pub fn process(opts: &Options, cache: &mut RepoCache, req: &Request) -> Res<Option<Vec<Vec<u8>>>> {
    let mut phases = Phases::new();
    let Some(entry) = cache.open(&req.dir, req.from_dotgit)? else {
        return Ok(None);
    };
    phases.done("open repository");
    let repo = &entry.repo;
    let lim = &opts.limits;

    let head = repo.head()?;
    // None if and only if the repo is empty (HEAD is unborn).
    let head_id: Option<ObjectId> = head.id().map(gix::Id::detach);
    // The branch HEAD points to, if any. Set for unborn branches, too.
    let head_ref = head.referent_name().map(|name| name.to_owned());
    phases.done("read HEAD");

    let mut out: Vec<Vec<u8>> = Vec::with_capacity(27);
    let num = |n: usize| n.to_string().into_bytes();

    // Repository working directory. Absolute; no trailing slash.
    out.push(entry.workdir.as_os_str().as_bytes().to_vec());
    // Revision. Either hex digits or an empty string for empty repo.
    out.push(
        head_id
            .map(|id| id.to_string().into_bytes())
            .unwrap_or_default(),
    );
    // Local branch name (e.g., "master") or empty string if not on a branch.
    let local_branch: &[u8] = head_ref
        .as_ref()
        .and_then(|name| name.as_bstr().strip_prefix(b"refs/heads/"))
        .unwrap_or_default();
    out.push(local_branch.to_vec());

    // Tracking branches only exist for branches that have commits.
    let branch_ref = head_ref
        .as_ref()
        .filter(|_| head_id.is_some() && !local_branch.is_empty());
    let upstream = branch_ref.and_then(|name| tracking(repo, name.as_ref(), Direction::Fetch));

    out.push(
        upstream
            .as_ref()
            .map(|t| t.branch.to_vec())
            .unwrap_or_default(),
    );
    out.push(
        upstream
            .as_ref()
            .map(|t| t.remote_name.to_vec())
            .unwrap_or_default(),
    );
    out.push(
        upstream
            .as_ref()
            .map(|t| t.url.to_vec())
            .unwrap_or_default(),
    );

    // Repository state, A.K.A. action. For example, "merge".
    out.push(repo_state(repo.git_dir()).into_bytes());
    phases.done("upstream and state");

    // Look for staged, unstaged and untracked. This is where most of the time is spent.
    let stats = if req.diff {
        index_stats(
            opts,
            lim,
            repo,
            &mut entry.staged,
            &mut entry.untracked,
            &entry.workdir,
            head_id,
            &mut phases,
        )?
    } else {
        IndexStats::default()
    };
    out.push(num(stats.index_size));
    out.push(num(stats.num_staged));
    out.push(num(stats.num_unstaged));
    out.push(num(stats.num_conflicted));
    out.push(num(stats.num_untracked));

    let (ahead, behind) = ahead_behind(repo, head_id, upstream.as_ref())?;
    out.push(num(ahead));
    out.push(num(behind));

    out.push(num(num_stashes(repo)));
    phases.done("ahead/behind and stashes");

    // The last tag in lexicographical order that points to HEAD.
    out.push(match head_id {
        Some(id) => tag_for_commit(repo, &mut entry.tags, id)?.into(),
        None => Vec::new(),
    });
    phases.done("tags");

    out.push(num(stats.num_unstaged_deleted));
    out.push(num(stats.num_staged_new));
    out.push(num(stats.num_staged_deleted));

    let push = branch_ref.and_then(|name| tracking(repo, name.as_ref(), Direction::Push));
    out.push(
        push.as_ref()
            .map(|t| t.remote_name.to_vec())
            .unwrap_or_default(),
    );
    out.push(push.as_ref().map(|t| t.url.to_vec()).unwrap_or_default());
    let (ahead, behind) = ahead_behind(repo, head_id, push.as_ref())?;
    out.push(num(ahead));
    out.push(num(behind));

    out.push(num(stats.num_skip_worktree));
    out.push(num(stats.num_assume_unchanged));

    let (encoding, mut summary) = match head_id {
        Some(id) => commit_message(repo, id)?,
        None => Default::default(),
    };
    summary.truncate(lim.max_commit_summary_length);
    out.push(encoding);
    out.push(summary);
    phases.done("push remote and commit message");

    Ok(Some(out))
}

/// Maps `name` through a refspec pattern pair like `refs/heads/*` -> `refs/remotes/origin/*`.
fn map_refspec(src: &[u8], dst: &[u8], name: &[u8]) -> Option<BString> {
    match src.find_byte(b'*') {
        None => (src == name).then(|| dst.into()),
        Some(star) => {
            let (prefix, suffix) = (&src[..star], &src[star + 1..]);
            if name.len() < prefix.len() + suffix.len()
                || !name.starts_with(prefix)
                || !name.ends_with(suffix)
            {
                return None;
            }
            let middle = &name[prefix.len()..name.len() - suffix.len()];
            Some(dst.replace(b"*", middle).into())
        }
    }
}

/// Resolves the remote tracking branch of the local branch `name` (e.g. "refs/heads/main") for
/// `direction`. Returns `None` unless everything is configured and the tracking ref exists.
///
/// This follows the logic of gitstatusd's libgit2 fork rather than git's `@{upstream}` and
/// `@{push}`:
///
/// * The upstream is `branch.<name>.merge` on `branch.<name>.remote`.
/// * The push destination is the branch of the same name on `branch.<name>.pushRemote` or
///   `remote.pushDefault`. If neither is set, there is no push remote; `push.default` and push
///   refspecs aren't consulted.
///
/// In both cases the tracking ref is found by mapping the remote ref through the first matching
/// fetch refspec of the remote.
fn tracking(
    repo: &gix::Repository,
    name: &gix::refs::FullNameRef,
    direction: Direction,
) -> Option<Tracking> {
    let config = repo.config_snapshot();
    let short_name = name.shorten();
    let get = |section: &str, subsection: Option<&BStr>, key: &str| -> Option<BString> {
        config
            .plumbing()
            .string_by(section, subsection, key)
            .filter(|v| !v.is_empty())
    };

    let (remote_name, remote_ref) = match direction {
        Direction::Fetch => (
            get("branch", Some(short_name), "remote")?,
            get("branch", Some(short_name), "merge")?,
        ),
        Direction::Push => (
            get("branch", Some(short_name), "pushRemote")
                .or_else(|| get("remote", None, "pushDefault"))?,
            name.as_bstr().to_owned(),
        ),
    };
    let is_local = remote_name == ".";

    let (tracking_name, url) = if is_local {
        (remote_ref, BString::default())
    } else {
        let remote = repo.try_find_remote(remote_name.as_bstr())?.ok()?;
        let tracking_name = remote.refspecs(Direction::Fetch).iter().find_map(|spec| {
            let spec = spec.to_ref();
            map_refspec(spec.source()?, spec.destination()?, &remote_ref)
        })?;
        // Like libgit2's git_remote_url(), this is always the fetch URL.
        let url = remote
            .url(Direction::Fetch)
            .map(|url| url.to_bstring())
            .unwrap_or_default();
        (tracking_name, url)
    };

    let mut tracking_ref = repo.try_find_reference(tracking_name.as_bstr()).ok()??;
    let target = tracking_ref.peel_to_id().ok().map(gix::Id::detach);

    let branch: &[u8] = if let Some(local) = tracking_name.strip_prefix(b"refs/heads/") {
        local
    } else if let Some(remote_branch) = tracking_name.strip_prefix(b"refs/remotes/") {
        if is_local {
            remote_branch
        } else {
            remote_branch
                .strip_prefix(remote_name.as_slice())
                .and_then(|rest| rest.strip_prefix(b"/"))
                .unwrap_or(remote_branch)
        }
    } else {
        b""
    };

    Some(Tracking {
        remote_name,
        branch: branch.into(),
        url,
        target,
    })
}

/// The number of commits HEAD is ahead of and behind `tracking`.
fn ahead_behind(
    repo: &gix::Repository,
    head: Option<ObjectId>,
    tracking: Option<&Tracking>,
) -> Res<(usize, usize)> {
    let (Some(head), Some(target)) = (head, tracking.and_then(|t| t.target)) else {
        return Ok((0, 0));
    };
    if head == target {
        return Ok((0, 0));
    }
    let counts = repo.ahead_behind_counts(head, target)?;
    Ok((counts.ahead, counts.behind))
}

/// The number of entries in the stash, which is the length of the reflog of refs/stash.
fn num_stashes(repo: &gix::Repository) -> usize {
    let count = || -> Res<usize> {
        let Some(stash) = repo.try_find_reference("refs/stash")? else {
            return Ok(0);
        };
        let mut log = stash.log_iter();
        Ok(log.all()?.map_or(0, Iterator::count))
    };
    count().unwrap_or_else(|err| {
        log!(Warn, "Cannot count stashes: {err}");
        0
    })
}

/// The last tag in lexicographical order that points to `commit`, peeling annotated tags. The
/// same as the last line of `git tag --points-at`.
///
/// Packed tags are indexed once per version of packed-refs. Loose tags, of which there are
/// usually few, are resolved every time.
fn tag_for_commit(repo: &gix::Repository, cache: &mut TagCache, commit: ObjectId) -> Res<BString> {
    let packed = repo.refs.cached_packed_buffer()?;
    let unchanged = match (&cache.packed, &packed) {
        (Some(old), Some(new)) => std::sync::Arc::ptr_eq(old, new),
        (None, None) => true,
        _ => false,
    };
    if !unchanged {
        cache.by_target.clear();
        if let Some(packed) = &packed {
            for tag in packed.iter_prefixed("refs/tags/".into())? {
                let Ok(tag) = tag else { continue };
                if let Some(name) = tag.name.as_bstr().strip_prefix(b"refs/tags/") {
                    cache
                        .by_target
                        .entry(tag.object())
                        .or_default()
                        .push(name.into());
                }
            }
        }
        cache.packed = packed;
    }

    let mut best = BString::default();
    // Loose tags take precedence over packed tags of the same name.
    let mut loose_names: Vec<BString> = Vec::new();
    let prefix: &gix::path::RelativePath = "refs/tags/".try_into()?;
    for tag in repo.refs.loose_iter_prefixed(prefix)? {
        let Ok(tag) = tag else { continue };
        let Some(name) = tag
            .name
            .as_bstr()
            .strip_prefix(b"refs/tags/")
            .map(BString::from)
        else {
            continue;
        };
        if name > best {
            let peeled = repo
                .try_find_reference(tag.name.as_ref())
                .ok()
                .flatten()
                .and_then(|mut tag| tag.peel_to_id().ok().map(gix::Id::detach));
            if peeled == Some(commit) {
                best = name.clone();
            }
        }
        loose_names.push(name);
    }
    if let Some(names) = cache.by_target.get(&commit) {
        for name in names {
            if *name > best && !loose_names.contains(name) {
                best = name.clone();
            }
        }
    }
    Ok(best)
}

/// Returns the encoding of the commit message (empty means UTF-8) and its first paragraph as one
/// line.
fn commit_message(repo: &gix::Repository, id: ObjectId) -> Res<(Vec<u8>, Vec<u8>)> {
    let commit = repo.find_commit(id)?;
    let decoded = commit.decode()?;
    let encoding = decoded.encoding.map(|e| e.to_vec()).unwrap_or_default();
    Ok((encoding, summarize(decoded.message)))
}

/// The first paragraph of `msg` on a single line, computed like libgit2's `git_commit_summary`.
fn summarize(msg: &[u8]) -> Vec<u8> {
    fn is_space(c: u8) -> bool {
        matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
    }
    let start = msg.iter().position(|c| *c != b'\n').unwrap_or(msg.len());
    let msg = &msg[start..];

    let mut summary = Vec::new();
    // Start of the whitespace run we are in, and whether it contains a newline.
    let mut space: Option<(usize, bool)> = None;
    for (i, &c) in msg.iter().enumerate() {
        if c == b'\n' {
            // Stop at the end of the first paragraph: at the end of the message, or when the
            // next line is blank.
            let rest = &msg[i + 1..];
            let next = rest.iter().position(|c| !is_space(*c) || *c == b'\n');
            if next.is_none_or(|n| rest[n] == b'\n') {
                break;
            }
        }
        if is_space(c) {
            let run = space.get_or_insert((i, false));
            run.1 |= c == b'\n';
        } else {
            if let Some((begin, has_newline)) = space.take() {
                if has_newline {
                    summary.push(b' ');
                } else {
                    summary.extend_from_slice(&msg[begin..i]);
                }
            }
            summary.push(c);
        }
    }
    summary
}

/// The operation in progress, named like gitstatusd (which mostly follows zsh's vcs_info),
/// followed by " <step>/<total>" during a rebase.
fn repo_state(git_dir: &Path) -> String {
    let is_file = |name: &str| git_dir.join(name).is_file();
    let is_dir = |name: &str| git_dir.join(name).is_dir();
    let first_word = |name: &str| -> String {
        std::fs::read(git_dir.join(name))
            .ok()
            .and_then(|content| {
                let word = content
                    .split(u8::is_ascii_whitespace)
                    .find(|w| !w.is_empty())?;
                Some(String::from_utf8_lossy(word).into_owned())
            })
            .unwrap_or_default()
    };

    let state = if is_file("rebase-merge/interactive") {
        "rebase-i"
    } else if is_dir("rebase-merge") {
        "rebase-m"
    } else if is_file("rebase-apply/rebasing") {
        "rebase"
    } else if is_file("rebase-apply/applying") {
        "am"
    } else if is_dir("rebase-apply") {
        "am/rebase"
    } else if is_file("MERGE_HEAD") {
        "merge"
    } else if is_file("REVERT_HEAD") {
        if is_file("sequencer/todo") {
            "revert-seq"
        } else {
            "revert"
        }
    } else if is_file("CHERRY_PICK_HEAD") {
        if is_file("sequencer/todo") {
            "cherry-seq"
        } else {
            "cherry"
        }
    } else if is_file("BISECT_LOG") {
        "bisect"
    } else {
        ""
    };

    let (next, last) = if is_dir("rebase-merge") {
        (
            first_word("rebase-merge/msgnum"),
            first_word("rebase-merge/end"),
        )
    } else if is_dir("rebase-apply") {
        (
            first_word("rebase-apply/next"),
            first_word("rebase-apply/last"),
        )
    } else {
        Default::default()
    };

    if next.is_empty() || last.is_empty() {
        state.to_owned()
    } else {
        format!("{state} {next}/{last}")
    }
}

#[allow(clippy::too_many_arguments)]
fn index_stats(
    opts: &Options,
    lim: &Limits,
    repo: &gix::Repository,
    staged_cache: &mut Option<StagedCache>,
    untracked_cache: &mut UntrackedCache,
    workdir: &Path,
    head: Option<ObjectId>,
    phases: &mut Phases,
) -> Res<IndexStats> {
    let mut lim = lim.clone();
    {
        let config = repo.config_snapshot();
        let off = |key: &str| {
            let off = config.boolean(key) == Some(false);
            if off {
                log!(Info, "Honoring git config option: {key} = false");
            }
            off
        };
        if !lim.ignore_status_show_untracked_files && off("status.showUntrackedFiles") {
            lim.max_num_untracked = 0;
        }
        if !lim.ignore_bash_show_untracked_files && off("bash.showUntrackedFiles") {
            lim.max_num_untracked = 0;
        }
        if !lim.ignore_bash_show_dirty_state && off("bash.showDirtyState") {
            lim.max_num_staged = 0;
            lim.max_num_unstaged = 0;
            lim.max_num_conflicted = 0;
        }
    }

    let index = repo.index_or_empty()?;
    let index_size = index.entries().len();
    phases.done("read index");

    let staged = if lim.max_num_staged == 0 && lim.max_num_conflicted == 0 {
        *staged_cache = None;
        StagedCounts::default()
    } else {
        match staged_cache {
            Some(cache)
                if Some(cache.head) == head && std::sync::Arc::ptr_eq(&cache.index, &index) =>
            {
                log!(
                    Info,
                    "Index and HEAD unchanged; staged = {}",
                    cache.counts.staged
                );
                cache.counts
            }
            _ => {
                let counts = staged_counts(repo, &index, head)?;
                *staged_cache = head.map(|head| StagedCache {
                    head,
                    index: index.clone(),
                    counts,
                });
                counts
            }
        }
    };

    phases.done("staged scan");

    // The tracked and the untracked side don't depend on each other, so they run side by side:
    // comparing tracked files with the index here, everything about untracked files on another
    // thread.
    let mut unstaged = 0usize;
    let mut unstaged_deleted = 0usize;
    let mut untracked = 0usize;
    if index_size <= lim.dirty_max_index_size
        && (lim.max_num_unstaged > 0 || lim.max_num_untracked > 0)
    {
        // Taken before anything is looked at, as the untracked cache requires.
        let now = std::time::SystemTime::now();
        let (tracked, untracked_count) = std::thread::scope(|scope| {
            let untracked_job = (lim.max_num_untracked > 0).then(|| {
                let repo = repo.clone();
                let (lim, index) = (&lim, &index);
                let cache = &mut *untracked_cache;
                scope.spawn(move || count_untracked(&repo, cache, workdir, index, lim, now))
            });
            let tracked = if lim.max_num_unstaged > 0 {
                tracked_scan(opts, &lim, repo, &index)
            } else {
                Ok((0, 0))
            };
            let untracked = match untracked_job {
                Some(job) => job
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                None => Ok(0),
            };
            (tracked, untracked)
        });
        (unstaged, unstaged_deleted) = tracked?;
        untracked = untracked_count?;
    }

    phases.done("dirty scan");

    let num_staged = staged.staged.min(lim.max_num_staged);
    let num_unstaged = unstaged.min(lim.max_num_unstaged);
    Ok(IndexStats {
        index_size,
        num_staged,
        num_unstaged,
        num_conflicted: staged.conflicted.min(lim.max_num_conflicted),
        num_untracked: untracked.min(lim.max_num_untracked),
        num_staged_new: staged.staged_new.min(num_staged),
        num_staged_deleted: staged.staged_deleted.min(num_staged),
        num_unstaged_deleted: unstaged_deleted.min(num_unstaged),
        num_skip_worktree: staged.skip_worktree,
        num_assume_unchanged: staged.assume_unchanged,
    })
}

/// The number of untracked files, from the cache if nothing changed and by listing the worktree
/// otherwise. Listing stops once `lim.max_num_untracked` is reached.
fn count_untracked(
    repo: &gix::Repository,
    cache: &mut UntrackedCache,
    workdir: &Path,
    index: &gix::worktree::Index,
    lim: &Limits,
    now: std::time::SystemTime,
) -> Res<usize> {
    let use_cache = repo.config_snapshot().boolean("core.untrackedCache") != Some(false);
    let plan = if use_cache {
        cache.plan(repo, workdir, index, lim.recurse_untracked_dirs, now)
    } else {
        Plan::Walk { refresh: false }
    };
    let refresh = match plan {
        Plan::Reuse(untracked) => return Ok(untracked),
        Plan::Walk { refresh } => refresh,
    };
    let untracked = if refresh {
        // Listing the directories for the cache overlaps with looking for untracked files.
        let cache_repo = repo.clone();
        let cache = &mut *cache;
        std::thread::scope(|scope| {
            scope.spawn(move || cache.refresh(&cache_repo, workdir, index, now));
            walk_untracked(repo, index, lim)
        })?
    } else {
        walk_untracked(repo, index, lim)?
    };
    if use_cache {
        cache.store(index, lim.recurse_untracked_dirs, untracked);
    }
    Ok(untracked)
}

/// Lists the worktree and counts what `git status` would show as untracked.
fn walk_untracked(repo: &gix::Repository, index: &gix::index::State, lim: &Limits) -> Res<usize> {
    use gix::dir::walk::EmissionMode;
    use std::ops::ControlFlow;

    struct Count {
        untracked: usize,
        max: usize,
    }
    impl gix::dir::walk::Delegate for Count {
        fn emit(
            &mut self,
            entry: gix::dir::EntryRef<'_>,
            _collapsed_directory_status: Option<gix::dir::entry::Status>,
        ) -> gix::dir::walk::Action {
            // Sockets and the like can't be tracked, so they aren't untracked either.
            if matches!(entry.status, gix::dir::entry::Status::Untracked)
                && entry.disk_kind != Some(gix::dir::entry::Kind::Untrackable)
            {
                if self.untracked == 0 {
                    log!(Info, "Found untracked file: {:?}", entry.rela_path);
                }
                self.untracked += 1;
            }
            if self.untracked >= self.max {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }

    // Set explicitly because the defaults depend on status.showUntrackedFiles, which the caller
    // has dealt with.
    let options = repo
        .dirwalk_options()?
        .emit_untracked(if lim.recurse_untracked_dirs {
            EmissionMode::Matching
        } else {
            EmissionMode::CollapseDirectory
        });
    let mut count = Count {
        untracked: 0,
        max: lim.max_num_untracked,
    };
    let never = std::sync::atomic::AtomicBool::new(false);
    repo.dirwalk(index, None::<&BStr>, &never, options, &mut count)?;
    Ok(count.untracked)
}

/// The number of threads at which checking tracked files is fastest, where that is known to be
/// fewer than as many as possible.
///
/// On Apple silicon it is the number of performance cores: measured on an M3 Pro (5 performance
/// and 6 efficiency cores), a scan of 200,000 files took 115 ms on 3 threads, 80 ms on 5 and
/// 100 ms on 6, and got slower from there. The original behaves the same way.
fn preferred_scan_threads() -> Option<usize> {
    #[cfg(target_os = "macos")]
    {
        static CORES: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        *CORES.get_or_init(|| {
            let mut cores: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>();
            let ok = unsafe {
                libc::sysctlbyname(
                    c"hw.perflevel0.physicalcpu".as_ptr(),
                    (&raw mut cores).cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            } == 0;
            (ok && cores > 0).then_some(cores as usize)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The value of `GITSTATUS_RS_SCAN_THREADS`, if it is a positive number.
fn scan_threads_override() -> Option<usize> {
    static OVERRIDE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("GITSTATUS_RS_SCAN_THREADS")
            .ok()?
            .parse()
            .ok()
            .filter(|n| *n > 0)
    })
}

/// Compares tracked files with the index. Returns the number of unstaged changes and how many of
/// them are deletions. Stops once `lim.max_num_unstaged` is reached.
fn tracked_scan(
    opts: &Options,
    lim: &Limits,
    repo: &gix::Repository,
    index: &gix::worktree::Index,
) -> Res<(usize, usize)> {
    use gix::status::Submodule;

    let mut unstaged = 0usize;
    let mut unstaged_deleted = 0usize;
    let num_threads = opts.num_threads;
    let iter = repo
        .status(gix::progress::Discard)?
        .index(gix::worktree::IndexPersistedOrInMemory::Persisted(
            index.clone(),
        ))
        .index_worktree_rewrites(None)
        // Like gitstatusd, only consider a submodule modified if its HEAD moved.
        .index_worktree_submodules(Submodule::Given {
            ignore: gix::submodule::config::Ignore::Dirty,
            check_dirty: true,
        })
        .index_worktree_options_mut(|o| {
            o.dirwalk_options = None;
            o.sorting = None;
            // --num-threads is an upper bound: the platform's sweet spot can be lower.
            // GITSTATUS_RS_SCAN_THREADS sets the number exactly, for experiments.
            o.thread_limit = Some(match (scan_threads_override(), o.thread_limit) {
                (Some(exact), _) => exact,
                (None, Some(n)) if n > 0 => preferred_scan_threads().unwrap_or(n).min(num_threads),
                (None, _) => preferred_scan_threads()
                    .unwrap_or(num_threads)
                    .min(num_threads),
            });
        })
        .into_index_worktree_iter(Vec::new())?;

    // Looked up only if a submodule turns out to be modified.
    let mut ignored_submodules: Option<IgnoredSubmodules> = None;
    for item in iter {
        match item? {
            Item::Modification {
                status, rela_path, ..
            } => match status {
                EntryStatus::Conflict { .. } | EntryStatus::NeedsUpdate(_) => continue,
                EntryStatus::Change(change) => {
                    if matches!(change, Change::SubmoduleModification(_))
                        && ignored_submodules
                            .get_or_insert_with(|| ignored_submodules_of(repo))
                            .matches(rela_path.as_ref())
                    {
                        continue;
                    }
                    if matches!(change, Change::Removed) {
                        unstaged_deleted += 1;
                    }
                    if unstaged == 0 {
                        log!(Info, "Found unstaged file: {rela_path:?}");
                    }
                    unstaged += 1;
                }
                EntryStatus::IntentToAdd => unstaged += 1,
            },
            // There is no directory walk and no rename tracking in this scan.
            Item::DirectoryContents { .. } | Item::Rewrite { .. } => {}
        }
        // Dropping the iterator stops the scan.
        if unstaged >= lim.max_num_unstaged {
            break;
        }
    }
    Ok((unstaged, unstaged_deleted))
}

/// The submodules whose changes `git status` doesn't show.
enum IgnoredSubmodules {
    /// `diff.ignoreSubmodules = all`
    All,
    /// Those with `ignore = all` in .gitmodules or `submodule.<name>.ignore = all` in the
    /// configuration, by path.
    Paths(Vec<BString>),
}

impl IgnoredSubmodules {
    fn matches(&self, path: &BStr) -> bool {
        match self {
            IgnoredSubmodules::All => true,
            IgnoredSubmodules::Paths(paths) => paths.iter().any(|p| p == path),
        }
    }
}

fn ignored_submodules_of(repo: &gix::Repository) -> IgnoredSubmodules {
    use gix::submodule::config::Ignore;
    let ignore_all = repo
        .config_snapshot()
        .string("diff.ignoreSubmodules")
        .is_some_and(|value| value.as_slice() == b"all");
    if ignore_all {
        return IgnoredSubmodules::All;
    }
    let paths = repo
        .submodules()
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .filter(|submodule| matches!(submodule.ignore(), Ok(Some(Ignore::All))))
        .filter_map(|submodule| submodule.path().ok())
        .collect();
    IgnoredSubmodules::Paths(paths)
}

/// Compares the tree `tree_id` with `index` using gitoxide, which reads the whole tree. Used for
/// sparse indices, which the fast path doesn't understand.
fn staged_changes_slow(
    repo: &gix::Repository,
    tree_id: ObjectId,
    index: &gix::index::State,
) -> Res<crate::staged::Changes> {
    let mut changes = crate::staged::Changes::default();
    repo.tree_index_status(
        &tree_id,
        index,
        None,
        gix::status::tree_index::TrackRenames::Disabled,
        |change, _, _| {
            use gix::diff::index::ChangeRef;
            match change {
                ChangeRef::Addition { .. } => changes.new += 1,
                ChangeRef::Deletion { .. } => changes.deleted += 1,
                ChangeRef::Modification { .. } | ChangeRef::Rewrite { .. } => {}
            }
            changes.staged += 1;
            Ok(std::ops::ControlFlow::Continue(()))
        },
    )?;
    Ok(changes)
}

/// Counts what is staged, conflicted and flagged in `index` relative to the commit `head`.
///
/// This always counts everything rather than stopping at the configured limits: the result is
/// cached until HEAD or the index change, and complete counts keep the numbers of new and
/// deleted files meaningful when the number of staged changes is capped.
fn staged_counts(
    repo: &gix::Repository,
    index: &gix::index::State,
    head: Option<ObjectId>,
) -> Res<StagedCounts> {
    use gix::index::entry::{Flags, Stage};

    let mut counts = StagedCounts::default();
    let mut intent_to_add = 0usize;
    let mut last_conflict: Option<&BStr> = None;
    for entry in index.entries() {
        if entry.flags.contains(Flags::SKIP_WORKTREE) {
            counts.skip_worktree += 1;
        }
        if entry.flags.contains(Flags::ASSUME_VALID) {
            counts.assume_unchanged += 1;
        }
        if entry.flags.contains(Flags::INTENT_TO_ADD) {
            intent_to_add += 1;
        }
        if entry.stage() != Stage::Unconflicted {
            let path = entry.path(index);
            if last_conflict != Some(path) {
                counts.conflicted += 1;
                last_conflict = Some(path);
            }
        }
    }

    let Some(head) = head else {
        // Everything in the index of an empty repo is new.
        counts.staged = index.entries().len() - intent_to_add;
        counts.staged_new = counts.staged;
        return Ok(counts);
    };
    let tree_id = repo.find_commit(head)?.tree_id()?.detach();
    let changes = if index.is_sparse() {
        staged_changes_slow(repo, tree_id, index)?
    } else {
        let changes = crate::staged::changes(repo, tree_id, index)?;
        // Debug builds, which is what the tests run, check the fast path against gitoxide.
        #[cfg(debug_assertions)]
        {
            let expected = staged_changes_slow(repo, tree_id, index)?;
            assert_eq!(
                changes, expected,
                "staged changes differ from gitoxide's tree/index diff"
            );
        }
        changes
    };
    counts.staged = changes.staged;
    counts.staged_new = changes.new;
    counts.staged_deleted = changes.deleted;
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::summarize;

    #[test]
    fn summary_matches_libgit2() {
        let s = |m: &str| String::from_utf8(summarize(m.as_bytes())).unwrap();
        assert_eq!(s("one line"), "one line");
        assert_eq!(s("one line\n"), "one line");
        assert_eq!(s("\n\nleading newlines\n\nbody"), "leading newlines");
        assert_eq!(s("wrapped\nsubject\n\nbody"), "wrapped subject");
        assert_eq!(s("inner  spaces\tkept"), "inner  spaces\tkept");
        assert_eq!(s("trailing space  \n\nbody"), "trailing space");
        assert_eq!(
            s("blank line with spaces\n  \nbody"),
            "blank line with spaces"
        );
        assert_eq!(s("a \n b\n\nc"), "a b");
        assert_eq!(s(""), "");
    }
}
