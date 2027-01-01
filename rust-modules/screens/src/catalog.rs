//! **A catalog title's rules** (plan §1.7, §2.4 W6; discussion #1659): what the Detail page of a
//! title no server holds asks of the app, and how its status reads. The page itself is the regular
//! Detail page (`detail::DetailScreen::catalog_page`, mounted by `ContentArg::Catalog { hex }`), which
//! reads the record from the catalog store through `detail::Page`; this module keeps the decisions it
//! shares with the item menu and the app, reached through `registry` because a screen may not name a
//! sibling (`ci/check-deps.sh`'s `sibling` gate).
//!
//! **A press is a request.** The page's Watchlist pill asks the app for the write ([`CatalogOut`],
//! carried as `AppFx::Catalog`); the page flips nothing itself. The Watchlist store's intent ledger
//! flips the membership at once and reverts it when plex.tv refuses, and the app hands the page the
//! membership either way, so a press that failed reads as the face going back.
use plx_ui::icons::Icon;

/// Is the title on the Watchlist? `Unknown` wears the Add face (the PUT is idempotent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Membership {
    On,
    Off,
    #[default]
    Unknown,
}

/// The status line's meaning, which picks its icon (clock / circle-slash / server-slash / none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    None,
    ComingSoon,
    NotOnAnyServer,
    ServerOffline,
}

impl From<plx_data::catalog::Membership> for Membership {
    fn from(m: plx_data::catalog::Membership) -> Self {
        match m {
            plx_data::catalog::Membership::On => Self::On,
            plx_data::catalog::Membership::Off => Self::Off,
            plx_data::catalog::Membership::Unknown => Self::Unknown,
        }
    }
}

impl From<plx_data::catalog::CatalogStatus> for Status {
    fn from(s: plx_data::catalog::CatalogStatus) -> Self {
        match s {
            plx_data::catalog::CatalogStatus::None => Self::None,
            plx_data::catalog::CatalogStatus::ComingSoon => Self::ComingSoon,
            plx_data::catalog::CatalogStatus::NotOnAnyServer => Self::NotOnAnyServer,
            plx_data::catalog::CatalogStatus::ServerOffline => Self::ServerOffline,
        }
    }
}

// ---- what a press asks of the app ------------------------------------------------------------

/// What the page asks of the application (`AppFx::Catalog`): the write the pill stands for. The
/// app queues it on the Watchlist store and owns the tab pulse; the page only names the title (the
/// 12 bytes of its discover id, captured when the page was opened).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogOut {
    /// The pill on its Add face: put the title on the Watchlist.
    Add { hex: [u8; 12] },
    /// The pill on its filled face: take it off.
    Remove { hex: [u8; 12] },
    /// *Try again* on the Detail page of a title whose catalog read settled with nothing: read the
    /// record again (`Bridge::catalog_reread`). No server is asked.
    Reread { hex: [u8; 12] },
}

/// What a press on the pill asks for, given the membership the page is showing.
pub fn press_out(m: Membership, hex: [u8; 12]) -> CatalogOut {
    match m {
        Membership::On => CatalogOut::Remove { hex },
        Membership::Off | Membership::Unknown => CatalogOut::Add { hex },
    }
}

// ---- the status clause -----------------------------------------------------------------------

/// The *Coming 12 March* words: only an unreleased title with a usable date has them.
pub fn coming_line(status: Status, release: Option<&str>) -> Option<String> {
    if status != Status::ComingSoon {
        return None;
    }
    plx_ui::fmt::coming_on(release?, plx_os::i18n::MonthWidth::Long)
}

/// The status clause's icon: the clock for a title not out yet, the circle-slash for one no server
/// holds, the server-slash for one whose only server is offline, none otherwise.
pub fn status_icon(status: Status) -> Option<Icon> {
    match status {
        Status::ComingSoon => Some(Icon::Clock),
        Status::NotOnAnyServer => Some(Icon::CircleSlash),
        Status::ServerOffline => Some(Icon::ServerSlash),
        Status::None => None,
    }
}

/// The status clause's words, present exactly when [`status_icon`] is: *Coming 12 March* for a dated
/// title not out yet (*Coming soon* when the date is unusable), *Not on your servers*, *Server offline*.
pub fn status_text(status: Status, release: Option<&str>) -> Option<String> {
    match status {
        Status::ComingSoon => Some(coming_line(status, release)
            .unwrap_or_else(|| plx_os::i18n::msg::watchlist_state_coming_soon().to_owned())),
        Status::NotOnAnyServer => Some(plx_os::i18n::msg::watchlist_state_on_no_server().to_owned()),
        Status::ServerOffline => Some(plx_os::i18n::msg::watchlist_state_server_offline().to_owned()),
        Status::None => None,
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
pub(crate) mod tests;
