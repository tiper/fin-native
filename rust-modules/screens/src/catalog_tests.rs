//! The catalog title's rules (`catalog.rs`): the press table and the status clause. The page that
//! draws them is the Detail page (`detail/catalog_tests.rs`).
use plx_base::fontcov::advances::ShippedMeasure;
use plx_machine::machine::Measure;
use plx_os::i18n::{language_on_this_thread_for_test, msg, Preference, SHIPPED};
use plx_ui::fit::HEADROOM;
use plx_ui::icons::Icon;
use plx_ui::{detail_layout, theme};

use super::*;

const LANGUAGES: [Preference; SHIPPED.len()] = SHIPPED;
const HEX: [u8; 12] = [7; 12];

/// **A press asks for the write the face stands for**: Remove on the filled face, Add otherwise
/// (`Unknown` wears the Add face: the PUT is idempotent).
#[test]
fn a_press_asks_for_the_write_its_face_stands_for() {
    assert_eq!(press_out(Membership::On, HEX), CatalogOut::Remove { hex: HEX });
    assert_eq!(press_out(Membership::Off, HEX), CatalogOut::Add { hex: HEX });
    assert_eq!(press_out(Membership::Unknown, HEX), CatalogOut::Add { hex: HEX });
}

/// **The status clause**: the clock and *Coming 12 March* (or *Coming soon* with no usable date) for a
/// title not out yet, the circle-slash and *Not on your servers*, the server-slash and *Server
/// offline*, nothing for a title with nothing to say. Words and icon come together or not at all.
#[test]
fn the_status_clause_table() {
    let _g = language_on_this_thread_for_test(Preference::En);
    let dated = Some("2027-03-12");
    let cases = [
        (Status::ComingSoon, dated, Some(Icon::Clock), Some("Coming 12 March")),
        (Status::ComingSoon, None, Some(Icon::Clock), Some("Coming soon")),
        (Status::ComingSoon, Some("tomorrow"), Some(Icon::Clock), Some("Coming soon")),
        (Status::NotOnAnyServer, dated, Some(Icon::CircleSlash), Some("Not on your servers")),
        (Status::NotOnAnyServer, None, Some(Icon::CircleSlash), Some("Not on your servers")),
        (Status::ServerOffline, dated, Some(Icon::ServerSlash), Some("Server offline")),
        (Status::None, dated, None, None),
    ];
    for (status, release, icon, text) in cases {
        assert_eq!(status_icon(status), icon, "{status:?} {release:?}: icon");
        assert_eq!(status_text(status, release).as_deref(), text, "{status:?} {release:?}: words");
    }
}

/// **The Coming words** are the long month-and-day phrase, and only an unreleased title with a
/// usable date has them.
#[test]
fn the_coming_words() {
    let _g = language_on_this_thread_for_test(Preference::En);
    assert_eq!(coming_line(Status::ComingSoon, Some("2027-03-12")).as_deref(), Some("Coming 12 March"));
    assert_eq!(coming_line(Status::ComingSoon, None), None);
    assert_eq!(coming_line(Status::ComingSoon, Some("2027-13-40")), None);
    assert_eq!(coming_line(Status::NotOnAnyServer, Some("2027-03-12")), None);
    assert_eq!(coming_line(Status::None, Some("2027-03-12")), None);
}

/// **Every status clause fits the hero text column in every shipped language**, on the longest
/// month, with its icon and the gap before it, measured with the device's own advances at the facts
/// line's rung.
#[test]
fn every_status_clause_fits_in_every_shipped_language() {
    let col = detail_layout::HERO_TEXT_W * HEADROOM;
    let icon = theme::size::LABEL as f32 + theme::space::SM;
    let mut over = Vec::new();
    for language in LANGUAGES {
        let _g = language_on_this_thread_for_test(language);
        let mut clauses: Vec<String> = (1..=12)
            .filter_map(|month| status_text(Status::ComingSoon, Some(&format!("2027-{month:02}-28"))))
            .collect();
        clauses.extend([msg::watchlist_state_coming_soon(), msg::watchlist_state_on_no_server(),
            msg::watchlist_state_server_offline()].map(str::to_owned));
        for text in clauses {
            let w = ShippedMeasure.width_str(&text, theme::size::LABEL, false) + icon;
            if w > col {
                over.push(format!("{}: {w}px of {col}px: {text:?}", language.tag()));
            }
        }
    }
    assert!(over.is_empty(), "clauses that do not fit:\n  {}", over.join("\n  "));
}
