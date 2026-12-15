//! Remote-control channel (dev / on-device testing): a FIFO the event loop drains
//! once per frame, so a key token written from another machine — `echo down >
//! /tmp/plxnative-remote` over SSH — drives the UI exactly like the physical remote.
//!
//! Why in-app instead of injecting system input: on this webOS 4.5 build the wayland
//! compositor (`surface-manager`) opens a FIXED set of evdev nodes at boot (the RCU /
//! Magic-Remote devices) and does not pick up hotplugged or `uinput` devices, so an
//! external virtual keyboard never reaches our SDL surface; and LG's
//! `com.webos.service.tv.keymanager/createKeyEvent` injects into the webOS web-app key
//! layer, not the wayland path we read. The reliable path is therefore in-app: read a
//! token here, and let `app.rs` synthesize the SDL key event so the ONE real key
//! handler runs unchanged. This mirrors the existing `/tmp/plxnative-*` dev-trigger
//! design; `tools/stream-screen.py` is the host-side driver. Boot-neutral: the FIFO is
//! excluded from `automated_boot`, so its presence never changes the boot flow.

use libc::c_void;
#[cfg(any(feature = "devtriggers", test))]
use std::fs::{File, OpenOptions};
#[cfg(any(feature = "devtriggers", test))]
use std::io::{self, ErrorKind};
#[cfg(any(feature = "devtriggers", test))]
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
#[cfg(any(feature = "devtriggers", test))]
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::io::RawFd;
#[cfg(any(feature = "devtriggers", test))]
use std::path::Path;

#[cfg(any(feature = "devtriggers", test))]
const FIFO_NAME: &std::ffi::CStr = c"plxnative-remote";

pub struct Remote {
    fd: RawFd,
    /// Bytes read but not yet terminated by whitespace — an unfinished token held
    /// across frames (a host write can be split over two reads).
    buf: String,
}

#[cfg(feature = "devtriggers")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HangProbe {
    ms: u64,
    raw: bool,
}

#[cfg(feature = "devtriggers")]
impl HangProbe {
    pub(crate) fn parse(token: &str) -> Option<Self> {
        let (ms, raw) = if let Some(ms) = token.strip_prefix("hang:") {
            (ms, false)
        } else {
            (token.strip_prefix("hang-raw:")?, true)
        };
        if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            ms: ms.parse::<u64>().ok()?.min(5000),
            raw,
        })
    }

    pub(crate) fn run(self) {
        let _guard = if self.raw {
            None
        } else {
            Some(plx_base::task::assert_may_block(
                const { &plx_base::task::BlockingLabel::new("dev hang probe") },
            ))
        };
        std::thread::sleep(std::time::Duration::from_millis(self.ms));
    }
}

impl Remote {
    #[cfg(all(test, feature = "devtriggers", feature = "sim"))]
    pub(crate) fn buffered_for_test(tokens: &str) -> Self {
        Self { fd: -1, buf: tokens.to_owned() }
    }

    /// Create + open the control FIFO non-blocking. `O_RDWR` keeps a writer end open
    /// on our side so reads never hit EOF between host writes (the standard self-pipe
    /// trick). Returns `None` on any failure — the app then just runs without a remote:
    /// silently when the feature is off (the expected case in a release build), with a
    /// logged errno when the FIFO itself could not be opened.
    pub fn open() -> Option<Remote> {
        #[cfg(not(feature = "devtriggers"))]
        {
            None
        }
        #[cfg(feature = "devtriggers")]
        {
            let root = plx_base::paths::runtime_dir();
            match Self::open_in(root) {
                Ok(remote) => Some(remote),
                Err(err) => {
                    plx_base::eventlog::log(&format!(
                        "remote: open {}/{} failed ({err}) — no remote control this run",
                        root.display(),
                        FIFO_NAME.to_string_lossy()
                    ));
                    None
                }
            }
        }
    }

    #[cfg(any(feature = "devtriggers", test))]
    fn open_in(root: &Path) -> io::Result<Self> {
        let uid = unsafe { libc::geteuid() };
        let root = root.components().as_path();
        #[cfg(target_os = "macos")]
        let root = if root == Path::new("/tmp") {
            Path::new("/private/tmp")
        } else {
            root
        };
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)?;
        let meta = dir.metadata()?;
        // Keep the existing path: TV tools write as root into a shared sticky runtime root;
        // simulator tools run as the app's uid. Only root or this uid may control the directory,
        // and a writable shared directory needs the sticky bit to protect the app's FIFO name.
        if (meta.uid() != uid && meta.uid() != 0)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(io::Error::new(ErrorKind::PermissionDenied, "unsafe remote runtime directory"));
        }

        let dirfd = dir.as_raw_fd();
        let name = FIFO_NAME.as_ptr();
        if unsafe { libc::mkfifoat(dirfd, name, 0o600) } != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        // Validate the opened object, even after successful creation. Don't chmod a legacy FIFO:
        // unauthorized readers or writers could already hold it open.
        let fd = unsafe {
            libc::openat(
                dirfd,
                name,
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NOCTTY,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        if !meta.file_type().is_fifo() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "expected an app-owned FIFO with mode 0600",
            ));
        }
        Ok(Self { fd: file.into_raw_fd(), buf: String::new() })
    }

    /// Drain all pending bytes and call `f` once per complete whitespace-delimited
    /// token. A trailing partial token (no terminating whitespace yet) is retained for
    /// the next frame so a split write is never mis-parsed.
    pub fn drain(&mut self, mut f: impl FnMut(&str)) {
        let mut tmp = [0u8; 512];
        loop {
            let n = unsafe { libc::read(self.fd, tmp.as_mut_ptr() as *mut c_void, tmp.len()) };
            if n <= 0 {
                break; // EAGAIN (empty) or error → nothing more this frame
            }
            self.buf
                .push_str(&String::from_utf8_lossy(&tmp[..n as usize]));
            if (n as usize) < tmp.len() {
                break;
            }
        }
        if self.buf.is_empty() {
            return;
        }
        // Everything up to and including the last whitespace is complete; the tail is
        // an unterminated token to carry over.
        //
        // ASCII whitespace SPECIFICALLY, not `char::is_whitespace`. The split below slices the
        // buffer at `i` and `i + 1` — byte indices — which is only a char boundary when the
        // matched separator is ONE byte long. `char::is_whitespace` also matches U+00A0, U+2028,
        // U+3000 and friends, and `rfind` reports the byte index where such a char STARTS, so
        // both `buf[..=i]` and `buf[i + 1..]` landed mid-codepoint and panicked, unwinding
        // out of the SDL loop and taking the app down.
        //
        // Restricting the SEPARATOR search to ASCII loses nothing: the protocol is ASCII tokens
        // by construction (`app.rs::remote_token_key` matches `up`/`down`/`ok`/`back`/… and the
        // `ck:X,Y` pointer form, and `tools/stream-screen.py` only ever writes those, one per
        // `\n`). Note the `split_whitespace` below is deliberately left Unicode-aware: it
        // operates on a `&str` and never indexes it, so a stray NBSP *between* two tokens still
        // separates them correctly once an ASCII newline terminates the run.
        match self.buf.rfind(|c: char| c.is_ascii_whitespace()) {
            Some(i) => {
                let ready = self.buf[..=i].to_string();
                self.buf = self.buf[i + 1..].to_string();
                for tok in ready.split_whitespace() {
                    f(tok);
                }
            }
            None => {} // no complete token yet — keep buffering
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

// ---------------------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_fifo_requires_a_safe_directory_and_an_owner_only_fifo() {
        use std::io::Write;
        use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};

        struct TestDir(std::path::PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let root = TestDir(std::env::temp_dir().join(format!("plx-command-fifo-{}", std::process::id())));
        std::fs::DirBuilder::new().mode(0o700).create(&root.0).unwrap();
        let dir = root.0.join("runtime");
        std::fs::create_dir(&dir).unwrap();
        let set_mode = |path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        set_mode(dir.as_path(), 0o777);
        assert!(Remote::open_in(&dir).is_err());
        set_mode(dir.as_path(), 0o775);
        assert!(Remote::open_in(&dir).is_err());
        set_mode(dir.as_path(), 0o700);
        drop(Remote::open_in(&dir).unwrap());
        set_mode(dir.as_path(), 0o1777);
        let path = dir.join(FIFO_NAME.to_str().unwrap());
        assert!(path.exists());

        drop(Remote::open_in(&dir).unwrap()); // the next boot can reuse it
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let mut remote = Remote::open_in(&dir).unwrap();
        let mut writer = OpenOptions::new().write(true)
            .custom_flags(libc::O_NONBLOCK).open(&path).unwrap();
        writer.write_all(b"down\n").unwrap();
        let mut tokens = Vec::new();
        remote.drain(|token| tokens.push(token.to_owned()));
        assert_eq!(tokens, ["down"]);
        drop((writer, remote));

        set_mode(path.as_path(), 0o644); // legacy FIFO
        assert!(Remote::open_in(&dir).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"down\n").unwrap();
        set_mode(path.as_path(), 0o600);
        assert!(Remote::open_in(&dir).is_err());
        std::fs::remove_file(&path).unwrap();

        drop(Remote::open_in(&dir).unwrap());
        let target = dir.join("target");
        std::fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(Remote::open_in(&dir).is_err());
        std::fs::rename(&target, &path).unwrap();
        let alias = root.0.join("alias");
        symlink(&dir, &alias).unwrap();
        assert!(Remote::open_in(&alias).is_err());
        let trailing_alias = std::path::PathBuf::from(format!("{}/", alias.display()));
        assert!(Remote::open_in(&trailing_alias).is_err());
    }

    #[cfg(feature = "devtriggers")]
    #[test]
    fn hang_probe_parses_and_clamps_milliseconds() {
        for (prefix, raw) in [("hang:", false), ("hang-raw:", true)] {
            for (input, ms) in [
                ("0", 0),
                ("1", 1),
                ("0050", 50),
                ("5000", 5000),
                ("5001", 5000),
                ("18446744073709551615", 5000),
            ] {
                assert_eq!(
                    HangProbe::parse(&format!("{prefix}{input}")),
                    Some(HangProbe { ms, raw })
                );
            }
            for bad in [
                "",
                "-1",
                "+1",
                "1.0",
                "1ms",
                " 1",
                "1 ",
                "1:2",
                "abc",
                "１",
                "18446744073709551616",
            ] {
                assert_eq!(HangProbe::parse(&format!("{prefix}{bad}")), None);
            }
        }
        for bad in ["hang", "hang-raw", "hangraw:1", "HANG:1", "up", "xhang:1"] {
            assert_eq!(HangProbe::parse(bad), None);
        }
    }

    #[cfg(feature = "devtriggers")]
    #[test]
    fn drain_passes_hang_probes_through_without_running_them() {
        let _frame = plx_base::task::FrameScope::enter();
        let (tokens, tail) = drain_buffer("down\nhang:1\nhang-raw:1\nup\n");
        assert_eq!(tokens, ["down", "hang:1", "hang-raw:1", "up"]);
        assert!(tail.is_empty());
    }

    /// Run `drain` over a pre-loaded buffer with **no FIFO**: fd = -1 makes the `read(2)` fail
    /// with EBADF on the first call, so `drain` falls straight through to the tokenizer — which
    /// is the half under test. (`Drop` then `close(-1)`s, which is a harmless EBADF too.)
    /// Returns the tokens it emitted and the tail it kept for the next frame.
    fn drain_buffer(pre: &str) -> (Vec<String>, String) {
        let mut r = Remote {
            fd: -1,
            buf: pre.to_string(),
        };
        let mut out = Vec::new();
        r.drain(|t| out.push(t.to_string()));
        (out, r.buf.clone())
    }

    /// Regression: the separator search was `char::is_whitespace`, whose match can be several
    /// bytes wide, while the split that follows is by BYTE index — so any multi-byte whitespace
    /// sliced through the middle of a codepoint and panicked, out of the SDL loop, taking the
    /// app with it. U+00A0 arrives from an ordinary copy-paste and U+3000 from a CJK keyboard,
    /// so a host paste can deliver multi-byte whitespace without any bug in the driver.
    ///
    /// The trailing-NBSP case is the exact panic: `rfind` returned the index where the NBSP
    /// STARTS, and `buf[..=i]` then cut between its two bytes.
    #[test]
    fn a_multibyte_whitespace_does_not_panic_the_tokenizer() {
        for pre in ["down\u{a0}", "\u{3000}", "ok\u{2028}", "up\u{a0}\u{3000}"] {
            let (toks, tail) = drain_buffer(pre);
            assert!(
                toks.is_empty(),
                "{pre:?}: no ASCII terminator, so nothing is complete yet"
            );
            assert_eq!(
                tail, pre,
                "{pre:?}: the unterminated tail must be carried over intact"
            );
        }
    }

    /// …and once an ASCII terminator does arrive, a multi-byte whitespace sitting BETWEEN two
    /// tokens still separates them: the ready slice is handed to `split_whitespace`, which is
    /// Unicode-aware and never indexes, so restricting only the *search* to ASCII costs nothing.
    #[test]
    fn a_multibyte_whitespace_between_tokens_still_separates_them() {
        let (toks, tail) = drain_buffer("up\u{a0}ok\n");
        assert_eq!(toks, ["up", "ok"]);
        assert!(tail.is_empty(), "a newline-terminated write leaves no tail");
    }

    /// The ordinary protocol, unchanged: complete tokens fire, the unterminated tail waits for
    /// the next frame (a host write can be split across two reads).
    #[test]
    fn complete_tokens_fire_and_a_partial_one_is_held_over() {
        let (toks, tail) = drain_buffer("down ok\r\nck:100,200\nle");
        assert_eq!(toks, ["down", "ok", "ck:100,200"]);
        assert_eq!(
            tail, "le",
            "the partial token must survive to be completed next frame"
        );
    }
}
