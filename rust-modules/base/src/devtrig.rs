//! The `/tmp` developer-trigger PRIMITIVES: the one door onto `/tmp/plxnative-*`.
//!
//! This app is driven headlessly by ~44 files under `/tmp/plxnative-*`: which screen to boot to,
//! which item to play, which URL to stream, whether to auto-press OK, which PMS token to use (on a hosted platform with
//! no runtime root to write them in, the same names armed from a table: [`set_preset`]).
//! That is how `tests/run.py` and every capture scene work, and it is not going away. This module
//! is the READ side of that surface — [`flag`], [`read`], [`read_sample`], the per-process latch
//! [`latched_flag!`], and the handful of triggers whose answer is a plain value ([`no_wan`],
//! [`holdload_delay_ms`], [`guard_log_only`]). It names no application type, so every layer can
//! call it. What a trigger DOES once read — the arms that boot a screen, press a key, feed the
//! player a URL — is `dev` and its `scenarios`, which names the app and sits above
//! everything; a typed trigger (a value that needs an upper layer's type to parse into) lives next
//! to the one lower-layer module that consumes it, parsed from [`read`].
//!
//! The runtime root can be shared with other local UIDs. Only regular files owned by
//! the application UID or root (the TV harness runs over root SSH) can arm a trigger.
//! Group/other writable files, symlinks and hard links are refused. Content reads validate
//! the opened descriptor before consuming bytes. In public builds the entire input surface
//! is compiled out: without the `devtriggers` feature [`flag`] is false and [`read`] is None.
//!
//! That does NOT keep a trigger's NAME out of the binary. A branch behind `flag`/`read` usually
//! folds away, but not reliably: once the answer is carried through a struct field (the
//! `nobudget` flag on `DevFlags`), the optimizer may keep the branch and its string literals
//! in a release build, and `ci/check-package.py` fails the package because it greps the shipped
//! bytes for every trigger name `dev`'s `DIAG` list and [`CONTROLLED`] declare. So every
//! statement whose literal names a trigger (a log line saying `/tmp/plxnative-…`) carries its own
//! `#[cfg(feature = "devtriggers")]`. Never rely on constant folding for this.
//!
//! A platform with no writable runtime root arms triggers from a table instead ([`set_preset`], `devtriggers` only): the
//! authorized file is consulted first, the table second. Bounded readers use [`open`] and
//! [`preset_value`]; the scans also include presets.
//!
//! **Never open a `/tmp` path directly.** The grep that audits this (`/tmp/plxnative-` outside
//! `dev` and the unconditional log sinks, `ci/check-deps.sh`'s `tmppath`) is the only thing
//! keeping the property true. A trigger's bare name is the argument to [`flag`] / [`read`] and the
//! `plxnative-` prefix is added in [`path`], so no literal path exists to find.

/// The triggers a CONTROLLED boot (`app::bootstrap`: the recorder, a replay, an explicit
/// `app-init`) may carry, as bare names. Anything else armed on a recording boot makes its typed
/// initial unsupported, so a replay cannot silently run under a trigger it never modelled.
///
/// One gated table rather than literals at each consumer, for the reason `dev`'s `DIAG` is
/// gated: a full trigger name in the release binary is exactly what `ci/check-package.py` grades as
/// "dev triggers compiled in", and `plxnative-noidle` is its witness. A release build never arms a
/// trigger (`dev::armed_triggers`, which lists files and [`preset_names`], is empty there), so it has no vocabulary to check against
/// and the accessors below answer "not supported" / "not listed" without naming one.
///
/// `ci/check-package.py` parses this array out of THIS file (and `DIAG` out of `dev.rs`), so it
/// stays one array literal of bare names, and no other text in this file spells its declaration.
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
const CONTROLLED: &[&str] = &[
    "rec", "recplay", "focus", "noidle", "token", "app-init", "settings",
    "detail", "detailsec", "detailok", "filmography", "personcredits", "nowan",
];

/// Is the recorded trigger `trigger` (full `plxnative-<name>` form, as `dev::armed_triggers`
/// lists it) one a controlled boot supports? See [`CONTROLLED`].
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
pub fn controlled_trigger(trigger: &str) -> bool {
    trigger.strip_prefix("plxnative-").is_some_and(|name| CONTROLLED.contains(&name))
}
#[cfg(not(any(feature = "devtriggers", test, feature = "test-support")))]
pub fn controlled_trigger(_trigger: &str) -> bool {
    false
}

/// Does a recorded trigger list (full names, as `dev::armed_triggers` returns them) carry
/// the trigger `name` (bare)? The typed-initial counterpart of [`flag`]: it reads the list a boot
/// was captured with, never the filesystem. Always `false` in a release build, whose list is empty.
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
pub fn listed(triggers: &[String], name: &str) -> bool {
    triggers.iter().any(|trigger| trigger.strip_prefix("plxnative-") == Some(name))
}
#[cfg(not(any(feature = "devtriggers", test, feature = "test-support")))]
pub fn listed(_triggers: &[String], _name: &str) -> bool {
    false
}

/// Is the trigger `name` (bare, without the `plxnative-` prefix) present: a file in the runtime root, or, when there is
/// none, a name of the platform's [`set_preset`] table?
#[cfg(feature = "devtriggers")]
pub fn flag(name: &str) -> bool {
    crate::step::assert_io_allowed("developer trigger flag");
    trusted_file(&path(name)) || preset::value(name).is_some()
}
#[cfg(not(feature = "devtriggers"))]
pub fn flag(_name: &str) -> bool {
    false
}

#[cfg(feature = "devtriggers")]
fn trusted_stat(st: &libc::stat) -> bool {
    let uid = unsafe { libc::geteuid() };
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && (st.st_uid == uid || st.st_uid == 0)
        && (st.st_mode & 0o022) == 0
        && st.st_nlink == 1
}

#[cfg(feature = "devtriggers")]
fn trusted_metadata(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::geteuid() };
    meta.is_file() && (meta.uid() == uid || meta.uid() == 0)
        && meta.mode() & 0o022 == 0 && meta.nlink() == 1
}

#[cfg(feature = "devtriggers")]
fn open_dir_and_name(path: &std::path::Path) -> std::io::Result<Option<(std::fs::File, std::ffi::CString)>> {
    use std::os::unix::ffi::OsStrExt;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid trigger path",
        ));
    };
    let c_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in trigger name")
    })?;
    let dir = match crate::paths::open_trusted_runtime_dir(parent) {
        Ok(dir) => dir,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            if matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                return Ok(None);
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    Ok(Some((dir, c_name)))
}

/// Check whether a directory entry can count as a trigger without consuming its contents.
#[cfg(feature = "devtriggers")]
pub fn trusted_file(path: &std::path::Path) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(Some((dir, c_name))) = open_dir_and_name(path) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return false;
    }
    trusted_stat(&st)
}

#[cfg(feature = "devtriggers")]
fn open_trusted(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let Some((dir, c_name)) = open_dir_and_name(path)? else {
        return Ok(None);
    };
    let dirfd = dir.as_raw_fd();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            dirfd,
            c_name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(err);
    }
    // Pre-filter special files before opening. Recheck on the descriptor so a replaced
    // entry cannot pass on the strength of its predecessor's metadata.
    if !trusted_stat(&st) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "untrusted trigger file",
        ));
    }
    let fd = unsafe {
        libc::openat(
            dirfd,
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(err);
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    if !trusted_metadata(&file.metadata()?) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "untrusted trigger file",
        ));
    }
    Ok(Some(file))
}

/// Open an authorized trigger for callers with their own bounded decoder.
#[cfg(feature = "devtriggers")]
pub fn open(name: &str) -> std::io::Result<Option<std::fs::File>> {
    crate::step::assert_io_allowed("developer trigger read");
    open_trusted(&path(name))
}

/// [`flag`], answered ONCE for the whole process.
///
/// **A `devtrig::flag` is a `stat`, so a trigger read every frame is a syscall on the 60 fps path.**
/// Latching also fixes a correctness wrinkle that has nothing to do with cost: `tests/run.py`
/// clears `/tmp/plxnative-*` between cases, so a later read can legitimately find the file gone
/// mid-run and a per-frame probe would change its answer half way through a case.
///
/// A macro rather than a function because the latch has to be a `static` per trigger, and a
/// function would need a map behind a lock — which is the thing being avoided. It lives HERE
/// because this module is the one door onto the `/tmp` surface; it was briefly a file-local macro
/// in `ui/widgets.rs`, which walled it off from the other per-frame `flag` callers
/// (`focusprobe::armed` had already hand-rolled exactly this body, doc comment and all).
///
/// No `#[cfg]` arms, deliberately: [`flag`] is already `false` at COMPILE time without the
/// `devtriggers` feature, so a second gate here would only re-derive what the door behind it
/// guarantees.
///
/// ```ignore
/// crate::devtrig::latched_flag!(
///     /// `/tmp/plxnative-flattabs` — the material off, for an A/B against the flat capsule.
///     fn flat_tabs_armed = "flattabs";
/// );
/// ```
#[macro_export]
#[doc(hidden)] // reached as `devtrig::latched_flag!` through the re-export below
macro_rules! __latched_flag {
    ($(#[$m:meta])* $vis:vis fn $name:ident = $trigger:literal;) => {
        $(#[$m])*
        $vis fn $name() -> bool {
            static SEEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *SEEN.get_or_init(|| $crate::devtrig::flag($trigger))
        }
    };
}
pub use __latched_flag as latched_flag;

/// The trigger's CONTENT, trimmed, from the file in the runtime root or, when there is no file, from the platform's
/// [`set_preset`] table. `Some("")` for a trigger armed as an empty file — several
/// distinguish empty (take the default) from a value (`autoseek`, `library`, `marker`), so an
/// empty file must not read the same as an absent one.
#[cfg(feature = "devtriggers")]
pub fn read(name: &str) -> Option<String> {
    use std::io::Read;
    open(name).ok().flatten().and_then(|mut file| {
        let mut value = String::new();
        file.read_to_string(&mut value).ok()?;
        Some(value.trim().to_owned())
    }).or_else(|| preset_value(name).map(str::to_owned))
}
#[cfg(not(feature = "devtriggers"))]
pub fn read(_name: &str) -> Option<String> {
    None
}

/// Read a trigger that selects a credential destination. Uses [`open`] to validate the
/// runtime directory and file descriptor (`O_NOFOLLOW`, single link, trusted owner, no group/other
/// write bits), and bounds the read. In-process presets supplied by the platform remain supported.
#[cfg(feature = "devtriggers")]
pub fn read_trusted(name: &str) -> Option<String> {
    use std::io::Read;

    let file = open(name).ok().flatten();
    file.and_then(|file| {
        // The selector is a short URL. Bound the read even if the file changes size.
        const LIMIT: usize = 1024;
        let mut value = String::new();
        file.take(LIMIT as u64 + 1).read_to_string(&mut value).ok()?;
        (value.len() <= LIMIT).then(|| value.trim().to_owned())
    })
    .or_else(|| preset_value(name).map(str::to_owned))
}
#[cfg(not(feature = "devtriggers"))]
pub fn read_trusted(_name: &str) -> Option<String> {
    None
}

/// The platform's PRESET: the triggers a platform with no writable runtime root arms in a table instead of files.
///
/// A hosted platform (the Tizen emulator build) has nobody who can write `plxnative-token` into its runtime root, so
/// it states the dev-boot values it was launched with here, once, before it runs the application. [`read`] and
/// [`flag`] consult the file in the runtime root FIRST, exactly as every other build does, and the table second:
/// a file always wins, and a build with no table set behaves as it did before this existed.
///
/// **It exists only under `devtriggers`**, like the readers it feeds: a release build has no such function to call, so
/// it cannot be armed from a table either. It performs no IO, and the platform that fills it from its launch parameters
/// owns whatever read them. The names are the bare trigger names ([`flag`]'s, without the `plxnative-` prefix) and
/// belong to the platform's own source, so the base names no trigger here.
#[cfg(feature = "devtriggers")]
mod preset {
    use std::sync::OnceLock;

    static TABLE: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();

    pub(super) fn value(name: &str) -> Option<&'static str> {
        TABLE.get()?.iter().find(|(n, _)| *n == name).map(|(_, v)| v.trim())
    }

    /// The first name of `table` a preset may never arm (see `NEVER_PRESET`), or `None` for an admissible table. Pure: it
    /// reads no slot, so a test states a table and gets the answer whatever else set the slot first.
    pub(super) fn refused_name(table: &[(&'static str, String)]) -> Option<&'static str> {
        table.iter().map(|(name, _)| *name).find(|name| super::NEVER_PRESET.contains(name))
    }

    pub(super) fn set(table: &[(&'static str, String)]) -> Result<(), super::PresetRefused> {
        if refused_name(table).is_some() {
            return Err(super::PresetRefused);
        }
        TABLE.set(table.to_vec()).map_err(|_| super::PresetRefused)
    }

    pub(super) fn names() -> Vec<&'static str> {
        TABLE.get().map(|t| t.iter().map(|(n, _)| *n).collect()).unwrap_or_default()
    }
}

/// The triggers a preset may NEVER arm: each one lets a debug build write to a REAL person's account (AGENTS.md, "Never
/// write to a real person's Plex account"). Their guard is the owner's own file, which a hook refuses an agent to create
/// and every harness sweep clears; a preset is neither seen by that hook nor swept, so it would be an arming nobody can
/// find. Checked across every trigger name the code reads: `watchlist-live` (real plex.tv Watchlist writes,
/// `plex/watchlist.rs`) is the one whose documentation permits a real-account write; the rest either read, drive the mock,
/// or name a server and token the boot's `--guest` rule governs, the same as the file that arms them.
#[cfg(feature = "devtriggers")]
const NEVER_PRESET: [&str; 1] = ["watchlist-live"];

/// [`set_preset`] refused the table: it was already set (once per process, the first one stays), or it names a trigger
/// a preset may never arm (see `NEVER_PRESET`).
#[cfg(feature = "devtriggers")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresetRefused;

/// Fill the preset table (see the `preset` module's note above): `(bare trigger name, content)` pairs a platform
/// without a runtime root's files arms, consulted by [`read`] and [`flag`] after the file. Once per process: a second
/// call is refused with [`PresetRefused`] and changes nothing, so the answers a running thread already read
/// cannot change under it. A pair with empty content arms a bare flag, as an empty file does.
///
/// **A table that names `watchlist-live` is refused, whole and unset** (so a later, clean call is still accepted): that
/// trigger enables writes to the owner's real Watchlist, and its only guard, the owner's own file, is one a hook
/// refuses an agent and a sweep clears, neither of which can see a table.
///
/// A preset arms a trigger exactly as a file does for every reader, so the directory scans that list armed triggers
/// (`dev::any_trigger_present`, `dev::armed_triggers`) take [`preset_names`] beside the files.
#[cfg(feature = "devtriggers")]
pub fn set_preset(table: &[(&'static str, String)]) -> Result<(), PresetRefused> {
    preset::set(table)
}

/// Read only the platform preset, for callers that have already checked the file.
#[cfg(feature = "devtriggers")]
pub fn preset_value(name: &str) -> Option<&'static str> {
    preset::value(name)
}

/// The bare names of the preset table (empty until [`set_preset`], and for a table of none), in the order they were
/// given. The one accessor the application's trigger scans need: those scans list FILES, and a preset arms a trigger
/// as a file does, so they list these too. The values stay behind [`read`].
#[cfg(feature = "devtriggers")]
pub fn preset_names() -> Vec<&'static str> {
    preset::names()
}

/// Boot-latched main-thread checker escape hatch. File content must be exactly `log`.
#[cfg(feature = "threadcheck")]
pub fn guard_log_only() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| read("guard").as_deref() == Some("log"))
}

/// **`/tmp/plxnative-nowan` — refuse every name lookup, as a dead resolver would.**
///
/// The offline-mode reproduction. A household whose internet is down but whose LAN is up resolves
/// no public name at all: `plex.tv`, `discover.provider.plex.tv` and — the one that matters — the
/// `plex.direct` hostname the app persisted for its OWN server on the LAN. Nothing on a desk can
/// take the router's uplink away deterministically, so this trigger does it inside the app: while
/// armed, `net`, `curlio` and `stream` refuse any host that is not a
/// numeric literal, at the point where they would otherwise hand it to a resolver, and return the
/// same error a failed resolution returns. A name reaches the wire only when the request carries a
/// resolve pin (`plex::ResolvePin`) — which is exactly what the fix provides, so the same
/// trigger shows the defect red and the fix green with no network condition arranged anywhere.
///
/// Content `slow` first sleeps the connect budget an API call would have spent waiting on a dead
/// resolver (`net::API`'s `connect_s`), so a worker that would have stalled stalls here
/// too. Empty is the fast variant. Latched at first read like every per-frame trigger, and `None`
/// at COMPILE time without `devtriggers`, so a public binary carries no such switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoWan {
    pub slow: bool,
}

pub fn no_wan() -> Option<NoWan> {
    static SEEN: std::sync::OnceLock<Option<NoWan>> = std::sync::OnceLock::new();
    *SEEN.get_or_init(|| {
        read("nowan").map(|s| NoWan {
            slow: s.trim() == "slow",
        })
    })
}

/// **Hold the Load-returned flag** — `plxnative-holdload[=ms]`.
///
/// `Some(ms)` when armed (default 30000 for a bare/empty trigger, per its own `parse` fallback),
/// else `None`. `plx_play_feed::native_load::load_thread` sleeps this many milliseconds right after the real
/// `sf_load` call returns and BEFORE `Shared::mark_native_load_returned` publishes that fact — so
/// issue #74 D.1's budget (the pump's `deferring` line, then, past `NATIVE_LOAD_BUDGET`, the
/// failure read-out) becomes observable on a real television on demand, rather than only on a
/// k5lp set that happens to hang there for real. Deliberately NOT `DIAG`: it changes playback
/// behaviour (a real Load attempt now waits), so it counts as an automation trigger.
#[cfg(feature = "devtriggers")]
pub fn holdload_delay_ms() -> Option<u64> {
    let raw = read("holdload")?;
    Some(if raw.is_empty() {
        30_000
    } else {
        raw.parse().unwrap_or(30_000)
    })
}
#[cfg(not(feature = "devtriggers"))]
pub fn holdload_delay_ms() -> Option<u64> {
    None
}

/// A raw dev payload in the runtime root, by bare NAME — only `sample.h264` and `sample.h265`,
/// which predate the `plxnative-` prefix and feed the player a local Annex-B sample instead of a
/// stream. Everything else here is `plxnative-<name>`; these two are the exception, so they get
/// their own door rather than a prefix they do not have.
///
/// It took an ABSOLUTE path until the flavour split, which left them as the last two runtime
/// surfaces still pinned to a shared `/tmp` while every other one had moved — harmless in itself
/// (two installs reading one sample is fine) but a hole in the rule that every runtime surface
/// resolves through [`crate::paths::in_runtime_dir`], and rules with holes stop being checkable.
/// NB the file now goes in the install's own root: `$(make -s print-rundir)/sample.h264`.
#[cfg(feature = "devtriggers")]
pub fn read_sample(name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = open_trusted(&crate::paths::in_runtime_dir(name)).ok().flatten()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
#[cfg(not(feature = "devtriggers"))]
pub fn read_sample(_name: &str) -> Option<Vec<u8>> {
    None
}

/// `true` when this build reads `/tmp` at all — for the one boot log line that says so, and for
/// call sites gating a whole subsystem (the capture listener, the remote FIFO) rather than a read.
pub const ENABLED: bool = cfg!(feature = "devtriggers");

/// The trigger's absolute path. `/tmp/plxnative-<name>` on the television; see
/// [`crate::paths::runtime_dir`] for why a host build may put the whole namespace elsewhere.
///
/// `test` is in the cfg beside the feature, and only for a compile reason: the test below writes
/// through this door rather than through a literal, and it guards itself at RUNTIME on
/// [`ENABLED`] — but a runtime guard cannot stop a call from being compiled, so without this the
/// whole crate failed to build under `--no-default-features --test` (E0425, "cannot find function
/// `path` in module `super`"). A shipping release build is unchanged: `cfg(test)` is false there,
/// and the fn is gone exactly as before.
///
/// For trigger writers and cleanup. Readers must use [`open`], [`read`] or [`flag`].
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
pub fn path(name: &str) -> std::path::PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(root) = private::root() {
        return root.join(format!("plxnative-{name}"));
    }
    crate::paths::in_runtime_dir(&format!("plxnative-{name}"))
}

/// Run `f` with THIS thread's trigger namespace redirected to a fresh private directory, which is
/// removed afterwards (also when `f` panics).
///
/// **A host test that arms a trigger must not do it in the shared runtime root.** A host test run
/// resolves that root to the bare `/tmp` (only the `sim` feature lets `PLXNATIVE_RUNTIME_DIR`
/// steer it, [`crate::paths::ENV_STEERABLE`]), and the root is one directory for the whole
/// machine: every test binary of this `make check`, and of any other checkout's, reads the same
/// `/tmp/plxnative-*`. `jail_fixture_keeps_repair_open_through_the_screen_tick` armed
/// `plxnative-failtest` there for a few milliseconds, and a second process's
/// `a_click_on_the_picture_toggles_play_pause_but_not_over_a_failure` that read the file in that
/// window saw a failed playback and swallowed its click (`left: []  right: [Transport(None)]`;
/// 119 of 150 runs with the two side by side). `serial()` cannot help, it is one process's lock.
///
/// Only the calling thread is redirected, so a test that spawns a worker which reads a trigger
/// must keep arming it in the shared root (none does today). Everything resolves through
/// [`path`], so [`flag`] and [`read`] see the private root; [`read_sample`] and the log sinks
/// do not. Not nestable: the inner call replaces the outer root for its own extent.
#[cfg(any(test, feature = "test-support"))]
pub fn with_private_triggers<R>(f: impl FnOnce() -> R) -> R {
    private::with(f)
}

/// Write a trigger file in the active (usually private) trigger root with mode `0o644` so tests
/// pass regardless of process umask (e.g., `umask 0002` on Linux).
#[cfg(any(test, feature = "test-support"))]
pub fn write_test_file(name: &str, bytes: impl AsRef<[u8]>) -> std::path::PathBuf {
    let p = path(name);
    std::fs::write(&p, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    p
}

#[cfg(any(test, feature = "test-support"))]
mod private {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    thread_local! {
        static ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn root() -> Option<PathBuf> {
        ROOT.with(|r| r.borrow().clone())
    }

    pub(super) fn with<R>(f: impl FnOnce() -> R) -> R {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "plx-private-triggers-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        if let Some(parent) = dir.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("a private trigger directory");
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        struct Restore(Option<PathBuf>, PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                ROOT.with(|r| *r.borrow_mut() = self.0.take());
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let _restore = Restore(ROOT.with(|r| r.borrow_mut().replace(dir.clone())), dir);
        f()
    }
}

#[cfg(test)]
mod tests {
    fn write_trigger(path: &std::path::Path, content: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    /// An empty trigger file and an absent one mean different things to several call sites
    /// (`autoseek` empty = one seek to 140s; `navosc` empty = Home <-> the first library section).
    #[test]
    fn empty_trigger_is_some_not_none() {
        if !super::ENABLED {
            return; // a release build reads nothing; nothing to distinguish
        }
        // Armed in a private root. It used to write `devtest-empty` into the shared runtime root
        // (the bare `/tmp` on a host test run), where a second checkout's copy of this test raced
        // the same file, and where `dev`'s `a_directory_is_not_an_armed_trigger` scans.
        // Write through `path()` itself, NOT a literal and NOT `env::temp_dir()`: the write and the
        // read must go through the one door.
        let got = super::with_private_triggers(|| {
            let p = super::path("devtest-empty");
            write_trigger(&p, b"");
            super::read("devtest-empty")
        });
        assert_eq!(
            got.as_deref(),
            Some(""),
            "an empty trigger must not read as absent"
        );
    }

    #[cfg(feature = "devtriggers")]
    #[test]
    fn trigger_files_must_be_regular_and_not_writable_by_other_users() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        super::with_private_triggers(|| {
            assert!(super::open("devtest-absent").unwrap().is_none());

            let path = super::path("devtest-insecure");
            let target = super::path("devtest-source");
            write_trigger(&target, b"value");
            symlink(&target, &path).unwrap();
            assert_eq!((super::flag("devtest-insecure"), super::read("devtest-insecure")), (false, None));
            assert_eq!(super::open("devtest-insecure").unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);

            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, "value").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
            assert_eq!((super::flag("devtest-insecure"), super::read("devtest-insecure")), (false, None));
            assert_eq!(super::open("devtest-insecure").unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!((super::flag("devtest-insecure"), super::read("devtest-insecure").as_deref()), (true, Some("value")));
            assert!(super::open("devtest-insecure").unwrap().is_some());

            let alias = super::path("devtest-alias");
            std::fs::hard_link(&path, &alias).unwrap();
            assert_eq!((super::flag("devtest-alias"), super::read("devtest-alias")), (false, None));
            assert_eq!(super::open("devtest-alias").unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);

            // An unsticky world/group-writable runtime directory cannot authorize triggers inside it.
            let bad_dir = super::path("bad-dir");
            std::fs::create_dir(&bad_dir).unwrap();
            let inside = bad_dir.join("plxnative-bad");
            write_trigger(&inside, b"value");
            std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(!super::trusted_file(&inside));
            assert_eq!(super::open_trusted(&inside).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            assert!(super::open_trusted(&bad_dir.join("plxnative-absent")).unwrap().is_none());
        });
    }

    /// A private trigger root is private: the write lands outside the shared runtime root, is
    /// visible to `flag`/`read` on this thread, invisible to another thread, and gone afterwards.
    #[test]
    fn private_triggers_stay_out_of_the_shared_runtime_root() {
        if !super::ENABLED {
            return;
        }
        let name = "devtest-private";
        let shared = super::path(name);
        let (inside, armed, other_thread) = super::with_private_triggers(|| {
            let p = super::path(name);
            write_trigger(&p, b"x");
            let other = std::thread::spawn(move || super::flag(name)).join().unwrap();
            (super::flag(name), p, other)
        });
        assert!(inside, "the arming thread sees its own trigger");
        assert!(!other_thread, "another thread keeps the shared root");
        assert_ne!(armed, shared);
        assert_ne!(
            armed.parent(),
            shared.parent(),
            "{armed:?} is directly in the shared runtime root"
        );
        assert!(!armed.exists(), "the private root is removed afterwards");
        assert_eq!(super::path(name), shared, "the redirect ends with the closure");
    }

    /// The redirect and the removal also end when the body panics.
    #[test]
    fn a_panicking_body_still_restores_the_root() {
        let shared = super::path("devtest-panic");
        let result = std::panic::catch_unwind(|| {
            super::with_private_triggers(|| panic!("body"));
        });
        assert!(result.is_err());
        assert_eq!(super::path("devtest-panic"), shared);
    }
}

/// The preset table, in a build that has `devtriggers`. It is a once-set process global, so ONE test sets it, and the
/// names are its own (`devtest-preset-*`) so no other test or trigger reads them.
#[cfg(all(test, feature = "devtriggers"))]
mod preset_tests {
    use super::{flag, path, preset_names, read, set_preset, with_private_triggers, PresetRefused};

    #[test]
    fn the_file_wins_and_the_preset_answers_when_there_is_no_file() {
        use std::os::unix::fs::PermissionsExt;
        with_private_triggers(|| {
            assert_eq!(read("devtest-preset-a"), None, "nothing is set yet");
            assert!(!flag("devtest-preset-flag"));

            set_preset(&[
                ("devtest-preset-a", " from-preset \n".to_string()),
                ("devtest-preset-b", "preset-b".to_string()),
                ("devtest-preset-flag", String::new()),
            ])
            .expect("the first set is accepted");

            assert_eq!(read("devtest-preset-a").as_deref(), Some("from-preset"), "no file: the preset answers, trimmed");
            assert!(flag("devtest-preset-flag"), "a preset name arms the flag");
            assert_eq!(read("devtest-preset-flag").as_deref(), Some(""), "an empty preset is armed, not absent");
            assert_eq!(read("devtest-preset-unlisted"), None, "a name in neither place stays absent");
            assert!(!flag("devtest-preset-unlisted"));

            let p = path("devtest-preset-b");
            std::fs::write(&p, "from-file\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(read("devtest-preset-b").as_deref(), Some("from-file"), "a file beats the preset");

            assert_eq!(preset_names(), ["devtest-preset-a", "devtest-preset-b", "devtest-preset-flag"], "the names, in order");
            assert_eq!(set_preset(&[("devtest-preset-c", "late".to_string())]), Err(PresetRefused));
            assert_eq!(read("devtest-preset-c"), None, "a refused set changes nothing");
            assert_eq!(read("devtest-preset-a").as_deref(), Some("from-preset"), "and the first table stays");
        });
    }
}

/// The owner's live switch cannot be armed from a table. The check is the pure `preset::refused_name`, tested directly:
/// `set_preset` shares a once-set slot with the test above, so a refusal observed through it could be the full slot's and
/// would pass with this check deleted.
#[cfg(all(test, feature = "devtriggers"))]
mod preset_refusal_tests {
    use super::{preset, NEVER_PRESET};

    #[test]
    fn a_table_naming_a_real_account_write_switch_is_not_admissible() {
        assert_eq!(NEVER_PRESET, ["watchlist-live"]);
        let none = String::new;
        assert_eq!(preset::refused_name(&[("watchlist-live", none())]), Some("watchlist-live"), "alone");
        assert_eq!(
            preset::refused_name(&[("token", "t".to_string()), ("watchlist-live", none()), ("url", "u".to_string())]),
            Some("watchlist-live"),
            "among others"
        );
        assert_eq!(preset::refused_name(&[("token", "t".to_string()), ("url", "u".to_string())]), None, "a clean table is admitted");
        assert_eq!(preset::refused_name(&[]), None, "and an empty one");
    }
}

/// Without `devtriggers` there is no preset: the item is not compiled, and the readers answer nothing whatever a
/// platform wished (the build that proves it compiles is `cargo check -p plx_base --no-default-features`).
#[cfg(all(test, not(feature = "devtriggers")))]
mod no_preset_tests {
    #[test]
    fn a_build_without_devtriggers_has_no_table_to_arm() {
        assert!(!super::ENABLED);
        assert_eq!(super::read("devtest-preset-a"), None);
        assert!(!super::flag("devtest-preset-a"));
    }
}
