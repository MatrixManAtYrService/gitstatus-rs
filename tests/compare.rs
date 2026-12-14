//! Differential tests.
//!
//! Every scenario builds a repository with plain `git` and queries it through a long-lived
//! daemon, possibly several times with changes in between. This is done:
//!
//! * with the original gitstatusd on a SHA-1 repository, expecting identical responses;
//! * with our daemon on a SHA-256 repository, expecting the same responses as on SHA-1 except
//!   for the commit hash.
//!
//! The original is looked up via `$GITSTATUSD_ORIG` and then `gitstatusd` on `$PATH` (the nix
//! dev shell provides it). Without it only the SHA-1 vs SHA-256 comparison runs.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const OURS: &str = env!("CARGO_BIN_EXE_gitstatusd");

const UNLIMITED: &[&str] = &["-s", "-1", "-u", "-1", "-c", "-1", "-d", "-1"];
const DEFAULT: &[&str] = &[];

enum Step {
    /// Run a shell script in the scenario's root directory.
    Sh(&'static str),
    /// Query the directory (relative to the root). A leading ':' means "this is GIT_DIR".
    Query(&'static str),
    /// Like `Query` but ask the daemon not to read the index.
    QueryNoDiff(&'static str),
}
use Step::*;

fn original() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("GITSTATUSD_ORIG") {
        return Some(PathBuf::from(path));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("gitstatusd"))
        .find(|candidate| candidate.is_file() && candidate != Path::new(OURS))
}

fn git_env(cmd: &mut Command, root: &Path) {
    cmd.env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home/.config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
}

struct Daemon {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Daemon {
    fn spawn(exe: &Path, args: &[&str], root: &Path) -> Daemon {
        let mut cmd = Command::new(exe);
        cmd.args(["-v", "FATAL"])
            .args(args)
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        git_env(&mut cmd, root);
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("cannot run {exe:?}: {e}"));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        Daemon {
            child,
            stdin,
            stdout,
        }
    }

    fn query(&mut self, dir: &[u8], diff: bool) -> Vec<String> {
        let mut req = b"req\x1f".to_vec();
        req.extend_from_slice(dir);
        if !diff {
            req.extend_from_slice(b"\x1f1");
        }
        req.push(0x1e);
        self.stdin.write_all(&req).unwrap();
        self.stdin.flush().unwrap();

        let mut resp = Vec::new();
        let mut byte = [0u8];
        loop {
            match self.stdout.read(&mut byte) {
                Ok(1) if byte[0] == 0x1e => break,
                Ok(1) => resp.push(byte[0]),
                other => panic!("daemon died mid-response: {other:?}; got {resp:?}"),
            }
        }
        resp.split(|b| *b == 0x1f)
            .map(|field| String::from_utf8_lossy(field).into_owned())
            .collect()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const FIELD_NAMES: &[&str] = &[
    "id",
    "is_repo",
    "workdir",
    "commit",
    "local_branch",
    "remote_branch",
    "remote_name",
    "remote_url",
    "action",
    "index_size",
    "num_staged",
    "num_unstaged",
    "num_conflicted",
    "num_untracked",
    "commits_ahead",
    "commits_behind",
    "stashes",
    "tag",
    "num_unstaged_deleted",
    "num_staged_new",
    "num_staged_deleted",
    "push_remote_name",
    "push_remote_url",
    "push_commits_ahead",
    "push_commits_behind",
    "num_skip_worktree",
    "num_assume_unchanged",
    "commit_encoding",
    "commit_summary",
];

/// Runs the scenario with `exe` on a repository using `format` and returns all responses with
/// the root directory replaced by `$ROOT`.
fn run(
    name: &str,
    exe: &Path,
    tag: &str,
    format: &str,
    args: &[&str],
    steps: &[Step],
) -> Vec<Vec<String>> {
    // Outside of this repository so that directories that aren't repositories really aren't.
    let root = std::env::temp_dir()
        .join(format!("gitstatus-rs-tests-{}", std::process::id()))
        .join(format!("{name}-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let root = root.canonicalize().unwrap();
    let root_str = root.to_str().unwrap().to_owned();

    let mut daemon = Daemon::spawn(exe, args, &root);
    let mut responses = Vec::new();
    for step in steps {
        match step {
            Sh(script) => {
                let mut cmd = Command::new("sh");
                cmd.arg("-euc")
                    .arg(format!(
                        "init() {{ git init -q --object-format=$FMT -b main \"$@\"; }}\n\
                         commit() {{ git commit -q --allow-empty \"$@\"; }}\n{script}"
                    ))
                    .current_dir(&root)
                    .env("FMT", format)
                    .env("ROOT", &root);
                git_env(&mut cmd, &root);
                let out = cmd.output().unwrap();
                assert!(
                    out.status.success(),
                    "[{name}/{tag}] setup script failed:\n{script}\n--- stdout\n{}\n--- stderr\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            Query(dir) | QueryNoDiff(dir) => {
                let abs = match dir.strip_prefix(':') {
                    Some(git_dir) => format!(":{root_str}/{git_dir}"),
                    None => format!("{root_str}/{dir}"),
                };
                let abs = abs.trim_end_matches("/.").to_owned();
                let resp = daemon.query(abs.as_bytes(), matches!(step, Query(_)));
                responses.push(
                    resp.into_iter()
                        .map(|f| f.replace(&root_str, "$ROOT"))
                        .collect(),
                );
            }
        }
    }
    responses
}

fn diff(
    what: &str,
    expected: &[Vec<String>],
    actual: &[Vec<String>],
    skip: &[&str],
) -> Vec<String> {
    let mut problems = Vec::new();
    for (i, (exp, act)) in expected.iter().zip(actual).enumerate() {
        if exp.len() != act.len() {
            problems.push(format!(
                "{what}: query #{i}: expected {} fields, got {}\n  expected: {exp:?}\n    actual: {act:?}",
                exp.len(),
                act.len()
            ));
            continue;
        }
        for (f, (e, a)) in exp.iter().zip(act).enumerate() {
            let field = FIELD_NAMES.get(f).copied().unwrap_or("?");
            if e != a && !skip.contains(&field) {
                problems.push(format!(
                    "{what}: query #{i}: {field}: expected {e:?}, got {a:?}"
                ));
            }
        }
    }
    problems
}

fn check_with(name: &str, args: &[&str], steps: &[Step]) {
    check_skipping(name, args, steps, &[]);
}

/// Like `check_with` but doesn't compare the fields in `skip` against the original.
fn check_skipping(name: &str, args: &[&str], steps: &[Step], skip: &[&str]) {
    let ours = Path::new(OURS);
    let mut problems = Vec::new();

    let sha1 = run(name, ours, "ours-sha1", "sha1", args, steps);
    assert!(!sha1.is_empty(), "scenario without queries");
    match original() {
        Some(orig) => {
            let expected = run(name, &orig, "orig-sha1", "sha1", args, steps);
            let expected: Vec<Vec<String>> = expected
                .into_iter()
                .map(|r| {
                    r.into_iter()
                        .map(|f| f.replace("-orig-sha1", "-ours-sha1"))
                        .collect()
                })
                .collect();
            problems.extend(diff("vs original", &expected, &sha1, skip));
        }
        None => eprintln!("[{name}] original gitstatusd not found; skipping comparison against it"),
    }

    let sha256 = run(name, ours, "ours-sha256", "sha256", args, steps);
    let sha256: Vec<Vec<String>> = sha256
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|f| f.replace("-ours-sha256", "-ours-sha1"))
                .collect()
        })
        .collect();
    let mut skip_sha256 = vec!["commit"];
    skip_sha256.extend_from_slice(skip);
    problems.extend(diff("sha256 vs sha1", &sha1, &sha256, &skip_sha256));
    for resp in &sha256 {
        if let Some(commit) = resp.get(3)
            && !commit.is_empty()
            && commit.len() != 64
        {
            problems.push(format!(
                "sha256: commit hash isn't 64 hex digits: {commit:?}"
            ));
        }
    }

    assert!(
        problems.is_empty(),
        "[{name}] args {args:?}:\n{}\n\nour sha1 responses:\n{}",
        problems.join("\n"),
        sha1.iter()
            .map(|r| format!("  {r:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// When the scan stops early because the limits were reached, whether a deleted file was seen
/// before that point depends on the order in which threads report changes. This is true for
/// both implementations.
const RACY: &[&str] = &["num_unstaged_deleted"];

/// Checks the scenario with default limits (stop at the first change) and without limits.
fn check(name: &str, steps: &[Step]) {
    check_skipping(&format!("{name}-default"), DEFAULT, steps, RACY);
    check_with(&format!("{name}-unlimited"), UNLIMITED, steps);
}

/// A repository with two commits and a few files.
const BASE: &str = r#"
init repo; cd repo
echo a > a; echo b > b; mkdir sub; echo c > sub/c; echo d > sub/d
git add .; commit -m 'first commit'
echo a2 >> a; git add a; commit -m 'second commit'
"#;

#[test]
fn not_a_repo() {
    check(
        "not_a_repo",
        &[
            Sh("mkdir -p plain/sub"),
            Query("plain"),
            Query("plain/sub"),
            Query("missing"),
        ],
    );
}

#[test]
fn unborn() {
    check(
        "unborn",
        &[
            Sh("init repo"),
            Query("repo"),
            Sh("cd repo; echo a > a; echo b > b; git add a"),
            Query("repo"),
            Sh("cd repo; git add -N b"),
            Query("repo"),
            Sh("cd repo; git add b; commit -m first"),
            Query("repo"),
        ],
    );
}

#[test]
fn clean() {
    check(
        "clean",
        &[
            Sh(BASE),
            Query("repo"),
            Query("repo/sub"),
            Query("repo/."),
            QueryNoDiff("repo"),
        ],
    );
}

#[test]
fn from_dotgit() {
    check(
        "from_dotgit",
        &[
            Sh(BASE),
            Query(":repo/.git"),
            Query(":repo"),
            Query("repo/.git"),
            QueryNoDiff(":repo/.git"),
        ],
    );
}

#[test]
fn dirty() {
    check(
        "dirty",
        &[
            Sh(BASE),
            Sh("cd repo; echo change >> a"),
            Query("repo"),
            Sh("cd repo; echo new > staged; git add staged"),
            Query("repo"),
            Sh("cd repo; git rm -q --cached b"),
            Query("repo"),
            Sh("cd repo; echo u > untracked; mkdir udir; echo x > udir/x; echo y > udir/y"),
            Query("repo"),
            QueryNoDiff("repo"),
            Sh("cd repo; rm sub/c"),
            Query("repo"),
            Sh("cd repo; git rm -q sub/d"),
            Query("repo"),
            Sh("cd repo; git add -A"),
            Query("repo"),
            Sh("cd repo; commit -m third"),
            Query("repo"),
        ],
    );
}

/// Shapes of staged changes that exercise the cache-tree shortcut: each step leaves a
/// different part of the index's cached tree hashes valid.
#[test]
fn staged_shapes() {
    check(
        "staged_shapes",
        &[
            Sh(BASE),
            Sh(
                "cd repo; mkdir -p deep/er/est other; echo 1 > deep/er/est/f; echo 2 > deep/g; echo 3 > other/h; git add .; commit -m tree",
            ),
            Query("repo"),
            Sh("cd repo; echo change >> deep/er/est/f; git add deep"),
            Query("repo"),
            Sh("cd repo; echo new > deep/er/new; git add deep; git rm -q other/h"),
            Query("repo"),
            Sh("cd repo; chmod +x a; git add a; git mv b sub/b"),
            Query("repo"),
            Sh("cd repo; git rm -q -r -f deep; git add -A; commit -m shapes"),
            Query("repo"),
            Sh("cd repo; git rm -q -r --cached sub"),
            Query("repo"),
            Sh("cd repo; git reset -q; echo y > sub/y; git add -N sub/y"),
            Query("repo"),
        ],
    );
}

/// A known difference: when a staged change turns a directory into a file or the other way
/// around, we count what `git diff --cached` lists (every file of the old directory deleted, the
/// new file added). The original reports fewer changes.
#[test]
fn staged_directory_file_swap() {
    let steps = &[
        Sh(BASE),
        Sh("cd repo; mkdir deep; echo 1 > deep/f; echo 2 > deep/g; git add deep; commit -m deep"),
        Sh(
            "cd repo; git rm -q -r deep; echo file > deep; rm sub/c; mkdir sub/c; echo x > sub/c/x; git add -A",
        ),
        Query("repo"),
    ];
    let staged = &["num_staged", "num_staged_new", "num_staged_deleted"];
    check_skipping("staged_directory_file_swap", UNLIMITED, steps, staged);
    let ours = run(
        "staged_directory_file_swap",
        Path::new(OURS),
        "ours-only",
        "sha256",
        UNLIMITED,
        steps,
    );
    let field = |name: &str| ours[0][FIELD_NAMES.iter().position(|f| *f == name).unwrap()].as_str();
    // D deep/f, D deep/g, A deep, D sub/c, A sub/c/x
    assert_eq!(
        (
            field("num_staged"),
            field("num_staged_new"),
            field("num_staged_deleted")
        ),
        ("5", "2", "3")
    );
}

/// A known difference: a .gitignore in a subdirectory can un-ignore what a .gitignore further up
/// ignores. `git status` and we then report the directory as untracked; the original doesn't.
#[test]
fn nested_gitignore_negation() {
    let steps = &[
        Sh(BASE),
        Sh(
            "cd repo; echo 'build/' > .gitignore; mkdir -p nested/build; echo n > nested/n; git add .; commit -m x; echo b > nested/build/b",
        ),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; echo '!build/' > nested/.gitignore"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; mkdir nested/build/sub; echo d > nested/build/sub/d; rm nested/build/b"),
        Query("repo"),
    ];
    check_skipping(
        "nested_gitignore_negation",
        UNLIMITED,
        steps,
        &["num_untracked"],
    );
    let ours = run(
        "nested_gitignore_negation",
        Path::new(OURS),
        "ours-only",
        "sha256",
        UNLIMITED,
        steps,
    );
    let untracked: Vec<&str> = ours.iter().map(|r| r[13].as_str()).collect();
    // Nothing, then nested/.gitignore and nested/build/ from there on.
    assert_eq!(untracked, ["0", "0", "2", "2", "2", "2"]);
}

/// `git read-tree` writes an index without cached tree hashes and without file timestamps. A
/// known difference: the original then reports an unstaged change although `git status` shows
/// none, so that field isn't compared.
#[test]
fn index_without_cache_tree() {
    let steps = &[
        Sh(BASE),
        Sh(
            "cd repo; mkdir d; echo 1 > d/f; git add d; commit -m d; echo z > z; git add z; git read-tree HEAD; git add z",
        ),
        Query("repo"),
        Sh("cd repo; git rm -q --cached d/f; echo n > d/n; git add d/n"),
        Query("repo"),
    ];
    check_skipping(
        "index_without_cache_tree",
        UNLIMITED,
        steps,
        &["num_unstaged"],
    );
    let ours = run(
        "index_without_cache_tree",
        Path::new(OURS),
        "ours-only",
        "sha256",
        UNLIMITED,
        steps,
    );
    let field = |q: usize, name: &str| {
        ours[q][FIELD_NAMES.iter().position(|f| *f == name).unwrap()].as_str()
    };
    assert_eq!(
        (field(0, "num_staged"), field(0, "num_unstaged")),
        ("1", "0")
    );
    assert_eq!(
        (
            field(1, "num_staged"),
            field(1, "num_staged_new"),
            field(1, "num_staged_deleted")
        ),
        ("3", "2", "1")
    );
}

/// Pause for longer than the debug build's window in which a just-modified directory isn't
/// trusted, then query twice: the first query lists the worktree, the second one reuses its
/// result. What follows each pause is a change that the cache has to notice.
const SETTLE: &str = "sleep 0.5";

#[test]
fn untracked_cache() {
    let steps = &[
        Sh(BASE),
        Sh(
            "cd repo; mkdir -p nested/dir build; echo n > nested/dir/n; echo 'build/' > .gitignore; git add .; commit -m nested; echo o > build/o",
        ),
        // The original only notices a global ignore file that existed when it opened the repo.
        Sh("mkdir -p home/.config/git; : > home/.config/git/ignore"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        // A new untracked file deep in the tree, and its removal.
        Sh("cd repo; echo u > nested/dir/u"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; rm nested/dir/u"),
        Query("repo"),
        // Changes inside an ignored directory don't matter.
        Sh("cd repo; echo p > build/p; mkdir build/q; echo u > top"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        // The index changes without any directory changing: untracked becomes tracked and back.
        Sh("cd repo; git add top"),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; git rm -q --cached top nested/dir/n"),
        Query("repo"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        // Ignore rules change without any directory changing.
        Sh("cd repo; echo top >> .gitignore"),
        Query("repo"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh("cd repo; echo n >> .git/info/exclude"),
        Query("repo"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh(
            "echo '*.tmp' > home/.config/git/ignore; cd repo; echo t > x.tmp; echo t > nested/y.tmp",
        ),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("echo > home/.config/git/ignore"),
        Query("repo"),
        Query("repo"),
        // An untracked directory: files come and go inside it, then it empties out.
        Sh("cd repo; rm x.tmp nested/y.tmp; mkdir -p udir/deep; echo 1 > udir/deep/1"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; echo 2 > udir/deep/2; echo 3 > udir/3"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh("cd repo; rm udir/deep/1 udir/deep/2 udir/3"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        // A .gitignore appears below the root and ignores something, then goes away.
        Sh("cd repo; mkdir -p nested/keep; echo b > nested/keep/b"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh("cd repo; echo 'keep/' > nested/.gitignore"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        Sh("cd repo; echo c > nested/keep/c; mkdir nested/keep/sub; echo d > nested/keep/sub/d"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh("cd repo; rm nested/.gitignore"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Query("repo"),
        // A nested repository counts once, whatever happens inside it.
        Sh("cd repo; git init -q other; echo f > other/f"),
        Query("repo"),
        Sh(SETTLE),
        Query("repo"),
        Sh("cd repo; echo g > other/g; mkdir other/h; echo i > other/h/i"),
        Query("repo"),
        Query("repo"),
        // Turning the cache off.
        Sh("cd repo; git config core.untrackedCache false; echo late > late"),
        Query("repo"),
        Query("repo"),
    ];
    check("untracked_cache", steps);
    check_with(
        "untracked_cache-recurse",
        &["-s", "-1", "-u", "-1", "-c", "-1", "-d", "-1", "-e"],
        steps,
    );
}

#[test]
fn recurse_untracked_dirs() {
    let steps = &[
        Sh(BASE),
        Sh(
            "cd repo; echo u > untracked; mkdir -p udir/deep; echo x > udir/x; echo y > udir/deep/y; mkdir empty",
        ),
        Query("repo"),
    ];
    check_with(
        "recurse_untracked_dirs",
        &["-s", "-1", "-u", "-1", "-c", "-1", "-d", "-1", "-e"],
        steps,
    );
}

#[test]
fn ignored() {
    check(
        "ignored",
        &[
            Sh(BASE),
            Sh(
                "cd repo; printf '*.o\\nbuild/\\n' > .gitignore; git add .gitignore; commit -m ignore",
            ),
            Sh(
                "cd repo; echo x > x.o; mkdir build only_ignored empty; echo y > build/y; echo z > only_ignored/z.o",
            ),
            Query("repo"),
            Sh("cd repo; echo real > only_ignored/real"),
            Query("repo"),
            Sh("cd repo; echo local > local; echo local >> .git/info/exclude"),
            Query("repo"),
        ],
    );
}

#[test]
fn worktree_changes() {
    check(
        "worktree_changes",
        &[
            Sh(BASE),
            // Same content, new mtime: not a change.
            Sh("cd repo; sleep 1; touch a; echo b > b"),
            Query("repo"),
            Sh("cd repo; chmod +x a"),
            Query("repo"),
            Sh("cd repo; chmod -x a; rm b; ln -s a b"),
            Query("repo"),
            Sh("cd repo; rm b; echo b > b; git mv a renamed"),
            Query("repo"),
        ],
    );
}

/// A known difference: when a tracked directory is replaced by a file, `git status` reports the
/// tracked files as deleted and the new file as untracked, and so do we. The original reports
/// no untracked files.
#[test]
fn directory_replaced_by_file() {
    let steps = &[
        Sh(BASE),
        Sh("cd repo; rm -r sub; echo file > sub"),
        Query("repo"),
    ];
    check_skipping(
        "directory_replaced_by_file",
        UNLIMITED,
        steps,
        &["num_untracked"],
    );
    let ours = run(
        "directory_replaced_by_file",
        Path::new(OURS),
        "ours-only",
        "sha256",
        UNLIMITED,
        steps,
    );
    let field = |name: &str| ours[0][FIELD_NAMES.iter().position(|f| *f == name).unwrap()].as_str();
    assert_eq!(field("num_unstaged"), "2");
    assert_eq!(field("num_unstaged_deleted"), "2");
    assert_eq!(field("num_untracked"), "1");
}

#[test]
fn index_flags() {
    check(
        "index_flags",
        &[
            Sh(BASE),
            Sh(
                "cd repo; git update-index --skip-worktree a; git update-index --assume-unchanged b sub/c",
            ),
            Query("repo"),
            Sh("cd repo; echo hidden >> a; echo hidden >> b"),
            Query("repo"),
            QueryNoDiff("repo"),
        ],
    );
}

#[test]
fn detached_and_tags() {
    check(
        "detached_and_tags",
        &[
            Sh(BASE),
            Sh("cd repo; git checkout -q --detach"),
            Query("repo"),
            Sh("cd repo; git tag v1; git tag -a v2 -m annotated; git tag abc; git tag nested/tag"),
            Query("repo"),
            Sh("cd repo; git pack-refs --all"),
            Query("repo"),
            Sh("cd repo; git tag zloose; git tag -a zz-annotated -m loose"),
            Query("repo"),
            Sh("cd repo; git tag -d zloose zz-annotated v2 >/dev/null; git checkout -q HEAD~1"),
            Query("repo"),
            Sh("cd repo; git tag old; git checkout -q main"),
            Query("repo"),
        ],
    );
}

#[test]
fn stashes() {
    check(
        "stashes",
        &[
            Sh(BASE),
            Sh(
                "cd repo; echo 1 >> a; git stash -q; echo 2 >> a; git stash -q; echo 3 >> b; git stash -q",
            ),
            Query("repo"),
            Sh("cd repo; git stash drop -q"),
            Query("repo"),
            Sh("cd repo; git stash clear"),
            Query("repo"),
        ],
    );
}

/// `origin` is a bare repository that `repo` was cloned from.
const CLONE: &str = r#"
init --bare origin.git
init seed; cd seed
echo a > a; git add a; commit -m first
git push -q ../origin.git main
cd ..
git clone -q origin.git repo
"#;

#[test]
fn upstream() {
    check(
        "upstream",
        &[
            Sh(CLONE),
            Query("repo"),
            Sh("cd repo; commit -m local1; commit -m local2"),
            Query("repo"),
            Sh(
                "cd seed; commit -m remote1; git push -q ../origin.git main; cd ../repo; git fetch -q",
            ),
            Query("repo"),
            Sh("cd repo; git merge -q -m merge origin/main"),
            Query("repo"),
            Sh("cd repo; git push -q"),
            Query("repo"),
            Sh("cd repo; git checkout -q -b topic"),
            Query("repo"),
            Sh("cd repo; git branch -q --set-upstream-to=main; commit -m on-topic"),
            Query("repo"),
            Sh(
                "cd repo; git checkout -q -b gone; git push -q -u origin gone; git update-ref -d refs/remotes/origin/gone",
            ),
            Query("repo"),
            Sh("cd repo; git checkout -q --detach origin/main"),
            Query("repo"),
        ],
    );
}

#[test]
fn push_remote() {
    check(
        "push_remote",
        &[
            Sh(CLONE),
            Sh(
                "init --bare fork.git; cd repo; git remote add fork ../fork.git; git push -q fork main",
            ),
            Query("repo"),
            Sh("cd repo; git config remote.pushDefault fork; commit -m local1"),
            Query("repo"),
            Sh(
                "cd repo; git checkout -q -b feature; commit -m f1; git push -q fork feature; commit -m f2",
            ),
            Query("repo"),
            Sh(
                "cd repo; git config branch.feature.pushRemote origin; git push -q origin feature; commit -m f3",
            ),
            Query("repo"),
            Sh("cd repo; git config push.default current"),
            Query("repo"),
            Sh(
                "cd repo; git config --unset push.default; git branch -q --set-upstream-to=origin/main",
            ),
            Query("repo"),
        ],
    );
}

#[test]
fn remote_urls() {
    check(
        "remote_urls",
        &[
            Sh(CLONE),
            Sh("cd repo; git remote set-url origin git@github.com:romkatv/gitstatus.git"),
            Query("repo"),
            Sh("cd repo; git remote set-url origin https://user@example.com:8080/a/b.git/"),
            Query("repo"),
            Sh("cd repo; git remote set-url origin ssh://git@example.com/~user/repo"),
            Query("repo"),
            Sh("cd repo; git remote set-url origin ../relative/path"),
            Query("repo"),
            Sh("cd repo; git remote set-url --push origin git@example.com:push/url.git"),
            Query("repo"),
            Sh(
                "cd repo; git config url.https://github.com/.insteadOf gh:; git remote set-url origin gh:foo/bar",
            ),
            Query("repo"),
        ],
    );
}

/// Two branches that conflict in `a`.
const CONFLICT: &str = r#"
init repo; cd repo
echo base > a; echo b > b; git add .; commit -m base
git checkout -q -b other
echo other > a; git add a; commit -m other
echo other2 > b; git add b; commit -m other2
git checkout -q main
echo main > a; git add a; commit -m main
"#;

#[test]
fn merge_conflict() {
    check(
        "merge_conflict",
        &[
            Sh(CONFLICT),
            Sh("cd repo; git merge -q other >/dev/null 2>&1 || true"),
            Query("repo"),
            QueryNoDiff("repo"),
            Sh("cd repo; echo resolved > a; git add a"),
            Query("repo"),
            Sh("cd repo; commit -m merged"),
            Query("repo"),
        ],
    );
}

#[test]
fn rebase() {
    check(
        "rebase",
        &[
            Sh(CONFLICT),
            Sh("cd repo; git checkout -q other; git rebase -q main >/dev/null 2>&1 || true"),
            Query("repo"),
            Sh(
                "cd repo; echo resolved > a; git add a; GIT_EDITOR=true git rebase --continue >/dev/null 2>&1",
            ),
            Query("repo"),
            Sh(
                "cd repo; GIT_SEQUENCE_EDITOR='sed -i.bak -e 1s/^pick/edit/' git rebase -q -i HEAD~2 >/dev/null 2>&1",
            ),
            Query("repo"),
            Sh(
                "cd repo; git rebase --abort; git checkout -q main; git rebase -q --apply other >/dev/null 2>&1 || true",
            ),
            Query("repo"),
        ],
    );
}

#[test]
fn sequencer_states() {
    check(
        "sequencer_states",
        &[
            Sh(CONFLICT),
            Sh("cd repo; git cherry-pick other~1 >/dev/null 2>&1 || true"),
            Query("repo"),
            Sh(
                "cd repo; git cherry-pick --abort; git cherry-pick other~1 other >/dev/null 2>&1 || true",
            ),
            Query("repo"),
            Sh(
                "cd repo; git cherry-pick --abort; git revert --no-edit HEAD~1 >/dev/null 2>&1 || true",
            ),
            Query("repo"),
            Sh(
                "cd repo; git revert --abort 2>/dev/null || git reset -q --hard; git bisect start >/dev/null 2>&1; git bisect bad >/dev/null; git bisect good HEAD~1 >/dev/null",
            ),
            Query("repo"),
            Sh(
                "cd repo; git bisect reset >/dev/null 2>&1; git format-patch -q -1 other -o ../patches; git am ../patches/*.patch >/dev/null 2>&1 || true",
            ),
            Query("repo"),
        ],
    );
}

#[test]
fn submodules() {
    check(
        "submodules",
        &[
            Sh("init lib; cd lib; echo l > l; git add l; commit -m lib1; commit -m lib2"),
            Sh(BASE),
            Sh(
                "cd repo; git -c protocol.file.allow=always submodule -q add ../lib lib; commit -m 'add submodule'",
            ),
            Query("repo"),
            Query("repo/lib"),
            Sh("cd repo/lib; echo dirty >> l; echo u > untracked"),
            Query("repo"),
            Query("repo/lib"),
            Sh("cd repo/lib; git checkout -q -- l; git checkout -q HEAD~1"),
            Query("repo"),
            Sh("cd repo; git add lib"),
            Query("repo"),
        ],
    );
}

/// A known difference (gitstatus issue #356): `git status` doesn't show a submodule whose HEAD
/// moved if it has `ignore = all`, or if `diff.ignoreSubmodules` is `all`. Neither do we. The
/// original counts it as unstaged.
#[test]
fn submodule_ignore_all() {
    let steps = &[
        Sh("init lib; cd lib; commit -m lib1; commit -m lib2"),
        Sh(BASE),
        Sh(
            "cd repo; git -c protocol.file.allow=always submodule -q add ../lib lib; git -c protocol.file.allow=always submodule -q add ../lib other; commit -m 'add submodules'",
        ),
        Sh("cd repo/lib; git checkout -q HEAD~1; cd ../other; git checkout -q HEAD~1"),
        Query("repo"),
        Sh("cd repo; git config submodule.lib.ignore all"),
        Query("repo"),
        Sh("cd repo; git config -f .gitmodules submodule.other.ignore all"),
        Query("repo"),
        Sh(
            "cd repo; git config --unset submodule.lib.ignore; git config diff.ignoreSubmodules all",
        ),
        Query("repo"),
    ];
    check_skipping("submodule_ignore_all", UNLIMITED, steps, &["num_unstaged"]);
    let ours = run(
        "submodule_ignore_all",
        Path::new(OURS),
        "ours-only",
        "sha256",
        UNLIMITED,
        steps,
    );
    let unstaged: Vec<&str> = ours.iter().map(|r| r[11].as_str()).collect();
    // Both submodules; then only `other`; then only .gitmodules itself, twice.
    assert_eq!(unstaged, ["2", "1", "1", "1"]);
}

/// Bugs reported against the original that don't exist here. Checked on their own because the
/// original, by definition, answers differently.
#[test]
fn upstream_issues_fixed() {
    let steps = &[
        // #254: tags with slashes that aren't packed.
        Sh("init slashes; cd slashes; commit -m a; git tag foo/bar"),
        Query("slashes"),
        // #467: the tag of a commit checked out in a linked worktree.
        Sh(
            "init tagged; cd tagged; commit -m a; git tag v1; commit -m b; git worktree add -q ../tagged-wt v1",
        ),
        Query("tagged-wt"),
        // #438: a negative fetch refspec used to hide the upstream.
        Sh(CLONE),
        Sh("cd repo; commit -m local; git config --add remote.origin.fetch '^refs/heads/*-deploy'"),
        Query("repo"),
        // #419: a split index used to make the repository invisible.
        Sh(
            "init split; cd split; echo f > f; git add f; commit -m a; git config core.splitIndex true; git update-index --split-index; echo g > g; git add g; echo more >> f",
        ),
        Query("split"),
    ];
    for format in ["sha1", "sha256"] {
        let resp = run(
            "upstream_issues_fixed",
            Path::new(OURS),
            format,
            format,
            UNLIMITED,
            steps,
        );
        let field = |q: usize, name: &str| {
            resp[q][FIELD_NAMES.iter().position(|f| *f == name).unwrap()].as_str()
        };
        assert_eq!(field(0, "tag"), "foo/bar", "{format}");
        assert_eq!(field(1, "tag"), "v1", "{format}");
        assert_eq!(
            (
                field(2, "remote_name"),
                field(2, "remote_branch"),
                field(2, "commits_ahead")
            ),
            ("origin", "main", "1"),
            "{format}"
        );
        assert_eq!(
            (
                field(3, "is_repo"),
                field(3, "num_staged"),
                field(3, "num_unstaged")
            ),
            ("1", "1", "1"),
            "{format}"
        );
    }
}

#[test]
fn linked_worktree() {
    check(
        "linked_worktree",
        &[
            Sh(BASE),
            Sh(
                "cd repo; git worktree add -q ../wt -b wt-branch; cd ../wt; echo w > w; echo change >> a",
            ),
            Query("wt"),
            Query("repo"),
            Sh("cd wt; git add w; git stash -q"),
            Query("wt"),
            Query("repo"),
        ],
    );
}

#[test]
fn bare() {
    check(
        "bare",
        &[
            Sh("init --bare bare.git"),
            Query("bare.git"),
            Query(":bare.git"),
        ],
    );
}

#[test]
fn config_switches() {
    let steps = &[
        Sh(BASE),
        Sh("cd repo; echo change >> a; echo new > new; git add new; echo u > untracked"),
        Query("repo"),
        Sh("cd repo; git config status.showUntrackedFiles no"),
        Query("repo"),
        Sh(
            "cd repo; git config status.showUntrackedFiles all; git config bash.showUntrackedFiles false",
        ),
        Query("repo"),
        Sh(
            "cd repo; git config --unset bash.showUntrackedFiles; git config bash.showDirtyState false",
        ),
        Query("repo"),
        Sh("cd repo; git config --unset bash.showDirtyState"),
        Query("repo"),
        Sh("git config --global status.showUntrackedFiles false"),
        Query("repo"),
    ];
    check("config_switches", steps);
    check_with(
        "config_switches-ignored",
        &["-U", "-W", "-D", "-d", "-1"],
        steps,
    );
}

#[test]
fn limits() {
    let steps = &[
        Sh(BASE),
        Sh(
            "cd repo; for i in 1 2 3 4 5; do echo s > s$i; echo u > u$i; done; git add s*; echo x >> a; echo x >> b; rm sub/c",
        ),
        Query("repo"),
    ];
    check_skipping(
        "limits-mixed",
        &["-s", "2", "-u", "2", "-d", "3", "-c", "0"],
        steps,
        RACY,
    );
    check_with(
        "limits-zero",
        &["-s", "0", "-u", "0", "-d", "0", "-c", "0"],
        steps,
    );
    check_with(
        "limits-index-size",
        &["-s", "-1", "-u", "-1", "-d", "-1", "-m", "3"],
        steps,
    );
    check_with(
        "limits-untracked-only",
        &["-s", "0", "-u", "0", "-d", "-1"],
        steps,
    );
}

#[test]
fn commit_messages() {
    let steps = &[
        Sh("init repo; cd repo"),
        Sh("cd repo; commit -m 'subject wrapped\nover two lines\n\nbody'"),
        Query("repo"),
        Sh("cd repo; commit -m '  leading and trailing   \n   \nbody'"),
        Query("repo"),
        Sh("cd repo; commit -m 'this is a rather long commit summary that goes on and on'"),
        Query("repo"),
        Sh(
            "cd repo; printf 'caf\\351 latin1\\n' | git -c i18n.commitEncoding=ISO-8859-1 commit -q --allow-empty -F -",
        ),
        Query("repo"),
        Sh("cd repo; printf 'tab\\there \\001 control\\n' | commit -F -"),
        Query("repo"),
    ];
    check("commit_messages", steps);
    check_with("commit_messages-truncated", &["-z", "10"], steps);
}

#[test]
fn repo_lifecycle() {
    check(
        "repo_lifecycle",
        &[
            Sh(BASE),
            Query("repo"),
            Query("repo/sub"),
            Sh("rm -rf repo"),
            Query("repo"),
            Sh("init repo; cd repo; echo z > z; git add z; commit -m reborn; echo u > u"),
            Query("repo"),
            Sh("cd repo; git checkout -q -b other; echo o > o; git add o"),
            Query("repo"),
            Sh("cd repo; commit -m other; git checkout -q main"),
            Query("repo"),
            Sh("cd repo; git reset -q --hard other"),
            Query("repo"),
        ],
    );
}
