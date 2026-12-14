//! Keeps repositories open between requests so that the index, packed refs and object
//! database handles don't have to be loaded again for every prompt.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gix::ObjectId;

use crate::Res;
use crate::log;

/// Results of the HEAD-vs-index comparison, reusable for as long as neither side changes.
pub struct StagedCache {
    pub head: ObjectId,
    pub index: gix::worktree::Index,
    pub counts: StagedCounts,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct StagedCounts {
    pub staged: usize,
    pub staged_new: usize,
    pub staged_deleted: usize,
    pub conflicted: usize,
    pub skip_worktree: usize,
    pub assume_unchanged: usize,
}

/// Tags from packed-refs by the commit they point to, valid for one snapshot of that file.
#[derive(Default)]
pub struct TagCache {
    pub packed: Option<gix::refs::file::packed::SharedBufferSnapshot>,
    /// Tag names without the "refs/tags/" prefix by fully peeled target.
    pub by_target: HashMap<ObjectId, Vec<gix::bstr::BString>>,
}

/// Identity of a config file on disk; `None` if it doesn't exist.
type Stamp = Option<(SystemTime, u64)>;

pub struct Entry {
    pub repo: gix::Repository,
    /// Canonical path of the worktree without a trailing slash.
    pub workdir: PathBuf,
    pub staged: Option<StagedCache>,
    pub tags: TagCache,
    pub untracked: crate::untracked::UntrackedCache,
    last_used: Instant,
    config_files: Vec<PathBuf>,
    config_stamps: Vec<Stamp>,
}

#[derive(Default)]
pub struct RepoCache {
    /// Keyed by canonical git dir.
    entries: HashMap<PathBuf, Entry>,
}

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The configuration files whose modification should make us re-read the configuration.
fn config_files(repo: &gix::Repository) -> Vec<PathBuf> {
    let mut files = vec![repo.git_dir().join("config")];
    if repo.common_dir() != repo.git_dir() {
        files.push(repo.common_dir().join("config"));
    }
    files.push(repo.git_dir().join("config.worktree"));
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        files.push(home.join(".gitconfig"));
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|x| !x.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        files.push(xdg.join("git/config"));
    }
    files
}

fn open_options() -> gix::open::Options {
    // Compare timestamps with nanosecond precision when deciding whether a file could have been
    // modified without its size or mtime changing ("racy git"). Without this, every file that was
    // written in the same second as the index, which is all of them after a clone or checkout,
    // has to be read and hashed on every request until something rewrites the index. The
    // original gitstatusd does the same through libgit2.
    //
    // The index is read again whenever it changes, which is after every `git add`, commit or
    // checkout. Don't verify its checksum, which means hashing the whole file, and decode it on
    // several threads when it was written in a way that allows it. The original gitstatusd skips
    // the checksum as well.
    gix::open::Options::default().config_overrides([
        "gitoxide.core.useNsec=true",
        "index.skipHash=true",
        "index.threads=true",
    ])
}

impl RepoCache {
    /// Finds the repository that `dir` belongs to without opening it. Returns its canonical git
    /// dir and the directory to open it from.
    fn find(dir: &Path, from_dotgit: bool) -> Option<(PathBuf, PathBuf)> {
        let (git_dir, open_from) = if from_dotgit {
            gix::discover::is_git(dir).ok()?;
            (dir.to_owned(), dir.to_owned())
        } else {
            let (path, _trust) = gix::discover::upwards(dir).ok()?;
            let (git_dir, workdir) = path.into_repository_and_work_tree_directories();
            let open_from = workdir.unwrap_or_else(|| git_dir.clone());
            (git_dir, open_from)
        };
        Some((std::fs::canonicalize(git_dir).ok()?, open_from))
    }

    /// Returns the repository that `dir` belongs to, or `None` if there isn't one that has a
    /// worktree.
    pub fn open(&mut self, dir: &Path, from_dotgit: bool) -> Res<Option<&mut Entry>> {
        if !dir.is_absolute() {
            return Ok(None);
        }
        let Some((git_dir, open_from)) = Self::find(dir, from_dotgit) else {
            // The repository may have been deleted. Forget what we know about it.
            if from_dotgit {
                self.erase(dir);
            } else {
                for ancestor in dir.ancestors() {
                    self.erase(&ancestor.join(".git"));
                }
            }
            return Ok(None);
        };

        if !self.entries.contains_key(&git_dir) {
            log!(Info, "Initializing new repository: {git_dir:?}");
            let repo = gix::open_opts(open_from, open_options())?;
            let Some(workdir) = repo.workdir() else {
                return Ok(None);
            };
            let workdir = std::fs::canonicalize(workdir)?;
            let config_files = config_files(&repo);
            let config_stamps = config_files.iter().map(|p| stamp(p)).collect();
            self.entries.insert(
                git_dir.clone(),
                Entry {
                    repo,
                    workdir,
                    staged: None,
                    tags: TagCache::default(),
                    untracked: Default::default(),
                    last_used: Instant::now(),
                    config_files,
                    config_stamps,
                },
            );
        }

        let entry = self.entries.get_mut(&git_dir).expect("just inserted");
        entry.last_used = Instant::now();
        let stamps: Vec<Stamp> = entry.config_files.iter().map(|p| stamp(p)).collect();
        if stamps != entry.config_stamps {
            log!(
                Info,
                "Configuration changed; reloading repository: {git_dir:?}"
            );
            entry.repo.reload()?;
            entry.staged = None;
            entry.tags = TagCache::default();
            entry.untracked.clear();
            entry.config_files = config_files(&entry.repo);
            entry.config_stamps = entry.config_files.iter().map(|p| stamp(p)).collect();
        }
        Ok(Some(entry))
    }

    /// Closes repositories that haven't been used for longer than `ttl`.
    pub fn free(&mut self, ttl: Duration) {
        self.entries.retain(|git_dir, entry| {
            let keep = entry.last_used.elapsed() <= ttl;
            if !keep {
                log!(Info, "Closing repository: {git_dir:?}");
            }
            keep
        });
    }

    fn erase(&mut self, git_dir: &Path) {
        if self.entries.remove(git_dir).is_some() {
            log!(Info, "Closing repository: {git_dir:?}");
        }
    }
}
