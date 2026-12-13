//! Finds staged changes by comparing the tree of HEAD with the index.
//!
//! The index usually carries a "cache tree": the hash of the tree object that each directory
//! would be written as. Wherever that hash equals the corresponding tree in HEAD, nothing below
//! that directory is staged and it is skipped without reading anything. On a clean index this
//! means comparing two hashes; after `git add` only the directories on the way to the added
//! files are read.

use std::collections::{HashMap, HashSet};

use gix::ObjectId;
use gix::index::entry::{Flags, Mode, Stage};
use gix::index::extension::Tree as CacheTree;
use gix::objs::tree::EntryKind;

use crate::Res;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Changes {
    /// All staged changes, including the two kinds below.
    pub staged: usize,
    pub new: usize,
    pub deleted: usize,
}

/// Counts the differences between the tree `head_tree` and `index`.
///
/// Renames aren't detected: they count as one deleted and one new file. Paths with merge
/// conflicts and intent-to-add entries don't count as staged.
pub fn changes(
    repo: &gix::Repository,
    head_tree: ObjectId,
    index: &gix::index::State,
) -> Res<Changes> {
    let mut diff = Diff {
        repo,
        index,
        changes: Changes::default(),
    };
    diff.dir(head_tree, index.tree(), index.entries(), 0)?;
    Ok(diff.changes)
}

struct Diff<'a> {
    repo: &'a gix::Repository,
    index: &'a gix::index::State,
    changes: Changes,
}

struct TreeEntry {
    kind: EntryKind,
    id: ObjectId,
}

/// The mode an index entry has if it is unchanged from a tree entry of `kind`.
fn index_mode(kind: EntryKind) -> Option<Mode> {
    Some(match kind {
        EntryKind::Blob => Mode::FILE,
        EntryKind::BlobExecutable => Mode::FILE_EXECUTABLE,
        EntryKind::Link => Mode::SYMLINK,
        EntryKind::Commit => Mode::COMMIT,
        EntryKind::Tree => return None,
    })
}

/// Whether the entry is what `git diff --cached` compares against HEAD.
fn is_staged_content(entry: &gix::index::Entry) -> bool {
    entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD)
}

impl Diff<'_> {
    fn added(&mut self, n: usize) {
        self.changes.staged += n;
        self.changes.new += n;
    }

    fn deleted(&mut self, n: usize) {
        self.changes.staged += n;
        self.changes.deleted += n;
    }

    fn read_tree(&self, id: ObjectId) -> Res<Vec<(Vec<u8>, TreeEntry)>> {
        let tree = self.repo.find_tree(id)?;
        let mut entries = Vec::new();
        for entry in tree.iter() {
            let entry = entry?;
            entries.push((
                entry.filename().to_vec(),
                TreeEntry {
                    kind: entry.mode().kind(),
                    id: entry.object_id(),
                },
            ));
        }
        Ok(entries)
    }

    /// The number of files in the tree `id`, recursively.
    fn count_files(&self, id: ObjectId) -> Res<usize> {
        let mut n = 0;
        for (_, entry) in self.read_tree(id)? {
            n += match entry.kind {
                EntryKind::Tree => self.count_files(entry.id)?,
                _ => 1,
            };
        }
        Ok(n)
    }

    /// Compares the tree `tree_id` with `entries`, the index entries of one directory whose
    /// paths all share a prefix of `prefix_len` bytes. `cache` is the cache tree node of that
    /// directory, if there is one.
    fn dir(
        &mut self,
        tree_id: ObjectId,
        cache: Option<&CacheTree>,
        entries: &[gix::index::Entry],
        prefix_len: usize,
    ) -> Res<()> {
        if cache.is_some_and(|c| c.num_entries.is_some() && c.id == tree_id) {
            return Ok(());
        }
        let tree = self.read_tree(tree_id)?;
        let by_name: HashMap<&[u8], &TreeEntry> =
            tree.iter().map(|(name, e)| (name.as_slice(), e)).collect();
        let cache_children: HashMap<&[u8], &CacheTree> = cache
            .map(|c| {
                c.children
                    .iter()
                    .map(|child| (child.name.as_slice(), child))
                    .collect()
            })
            .unwrap_or_default();
        let mut seen: HashSet<&[u8]> = HashSet::with_capacity(tree.len());

        let index = self.index;
        let rest = |entry: &gix::index::Entry| -> &[u8] { &entry.path(index)[prefix_len..] };

        let mut i = 0;
        while i < entries.len() {
            let first = rest(&entries[i]);
            match first.iter().position(|b| *b == b'/') {
                // A subdirectory: everything that starts with "<name>/".
                Some(slash) => {
                    let name = &first[..slash];
                    let len = entries[i..]
                        .iter()
                        .take_while(|e| {
                            let r = rest(e);
                            r.len() > slash && r[slash] == b'/' && &r[..slash] == name
                        })
                        .count();
                    let group = &entries[i..i + len];
                    i += len;

                    match by_name.get(name) {
                        Some(below) if below.kind == EntryKind::Tree => {
                            seen.insert(name);
                            self.dir(
                                below.id,
                                cache_children.get(name).copied(),
                                group,
                                prefix_len + slash + 1,
                            )?;
                        }
                        // Not in HEAD, or a file there (whose deletion is counted at the end):
                        // everything below is new.
                        _ => self.added(group.iter().filter(|e| is_staged_content(e)).count()),
                    }
                }
                // A file: one entry, or one per stage if it has conflicts.
                None => {
                    let name = first;
                    let len = entries[i..].iter().take_while(|e| rest(e) == name).count();
                    let group = &entries[i..i + len];
                    i += len;

                    if group.iter().any(|e| e.stage() != Stage::Unconflicted) {
                        // Conflicted paths are reported separately, not as staged.
                        seen.insert(name);
                        continue;
                    }
                    let entry = &group[0];
                    if entry.flags.contains(Flags::INTENT_TO_ADD) {
                        // As far as HEAD is concerned the file isn't in the index yet.
                        continue;
                    }
                    match by_name.get(name) {
                        Some(old) if old.kind != EntryKind::Tree => {
                            seen.insert(name);
                            if old.id != entry.id || index_mode(old.kind) != Some(entry.mode) {
                                self.changes.staged += 1;
                            }
                        }
                        // Not in HEAD, or a directory there (whose files are counted as
                        // deleted at the end).
                        _ => self.added(1),
                    }
                }
            }
        }

        for (name, old) in &tree {
            if seen.contains(name.as_slice()) {
                continue;
            }
            match old.kind {
                EntryKind::Tree => {
                    let n = self.count_files(old.id)?;
                    self.deleted(n);
                }
                _ => self.deleted(1),
            }
        }
        Ok(())
    }
}
