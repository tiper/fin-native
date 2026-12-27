//! Who this client says it is — ONE set of constants for both Plex services.
//!
//! There are two independent transports here and they used to each hardcode their own identity:
//! [`account`](super::account) talks to plex.tv over libcurl and sends `X-Plex-*` as HEADERS, while
//! [`client`](super::client) talks to PMS and sends identity in request headers and playback query parameters. Nothing kept the
//! two in step, and they had drifted on every field that mattered:
//!
//! | field       | plex.tv said        | the PMS said     |
//! |-------------|---------------------|------------------|
//! | Product     | `Plex for webOS`    | `PlxNative`      |
//! | Version     | `1.0`               | `0.1.0`          |
//! | Device      | `LG TV`             | `webOS`          |
//! | Device-Name | `Plex (LG webOS)`   | `Living Room TV` |
//! | Model       | `LG webOS TV`       | `49SM9000PLA`    |
//!
//! Two of those were release blockers rather than untidiness.
//!
//! **`Plex for webOS` is impersonation.** `Plex for <platform>` is Plex's own documented
//! first-party naming pattern (their sample value is `Plex for Roku`), and it appeared verbatim in
//! the authorized-devices list of the account this app signs into — on a platform where an official
//! Plex app exists. A server owner had no way to tell an unofficial client from Plex's own. This is
//! an unofficial client and must say so; that is also what makes the referential use of the Plex
//! name elsewhere defensible.
//!
//! **`49SM9000PLA` is the author's television.** It was accurate for exactly one device on earth
//! and reported as fact by every install.
//!
//! `Living Room TV` was the third: not an impersonation, but a claim about a room this app cannot
//! see, and identical across every install, so two users of the same shared server appeared under
//! one name.
//!
//! The client IDENTIFIER is deliberately not here — it is per-install, not per-build. It is minted
//! once from `/dev/urandom` and persisted by [`session`](super::session).

/// The product name. Unique, and not `Plex …` anything.
pub const PRODUCT: &str = "Plyn";

/// The name the app shows the viewer (the Diagnostics header, a failure's support line). PlxNative
/// shows [`PRODUCT`]; a build with an alternative backend is FinNative, which keeps [`PRODUCT`]
/// only for what it would send a Plex server.
pub const fn app_name() -> &'static str {
    if cfg!(feature = "alt-backend") {
        "FinNative"
    } else {
        PRODUCT
    }
}

/// The app version, handed in by the application: `plx_plex` cannot see `PLX_VERSION`, because a
/// `cargo:rustc-env` reaches one crate only and the rule that derives it (`rust-modules/build.rs`)
/// is written exactly once. The application passes `env!("PLX_VERSION")` to [`set_version`] before
/// its first request, the way it hands `storage::diagnostics::start` the same string.
///
/// `pkg/appinfo.json` (the single source for the ipk's version), `Cargo.toml` and this must not be
/// able to disagree, and the two literals this replaces were already stale in opposite directions
/// before the first release. **A release reports the package version exactly; anything else reports
/// the next MINOR with a `-dev` suffix** -- `0.5.0` published, `0.6.0-dev` in the tree, because
/// trunk is where features land and a patch is cut from an existing minor's own line.
/// `rust-modules/build.rs` is where that rule is written and why, and the application crate's
/// `release_line::tests` grade it. Every other surface that reports a version -- the telemetry
/// release, the lab snapshot, the usage context -- reads the same `PLX_VERSION`, so they cannot
/// drift apart.
static VERSION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Record the application's version. Idempotent for the same string; a second, different one is a
/// wiring bug and is refused loudly in a debug build rather than silently re-labelling the client.
pub fn set_version(version: &'static str) {
    let kept = VERSION.get_or_init(|| version);
    debug_assert_eq!(*kept, version, "plex::identity::set_version called with two versions");
}

/// What this client reports as `X-Plex-Version` and in its `User-Agent`.
///
/// Before [`set_version`] a test build answers a fixed placeholder (the layer's own tests build
/// their headers without an application). A shipping build that gets here first is a wiring bug,
/// and it **panics in every profile** rather than answer: the television's build is `--release`,
/// where a `debug_assert!` is compiled out, so a placeholder there would be sent to plex.tv and to
/// every PMS as this client's `X-Plex-Version` with nothing to say it had happened. The order that
/// makes this unreachable (`set_version` is the first statement of `app::enter_application`, the
/// one entry point) is held by `app::boot::seam_order_tests`.
pub fn version() -> &'static str {
    match VERSION.get() {
        Some(v) => v,
        None => {
            #[cfg(any(test, feature = "test-support"))]
            {
                "0.0.0-test"
            }
            #[cfg(not(any(test, feature = "test-support")))]
            {
                panic!("plex::identity::version read before set_version: no request may report an unset X-Plex-Version")
            }
        }
    }
}

/// The platform name this client reports until the platform states its own
/// ([`plx_os::tv::device::publish_platform`]). It is webOS's, which is the only name every release
/// so far has reported, so a build or a test that never publishes still sends exactly what it sent.
pub const PLATFORM: &str = "webOS";

/// Pure helper for [`platform`]: returns the sanitized platform name or falls back to [`PLATFORM`].
fn platform_from(platform: Option<&plx_os::tv::device::Platform>) -> &'static str {
    platform.and_then(|p| sanitize_model(p.name)).unwrap_or(PLATFORM)
}

/// `X-Plex-Platform`: the name the platform published at boot, else [`PLATFORM`]. Read per request,
/// like [`platform_version`], so a request built before the boot probe (a host test) still names a
/// platform and one built after it names the real one.
pub fn platform() -> &'static str {
    platform_from(plx_os::tv::device::platform())
}

/// `X-Plex-Platform-Version`: the version the platform published at boot ([`platform`]'s
/// companion), else the OS version off the set ([`plx_os::tv::device`]).
///
/// The platform states it because the app runs on webOS 4 through 11 now and a literal is wrong on
/// every set but one. This was `const … = "4.5"` while the app was packaged `>=4.0, <5.0`; the
/// webosbrew reviewer flagged it reporting 4.5 from a 6.5.2 television (issue #22). PMS augments
/// our named Generic profile from the X-Plex-Client-Profile-Extra we send, so the version is
/// informational today — but it is also how a server-side profile could ever distinguish
/// firmware generations, and a false one poisons that forever. The fallback when nothing was
/// published and neither `os_info.json` nor `/usr/lib/os-release` names a release keeps the literal
/// this replaces — the exact claim every release so far has made — rather than inventing an
/// empty-string case no server has ever been shown. Safe by boot order: `tv::probe_device()` runs
/// before any PMS request, so none can precede the read.
pub fn platform_version() -> &'static str {
    if let Some(published) = plx_os::tv::device::platform() {
        return &published.version;
    }
    let r = &plx_os::tv::device::info().release;
    if r.is_empty() {
        "4.5"
    } else {
        r
    }
}

/// The resolved UI language for this launch, also requested from Plex metadata endpoints.
pub fn language() -> Option<&'static str> {
    Some(plx_os::i18n::current().language().tag())
}

/// Default device CLASS until the platform states its own
/// ([`plx_os::tv::device::publish_platform`]). Generic on purpose: webOS builds run on any webOS
/// panel, and host tests that publish no platform keep the exact value every release so far sent.
pub const DEVICE: &str = "LG webOS TV";

/// Default fallback value for `X-Plex-Model` until the platform states its own device class and
/// when the boot hardware probe (`plx_os::tv::device::device`) could not read the television's
/// model name (e.g. host/simulator builds or a sandboxed jail where `/var/run/nyx/device_info.json`
/// is unreadable).
pub const MODEL: &str = "LG webOS TV";

/// Default fallback hardware label inside `X-Plex-Device-Name` until the platform states its own.
const FALLBACK_DEVICE_LABEL: &str = "LG TV";

/// Validate a probed hardware model or platform identity string for HTTP header and query safety:
/// trimmed, non-empty, and free of control characters (`\r`, `\n`, `\0`, …).
fn sanitize_model(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed)
}

/// Pure helper for [`device`]: returns the platform's sanitized device class or falls back to [`DEVICE`].
fn device_from(platform: Option<&plx_os::tv::device::Platform>) -> &'static str {
    platform.and_then(|p| sanitize_model(p.device)).unwrap_or(DEVICE)
}

/// `X-Plex-Device`: the device class the platform published at boot (e.g. `"LG webOS TV"`,
/// `"Samsung Tizen TV"`), else [`DEVICE`].
pub fn device() -> &'static str {
    device_from(plx_os::tv::device::platform())
}

/// Pure helper for [`model`]: returns the sanitized probed model or falls back to `fallback`.
fn model_from<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    sanitize_model(raw).unwrap_or(fallback)
}

/// `X-Plex-Model`: the real television model probed at boot (`plx_os::tv::device::device().model`,
/// e.g. `"OLED55C1"` on webOS or `"UA65CU7700RSHE"` on Tizen), falling back to the platform's
/// device class ([`device`], or [`MODEL`] before boot) when unknown or unreadable.
///
/// Safe by boot order: `tv::probe_device()` runs before any Plex request, just like
/// [`platform_version`].
pub fn model() -> &'static str {
    let fallback = plx_os::tv::device::platform()
        .and_then(|p| sanitize_model(p.device))
        .unwrap_or(MODEL);
    model_from(&plx_os::tv::device::device().model, fallback)
}

/// Default hardware vendor until the platform states its own
/// ([`plx_os::tv::device::publish_platform`]).
///
/// It rides the **plex.tv** headers only. That surface is the account's authorized-device list,
/// where a user picks their television out of a column of them and revokes it — the place the
/// vendor is worth reading. PMS is told what it acts on instead (`Client::playback_identity`), and
/// it acts on the codec profile, not on who built the set. See that method's doc for the split.
pub const VENDOR: &str = "LG";

/// Pure helper for [`vendor`]: returns the platform's sanitized vendor or falls back to [`VENDOR`].
fn vendor_from(platform: Option<&plx_os::tv::device::Platform>) -> &'static str {
    platform.and_then(|p| sanitize_model(p.vendor)).unwrap_or(VENDOR)
}

/// `X-Plex-Device-Vendor`: who made the hardware as published by the platform at boot
/// (e.g. `"LG"`, `"Samsung"`), else [`VENDOR`].
pub fn vendor() -> &'static str {
    vendor_from(plx_os::tv::device::platform())
}

/// Pure helper returning the platform's fallback label for `X-Plex-Device-Name`, else `"LG TV"`.
fn fallback_label_from(platform: Option<&plx_os::tv::device::Platform>) -> &'static str {
    platform
        .and_then(|p| sanitize_model(p.device_fallback_label))
        .unwrap_or(FALLBACK_DEVICE_LABEL)
}

/// Pure helper for [`device_name`]: formats `"Plyn (<model>)"` (or `"Plyn <flavour> (<model>)"`),
/// falling back to `fallback_label` (e.g. `"LG TV"`, `"Samsung TV"`) when the probed model is
/// empty or unsafe for HTTP headers.
fn format_device_name(flavour: Option<&str>, raw_model: &str, fallback_label: &str) -> String {
    let hw = sanitize_model(raw_model).unwrap_or(fallback_label);
    match flavour {
        None => format!("Plyn ({hw})"),
        Some(f) => format!("Plyn {f} ({hw})"),
    }
}

/// The FRIENDLY name, which is what a user actually reads in plex.tv's device list, in the
/// server's Now Playing / Watch History, and in Plex Companion's cast target list. Names the app
/// and this television's probed model (e.g. `"Plyn (OLED55C1)"` on webOS or
/// `"Plyn (UA65CU7700RSHE)"` on Tizen) when the boot hardware probe answered, falling back to the
/// platform's generic TV label (`"Plyn (LG TV)"`, `"Plyn (Samsung TV)"`) when unknown — so
/// multiple TVs on the same server are distinguishable without ever claiming a room this app
/// cannot see.
///
/// **A flavoured install says so.** Two builds can sit on one television now
/// ([`plx_base::paths::app_id`]) and they hold separate session files, so each mints its own
/// `X-Plex-Client-Identifier` and each appears as its own authorized device. Without the suffix
/// the account grows two entries spelled identically, and revoking "the one on the TV" is a
/// coin flip. The shipped app's name stays plain so only flavoured builds carry a suffix.
///
/// Safe by boot order: `tv::probe_device()` runs before any Plex request or Companion startup.
pub fn device_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        format_device_name(
            plx_base::paths::flavour(),
            &plx_os::tv::device::device().model,
            fallback_label_from(plx_os::tv::device::platform()),
        )
    })
}

/// What this client offers the network when Remote Control is disabled (`RemoteControl::Off`),
/// matching official LG webOS `_unregisterPlayer` (`X-Plex-Provides: client`).
pub const PROVIDES: &str = "client";

/// What this client offers the network when Companion proxy registration is active without Cloud PubSub.
pub const PROVIDES_PLAYER: &str = "client,player";

/// What this client offers the network when Remote Control & Cloud PubSub are enabled (`RemoteControl::On`, default),
/// matching official LG webOS `_registerServer` (`X-Plex-Provides: client,player,pubsub-player`).
pub const PROVIDES_PUBSUB: &str = "client,player,pubsub-player";

static PUBSUB_ADVERTISED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Record whether `X-Plex-Provides` advertises `client,player,pubsub-player` vs `client`.
pub fn set_pubsub_advertised(enabled: bool) {
    PUBSUB_ADVERTISED.store(enabled, std::sync::atomic::Ordering::Release);
}

/// What this client currently advertises in `X-Plex-Provides` (`"client,player,pubsub-player"` or `"client"`).
pub fn provides() -> &'static str {
    if PUBSUB_ADVERTISED.load(std::sync::atomic::Ordering::Acquire) {
        PROVIDES_PUBSUB
    } else {
        PROVIDES
    }
}

#[cfg(test)]
pub(super) struct ProvidesGuard(bool);

#[cfg(test)]
impl ProvidesGuard {
    pub(super) fn set(enabled: bool) -> Self {
        let prev = PUBSUB_ADVERTISED.swap(enabled, std::sync::atomic::Ordering::AcqRel);
        Self(prev)
    }
}

#[cfg(test)]
impl Drop for ProvidesGuard {
    fn drop(&mut self) {
        PUBSUB_ADVERTISED.store(self.0, std::sync::atomic::Ordering::Release);
    }
}

/// Pure helper for [`user_agent`].
fn user_agent_for(version: &str, device: &str) -> String {
    format!("{PRODUCT}/{version} ({device})")
}

/// The `User-Agent` every request sends: the libcurl requests (plex.tv, discover.provider.plex.tv,
/// the player's HTTPS source) and the hand-built plaintext request in `net/src/stream.rs`.
///
/// This was `PlexForWebOS/1.0 (LG webOS)` — the same impersonation as the product string and
/// arguably the worse one, since it is what lands in Plex's own server logs, and it named no
/// version that has ever existed.
pub fn user_agent() -> String {
    user_agent_for(version(), device())
}

#[cfg(test)]
mod tests {
    /// The point of the module: an unofficial client must not present as a first-party one.
    /// `Plex for <platform>` is Plex's documented pattern for its OWN apps.
    #[test]
    fn identity_never_claims_to_be_plex() {
        for s in [
            super::PRODUCT,
            super::DEVICE,
            super::device(),
            super::device_name(),
            super::MODEL,
            super::VENDOR,
            super::vendor(),
            &super::user_agent(),
        ] {
            let low = s.to_ascii_lowercase();
            assert!(
                !low.starts_with("plex for"),
                "{s:?} uses Plex's own first-party naming pattern"
            );
            assert!(
                !low.starts_with("plexfor"),
                "{s:?} uses Plex's own first-party naming pattern"
            );
        }
    }

    /// The developer's own panel must not be reported as every user's hardware.
    #[test]
    fn no_specific_model_is_asserted() {
        for s in [
            super::DEVICE,
            super::device(),
            super::MODEL,
            super::model(),
            super::device_name(),
            super::VENDOR,
            super::vendor(),
        ] {
            assert!(
                !s.contains("49SM9000"),
                "{s:?} names the author's television"
            );
        }
    }

    /// The default vendor is LG (for unpublished host tests and webOS), and `vendor()` returns it
    /// until another platform publishes its own.
    #[test]
    fn the_vendor_names_the_hardware_this_binary_runs_on() {
        assert_eq!(super::VENDOR, "LG");
        assert_eq!(super::vendor(), "LG");
        assert!(!super::VENDOR.to_ascii_lowercase().starts_with("plex"));
    }

    /// On the host there is no `/var/run/nyx/device_info.json`, so `device().model` is empty:
    /// `model()` falls back to `MODEL` (`"LG webOS TV"`) and `device_name()` stays `"Plyn (LG TV)"`
    /// (with flavour suffix on flavoured installs).
    #[test]
    fn only_a_flavoured_install_renames_the_device() {
        assert_eq!(super::device(), super::DEVICE);
        assert_eq!(super::model(), super::MODEL);
        let name = super::device_name();
        match plx_base::paths::flavour() {
            None => assert_eq!(name, "Plyn (LG TV)"),
            Some(f) => assert!(name.contains(f), "{name:?} does not name the {f} install"),
        }
        assert!(name.starts_with("Plyn"));
    }

    /// When the boot probe reads a television model from `/var/run/nyx/device_info.json`,
    /// `X-Plex-Model` and `X-Plex-Device-Name` carry it so multiple LG TVs are distinguishable
    /// in Now Playing, Watch History, Authorized Devices, and Companion.
    #[test]
    fn probed_model_appears_in_model_and_device_name() {
        assert_eq!(super::model_from("OLED55C1", super::MODEL), "OLED55C1");
        assert_eq!(super::model_from("  49SM9000PLA  ", super::MODEL), "49SM9000PLA");
        assert_eq!(
            super::format_device_name(None, "OLED55C1", "LG TV"),
            "Plyn (OLED55C1)"
        );
        assert_eq!(
            super::format_device_name(Some("Nightly"), "OLED55C1", "LG TV"),
            "Plyn Nightly (OLED55C1)"
        );
        assert_eq!(
            super::format_device_name(None, "  OLED65G4PSA  ", "LG TV"),
            "Plyn (OLED65G4PSA)"
        );
    }

    /// Empty, whitespace-only, or control-character-bearing model values (e.g. header injection)
    /// are refused and fall back to the platform's generic labels.
    #[test]
    fn unsafe_or_empty_model_falls_back_to_generic_identity() {
        for bad in [
            "",
            "   ",
            "OLED55C1\r\nX-Plex-Token: stolen",
            "OLED55C1\nEvil: 1",
            "OLED\0C1",
            "OLED\tC1",
        ] {
            assert_eq!(super::model_from(bad, super::MODEL), super::MODEL, "bad={bad:?}");
            assert_eq!(
                super::format_device_name(None, bad, "LG TV"),
                "Plyn (LG TV)",
                "bad={bad:?}"
            );
            assert_eq!(
                super::format_device_name(Some("Debug"), bad, "LG TV"),
                "Plyn Debug (LG TV)",
                "bad={bad:?}"
            );
        }
    }

    /// WebOS platform publication keeps every wire identity field byte-for-byte identical to the
    /// historic LG defaults, with or without a probed model or flavour suffix.
    #[test]
    fn webos_platform_keeps_lg_identity_unchanged() {
        let webos = plx_os::tv::device::Platform {
            name: "webOS",
            version: "6.5.2".into(),
            device: "LG webOS TV",
            vendor: "LG",
            device_fallback_label: "LG TV",
        };
        assert_eq!(super::platform_from(Some(&webos)), "webOS");
        assert_eq!(super::device_from(Some(&webos)), "LG webOS TV");
        assert_eq!(super::vendor_from(Some(&webos)), "LG");
        assert_eq!(super::fallback_label_from(Some(&webos)), "LG TV");
        assert_eq!(
            super::model_from("", super::device_from(Some(&webos))),
            "LG webOS TV"
        );
        assert_eq!(
            super::format_device_name(None, "", super::fallback_label_from(Some(&webos))),
            "Plyn (LG TV)"
        );
        assert_eq!(
            super::format_device_name(
                Some("nightly"),
                "",
                super::fallback_label_from(Some(&webos)),
            ),
            "Plyn nightly (LG TV)"
        );
        assert_eq!(
            super::user_agent_for("0.11.0", super::device_from(Some(&webos))),
            "Plyn/0.11.0 (LG webOS TV)"
        );
    }

    /// A Samsung Tizen platform reports Samsung/Tizen identity across device, vendor, user agent,
    /// probed hardware model (`UA65CU7700RSHE`), fallback when unreadable/unsafe, and flavoured builds.
    #[test]
    fn tizen_platform_reports_samsung_identity_with_probed_model_and_fallbacks() {
        let tizen = plx_os::tv::device::Platform {
            name: "Tizen",
            version: "9.0".into(),
            device: "Samsung Tizen TV",
            vendor: "Samsung",
            device_fallback_label: "Samsung TV",
        };
        let device = super::device_from(Some(&tizen));
        let fallback_label = super::fallback_label_from(Some(&tizen));
        assert_eq!(super::platform_from(Some(&tizen)), "Tizen");
        assert_eq!(device, "Samsung Tizen TV");
        assert_eq!(super::vendor_from(Some(&tizen)), "Samsung");
        assert_eq!(fallback_label, "Samsung TV");
        assert_eq!(
            super::user_agent_for("0.11.0", device),
            "Plyn/0.11.0 (Samsung Tizen TV)"
        );

        // Probed Samsung model (from real Tizen 9 nightly log: UA65CU7700RSHE).
        assert_eq!(super::model_from("UA65CU7700RSHE", device), "UA65CU7700RSHE");
        assert_eq!(
            super::model_from("  UA65CU7700RSHE  ", device),
            "UA65CU7700RSHE"
        );
        assert_eq!(
            super::format_device_name(None, "UA65CU7700RSHE", fallback_label),
            "Plyn (UA65CU7700RSHE)"
        );
        assert_eq!(
            super::format_device_name(Some("nightly"), "UA65CU7700RSHE", fallback_label),
            "Plyn nightly (UA65CU7700RSHE)"
        );

        // Unreadable, empty, or control-char-bearing model values fall back to Samsung labels.
        for bad in [
            "",
            "   ",
            "UA65CU7700RSHE\r\nX-Plex-Token: stolen",
            "UA65CU7700RSHE\nEvil: 1",
            "UA65\0CU7700",
            "UA65\tCU7700",
        ] {
            assert_eq!(super::model_from(bad, device), "Samsung Tizen TV", "bad={bad:?}");
            assert_eq!(
                super::format_device_name(None, bad, fallback_label),
                "Plyn (Samsung TV)",
                "bad={bad:?}"
            );
            assert_eq!(
                super::format_device_name(Some("nightly"), bad, fallback_label),
                "Plyn nightly (Samsung TV)",
                "bad={bad:?}"
            );
        }
    }

    /// Empty or control-char-bearing Platform fields fall back safely to defaults.
    #[test]
    fn unsafe_platform_fields_fall_back_to_defaults() {
        let bad = plx_os::tv::device::Platform {
            name: "Tizen\r\nEvil: 1",
            version: "9.0".into(),
            device: "   ",
            vendor: "Samsung\0",
            device_fallback_label: "\t",
        };
        assert_eq!(super::platform_from(Some(&bad)), super::PLATFORM);
        assert_eq!(super::device_from(Some(&bad)), super::DEVICE);
        assert_eq!(super::vendor_from(Some(&bad)), super::VENDOR);
        assert_eq!(super::fallback_label_from(Some(&bad)), "LG TV");
    }

    /// On the host there is no `/var/run/nyx/os_info.json`, so this exercises exactly the
    /// unreadable-file path a television would hit: the fallback is the literal every release
    /// so far reported, not an empty string no server has ever been shown. (The real-version
    /// path can only be seen on a set — issue #22's reviewer saw "4.5" from webOS 6.5.2, which
    /// is the bug this function fixes.)
    #[test]
    fn unknown_firmware_falls_back_to_the_old_literal() {
        assert_eq!(super::platform_version(), "4.5");
    }

    /// Until a platform publishes its own name (`plx_os::tv::device::publish_platform`, which only the
    /// webOS boot probe calls) the client says what every release so far has said, so a request
    /// built before the probe, or in a host test, is unchanged.
    #[test]
    fn an_unpublished_platform_names_webos() {
        assert!(plx_os::tv::device::platform().is_none(), "no host test publishes a platform");
        assert_eq!(super::platform(), super::PLATFORM);
        assert_eq!(super::platform(), "webOS");
    }

    #[test]
    fn a_process_locale_becomes_a_safe_plex_language_tag() {
        assert_eq!(
            plx_os::i18n::normalize("en_US.UTF-8"),
            Some("en-US".into())
        );
        assert_eq!(
            plx_os::i18n::normalize("mn_Cyrl_MN.UTF-8"),
            Some("mn-Cyrl-MN".into())
        );
        assert_eq!(plx_os::i18n::normalize("pt-BR"), Some("pt-BR".into()));
        assert_eq!(plx_os::i18n::normalize("C.UTF-8"), None);
        assert_eq!(plx_os::i18n::normalize("POSIX"), None);
        assert_eq!(
            plx_os::i18n::normalize("en_US\r\nX-Plex-Token: stolen"),
            None
        );
    }

    #[test]
    fn provides_toggles_between_client_player_pubsub_and_client_and_restores() {
        let _serial = plx_base::testlock::serial();
        let initial = super::provides();
        {
            let _g1 = super::ProvidesGuard::set(false);
            assert_eq!(super::provides(), super::PROVIDES);
            assert_eq!(super::provides(), "client");
            assert_eq!(super::PROVIDES_PLAYER, "client,player");
            {
                let _g2 = super::ProvidesGuard::set(true);
                assert_eq!(super::provides(), super::PROVIDES_PUBSUB);
                assert_eq!(super::provides(), "client,player,pubsub-player");
            }
            assert_eq!(super::provides(), "client");
        }
        assert_eq!(super::provides(), initial);
    }
}
