use std::borrow::Cow;

use plx_appkit::watch_party::{PartyView, RoomAsk, WatchPartyReq};
use plx_machine::machine::GroupId;
use plx_os::i18n::msg;
use plx_ui::decision_alert::{AlertAnswers, Answers};

pub(super) struct Card {
    pub(super) title: &'static core::ffi::CStr,
    pub(super) paragraphs: Vec<Cow<'static, str>>,
    pub(super) note: bool,
    pub(super) answers: Answers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reply {
    Exit,
    Room(WatchPartyReq),
    WatchOnceAccepted,
    Panel,
}

pub(super) fn card(ask: &RoomAsk, view: &PartyView, position_ms: i64) -> Card {
    match ask {
        RoomAsk::Notice => Card {
            title: msg::watch_party_notice_title_c(),
            paragraphs: plx_appkit::watch_party::notice_paragraphs(&view.name),
            note: true,
            answers: Answers::Two,
        },
        RoomAsk::MakeHost { name, .. } => Card {
            title: msg::watch_party_make_host_question_c(),
            paragraphs: vec![Cow::Owned(msg::watch_party_make_host_body(name))],
            note: false,
            answers: Answers::Two,
        },
        RoomAsk::StopForEveryone => Card {
            title: msg::watch_party_stop_title_c(),
            paragraphs: vec![Cow::Owned(stop_body(view)), Cow::Borrowed(msg::watch_party_stop_note())],
            note: true,
            answers: Answers::Two,
        },
        RoomAsk::Mismatch { delta_ms } => Card {
            title: msg::watch_party_mismatch_title_c(),
            paragraphs: vec![Cow::Owned(plx_appkit::watch_party::mismatch_body(*delta_ms))],
            note: false,
            answers: Answers::Two,
        },
        RoomAsk::Ended { by } => Card {
            title: msg::watch_party_ended_title_c(),
            paragraphs: vec![Cow::Owned(ended_body(by, position_ms))],
            note: false,
            answers: Answers::One,
        },
        RoomAsk::Gone { code } => Card {
            title: msg::watch_party_gone_title_c(),
            paragraphs: vec![Cow::Owned(msg::watch_party_gone_body(code)), Cow::Borrowed(msg::watch_party_gone_note())],
            note: true,
            answers: Answers::Two,
        },
    }
}

fn stop_body(view: &PartyView) -> String {
    match view.media.as_ref().map(|media| media.title.as_str()).filter(|title| !title.is_empty()) {
        Some(title) => msg::watch_party_stop_body(title),
        None => msg::watch_party_stop_body_untitled().to_owned(),
    }
}

fn ended_body(by: &str, position_ms: i64) -> String {
    let position = plx_ui::fmt::clock(position_ms.max(0));
    match by {
        "" => msg::watch_party_ended_body_room(&position),
        name => msg::watch_party_ended_body(name, &position),
    }
}

pub(super) fn labels(ask: &RoomAsk) -> (&'static core::ffi::CStr, &'static core::ffi::CStr) {
    match ask {
        RoomAsk::Notice => (msg::settings_plaintext_not_now_c(), msg::settings_login_continue_unsaved_c()),
        RoomAsk::MakeHost { .. } => (msg::settings_cancel_c(), msg::watch_party_make_host_confirm_c()),
        RoomAsk::StopForEveryone => (msg::watch_party_stop_keep_c(), msg::watch_party_stop_leave_c()),
        RoomAsk::Mismatch { .. } => (msg::watch_party_dont_play_c(), msg::watch_party_play_anyway_c()),
        RoomAsk::Ended { .. } => (msg::watch_party_ended_ok_c(), msg::watch_party_ended_ok_c()),
        RoomAsk::Gone { .. } => (msg::settings_plaintext_not_now_c(), msg::watch_party_rejoin_c()),
    }
}

pub(super) fn answers(ask: &RoomAsk, group: GroupId, cancel: u32, affirm: u32) -> AlertAnswers {
    let (cancel_name, affirm_name) = match ask {
        RoomAsk::Notice => ("not_now", "continue"),
        RoomAsk::MakeHost { .. } => ("cancel", "make_host"),
        RoomAsk::StopForEveryone => ("keep_watching", "leave"),
        RoomAsk::Mismatch { .. } => ("dont_play", "play_anyway"),
        RoomAsk::Ended { .. } => ("ok", "ok"),
        RoomAsk::Gone { .. } => ("not_now", "rejoin"),
    };
    AlertAnswers::new(group, cancel, affirm, cancel_name, affirm_name).under("room")
}

pub(super) fn replies(ask: RoomAsk, affirm: bool) -> Vec<Reply> {
    match (ask, affirm) {
        (RoomAsk::Notice, true) => vec![Reply::Room(WatchPartyReq::AcceptNotice), Reply::Room(WatchPartyReq::Create), Reply::Panel],
        (RoomAsk::MakeHost { peer, .. }, true) => vec![Reply::Room(WatchPartyReq::MakeHost { peer })],
        (RoomAsk::Notice | RoomAsk::MakeHost { .. }, false) => Vec::new(),
        (RoomAsk::StopForEveryone, true) => vec![Reply::Exit],
        (RoomAsk::Mismatch { .. }, true) => vec![Reply::Room(WatchPartyReq::AcceptMismatch), Reply::WatchOnceAccepted],
        (RoomAsk::Mismatch { .. }, false) => vec![Reply::Room(WatchPartyReq::DeclineMismatch)],
        (RoomAsk::Gone { code }, true) => vec![Reply::Room(WatchPartyReq::Rejoin { code })],
        (RoomAsk::StopForEveryone | RoomAsk::Ended { .. } | RoomAsk::Gone { .. }, false) | (RoomAsk::Ended { .. }, true) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_appkit::watch_party::RoomMedia;

    fn texts(card: &Card) -> Vec<String> {
        card.paragraphs.iter().map(|paragraph| paragraph.to_string()).collect()
    }

    #[test]
    fn each_question_says_its_board() {
        let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
        let titled = PartyView { media: Some(RoomMedia { title: "Sintel".to_owned(), year: None, episode: None, duration_ms: None }), ..PartyView::default() };
        let stop = card(&RoomAsk::StopForEveryone, &titled, 0);
        assert_eq!(stop.title, c"Stop for everyone?");
        assert_eq!(texts(&stop), ["You're the host. Leaving playback stops Sintel for everyone in the room.", "To leave it playing, make someone else the host first."]);
        assert!(stop.note);
        assert_eq!(stop.answers, Answers::Two);
        assert_eq!(texts(&card(&RoomAsk::StopForEveryone, &PartyView::default(), 0))[0], "You're the host. Leaving playback stops it for everyone in the room.");
        let shorter = card(&RoomAsk::Mismatch { delta_ms: -134_000 }, &titled, 0);
        assert_eq!(texts(&shorter), ["Your closest copy is 2:14 shorter than the room's video. It may be another cut or version."]);
        assert!(!shorter.note);
        assert!(texts(&card(&RoomAsk::Mismatch { delta_ms: 134_000 }, &titled, 0))[0].contains("2:14 longer"));
        let ended = card(&RoomAsk::Ended { by: "Anna".to_owned() }, &titled, 446_000);
        assert_eq!(texts(&ended), ["Anna ended the Watch Party. Playback is paused at 7:26."]);
        assert_eq!(ended.answers, Answers::One, "one OK");
        assert_eq!(texts(&card(&RoomAsk::Ended { by: String::new() }, &titled, 446_000)), ["The Watch Party ended. Playback is paused at 7:26."]);
        let gone = card(&RoomAsk::Gone { code: "K7M-Q2X".to_owned() }, &titled, 0);
        #[cfg(not(feature = "finnative"))]
        assert_eq!(texts(&gone)[0], "Room K7M-Q2X ended while Plyn was in the background.");
        assert!(gone.note);
        assert_eq!(labels(&RoomAsk::Gone { code: String::new() }), (c"Not now", c"Rejoin"), "the decline sits on the left");
        assert_eq!(labels(&RoomAsk::StopForEveryone), (c"Keep watching", c"Leave"));
        assert_eq!(labels(&RoomAsk::Mismatch { delta_ms: 0 }), (c"Don't play", c"Play anyway"));
    }

    #[test]
    fn the_panel_s_two_confirmations_ask_as_the_page_does() {
        let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
        let sam = PartyView { name: "Sam".to_owned(), ..PartyView::default() };
        let notice = card(&RoomAsk::Notice, &sam, 0);
        assert_eq!(texts(&notice), plx_appkit::watch_party::notice_paragraphs("Sam").iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert!(notice.note, "the policy's link is the note");
        assert_eq!(labels(&RoomAsk::Notice).0, c"Not now");
        let make = RoomAsk::MakeHost { peer: "ben".to_owned(), name: "Ben".to_owned() };
        assert!(texts(&card(&make, &sam, 0))[0].contains("Ben"));
        assert_eq!(
            replies(RoomAsk::Notice, true),
            [Reply::Room(WatchPartyReq::AcceptNotice), Reply::Room(WatchPartyReq::Create), Reply::Panel],
            "the room's panel comes back to show the new room's code"
        );
        assert_eq!(replies(RoomAsk::Notice, false), []);
        assert_eq!(replies(make.clone(), true), [Reply::Room(WatchPartyReq::MakeHost { peer: "ben".to_owned() })]);
        assert_eq!(replies(make, false), []);
    }

    #[test]
    fn each_answer_does_what_it_says() {
        assert_eq!(replies(RoomAsk::StopForEveryone, true), [Reply::Exit]);
        assert_eq!(replies(RoomAsk::StopForEveryone, false), []);
        assert_eq!(replies(RoomAsk::Mismatch { delta_ms: 1 }, true), [Reply::Room(WatchPartyReq::AcceptMismatch), Reply::WatchOnceAccepted]);
        assert_eq!(replies(RoomAsk::Mismatch { delta_ms: 1 }, false), [Reply::Room(WatchPartyReq::DeclineMismatch)]);
        assert_eq!(replies(RoomAsk::Ended { by: String::new() }, false), []);
        assert_eq!(replies(RoomAsk::Gone { code: "K7M-Q2X".to_owned() }, true), [Reply::Room(WatchPartyReq::Rejoin { code: "K7M-Q2X".to_owned() })]);
        assert_eq!(replies(RoomAsk::Gone { code: "K7M-Q2X".to_owned() }, false), []);
    }
}
