//! Remembers the number of untracked files between requests so that the worktree doesn't have to
//! be listed again while nothing that could change the answer has changed.
//!
//! Which files are untracked depends on three things only: the names in every directory that
//! isn't ignored, the index, and the ignore rules. Adding, removing or renaming an entry updates
//! the mtime of the directory it is in, so if
//!
//! * no such directory has a new mtime,
//! * the index is the one the files were counted against, and
//! * no file with ignore rules has changed,
//!
//! then the previous count still holds. Checking that takes one `stat` per directory instead of
//! listing all of them, which is where most of the time of a request used to go in large
//! repositories. This is the idea behind git's untracked cache and the original gitstatusd's
//! directory mtime checks.
//!
//! A directory whose mtime is very recent could change again without its mtime moving on
//! filesystems with coarse timestamps. Such directories aren't trusted until their mtime is
//! older than [`RACY_WINDOW`], so for that long after a change every request lists the worktree.
//!
//! The cache assumes that the filesystem updates directory mtimes. Set `core.untrackedCache` to
//! `false` in a repository where that doesn't hold.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gix::bstr::{BString, ByteSlice};

use crate::Res;
use crate::log;

/// Covers the coarsest timestamps in use (2 seconds on FAT). Debug builds, which the tests run,
/// use a short window so that tests don't have to sleep for long.
const RACY_WINDOW: Duration = if cfg!(debug_assertions) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(2)
};

/// Identity of a file with ignore rules; `None` if it doesn't exist.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn dir_mtime(path: &Path) -> Option<SystemTime> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return None;
    }
    meta.modified().ok()
}

fn is_racy(mtime: Option<SystemTime>, now: SystemTime) -> bool {
    mtime.is_none_or(|mtime| mtime + RACY_WINDOW > now)
}

/// A directory of the worktree that isn't ignored.
struct Dir {
    name: OsString,
    /// `None` if it couldn't be found the last time we looked.
    mtime: Option<SystemTime>,
    /// The mtime was too recent to be trusted when it was recorded.
    racy: bool,
    /// The list of subdirectories is out of date.
    stale: bool,
    /// Never listed so far.
    fresh: bool,
    /// Another repository, e.g. a submodule. Whatever happens inside doesn't matter here.
    nested_repo: bool,
    gitignore: Stamp,
    subdirs: Vec<Dir>,
}

impl Dir {
    fn new(name: OsString, path: &Path, now: SystemTime) -> Dir {
        let mtime = dir_mtime(path);
        Dir {
            name,
            mtime,
            racy: is_racy(mtime, now),
            stale: true,
            fresh: true,
            nested_repo: false,
            gitignore: None,
            subdirs: Vec::new(),
        }
    }

    /// Looks for directories that changed since they were listed and marks them stale. Returns
    /// `None` if a .gitignore changed, which can affect any directory below it.
    fn check(&mut self, path: &mut PathBuf, now: SystemTime) -> Option<bool> {
        let mtime = dir_mtime(path);
        let mut changed = self.stale || self.racy || mtime != self.mtime;
        if changed {
            self.stale = true;
            self.mtime = mtime;
            self.racy = is_racy(mtime, now);
        }
        if self.gitignore.is_some() && stamp(&path.join(".gitignore")) != self.gitignore {
            return None;
        }
        for dir in &mut self.subdirs {
            path.push(&dir.name);
            let dir_changed = dir.check(path, now);
            path.pop();
            changed |= dir_changed?;
        }
        Some(changed)
    }

    /// Lists stale directories again. `rela` is the path relative to the worktree with a
    /// trailing slash, or empty for the worktree itself. Returns false if ignore rules changed
    /// in a way that invalidates everything.
    fn refresh(
        &mut self,
        path: &mut PathBuf,
        rela: &mut BString,
        excludes: &mut gix::AttributeStack<'_>,
        now: SystemTime,
    ) -> bool {
        if self.stale {
            let is_root = rela.is_empty();
            let mut names: Vec<OsString> = Vec::new();
            let mut has_gitignore = false;
            let mut has_dot_git = false;
            for entry in std::fs::read_dir(&*path).into_iter().flatten().flatten() {
                let name = entry.file_name();
                if name == ".git" {
                    has_dot_git = true;
                } else if name == ".gitignore" {
                    has_gitignore = true;
                } else if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    names.push(name);
                }
            }

            let gitignore = if has_gitignore {
                stamp(&path.join(".gitignore"))
            } else {
                None
            };
            if gitignore != self.gitignore && !self.fresh {
                return false;
            }
            self.gitignore = gitignore;

            self.nested_repo = has_dot_git && !is_root;
            if self.nested_repo {
                names.clear();
            }
            self.subdirs.retain(|dir| names.contains(&dir.name));
            for name in names {
                if self.subdirs.iter().any(|dir| dir.name == name) {
                    continue;
                }
                let len = rela.len();
                rela.extend_from_slice(name.as_bytes());
                let excluded = excludes
                    .at_entry(rela.as_bstr(), Some(gix::index::entry::Mode::DIR))
                    .is_ok_and(|platform| platform.is_excluded());
                rela.truncate(len);
                if !excluded {
                    path.push(&name);
                    self.subdirs.push(Dir::new(name, path, now));
                    path.pop();
                }
            }
            self.stale = false;
            self.fresh = false;
        }

        for dir in &mut self.subdirs {
            let len = rela.len();
            rela.extend_from_slice(dir.name.as_bytes());
            rela.push(b'/');
            path.push(&dir.name);
            let ok = dir.refresh(path, rela, excludes, now);
            path.pop();
            rela.truncate(len);
            if !ok {
                return false;
            }
        }
        true
    }
}

struct Counted {
    index: gix::worktree::Index,
    recurse_untracked_dirs: bool,
    untracked: usize,
}

/// What to do about untracked files in this request.
pub enum Plan {
    /// Nothing changed. This is the number of untracked files.
    Reuse(usize),
    /// List the worktree. If `refresh` is set, call [`UntrackedCache::refresh`] as well; this
    /// can be done while the worktree is being listed.
    Walk { refresh: bool },
}

#[derive(Default)]
pub struct UntrackedCache {
    root: Option<Dir>,
    /// Files with ignore rules that apply to the whole repository.
    globals: Vec<(PathBuf, Stamp)>,
    counted: Option<Counted>,
}

fn global_ignore_files(repo: &gix::Repository) -> Vec<PathBuf> {
    let mut files = vec![repo.common_dir().join("info/exclude")];
    let configured = repo
        .config_snapshot()
        .trusted_path("core.excludesFile")
        .ok()
        .flatten();
    let default = || {
        let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty());
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        xdg.map(PathBuf::from)
            .or_else(|| home.map(|home| PathBuf::from(home).join(".config")))
            .map(|config| config.join("git/ignore"))
    };
    files.extend(configured.or_else(default));
    files
}

impl UntrackedCache {
    /// Decides whether the worktree has to be listed. `now` must have been taken before
    /// anything else was done for this request.
    pub fn plan(
        &mut self,
        repo: &gix::Repository,
        workdir: &Path,
        index: &gix::worktree::Index,
        recurse_untracked_dirs: bool,
        now: SystemTime,
    ) -> Plan {
        let globals: Vec<(PathBuf, Stamp)> = global_ignore_files(repo)
            .into_iter()
            .map(|path| {
                let stamp = stamp(&path);
                (path, stamp)
            })
            .collect();
        if globals != self.globals {
            self.globals = globals;
            self.root = None;
        }

        let changed = match &mut self.root {
            Some(root) => root.check(&mut workdir.to_owned(), now),
            None => None,
        };
        let Some(changed) = changed else {
            // First time, or ignore rules changed: start over.
            self.root = Some(Dir::new(OsString::new(), workdir, now));
            self.counted = None;
            return Plan::Walk { refresh: true };
        };
        if changed {
            return Plan::Walk { refresh: true };
        }
        match &self.counted {
            Some(counted)
                if counted.recurse_untracked_dirs == recurse_untracked_dirs
                    && std::sync::Arc::ptr_eq(&counted.index, index) =>
            {
                log!(
                    Info,
                    "No directory changed; untracked = {}",
                    counted.untracked
                );
                Plan::Reuse(counted.untracked)
            }
            _ => Plan::Walk { refresh: false },
        }
    }

    /// Brings the list of directories up to date after [`Plan::Walk`] asked for it. `now` is the
    /// time that was passed to [`Self::plan`]. `repo` may be a clone of the repository that is
    /// being scanned on another thread.
    pub fn refresh(
        &mut self,
        repo: &gix::Repository,
        workdir: &Path,
        index: &gix::index::State,
        now: SystemTime,
    ) {
        let Some(root) = &mut self.root else { return };
        let ok = (|| -> Res<bool> {
            let mut excludes = repo.excludes(
                index,
                None,
                gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
            )?;
            Ok(root.refresh(
                &mut workdir.to_owned(),
                &mut BString::default(),
                &mut excludes,
                now,
            ))
        })();
        if !matches!(ok, Ok(true)) {
            if let Err(err) = ok {
                log!(
                    Warn,
                    "Cannot list directories for the untracked cache: {err}"
                );
            }
            self.root = None;
            self.counted = None;
        }
    }

    /// Records the result of listing the worktree in this request.
    pub fn store(
        &mut self,
        index: &gix::worktree::Index,
        recurse_untracked_dirs: bool,
        untracked: usize,
    ) {
        self.counted = self.root.as_ref().map(|_| Counted {
            index: index.clone(),
            recurse_untracked_dirs,
            untracked,
        });
    }

    pub fn clear(&mut self) {
        *self = UntrackedCache::default();
    }
}
