//! gitstatusd: prints machine-readable status of the git repos for directories in stdin.
//!
//! A Rust port of <https://github.com/romkatv/gitstatus> built on gitoxide. It speaks the same
//! protocol as the original so that the existing shell bindings work unchanged.

mod logging;
mod options;
mod protocol;
mod repo_cache;
mod staged;
mod status;
mod untracked;

use protocol::Event;

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let opts = options::parse(args.iter().skip(1).cloned());
    logging::set_min_level(opts.log_level);
    for (i, arg) in args.iter().enumerate() {
        log!(Info, "argv[{i}]: {arg:?}");
    }

    let mut reader =
        protocol::RequestReader::new(libc::STDIN_FILENO, opts.lock_fd, opts.parent_pid);
    let mut cache = repo_cache::RepoCache::default();

    loop {
        match reader.read() {
            Event::Request(req) => {
                log!(Info, "Processing request: {req}");
                let started = std::time::Instant::now();
                let fields = match status::process(&opts, &mut cache, &req) {
                    Ok(fields) => fields,
                    Err(err) => {
                        log!(Error, "Error processing request: {req}: {err}");
                        None
                    }
                };
                match &fields {
                    Some(_) => log!(Info, "Replying with git status"),
                    None => log!(Info, "Replying without git status"),
                }
                protocol::write_response(&req.id, fields.as_deref());
                log!(Info, "Timing for: request: {:?}", started.elapsed());
            }
            Event::Idle => {
                if let Some(ttl) = opts.repo_ttl {
                    cache.free(ttl);
                }
            }
            Event::Malformed => {}
        }
    }
}
