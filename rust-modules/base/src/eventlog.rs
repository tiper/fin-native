//! **The event log** — `/tmp/plxnative-events.log` on the television, the app's one support channel.
//!
//! [`log`] is the ONE sink every module writes through; [`redact_tokens`] and [`scrub`] are the
//! guards every line passes on the way, and [`ring`] is the lab's tap; [`set_tap`] is the platform's (a network exit, so it takes only the lines the full
//! [`scrub::scrub`] pass keeps). It lives in the base layer
//! (docs/module-layers.md) and names nothing outside itself but `paths`, so any module may log
//! without naming the application, and the log closes no module cycle. It
//! used to be `log` in `lib.rs`, and reaching the lab ring through `lab` from there put every
//! caller above the whole app in the module graph.

/// The redaction pass every line takes before the file write ([`scrub::scrub_local`]), and the
/// stricter one a Cloud Lab upload takes ([`scrub::scrub`]). **Ungated**: its assertions must run in
/// the default `make check`. See the module's doc for why there are two exits and why only the
/// remote one may drop a line.
pub mod scrub;
/// The bounded in-memory record ring, tapped by [`log`] one call below the redaction. Behind the
/// lab feature: a build without it has nothing to put in a ring.
#[cfg(feature = "lab-diagnostics")]
pub mod ring;

/// Strip any PMS/plex.tv token from a line bound for the event log.
///
/// **This is a backstop, not the policy.** The policy is that no call site formats a URL into a log
/// line at all — but that policy was violated for months by one `-> {url}` in `route::retranscode`,
/// reached by an ordinary audio-track switch, and the app's whole support channel is "send us
/// `/tmp/plxnative-events.log`". So the class is closed HERE, where every line passes, rather than
/// at the call sites, where the next one is one `format!` away from re-opening it.
///
/// Matches the parameter name rather than the value: the token is a short unstructured alphanumeric
/// with no distinguishing shape, so it cannot be recognised on its own — but it only ever reaches a
/// string as `X-Plex-Token=…`, appended by the single choke point in `plex::client`. The value runs
/// to the next `&` or whitespace, i.e. the end of that query parameter.
///
/// Cheap by construction: the `find` is a no-op scan for the overwhelming majority of lines, and
/// the log is written a few times a second at most, never per frame.
pub fn redact_tokens(m: &str) -> std::borrow::Cow<'_, str> {
    const KEY: &str = "X-Plex-Token=";
    if !m.contains(KEY) {
        return std::borrow::Cow::Borrowed(m);
    }
    let mut out = String::with_capacity(m.len());
    let mut rest = m;
    while let Some(at) = rest.find(KEY) {
        out.push_str(&rest[..at + KEY.len()]);
        out.push_str("<redacted>");
        let after = &rest[at + KEY.len()..];
        // the value ends at the next query separator or any whitespace — whichever comes first
        let end = after
            .find(|c: char| c == '&' || c.is_whitespace())
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// The event log's path. One definition, because three things open this file: `log` below,
/// the simulator binary (which truncates it at startup), and `src/main.c` on the television — and
/// the last of those cannot see this module, which is what [`crate::paths::ENV_STEERABLE`] guarantees.
pub fn events_log() -> std::path::PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(path) = private::path() {
        return path;
    }
    crate::paths::in_runtime_dir(crate::paths::runtime_file::EVENTS)
}

/// Run `f` with THIS thread's event log redirected to a fresh private file, removed afterwards (also
/// when `f` panics).
///
/// **A host test that reads the log back must not read the shared one.** A host test run resolves the
/// log to the bare `/tmp/plxnative-events.log` (only the `sim` feature lets
/// `PLXNATIVE_RUNTIME_DIR` steer it, [`crate::paths::ENV_STEERABLE`]), and that file is one for the
/// whole machine: every test binary of this `make check`, and of any other checkout's, appends to
/// it. `serial()` is one process's lock. With two `make check` runs side by side,
/// `an_expired_leaf_is_logged_as_expired_not_as_a_stale_ca_store` found the OTHER run's
/// `net: curl rc=60 ... (CA store too old?)` line in its own tail and failed. The same read-back
/// is in `auth_cause_tests`.
///
/// Only the calling thread is redirected, so a line another thread logs during `f` goes to the
/// shared log; a test that needs a worker's line must have the worker log on the test thread.
/// Not nestable: the inner call replaces the outer file for its own extent.
#[cfg(any(test, feature = "test-support"))]
pub fn with_private_log<R>(f: impl FnOnce() -> R) -> R {
    private::with(f)
}

#[cfg(any(test, feature = "test-support"))]
mod private {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    thread_local! {
        static LOG: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn path() -> Option<PathBuf> {
        LOG.with(|l| l.borrow().clone())
    }

    pub(super) fn with<R>(f: impl FnOnce() -> R) -> R {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "plx-private-log-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("a private event-log directory");
        struct Restore(Option<PathBuf>, PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                LOG.with(|l| *l.borrow_mut() = self.0.take());
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let file = dir.join(crate::paths::runtime_file::EVENTS);
        let _restore = Restore(LOG.with(|l| l.borrow_mut().replace(file)), dir);
        f()
    }
}

/// A private log is private: the line lands outside the shared log, is visible through
/// `events_log()` on this thread, not on another, and the file is gone afterwards.
#[cfg(test)]
mod private_log_tests {
    use super::{events_log, log, with_private_log};

    #[test]
    fn a_private_log_stays_out_of_the_shared_one() {
        let shared = events_log();
        let (private, line, other_thread) = with_private_log(|| {
            let path = events_log();
            log("private-log-test: line one");
            let other = std::thread::spawn(events_log).join().unwrap();
            (path.clone(), std::fs::read_to_string(&path).unwrap_or_default(), other)
        });
        assert_ne!(private, shared);
        assert!(line.contains("private-log-test: line one"), "{line:?}");
        assert_eq!(other_thread, shared, "another thread keeps the shared log");
        assert!(!private.exists(), "the private log is removed afterwards");
        assert_eq!(events_log(), shared, "the redirect ends with the closure");
    }

    #[test]
    fn a_panicking_body_still_restores_the_log() {
        let shared = events_log();
        let result = std::panic::catch_unwind(|| with_private_log(|| panic!("body")));
        assert!(result.is_err());
        assert_eq!(events_log(), shared);
    }
}

/// The platform's tap. It is a once-set process global, so ONE test sets it, in the order that proves each claim: no
/// tap, nothing changes; the tap, the scrubbed text; a second set, refused. Every other test in the process logs
/// freely afterwards, and the tap ignores any line that does not carry this test's marker.
#[cfg(test)]
mod tap_tests {
    use super::{events_log, log, set_tap, tap_refused, with_private_log};
    use std::sync::Mutex;

    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LATE: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn collect(line: &str) {
        if line.contains("tap-test:") {
            SEEN.lock().unwrap().push(line.to_string());
        }
    }

    fn collect_late(line: &str) {
        LATE.lock().unwrap().push(line.to_string());
    }

    #[test]
    fn the_tap_sees_the_scrubbed_line_and_a_second_set_is_refused() {
        with_private_log(|| {
            log("tap-test: before the tap X-Plex-Token=BEFOREQQ77");
            assert!(SEEN.lock().unwrap().is_empty(), "no tap is set, so nothing was handed anywhere");
            let file = std::fs::read_to_string(events_log()).unwrap();
            assert!(file.contains("tap-test: before the tap"), "and the file got the line as it always does: {file:?}");

            assert!(set_tap(collect).is_ok(), "the first set is accepted");
            log("tap-test: planted GET /x?X-Plex-Token=SECRETQQ99 ok");
            {
                let seen = SEEN.lock().unwrap();
                assert_eq!(seen.len(), 1, "{seen:?}");
                assert!(seen[0].contains("X-Plex-Token=<redacted> ok"), "the tap saw the redacted form: {:?}", seen[0]);
                assert!(!seen[0].contains("SECRETQQ99"), "{:?}", seen[0]);
            }
            let file = std::fs::read_to_string(events_log()).unwrap();
            assert!(file.contains("X-Plex-Token=<redacted> ok") && !file.contains("SECRETQQ99"), "{file:?}");

            let refused_before = tap_refused();
            log("tap-test: auth ok, Bearer eyJhbGciOi.abc");
            let file = std::fs::read_to_string(events_log()).unwrap();
            assert!(file.contains("tap-test: auth ok, Bearer"), "the file keeps a line the network exit refuses: {file:?}");
            assert_eq!(SEEN.lock().unwrap().len(), 1, "but the tap was not handed it: {:?}", SEEN.lock().unwrap());
            assert!(tap_refused() > refused_before, "and the refusal was counted");

            assert!(set_tap(collect_late).is_err(), "a second set is refused");
            log("tap-test: after the refused set");
            assert_eq!(SEEN.lock().unwrap().len(), 2, "the first tap is still the one called");
            assert!(LATE.lock().unwrap().is_empty(), "the refused tap was never called");
        });
    }
}

/// The creation mode of the event log and its two siblings (`plxnative-crash.log`, `plxnative-stderr.log`,
/// which `src/main.c`'s `open_fd_log` opens at the same mode): owner read/write, the app's own
/// group (gid 5000 on the television) read, nothing for anyone else.
///
/// **Group read, not 0600, so a Developer Mode user can fetch it.** A television that is not
/// rooted gives its owner one tool, webOS Dev Manager, and it reads files as an unprivileged user
/// that is in the app's group but is not the app's uid; at 0600 the logs were unreadable to the one
/// person who needs them. `plxnative-diag.log` has always shipped 0640 for the same reason.
///
/// **Why that is acceptable where 0644 in the shared, mode-1777 `/tmp` was not** (the 2026-08-29
/// closed entry in `docs/distribution.md`): "other" still gets nothing, and the content is no
/// longer what it was — [`log`] passes every line through [`scrub::scrub_local`] before the write.
/// What stays open is that another native app in gid 5000 on the same television can read these
/// files; `docs/distribution.md` §6.9 states that residual risk and the audit behind it.
const LOG_MODE: u32 = 0o640;

/// Open a log sink for append with permissions capped at [`LOG_MODE`] — **the one open discipline every Rust-side sink
/// goes through** (the event log below and the panic hook's crash log in `app::boot`), the twin of
/// `src/main.c`'s `open_fd_log`. The path is in the shared, sticky `/tmp`, so the open is a
/// security boundary and refuses, with the file untouched:
///
/// * a symlink (`O_NOFOLLOW`);
/// * anything that is not a regular file, or is not owned by this process's uid;
/// * **a file with more than one link** (`st_nlink != 1`). A co-resident app in the same gid that
///   can link names in `/tmp` can `link(2)` one of OUR 0600 files — the `auth.json` session
///   fallback sits in the same runtime directory — onto a sink name when `fs.protected_hardlinks`
///   is off. Appending through that second name would corrupt the original file.
///
/// Only a successful exclusive create proves this file is a new log. Set its mode explicitly to
/// account for the umask. Existing files can only lose permission bits: in a mutable runtime
/// directory an existing name can point to a renamed private file with one link and the right uid.
pub fn open_log_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    open_log_append_checked(path, None)
}

/// Open a support log at 0640 on exclusive creation if its group is the app's effective group.
/// A new file starts at 0600 because the filesystem may inherit its group from the parent
/// directory, and an existing file can only lose permission bits.
pub fn open_app_group_log_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    open_log_append_checked(path, Some(unsafe { libc::getegid() }))
}

fn open_log_append_checked(
    path: &std::path::Path,
    group: Option<u32>,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let open = |create: bool| {
        let mut options = std::fs::OpenOptions::new();
        options.append(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        if create {
            options.create_new(true).mode(if group.is_some() { 0o600 } else { LOG_MODE });
        }
        options.open(path)
    };
    let (file, created) = match open(false) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match open(true) {
            // Lost a race to another creator (the C shim, a second thread): check that file instead.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (open(false)?, false),
            other => (other?, true),
        },
        other => (other?, false),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || group.is_some_and(|gid| meta.gid() != gid)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unsafe log sink",
        ));
    }
    let current = meta.mode() & 0o7777;
    let mode = if created { LOG_MODE } else { current & LOG_MODE };
    if current != mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(file)
}

/// Append one complete record with one [`std::io::Write::write`] call. The event log has several
/// independently opened `O_APPEND` descriptors; formatting the line and newline separately lets
/// another thread append between them, gluing two otherwise valid records together.
fn write_log_line(writer: &mut impl std::io::Write, line: &str) -> std::io::Result<()> {
    let mut record = Vec::with_capacity(line.len() + 1);
    record.extend_from_slice(line.as_bytes());
    record.push(b'\n');
    match writer.write(&record)? {
        written if written == record.len() => Ok(()),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::WriteZero,
            "partial event-log record",
        )),
    }
}

/// Append one complete, newline-terminated record to the log sink at `path`: [`open_log_append`]'s
/// discipline, then [`write_log_line`]'s single `write`. The ONE way a Rust-side sink is written,
/// shared by [`log`] and the panic hook's crash log (`app::boot`), so no sink is opened with less
/// care than the event log. The caller passes the line already redacted
/// ([`scrub::scrub_local`]); this adds no scrubbing of its own.
pub fn append_record(path: &std::path::Path, line: &str) -> std::io::Result<()> {
    write_log_line(&mut open_log_append(path)?, line)
}

/// Append one line to the on-device event log (`/tmp/plxnative-events.log`) — the primary debugging
/// surface (`make run` fetches it). The ONE shared sink; modules bring it in as `use crate::eventlog::log;`.
///
/// Every line goes through [`redact_tokens`] first — see its doc for why the guard lives here.
pub fn log(m: &str) {
    // Through the instance root, not a literal: several host simulators run at once, and one
    // shared event log would interleave their lines into something no run can be graded from.
    // On the television the root is `/tmp`, so this is byte-for-byte the path it always was —
    // `make run`, `tests/run.py` and every skill recipe still read the same file.
    let p = events_log();
    // The FULL local pass, not just the token backstop: identities, hostnames and bare
    // addresses are rewritten before anything reaches the disk. `scrub_local` never DROPS a line —
    // see its doc for why the network exit may and this one may not.
    let line = crate::eventlog::scrub::scrub_local(m);
    // The lab ring taps the log HERE, one call below the redaction, so it is by construction a
    // strict subset of the file every other tool reads and inherits the credential backstop above.
    // Compiled out without the `lab-diagnostics` feature — see `lab`.
    #[cfg(feature = "lab-diagnostics")]
    crate::eventlog::ring::record(&line);
    // The platform's tap is a NETWORK exit (the hosted platform's datagram sender), so it gets the line only when the
    // network exit would keep it: `scrub_local` keeps a line the full pass refuses, and that line stays in the file
    // (the append below is unchanged) but is not handed on, and is counted ([`tap_refused`]). It does its own IO;
    // this only hands it the text.
    if let Some(tap) = TAP.get() {
        if scrub::still_looks_secret(&line) {
            TAP_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            tap(&line);
        }
    }
    let _ = append_record(&p, &line);
}

/// The platform's log tap: a plain function [`log`] calls with the lines the network exit keeps, once set.
static TAP: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Lines the tap was NOT handed because the network exit refuses them ([`scrub::still_looks_secret`]), counted as the
/// upload counts its refusals.
static TAP_REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many lines were kept from the tap since it was set, because the network exit would refuse them. They are in the
/// file all the same.
pub fn tap_refused() -> u64 {
    TAP_REFUSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Install the log tap, once per process. A platform whose log is not the file at [`events_log`]
/// (a hosted one, whose files nobody can fetch) sets it before it runs the application, and
/// forwards each line where it can be read.
///
/// **The tap is a remote exit, so it gets the network exit's rule: rewrite or refuse** (`scrub`'s module doc). It receives
/// the line after [`scrub::scrub_local`], and only when [`scrub::still_looks_secret`], the full pass's own refuse
/// decision, keeps it; a line the full pass would drop (a bare `Bearer` token, which `scrub_local` rewrites no
/// further) reaches the file but never the tap, and is counted in [`tap_refused`]. So what it sees is a subset of the
/// file, never more, and it inherits every redaction. It runs on whichever
/// thread logged, inside [`log`], so it must be quick, must not block and must not log (that
/// would re-enter it): a failure it cannot report it drops. The base does no IO for it: any
/// socket or file is the platform's own.
///
/// A second call is refused with the function it tried to install, and the first stays: one
/// platform per process, and a late set must not swap the channel under running threads.
pub fn set_tap(tap: fn(&str)) -> Result<(), fn(&str)> {
    TAP.set(tap)
}

/// The log's credential backstop. These run on the pure function, so they need no filesystem.
#[cfg(test)]
mod redact_tests {
    use super::redact_tokens;

    /// The exact line that shipped: a transcode URL with the token appended last.
    #[test]
    fn a_token_at_the_end_of_a_url_does_not_survive() {
        let line = "retranscode rk=42 -> http://10.0.0.2:32400/video/:/transcode/universal/start.mkv?protocol=http&X-Plex-Token=aBcD1234xyzQ";
        let out = redact_tokens(line);
        assert!(!out.contains("aBcD1234xyzQ"), "token survived: {out}");
        assert!(out.contains("X-Plex-Token=<redacted>"));
        assert!(
            out.contains("start.mkv"),
            "the diagnostic half must survive"
        );
    }

    /// A token in the MIDDLE keeps the parameters after it — the redaction ends at `&`, so a line
    /// is not silently truncated from the token onward (which would hide the very fields that make
    /// the line worth logging).
    #[test]
    fn a_token_mid_url_ends_at_the_ampersand() {
        let out = redact_tokens("GET /x?X-Plex-Token=SECRET&audio=3&sub=1 ok");
        assert!(!out.contains("SECRET"));
        assert!(out.contains("audio=3") && out.contains("sub=1") && out.ends_with(" ok"));
    }

    /// More than one occurrence on one line (two URLs logged together).
    #[test]
    fn every_occurrence_is_scrubbed_not_just_the_first() {
        let out = redact_tokens("a=?X-Plex-Token=AAA b=?X-Plex-Token=BBB");
        assert!(!out.contains("AAA") && !out.contains("BBB"), "{out}");
        assert_eq!(out.matches("<redacted>").count(), 2);
    }

    /// A token at the very end of the string (no trailing separator) must not panic or be missed.
    #[test]
    fn a_token_at_end_of_line_is_scrubbed() {
        let out = redact_tokens("tail X-Plex-Token=ZZZ");
        assert_eq!(out, "tail X-Plex-Token=<redacted>");
    }

    /// The common case is untouched and allocation-free.
    #[test]
    fn an_ordinary_line_is_borrowed_unchanged() {
        let line = "feed v#12 reply=Ok";
        assert!(matches!(redact_tokens(line), std::borrow::Cow::Borrowed(_)));
        assert_eq!(redact_tokens(line), line);
    }

    /// Multi-byte content must not panic the slicing (the app logs remote tokens and item titles).
    #[test]
    fn multibyte_text_around_a_token_does_not_panic() {
        let out = redact_tokens("séance ☃ ?X-Plex-Token=Q1 — après");
        assert!(!out.contains("Q1"));
        assert!(out.contains("séance") && out.contains("après"));
    }
}

#[cfg(test)]
mod log_sink_tests {
    use super::{open_log_append, write_log_line};
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn a_support_log_with_the_wrong_group_never_gains_group_read() {
        use std::os::unix::fs::MetadataExt;
        let dir = crate::testscratch::process_dir("support-log-group");
        let path = dir.join("support.log");
        let wrong_group = std::fs::metadata(&dir).unwrap().gid().wrapping_add(1);
        let wrong_group = if wrong_group == unsafe { libc::getegid() } {
            wrong_group.wrapping_add(1)
        } else {
            wrong_group
        };
        for _ in 0..2 {
            // First create the sink and then reopen it. Neither path may grant group access.
            let error = super::open_log_append_checked(&path, Some(wrong_group)).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o077, 0);
        }
        let actual_gid = std::fs::metadata(&path).unwrap().gid();
        // Reopening an existing 0600 file even with matching group must never widen permissions.
        drop(super::open_log_append_checked(&path, Some(actual_gid)).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        // A freshly created support log with matching group upgrades its new 0600 inode to 0640.
        let fresh = dir.join("fresh-support.log");
        drop(super::open_log_append_checked(&fresh, Some(actual_gid)).unwrap());
        assert_eq!(std::fs::metadata(&fresh).unwrap().mode() & 0o7777, 0o640);
    }

    #[test]
    fn a_symlink_cannot_redirect_the_rust_log_sink() {
        let _g = crate::testlock::serial();
        let dir = std::env::temp_dir().join(format!("plx-rust-log-{}", std::process::id()));
        let _ = std::fs::create_dir(&dir);
        let victim = dir.join("victim");
        let sink = dir.join("sink");
        let _ = std::fs::remove_file(&sink);
        std::fs::write(&victim, b"unchanged").unwrap();
        symlink(&victim, &sink).unwrap();
        assert!(open_log_append(&sink).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"unchanged");
        let _ = std::fs::remove_file(&sink);

        std::fs::write(&sink, b"").unwrap();
        std::fs::set_permissions(&sink, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut file = open_log_append(&sink).unwrap();
        file.write_all(b"safe").unwrap();
        assert_eq!(
            std::fs::metadata(&sink).unwrap().permissions().mode() & 0o777,
            0o640,
            "an append target left at 0644 is corrected to 0640"
        );

        let _ = std::fs::remove_file(sink);
        let _ = std::fs::remove_file(victim);
        let _ = std::fs::remove_dir(dir);
    }

    /// **The hard-link confused deputy.** A co-resident app in the shared gid can `link(2)` one of
    /// OUR files onto a sink name in the shared, sticky `/tmp` (when `fs.protected_hardlinks` is
    /// off, which the television's kernel config does not promise). The open then lands on an inode
    /// that passes `O_NOFOLLOW`, `S_ISREG` and "owned by us" because it IS ours; writing through it
    /// would append to or corrupt a private 0600 file (the `auth.json` session fallback lives in the
    /// same runtime directory). `st_nlink != 1` is the only thing that tells it from a real sink, and
    /// it has to be asked of the OPENED descriptor.
    #[test]
    fn a_sink_hard_linked_to_another_file_is_refused_and_that_file_is_untouched() {
        use std::os::unix::fs::MetadataExt;
        let _g = crate::testlock::serial();
        let dir = std::env::temp_dir().join(format!("plx-rust-log-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let other = dir.join("auth.json");
        let sink = dir.join("sink");
        std::fs::write(&other, b"session").unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::hard_link(&other, &sink).unwrap();

        assert!(
            open_log_append(&sink).is_err(),
            "a sink with a second name is somebody else's inode"
        );
        let meta = std::fs::metadata(&other).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o600, "the other file's mode is never widened");
        assert_eq!(std::fs::read(&other).unwrap(), b"session", "and never written to");
        assert_eq!(meta.nlink(), 2, "the refusal removes nothing either");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A umask is PROCESS-wide, so the body runs in a CHILD copy of the test binary (selected by
    /// `CHILD_ENV`) whose umask is its own — the technique, and the reason, of
    /// `storage::diagnostics`' `publication_is_0640_even_under_a_restrictive_umask`: setting a
    /// restrictive umask here would silently change the mode of every file another test creates
    /// during the window.
    ///
    /// Fresh logs are 0640 regardless of umask so Dev Mode users can download them. Existing
    /// targets can only lose permissions, including when some but not all allowed bits are set.
    #[test]
    fn the_event_log_is_0640_even_under_a_restrictive_umask() {
        use std::os::unix::fs::MetadataExt;
        const CHILD_ENV: &str = "PLX_EVENTLOG_UMASK_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            // libtest names a test without its crate: `eventlog::log_sink_tests::…`.
            let name = format!(
                "{}::the_event_log_is_0640_even_under_a_restrictive_umask",
                module_path!().split_once("::").unwrap().1
            );
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1"])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "the child run failed or ran nothing:\n{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!("plx-rust-log-umask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        // Only ever reached in the child process: this changes ITS umask, never the suite's.
        for restrictive in [0o077, 0o777] {
            unsafe {
                libc::umask(restrictive);
            }
            let fresh = dir.join(format!("fresh-{restrictive:o}"));
            drop(open_log_append(&fresh).unwrap());
            let meta = std::fs::metadata(&fresh).unwrap();
            assert_eq!(meta.mode() & 0o7777, 0o640, "fresh create under umask {restrictive:o}");
            // No gid assertion, on purpose: the group is the kernel's choice (the process's egid on
            // Linux, where /tmp is not setgid, so 5000 on the television; the DIRECTORY's group on
            // a BSD/macOS host) and nothing here chowns. The mode is the contract.
        }
        for (name, previous, expected) in [
            ("from-0600", 0o600, 0o600),
            ("from-0644", 0o644, 0o640),
            ("from-0666", 0o666, 0o640),
            ("from-0604", 0o604, 0o600),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, b"kept").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(previous)).unwrap();
            let mut file = open_log_append(&path).unwrap();
            file.write_all(b" and appended").unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().mode() & 0o7777,
                expected,
                "pre-existing {name} target may only lose permissions"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"kept and appended",
                "the existing contents are appended to, never truncated"
            );
        }
        // Group read, never world: no `other` bit on any outcome above.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let mode = entry.unwrap().metadata().unwrap().mode();
            assert_eq!(mode & 0o007, 0, "no other-class permission bit, got {mode:o}");
        }
        // The refusals are unchanged: only a regular file is ever a sink.
        assert!(
            open_log_append(std::path::Path::new("/dev/null")).is_err(),
            "a device node is not a log sink"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_log_line_is_one_newline_terminated_write() {
        #[derive(Default)]
        struct Sink {
            calls: usize,
            bytes: Vec<u8>,
        }
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.calls += 1;
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut sink = Sink::default();
        let line = format!("install: id={}.debug", crate::paths::STABLE_APP_ID);
        write_log_line(&mut sink, &line).unwrap();
        assert_eq!(sink.calls, 1);
        assert_eq!(sink.bytes, format!("{line}\n").into_bytes());
    }
}
