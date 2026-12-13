//! Command line options. Flags and semantics match the original gitstatusd.

use std::ffi::CString;
use std::time::Duration;

use crate::logging::Level;

/// The version reported by `--version` and matched against `--version-glob`.
///
/// The shell bindings start the daemon with `-G <version>` taken from gitstatus' `build.info`
/// and refuse to use a daemon that doesn't match, so this has to track the gitstatus release
/// whose protocol we implement.
pub const VERSION: &str = match option_env!("GITSTATUS_VERSION") {
    Some(v) => v,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};

const USAGE: &str = include_str!("usage.txt");

#[derive(Clone, Debug)]
pub struct Limits {
    /// Truncate commit summary if it's longer than this many bytes.
    pub max_commit_summary_length: usize,
    /// Report at most this many staged changes.
    pub max_num_staged: usize,
    /// Report at most this many unstaged changes.
    pub max_num_unstaged: usize,
    /// Report at most this many conflicted changes.
    pub max_num_conflicted: usize,
    /// Report at most this many untracked files.
    pub max_num_untracked: usize,
    /// If a repo has more files in its index than this, override max_num_unstaged and
    /// max_num_untracked (but not max_num_staged) with zeros.
    pub dirty_max_index_size: usize,
    /// If true, report untracked files like `git status --untracked-files`.
    pub recurse_untracked_dirs: bool,
    /// Unless true, report zero untracked files for repositories with
    /// status.showUntrackedFiles = false.
    pub ignore_status_show_untracked_files: bool,
    /// Unless true, report zero untracked files for repositories with
    /// bash.showUntrackedFiles = false.
    pub ignore_bash_show_untracked_files: bool,
    /// Unless true, report zero staged, unstaged and conflicted changes for repositories with
    /// bash.showDirtyState = false.
    pub ignore_bash_show_dirty_state: bool,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub limits: Limits,
    /// Use at most this many threads to scan the workdir.
    pub num_threads: usize,
    /// If non-negative, exit when this file descriptor is found to be unlocked while idle.
    pub lock_fd: i32,
    /// If non-negative, exit when this process is found to be gone while idle.
    pub parent_pid: i32,
    pub log_level: Level,
    /// Close repositories that haven't been used for this long. `None` means never.
    pub repo_ttl: Option<Duration>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            limits: Limits {
                max_commit_summary_length: 256,
                max_num_staged: 1,
                max_num_unstaged: 1,
                max_num_conflicted: 1,
                max_num_untracked: 1,
                dirty_max_index_size: usize::MAX,
                recurse_untracked_dirs: false,
                ignore_status_show_untracked_files: false,
                ignore_bash_show_untracked_files: false,
                ignore_bash_show_dirty_state: false,
            },
            num_threads: 1,
            lock_fd: -1,
            parent_pid: -1,
            log_level: Level::Info,
            repo_ttl: Some(Duration::from_secs(3600)),
        }
    }
}

fn die(msg: std::fmt::Arguments<'_>) -> ! {
    eprintln!("{msg}");
    std::process::exit(10);
}

fn parse_long(s: &str) -> i64 {
    s.parse::<i64>()
        .unwrap_or_else(|_| die(format_args!("gitstatusd: not an integer: {s}")))
}

fn parse_int(s: &str) -> i32 {
    i32::try_from(parse_long(s))
        .unwrap_or_else(|_| die(format_args!("gitstatusd: integer out of bounds: {s}")))
}

/// Negative values mean "no limit".
fn parse_size(s: &str) -> usize {
    usize::try_from(parse_long(s)).unwrap_or(usize::MAX)
}

fn check_version_glob(pattern: &str) {
    let (Ok(pat), Ok(ver)) = (CString::new(pattern), CString::new(VERSION)) else {
        die(format_args!(
            "Cannot match {VERSION:?} against pattern {pattern:?}"
        ));
    };
    match unsafe { libc::fnmatch(pat.as_ptr(), ver.as_ptr(), 0) } {
        0 => {}
        libc::FNM_NOMATCH => {
            eprintln!("Version mismatch. Wanted (pattern): {pattern:?}. Actual: {VERSION:?}.");
            std::process::exit(11);
        }
        err => die(format_args!(
            "Cannot match {VERSION:?} against pattern {pattern:?}: error {err}"
        )),
    }
}

/// (short, long, takes_argument)
const SPEC: &[(char, &str, bool)] = &[
    ('h', "help", false),
    ('V', "version", false),
    ('G', "version-glob", true),
    ('l', "lock-fd", true),
    ('p', "parent-pid", true),
    ('t', "num-threads", true),
    ('v', "log-level", true),
    ('r', "repo-ttl-seconds", true),
    ('z', "max-commit-summary-length", true),
    ('s', "max-num-staged", true),
    ('u', "max-num-unstaged", true),
    ('c', "max-num-conflicted", true),
    ('d', "max-num-untracked", true),
    ('m', "dirty-max-index-size", true),
    ('e', "recurse-untracked-dirs", false),
    ('U', "ignore-status-show-untracked-files", false),
    ('W', "ignore-bash-show-untracked-files", false),
    ('D', "ignore-bash-show-dirty-state", false),
];

fn apply(opts: &mut Options, short: char, arg: Option<&str>) {
    let arg = arg.unwrap_or("");
    match short {
        'h' => {
            print!("{USAGE}");
            std::process::exit(0);
        }
        'V' => {
            println!("{VERSION}");
            std::process::exit(0);
        }
        'G' => check_version_glob(arg),
        'l' => opts.lock_fd = parse_int(arg),
        'p' => opts.parent_pid = parse_int(arg),
        'v' => {
            opts.log_level =
                Level::parse(arg).unwrap_or_else(|| die(format_args!("invalid log level: {arg}")));
        }
        'r' => {
            let secs = parse_long(arg);
            opts.repo_ttl = u64::try_from(secs).ok().map(Duration::from_secs);
        }
        't' => {
            let n = parse_long(arg);
            if n <= 0 {
                die(format_args!("invalid number of threads: {n}"));
            }
            opts.num_threads = n as usize;
        }
        'z' => opts.limits.max_commit_summary_length = parse_size(arg),
        's' => opts.limits.max_num_staged = parse_size(arg),
        'u' => opts.limits.max_num_unstaged = parse_size(arg),
        'c' => opts.limits.max_num_conflicted = parse_size(arg),
        'd' => opts.limits.max_num_untracked = parse_size(arg),
        'm' => opts.limits.dirty_max_index_size = parse_size(arg),
        'e' => opts.limits.recurse_untracked_dirs = true,
        'U' => opts.limits.ignore_status_show_untracked_files = true,
        'W' => opts.limits.ignore_bash_show_untracked_files = true,
        'D' => opts.limits.ignore_bash_show_dirty_state = true,
        _ => unreachable!("option -{short} is in SPEC but not handled"),
    }
}

/// Parses arguments the way `getopt_long` does for the original option table. Exits the process
/// on `--help`, `--version`, version mismatch and malformed input.
pub fn parse(args: impl IntoIterator<Item = String>) -> Options {
    let mut opts = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            if let Some(extra) = args.next() {
                die(format_args!("unexpected positional argument: {extra}"));
            }
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (long, None),
            };
            // Like getopt_long, accept an exact name or an unambiguous prefix.
            let exact = SPEC.iter().find(|(_, l, _)| *l == name);
            let spec = exact.or_else(|| {
                let mut matches = SPEC.iter().filter(|(_, l, _)| l.starts_with(name));
                match (matches.next(), matches.next()) {
                    (Some(spec), None) if !name.is_empty() => Some(spec),
                    _ => None,
                }
            });
            let Some(&(short, long_name, takes_arg)) = spec else {
                die(format_args!("gitstatusd: unrecognized option '--{name}'"));
            };
            let value = match (takes_arg, inline) {
                (true, Some(v)) => Some(v),
                (true, None) => Some(args.next().unwrap_or_else(|| {
                    die(format_args!(
                        "gitstatusd: option '--{long_name}' requires an argument"
                    ))
                })),
                (false, None) => None,
                (false, Some(_)) => die(format_args!(
                    "gitstatusd: option '--{long_name}' doesn't allow an argument"
                )),
            };
            apply(&mut opts, short, value.as_deref());
        } else if arg.len() > 1 && arg.starts_with('-') {
            let cluster = &arg[1..];
            for (pos, c) in cluster.char_indices() {
                let Some(&(short, _, takes_arg)) = SPEC.iter().find(|(s, _, _)| *s == c) else {
                    die(format_args!("gitstatusd: invalid option -- '{c}'"));
                };
                if !takes_arg {
                    apply(&mut opts, short, None);
                    continue;
                }
                let rest = &cluster[pos + c.len_utf8()..];
                let value = if rest.is_empty() {
                    args.next().unwrap_or_else(|| {
                        die(format_args!(
                            "gitstatusd: option requires an argument -- '{c}'"
                        ))
                    })
                } else {
                    rest.to_owned()
                };
                apply(&mut opts, short, Some(&value));
                break;
            }
        } else {
            die(format_args!("unexpected positional argument: {arg}"));
        }
    }
    opts
}
