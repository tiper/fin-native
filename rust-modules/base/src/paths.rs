//! Where the app's own files live — resolved at runtime, never hardcoded.
//!
//! webOS installs a native app under ONE of two prefixes, and which one is not ours to choose:
//!
//! | installed by | app dir | jail profile |
//! |---|---|---|
//! | LG Developer Mode (`ares-install`) | `/media/developer/apps/usr/palm/applications/<id>` | `jail_native_devmode.conf` |
//! | webOS Homebrew Channel | `/media/cryptofs/apps/usr/palm/applications/<id>` | `jail_native.conf` |
//!
//! The two jails differ in what is WRITABLE, which is the part that bites:
//! `jail_native_devmode.conf` does `mount rw /media/developer` + `mount ro /media/internal`;
//! `jail_native.conf` does the opposite and contains no `/media/developer` at all. So a path that
//! is correct under one install is missing under the other.
//!
//! Both failures used to be silent. Hardcoded font paths fell through to the system DroidSans
//! while `init_text` still logged `ok=1` — the whole `theme::size` ladder rendered in a face with
//! no bold companion, so every bold rung became synthetic emboldening applied after grid-fitting.
//! The session file's `open` returned ENOENT into a best-effort `save()` that dropped it, so the
//! user re-did the QR sign-in on every boot with a fresh client id each time.
//!
//! `/proc/self/exe` is the answer, not `$HOME`: LG's own jail conf sets `HOME` **twice** (once to
//! `$APPDIR`, once to `/media/developer`) and which one survives differs between the two profiles.
//! `/proc` is `mount rw` in both, and read from inside the jail the link resolves jail-relative —
//! exactly the path the app must use. Kodi's `CPlatformWebOS::GetHomePath()` does the same thing.

use crate::choice::Choice;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// May the ENVIRONMENT relocate this app's paths?
///
/// Only in a build that is being steered from outside — the desktop simulator. A television
/// binary, dev or release, resolves everything from the device, and this is a compile-time
/// constant so that is not a policy but a guarantee.
///
/// **The guarantee is load-bearing, and the reason is in `src/main.c`.** That file opens the event
/// log, the crash log and the stderr capture before any Rust runs, and Rust's `log()` then appends
/// to the first of those and the panic hook to the second — so on a television the two languages
/// MUST resolve to the same files. If the environment could move the Rust half, `main.c` would
/// truncate the event log at one path while Rust wrote to another, and the log a crash report is
/// built from would be missing whichever half you did not look at.
///
/// `main.c` used to name all three by ABSOLUTE LITERAL, and this constant was the whole guarantee
/// on its own. It cannot be, now that the root varies per install ([`app_id`]): a second literal
/// in C would be a second definition of a value that moves. So `main.c` calls
/// [`plx_runtime_path`] instead — one resolver, asked from both languages — and this constant
/// keeps the other half of the promise, that the resolver's answer cannot be steered from outside
/// on a television.
///
/// This used to be two different gates for the same kind of override — `devtriggers` for the
/// runtime root, `sim` for the app dir. `devtriggers` is on in every dev TV build, so the
/// split-brain above was reachable on the device; and a `--no-default-features --features sim`
/// build had the opposite hole, writing its event log to a shared `/tmp` while the simulator
/// binary truncated one inside the instance root.
pub const ENV_STEERABLE: bool = cfg!(feature = "sim");

/// The app id this project ships to users, and the one every install falls back to.
///
/// It is a FALLBACK and a comparison value — never the answer on its own. See [`app_id`]: which
/// app this process is depends on where it was installed, not on what it was compiled with.
pub const STABLE_APP_ID: &str = "io.github.tiper.finnative";

/// The webOS Developer Mode install directory of the SHIPPED app (`com.beb.plxnative`).
///
/// A webOS fact kept in `base` for one reason: [`session_candidates`] offers its `auth.json` as a
/// MIGRATION source, a literal that names the shipped install's directory by design (the same family
/// as the `/media/developer|internal` candidate lists below). It is NOT this module's last resort any
/// more: the directory a process falls back to when its executable path cannot be read is the
/// platform's to state ([`Layout::fallback_dir`]); the webOS platform spells the same directory in its
/// own table, and a test there holds the two together through [`session_candidates`].
const LEGACY_APP_DIR: &str = "/media/developer/apps/usr/palm/applications/io.github.tiper.finnative";

/// **Which install this process is** — `com.beb.plxnative` for the app users get, or
/// `com.beb.plxnative.<flavour>` for a developer build sitting beside it on the same television.
///
/// Read from the INSTALL DIRECTORY, not compiled in, and that is the whole design.
///
/// The soundness argument is about OUR OWN package, not about firmware behaviour we cannot
/// observe from a desk. `ci/mkipk.py` lays the payload down at `applications/<id>/` with the id
/// taken from `appinfo.json`, and three independent gates assert the two agree — `mkipk.py` exits
/// if the staged directory does not match, `ci/check-package.py` re-derives the id FROM that
/// directory and checks it against the staged descriptor and the control file, and `make deploy`
/// checks it again before scp'ing. So the directory this binary is running from is the id its own
/// package declared, which is the id webOS was asked to register. (Whether webOS additionally
/// POLICES a mismatch — the usual claim, and a plausible one — is a firmware behaviour nothing in
/// this repository can settle; `docs/two-installs.md` §6 keeps it on the device list rather than
/// asserting it here.) Deriving the id here means:
///
///   * `pkg/plxnative` stays ONE artifact. Nothing about the flavour reaches codegen, so there is
///     no second `--target-dir`, no second stamp, and no way for `make deploy` to ship a binary
///     compiled for the other install — the identity comes from where it LANDS. That matters here
///     specifically: this project's classic failure is the stale artifact that make thinks is
///     fresh (see the Makefile's `pkg/.build-config` comment), and a compiled-in id would have
///     added a fresh axis of it.
///   * a binary copied by hand into the wrong app directory identifies as that directory's app
///     rather than lying about which one it is.
///
/// The shape test is STRUCTURAL rather than name-based, exactly like [`macos_bundle_resources`]:
/// the parent directory is the id only when ITS parent is literally `applications`. That is what
/// makes both webOS prefixes answer (`/media/developer/apps/…` under Developer Mode and
/// `/media/cryptofs/apps/…` under the Homebrew Channel) while a host build — where the binary sits
/// in `target-sim/debug/` and the parent is named `debug` — falls through to the stable id instead
/// of inventing an app called `debug`.
///
/// **This function must never log, and nothing it calls may log.** `crate::eventlog::log` resolves the event
/// log's path through [`runtime_dir`], which resolves through here; a `log()` on this path
/// re-enters a `OnceLock` it is already initializing and hangs the process before the first line
/// of output exists to explain why. `runtime_dir`'s doc records that deadlock being hit for real.
/// It reads `current_exe` itself rather than calling [`app_dir`] for the same reason it always
/// has: this path must not depend on anything that might log.
pub fn app_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| installed_app_id(&exe))
            .unwrap_or_else(|| STABLE_APP_ID.to_string())
    })
}

/// The webOS app id implied by an executable path, or `None` when that path is not a webOS install.
///
/// Split out from [`app_id`] purely so it is testable — `app_id` memoises into a process-wide
/// `OnceLock` and reads the real `current_exe`, neither of which a test can pin.
fn installed_app_id(exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    if dir.parent()?.file_name()? != "applications" {
        return None;
    }
    Some(dir.file_name()?.to_string_lossy().into_owned())
}

/// The flavour suffix of [`app_id`] — `None` for the app users get, `Some("debug")` for
/// `com.beb.plxnative.debug`.
///
/// One definition, so no caller has to know how a flavour is spelled. Everything that must differ
/// between two installs on one television — the runtime root, the session file, the plex.tv device
/// name — asks this rather than parsing the id again.
pub fn flavour() -> Option<&'static str> {
    app_id().strip_prefix(STABLE_APP_ID)?.strip_prefix('.')
}

static IS_STORE_INSTALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Mark this process as an official Store install (`install_kind() == "store"`).
///
/// Called at startup by the Store entrypoint so `plx_base` never hardcodes a store application ID.
pub fn mark_store_install() {
    IS_STORE_INSTALL.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether [`mark_store_install`] has been called in this process.
pub fn is_store_install() -> bool {
    IS_STORE_INSTALL.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(test)]
struct StoreInstallReset(bool);

#[cfg(test)]
impl Drop for StoreInstallReset {
    fn drop(&mut self) {
        IS_STORE_INSTALL.store(self.0, std::sync::atomic::Ordering::Release);
    }
}

/// The closed-enum sandbox fact for every telemetry event — `devmode` / `homebrew` / `store` / `unknown` —
/// derived from [`is_store_install`] and [`app_dir`]'s prefix rather than from a second read of
/// `/proc/self/exe`. **Never the path itself**: the two real prefixes are `/media/developer/…` and
/// `/media/cryptofs/…`, and a raw path is exactly the kind of value this app's telemetry never sends
/// (see this module's own doc, and `diag::schema`'s "no field a caller can put a runtime string
/// into"). `unknown` also covers the host build, where the binary sits under `target-sim/`.
pub fn install_kind() -> &'static str {
    install_kind_for(is_store_install(), app_dir())
}

fn install_kind_for(is_store: bool, dir: &Path) -> &'static str {
    if is_store {
        "store"
    } else if dir.starts_with("/media/developer") {
        "devmode"
    } else if dir.starts_with("/media/cryptofs") {
        "homebrew"
    } else {
        "unknown"
    }
}

/// The directory the package's read-only payload was installed in.
///
/// A platform that published a [`Layout`] ([`publish`]) names it. Otherwise it is derived: on webOS
/// the executable's own directory (`std::env::current_exe` IS the `/proc/self/exe` read on Linux, the
/// syscall the reasoning above is about), in a macOS application bundle `Contents/Resources`, and in
/// the simulator `PLXNATIVE_APP_DIR`, which is why its fonts need not sit next to its binary. A hosted
/// platform runs under its host's executable, so it states this directory in its `Layout`.
pub fn app_dir() -> &'static Path {
    &app_dir_resolved().0
}

/// Which rule [`app_dir`] took — the provenance the boot preamble's `appdir:` line names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppDirSource {
    Env,
    MacosBundle,
    CurrentExe,
    Fallback,
    /// The platform's [`Layout`] named a directory the derivation would not have.
    Platform,
}

/// The `appdir:` event-log line: the resolved directory and the rule that produced it.
///
/// `app::pre_boot_diagnostics` logs it right after the `install:` line. This module does not log
/// it itself: the event log resolves its own path through this module ([`runtime_dir`]), so a log
/// call here would make `paths` and `eventlog` name each other (docs/module-layers.md).
pub fn app_dir_line() -> String {
    let (dir, source) = app_dir_resolved();
    appdir_line(dir, *source)
}

fn appdir_line(dir: &Path, source: AppDirSource) -> String {
    match source {
        AppDirSource::Env => format!("appdir: {} (PLXNATIVE_APP_DIR)", dir.display()),
        AppDirSource::MacosBundle => format!("appdir: {} (macOS bundle)", dir.display()),
        AppDirSource::CurrentExe => format!("appdir: {} (from current_exe)", dir.display()),
        AppDirSource::Platform => format!("appdir: {} (platform layout)", dir.display()),
        // Not expected on device — worth a line in the log if it ever happens, because everything
        // that reads the payload from here on is reading a guess.
        AppDirSource::Fallback => format!("appdir: current_exe unreadable, falling back to {}", dir.display()),
    }
}

/// The ONE choice between a platform's [`Layout`] and the derivation, made once: [`publish`] sets
/// `Some(layout)`, and the first read of either directory sets `None` ([`choice`]). Whichever comes
/// first stands, so a publish that loses changes nothing and a read never sees a layout that
/// `publish` reported as refused.
static CHOICE: Choice<Layout> = Choice::new();

fn choice() -> Option<&'static Layout> {
    CHOICE.get()
}

/// The last-resort directory `published` states, else [`NO_FALLBACK_DIR`].
fn fallback_of(published: Option<&Layout>) -> &str {
    published.map_or(NO_FALLBACK_DIR, |layout| layout.fallback_dir)
}

/// The payload directory, resolved once: the platform's published [`Layout`] first, then the
/// derivation ([`derive_app_dir`]). It memoises the path; the choice itself is [`CHOICE`]'s.
static APP_DIR: OnceLock<(PathBuf, AppDirSource)> = OnceLock::new();

fn app_dir_resolved() -> &'static (PathBuf, AppDirSource) {
    APP_DIR.get_or_init(|| resolve_app_dir(choice()))
}

/// What [`app_dir`] answers for `published`. A layout whose directory IS the derived one reports the
/// derivation's own provenance, so a platform that states [`Layout::DERIVED`] logs the `appdir:` line
/// it always did; only a directory the derivation would not have named reads `platform layout`.
fn resolve_app_dir(published: Option<&Layout>) -> (PathBuf, AppDirSource) {
    let derived = derive_app_dir_with(fallback_of(published));
    match published {
        Some(layout) => {
            let dir = (layout.payload_dir)();
            if dir == derived.0 {
                derived
            } else {
                (dir, AppDirSource::Platform)
            }
        }
        None => derived,
    }
}

/// The derivation with the published layout's last resort: what a [`Layout::DERIVED`] payload hook answers.
fn derive_app_dir() -> (PathBuf, AppDirSource) {
    derive_app_dir_with(fallback_of(choice()))
}

/// The derivation: the environment (a `sim` build only), then the executable's own place, then
/// `fallback` (the platform's [`Layout::fallback_dir`]).
fn derive_app_dir_with(fallback: &str) -> (PathBuf, AppDirSource) {
    // The simulator's binary lives in `target/<profile>/`, which is not where `appfont.ttf`
    // and the icons are — those ship in `pkg/`. Rather than copy assets around on every
    // build, the simulator is told where the payload is. Compile-time gated, so a television
    // build has no such override and resolves exactly as documented above.
    if ENV_STEERABLE {
        if let Some(d) = std::env::var_os("PLXNATIVE_APP_DIR") {
            let p = PathBuf::from(d);
            if !p.as_os_str().is_empty() {
                return (p, AppDirSource::Env);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        // A macOS **application bundle** puts the executable in `Contents/MacOS/` and its
        // payload in `Contents/Resources/` — the layout every Mac tool, `codesign` included,
        // expects. So on that one platform "next to the binary" is the wrong answer by one
        // hop, and getting it wrong is the SILENT font failure this module's doc opens with:
        // `text.rs` would fall through to a system face and still log `ok=1`.
        if let Some(res) = macos_bundle_resources(&exe) {
            return (res, AppDirSource::MacosBundle);
        }
        if let Some(parent) = exe.parent() {
            if !parent.as_os_str().is_empty() {
                return (parent.to_path_buf(), AppDirSource::CurrentExe);
            }
        }
    }
    (PathBuf::from(fallback), AppDirSource::Fallback)
}

/// Where a platform's files live, stated by the platform (`plx_os::tv::Services::layout`) and
/// published once by the application's entry, before anything reads [`app_dir`] or
/// [`persistent_state_root`] ([`publish`]).
///
/// Two directories, as hooks rather than values, and the last resort for the first as a value: a hosted platform learns its directories at run
/// time, from its host, and answers from what it stored then. **Neither hook may log**: this module
/// never logs, because the event log resolves its own path through it (see [`app_id`]).
/// `payload_dir` must not call [`app_dir`]: it runs inside `app_dir`'s one-time initialiser and
/// would re-enter it. `state_root` must not call [`persistent_state_root`], which calls it on every
/// read; it may read [`app_dir`], as [`Layout::DERIVED`]'s does on a device build.
///
/// The runtime root and the app id are NOT here: the television's C shim freezes both before any
/// Rust runs, so a platform's word on them would be ignored.
#[derive(Clone, Copy)]
pub struct Layout {
    /// The directory the package's read-only payload (fonts, icons, certificates) was installed in.
    pub payload_dir: fn() -> PathBuf,
    /// The directory the app's own record files live under, where the app keeps its records in files.
    pub state_root: fn() -> PathBuf,
    /// The payload directory of last resort, for a process whose executable path cannot be read: the
    /// derivation's final arm, and the directory its `appdir:` line names when it is taken. It is the
    /// platform's own install prefix, so the platform states it (webOS names the Developer Mode one);
    /// [`NO_FALLBACK_DIR`] is a platform with no install prefix to name. A [`Layout::DERIVED`] payload
    /// hook applies it too, so a platform that states only this field gets the derivation with its
    /// last resort.
    pub fallback_dir: &'static str,
}

/// What [`Layout::fallback_dir`] holds for a platform with no install prefix of its own: the current
/// directory. The desktop and Tizen state it (the desktop's executable path always reads, and the
/// Tizen host names the payload in its launch string), and a process that published no layout (a host
/// test) has it.
pub const NO_FALLBACK_DIR: &str = ".";

impl Layout {
    /// Nothing stated: both directories derive from the executable and the environment, exactly as a
    /// process that published no layout resolves them, and the last resort is [`NO_FALLBACK_DIR`]. The
    /// desktop says this, as does the host-test value; webOS says it with its own `fallback_dir`.
    pub const DERIVED: Self = Self {
        payload_dir: || derive_app_dir().0,
        state_root: derive_state_root,
        fallback_dir: NO_FALLBACK_DIR,
    };
}

/// Why [`publish`] refused: [`PublishError::AlreadyPublished`] (a layout was published already, the first
/// one stands) or [`PublishError::AlreadyRead`] ([`app_dir`] or [`persistent_state_root`] was read before the
/// layout arrived, so the derivation is what the process uses). The loser changes nothing; the caller logs
/// it (this module cannot).
pub use crate::choice::PublishError;

/// Publish the platform's [`Layout`], once, before anything reads either directory. A second publish
/// and a publish after the first read of either directory are refused and change nothing: the choice
/// is one cell ([`CHOICE`]) that whoever arrives first fills. **Never logs**: this is the path the
/// event log's own location resolves through (see [`app_id`]), so the caller reports a refusal.
pub fn publish(layout: Layout) -> Result<(), PublishError> {
    CHOICE.publish(layout)
}

/// A file shipped inside the ipk, addressed by name.
pub fn in_app_dir(name: &str) -> PathBuf {
    app_dir().join(name)
}

/// `…/Contents/Resources` when `exe` is the executable of a macOS **application bundle**, else
/// `None` — the one platform where the app's payload is not the executable's own directory.
///
/// Structural, not name-based: it asks whether the two directories above the binary are literally
/// `Contents/MacOS`, which is what makes something a bundle. A `Plyn.app` renamed by the
/// person it was sent to still answers yes; a loose `plxnative-sim` in `target-sim/debug` still
/// answers no, so the dev loop is untouched.
///
/// Must not log — [`runtime_dir`] calls the sibling below and that function's doc explains why a
/// log there deadlocks the process. Cheap enough to keep both on the same rule.
#[cfg(target_os = "macos")]
fn macos_bundle_resources(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let res = contents.join("Resources");
    res.is_dir().then_some(res)
}

#[cfg(not(target_os = "macos"))]
fn macos_bundle_resources(_exe: &Path) -> Option<PathBuf> {
    None
}

/// Where a **bundled macOS app** keeps everything it writes: `~/Library/Application
/// Support/Plyn` (falling back to an existing legacy `PlxNative` directory when present).
///
/// The default runtime root is `/tmp`, which is right on the television and wrong for a Mac app
/// somebody was sent: `auth.json` lives in this root (see [`session_candidates`]), and `/tmp` is
/// swept, so the friend would re-do the QR sign-in every few days without ever learning why. The
/// app bundle itself is not an option either — it may sit in a read-only `/Applications`, and on a
/// signed bundle writing inside `Contents/` invalidates the signature.
///
/// `None` unless this really is a bundle: a plain `make sim-run` keeps taking `/tmp` (or its
/// `PLXNATIVE_RUNTIME_DIR` instance root) exactly as before, so no harness recipe moves.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(target_os = "macos", allow(dead_code))] // FinNative: its own directory, no legacy one
fn pick_macos_app_support(home: &Path, has_plyn: bool, has_legacy: bool) -> PathBuf {
    let base = home.join("Library/Application Support");
    if !has_plyn && has_legacy {
        base.join("PlxNative")
    } else {
        base.join("Plyn")
    }
}

#[cfg(target_os = "macos")]
fn macos_app_support() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    macos_bundle_resources(&exe)?;
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join("Library/Application Support/FinNative"))
}

#[cfg(not(target_os = "macos"))]
fn macos_app_support() -> Option<PathBuf> {
    None
}

/// Where this instance's RUNTIME surfaces live — the `plxnative-*` dev triggers, the remote FIFO,
/// and the logs Rust itself writes (the event log and the panic hook's crash log). Not the app's
/// own files; that is [`app_dir`].
///
/// On the television `src/main.c` opens those same logs before any Rust runs, through
/// [`plx_runtime_path`] — the same resolver, so the two languages cannot disagree — and
/// [`ENV_STEERABLE`] guarantees that answer is not steerable from outside.
///
/// `/tmp` on the television for the app users install, always; `/tmp/<app id>` for a developer
/// build sitting beside it (see [`resolve_runtime_dir`]). Both jail profiles mount the shared
/// system `/tmp`, and every tool, skill and harness recipe addresses those files by absolute path
/// — which is why `make -s print-rundir` exists rather than a second copy of the rule.
///
/// `PLXNATIVE_RUNTIME_DIR` overrides it for exactly one reason: the television serializes the whole
/// dev loop. There is one set, one app instance, and `tests/run.py` jobs kill each other's app if
/// two run at once — so the single global `/tmp/plxnative-*` namespace has never cost anything. A
/// host build removes that constraint, and then the namespace becomes the constraint instead: two
/// simulators booting different screens would read one `plxnative-library` trigger and drain one
/// FIFO. Pointing each instance at its own directory is what lets several run side by side, and
/// keeps every existing recipe — the trigger names, the `ok`/`down`/`ck:X,Y` tokens — working
/// verbatim inside it.
///
/// The override is gated on [`ENV_STEERABLE`], so television builds cannot be steered by the
/// environment. An unsafe flavoured directory disables runtime IO for the process.
///
/// **This function must never log, and nothing it calls may log.** `crate::eventlog::log` resolves the event
/// log's path through this very `OnceLock`, so a `log()` inside the initializer re-enters
/// `get_or_init` on the lock it is already holding and deadlocks the process — before the first
/// line of output exists to explain why. That is not hypothetical: it is what the first version of
/// this function did, and the simulator hung silently at startup with an empty log and no stderr.
///
pub fn runtime_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = resolve_runtime_dir(
            std::env::var_os("PLXNATIVE_RUNTIME_DIR"),
            macos_app_support(),
            app_id(),
        );
        ensure_runtime_dir(d)
    })
}

/// Ensure the simulator's runtime directory exists and is not group/world-writable.
#[cfg(feature = "sim")]
pub fn ensure_sim_runtime_dir(root: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        // Strip trailing slashes (preserving `/`) so `O_NOFOLLOW` applies to the final component.
        let root = root.components().as_path();
        if let Some(parent) = root.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        match std::fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        if root != Path::new("/tmp") && root != Path::new("/private/tmp") {
            let dir = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(root)?;
            let meta = dir.metadata()?;
            let uid = unsafe { libc::geteuid() };
            if meta.uid() == uid && (meta.mode() & 0o022 != 0) && (meta.mode() & 0o1000 == 0) {
                dir.set_permissions(std::fs::Permissions::from_mode(
                    (meta.mode() & 0o7777) & !0o022,
                ))?;
            }
            let meta = dir.metadata()?;
            if (meta.uid() != uid && meta.uid() != 0)
                || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "unsafe simulator runtime directory",
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(root)
    }
}

/// Create the runtime root if it is not `/tmp` itself, and make it world-writable + sticky.
///
/// **1777, deliberately, and it must be a separate `chmod`.** Two different uids write into this
/// directory and neither can be made to go second: the app runs jailed under its own uid and
/// creates its logs there, while `tests/run.py` and `tools/tv-session.sh` arm triggers there over
/// ssh **as root, before the app has ever booted**. Whoever gets there first sets the mode, so any
/// owner-only mode locks the other one out — and the Makefile already records what that failure
/// looks like from the other side: a root-owned event log the jailed app cannot write leaves the
/// file at 0 bytes, which every tool in this repo reports as "no line found", i.e. exactly like a
/// total regression. `/tmp` on the television is itself 1777 for this reason; a per-install root
/// inside it must not be stricter. `mkdir` applies the process umask to its mode, which would
/// silently drop the group/other bits, hence the explicit `fchmod` after it ([`share_runtime_dir`],
/// which also refuses to widen a symlink or a directory this uid does not own).
///
/// Refusals are silent: logging here would re-enter the runtime path initializer.
fn ensure_runtime_dir(d: PathBuf) -> PathBuf {
    // Host roots are selected by the user or launcher and already managed by the host tooling.
    if ENV_STEERABLE || d == Path::new(DEFAULT_RUNTIME_DIR) {
        return d;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // /tmp is a direct child of the system root. A sticky, root-owned /tmp protects the
        // validated flavoured entry against renames by other apps, just as the sticky flavoured
        // directory protects our files inside it. This keeps path-based Rust and C callers safe.
        if std::fs::symlink_metadata(DEFAULT_RUNTIME_DIR)
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o1000 != 0)
        {
            return flavoured_runtime_dir(d, unsafe { libc::geteuid() });
        }
        PathBuf::from(DISABLED_RUNTIME_DIR)
    }
    #[cfg(not(unix))]
    d
}

// The shared resolver has infallible path callers (including the C boot shim).
// Children of this device node fail with ENOTDIR and cannot fall back to another install.
const DISABLED_RUNTIME_DIR: &str = "/dev/null";

#[cfg(unix)]
fn flavoured_runtime_dir(d: PathBuf, owner: u32) -> PathBuf {
    if share_runtime_dir(&d, owner) {
        d
    } else {
        PathBuf::from(DISABLED_RUNTIME_DIR)
    }
}

/// Open without following a symlink and only chmod the checked descriptor. Root may have
/// pre-created a sticky directory through the TV tools. An existing non-sticky directory open
/// to other writers is unsafe even if we own it: its children could already have been replaced.
#[cfg(unix)]
fn share_runtime_dir(d: &Path, owner: u32) -> bool {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    let _ = std::fs::DirBuilder::new().mode(0o700).create(d);
    let Ok(dir) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(d)
    else {
        return false;
    };
    let Ok(meta) = dir.metadata() else {
        return false;
    };
    let mode = meta.mode() & 0o7777;
    if mode == 0o1777 {
        return meta.uid() == owner || meta.uid() == 0;
    }
    meta.uid() == owner
        && (mode & 0o1000 != 0 || mode & 0o022 == 0)
        && dir.set_permissions(std::fs::Permissions::from_mode(0o1777)).is_ok()
}

/// Open a runtime directory without following symlinks and verify that only `euid` or root owns it
/// and that any group/other write permission requires the sticky bit.
#[cfg(unix)]
pub fn open_trusted_runtime_dir(root: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    #[cfg(target_os = "macos")]
    let root = if root == Path::new(DEFAULT_RUNTIME_DIR) {
        Path::new("/private/tmp")
    } else {
        root
    };
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)?;
    let meta = dir.metadata()?;
    let uid = unsafe { libc::geteuid() };
    if (meta.uid() != uid && meta.uid() != 0)
        || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unsafe runtime directory",
        ));
    }
    Ok(dir)
}

/// The television's runtime root, and the only one a television build can ever have.
const DEFAULT_RUNTIME_DIR: &str = "/tmp";

/// The decision behind [`runtime_dir`], as a pure function of the environment.
///
/// Split out solely so it is testable: `runtime_dir` memoises into a process-wide `OnceLock`, so a
/// test that set the variable and called it would fix the value for every LATER test in the same
/// binary — including the one asserting that an empty trigger reads as `Some("")`, which resolves
/// its own write path through this same root. That is the crate-global-seam hazard `testlock`
/// exists for, and here it is avoidable outright rather than lockable.
///
/// `bundled` is the second-choice root for a host build that is a real macOS app bundle (see
/// [`macos_app_support`]). It is a PARAMETER rather than a call inside, for the same testability
/// reason: it reads `current_exe` and `HOME`, neither of which a test can pin. `app_id` is a
/// parameter for the same reason.
///
/// **A flavoured install gets its own root, and the app users get keeps `/tmp` byte for byte.**
/// Two installs on one television otherwise share one event log (the launching one TRUNCATES it),
/// one append-only crash log with nothing in it saying which binary faulted, one `plxnative-remote`
/// FIFO, one `:8910` capture listener and one trigger namespace — a set of collisions whose
/// symptom is never an error, only evidence about the wrong process. Because every one of those
/// surfaces already composes on [`in_runtime_dir`], moving the ROOT separates all of them at once,
/// and leaves the ~40 trigger names, the `dev::DIAG` list and every existing recipe spelled
/// exactly as they are — inside the new root.
///
/// **The separator is a DOT and that is load-bearing.** `dev::any_trigger_present` scans this
/// directory for entries beginning `plxnative-` to decide whether the boot is automated, so a
/// sibling root spelled with a HYPHEN after `plxnative` would itself read as an armed trigger and
/// silently mark the OTHER install's boot as automated. The full app id contains no `plxnative-`, so it cannot. (The bad name
/// is deliberately not written out here: the trigger catalog this project publishes is a `grep` for
/// that very prefix over these sources, so spelling it would mint a catalog entry for a trigger
/// that must never exist.) (That function also
/// grew a file-type filter, which is the second, independent reason.)
fn resolve_runtime_dir(
    env: Option<std::ffi::OsString>,
    bundled: Option<PathBuf>,
    app_id: &str,
) -> PathBuf {
    // Tier-B `cfg!` rather than `#[cfg]`: both arms stay type-checked in every feature set, so the
    // host branch cannot rot while nobody is building the simulator.
    if ENV_STEERABLE {
        if let Some(d) = env {
            if !d.is_empty() {
                return PathBuf::from(d);
            }
        }
        // An explicit instance root still wins — `make sim-shot` and every parallel-simulator
        // recipe pass one, and a bundle handed a root must honour it.
        if let Some(p) = bundled {
            return p;
        }
    }
    // FinNative: on the television the stable install takes `/tmp/<app id>` like a flavour does,
    // because the bare `/tmp` is a stable PlxNative's and the two would overwrite each other's logs.
    // A host build keeps `/tmp`; `make sim` and the test runners pass their own root anyway.
    if ENV_STEERABLE && app_id == STABLE_APP_ID {
        return PathBuf::from(DEFAULT_RUNTIME_DIR);
    }
    Path::new(DEFAULT_RUNTIME_DIR).join(app_id)
}

/// **The runtime root, for `src/main.c`** — write `<root>/<name>` into `out`, and return 1 on
/// success or 0 if it does not fit.
///
/// This exists because of an ordering fact and a guarantee that used to be a promise. `main.c`
/// opens the event log, the crash log and the stderr capture before a single line of Rust runs,
/// and it cannot see this module — so until now it named all three by absolute literal, and
/// [`ENV_STEERABLE`] existed to guarantee that Rust could never resolve them anywhere else. With a
/// per-install runtime root that guarantee has to hold across a value that is no longer constant,
/// and two definitions of it — one in C, one here — is precisely the split-brain that doc warns
/// about: `main.c` would truncate a log at `/tmp` while Rust appended to another, and the crash
/// report you built afterwards would be missing whichever half you did not look at.
///
/// So there is still exactly one resolver, and C asks it. Calling into the staticlib this early is
/// safe — it touches no global beyond its own `OnceLock` and allocates — and it must stay that
/// way: like everything on this path it MUST NOT log, or it re-enters the lock it is initializing
/// (see [`runtime_dir`]).
///
/// # Safety
/// `name` must be a valid NUL-terminated C string; `out` must point to at least `cap` writable
/// bytes. The result is NUL-terminated whenever this returns 1.
#[no_mangle]
pub unsafe extern "C" fn plx_runtime_path(
    name: *const std::os::raw::c_char,
    out: *mut std::os::raw::c_char,
    cap: usize,
) -> std::os::raw::c_int {
    if name.is_null() || out.is_null() || cap == 0 {
        return 0;
    }
    let name = std::ffi::CStr::from_ptr(name)
        .to_string_lossy()
        .into_owned();
    let p = in_runtime_dir(&name);
    let bytes = p.as_os_str().as_encoded_bytes();
    if bytes.len() + 1 > cap {
        return 0;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
    *out.add(bytes.len()) = 0;
    1
}

/// Create-only runtime logs, and the one rewritten snapshot ([`A11Y_STATE`], which a dev build
/// REPLACES on each `state:<nonce>` request through the fixed temp name [`A11Y_STATE_TMP`]; it holds
/// titles and rating keys, so the erasure sweep removes both names). Rust producers and the privacy
/// erasure sweep share these names; the test below extracts the C boot shim's sinks too, so adding
/// one cannot leave Delete all local data with a stale second list.
pub mod runtime_file {
    pub const EVENTS: &str = "plxnative-events.log";
    pub const CRASH: &str = "plxnative-crash.log";
    pub const STDERR: &str = "plxnative-stderr.log";
    pub const STORAGE_DIAGNOSTICS: &str = "plxnative-diag.log";
    pub const ANIMATION: &str = "plxnative-anim.log";
    pub const GST: &str = "plxnative-gst.log";
    pub const PLAYBACK_DIAGNOSTICS: &str = "plxnative-playback.log";
    pub const GPU_TIME: &str = "plxnative-gputime.jsonl";
    pub const HARDWARE_COUNTERS: &str = "plxnative-hwcnt.jsonl";
    /// The accessibility state a `state:<nonce>` request writes (`app/a11y_state.rs`): rewritten
    /// atomically, never appended to.
    pub const A11Y_STATE: &str = "plxnative-a11y.json";
    /// The fixed temp name that write goes through before the rename. Fixed, so a temp a crash left
    /// behind is a name `dev.rs`'s `DIAG` can list and the erasure sweep can remove.
    pub const A11Y_STATE_TMP: &str = "plxnative-a11y.json.tmp";

    pub const CONTROL_STATE: &str = "state.json";

    pub const LOGS: [&str; 12] = [
        EVENTS,
        CRASH,
        STDERR,
        STORAGE_DIAGNOSTICS,
        ANIMATION,
        GST,
        PLAYBACK_DIAGNOSTICS,
        GPU_TIME,
        HARDWARE_COUNTERS,
        A11Y_STATE,
        A11Y_STATE_TMP,
        CONTROL_STATE,
    ];
}

/// A runtime surface inside [`runtime_dir`], addressed by its bare name (`plxnative-…` included).
///
/// Everything that opens one of these goes through here, so the instance root has a single
/// definition. `dev.rs` is still the only module allowed to name a TRIGGER — this is the path
/// arithmetic underneath it, shared with the remote FIFO.
pub fn in_runtime_dir(name: &str) -> PathBuf {
    runtime_dir().join(name)
}

/// Candidate locations for the persisted session, best first.
///
/// Ordering rationale — the first entry must stay first: `/media/developer/<id>-auth.json` is
/// deliberately OUTSIDE the app directory because appinstalld replaces that directory wholesale on
/// every (re)install, which silently signed the user out. It is writable in the Developer Mode
/// jail and it survives a reinstall, so it remains the preferred home.
///
/// Under the production jail that path does not exist, and the app dir itself is `root:5000 0755`
/// — not writable by the jailed uid. `/media/internal` is `mount rw` in that profile and is the
/// only persistent writable location there, so it is the second candidate. The app dir is third
/// on the theory that a future layout may make it writable; the legacy in-app-dir path comes next
/// and is read-only in practice (migration).
///
/// **The runtime directory is the LAST candidate on a device install, after every durable path
/// above, and that order is load-bearing.** A 2026-09-20 report from an unrooted webOS 4.4.3 set
/// (Dev Mode, no ssh) signed in successfully and then hit `session: could not persist to ANY
/// candidate path` — none of `/media/developer`, `/media/internal` or the app dir accepted the
/// write on that jail. But the app's own event log was reaching
/// `/tmp/<app id>/plxnative-events.log` on that same television: `/tmp` is `mount rw, mode 1777`
/// in both jail profiles and the per-install runtime root under it is app-owned (see
/// [`runtime_dir`]), so it is the one thing this jail class guarantees is writable. It is offered
/// last, never first, because `/tmp` is swept on reboot — a save that lands only here is NOT
/// durable, and every candidate ahead of it that DOES survive a reboot must keep winning exactly
/// as before. (`session::save_legacy_fallback_locked`'s caller already reports a save this
/// uncertain through the same non-durable/`Uncertain` class an unconfirmed canonical commit uses,
/// so landing here is never mistaken for a durable save.)
pub fn session_candidates() -> Vec<PathBuf> {
    session_candidates_for(ENV_STEERABLE, app_id(), runtime_dir())
}

fn session_candidates_for(steerable: bool, id: &str, runtime: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    // A steerable build gets its own identity, first. Without this every concurrent simulator
    // falls through the two `/media/…` candidates (absent off-device) into `in_app_dir`, i.e. the
    // repo's own `pkg/auth.json` — so they SHARE one session file containing `account_token`,
    // `server.token` and `user.token`. That breaks the very concurrency the instance root exists
    // to provide (one simulator switching profile mutates another's), and it drops live
    // credentials into the payload directory of a public repository. The `.gitignore` entry for
    // that path is a guard against the symptom; this is the cause.
    if steerable {
        v.push(runtime.join("auth.json"));
    }
    // Named for THIS install, so two flavours on one television do not share one sign-in. The
    // file holds the client identifier, the account token, every per-(user, server) PMS token and
    // the Plex Home roster — sharing it means a sign-out in the developer build signs you out of
    // the build you watch with, a profile switch in one decides who the other resumes as, and two
    // processes race a file whose `save()` is best-effort. The two installs are genuinely two
    // devices; `plex::identity::device_name` is what keeps them distinguishable in the account's
    // authorized-device list once they are.
    v.extend([
        PathBuf::from(format!("/media/developer/{id}-auth.json")),
        PathBuf::from(format!("/media/internal/.{id}-auth.json")),
        in_app_dir("auth.json"),
    ]);
    // The legacy in-app-dir path is a MIGRATION source and it names the SHIPPED install's directory
    // by literal (a webOS migration fact, the one `LEGACY_APP_DIR` keeps in this module: it is NOT the
    // platform's last resort, which `Layout::fallback_dir` states), so ONLY `STABLE_APP_ID`
    // (`com.beb.plxnative`) may offer it — never `flavour().is_none()`, which would also match
    // independent app IDs such as `tv.plyn.webos` and leak Homebrew's Plex session across apps.
    if id == STABLE_APP_ID {
        v.push(PathBuf::from(LEGACY_APP_DIR).join("auth.json"));
    }
    // A device install (never `ENV_STEERABLE`) gets the runtime directory too — but only here,
    // strictly after every candidate above, so an install whose durable jail path IS writable
    // (today's ordinary case) sees no change at all. A steerable build already has this same path
    // FIRST for a different reason (see above) and must not get it a second time, or two entries
    // in this list would resolve to the identical file. `app_id()` differs per flavour, and so
    // does `runtime_dir()` (see [`resolve_runtime_dir`]), so two installs on one television still
    // do not share this fallback either.
    if !steerable && runtime != Path::new(DISABLED_RUNTIME_DIR) {
        v.push(runtime.join("auth.json"));
    }
    v
}

/// Candidate locations for the telemetry decision, best first — **the same tier as the session**,
/// and that choice has a consequence worth stating rather than discovering.
///
/// It goes here, not in [`runtime_dir`], because the runtime root on a television is `/tmp` and
/// `/tmp` is cleared by a reboot: a consent decision that evaporated overnight would re-ask a
/// person who had already answered, which is both worse for them and the exact pattern that makes
/// a consent prompt feel like nagging rather than a choice.
///
/// **So it outlives an uninstall** — webOS gives a native app no uninstall hook, so nothing can
/// clear this on the way out — **but not a sign-out**: the decision belongs to the account that
/// gave it, and `auth::forget_account` unlinks every candidate here (through `telemetry::forget`)
/// when that account signs out, so a change of owner IS a fresh question. That is also why the
/// file holds a DECISION and, only after opt-in, one random identifier PER CHANNEL (the
/// crash-report id and the analytics id, each owned by its own switch) — and why withdrawing a
/// channel DELETES its identifier rather than merely disabling it. Recorded in `PRIVACY.md`,
/// because a user cannot audit a file they cannot reach.
///
/// Outside the `plxnative-` trigger namespace by construction, since it is not in the runtime root
/// at all — so it cannot suppress the who's-watching picker the way anything in `/tmp` would.
/// Where the image cache may live (`imgcache`), best first: the session file's search
/// order, as DIRECTORIES. `/media/developer` under the Developer Mode jail, `/media/internal`
/// under the production one, the app dir as a theory, and a steerable build's instance root
/// first of all so two simulators never share (or race) one cache.
///
/// `/media/developer/temp` comes after both: on a 2016 set running webOS 3.4.3 it is the only
/// persistent directory a Developer Mode app may write (`/media/developer` is root-owned there and
/// `/media/internal` is read-only), so without it that set re-downloaded every poster every time.
/// It shares the partition installed apps live on, which is why `imgcache` sizes its ceiling from
/// the free space rather than taking its fixed one.
///
/// That directory is mode 777, so the cache directory inside it must be created owner-only, or any
/// other process could read the posters; [`image_cache_dir_is_private`] names it.
pub fn image_cache_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if ENV_STEERABLE {
        v.push(in_runtime_dir("imgcache"));
    }
    let id = app_id();
    v.extend([
        PathBuf::from(format!("/media/developer/{id}-imgcache")),
        PathBuf::from(format!("/media/internal/.{id}-imgcache")),
        PathBuf::from(format!("/media/developer/temp/{id}-imgcache")),
        in_app_dir("imgcache"),
    ]);
    v
}

/// Whether `imgcache` must create this candidate owner-only: it sits directly in the world-writable
/// `/media/developer/temp`. The other candidates keep the mode they are given.
pub fn image_cache_dir_is_private(path: &Path) -> bool {
    path.parent() == Some(Path::new("/media/developer/temp"))
}

/// Where the installed player-HUD packages may live (`data::hudpacks`), best first, on
/// [`image_cache_candidates`]'s pattern and keyed by [`app_id`] so two flavours never share a store
/// (a debug build's unreviewed sideload must never reach the stable install):
///
/// 1. a steerable (`sim`) build: [`in_runtime_dir`]`("huds")` FIRST, so two simulators never share one;
/// 2. `/media/developer/{id}-huds` (Developer Mode: rw, survives a reinstall);
/// 3. `/media/internal/.{id}-huds` (the production jail's persistent rw location);
/// 4. `/media/developer/temp/{id}-huds` when (2) is refused, created owner-only
///    ([`hud_dir_is_private`]);
/// 5. a device build: [`in_runtime_dir`]`("huds")` LAST. That is `/tmp` on the television, which a
///    restart clears, so a package only this one took is installed "until restart"; the caller marks
///    that candidate (the first one on a steerable build is an ordinary directory).
///
/// `in_app_dir` is never a candidate: the jailed uid cannot write there.
pub fn hud_candidates() -> Vec<PathBuf> {
    install_dir_candidates(ENV_STEERABLE, app_id(), "huds", in_runtime_dir("huds"))
}

/// Where device-level update-check state (`update-check.json`) lives, best first — the same
/// install-scoped ladder as [`hud_candidates`], keyed by [`app_id`] and `"update"`, so it
/// survives sign-out and never collides across app flavours (`com.beb.plxnative` vs `.debug`).
///
/// `in_app_dir` is never a candidate: the jailed uid cannot write there.
pub fn update_check_dirs() -> Vec<PathBuf> {
    install_dir_candidates(ENV_STEERABLE, app_id(), "update", in_runtime_dir("update"))
}

/// Install-scoped storage candidate ladder for `kind` (`"huds"`, `"update"`), parameterised on
/// build kind, install id, and runtime-root directory so tests pin both build kinds and flavours
/// in one build.
fn install_dir_candidates(steerable: bool, id: &str, kind: &str, runtime: PathBuf) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if steerable {
        v.push(runtime.clone());
    }
    v.extend([
        PathBuf::from(format!("/media/developer/{id}-{kind}")),
        PathBuf::from(format!("/media/internal/.{id}-{kind}")),
        PathBuf::from(format!("/media/developer/temp/{id}-{kind}")),
    ]);
    if !steerable {
        v.push(runtime);
    }
    v
}

#[cfg(test)]
fn hud_candidate_list(steerable: bool, id: &str, runtime: PathBuf) -> Vec<PathBuf> {
    install_dir_candidates(steerable, id, "huds", runtime)
}

/// Whether an install-scoped store runner must create this candidate owner-only, and refuse one it
/// finds that another uid owns or that is a symlink: it sits directly in a directory anyone can
/// write. That is the shared `/media/developer/temp` and, on a device, the runtime root (`/tmp`, or
/// the 1777 `/tmp/<id>`), where the last-resort candidate would otherwise be a name another process
/// could pre-create.
/// The other candidates keep the mode they are given.
pub fn install_dir_is_private(path: &Path) -> bool {
    install_dir_is_private_in(ENV_STEERABLE, runtime_dir(), path)
}

/// [`install_dir_is_private`] for a given build kind and runtime root. A simulator's runtime root
/// has one writer and is not widened, so only a device's counts.
fn install_dir_is_private_in(steerable: bool, runtime: &Path, path: &Path) -> bool {
    path.parent() == Some(Path::new("/media/developer/temp")) || (!steerable && path.parent() == Some(runtime))
}

/// Legacy alias for [`install_dir_is_private`].
pub fn hud_dir_is_private(path: &Path) -> bool {
    install_dir_is_private(path)
}

#[cfg(test)]
fn hud_dir_is_private_in(steerable: bool, runtime: &Path, path: &Path) -> bool {
    install_dir_is_private_in(steerable, runtime, path)
}

/// The spool, beside the decision that authorised it.
///
/// **Same directories, same search order, different file** — and not merged into
/// `telemetry.json` for one reason: the decision is small, rewritten rarely and must survive
/// anything, while the spool is up to half a megabyte rewritten after every flush. Sharing one file
/// would put the consent record itself at risk on every single upload, which is the one piece of
/// state whose loss changes what the app is allowed to do.
pub fn telemetry_spool_candidates() -> Vec<PathBuf> {
    telemetry_sibling_candidates("telemetry-spool.bin")
}

/// `telemetry.json`'s candidate directories and search order, naming `file` instead.
fn telemetry_sibling_candidates(file: &str) -> Vec<PathBuf> {
    telemetry_candidates()
        .into_iter()
        .map(|p| {
            p.with_file_name(p.file_name().map_or_else(
                || file.into(),
                |n| n.to_string_lossy().replace("telemetry.json", file),
            ))
        })
        .collect()
}

/// How much of the append-only crash log has already been reported, beside the spool.
///
/// **A watermark rather than a truncation, and that is the whole reason this file exists.**
/// `plxnative-crash.log` is append-only and survives a relaunch BY DESIGN — `docs/agent-reference.md` names it the
/// thing to read after a crash-and-restart and `tools/crash-report.sh` parses it — so the telemetry
/// reader may not consume it. Recording a byte offset lets a human and this module read the same
/// file without either disturbing the other.
///
/// Not in the runtime root with the log it points into, deliberately. The runtime root is `/tmp` on
/// this television: a watermark that vanished with a reboot would re-report every crash still in
/// the log, and the one thing worse than losing a crash report is sending it four times. It lives
/// beside the decision that authorised sending it, which is also the directory that survives a
/// reinstall.
pub fn telemetry_crashmark_candidates() -> Vec<PathBuf> {
    telemetry_sibling_candidates("telemetry-crashmark.json")
}

/// The open release-health session (`telemetry::session`), beside the decision that authorised it.
///
/// **Persistent, not in the runtime root.** A session that was open when the television lost power
/// or the process was killed is only knowable on the next boot, and the runtime root is `/tmp`,
/// which a restart clears: the state would vanish with exactly the death it exists to record.
/// Written rarely (at the session's start and at most every five minutes of activity), deleted
/// when the session ends, on withdrawal and on sign-out.
pub fn telemetry_session_candidates() -> Vec<PathBuf> {
    telemetry_sibling_candidates("telemetry-session.json")
}

pub fn telemetry_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    // A steerable build keeps its own, for exactly the reason the session file does: several
    // simulators must not share one decision (or one identifier).
    if ENV_STEERABLE {
        v.push(in_runtime_dir("telemetry.json"));
    }
    let id = app_id();
    v.extend([
        PathBuf::from(format!("/media/developer/{id}-telemetry.json")),
        PathBuf::from(format!("/media/internal/.{id}-telemetry.json")),
        in_app_dir("telemetry.json"),
    ]);
    // No legacy/migration entry, and no `flavour().is_none()` arm: there is no older location, and
    // the two installs are two devices — a decision taken in one is not a decision about the other.
    v
}

/// Candidate locations of the retired **last place** bookmark (`coldstart`).
///
/// Builds before 2026-09-01 wrote into these persistent locations. The current build only removes
/// them during migration; it never reads or writes a route bookmark. Keep the exact old resolution
/// (including steerable simulator and per-flavour names) so every former location is retired.
pub fn obsolete_last_place_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    // Steerable simulators used their own instance root.
    if ENV_STEERABLE {
        v.push(in_runtime_dir("lastplace.json"));
    }
    // The old names were per install, so debug and stable must both remove only their own file.
    let id = app_id();
    v.extend([
        PathBuf::from(format!("/media/developer/{id}-lastplace.json")),
        PathBuf::from(format!("/media/internal/.{id}-lastplace.json")),
        in_app_dir("lastplace.json"),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    /// Only the candidate inside the world-writable `/media/developer/temp` is created owner-only.
    #[test]
    fn only_the_shared_temp_image_cache_directory_is_private() {
        let c = super::image_cache_candidates();
        let private: Vec<_> = c
            .iter()
            .filter(|p| super::image_cache_dir_is_private(p))
            .collect();
        assert_eq!(private.len(), 1, "{c:?}");
        assert!(private[0].starts_with("/media/developer/temp"), "{c:?}");
    }

    /// The HUD store's candidates, in the spec's order, for both build kinds and every flavour: the
    /// runtime directory comes FIRST on a steerable build and LAST (the `/tmp`-backed fallback) on a
    /// device build, never twice, and `in_app_dir` is never offered.
    #[test]
    fn hud_candidates_are_ordered_per_build_kind_and_keyed_by_the_install_id() {
        use std::path::PathBuf;
        let runtime = PathBuf::from("/run/instance/huds");
        for id in [super::STABLE_APP_ID, "com.beb.plxnative.debug", "com.beb.plxnative.nightly"] {
            let persistent = vec![
                PathBuf::from(format!("/media/developer/{id}-huds")),
                PathBuf::from(format!("/media/internal/.{id}-huds")),
                PathBuf::from(format!("/media/developer/temp/{id}-huds")),
            ];
            let mut steerable = vec![runtime.clone()];
            steerable.extend(persistent.clone());
            let mut device = persistent;
            device.push(runtime.clone());
            assert_eq!(super::hud_candidate_list(true, id, runtime.clone()), steerable, "{id}");
            assert_eq!(super::hud_candidate_list(false, id, runtime.clone()), device, "{id}");
        }
    }

    /// Two flavours never share a HUD directory: every persistent candidate differs.
    #[test]
    fn hud_candidates_of_two_flavours_share_no_persistent_directory() {
        let rt = |name: &str| std::path::PathBuf::from(format!("/tmp/{name}/huds"));
        let stable = super::hud_candidate_list(false, super::STABLE_APP_ID, rt("a"));
        let debug = super::hud_candidate_list(false, "com.beb.plxnative.debug", rt("b"));
        for (a, b) in stable.iter().zip(&debug) {
            assert_ne!(a, b);
        }
    }

    /// The live answer is the build kind's list, for this install's id and runtime root, and the app
    /// directory is not in it.
    #[test]
    fn hud_candidates_answer_for_this_build_and_never_offer_the_app_dir() {
        let live = super::hud_candidates();
        let want =
            super::hud_candidate_list(super::ENV_STEERABLE, super::app_id(), super::in_runtime_dir("huds"));
        assert_eq!(live, want);
        let runtime = super::in_runtime_dir("huds");
        assert_eq!(live.iter().filter(|p| **p == runtime).count(), 1, "{live:?}");
        assert_eq!(live.len(), 4, "{live:?}");
        assert!(!live.contains(&super::in_app_dir("huds")), "{live:?}");
        let at = if super::ENV_STEERABLE { 0 } else { live.len() - 1 };
        assert_eq!(live[at], runtime, "{live:?}");
    }

    /// A candidate directly inside a directory anyone can write is created owner-only: the shared
    /// `/media/developer/temp`, and on a device the runtime root (`/tmp`, or the 1777 `/tmp/<id>`),
    /// whose last-resort candidate would otherwise be a name another process could pre-create. A
    /// simulator's runtime root has one writer and is not widened.
    #[test]
    fn hud_dir_is_private_only_inside_a_world_writable_directory() {
        use std::path::Path;
        let device = |id: &str| super::hud_candidate_list(false, id, Path::new("/tmp").join(id).join("huds"));
        for id in ["plxnative", "plxnative-nightly"] {
            let c = device(id);
            let private: Vec<_> = c
                .iter()
                .filter(|p| super::hud_dir_is_private_in(false, &Path::new("/tmp").join(id), p))
                .collect();
            assert_eq!(private.len(), 2, "{c:?}");
            assert!(private[0].starts_with("/media/developer/temp"), "{c:?}");
            assert_eq!(*private[1], Path::new("/tmp").join(id).join("huds"), "{c:?}");
        }
        // The stable install's runtime root is plain `/tmp`.
        let stable = super::hud_candidate_list(false, "plxnative", Path::new("/tmp/huds").to_path_buf());
        let in_tmp = |p: &Path| super::hud_dir_is_private_in(false, Path::new("/tmp"), p);
        assert!(in_tmp(stable.last().unwrap()));
        assert!(!in_tmp(Path::new("/media/developer/plxnative-huds")));
        assert!(!in_tmp(Path::new("/media/internal/.plxnative-huds")));
        // A simulator's runtime root is its own.
        let sim = super::hud_candidate_list(true, "plxnative", Path::new("/work/run/huds").to_path_buf());
        let private: Vec<_> =
            sim.iter().filter(|p| super::hud_dir_is_private_in(true, Path::new("/work/run"), p)).collect();
        assert_eq!(private.len(), 1, "{sim:?}");
        assert!(private[0].starts_with("/media/developer/temp"), "{sim:?}");
        // This build kind agrees with the helper.
        let c = super::hud_candidates();
        let here: Vec<_> = c.iter().filter(|p| super::hud_dir_is_private(p)).collect();
        assert_eq!(here.len(), if super::ENV_STEERABLE { 1 } else { 2 }, "{c:?}");
    }

    /// The install-scoped directory ladder serves `"update"` beside `"huds"` with the exact same
    /// steerable-first / device-last ordering, install-id isolation, and private-root classification.
    #[test]
    fn install_dir_candidates_and_update_check_dirs_follow_the_shared_ladder() {
        use std::path::{Path, PathBuf};
        let rt_update = super::in_runtime_dir("update");
        let live = super::update_check_dirs();
        assert_eq!(
            live,
            super::install_dir_candidates(super::ENV_STEERABLE, super::app_id(), "update", rt_update.clone())
        );
        assert_eq!(live.len(), 4, "{live:?}");
        assert!(!live.contains(&super::in_app_dir("update")), "{live:?}");
        let expected_idx = if super::ENV_STEERABLE { 0 } else { live.len() - 1 };
        assert_eq!(live[expected_idx], rt_update);

        let rt = PathBuf::from("/tmp/com.beb.plxnative.debug/update");
        let dev = super::install_dir_candidates(false, "com.beb.plxnative.debug", "update", rt.clone());
        assert_eq!(
            dev,
            vec![
                PathBuf::from("/media/developer/com.beb.plxnative.debug-update"),
                PathBuf::from("/media/internal/.com.beb.plxnative.debug-update"),
                PathBuf::from("/media/developer/temp/com.beb.plxnative.debug-update"),
                rt.clone(),
            ]
        );
        let steerable = super::install_dir_candidates(true, "com.beb.plxnative.debug", "update", rt.clone());
        assert_eq!(steerable[0], rt);
        assert_eq!(steerable[1..], dev[..3]);

        let priv_count = dev
            .iter()
            .filter(|p| super::install_dir_is_private_in(false, Path::new("/tmp/com.beb.plxnative.debug"), p))
            .count();
        assert_eq!(priv_count, 2);
        let live_priv = live.iter().filter(|p| super::install_dir_is_private(p)).count();
        assert_eq!(live_priv, if super::ENV_STEERABLE { 1 } else { 2 });
    }

    /// The runtime root is a path in the shared, sticky `/tmp`, and `ensure_runtime_dir` chmods it
    /// 1777 — so what stands at that name decides what gets widened. A co-resident app that can
    /// create names in `/tmp` can plant a SYMLINK there to a directory this app owns (a plain
    /// `set_permissions` follows it and makes the TARGET 1777), or pre-create the directory under
    /// its own uid. Neither may be chmod'ed: only a real directory this uid owns is ours to widen.
    #[cfg(unix)]
    #[test]
    fn the_runtime_root_is_never_chmoded_through_a_symlink_or_when_foreign_owned() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        let base = crate::testscratch::process_dir("plx-runtime-root");
        let euid = unsafe { libc::geteuid() };
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().mode() & 0o7777;
        let disabled = std::path::Path::new(super::DISABLED_RUNTIME_DIR);

        // A name that does not exist is created, and made 1777 whatever the umask says.
        let fresh = base.join("fresh");
        assert_eq!(super::flavoured_runtime_dir(fresh.clone(), euid), fresh);
        assert_eq!(mode(&fresh), 0o1777, "a new runtime root is world-writable and sticky");

        // A real directory this uid owns is widened (the install-time shape: created, then chmod'ed).
        let ours = base.join("ours");
        std::fs::create_dir(&ours).unwrap();
        std::fs::set_permissions(&ours, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(super::flavoured_runtime_dir(ours.clone(), euid), ours);
        assert_eq!(mode(&ours), 0o1777);

        // A symlink at the name is refused: its target keeps its mode.
        let target = base.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = base.join("link");
        symlink(&target, &link).unwrap();
        assert_eq!(
            super::flavoured_runtime_dir(link, euid),
            disabled,
            "a refused directory must never reach runtime callers"
        );
        assert_eq!(mode(&target), 0o700, "a symlinked runtime root must not widen its target");

        // A directory owned by someone else is refused (a foreign uid is simulated by passing a
        // different expected owner; the directory itself is ours, at 0700).
        let foreign = base.join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            super::flavoured_runtime_dir(foreign.clone(), euid.wrapping_add(1)),
            disabled,
            "a directory owned by another uid must never reach runtime callers"
        );
        assert_eq!(mode(&foreign), 0o700, "a directory another uid owns is not ours to chmod");

        let unsafe_mode = base.join("nonsticky");
        std::fs::create_dir(&unsafe_mode).unwrap();
        std::fs::set_permissions(&unsafe_mode, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(super::flavoured_runtime_dir(unsafe_mode.clone(), euid), disabled);
        assert_eq!(mode(&unsafe_mode), 0o777);

        if euid == 0 {
            assert_eq!(
                super::flavoured_runtime_dir(fresh.clone(), 1),
                fresh,
                "root may prepare the sticky directory before the app launches"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_trusted_runtime_dir_accepts_private_or_sticky_dirs_and_rejects_symlinks_or_writable_dirs() {
        use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
        let base = std::env::temp_dir().join(format!("plx-trusted-rtdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::DirBuilder::new().mode(0o700).create(&base).unwrap();

        let private = base.join("private");
        std::fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(super::open_trusted_runtime_dir(&private).is_ok());

        let sticky = base.join("sticky");
        std::fs::create_dir(&sticky).unwrap();
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(super::open_trusted_runtime_dir(&sticky).is_ok());

        for bad_mode in [0o777, 0o775] {
            let bad = base.join(format!("bad-{bad_mode:o}"));
            std::fs::create_dir(&bad).unwrap();
            std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            let err = super::open_trusted_runtime_dir(&bad).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "mode {bad_mode:o} must fail");
        }

        let alias = base.join("alias");
        symlink(&private, &alias).unwrap();
        assert!(super::open_trusted_runtime_dir(&alias).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn c_boot_log_sinks_are_in_the_shared_runtime_catalog() {
        let source = include_str!("../../../src/main.c");
        let names: Vec<&str> = source
            .split("runtime_path(\"")
            .skip(1)
            .filter_map(|tail| tail.split_once('"').map(|(name, _)| name))
            .filter(|name| name.ends_with(".log"))
            .collect();
        assert!(!names.is_empty(), "the C boot-log catalog went vacuous");
        for name in names {
            assert!(
                super::runtime_file::LOGS.contains(&name),
                "C boot log {name} is absent from the shared deletion catalog"
            );
        }
    }

    /// `app_dir` must hand back an ABSOLUTE directory and must not panic however it got there.
    ///
    /// This used to say it exercised the install-prefix fallback, because `read_link` of
    /// `/proc/self/exe` fails on the dev Mac. It no longer does: `current_exe` answers on both
    /// platforms, so the fallback is now a guard neither reaches and this asserts the property
    /// rather than the arm. (The last arm answers the platform's `Layout::fallback_dir`, which is the
    /// neutral relative `.` for a platform with no install prefix; no host reaches it.)
    #[test]
    fn app_dir_is_absolute_and_infallible() {
        let d = super::app_dir();
        assert!(
            d.is_absolute(),
            "app dir must be absolute, got {}",
            d.display()
        );
        assert!(!d.as_os_str().is_empty());
    }

    /// The app id is the INSTALL DIRECTORY's name, and only when that directory really is a webOS
    /// `applications/<id>` — which is what stops a host build from calling itself `debug`.
    ///
    /// Both install prefixes must answer, because which one a set uses is not ours to choose:
    /// Developer Mode unpacks under `/media/developer/apps`, the Homebrew Channel under
    /// `/media/cryptofs/apps`, and the app has to be the same app either way.
    #[test]
    fn the_app_id_is_the_install_directory_and_only_a_real_one() {
        use std::path::Path;
        let dev = "/media/developer/apps/usr/palm/applications/io.github.tiper.finnative.debug/plxnative";
        let hbc = "/media/cryptofs/apps/usr/palm/applications/io.github.tiper.finnative/plxnative";
        let nightly =
            "/media/developer/apps/usr/palm/applications/io.github.tiper.finnative.nightly/plxnative";
        assert_eq!(
            super::installed_app_id(Path::new(dev)).as_deref(),
            Some("io.github.tiper.finnative.debug")
        );
        assert_eq!(
            super::installed_app_id(Path::new(hbc)).as_deref(),
            Some("io.github.tiper.finnative")
        );
        assert_eq!(
            super::installed_app_id(Path::new(nightly)).as_deref(),
            Some("io.github.tiper.finnative.nightly")
        );
        // A host build: the parent is `debug`, whose parent is `target-sim` — not `applications`.
        // Without this arm the simulator would mint an app called `debug`, take `/tmp/debug` as its
        // runtime root and look for a session file named after it.
        assert!(super::installed_app_id(Path::new(
            "/repo/rust-modules/target-sim/debug/plxnative-sim"
        ))
        .is_none());
        // The macOS bundle layout, for the same reason.
        assert!(super::installed_app_id(Path::new(
            "/A/Plyn.app/Contents/MacOS/plxnative-sim"
        ))
        .is_none());
        // …and the real process resolves to SOMETHING, on either platform, without panicking.
        assert!(!super::app_id().is_empty());
    }

    /// A flavour is a dotted SUFFIX of the stable id, and the app users get has none. The whole
    /// two-install mechanism keys on this, so the two cases are worth pinning: a `Some("")` (the
    /// id with a bare trailing dot) or a `Some(_)` for the stable id would give the shipped app a
    /// flavoured runtime root and a renamed session file on the next boot.
    #[test]
    fn only_a_dotted_suffix_is_a_flavour() {
        assert_eq!(
            super::STABLE_APP_ID
                .strip_prefix(super::STABLE_APP_ID)
                .and_then(|r| r.strip_prefix('.')),
            None
        );
        assert_eq!(
            "io.github.tiper.finnative.debug"
                .strip_prefix(super::STABLE_APP_ID)
                .and_then(|r| r.strip_prefix('.')),
            Some("debug")
        );
        assert_eq!(
            "io.github.tiper.finnative.nightly"
                .strip_prefix(super::STABLE_APP_ID)
                .and_then(|r| r.strip_prefix('.')),
            Some("nightly")
        );
        // The real one must agree with the real id, whatever this binary turned out to be.
        assert_eq!(
            super::flavour().is_some(),
            super::app_id() != super::STABLE_APP_ID
        );
    }

    /// Two installs must not share a runtime namespace, and the app users get must keep `/tmp`
    /// exactly — every skill recipe, harness glob and doc line addresses those paths absolutely.
    ///
    /// The dot in the flavoured root is asserted on purpose: `dev::any_trigger_present` scans the
    /// root for entries starting `plxnative-`, so a root spelled with a hyphen there would read as
    /// an armed trigger from the OTHER install and silently suppress its boot picker. (Asserted on
    /// the prefix rather than on a literal, for the catalog-grep reason `resolve_runtime_dir` gives.)
    #[test]
    fn a_flavoured_install_gets_its_own_runtime_root() {
        if super::ENV_STEERABLE {
            return; // a host build answers from the environment first; this is the television rule
        }
        let stable = super::resolve_runtime_dir(None, None, super::STABLE_APP_ID);
        let debug = super::resolve_runtime_dir(None, None, "io.github.tiper.finnative.debug");
        let nightly = super::resolve_runtime_dir(None, None, "io.github.tiper.finnative.nightly");
        // FinNative: the stable install gets its own root too, because the bare `/tmp` belongs to a
        // stable PlxNative installed on the same television.
        assert_eq!(stable, std::path::Path::new("/tmp/io.github.tiper.finnative"));
        assert_eq!(debug, std::path::Path::new("/tmp/io.github.tiper.finnative.debug"));
        assert_eq!(nightly, std::path::Path::new("/tmp/io.github.tiper.finnative.nightly"));
        assert_ne!(
            stable.join("plxnative-events.log"),
            debug.join("plxnative-events.log")
        );
        assert_ne!(
            debug.join("plxnative-events.log"),
            nightly.join("plxnative-events.log")
        );
        for flavoured in [&stable, &debug, &nightly] {
            let name = flavoured.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                !name.starts_with("plxnative-"),
                "{name} would read as an armed trigger to another install"
            );
        }
    }

    /// An absent or empty `PLXNATIVE_RUNTIME_DIR` must resolve to the television's `/tmp`. Empty
    /// matters on its own: `FOO= cmd` sets the variable to an empty string rather than unsetting
    /// it, and joining a name onto an empty root yields a RELATIVE path — trigger reads would then
    /// silently follow the process's working directory.
    #[test]
    fn absent_or_empty_runtime_root_is_the_television() {
        // FinNative: the television's stable root is `/tmp/<app id>`; a host build keeps `/tmp`.
        let tv = if super::ENV_STEERABLE {
            std::path::PathBuf::from("/tmp")
        } else {
            std::path::Path::new("/tmp").join(super::STABLE_APP_ID)
        };
        assert_eq!(
            super::resolve_runtime_dir(None, None, super::STABLE_APP_ID),
            tv
        );
        assert_eq!(
            super::resolve_runtime_dir(Some("".into()), None, super::STABLE_APP_ID),
            tv
        );
    }

    /// A macOS app bundle writes under `~/Library/Application Support`, and an explicit instance
    /// root still beats it. Both halves matter: the first is what keeps a friend's sign-in from
    /// being swept out of `/tmp`, the second is what keeps `make sim-shot`'s `PLXNATIVE_RUNTIME_DIR`
    /// authoritative if the binary is ever run out of a bundle by the harness.
    #[test]
    fn a_bundled_app_writes_to_its_own_support_dir_unless_told_otherwise() {
        if !super::ENV_STEERABLE {
            return; // a television build has neither concept
        }
        let sup = std::path::PathBuf::from("/Users/x/Library/Application Support/FinNative");
        assert_eq!(
            super::resolve_runtime_dir(None, Some(sup.clone()), super::STABLE_APP_ID),
            sup
        );
        assert_eq!(
            super::resolve_runtime_dir(Some("".into()), Some(sup.clone()), super::STABLE_APP_ID),
            sup
        );
        assert_eq!(
            super::resolve_runtime_dir(Some("/run/sim-a".into()), Some(sup), super::STABLE_APP_ID),
            std::path::Path::new("/run/sim-a")
        );
    }

    /// The bundle detector must answer on SHAPE — `…/Contents/MacOS/<exe>` — and must not be
    /// fooled by a binary that merely sits in a directory called `MacOS`, nor confused by the
    /// bundle having been renamed. Only meaningful where the function has a body.
    #[test]
    #[cfg(target_os = "macos")]
    fn only_a_real_contents_macos_layout_reads_as_a_bundle() {
        use std::path::Path;
        // No `Contents` above it → not a bundle, whatever it is called.
        assert!(super::macos_bundle_resources(Path::new("/x/MacOS/plxnative")).is_none());
        // Right shape, but `Resources/` does not exist on this filesystem → still None, because
        // the point of the probe is finding the payload, not recognising a layout.
        assert!(super::macos_bundle_resources(Path::new("/x/Contents/MacOS/plxnative")).is_none());
        // The dev-loop binary must keep resolving to its own directory.
        assert!(
            super::macos_bundle_resources(Path::new("/repo/target-sim/debug/plxnative-sim"))
                .is_none()
        );
    }

    #[test]
    fn macos_app_support_prefers_plyn_and_keeps_legacy_install() {
        let home = std::path::Path::new("/Users/x");
        assert_eq!(
            super::pick_macos_app_support(home, false, false),
            std::path::PathBuf::from("/Users/x/Library/Application Support/Plyn")
        );
        assert_eq!(
            super::pick_macos_app_support(home, true, false),
            std::path::PathBuf::from("/Users/x/Library/Application Support/Plyn")
        );
        assert_eq!(
            super::pick_macos_app_support(home, true, true),
            std::path::PathBuf::from("/Users/x/Library/Application Support/Plyn")
        );
        assert_eq!(
            super::pick_macos_app_support(home, false, true),
            std::path::PathBuf::from("/Users/x/Library/Application Support/PlxNative")
        );
    }

    /// Two instances given different roots must not share a namespace — the whole point of the
    /// override. Asserted on the composed trigger path, not just the root, because that is what
    /// actually collides.
    #[test]
    fn distinct_runtime_roots_give_distinct_trigger_paths() {
        if !super::ENV_STEERABLE {
            return; // a television build cannot be redirected, by design
        }
        let a = super::resolve_runtime_dir(Some("/run/sim-a".into()), None, super::STABLE_APP_ID)
            .join("plxnative-library");
        let b = super::resolve_runtime_dir(Some("/run/sim-b".into()), None, super::STABLE_APP_ID)
            .join("plxnative-library");
        assert_ne!(a, b);
        assert!(a.is_absolute() && b.is_absolute());
    }

    /// A television build must not be relocatable by the environment at all — `src/main.c` opens
    /// the logs through [`super::plx_runtime_path`], i.e. through this very function, so an
    /// environment that could move one half would move only that half's later reads. Compile-time
    /// half of the [`super::ENV_STEERABLE`] guarantee.
    #[test]
    fn a_television_build_ignores_the_environment() {
        if super::ENV_STEERABLE {
            return;
        }
        assert_eq!(
            super::resolve_runtime_dir(
                Some("/anywhere".into()),
                Some("/also/anywhere".into()),
                super::STABLE_APP_ID
            ),
            std::path::Path::new("/tmp/io.github.tiper.finnative")
        );
    }

    /// Two installs must not share one sign-in. The file holds the client identifier, the account
    /// token, every per-(user, server) PMS token and the Plex Home roster, so a shared one means a
    /// sign-out in the developer build signs you out of the build you watch with — and two
    /// processes racing a best-effort `save()`.
    ///
    /// Asserted on the property (the two id's candidate lists are disjoint where it matters)
    /// rather than on the literals, so renaming the file cannot silently retire the guarantee.
    #[test]
    fn each_install_gets_its_own_session_file() {
        let named = |id: &str| {
            vec![
                std::path::PathBuf::from(format!("/media/developer/{id}-auth.json")),
                std::path::PathBuf::from(format!("/media/internal/.{id}-auth.json")),
            ]
        };
        let a = named(super::STABLE_APP_ID);
        let b = named("io.github.tiper.finnative.debug");
        assert!(
            a.iter().all(|p| !b.contains(p)),
            "{a:?} and {b:?} share a session file"
        );
        // …and the real list really is built that way, whichever install this binary is.
        let real = super::session_candidates();
        assert!(
            real.iter()
                .any(|p| p.to_string_lossy().contains(super::app_id())),
            "no candidate names this install ({}): {real:?}",
            super::app_id()
        );
        // The WHOLE list, not just the entries built from the id. The legacy in-app-dir candidate
        // is a literal naming the shipped install's directory, and `session::load` takes the first
        // candidate that EXISTS — so on a flavoured install, whose own files are absent on first
        // boot, an ungated legacy entry silently adopts the other install's sign-in. Asserting only
        // the first two entries (which this test did) cannot see that.
        if super::app_id() != super::STABLE_APP_ID {
            for c in &real {
                assert!(
                    !c.to_string_lossy().contains(super::LEGACY_APP_DIR),
                    "a non-stable install offers the shipped install's session file: {}",
                    c.display()
                );
            }
        }
    }

    #[test]
    fn store_install_never_reads_legacy_com_beb_plxnative_session_file() {
        use std::path::Path;
        for steerable in [false, true] {
            let store = super::session_candidates_for(steerable, "tv.plyn.webos", Path::new("/tmp/tv.plyn.webos"));
            assert!(
                store.iter().all(|p| !p.to_string_lossy().contains("com.beb.plxnative")),
                "tv.plyn.webos must never read com.beb.plxnative session paths: {store:?}"
            );
            assert!(
                store.iter().any(|p| p == Path::new("/media/developer/tv.plyn.webos-auth.json")),
                "tv.plyn.webos gets its own developer path: {store:?}"
            );
            assert!(
                store.iter().any(|p| p == Path::new("/media/internal/.tv.plyn.webos-auth.json")),
                "tv.plyn.webos gets its own internal path: {store:?}"
            );
        }
        let debug = super::session_candidates_for(false, "com.beb.plxnative.debug", Path::new("/tmp/com.beb.plxnative.debug"));
        assert!(
            debug.iter().all(|p| !p.to_string_lossy().contains(super::LEGACY_APP_DIR)),
            "debug flavor must not read legacy com.beb.plxnative path: {debug:?}"
        );
        let stable = super::session_candidates_for(false, super::STABLE_APP_ID, Path::new("/tmp"));
        assert!(
            stable.contains(&Path::new(super::LEGACY_APP_DIR).join("auth.json")),
            "stable install keeps its legacy migration candidate: {stable:?}"
        );
    }

    #[test]
    fn install_kind_reports_store_when_marked_and_prefixes_otherwise() {
        use std::path::Path;
        assert_eq!(
            super::install_kind_for(true, Path::new("/media/cryptofs/apps/usr/palm/applications/tv.plyn.webos")),
            "store"
        );
        assert_eq!(
            super::install_kind_for(true, Path::new("/media/developer/apps/usr/palm/applications/tv.plyn.webos")),
            "store"
        );
        assert_eq!(super::install_kind_for(true, Path::new("/tmp")), "store");
        assert_eq!(
            super::install_kind_for(false, Path::new("/media/developer/apps/usr/palm/applications/com.beb.plxnative")),
            "devmode"
        );
        assert_eq!(
            super::install_kind_for(false, Path::new("/media/cryptofs/apps/usr/palm/applications/com.beb.plxnative")),
            "homebrew"
        );
        assert_eq!(super::install_kind_for(false, Path::new("/target-sim/debug")), "unknown");

        let _serial = crate::testlock::serial();
        let _reset = super::StoreInstallReset(super::is_store_install());
        assert!(!super::is_store_install());
        super::mark_store_install();
        assert!(super::is_store_install());
        assert_eq!(super::install_kind(), "store");
    }

    /// The preferred session path must stay OUTSIDE the app directory: appinstalld replaces the
    /// app dir wholesale on reinstall, and a session stored inside it is a silent sign-out.
    #[test]
    fn preferred_session_path_survives_a_reinstall() {
        let c = super::session_candidates();
        assert!(
            c.len() >= 2,
            "a single hardcoded path is the bug this list exists to fix"
        );
        // Holds for both arms: the television's first candidate is `/media/developer/…`, and a
        // steerable build's is the instance root — neither is inside the app dir.
        assert!(
            !c[0].starts_with(super::app_dir()),
            "the preferred session path must not live inside the app dir ({})",
            c[0].display()
        );
        assert!(c.iter().all(|p| p.is_absolute()));
    }

    /// The runtime-dir fallback (2026-09-20 field report: every durable candidate refused the
    /// write on an unrooted webOS 4.4.3 set) must be the LAST candidate on a device install — so
    /// a set whose durable jail path IS writable, which is every set this list already served,
    /// keeps landing on that durable candidate first and sees no change in behaviour. A steerable
    /// build (the simulator) keeps its own copy of this same path FIRST instead, for the
    /// concurrency reason [`super::session_candidates`] documents, and must not also carry a
    /// second, redundant copy of it at the end.
    #[test]
    fn the_runtime_dir_fallback_is_last_on_a_device_install_and_not_duplicated() {
        let c = super::session_candidates();
        let runtime_path = super::in_runtime_dir("auth.json");
        let hits: Vec<usize> = c
            .iter()
            .enumerate()
            .filter(|(_, p)| **p == runtime_path)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "the runtime-dir candidate must appear exactly once: {c:?}"
        );
        if super::ENV_STEERABLE {
            assert_eq!(
                hits[0], 0,
                "a steerable build's own instance-root candidate must stay first: {c:?}"
            );
        } else {
            assert_eq!(
                hits[0],
                c.len() - 1,
                "a device install's runtime-dir fallback must be strictly LAST, after every \
                 durable candidate: {c:?}"
            );
            assert!(
                c.len() >= 2,
                "the runtime-dir fallback must not be the ONLY candidate a device install offers"
            );
        }
    }

    /// `hostsim-suite-fails-on-polluted-canonical-root`: an un-redirected test must never resolve
    /// the canonical store to the machine-wide `runtime_dir().join("state")` — that path is
    /// `/tmp/state` by default, shared across every worktree, every concurrent `cargo test`
    /// process and any running `make sim` on the same machine, and it is exactly where
    /// `async_persistence`'s own suite (and any other un-redirected test) used to leave a real
    /// `session.json` behind for the *next* test run to read as a genuine signed-in record —
    /// which is what made `app::bridge::tests::account_to_settings_never_unfreezes_the_host` and
    /// `app::bridge::tests::the_settings_surface_owns_input_and_walks_its_own_stack` fail on a
    /// dirty machine while passing clean. Before the fix (reverting `persistent_state_root()` to
    /// fall through to `runtime_dir().join("state")`/`app_dir().join("state")` whenever
    /// `TEST_PERSISTENT_STATE_ROOT` is `None`), this assertion is false.
    #[test]
    fn an_unredirected_test_never_resolves_the_shared_runtime_state_dir() {
        let _serial = crate::testlock::serial();
        // No `redirect_persistent_state_root_for_test` call here — this is the un-redirected path
        // every test takes unless it opts into its own directory.
        let root = super::persistent_state_root();
        assert_ne!(
            root,
            super::runtime_dir().join("state"),
            "an un-redirected test resolved to the shared, machine-wide runtime state dir: {}",
            root.display()
        );
        assert_ne!(
            root,
            super::app_dir().join("state"),
            "an un-redirected test resolved to the app dir's state path: {}",
            root.display()
        );
        // And it must be this same process's own scratch directory, not some other default.
        assert_eq!(root, super::test_default_persistent_state_root());
    }

    /// The scratch default is stable within one process (so a test that calls
    /// `persistent_state_root()` twice without redirecting sees the same directory), and it is
    /// actually usable — created, not just named.
    #[test]
    fn the_scratch_default_is_stable_and_exists() {
        let _serial = crate::testlock::serial();
        let first = super::persistent_state_root();
        let second = super::persistent_state_root();
        assert_eq!(first, second);
        assert!(first.is_dir(), "the scratch default must be created eagerly: {}", first.display());
    }

    fn pkg_res() -> PathBuf {
        PathBuf::from("/pkg/res")
    }

    fn pkg_data() -> PathBuf {
        PathBuf::from("/pkg/data")
    }

    const STATED: super::Layout = super::Layout { payload_dir: pkg_res, state_root: pkg_data, ..super::Layout::DERIVED };

    /// A published layout is what both directories answer: the payload directory names its source as
    /// the platform's, and the state root is the hook's value.
    #[test]
    fn a_published_layout_is_what_the_directories_resolve_to() {
        let (dir, source) = super::resolve_app_dir(Some(&STATED));
        assert_eq!(dir, pkg_res());
        assert_eq!(source, super::AppDirSource::Platform);
        assert_eq!(super::state_root_of(Some(&STATED)), pkg_data());
    }

    /// `Layout::DERIVED` is today's derivation and nothing else: the same directory, the same
    /// provenance (so the boot log's `appdir:` line does not change), the same state root.
    #[test]
    fn the_derived_layout_equals_todays_values() {
        let _serial = crate::testlock::serial();
        let derived = super::derive_app_dir();
        assert_eq!((super::Layout::DERIVED.payload_dir)(), derived.0);
        let (dir, source) = super::resolve_app_dir(Some(&super::Layout::DERIVED));
        assert_eq!((dir, source), derived, "a layout that states the derived directory keeps its provenance");
        assert_eq!(super::resolve_app_dir(None), super::derive_app_dir());
        assert_eq!((super::Layout::DERIVED.state_root)(), super::derive_state_root());
        assert_eq!(super::state_root_of(Some(&super::Layout::DERIVED)), super::state_root_of(None));
        // No test publishes, so the process-wide answers ARE the derivation.
        assert_eq!(super::app_dir(), super::derive_app_dir().0);
        assert_eq!(super::persistent_state_root(), super::derive_state_root());
    }

    /// **The last resort is the platform's.** A process that published nothing has the neutral one; a
    /// published layout's own is what the derivation's final arm answers and what the `appdir:` line names
    /// (the webOS platform states [`LEGACY_APP_DIR`]); a `Layout::DERIVED` payload hook applies it too.
    #[test]
    fn the_last_resort_directory_is_the_published_layouts() {
        let webos = super::Layout { fallback_dir: super::LEGACY_APP_DIR, ..super::Layout::DERIVED };
        assert_eq!(super::fallback_of(None), super::NO_FALLBACK_DIR);
        assert_eq!(super::fallback_of(Some(&super::Layout::DERIVED)), super::NO_FALLBACK_DIR);
        assert_eq!(super::fallback_of(Some(&webos)), super::LEGACY_APP_DIR);
        // A readable executable never reaches the final arm, whatever the layout says.
        let _serial = crate::testlock::serial();
        assert_eq!(super::derive_app_dir_with(super::LEGACY_APP_DIR), super::derive_app_dir_with("/elsewhere"));
        assert_eq!(
            super::appdir_line(std::path::Path::new(super::LEGACY_APP_DIR), super::AppDirSource::Fallback),
            format!("appdir: current_exe unreadable, falling back to {}", super::LEGACY_APP_DIR),
            "the line names the directory that WAS used, not a literal of this module"
        );
        assert_eq!(
            super::appdir_line(std::path::Path::new("/x"), super::AppDirSource::Fallback),
            "appdir: current_exe unreadable, falling back to /x"
        );
    }

    /// A second publish is an error and the first layout stands; a publish after the first read of
    /// EITHER directory is an error and leaves both directories derived (the state root is not
    /// memoised, so only the choice cell can tell that it was read). Checked on private cells,
    /// because a successful publish into the process-wide cell would steer every other test's
    /// directories.
    #[test]
    fn a_late_or_second_publish_is_an_error_and_changes_nothing() {
        let cell = super::Choice::new();
        assert_eq!(cell.publish(STATED), Ok(()));
        assert_eq!(
            cell.publish(super::Layout::DERIVED),
            Err(super::PublishError::AlreadyPublished)
        );
        assert_eq!(super::state_root_of(cell.get()), pkg_data(), "the first layout stands");

        // A payload-directory read first.
        let cell = super::Choice::new();
        assert_eq!(super::resolve_app_dir(cell.get()), super::derive_app_dir());
        assert_eq!(cell.publish(STATED), Err(super::PublishError::AlreadyRead));
        assert!(cell.get().is_none(), "a late publish leaves no layout behind");

        // The process-wide cell: once `app_dir()` has been read, the real `publish` refuses too.
        let _ = super::app_dir();
        assert_eq!(super::publish(STATED), Err(super::PublishError::AlreadyRead));
        assert_eq!(super::app_dir(), super::derive_app_dir().0, "the refused layout changed nothing");
    }

    /// The state root is not memoised, so a read of it before `publish` freezes nothing by itself:
    /// the choice cell must still make that publish `AlreadyRead` and leave BOTH directories derived.
    #[test]
    fn a_state_root_read_before_publish_refuses_it_and_leaves_both_directories_derived() {
        let _serial = crate::testlock::serial();
        let cell = super::Choice::new();
        assert_eq!(super::state_root_of(cell.get()), super::derive_state_root());
        assert_eq!(cell.publish(STATED), Err(super::PublishError::AlreadyRead));
        assert_eq!(super::state_root_of(cell.get()), super::derive_state_root());
        assert_eq!(super::resolve_app_dir(cell.get()), super::derive_app_dir());
    }

    #[cfg(all(feature = "sim", unix))]
    #[test]
    fn ensure_sim_runtime_dir_creates_0700_tightens_0775_and_rejects_symlinks() {
        use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
        let base = std::env::temp_dir().join(format!("plx-sim-rtdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::DirBuilder::new().mode(0o700).create(&base).unwrap();

        let fresh = base.join("fresh");
        super::ensure_sim_runtime_dir(&fresh).unwrap();
        assert_eq!(std::fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);

        let pre = base.join("precreated-0775");
        std::fs::create_dir(&pre).unwrap();
        std::fs::set_permissions(&pre, std::fs::Permissions::from_mode(0o775)).unwrap();
        super::ensure_sim_runtime_dir(&pre).unwrap();
        assert_eq!(std::fs::metadata(&pre).unwrap().mode() & 0o022, 0);

        let link = base.join("alias");
        symlink(&fresh, &link).unwrap();
        assert!(super::ensure_sim_runtime_dir(&link).is_err());
        let trailing_link = PathBuf::from(format!("{}/", link.display()));
        assert!(super::ensure_sim_runtime_dir(&trailing_link).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Legacy JSON/host-simulator persistence root. Where the platform states the storage helper as the
/// canonical store (a webOS television, `plx_os::tv::authority`) the canonical record is
/// helper-owned DB8; where it states plain files (the desktop simulator) the canonical record files
/// are kept here. This path also exists for old-record migration and for host tests that must never
/// touch the checkout.
///
/// **Test builds never resolve this to the machine-wide runtime dir by accident.** A test that
/// calls [`redirect_persistent_state_root_for_test`] gets the directory it asked for; a test that
/// does not gets [`test_default_persistent_state_root`] — a directory keyed by this process's pid,
/// the same idiom `session::fallback_file()` already uses for `auth.json`. Before this existed, an
/// un-redirected test reached `runtime_dir().join("state")`, i.e. the real, shared `/tmp/state`
/// (`ENV_STEERABLE` is `cfg!(feature = "sim")`, so this was every `sim` test) — writable by
/// every worktree, every concurrent `cargo test` run and any running `make sim` on the same
/// machine, and readable by an unrelated test's `session::prepare_load`/`ReadState` mapping as a
/// real signed-in record. That cross-run pollution is what made
/// `app::bridge::tests::account_to_settings_never_unfreezes_the_host` and
/// `app::bridge::tests::the_settings_surface_owns_input_and_walks_its_own_stack` fail on a machine
/// whose `/tmp/state/session.json` happened to be dirty, while the exact same suite passed clean —
/// neither test, nor anything in this module, was wrong.
#[allow(dead_code)] // Stage A storage root; connected by Session/Consent integration.
pub fn persistent_state_root() -> PathBuf {
    state_root_of(choice())
}

/// What [`persistent_state_root`] answers for `published`: the platform's state root, else the derivation.
fn state_root_of(published: Option<&Layout>) -> PathBuf {
    match published {
        Some(layout) => (layout.state_root)(),
        None => derive_state_root(),
    }
}

/// The derivation of [`persistent_state_root`]: what it answered before a platform could state one.
fn derive_state_root() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        if let Some(root) = TEST_PERSISTENT_STATE_ROOT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return root;
        }
        return test_default_persistent_state_root();
    }
    #[cfg(not(any(test, feature = "test-support")))]
    if ENV_STEERABLE {
        runtime_dir().join("state")
    } else {
        app_dir().join("state")
    }
}

/// The per-process scratch directory an un-redirected test resolves to, instead of the real,
/// machine-wide `runtime_dir().join("state")`. Empty at first use in this process, isolated from
/// every other checkout, worktree, and concurrently running `cargo test` invocation, and never the
/// path a device or `make sim` build resolves to.
#[cfg(any(test, feature = "test-support"))]
pub fn test_default_persistent_state_root() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    // Removed when the test process exits (`testscratch`): the only removal this directory used to
    // have was a later process reusing the pid, so every run left one behind.
    PATH.get_or_init(|| crate::testscratch::process_dir("persistent-state-fallback")).clone()
}

#[cfg(any(test, feature = "test-support"))]
static TEST_PERSISTENT_STATE_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)] // Stage A storage root; connected by Session/Consent integration.
pub fn redirect_persistent_state_root_for_test(root: Option<PathBuf>) {
    if let Some(root) = &root {
        let _ = std::fs::create_dir_all(root);
    }
    *TEST_PERSISTENT_STATE_ROOT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = root;
}

/// Prepare the hostsim-only state root without following a pre-existing symlink. Television code
/// may inspect an existing directory as a migration source but never creates it as an authority.
#[allow(dead_code)] // Stage A storage root; connected by Session/Consent integration.
pub fn ensure_persistent_state_root() -> std::io::Result<()> {
    if !ENV_STEERABLE {
        return Ok(());
    }
    let root = persistent_state_root();
    match std::fs::symlink_metadata(&root) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "persistent state root is not a directory",
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(&root)
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir(&root)
            }
        }
        Err(e) => Err(e),
    }
}


/// Final legacy migration order, independent of the temporary synchronous caller API.
#[allow(dead_code)]
pub fn session_migration_candidates() -> Vec<PathBuf> {
    let mut candidates = session_candidates();
    let app = in_app_dir("auth.json");
    let index = candidates.iter().position(|path| path == &app).unwrap_or(candidates.len());
    candidates.insert(index, in_app_dir("state").join("auth.json"));
    candidates
}
