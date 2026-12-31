//! Remote control: another Jellyfin client (the phone app, the web client) drives this one.
//!
//! The server lists this client as a cast target once it says what it can do
//! ([`tell`], posted each time the socket opens), and sends the commands over the socket
//! ([`super::live`]). Each becomes what the app already acts on:
//!
//! * `Play` (`PlayNow`) starts the first item named where Resume would, as a launch link does
//!   (`plx_os::tv::launch`): the link waits for a signed-in Home and ends any playback first.
//!   The other play commands (next, last, shuffle, instant mix) need a queue and are not taken.
//! * `Playstate` (pause, unpause, play/pause, rewind, fast-forward) and the navigation
//!   `GeneralCommand`s (the arrows, pages, select, back, text) become presses of the remote's keys, in the
//!   remote FIFO's alphabet, which the app takes from [`take_keys`] each frame. A stop, a seek to a
//!   position, the next and previous item and a track change (`SetAudioStreamIndex`,
//!   `SetSubtitleStreamIndex`) are not keys, which a menu over the player would take: they are the
//!   tokens `stop`, `seek:<ms>`, `next`, `prev`, `audio:<id>` and `sub:<id>`, which
//!   `app::finnative::remote_playback` performs.
//!
//! Settings > Playback > Remote control decides whether any of it happens ([`allow`]). Off, the
//! server is told this client takes no commands, which drops it from every cast list, and a
//! command that still arrives is dropped here.

use super::ids::normalize;
use super::mailbox::Mailbox;
use super::time::ticks_to_ms;
use super::translate::stream_id;
use std::sync::atomic::{AtomicBool, Ordering};

/// What this client tells the server it does (`POST /Sessions/Capabilities/Full`) while remote
/// control is on. `SupportsMediaControl` is what lists it as a cast target and lets the server send
/// `Play` and `Playstate`; the `GeneralCommand`s named are the ones [`read`] takes.
const CONTROLLABLE: &str = r#"{"PlayableMediaTypes":["Video"],"SupportedCommands":["MoveUp","MoveDown","MoveLeft","MoveRight","PageUp","PageDown","Select","Back","SendString","SetAudioStreamIndex","SetSubtitleStreamIndex"],"SupportsMediaControl":true,"SupportsPersistentIdentifier":true}"#;
/// The same while it is off: a client that plays, on no cast list.
const UNCONTROLLABLE: &str = r#"{"PlayableMediaTypes":["Video"],"SupportedCommands":[],"SupportsMediaControl":false,"SupportsPersistentIdentifier":true}"#;

/// The most keys waiting for a frame; a stalled frame thread drops the oldest.
const KEYS_MAX: usize = 32;

static KEYS: Mailbox<String> = Mailbox::new(KEYS_MAX);
/// The Remote control setting, as the app last passed it ([`allow`]).
static ALLOWED: AtomicBool = AtomicBool::new(true);
/// What the server was last told ([`tell`]), so a change is told again ([`retell`]).
static TOLD: AtomicBool = AtomicBool::new(true);

/// Take commands or not, as Settings > Playback > Remote control says. FRAME THREAD.
pub fn allow(allowed: bool) {
    ALLOWED.store(allowed, Ordering::Relaxed);
}

/// The capabilities to tell the server now, noted as told: whether this client takes commands
/// follows [`allow`].
pub fn tell() -> &'static str {
    let allowed = ALLOWED.load(Ordering::Relaxed);
    TOLD.store(allowed, Ordering::Relaxed);
    if allowed { CONTROLLABLE } else { UNCONTROLLABLE }
}

/// Whether the setting changed since the server was last told ([`tell`]). SOCKET THREAD: the
/// socket tells it again on its next message.
pub fn retell() -> bool {
    ALLOWED.load(Ordering::Relaxed) != TOLD.load(Ordering::Relaxed)
}

/// What one socket message asks of this client.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// Start this item (a rating key).
    Play(String),
    /// Press this key (a remote FIFO token).
    Key(String),
}

/// The command in a socket message of type `kind`, if it is one this client takes. One it does not
/// take is logged by name, so what a controlling client sends that nothing answers can be read.
pub fn read(kind: &str, data: &serde_json::Value) -> Option<Command> {
    let command = parse(kind, data);
    if command.is_none() {
        let name = ["Command", "Name", "PlayCommand"].iter().find_map(|k| data[*k].as_str()).unwrap_or("?");
        plx_base::eventlog::log(&format!("jellyfin: remote {kind} {name} not taken"));
    }
    command
}

fn parse(kind: &str, data: &serde_json::Value) -> Option<Command> {
    let key = |k: &str| Some(Command::Key(k.to_owned()));
    match kind {
        "Play" if data["PlayCommand"].as_str().unwrap_or("PlayNow") == "PlayNow" => {
            let id = normalize(data["ItemIds"].get(0)?.as_str()?);
            (!id.is_empty()).then_some(Command::Play(id))
        }
        "Playstate" => match data["Command"].as_str()? {
            "Pause" => key("pause"),
            "Unpause" => key("play"),
            "PlayPause" => key("playpause"),
            "Stop" => key("stop"),
            "Seek" => {
                let ticks = data["SeekPositionTicks"].as_i64().filter(|t| *t >= 0)?;
                key(&format!("seek:{}", ticks_to_ms(Some(ticks))))
            }
            "NextTrack" => key("next"),
            "PreviousTrack" => key("prev"),
            "Rewind" => key("rew"),
            "FastForward" => key("ff"),
            _ => None,
        },
        "GeneralCommand" => match data["Name"].as_str()? {
            "MoveUp" => key("up"),
            "MoveDown" => key("down"),
            "MoveLeft" => key("left"),
            "MoveRight" => key("right"),
            "PageUp" => key("pageup"),
            "PageDown" => key("pagedown"),
            "Select" => key("ok"),
            // The arguments are strings. A subtitle index of -1 is "none": the model's stream 0.
            "SetAudioStreamIndex" => key(&format!("audio:{}", stream_arg(data)?)),
            "SetSubtitleStreamIndex" => key(&format!("sub:{}", stream_arg(data)?)),
            "Back" => key("back"),
            // The FIFO's tokens are space-delimited: `+` stands for a space, so a typed `+` is
            // read back as one.
            "SendString" => match data["Arguments"]["String"].as_str()? {
                "" => None,
                text => Some(Command::Key(format!("txt:{}", text.replace(char::is_whitespace, "+")))),
            },
            _ => None,
        },
        _ => None,
    }
}

/// The model's stream id for the `Index` a track command names.
fn stream_arg(data: &serde_json::Value) -> Option<i64> {
    let index: i64 = data["Arguments"]["Index"].as_str()?.parse().ok()?;
    Some(stream_id(index.max(-1)))
}

/// The launch payload that plays `id`, shaped as the system's own (`app::deeplink::parse` reads
/// the caller's params under `parameters`).
fn play_link(id: &str) -> String {
    serde_json::json!({ "parameters": { "plex": { "ratingKey": id, "action": "play" } } }).to_string()
}

/// What the event log says of a command. Typed text (a password, a search) is only counted.
fn describe(command: &Command) -> String {
    match command {
        Command::Key(token) => match token.strip_prefix("txt:") {
            Some(text) => format!("Text({} bytes)", text.len()),
            None => format!("Key({token:?})"),
        },
        Command::Play(_) => format!("{command:?}"),
    }
}

/// Act on a command: a play goes to the launch link, a key waits for the next frame.
pub fn act(command: Command) {
    if !ALLOWED.load(Ordering::Relaxed) {
        plx_base::eventlog::log(&format!("jellyfin: remote {} dropped (remote control is off)", describe(&command)));
        return;
    }
    plx_base::eventlog::log(&format!("jellyfin: remote {}", describe(&command)));
    match command {
        Command::Play(id) => plx_os::tv::launch::offer(&play_link(&id)),
        Command::Key(token) => KEYS.push(token),
    }
}

/// The keys pressed from another device since the last call, oldest first. FRAME THREAD; one
/// atomic swap when there are none. The queue is a [`super::mailbox::Mailbox`], as SyncPlay's
/// messages are, so a key pushed here wakes the frame. Keys still waiting when remote control went
/// off are dropped.
pub fn take_keys() -> Vec<String> {
    let keys = KEYS.take();
    if ALLOWED.load(Ordering::Relaxed) { keys } else { Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(kind: &str, data: &str) -> Option<Command> {
        read(kind, &serde_json::from_str(data).unwrap())
    }

    fn key(k: &str) -> Option<Command> {
        Some(Command::Key(k.into()))
    }

    #[test]
    fn play_now_starts_the_first_item_and_the_queue_commands_are_not_taken() {
        assert_eq!(msg("Play", r#"{"ItemIds":["AB-12","cd"],"PlayCommand":"PlayNow"}"#), Some(Command::Play("ab12".into())));
        assert_eq!(msg("Play", r#"{"ItemIds":["ab"]}"#), Some(Command::Play("ab".into())));
        assert_eq!(msg("Play", r#"{"ItemIds":["ab"],"PlayCommand":"PlayNext"}"#), None);
        assert_eq!(msg("Play", r#"{"ItemIds":[]}"#), None);
    }

    #[test]
    fn typed_text_is_counted_in_the_log_not_written() {
        assert_eq!(describe(&Command::Key("txt:hunter2".into())), "Text(7 bytes)");
        assert_eq!(describe(&Command::Key("ok".into())), "Key(\"ok\")");
    }

    #[test]
    fn transport_and_navigation_commands_are_the_remotes_keys() {
        assert_eq!(msg("Playstate", r#"{"Command":"Pause"}"#), key("pause"));
        assert_eq!(msg("Playstate", r#"{"Command":"Unpause"}"#), key("play"));
        assert_eq!(msg("Playstate", r#"{"Command":"PlayPause"}"#), key("playpause"));
        assert_eq!(msg("Playstate", r#"{"Command":"Stop"}"#), key("stop"));
        assert_eq!(msg("Playstate", r#"{"Command":"FastForward"}"#), key("ff"));
        assert_eq!(msg("Playstate", r#"{"Command":"Seek","SeekPositionTicks":12345678}"#), key("seek:1234"));
        assert_eq!(msg("Playstate", r#"{"Command":"Seek"}"#), None);
        assert_eq!(msg("Playstate", r#"{"Command":"Seek","SeekPositionTicks":-5}"#), None);
        assert_eq!(msg("GeneralCommand", r#"{"Name":"MoveLeft"}"#), key("left"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"Select"}"#), key("ok"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"SendString","Arguments":{"String":"star wars"}}"#), key("txt:star+wars"));
        assert_eq!(msg("Playstate", r#"{"Command":"NextTrack"}"#), key("next"));
        assert_eq!(msg("Playstate", r#"{"Command":"PreviousTrack"}"#), key("prev"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"PageDown"}"#), key("pagedown"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"SetAudioStreamIndex","Arguments":{"Index":"2"}}"#), key("audio:3"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"SetSubtitleStreamIndex","Arguments":{"Index":"-1"}}"#), key("sub:0"));
        assert_eq!(msg("GeneralCommand", r#"{"Name":"SetSubtitleStreamIndex","Arguments":{"Index":"x"}}"#), None);
        assert_eq!(msg("GeneralCommand", r#"{"Name":"SetVolume"}"#), None);
        assert_eq!(msg("UserDataChanged", "{}"), None);
    }

    #[test]
    fn a_play_is_a_launch_link_under_parameters() {
        assert_eq!(play_link("ab12"), r#"{"parameters":{"plex":{"action":"play","ratingKey":"ab12"}}}"#);
    }

    #[test]
    fn keys_wait_for_the_frame_in_order_and_once_while_remote_control_is_on() {
        let _serial = plx_base::testlock::serial();
        let _ = take_keys();
        act(Command::Key("pause".into()));
        act(Command::Key("play".into()));
        assert_eq!(take_keys(), ["pause", "play"]);
        assert!(take_keys().is_empty());
        assert!(tell().contains(r#""SupportsMediaControl":true"#));
        assert!(!retell());

        act(Command::Key("up".into()));
        allow(false);
        assert!(retell(), "the server hears of the change");
        act(Command::Key("down".into()));
        assert!(take_keys().is_empty(), "a waiting key and a new one are both dropped");
        assert!(tell().contains(r#""SupportsMediaControl":false"#), "off every cast list");
        assert!(!retell());

        allow(true);
        assert!(retell());
        let _ = tell();
        act(Command::Key("ok".into()));
        assert_eq!(take_keys(), ["ok"]);
    }
}
