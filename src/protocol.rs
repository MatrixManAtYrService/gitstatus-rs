//! The gitstatusd wire protocol: requests on stdin, responses on stdout.
//!
//! Records are separated by ascii 30 (record separator), fields within a record by ascii 31
//! (unit separator).

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::log;

pub const FIELD_SEP: u8 = 31;
pub const MSG_SEP: u8 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: Vec<u8>,
    pub dir: PathBuf,
    /// The directory is GIT_DIR itself; don't search for the repository.
    pub from_dotgit: bool,
    /// Whether to compute everything that requires reading the index.
    pub diff: bool,
}

impl std::fmt::Display for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} for {:?}",
            String::from_utf8_lossy(&self.id),
            self.dir
        )?;
        if self.from_dotgit {
            f.write_str(" [from-dotgit]")?;
        }
        if !self.diff {
            f.write_str(" [no-diff]")?;
        }
        Ok(())
    }
}

pub fn parse_request(msg: &[u8]) -> Result<Request, String> {
    let malformed = || format!("Malformed request: {:?}", String::from_utf8_lossy(msg));
    let mut fields = msg.splitn(3, |b| *b == FIELD_SEP);
    let id = fields.next().ok_or_else(malformed)?.to_vec();
    let mut dir = fields.next().ok_or_else(malformed)?;
    let from_dotgit = dir.first() == Some(&b':');
    if from_dotgit {
        dir = &dir[1..];
    }
    let diff = match fields.next() {
        None => true,
        Some(b"0") => true,
        Some(b"1") => false,
        Some(_) => return Err(malformed()),
    };
    Ok(Request {
        id,
        dir: PathBuf::from(OsString::from_vec(dir.to_vec())),
        from_dotgit,
        diff,
    })
}

pub enum Event {
    Request(Request),
    /// No request arrived within a second.
    Idle,
    /// A request arrived but couldn't be parsed. It gets no response.
    Malformed,
}

pub struct RequestReader {
    fd: i32,
    lock_fd: i32,
    parent_pid: i32,
    buf: Vec<u8>,
}

fn is_locked_fd(fd: i32) -> bool {
    let mut flock: libc::flock = unsafe { std::mem::zeroed() };
    flock.l_type = libc::F_RDLCK as _;
    flock.l_whence = libc::SEEK_SET as _;
    if unsafe { libc::fcntl(fd, libc::F_GETLK, &mut flock) } == -1 {
        let err = std::io::Error::last_os_error();
        log!(Fatal, "fcntl(F_GETLK) failed on fd {fd}: {err}");
        std::process::exit(1);
    }
    flock.l_type != libc::F_UNLCK as _
}

impl RequestReader {
    pub fn new(fd: i32, lock_fd: i32, parent_pid: i32) -> Self {
        assert_ne!(fd, lock_fd, "lock fd must differ from the request fd");
        RequestReader {
            fd,
            lock_fd,
            parent_pid,
            buf: Vec::new(),
        }
    }

    fn take_message(&mut self) -> Option<Event> {
        let eol = self.buf.iter().position(|b| *b == MSG_SEP)?;
        let msg: Vec<u8> = self.buf.drain(..=eol).collect();
        Some(match parse_request(&msg[..eol]) {
            Ok(req) => Event::Request(req),
            Err(err) => {
                log!(Error, "{err}");
                Event::Malformed
            }
        })
    }

    /// Blocks for at most one second waiting for the next request. Exits the process on EOF and
    /// when the parent is detected to be gone.
    pub fn read(&mut self) -> Event {
        if let Some(event) = self.take_message() {
            return event;
        }
        loop {
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let n = unsafe { libc::poll(&mut pfd, 1, 1000) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                log!(Fatal, "poll failed: {err}");
                std::process::exit(1);
            }
            if n == 0 {
                if self.lock_fd >= 0 && !is_locked_fd(self.lock_fd) {
                    log!(Info, "Lock on fd {} is gone. Exiting.", self.lock_fd);
                    std::process::exit(0);
                }
                if self.parent_pid >= 0 && unsafe { libc::kill(self.parent_pid, 0) } != 0 {
                    log!(
                        Info,
                        "Unable to send signal 0 to {}. Exiting.",
                        self.parent_pid
                    );
                    std::process::exit(0);
                }
                return Event::Idle;
            }

            let mut chunk = [0u8; 4096];
            let n = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                log!(Fatal, "read failed: {err}");
                std::process::exit(1);
            }
            if n == 0 {
                log!(Info, "EOF. Exiting.");
                std::process::exit(0);
            }
            self.buf.extend_from_slice(&chunk[..n as usize]);
            if let Some(event) = self.take_message() {
                return event;
            }
        }
    }
}

/// Appends `s` with everything that isn't printable ASCII or a high byte replaced by '?', so
/// that field values can never contain protocol separators.
fn safe_print(out: &mut Vec<u8>, s: &[u8]) {
    out.extend(s.iter().map(|&c| {
        if c > 127 || (0x20..=0x7e).contains(&c) {
            c
        } else {
            b'?'
        }
    }));
}

/// Writes a response. `fields` of `None` means "not a git repo" (or a failed request).
pub fn write_response(id: &[u8], fields: Option<&[Vec<u8>]>) {
    let mut out = Vec::with_capacity(512);
    safe_print(&mut out, id);
    out.push(FIELD_SEP);
    match fields {
        None => out.push(b'0'),
        Some(fields) => {
            out.push(b'1');
            for field in fields {
                out.push(FIELD_SEP);
                safe_print(&mut out, field);
            }
        }
    }
    out.push(MSG_SEP);
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&out)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        // Nobody is listening anymore.
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests() {
        let req = parse_request(b"id\x1f/some/dir").unwrap();
        assert_eq!(req.id, b"id");
        assert_eq!(req.dir, PathBuf::from("/some/dir"));
        assert!(!req.from_dotgit);
        assert!(req.diff);

        let req = parse_request(b"\x1f:/some/dir/.git\x1f1").unwrap();
        assert_eq!(req.id, b"");
        assert_eq!(req.dir, PathBuf::from("/some/dir/.git"));
        assert!(req.from_dotgit);
        assert!(!req.diff);

        assert!(parse_request(b"id\x1f/dir\x1f0").unwrap().diff);
        assert!(parse_request(b"no separator").is_err());
        assert!(parse_request(b"id\x1f/dir\x1f2").is_err());
        assert!(parse_request(b"id\x1f/dir\x1f0\x1fextra").is_err());
    }

    #[test]
    fn sanitizes_output() {
        let mut out = Vec::new();
        safe_print(&mut out, b"a\x1fb\x1ec\n\xc3\xa9~");
        assert_eq!(out, b"a?b?c?\xc3\xa9~");
    }
}
