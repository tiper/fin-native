//! Machine-id cache scoping and playback timeline/scrobble lease tests.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;
use super::test_support::apply_plan;

/// The `/identity` cache is keyed to the server that taught it. It feeds
/// `uri=server://{machineIdentifier}/…` on the PlayQueue POST, so one cached globally is
/// server A's fingerprint sent to server B — naming a machine B has never heard of, on a POST
/// that is best-effort and therefore fails silently.
#[test]
fn the_machine_id_cache_is_scoped_to_the_server_that_taught_it() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let a = ServerId::from_raw(40);
    let b = ServerId::from_raw(41);
    assert!(plx_plex::plex::client_for(a).is_none() && plx_plex::plex::client_for(b).is_none());

    apply_plan(&mut ps, 
        Plan {
            sid: a,
            machine_id: "MACHINE-A".into(),
            ..Default::default()
        },
        "rk-a",
    );
    assert_eq!(
        ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), a, "rk-a").machine_id,
        "MACHINE-A",
        "its own server reuses it"
    );
    assert_eq!(
        ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), b, "rk-b").machine_id,
        "",
        "another server must re-ask rather than inherit A's fingerprint"
    );

    // …and an empty `machine_id` means "leave the cache alone", not "the cache is now B's"
    apply_plan(&mut ps, 
        Plan {
            sid: b,
            ..Default::default()
        },
        "rk-b",
    );
    assert_eq!(ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), a, "rk-a").machine_id, "MACHINE-A");
    assert_eq!(ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), b, "rk-b").machine_id, "");
}

/// **The one that had to ship in the same commit as `cur_sid`.** The `/:/timeline` report runs
/// on a worker every ten seconds and used to read the current server fresh on each tick — the
/// only place in the playback path with no capture at all. Split from the rest, the app
/// resolves correctly, plays correctly, and quietly writes the resume point of a friend's film
/// onto your own server for as long as it plays.
///
/// Two servers on loopback, the item playing from B, the user browsing A: the POST must land on
/// B. The closing report to A is the control — it proves the two stubs are distinguishable, so
/// "A heard nothing" is a fact about the routing and not about a listener that never worked.
#[test]
#[cfg(feature = "devtriggers")]
fn the_timeline_reaches_the_server_the_item_came_from_not_the_current_one() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    use std::time::Duration;
    let _g = fresh_registry(&mut ps);
    let (pa, rx_a, ha) = stub_pms();
    let (pb, rx_b, hb) = stub_pms();
    // `register_for_test`, not the public `register`: the latter resolves the device id through
    // `session::load`, which mints and PERSISTS a uuid on a host that has no session file.
    let a = plx_plex::plex::register_for_test(
        "route-test-A",
        "127.0.0.1",
        pa,
        "tok-a",
        "cid-route-test",
    );
    let b = plx_plex::plex::register_for_test(
        "route-test-B",
        "127.0.0.1",
        pb,
        "tok-b",
        "cid-route-test",
    );
    assert_ne!(a, b, "two servers, two slots");

    // an item from B starts playing, then the user walks back to their OWN server's Home
    apply_plan(&mut ps, 
        Plan {
            sid: b,
            url: "https://example.invalid/b.mkv".into(),
            sess: "timeline-session-b".into(),
            ..Default::default()
        },
        "rk-b",
    );
    assert!(plx_plex::plex::set_current(a));
    assert_eq!(
        cur_sid(&ps),
        b,
        "what is PLAYING does not move when the browsed server does"
    );

    let lease_b = begin_timeline_reporting(&ps).expect("B timeline lease");
    assert!(report_timeline(
        &lease_b,
        plx_plex::plex::TimelineState::Playing,
        1_000,
        2_000,
    ));
    let got = rx_b
        .recv_timeout(Duration::from_secs(5))
        .expect("B never received the report");
    assert!(
        got.contains("ratingKey=rk-b"),
        "B got something else: {got}"
    );
    assert!(
        rx_a.recv_timeout(Duration::from_millis(300)).is_err(),
        "the current server must not receive another server's progress"
    );

    // control: a complete A projection reaches A, so the assertion above is about routing.
    apply_plan(&mut ps, 
        Plan {
            sid: a,
            url: "https://example.invalid/a.mkv".into(),
            sess: "timeline-session-a".into(),
            ..Default::default()
        },
        "rk-a",
    );
    let lease_a = begin_timeline_reporting(&ps).expect("A timeline lease");
    assert!(report_timeline(
        &lease_a,
        plx_plex::plex::TimelineState::Stopped,
        0,
        2_000,
    ));
    let got = rx_a
        .recv_timeout(Duration::from_secs(5))
        .expect("A never received its own report");
    assert!(
        got.contains("ratingKey=rk-a"),
        "A got something else: {got}"
    );

    ha.join().unwrap();
    hb.join().unwrap();
    // Hand the table back empty. Both stubs' ports close as this returns, so anything left
    // registered is a client that answers nothing — and `CURRENT` still points at one of them.
    // The session is idled with it for the same reason, one level up: it is still holding `b`
    // as the playing server, i.e. a `ServerId` into the table being emptied.
    plx_plex::plex::reset_servers_for_test();
    reset_session(&mut ps);
}

#[test]
#[cfg(feature = "devtriggers")]
fn replacement_timeline_waits_for_the_announced_old_stop_boundary() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    use std::time::Duration;

    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let (order_tx, order_rx) = std::sync::mpsc::channel();
    let (old_port, old_server) = ordered_stub_pms("old", order_tx.clone());
    let (new_port, new_server) = ordered_stub_pms("new", order_tx);
    let old_sid = plx_plex::plex::register_for_test(
        "timeline-stop-old",
        "127.0.0.1",
        old_port,
        "old-token",
        "timeline-client",
    );
    let new_sid = plx_plex::plex::register_for_test(
        "timeline-stop-new",
        "127.0.0.1",
        new_port,
        "new-token",
        "timeline-client",
    );
    apply_plan(&mut ps, 
        Plan {
            sid: old_sid,
            sess: "logical-old".into(),
            ..Default::default()
        },
        "rk-old-stop",
    );
    // The test isolates timeline ordering; avoid adding a second transcode-stop request to the
    // one-shot old PMS after its stopped report.
    install_active_encoder("");

    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let mut release = ReleaseOnDrop(Some(release_tx));
    let old_reporter = std::thread::spawn(move || {
        let _ = release_rx.recv();
    });
    scrobble_stop(&mut ps, 
        Some(("rk-old-stop".into(), 11_000, 20_000)),
        Some(old_reporter),
    );

    apply_plan(&mut ps, 
        Plan {
            sid: new_sid,
            url: "https://example.invalid/new.mkv".into(),
            sess: "logical-new".into(),
            ..Default::default()
        },
        "rk-new-playing",
    );
    let lease = begin_timeline_reporting(&ps).expect("replacement reporter lease");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let replacement = std::thread::spawn(move || {
        let sent = report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 1_000, 20_000);
        let _ = done_tx.send(sent);
    });

    assert!(
        order_rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "replacement playing escaped before the old reporter/stop boundary",
    );
    release.0.take().unwrap().send(()).unwrap();
    let (first_label, old) = order_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old stopped report never reached PMS");
    assert_eq!(
        first_label, "old",
        "replacement report arrived before stopped"
    );
    assert!(
        old.contains("ratingKey=rk-old-stop"),
        "wrong old report: {old}"
    );
    assert!(
        old.contains("state=stopped"),
        "old report was not stopped: {old}"
    );
    let (second_label, new) = order_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("replacement playing report never reached PMS");
    assert_eq!(second_label, "new", "old server received an extra request");
    assert!(
        new.contains("ratingKey=rk-new-playing"),
        "wrong new report: {new}"
    );
    assert!(
        new.contains("state=playing"),
        "new report was not playing: {new}"
    );
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)), Ok(true));

    replacement.join().unwrap();
    drain_scrobble();
    old_server.join().unwrap();
    new_server.join().unwrap();
    plx_plex::plex::reset_servers_for_test();
    reset_session(&mut ps);
    install_active_encoder("");
    reset_player_control_for_test(&ps);
}

/// The refetch gate waits for the resume point to be committed, not for the whole stop worker.
/// The worker posts `stopped`, THEN asks the server to stop the encoder (a second round trip that
/// a slow PMS holds for ~17 s). `timeline_stop_landed` must read true between the two while
/// `scrobble_settled` (the whole worker) still reads false.
#[test]
fn timeline_stop_landed_reads_true_once_stopped_was_posted_while_the_encoder_stop_is_held() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);

    // One connection per request, in order: the 1st (the `stopped` timeline) waits on `gate_stopped`,
    // the 2nd (the encoder stop) on `gate_encoder`. Every request line is reported on `seen`.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port() as i32;
    let (seen_tx, seen_rx) = mpsc::channel::<String>();
    let (gate_stopped_tx, gate_stopped_rx) = mpsc::channel::<()>();
    let (gate_encoder_tx, gate_encoder_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        for gate in [gate_stopped_rx, gate_encoder_rx] {
            let Some(Ok(mut socket)) = listener.incoming().next() else { return };
            let mut line = String::new();
            let _ = BufReader::new(&socket).read_line(&mut line);
            let _ = seen_tx.send(line);
            let _ = gate.recv();
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let sid = plx_plex::plex::register_for_test(
        "timeline-stop-landed",
        "127.0.0.1",
        port,
        "tok",
        "timeline-client",
    );
    apply_plan(
        &mut ps,
        Plan {
            sid,
            sess: "logical-landed".into(),
            ..Default::default()
        },
        "rk-landed",
    );
    install_active_encoder("wire-landed");

    scrobble_stop(&mut ps, Some(("rk-landed".into(), 11_000, 20_000)), None);
    let first = seen_rx.recv_timeout(Duration::from_secs(5)).expect("no stopped POST");
    assert!(first.contains("state=stopped"), "first request was not stopped: {first}");
    assert!(
        !timeline_stop_landed() && !scrobble_settled(),
        "premise: the stop is announced and the worker has not finished"
    );

    gate_stopped_tx.send(()).unwrap();
    let second = seen_rx.recv_timeout(Duration::from_secs(5)).expect("no encoder stop");
    assert!(second.contains("/transcode/universal/stop"), "second request: {second}");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !timeline_stop_landed() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        timeline_stop_landed(),
        "the stopped POST was answered, so the resume point is committed"
    );
    assert!(
        !scrobble_settled(),
        "the worker is still inside the held encoder stop"
    );

    gate_encoder_tx.send(()).unwrap();
    drain_scrobble();
    assert!(scrobble_settled() && timeline_stop_landed());
    server.join().unwrap();
    plx_plex::plex::reset_servers_for_test();
    reset_session(&mut ps);
    install_active_encoder("");
    reset_player_control_for_test(&ps);
}

#[test]
fn every_concurrent_scrobble_drain_waits_for_the_same_taken_handle() {
    use std::time::Duration;

    let join = std::sync::Arc::new(ScrobbleJoin::new());
    let generation = join.reserve();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = release_rx.recv();
    });
    join.install(generation, worker);

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let first_join = join.clone();
    let first_done = done_tx.clone();
    let first = std::thread::spawn(move || {
        first_join.drain();
        let _ = first_done.send(1);
    });
    let second_join = join.clone();
    let second = std::thread::spawn(move || {
        second_join.drain();
        let _ = done_tx.send(2);
    });

    assert!(
        done_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "a drainer escaped after another thread took the JoinHandle",
    );
    release_tx.send(()).unwrap();
    let mut completed = [
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    completed.sort_unstable();
    assert_eq!(completed, [1, 2]);
    first.join().unwrap();
    second.join().unwrap();
}

#[test]
fn timeline_lease_cannot_cross_engine_teardown() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = plx_base::testlock::serial();
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
    apply_plan(&mut ps, 
        Plan {
            sid: ServerId::from_raw(0),
            url: "https://example.invalid/old.mkv".into(),
            sess: "logical-old".into(),
            pq_id: "pq-old".into(),
            pq_item_id: "pqi-old".into(),
            audio: Some(CarriedAudio::named(7, -1)),
            sub_sid: 9,
            ..Default::default()
        },
        "rk-old",
    );
    install_active_encoder("wire-old");
    let old = begin_timeline_reporting(&ps).expect("old reporter");
    let before = timeline_snapshot(&old, plx_plex::plex::TimelineState::Playing, 1_000, 2_000)
        .expect("old projection");
    assert_eq!(before.rating_key, "rk-old");
    assert_eq!(before.session, "wire-old");
    assert_eq!((before.audio_stream_id, before.subtitle_stream_id), (7, 9));

    begin_engine_teardown(true);
    assert!(
        timeline_snapshot(&old, plx_plex::plex::TimelineState::Playing, 1_500, 2_000).is_err(),
        "an old reporter must not sample any field after its Engine is retired"
    );
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
}

/// Field report, 0.7.0 prep: an autoplayed trailer whose Original open failed was re-opened as an
/// HLS transcode, and that engine posted `timeline playing t=…/178s` every ten seconds — watch
/// state written to the viewer's account by a trailer they never chose to play. The failure path
/// had cleared the session's preview flag while the abandoned Load still held the engine, so the
/// reload that followed started a reporter. What a session may write is a property of the REQUEST
/// that produced it, and no teardown bookkeeping may turn a preview into a playback.
#[test]
fn a_session_resolved_for_a_preview_never_reports_a_timeline() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = plx_base::testlock::serial();
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
    ps.request = Some(PlaybackRequest {
        sid: ServerId::from_raw(0),
        rk: "trailer".into(),
        part: "/library/parts/1/file.mp4".into(),
        vcodec: "h264".into(),
        acodec: "aac".into(),
        title: "Trailer".into(),
        ctx: plx_data::metadata::TRAILER_CONTEXT.into(),
        preview: true,
        live: None,
        version: None,
        show_rk: String::new(),
        adopted_play_queue: None,
    });
    apply_plan(
        &mut ps,
        Plan {
            sid: ServerId::from_raw(0),
            url: "https://example.invalid/trailer.mp4".into(),
            sess: "logical-trailer".into(),
            ..Default::default()
        },
        "trailer",
    );
    assert!(is_preview(&ps));
    assert!(preview_request(&ps));
    assert!(begin_timeline_reporting(&ps).is_none(), "a preview has no timeline");
    clear_preview(&mut ps);
    assert!(preview_request(&ps), "clearing the preview flag must not make it a playback");
    assert!(
        begin_timeline_reporting(&ps).is_none(),
        "a session resolved for a preview must never report a timeline"
    );
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
}

/// **A film pressed after a trailer is a film from the press on.** `resolved_as_preview` is fixed
/// at a landing, so a film whose resolve never lands (a refused worker spawn, a superseded
/// request) left the PREVIOUS trailer's flag standing: the failure read-out of the film was then
/// reported as a preview, with the preview's origin, fingerprint and flags. The request itself
/// retires the flag.
#[test]
fn a_film_request_retires_the_previous_trailers_preview_mark() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    resolve_as_preview_for_test(&mut ps);
    assert!(preview_request(&ps), "the trailer's session is marked");

    assert!(request_play(
        &mut ps, &mut meta, plx_os::devcaps::caps(), ServerId::from_raw(0), "film", "/library/parts/2/file.mkv", "h264", "aac", "Film", "", None, "",
    ));
    assert!(!preview_request(&ps), "a film request is not a preview, whatever the last landing was");

    cancel_play(&mut ps);
    let _ = wait_resolve_workers_for_test(std::time::Duration::from_secs(10));
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
}

/// The record a stop leaves for the app: position from the final report, parentage and the
/// "was it watched when the play began" from the item's play-queue row (fetched at play start), and
/// `was_watched = true` when no row can be found (an unknown must never fan a scrobble out). With no
/// client the POST cannot be taken, and the record still arrives, as not taken.
#[test]
fn a_stop_leaves_a_record_with_the_queue_rows_parentage_and_prior_watched_state() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let _ = take_landed_stops();
    ps.queue = vec![plx_plex::plex::QueueRow {
        item_id: 11, rk: "7".into(), show_rk: "S".into(), season: 2, watched: false, ..Default::default()
    }];
    ps.pq_item_id = "11".into();
    scrobble_stop(&mut ps, Some(("7".into(), 30_000, 60_000)), None);
    drain_scrobble();
    ps.pq_item_id = "99".into();
    scrobble_stop(&mut ps, Some(("8".into(), 1_000, 60_000)), None);
    drain_scrobble();
    let stops = take_landed_stops();
    assert_eq!(stops.len(), 2, "both stops arrive, oldest first");
    let first = &stops[0];
    assert_eq!(first.rk.as_str(), "7");
    assert_eq!((first.pos_ms, first.dur_ms, first.ok, first.was_watched), (30_000, 60_000, false, false));
    assert!(stops[1].was_watched, "no queue row for the item: read as watched, never fanned out");
    assert!(!stops_owed());
    reset_player_control_for_test(&ps);
}

/// A loopback PMS that answers every request with an empty 200 and keeps each request line, in the
/// order they arrived: what a stop's worker sent, as the server saw it.
struct RecordingServer {
    port: i32,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl RecordingServer {
    fn start() -> Self {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().unwrap().port() as i32;
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let done = Arc::new(AtomicBool::new(false));
        let thread = {
            let (seen, done) = (seen.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            let _ = socket.set_nonblocking(false);
                            let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut line = String::new();
                            let _ = BufReader::new(&socket).read_line(&mut line);
                            seen.lock().unwrap().push(line);
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            })
        };
        Self { port, seen, done, thread }
    }

    /// Every request line so far.
    fn lines(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn stop(self) {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        self.thread.join().unwrap();
    }
}

/// **A stop that finished the item marks it watched, after its `stopped` report.** A server only
/// marks an item played itself when the stop lands past its own threshold (PMS's is about 90 %),
/// and long credits start before that, so Up Next and Skip on a `final` credits marker set
/// [`PlaybackSession::finished`] and a stop BELOW the threshold scrobbles the item once the
/// `stopped` POST is in. The record the app learns the stop from then reads as the end of the
/// item, before its read-back says the server's. The flag is taken by the stop that reads it: the
/// next stop, which the viewer did not finish, posts `stopped` alone.
#[test]
fn a_stop_that_finished_the_item_scrobbles_it_after_the_stopped_report() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let _ = take_landed_stops();

    // Every request line a stop's worker sends, in order. The server answers each with an empty 200.
    let server = RecordingServer::start();
    let sid = plx_plex::plex::register_for_test("finished-stop", "127.0.0.1", server.port, "tok", "finished-client");
    apply_plan(
        &mut ps,
        Plan {
            sid,
            sess: "logical-finished".into(),
            ..Default::default()
        },
        "7",
    );

    // The viewer left item 7 for the next episode at 30 s of 60 s.
    ps.finished = true;
    scrobble_stop(&mut ps, Some(("7".into(), 30_000, 60_000)), None);
    drain_scrobble();
    assert!(!ps.finished, "the stop took the flag, so it cannot mark the next item");
    {
        let lines = server.lines();
        assert_eq!(lines.len(), 2, "the stopped report and the scrobble, nothing else: {lines:?}");
        assert!(lines[0].contains("state=stopped"), "`stopped` goes first: {}", lines[0]);
        assert!(lines[1].contains("/:/scrobble?key=7"), "then the scrobble: {}", lines[1]);
    }
    let stops = take_landed_stops();
    assert_eq!(stops.len(), 1);
    assert_eq!(
        (stops[0].pos_ms, stops[0].dur_ms, stops[0].ok),
        (60_000, 60_000, true),
        "the app is told the item ended, not where the viewer stopped"
    );

    // The next stop was not a finish: `stopped` alone, and the position is the viewer's.
    scrobble_stop(&mut ps, Some(("8".into(), 30_000, 60_000)), None);
    drain_scrobble();
    {
        let lines = server.lines();
        assert_eq!(lines.len(), 3, "only the `stopped` report: {lines:?}");
        assert!(lines[2].contains("state=stopped"), "{}", lines[2]);
    }
    let stops = take_landed_stops();
    assert_eq!((stops[0].pos_ms, stops[0].dur_ms), (30_000, 60_000));

    server.stop();
    plx_plex::plex::reset_servers_for_test();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
}

/// **A stop past the server's own threshold is not scrobbled a second time.** Up Next only appears
/// at the final credits marker, and the end of the stream and the countdown's expiry reach it too,
/// so a stop with `finished` set often lands past ~90 %: the server has already counted the view
/// from that report, and `/:/scrobble` would add one more (`docs/pms-api.md` §6, "Measured live
/// 2026-10-10"). Such a stop posts `stopped` alone, tells the app where the viewer stopped, and
/// still takes the flag.
#[test]
fn a_finishing_stop_past_the_servers_threshold_posts_stopped_alone() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let _ = take_landed_stops();

    let server = RecordingServer::start();
    let sid = plx_plex::plex::register_for_test("finished-late", "127.0.0.1", server.port, "tok", "finished-late-client");
    apply_plan(
        &mut ps,
        Plan {
            sid,
            sess: "logical-finished-late".into(),
            ..Default::default()
        },
        "7",
    );

    // 59 s of 60 s is past 90 %: the server marks item 7 played from this stop itself.
    ps.finished = true;
    scrobble_stop(&mut ps, Some(("7".into(), 59_000, 60_000)), None);
    drain_scrobble();
    assert!(!ps.finished, "the stop took the flag even though it did not scrobble");
    {
        let lines = server.lines();
        assert_eq!(lines.len(), 1, "only the `stopped` report, no second view: {lines:?}");
        assert!(lines[0].contains("state=stopped"), "{}", lines[0]);
    }
    let stops = take_landed_stops();
    assert_eq!(stops.len(), 1);
    assert_eq!(
        (stops[0].pos_ms, stops[0].dur_ms, stops[0].ok),
        (59_000, 60_000, true),
        "the record keeps the viewer's position; the server's own threshold made it watched"
    );

    server.stop();
    plx_plex::plex::reset_servers_for_test();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
}

/// A `finished` flag no stop took (Up Next with nothing playing to stop) must not mark the item
/// the next request starts: every playback request clears it.
#[test]
fn a_playback_request_clears_a_finished_flag_no_stop_took() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    ps.finished = true;

    assert!(request_play(
        &mut ps, &mut meta, plx_os::devcaps::caps(), ServerId::from_raw(0), "film", "/library/parts/2/file.mkv", "h264", "aac", "Film", "", None, "",
    ));
    assert!(!ps.finished, "the request retired the flag");

    cancel_play(&mut ps);
    let _ = wait_resolve_workers_for_test(std::time::Duration::from_secs(10));
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
}

/// **A stop never outlives the identity it was made under.** A `stopped` POST stalled on a slow
/// server can land after a profile switch; its record would then patch, read back and fan out on the
/// NEW profile. `retire_pending_stops` (called where every store is reset) drops both the record
/// already in the mailbox and the one a worker posts afterwards, and leaves nothing owed.
#[test]
fn a_stop_posted_after_the_identity_changed_is_dropped() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    let _ = take_landed_stops();
    let rec = |rk: &str| plx_data::viewstate::StopRecord {
        sid: ServerId::from_raw(0), rk: rk.into(),
        pos_ms: 30_000, dur_ms: 60_000, ok: false, was_watched: false,
    };
    let mut landed_before = PendingStop::new(rec("1"));
    let mut stalled = PendingStop::new(rec("2"));
    landed_before.post(true);
    assert!(stops_owed());

    retire_pending_stops();
    assert!(take_landed_stops().is_empty(), "the posted record was emptied with the mailbox");
    stalled.post(true); // the stalled worker's POST returns after the switch
    assert!(take_landed_stops().is_empty(), "the late record is another identity's");
    assert!(!stops_owed(), "a dropped record is no longer owed");

    let mut fresh = PendingStop::new(rec("3"));
    fresh.post(true);
    assert_eq!(take_landed_stops().len(), 1, "a stop made after the switch lands as ever");
    reset_player_control_for_test(&ps);
}

/// Test-only: stand up a playing item on a recording PMS, with `first` as the live HLS encoder.
/// Returns the PMS's request lines and the reporter's lease; the caller holds the serial guard.
fn playing_on_recording_pms(
    ps: &mut crate::route::PlaybackSession,
    first: &str,
) -> (std::sync::mpsc::Receiver<String>, TimelineLease) {
    drain_scrobble();
    reset_session(ps);
    reset_player_control_for_test(ps);
    // `max` is a ceiling (the stub gives up after ten idle seconds), not an expectation.
    let (port, rx, _server) = recording_pms(8);
    (rx, playing_on_port(ps, first, port))
}

/// The item `playing_on_recording_pms` plays, on the PMS at `port`: registered, planned, `first`
/// installed as the live HLS encoder, and a reporter lease taken.
fn playing_on_port(ps: &mut crate::route::PlaybackSession, first: &str, port: i32) -> TimelineLease {
    let sid = plx_plex::plex::register_for_test(
        "timeline-retired",
        "127.0.0.1",
        port,
        "tok",
        "timeline-client",
    );
    apply_plan(
        ps,
        Plan {
            sid,
            url: "https://example.invalid/auto.m3u8".into(),
            sess: "logical-1236".into(),
            pq_id: "pq-1236".into(),
            pq_item_id: "pqi-1236".into(),
            ..Default::default()
        },
        "rk-1236",
    );
    install_active_hls(first, "http://fixture.invalid/first.m3u8", crate::abr::Rung::P720);
    begin_timeline_reporting(ps).expect("timeline lease")
}

/// What the stop worker leaves in `PlayerControl` once it is done: the last reported id.
fn reported_timeline_left_behind() -> Option<ReportedTimeline> {
    PLAYER_CONTROL.lock().unwrap_or_else(|e| e.into_inner()).reported_timeline.clone()
}

/// Test-only: commit `id` as the live HLS encoder through the door an automatic quality switch
/// uses, so the route epoch moves the way it does in production.
fn commit_hls_encoder(id: &str) {
    replace_active_hls_for(
        &worker_ticket(),
        id,
        "http://fixture.invalid/next.m3u8",
        crate::abr::Rung::P1080,
        None,
    )
    .expect("the ABR commit is current");
}

/// Every request line the PMS gets until it has been quiet for 300 ms, oldest first. The caller
/// compares the whole list, so a missing report and an extra one both read as a wrong sequence.
fn requests_until_quiet(rx: &std::sync::mpsc::Receiver<String>) -> Vec<String> {
    use std::time::Duration;
    let mut lines = vec![rx.recv_timeout(Duration::from_secs(5)).expect("no request reached the PMS")];
    while let Ok(line) = rx.recv_timeout(Duration::from_millis(300)) {
        lines.push(line);
    }
    lines
}

#[test]
fn a_termination_on_the_answer_ends_the_reporter_and_keeps_the_server_s_reason() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let (port, rx, _server) = recording_pms_answering(
        8,
        r#"{"MediaContainer":{"size":0,"terminationCode":2006,"terminationText":"stopped by the admin"}}"#,
    );
    let lease = playing_on_port(&mut ps, "logical-stop-abr-1", port);
    assert!(
        !report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000),
        "the reporter ends here, so no more `playing` reaches the server"
    );
    let lines = requests_until_quiet(&rx);
    let shape = crate::player::error_for_test(&ps);
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();
    assert_eq!(lines.len(), 2, "the report, then the stop that clears the row: {lines:#?}");
    assert!(lines[0].contains("state=playing"), "{}", lines[0]);
    assert!(lines[1].contains("state=stopped") && lines[1].contains("continuing=1"), "{}", lines[1]);
    assert_eq!(shape.kind, crate::player::FailureKind::ServerStopped);
    assert_eq!(shape.detail, "stopped by the admin");
}

#[test]
fn server_stop_is_visible_while_dashboard_cleanup_waits_and_retires_the_row_once() {
    use std::time::Duration;

    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    crate::player::SHARED.reset_session();
    let (port, rx, release, _server) = held_pms_answering(
        2,
        r#"{"MediaContainer":{"terminationCode":2006,"terminationText":"stopped by the admin"}}"#,
    );
    let lease = playing_on_port(&mut ps, "logical-1236-abr-1", port);
    let reporter = std::thread::spawn(move || {
        report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000)
    });
    let first = rx.recv_timeout(Duration::from_secs(5)).expect("playing(A)");
    let parked = rx.recv_timeout(Duration::from_secs(5)).expect("continuing stop(A)");
    let shape = crate::player::error_for_test(&ps);
    commit_hls_encoder("logical-1236-abr-2");

    release.send(()).unwrap();
    assert!(!reporter.join().unwrap());
    let replacement = begin_timeline_reporting(&ps).expect("replacement reporter lease");
    let replacement_sent = report_timeline(&replacement, plx_plex::plex::TimelineState::Playing, 20_000, 60_000);
    begin_engine_teardown(false);
    scrobble_stop(&mut ps, Some(("rk-1236".into(), 10_000, 60_000)), None);
    drain_scrobble();
    let remaining = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();

    assert!(first.contains("state=playing"));
    assert!(parked.contains("state=stopped") && parked.contains("continuing=1"));
    assert_eq!(shape.kind, crate::player::FailureKind::ServerStopped);
    assert_eq!(shape.detail, "stopped by the admin");
    assert!(!replacement_sent, "the replacement reporter must send no playing report");
    assert_eq!(remaining.len(), 3, "the final stopped, the encoder stop and the logical close: {remaining:#?}");
    assert!(remaining[0].contains("state=stopped") && !remaining[0].contains("continuing=1"));
    assert!(remaining[0].contains("X-Plex-Session-Identifier=logical-1236-abr-2"));
    assert!(remaining[1].contains("/transcode/universal/stop"));
}

/// Issue #1702: an in-flight `/:/timeline` POST for an encoder the client has already replaced
/// (ABR commit or transcode reload) can be answered by PMS with `terminationCode: 2005`
/// ("Client stopped playback") because the client's own stop raced ahead of the answer. A stop
/// returned for a locally retired route must not fail the replacement route.
#[test]
fn a_retired_session_termination_in_flight_does_not_stop_the_replacement_route() {
    use std::time::Duration;

    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    crate::player::SHARED.reset_session();
    let (port, rx, release, _server) = held_pms_answering(
        1,
        r#"{"MediaContainer":{"size":0,"terminationCode":2005,"terminationText":"Client stopped playback"}}"#,
    );
    let lease = playing_on_port(&mut ps, "logical-1702-abr-1", port);
    let reporter = std::thread::spawn(move || {
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000)
    });
    let first = rx.recv_timeout(Duration::from_secs(5)).expect("playing(abr-1)");
    commit_hls_encoder("logical-1702-abr-2");

    release.send(()).unwrap();
    let first_outcome = reporter.join().unwrap();
    let stop_applied_after_first = crate::player::server_stop_applies(&ps);
    let shape_after_first = crate::player::error_for_test(&ps);
    let encoder_after_first = active_encoder();

    let next_outcome =
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000);
    let remaining = requests_until_quiet(&rx);
    let stop_applied_after_second = crate::player::server_stop_applies(&ps);
    let encoder_after_second = active_encoder();
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();

    assert!(
        first.contains("state=playing")
            && first.contains("X-Plex-Session-Identifier=logical-1702-abr-1"),
        "first request must target abr-1: {first}"
    );
    assert_eq!(
        first_outcome,
        TimelineReportOutcome::Sent,
        "a stale 2005 for retired abr-1 must keep the active lease alive"
    );
    assert!(!stop_applied_after_first, "stale 2005 must not apply a server stop");
    assert_ne!(
        shape_after_first.kind,
        crate::player::FailureKind::ServerStopped,
        "stale 2005 must not fail playback as ServerStopped: {:?}",
        shape_after_first
    );
    assert_eq!(encoder_after_first, "logical-1702-abr-2");
    assert_eq!(next_outcome, TimelineReportOutcome::Sent);
    assert!(!stop_applied_after_second);
    assert_eq!(encoder_after_second, "logical-1702-abr-2");
    assert_eq!(
        remaining.len(),
        2,
        "next report must send stopped(abr-1, continuing=1) then playing(abr-2): {remaining:#?}"
    );
    assert!(
        remaining[0].contains("state=stopped")
            && remaining[0].contains("continuing=1")
            && remaining[0].contains("X-Plex-Session-Identifier=logical-1702-abr-1")
            && remaining[0].contains("time=20000"),
        "retired session must still be retired with continuing=1: {}",
        remaining[0]
    );
    assert!(
        remaining[1].contains("state=playing")
            && !remaining[1].contains("continuing")
            && remaining[1].contains("X-Plex-Session-Identifier=logical-1702-abr-2"),
        "replacement route must resume timeline reporting: {}",
        remaining[1]
    );
}

/// Issue #1702 reload variant: when a transcode seek/reload replaces both the active encoder and
/// the Engine lease (`begin_engine_teardown(true)`) while the old lease's POST is in flight, a
/// `2005` termination on that POST retires the old reporter without failing the replacement route,
/// and the replacement reporter still retires `abr-1` with `continuing=1` before `playing(abr-2)`.
#[test]
fn a_retired_session_termination_during_reload_exits_old_reporter_without_stopping_replacement() {
    use std::time::Duration;

    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    crate::player::SHARED.reset_session();
    let (port, rx, release, _server) = held_pms_answering(
        1,
        r#"{"MediaContainer":{"size":0,"terminationCode":2005,"terminationText":"Client stopped playback"}}"#,
    );
    let old_lease = playing_on_port(&mut ps, "logical-1702-abr-1", port);
    let old_reporter = std::thread::spawn(move || {
        report_timeline_detailed(&old_lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000)
    });
    let first = rx.recv_timeout(Duration::from_secs(5)).expect("playing(abr-1)");
    commit_hls_encoder("logical-1702-abr-2");
    begin_engine_teardown(true);

    release.send(()).unwrap();
    let old_outcome = old_reporter.join().unwrap();
    let stop_applied = crate::player::server_stop_applies(&ps);
    let shape = crate::player::error_for_test(&ps);
    let encoder = active_encoder();

    let new_lease = begin_timeline_reporting(&ps).expect("replacement reporter lease");
    let new_outcome =
        report_timeline_detailed(&new_lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000);
    let remaining = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();

    assert!(first.contains("state=playing") && first.contains("logical-1702-abr-1"));
    assert_eq!(
        old_outcome,
        TimelineReportOutcome::Retired,
        "old lease ended at teardown, so its reporter exits after ignoring the stale stop"
    );
    assert!(!stop_applied, "stale 2005 on old lease must not fail the replacement");
    assert_ne!(shape.kind, crate::player::FailureKind::ServerStopped);
    assert_eq!(encoder, "logical-1702-abr-2");
    assert_eq!(new_outcome, TimelineReportOutcome::Sent);
    assert_eq!(remaining.len(), 2, "stopped(abr-1, continuing=1) then playing(abr-2): {remaining:#?}");
    assert!(
        remaining[0].contains("state=stopped")
            && remaining[0].contains("continuing=1")
            && remaining[0].contains("X-Plex-Session-Identifier=logical-1702-abr-1"),
        "{}",
        remaining[0]
    );
    assert!(
        remaining[1].contains("state=playing")
            && !remaining[1].contains("continuing")
            && remaining[1].contains("X-Plex-Session-Identifier=logical-1702-abr-2"),
        "{}",
        remaining[1]
    );
}

/// Positive control: a `2006` server-admin stop returned while the same route/session is still
/// current (even if an un-committed claim entered `Applying` in flight) still ends playback.
#[test]
fn an_admin_termination_while_the_same_route_is_still_current_still_ends_playback() {
    use std::time::Duration;

    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    crate::player::SHARED.reset_session();
    let (port, rx, release, _server) = held_pms_answering(
        1,
        r#"{"MediaContainer":{"size":0,"terminationCode":2006,"terminationText":"stopped by the admin"}}"#,
    );
    let lease = playing_on_port(&mut ps, "logical-1702-admin-1", port);
    let reporter = std::thread::spawn(move || {
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000)
    });
    let first = rx.recv_timeout(Duration::from_secs(5)).expect("playing(admin-1)");
    force_applying_for_test(99);

    release.send(()).unwrap();
    let outcome = reporter.join().unwrap();
    let lines = requests_until_quiet(&rx);
    let stop_applied = crate::player::server_stop_applies(&ps);
    let shape = crate::player::error_for_test(&ps);
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();

    assert!(first.contains("state=playing"));
    assert_eq!(outcome, TimelineReportOutcome::Retired);
    assert!(stop_applied);
    assert_eq!(shape.kind, crate::player::FailureKind::ServerStopped);
    assert_eq!(shape.detail, "stopped by the admin");
    assert_eq!(lines.len(), 1, "retired continuing=1 stopped must be sent: {lines:#?}");
    assert!(
        lines[0].contains("state=stopped")
            && lines[0].contains("continuing=1")
            && lines[0].contains("X-Plex-Session-Identifier=logical-1702-admin-1"),
        "{}",
        lines[0]
    );
}

fn leave_recording_pms_case(ps: &mut crate::route::PlaybackSession) {
    plx_plex::plex::reset_servers_for_test();
    reset_session(ps);
    install_active_encoder("");
    reset_player_control_for_test(ps);
}

/// Issue #1236: an automatic quality switch replaces the PMS encoder, and every id that ever
/// reported `playing` kept a "playing" dashboard row for minutes after its last report (one
/// playback showed up as 13). The periodic report moves to the new id; the old one must be told
/// it stopped, as Plex's own TV client does before it restarts a stream: `state=stopped` with
/// `continuing=1`, at the position the playback has reached, BEFORE the new id's first report.
#[test]
fn a_retired_encoder_that_reported_gets_a_continuing_stopped_before_the_next_report() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    commit_hls_encoder("logical-1236-abr-2");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 3, "playing(A), stopped(A), playing(B) expected: {lines:#?}");
    assert!(
        lines[0].contains("state=playing")
            && lines[0].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "the first report is A's playing: {}",
        lines[0]
    );
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("continuing=1")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1")
            && lines[1].contains("ratingKey=rk-1236")
            && lines[1].contains("time=20000")
            && lines[1].contains("playQueueID=pq-1236"),
        "before B reports, A is told it stopped, continuing, at the new position: {}",
        lines[1]
    );
    assert!(
        lines[2].contains("state=playing")
            && !lines[2].contains("continuing")
            && lines[2].contains("X-Plex-Session-Identifier=logical-1236-abr-2"),
        "B's report follows, as an ordinary playing: {}",
        lines[2]
    );
}

/// The whole decision, pure: the previous report's id against the id about to go out.
#[test]
fn only_an_id_that_reported_and_was_left_behind_is_retired() {
    // first report: nothing was reported, so nothing is retired
    assert_eq!(retired_report_session(None, "a"), None);
    // the same id again: still the reporting identity
    assert_eq!(retired_report_session(Some("a"), "a"), None);
    // the identity moved: the id it left is the one to stop, never the new one
    assert_eq!(retired_report_session(Some("a"), "b"), Some("a"));
    // an empty id names no session on the wire, so it is never stopped
    assert_eq!(retired_report_session(Some(""), "b"), None);
    // a direct play's logical id retired by the HLS fallback's encoder, and back
    assert_eq!(retired_report_session(Some("logical"), "logical-abr-1"), Some("logical"));
    assert_eq!(retired_report_session(Some("logical-abr-1"), "logical"), Some("logical-abr-1"));
}

/// An ordinary playback sends ordinary reports: the same id every tick means no `stopped` and no
/// `continuing` anywhere, so a server that never saw the retirement sees the same requests as ever.
#[test]
fn reports_under_one_id_never_retire_anything() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Paused, 20_000, 60_000));
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 30_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 3, "one report per call: {lines:#?}");
    for line in &lines {
        assert!(
            !line.contains("state=stopped") && !line.contains("continuing"),
            "nothing was retired: {line}"
        );
        assert!(line.contains("X-Plex-Session-Identifier=logical-1236-abr-1"), "{line}");
    }
}

/// **A `stopped` is only for an id that reported.** An automatic switch can mint and commit an
/// encoder and replace it again before the next tick (and a candidate that is never committed
/// never becomes the reporting identity at all); PMS has no row for such an id, and a `stopped`
/// naming one would be a write about a session this playback never announced. Only the id the
/// periodic report last went out under is retired, once.
#[test]
fn an_encoder_that_never_reported_is_never_stopped() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    // Two commits land between ticks: the first one is never the reporting identity.
    commit_hls_encoder("logical-1236-abr-2");
    commit_hls_encoder("logical-1236-abr-3");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 3, "playing(abr-1), stopped(abr-1), playing(abr-3): {lines:#?}");
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "the stopped is the reported id's: {}",
        lines[1]
    );
    assert!(
        lines.iter().all(|l| !l.contains("logical-1236-abr-2")),
        "abr-2 never reported, it must not be named: {lines:#?}"
    );
}

/// A quality change or a transcode seek reloads the Engine, which starts a NEW reporter for the
/// same playback, after `begin_engine_teardown(true)` has retired the old one's lease. The id the
/// old reporter last reported under is the one the reload retired, so the new reporter's first
/// report must still stop it.
#[test]
fn a_reloaded_engine_still_retires_the_id_its_predecessor_reported() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, old_lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&old_lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    commit_hls_encoder("logical-1236-abr-2");
    begin_engine_teardown(true);
    assert!(
        !report_timeline(&old_lease, plx_plex::plex::TimelineState::Playing, 15_000, 60_000),
        "premise: the reload retired the old Engine's lease"
    );
    let new_lease = begin_timeline_reporting(&ps).expect("the reload's lease");
    assert!(report_timeline(&new_lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 3, "playing(abr-1), stopped(abr-1), playing(abr-2): {lines:#?}");
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("continuing=1")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "the reload's first report retires its predecessor's id: {}",
        lines[1]
    );
}

#[test]
fn a_different_item_inherits_no_reported_id() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    // The next item starts without a stop in between (the projection is republished for it).
    let sid = cur_sid(&ps);
    apply_plan(
        &mut ps,
        Plan { sid, url: "https://example.invalid/next.m3u8".into(), sess: "logical-next".into(), ..Default::default() },
        "rk-next",
    );
    install_active_hls("logical-next-abr-1", "http://fixture.invalid/n.m3u8", crate::abr::Rung::P720);
    let next = begin_timeline_reporting(&ps).expect("the next item's lease");
    assert!(report_timeline(&next, plx_plex::plex::TimelineState::Playing, 5_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 2, "playing(first), playing(next): {lines:#?}");
    assert!(
        lines[1].contains("ratingKey=rk-next") && !lines[1].contains("state=stopped"),
        "a different item's first report stops nothing: {}",
        lines[1]
    );
}

/// The final teardown: when the encoder changed after the last periodic report, the last reported
/// id must still be told `stopped` (before the final one, which commits the resume point), and the
/// encoder stop follows as ever. With the id unchanged there is nothing extra to send.
#[test]
fn the_final_stop_also_retires_the_last_reported_id_when_it_moved_on() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    commit_hls_encoder("logical-1236-abr-2");

    scrobble_stop(&mut ps, Some(("rk-1236".into(), 30_000, 60_000)), None);
    drain_scrobble();

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(
        lines.len(),
        5,
        "playing(abr-1), stopped(abr-1), stopped(abr-2), encoder stop, the logical close: {lines:#?}"
    );
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("continuing=1")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1")
            && lines[1].contains("time=30000"),
        "the reported id is retired first: {}",
        lines[1]
    );
    assert!(
        lines[2].contains("state=stopped")
            && !lines[2].contains("continuing")
            && lines[2].contains("X-Plex-Session-Identifier=logical-1236-abr-2"),
        "then the final stopped, an ordinary one: {}",
        lines[2]
    );
    assert!(lines[3].contains("/transcode/universal/stop"), "{}", lines[3]);
}

#[test]
fn the_final_stop_under_the_reported_id_sends_no_extra_stopped() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    scrobble_stop(&mut ps, Some(("rk-1236".into(), 30_000, 60_000)), None);
    drain_scrobble();

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 4, "playing, the final stopped, the encoder stop, the logical close: {lines:#?}");
    assert!(
        lines[1].contains("state=stopped")
            && !lines[1].contains("continuing")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "{}",
        lines[1]
    );
}

/// The order a real stop runs in (`player::engine::teardown`): the route's teardown retires the
/// Engine and the reporter's projection FIRST, and only then, after the media threads are joined,
/// does `scrobble_stop` build the stop worker. The id the reporter last used has to survive the
/// first to reach the second, or the final stop never names it.
#[test]
fn the_final_stop_retires_the_last_reported_id_after_the_engine_teardown_ran_first() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    commit_hls_encoder("logical-1236-abr-2");

    begin_engine_teardown(false);
    scrobble_stop(&mut ps, Some(("rk-1236".into(), 30_000, 60_000)), None);
    drain_scrobble();

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(
        lines.len(),
        5,
        "playing(abr-1), stopped(abr-1), stopped(abr-2), encoder stop, the logical close: {lines:#?}"
    );
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("continuing=1")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "the reported id is retired first: {}",
        lines[1]
    );
}

/// A failed Engine (like a failed start or a failed Original trial) clears the timeline
/// projection, and the Engine that follows it (Try Again, or a rollback's rebase onto a new
/// encoder) reports from a fresh one. The id the playback had been reporting under must survive
/// that. `fail_current_engine` is the real edge; the same item is then played again.
#[test]
fn a_cleared_projection_does_not_forget_the_id_the_playback_reported_under() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));

    fail_current_engine();
    assert!(
        PLAYER_CONTROL.lock().unwrap_or_else(|e| e.into_inner()).timeline.is_none(),
        "premise: the failure cleared the projection"
    );
    let sid = cur_sid(&ps);
    apply_plan(
        &mut ps,
        Plan {
            sid,
            url: "https://example.invalid/auto.m3u8".into(),
            sess: "logical-1236".into(),
            pq_id: "pq-1236".into(),
            pq_item_id: "pqi-1236".into(),
            ..Default::default()
        },
        "rk-1236",
    );
    install_active_hls("logical-1236-abr-2", "http://fixture.invalid/second.m3u8", crate::abr::Rung::P1080);
    let rebuilt = begin_timeline_reporting(&ps).expect("the rebuilt Engine's lease");
    assert!(report_timeline(&rebuilt, plx_plex::plex::TimelineState::Playing, 20_000, 60_000));

    let lines = requests_until_quiet(&rx);
    leave_recording_pms_case(&mut ps);
    assert_eq!(lines.len(), 3, "playing(abr-1), stopped(abr-1), playing(abr-2): {lines:#?}");
    assert!(
        lines[1].contains("state=stopped")
            && lines[1].contains("continuing=1")
            && lines[1].contains("X-Plex-Session-Identifier=logical-1236-abr-1"),
        "the rebuilt reporter retires the id the cleared projection had reported: {}",
        lines[1]
    );
}

/// **The stop worker takes the reported id AFTER the reporter's last POST, not before.** On a real
/// stop `begin_engine_teardown` bumps the epoch, `engine::teardown` only signals the reporter and
/// hands its handle to `scrobble_stop` unjoined, and the worker joins it. A tick already past its
/// epoch check is not stopped by the bump: it finishes its POSTs and records its id. The encoder
/// moved A to B and the viewer pressed BACK while tick N was sending `stopped(A)` + `playing(B)`:
/// a take on the main thread, before that join, saw A and sent `stopped(A)` a second time, then
/// left B behind for the next playback of the item to retire.
#[test]
fn a_tick_in_flight_at_the_stop_is_not_retired_twice_and_leaves_no_record() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    // Request 1 is `playing(A)`; request 2 is the tick's `stopped(A)`, which the stub parks.
    let (port, rx, release, _server) = held_pms(2);
    let lease = playing_on_port(&mut ps, "logical-1236-abr-1", port);
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    commit_hls_encoder("logical-1236-abr-2");

    let reporter = std::thread::spawn(move || {
        assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000));
    });
    let first = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("playing(A)");
    let parked = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the tick's stopped(A)");
    assert!(first.contains("state=playing"), "{first}");
    assert!(
        parked.contains("state=stopped") && parked.contains("logical-1236-abr-1"),
        "premise: the tick is parked mid-POST, holding the effect lane: {parked}"
    );

    // The stop, in the order `engine::teardown` runs it, with the tick's thread as the reporter.
    begin_engine_teardown(false);
    scrobble_stop(&mut ps, Some(("rk-1236".into(), 30_000, 60_000)), Some(reporter));
    release.send(()).unwrap();
    drain_scrobble();

    let mut lines = vec![first, parked];
    lines.extend(requests_until_quiet(&rx));
    let left = reported_timeline_left_behind();
    leave_recording_pms_case(&mut ps);
    let retired_a = lines
        .iter()
        .filter(|l| l.contains("state=stopped") && l.contains("continuing=1"))
        .count();
    assert_eq!(
        retired_a, 1,
        "A is retired exactly once, by the tick that moved off it: {lines:#?}"
    );
    assert_eq!(
        lines.len(),
        6,
        "playing(A), stopped(A), playing(B), the final stopped(B), the encoder stop, the logical close: {lines:#?}"
    );
    assert!(
        lines[3].contains("state=stopped")
            && !lines[3].contains("continuing")
            && lines[3].contains("X-Plex-Session-Identifier=logical-1236-abr-2"),
        "the final stopped goes out under B: {}",
        lines[3]
    );
    assert_eq!(left, None, "the stop worker consumed the record the late tick wrote");
}

/// A reporter cut loose by a reload (its handle dropped) can still have a tick in flight when the
/// Engine-less stop runs with nothing to post. That stop has no worker to take the record, so it
/// must not leave one behind, and must not wait on the tick either: it hands the take to a worker.
#[test]
fn a_stop_with_nothing_to_post_still_leaves_no_record_behind_a_tick_in_flight() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    reset_session(&mut ps);
    reset_player_control_for_test(&ps);
    let (port, rx, release, _server) = held_pms(2);
    let lease = playing_on_port(&mut ps, "logical-1236-abr-1", port);
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    commit_hls_encoder("logical-1236-abr-2");

    let tick = std::thread::spawn(move || {
        report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 20_000, 60_000)
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).expect("playing(A)");
    rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the tick's stopped(A), parked");

    // The reload cut the reporter loose; the new start failed and Back is pressed with no encoder.
    begin_engine_teardown(true);
    install_active_encoder("");
    scrobble_stop(&mut ps, None, None);
    release.send(()).unwrap();
    assert!(tick.join().expect("the tick returns"), "the tick completed its POSTs");
    drain_scrobble();

    let left = reported_timeline_left_behind();
    leave_recording_pms_case(&mut ps);
    assert_eq!(left, None, "no worker, or a worker that ran before the tick's note, leaves it");
}

/// With no reporter alive the stop has nothing to wait for and spawns no worker, but the record a
/// reporter left must still go with the playback it belonged to.
#[test]
fn a_stop_that_spawns_no_worker_still_consumes_the_record() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (_rx, lease) = playing_on_recording_pms(&mut ps, "logical-1236-abr-1");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 10_000, 60_000));
    assert!(reported_timeline_left_behind().is_some(), "premise: the report was recorded");

    install_active_encoder("");
    begin_engine_teardown(false);
    scrobble_stop(&mut ps, None, None);
    drain_scrobble();

    let left = reported_timeline_left_behind();
    leave_recording_pms_case(&mut ps);
    assert_eq!(left, None);
}

// The official client's Live TV sequence (`docs/pms-api.md` §10), as a loopback server answers it.
// The tune's body nests the session the way the server log names its levels; it was not captured.
const LIVE_TUNED: &[u8] = br#"{"MediaContainer":{"size":1,"MediaSubscription":[{"id":112,
    "MediaGrabOperation":[{"Metadata":{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2",
    "ratingKey":"355108","type":"episode"}}]}]}}"#;
const LIVE_DECIDED: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"h264","audioCodec":"aac",
    "Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000",
    "decision":"directplay"}]}]}]}}"#;
const LIVE_TRANSCODED: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{
    "decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":"aac"}]
    }]}]}]}}"#;

/// A loopback PMS for the live sequence: answers the tune and the decision with their shapes and
/// everything else with an empty container, handing each request line down the channel.
fn live_pms(decision_refused: bool) -> (i32, std::sync::mpsc::Receiver<String>) {
    live_pms_with_codecs(decision_refused, "h264", "aac")
}

fn live_pms_with_codecs(decision_refused: bool, video: &str, audio: &str)
    -> (i32, std::sync::mpsc::Receiver<String>) {
    let live_decided = String::from_utf8_lossy(LIVE_DECIDED)
        .replace("\"h264\"", &format!("\"{video}\""))
        .replace("\"aac\"", &format!("\"{audio}\""));
    live_pms_custom(decision_refused, live_decided, Some(LIVE_TRANSCODED))
}

fn assert_live_conversion(video: &str, audio: &str, no_video_copy: bool) {
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let (port, rx) = live_pms_with_codecs(false, video, audio);
    let sid = plx_plex::plex::register_for_test("live-codecs", "127.0.0.1", port, "tok", "cid");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    let mut caps = (*env.caps).clone();
    caps.hevc = true;
    caps.audio = "aac,ac3,eac3".into();
    env.caps = std::sync::Arc::new(caps);
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    assert!(!plan.source_decodable, "the HLS reader must accept both source codecs");
    assert!(plan.url.contains("/start.m3u8?"), "{}", plan.url);
    assert_eq!(plan.tsession, plan.sess);
    assert!(!plan.tsession.is_empty());
    assert_eq!(plan.contract.no_video_copy, no_video_copy);
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", "aac"));
    let requests: Vec<_> = (0..3).map(|_| rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()).collect();
    let conversion = &requests[2];
    assert_eq!(query_param(conversion, "path"), Some("%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2"));
    assert_eq!(query_param(conversion, "directPlay"), Some("0"));
    assert_eq!(query_param(conversion, "directStream"), Some("0"));
    assert_eq!(query_param(conversion, "directStreamAudio"), Some("0"));
    let profile = query_param(conversion, "X-Plex-Client-Profile-Extra").unwrap();
    assert!(profile.contains("videoCodec%3Dh264%26audioCodec%3Daac"), "{profile}");
}

#[test]
fn live_h264_ac3_converts_to_the_readers_aac_output() {
    assert_live_conversion("h264", "ac3", false);
}

#[test]
fn live_hevc_aac_refuses_video_copy_even_when_the_tv_decodes_hevc() {
    assert_live_conversion("hevc", "aac", true);
}

#[test]
fn live_mpeg2_converts_to_h264_aac() {
    assert_live_conversion("mpeg2video", "ac3", true);
}

#[test]
fn a_live_decision_that_names_no_codecs_converts_instead_of_assuming_h264_aac() {
    assert_live_conversion("", "", true);
}

#[test]
fn a_live_switch_waits_for_the_abandoned_tune_to_free_its_tuner() {
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    let (wire_tx, wire_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let stopped = Arc::new(AtomicBool::new(false));
        let mut release = Some(release_rx);
        let mut first_tune = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while done_rx.try_recv().is_err() && std::time::Instant::now() < deadline {
            let Ok((mut socket, _)) = plx_base::testnet::accept(&listener) else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            let line = drain_http(&mut socket);
            wire_tx.send(line.clone()).unwrap();
            if line.starts_with("POST /livetv/") && line.contains("/channels/A/tune?") {
                let release = release.take().unwrap();
                first_tune = Some(std::thread::spawn(move || {
                    release.recv_timeout(Duration::from_secs(10)).unwrap();
                    write_json(&mut socket, LIVE_TUNED);
                }));
            } else if line.starts_with("POST /livetv/") {
                if stopped.load(Ordering::SeqCst) { write_json(&mut socket, LIVE_TUNED); }
                else { write_status(&mut socket, 503); }
            } else {
                if line.starts_with("POST /:/timeline?") && query_param(&line, "state") == Some("stopped") {
                    stopped.store(true, Ordering::SeqCst);
                }
                write_json(&mut socket, if line.starts_with("GET /video/:/transcode/universal/decision?") {
                    LIVE_DECIDED
                } else { EMPTY_MC });
            }
        }
        if let Some(first_tune) = first_tune { first_tune.join().unwrap(); }
    });
    let sid = plx_plex::plex::register_for_test("live-switch", "127.0.0.1", port, "tok", "cid");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7", "A", "A"));
    let first = wire_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(first.contains("/channels/A/tune?"), "{first}");
    cancel_play(&mut ps);
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7", "B", "B"));
    let mut requests = vec![first];
    if let Ok(early) = wire_rx.recv_timeout(Duration::from_millis(200)) { requests.push(early); }
    release_tx.send(()).unwrap();
    let finished = wait_resolve_workers_for_test(Duration::from_secs(10));
    let landing = take_landing_for_test();
    cancel_play(&mut ps);
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    done_tx.send(()).unwrap();
    server.join().unwrap();
    requests.extend(wire_rx.try_iter());
    assert!(finished, "the resolves and their retirement must finish");
    let plan = landing.expect("B must land").plan;
    assert!(!plan.url.is_empty(), "B must tune successfully: {:?}", plan.verdict);
    let order: Vec<_> = requests.iter().filter_map(|line| {
        if line.contains("/channels/A/tune?") { Some("tune A") }
        else if line.contains("/channels/B/tune?") { Some("tune B") }
        else if line.starts_with("POST /:/timeline?") && query_param(line, "state") == Some("stopped") { Some("stopped A") }
        else { None }
    }).collect();
    assert_eq!(order, ["tune A", "stopped A", "tune B"], "{requests:?}");
}

#[test]
fn live_resolve_fence_times_out_cancels_and_waits_for_retirement() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    cancel_play(&mut ps);
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let gen = resolve_gen();
    let older = ResolveWorker::enter();
    let current = ResolveWorker::enter();
    assert!(!current.wait_for_previous(gen, Duration::ZERO), "timeout must refuse another tune");
    let retirement = ResolveWorker::enter();
    drop(older);
    assert!(!current.wait_for_previous(gen, Duration::ZERO), "retirement still holds the tuner");
    drop(retirement);
    assert!(current.wait_for_previous(gen, Duration::ZERO));
    cancel_play(&mut ps);
    assert!(!current.wait_for_previous(gen, Duration::ZERO), "a canceled worker must not tune");
}

#[test]
fn a_live_channel_tunes_then_reports_under_its_session_and_its_stop_frees_the_tuner() {
    use std::time::Duration;
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live", "127.0.0.1", port, "tok-live", "cid-live");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    let next = || rx.recv_timeout(Duration::from_secs(5)).expect("a request");

    let tune = next();
    assert!(tune.starts_with("POST /livetv/dvrs/7/channels/C101.242.ersatztv.org/tune?"), "{tune}");
    assert_eq!(
        query_param(&tune, "X-Plex-Session-Identifier"),
        Some(plan.sess.as_str()),
        "PMS refuses a tune without a session id (400), and it is the one the playback reports under"
    );
    assert_eq!(query_param(&tune, "X-Plex-Client-Identifier"), Some("cid-live"));
    let decision = next();
    assert_eq!(query_param(&decision, "path"), Some("%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2"));
    assert_eq!(query_param(&decision, "directPlay"), Some("1"));
    assert_eq!(query_param(&decision, "hasMDE"), Some("1"), "the client's own decision is what PMS calls a direct play");
    assert_eq!(query_param(&decision, "subtitles"), Some("none"));
    assert_eq!(query_param(&decision, "X-Plex-Client-Profile-Name"), Some("Generic"), "PMS 400s a profile-less decision");
    let profile = query_param(&decision, "X-Plex-Client-Profile-Extra").expect("a profile augmentation");
    assert!(profile.contains("mpegts") && !profile.contains("direct-play"),
        "an HLS target and no direct-play profile, or PMS decides a conversion: {profile}");
    assert_eq!(query_param(&decision, "session"), Some(plan.sess.as_str()), "the decision and the URL share one session");

    let live = plan.live.clone().expect("the plan names the recording");
    assert_eq!((live.key.as_str(), live.rating_key.as_str()), ("/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2", "355108"));
    assert!(plan.url.contains("/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000&"), "{}", plan.url);
    assert!(plan.url.contains("X-Plex-Token=tok-live") && plan.url.contains(&format!("X-Plex-Session-Identifier={}", plan.sess)));
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", "aac"));
    assert!(plan.tsession.is_empty() && plan.pq_id.is_empty(), "a direct play with no PlayQueue");

    apply_plan(&mut ps, plan, "");
    assert!(is_live(&ps));
    let lease = begin_timeline_reporting(&ps).expect("a live play reports without a ratingKey of its own");
    assert!(report_timeline(&lease, plx_plex::plex::TimelineState::Playing, 12_000, 12_000));
    let playing = next();
    assert!(playing.starts_with("POST /:/timeline?key=%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2&ratingKey=355108&state=playing&time=0&duration=0&playbackTime=12000"), "{playing}");

    scrobble_stop(&mut ps, None, None);
    drain_scrobble();
    let stopped = next();
    assert!(stopped.starts_with("POST /:/timeline?key=%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2"), "{stopped}");
    assert_eq!(query_param(&stopped, "state"), Some("stopped"));
    assert_eq!(query_param(&stopped, "continuing"), Some("0"));
    assert!(!is_live(&ps), "the stop retires the session");
}

#[test]
fn a_refused_live_decision_still_plays_the_session_s_own_playlist() {
    use std::time::Duration;
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(true);
    let sid = plx_plex::plex::register_for_test("route-live-400", "127.0.0.1", port, "tok-live", "cid-live");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    for _ in 0..2 {
        rx.recv_timeout(Duration::from_secs(5)).expect("the tune, then the refused decision");
    }
    assert!(plan.live.is_some(), "the recording is still the plan's to stop");
    let own = format!("/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/{}/index.m3u8?offset=-1.000000&", plan.sess);
    assert!(plan.url.contains(&own), "the consumer is named after the tune's session id: {}", plan.url);
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", "aac"));
}

/// **The blocker from the maintainer's webOS 4.5 run** (PR #993, 2026-11-15): a channel whose own
/// playlist cannot be decoded falls back to the live universal transcoder — the session the tune is
/// already recording, asked fresh at the edge — instead of ending playback. Nothing here stops that
/// session: the `transcode stopped ok=0` in his log was the app stopping an encode that never ran.
#[test]
fn a_live_channel_s_refused_own_playlist_converts_the_recording_it_opened() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live-open-failed", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    // The tune and its direct-play decision are on the wire before the open that fails; drain both so
    // the request this test reads next can only be the conversion's.
    assert!(rx.recv_timeout(Duration::from_secs(5)).expect("the tune").starts_with("POST /livetv/dvrs/7/"));
    assert!(rx.recv_timeout(Duration::from_secs(5)).expect("the decision").starts_with("GET /video/:/transcode/universal/decision?"));
    // The demuxer then failed on the cut's edge (no SPS/IDR), which is the failure this rung exists for.
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
    let mut decision = None;
    while let Ok(line) = rx.recv_timeout(Duration::from_secs(5)) {
        if line.starts_with("GET /video/:/transcode/universal/decision?") {
            decision = Some(line);
            break;
        }
    }
    let decision = decision.expect("the conversion asks the server for a decision");
    assert_eq!(query_param(&decision, "path"), Some("%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2"),
        "the source is the session the tune opened, not a library ratingKey: {decision}");
    assert_eq!(query_param(&decision, "directPlay"), Some("0"), "a conversion never copies as a direct play");
    assert!(rx.recv_timeout(Duration::from_millis(400)).is_err(),
        "the recording is the live timeline's to stop: the conversion requests nothing after its decision");
}

/// One live resolve under `mode`: the plan, and every request it put on the wire.
fn live_plan_under(mode: plx_plex::plex::session::DirectPlayMode, decision_refused: bool, video: &str, audio: &str)
    -> (Plan, Vec<String>) {
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let (port, rx) = live_pms_with_codecs(decision_refused, video, audio);
    let sid = plx_plex::plex::register_for_test("live-mode", "127.0.0.1", port, "tok", "cid");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    let mut caps = (*env.caps).clone();
    caps.hevc = true;
    caps.audio = "aac,ac3,eac3".into();
    env.caps = std::sync::Arc::new(caps);
    env.direct_play_mode = mode;
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    let mut requests = Vec::new();
    while let Ok(line) = rx.recv_timeout(std::time::Duration::from_millis(400)) {
        requests.push(line);
    }
    (plan, requests)
}

/// **Direct Play: Disabled is a permission, not a codec fact** (PR #993 review). A channel the set
/// decodes still goes through the transcoder, and the "read it as recorded" fallback for an
/// undescribed playlist is a direct play too, so a refused conversion reads out instead. The
/// recording stays the plan's either way, so its stop frees the tuner.
#[test]
fn a_live_channel_never_direct_plays_while_direct_play_is_disabled() {
    use plx_plex::plex::session::DirectPlayMode;
    let (plan, requests) = live_plan_under(DirectPlayMode::Disabled, false, "h264", "aac");
    assert!(plan.source_decodable, "the codecs are still the set's to decode");
    assert!(plan.url.contains("/start.m3u8?"), "{}", plan.url);
    assert_eq!(plan.tsession, plan.sess);
    assert!(!plan.contract.no_video_copy, "the contract does not forbid the copy the reader could take");
    assert_eq!(requests.len(), 3, "the tune, its decision, the conversion's: {requests:?}");
    assert_eq!(query_param(&requests[2], "directPlay"), Some("0"), "the conversion, not the original");
    assert!(plan.live.is_some());

    let (plan, _) = live_plan_under(DirectPlayMode::Disabled, true, "h264", "aac");
    assert!(plan.url.is_empty(), "no as-recorded read: {}", plan.url);
    assert_eq!(plan.verdict, Some(PlayVerdict::DirectPlayDisabled));
    assert!(plan.live.is_some(), "the refused plan still owns the recording it tuned");

    // A cut the set could not play anyway is not the setting's doing: no "turn it off" read-out.
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    let decided = String::from_utf8_lossy(LIVE_DECIDED).replace("\"h264\"", "\"mpeg2video\"");
    let server = std::thread::spawn(move || {
        for served in 0..3 {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut socket = loop {
                if let Ok((socket, _)) = plx_base::testnet::accept(&listener) { break socket; }
                assert!(std::time::Instant::now() < deadline, "request {served} never came");
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            let first = drain_http(&mut socket);
            match served {
                0 => write_json(&mut socket, LIVE_TUNED),
                1 => write_json(&mut socket, decided.as_bytes()),
                _ => { assert!(first.contains("directPlay=0"), "{first}"); write_status(&mut socket, 400) }
            }
        }
    });
    let sid = plx_plex::plex::register_for_test("live-disabled-undecodable", "127.0.0.1", port, "tok", "cid");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    env.direct_play_mode = DirectPlayMode::Disabled;
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    server.join().unwrap();
    assert!(plan.url.is_empty() && plan.verdict.is_none(), "{:?}", plan.verdict);
    assert!(plan.live.is_some());
}

/// **Force Direct Play never asks for a conversion** (PR #993 review): a cut the reader cannot
/// take is refused with the Forced read-out and nothing more goes on the wire, a supported one
/// plays, and an undescribed playlist is read as recorded, which is the original.
#[test]
fn a_forced_live_channel_plays_the_original_or_refuses_without_a_conversion() {
    use plx_plex::plex::session::DirectPlayMode;
    for (video, audio, failure) in [
        ("mpeg2video", "ac3", ForcedFailure::Video),
        // A decision that names only the video still names a cut the reader cannot take.
        ("mpeg2video", "", ForcedFailure::Video),
        ("h264", "ac3", ForcedFailure::Audio { codec: "Dolby Digital".into() }),
    ] {
        let (plan, requests) = live_plan_under(DirectPlayMode::Forced, false, video, audio);
        assert_eq!(plan.verdict, Some(PlayVerdict::Forced(failure)), "{video}/{audio}");
        assert!(plan.url.is_empty() && plan.tsession.is_empty());
        assert_eq!(requests.len(), 2, "the tune and its decision only: {requests:?}");
        assert!(plan.live.is_some(), "the refused plan still owns the recording it tuned");
    }
    let (plan, _) = live_plan_under(DirectPlayMode::Forced, false, "h264", "aac");
    assert!(plan.verdict.is_none() && plan.url.contains("/cid-live/index.m3u8?"), "{}", plan.url);

    let (plan, requests) = live_plan_under(DirectPlayMode::Forced, true, "h264", "aac");
    assert!(plan.verdict.is_none() && plan.url.contains("/index.m3u8?offset=-1.000000&"), "{}", plan.url);
    assert!(plan.tsession.is_empty());
    assert_eq!(requests.len(), 2, "the tune and its refused decision only: {requests:?}");
}

/// **The as-recorded fallback is the original route, and says so** (PR #993 review). The refused
/// conversion left its encoder id and fixed-HLS contract on the plan, so the session's own playlist
/// installed as the PMS HLS recipe: a later failure of that playlist found the channel's
/// conversion already spent and read out. It installs as the original, and that rung stays.
#[test]
fn the_as_recorded_live_fallback_installs_the_original_route_and_keeps_its_conversion() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(true);
    let sid = plx_plex::plex::register_for_test("route-live-as-recorded", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    assert!(ps.url.contains("/index.m3u8?offset=-1.000000&"), "premise: the session's own playlist: {}", ps.url);
    assert_eq!(ps.planned_feed_offer(), Some(crate::route::backend_policy::OfferId::FEED_ORIGINAL));
    assert!(ps.tsession.is_empty() && ps.cur_contract == plx_plex::plex::EncodeContract::default(),
        "no encoder runs for a playlist read as recorded");
    assert!(is_live(&ps), "the recording is still the session's to stop");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }),
        "the channel's conversion is still there to try when the playlist fails to decode");
    drop(rx);
}

/// **A live channel's conversion reopens through the Feed start door.** Maintainer's webOS 4.5 run
/// on a Threadfin channel (PR #993): the demuxer refused the cut, the conversion flew and landed,
/// and the reload's Start was refused with "no qualified feed offer for this resolved route",
/// because the flight named the URI backend's HLS recipe and the start door only admits Feed
/// recipes. The landing must install, and the reload it asks for must pass the door on the Feed
/// HLS recipe, so playback actually restarts.
#[test]
fn a_live_channel_s_conversion_restarts_playback_through_the_feed_door() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live-restart", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(ps.backend_planned_feed_allowed(), "premise: the channel's own playlist started on Feed");
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let landing = loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            break landing;
        }
        assert!(std::time::Instant::now() < deadline, "the conversion never landed");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(landing.verdict, RecoveryVerdict::Install), "the conversion installs its route");
    assert!(ps.backend_planned_feed_allowed(),
        "the converted channel's reload must pass the Feed start door, not be refused");
    assert_eq!(ps.planned_feed_offer(), Some(crate::route::backend_policy::OfferId::FEED_PMS_HLS));
    assert!(ps.backend_offer_admitted(plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_PMS_HLS));
    drop(rx);
}

/// **A live conversion gets no rung control.** Maintainer's review of `b35a7aaf4` (PR #993): the
/// converted channel's HLS worker was handed an ABR controller, and every candidate it primed asked
/// PMS for a decision on `/library/metadata/` (a live session has no rating key), was refused and
/// stopped, every ~1.8 s. The same installed route with the channel taken away does get control, so
/// this fails if the live gate goes.
#[test]
fn a_live_conversion_gets_no_abr_rung_control() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live-abr", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            assert!(matches!(landing.verdict, RecoveryVerdict::Install), "the conversion installs its route");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the conversion never landed");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(hls_abr_control(&ps).is_none(), "a live conversion must not start rung control");

    ps.cur_live = None;
    if let Some(request) = ps.request.as_mut() { request.live = None; }
    assert!(hls_abr_control(&ps).is_some(), "premise: the same converted route off a channel gets rung control");
    drop(rx);
}

/// **A 1080p Live TV direct play must declare its real FHD raster, not 4K60.**
/// On a k6lp (webOS 5.6.2, `device_codec_capability_config.json` unreadable), `live_plan` left
/// `plan.src_measure` at `(0, 0, 0)`, so `sink_max_raster` returned `(0, 0)` and `sink_envelope`
/// declared `H264 3840x2160@60` for a 1080p channel — refused by Starfish with `num=601`.
#[test]
fn live_1080p_direct_play_declares_fhd_sink_raster() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    restore_quality(Quality::Auto);
    let live_decided = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"h264","audioCodec":"aac","width":1920,"height":1080,"Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}]}]}]}}"#.to_owned();
    let (port, rx) = live_pms_custom(false, live_decided, Some(LIVE_TRANSCODED));
    let sid = plx_plex::plex::register_for_test("route-live-fhd-dp", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let _plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    assert_eq!(sink_max_raster(&ps), (1920, 1080));
    drop(rx);
}

/// **A planned Live TV conversion (FixedHls) declares the channel's own raster under Auto, never
/// the ABR catalog's 4K ceiling** — including when the direct-play decision omitted dimensions and
/// only the conversion decision reported them, or when coded height is 1088 (which the 1080p ABR
/// rung box does not cover).
#[test]
fn live_1080p_planned_conversion_declares_fhd_sink_raster_under_auto() {
    use std::time::Duration;
    for (direct_dims, transcode_body, expected) in [
        (
            r#""width":1920,"height":1080,"#,
            br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920,"height":1080,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":"aac"}]}]}]}]}}"# as &[u8],
            (1920, 1080),
        ),
        (
            "",
            br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920,"height":1088,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":"aac"}]}]}]}]}}"# as &[u8],
            (1920, 1088),
        ),
    ] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        restore_quality(Quality::Auto);
        let live_decided = format!(
            r#"{{"MediaContainer":{{"Metadata":[{{"Media":[{{"videoCodec":"mpeg2video","audioCodec":"ac3",{direct_dims}"Part":[{{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}}]}}]}}]}}}}"#
        );
        let (port, rx) = live_pms_custom(false, live_decided, Some(transcode_body));
        let sid = plx_plex::plex::register_for_test("route-live-fhd-conv", "127.0.0.1", port, "tok-live", "cid-live");
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
            "C101.242.ersatztv.org", "Channel one"));
        assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
        let _plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
        assert!(ps.url.contains("/start.m3u8?"), "premise: planned live transcode: {}", ps.url);
        assert_eq!(sink_max_raster(&ps), expected);
        drop(rx);
    }
}

/// **A Live TV refusal conversion (`dispatch_live_refusal_conversion`) installs the conversion
/// decision's output raster and declares FHD under Auto** — both when direct play already stated
/// 1080p and when direct play was undescribed `(0, 0)` and only the conversion decision named 1080p.
#[test]
fn live_1080p_refusal_conversion_declares_fhd_sink_raster_under_auto() {
    use std::time::Duration;
    const LIVE_TRANSCODED_1080P: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920,"height":1080,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":"aac"}]}]}]}]}}"#;
    for direct_dims in [r#""width":1920,"height":1080,"#, ""] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        restore_quality(Quality::Auto);
        let live_decided = format!(
            r#"{{"MediaContainer":{{"Metadata":[{{"Media":[{{"videoCodec":"h264","audioCodec":"aac",{direct_dims}"Part":[{{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}}]}}]}}]}}}}"#
        );
        let (port, rx) = live_pms_custom(false, live_decided, Some(LIVE_TRANSCODED_1080P));
        let sid = plx_plex::plex::register_for_test("route-live-fhd-recovery", "127.0.0.1", port, "tok-live", "cid-live");
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
            "C101.242.ersatztv.org", "Channel one"));
        assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
        let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
        settle_plan_start_in_unit_test(&mut ps, plan.route_start);
        assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(landing) = take_ready_recovery_flight(&mut ps) {
                assert!(matches!(landing.verdict, RecoveryVerdict::Install));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the conversion never landed");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sink_max_raster(&ps), (1920, 1080));
        drop(rx);
    }
}

/// **A 720p/1080p Live TV direct play whose `/decision` puts dimensions only on `Part.Stream`
/// still declares FHD.** Observed on 5 of 7 channels on k6lp (webOS 5.6.2): when the live stream
/// has no SAR, PMS omits `Media.width`/`Media.height` on the direct-play `/decision` and only
/// carries `width`/`height` on `Part.Stream[streamType=1]`.
#[test]
fn live_1080p_direct_play_reads_stream_raster_when_media_omits_dims() {
    use std::time::Duration;
    for (w, h) in [(1920_u16, 1080_u16), (1280, 720)] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        restore_quality(Quality::Auto);
        let live_decided = format!(
            r#"{{"MediaContainer":{{"Metadata":[{{"Media":[{{"videoCodec":"h264","audioCodec":"aac","Part":[{{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay","Stream":[{{"streamType":1,"codec":"h264","width":{w},"height":{h}}},{{"streamType":2,"codec":"aac","channels":2}}]}}]}}]}}]}}}}"#
        );
        let (port, rx) = live_pms_custom(false, live_decided, Some(LIVE_TRANSCODED));
        let sid = plx_plex::plex::register_for_test("route-live-stream-dims", "127.0.0.1", port, "tok-live", "cid-live");
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
            "C101.242.ersatztv.org", "Channel without SAR"));
        assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
        let _plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
        assert_eq!(sink_max_raster(&ps), (w, h));
        drop(rx);
    }
}

/// **A 4K Live TV planned conversion refused by the pipeline (`num=601`) drops to 1080p under
/// `FEED_REFUSAL_VIDEO`.** Observed on k6lp (webOS 5.6.2) with a 4K HEVC channel: the HLS reader
/// only accepts H.264/AAC, so `live_plan` opened on `FEED_PMS_HLS` outputting H.264 3840x2160;
/// Starfish refused `3840x2160@60` with `num=601`, and recovery used to stop because `FEED_PMS_HLS`
/// was already spent. A numbered pipeline refusal (`lower_video = true`) must stop the physical 4K
/// encoder (`closeResourceSession=0`), re-ask PMS at `1920x1080`, land on `FEED_REFUSAL_VIDEO`
/// without arming VOD ABR, declare `ENVELOPE_FHD60`, and refuse a second retry. A non-pipeline
/// failure (`lower_video = false`) and a 1080p planned conversion still refuse immediately.
#[test]
fn live_4k_planned_conversion_refusal_lowers_to_1080p_on_feed_refusal_video() {
    use std::time::Duration;
    const LIVE_HEVC_4K: &str = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"hevc","audioCodec":"aac","width":3840,"height":2160,"Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}]}]}]}}"#;
    const LIVE_TRANSCODED_4K: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":3840,"height":2160,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264","width":3840,"height":2160},{"streamType":2,"codec":"aac"}]}]}]}]}}"#;
    const LIVE_TRANSCODED_1080P: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920,"height":1080,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264","width":1920,"height":1080},{"streamType":2,"codec":"aac"}]}]}]}]}}"#;

    // Mock server modeling PMS 1.43.4's asynchronous physical stop: `/stop?closeResourceSession=0`
    // replies 200 immediately while the old 4K physical encoder remains in the session map until
    // cleanup finishes (simulated by requiring 2 `/ping` checks before `/ping` turns 404). Any
    // lowered `/decision` that arrives before cleanup completes is rejected with 409, and
    // `/start.m3u8` only serves the 1080p master playlist once the 1080p decision succeeded cleanly.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Write;
        let mut active_encoder: Option<&'static str> = None;
        let mut pending_stop_pings: usize = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            match plx_base::testnet::accept(&listener) {
                Ok((mut socket, _)) => {
                    let first = drain_http(&mut socket);
                    if first.starts_with("POST /livetv/dvrs/7/channels/C101.242.ersatztv.org/tune") {
                        write_json(&mut socket, LIVE_TUNED);
                    } else if first.starts_with("GET /video/:/transcode/universal/stop?") {
                        if query_param(&first, "closeResourceSession") == Some("0")
                            && active_encoder.is_some()
                        {
                            // Delayed cleanup: reply 200 now, keep old encoder alive for 2 pings.
                            pending_stop_pings = 2;
                        }
                        write_json(&mut socket, EMPTY_MC);
                    } else if first.starts_with("GET /video/:/transcode/universal/ping?") {
                        if active_encoder.is_some() {
                            if pending_stop_pings > 0 {
                                pending_stop_pings -= 1;
                                if pending_stop_pings == 0 {
                                    active_encoder = None;
                                    write_status(&mut socket, 404);
                                } else {
                                    write_json(&mut socket, EMPTY_MC);
                                }
                            } else {
                                write_json(&mut socket, EMPTY_MC);
                            }
                        } else {
                            write_status(&mut socket, 404);
                        }
                    } else if first.starts_with("GET /video/:/transcode/universal/decision?") {
                        if query_param(&first, "directPlay") == Some("0") {
                            if query_param(&first, "videoResolution") == Some("1920x1080") {
                                if active_encoder == Some("4k") {
                                    // Old 4K physical encoder has not finished tearing down yet.
                                    write_status(&mut socket, 409);
                                } else {
                                    active_encoder = Some("1080p");
                                    write_json(&mut socket, LIVE_TRANSCODED_1080P);
                                }
                            } else {
                                active_encoder = Some("4k");
                                write_json(&mut socket, LIVE_TRANSCODED_4K);
                            }
                        } else {
                            write_json(&mut socket, LIVE_HEVC_4K.as_bytes());
                        }
                    } else if first.starts_with("GET /video/:/transcode/universal/start.m3u8?") {
                        if active_encoder == Some("1080p")
                            && query_param(&first, "videoResolution") == Some("1920x1080")
                        {
                            let enc = query_param(&first, "session").unwrap_or("unknown");
                            let master = format!(
                                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=1920x1080,\
                                 CODECS=\"avc1.640028,mp4a.40.2\"\nsession/{enc}/base/index.m3u8\n"
                            );
                            write!(
                                socket,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                                master.len(),
                            )
                            .expect("headers");
                            socket.write_all(master.as_bytes()).expect("playlist");
                        } else {
                            write_status(&mut socket, 503);
                        }
                    } else {
                        write_json(&mut socket, EMPTY_MC);
                    }
                    if tx.send(first).is_err() {
                        return;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(4)),
            }
        }
    });

    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    restore_quality(Quality::Auto);
    let sid = plx_plex::plex::register_for_test("route-live-4k-lower", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "4K HEVC Channel"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(ps.backend_planned_feed_allowed(), "premise: planned 4K live conversion starts on Feed");
    assert_eq!(ps.planned_feed_offer(), Some(crate::route::backend_policy::OfferId::FEED_PMS_HLS));
    assert!(ps.backend_offer_admitted(
        plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_PMS_HLS,
    ));
    assert_eq!(sink_max_raster(&ps), (3840, 2160));
    let playback = sess(&ps);

    // Non-pipeline failures (e.g. SourceFailed) do not re-enter the already-spent live conversion.
    assert_eq!(dispatch_live_refusal_conversion_with(&mut ps, false), RecoveryDispatch::Refused);

    // A numbered pipeline refusal (`num=601`) drops to 1080p under `FEED_REFUSAL_VIDEO`.
    assert!(matches!(dispatch_live_refusal_conversion_with(&mut ps, true), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let landing = loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            break landing;
        }
        assert!(std::time::Instant::now() < deadline, "the 1080p live recovery never landed");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(landing.verdict, RecoveryVerdict::Install));
    assert_eq!(ps.planned_feed_offer(), Some(crate::route::backend_policy::OfferId::FEED_REFUSAL_VIDEO));
    assert!(ps.backend_planned_feed_allowed(), "the 1080p live fallback passes the Feed start door");
    assert!(ps.backend_offer_admitted(
        plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_REFUSAL_VIDEO,
    ));
    assert_eq!(sink_max_raster(&ps), (1920, 1080));
    assert!(hls_abr_control(&ps).is_none(), "a capped live conversion must not start VOD ABR");

    // Open the replacement 1080p HLS master playlist on the server to verify the recovered stream
    // actually starts after the old physical 4K encoder finished tearing down.
    let master_url = url(&ps);
    let master_path = &master_url[master_url.find("/video/").expect("a PMS transcode URL")..];
    assert!(master_path.starts_with("/video/:/transcode/universal/start.m3u8?"), "{master_path}");
    let client = plx_plex::plex::client_for(sid).expect("registered live client");
    let master_bytes = client.fetch_built(master_path).expect("the replacement 1080p HLS playlist opens");
    let master_text = std::str::from_utf8(&master_bytes).expect("valid UTF-8 playlist");
    assert!(master_text.contains("RESOLUTION=1920x1080"), "{master_text}");
    let source = plx_play_feed::hls::Resource::new(
        plx_net::net::origin::Origin::http("127.0.0.1", port),
        master_path,
    )
    .expect("valid master resource");
    let parsed = plx_play_feed::hls::parse_master(&source, master_text)
        .expect("the HLS reader accepts the replacement 1080p master playlist");
    assert_eq!(
        parsed.variant.resource.path,
        format!("/video/:/transcode/universal/session/{playback}/base/index.m3u8"),
    );

    let reqs: Vec<String> = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok()).collect();
    let stop_idx = reqs.iter().position(|r| {
        r.starts_with("GET /video/:/transcode/universal/stop?")
            && query_param(r, "session") == Some(playback.as_str())
            && query_param(r, "closeResourceSession") == Some("0")
    }).expect("must stop the old physical 4K encoder without closing the Streaming Resource");
    let ping_indices: Vec<usize> = reqs.iter().enumerate().filter_map(|(i, r)| {
        (r.starts_with("GET /video/:/transcode/universal/ping?")
            && query_param(r, "session") == Some(playback.as_str()))
            .then_some(i)
    }).collect();
    assert!(
        ping_indices.len() >= 2,
        "must poll /ping until delayed physical-stop cleanup clears the session: {reqs:?}"
    );
    let lowered_idx = reqs.iter().position(|r| {
        r.starts_with("GET /video/:/transcode/universal/decision?")
            && query_param(r, "directPlay") == Some("0")
            && query_param(r, "videoResolution") == Some("1920x1080")
    }).expect("must ask PMS for a 1920x1080 decision");
    let start_idx = reqs.iter().position(|r| {
        r.starts_with("GET /video/:/transcode/universal/start.m3u8?")
            && query_param(r, "session") == Some(playback.as_str())
            && query_param(r, "videoResolution") == Some("1920x1080")
    }).expect("must open the replacement 1080p HLS playlist");
    assert!(stop_idx < ping_indices[0], "physical stop must precede cleanup polling: {reqs:?}");
    assert!(*ping_indices.last().unwrap() < lowered_idx, "cleanup must finish before the lowered decision: {reqs:?}");
    assert!(lowered_idx < start_idx, "lowered decision must precede opening the 1080p playlist: {reqs:?}");

    // Now that both `FEED_PMS_HLS` and `FEED_REFUSAL_VIDEO` are spent (and raster is FHD), a
    // second refusal must stop rather than loop.
    assert_eq!(dispatch_live_refusal_conversion_with(&mut ps, true), RecoveryDispatch::Refused);
    drop(_g);

    // And a channel whose planned conversion was ALREADY 1080p refuses immediately on `lower_video`.
    let mut ps_fhd = PlaybackSession::IDLE;
    let _g2 = fresh_registry(&mut ps_fhd);
    restore_quality(Quality::Auto);
    let fhd_hevc = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"hevc","audioCodec":"aac","width":1920,"height":1080,"Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}]}]}]}}"#.to_owned();
    let (port_fhd, rx_fhd) = live_pms_custom(false, fhd_hevc, Some(LIVE_TRANSCODED_1080P));
    let sid_fhd = plx_plex::plex::register_for_test("route-live-fhd-spent", "127.0.0.1", port_fhd, "tok-live", "cid-live");
    let mut meta_fhd = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps_fhd, &mut meta_fhd, plx_os::devcaps::caps(), sid_fhd, "7",
        "C101.242.ersatztv.org", "1080p HEVC Channel"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan_fhd = pump_play(&mut ps_fhd, &mut meta_fhd).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps_fhd, plan_fhd.route_start);
    assert!(ps_fhd.backend_planned_feed_allowed());
    assert!(ps_fhd.backend_offer_admitted(
        plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_PMS_HLS,
    ));
    assert_eq!(dispatch_live_refusal_conversion_with(&mut ps_fhd, true), RecoveryDispatch::Refused);
    drop(rx_fhd);
    drop(_g2);

    // An undescribed planned live conversion (`(0, 0)`, which declared 4K60) must also drop to
    // 1080p under `FEED_REFUSAL_VIDEO` on a numbered pipeline refusal.
    let mut ps_unk = PlaybackSession::IDLE;
    let _g3 = fresh_registry(&mut ps_unk);
    restore_quality(Quality::Auto);
    let unk_hevc = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"hevc","audioCodec":"aac","Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}]}]}]}}"#.to_owned();
    let (port_unk, rx_unk) = live_pms_custom(false, unk_hevc, Some(LIVE_TRANSCODED));
    let sid_unk = plx_plex::plex::register_for_test("route-live-unk-lower", "127.0.0.1", port_unk, "tok-live", "cid-live");
    let mut meta_unk = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps_unk, &mut meta_unk, plx_os::devcaps::caps(), sid_unk, "7",
        "C101.242.ersatztv.org", "Undescribed HEVC Channel"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan_unk = pump_play(&mut ps_unk, &mut meta_unk).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps_unk, plan_unk.route_start);
    assert!(ps_unk.backend_planned_feed_allowed());
    assert!(ps_unk.backend_offer_admitted(
        plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_PMS_HLS,
    ));
    assert_eq!(sink_max_raster(&ps_unk), (0, 0));
    assert!(matches!(dispatch_live_refusal_conversion_with(&mut ps_unk, true), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let landing_unk = loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps_unk) {
            break landing;
        }
        assert!(std::time::Instant::now() < deadline, "the undescribed 1080p recovery never landed");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(landing_unk.verdict, RecoveryVerdict::Install));
    assert_eq!(ps_unk.planned_feed_offer(), Some(crate::route::backend_policy::OfferId::FEED_REFUSAL_VIDEO));
    assert!(ps_unk.backend_planned_feed_allowed());
    assert_eq!(sink_max_raster(&ps_unk), (1920, 1080));
    drop(rx_unk);
}

/// **A 4K H.264 Live TV direct play refused by the pipeline (`num=601`) converts directly under
/// the 1080p ceiling on its first (and only) live conversion flight.**
#[test]
fn live_4k_direct_play_refusal_converts_at_1080p_ceiling() {
    use std::time::Duration;
    const LIVE_TRANSCODED_1080P: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"width":1920,"height":1080,"Part":[{"decision":"transcode","Stream":[{"streamType":1,"codec":"h264","width":1920,"height":1080},{"streamType":2,"codec":"aac"}]}]}]}]}}"#;
    let live_h264_4k = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"h264","audioCodec":"aac","width":3840,"height":2160,"Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay"}]}]}]}}"#.to_owned();
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    restore_quality(Quality::Auto);
    let (port, rx) = live_pms_custom(false, live_h264_4k, Some(LIVE_TRANSCODED_1080P));
    let sid = plx_plex::plex::register_for_test("route-live-4k-dp", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "4K H264 Channel"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(ps.backend_planned_feed_allowed());
    assert!(ps.backend_offer_admitted(
        plx_playback_contract::BackendKind::Feed,
        crate::route::backend_policy::OfferId::FEED_ORIGINAL,
    ));
    assert_eq!(sink_max_raster(&ps), (3840, 2160));
    assert!(matches!(dispatch_live_refusal_conversion_with(&mut ps, true), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let landing = loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            break landing;
        }
        assert!(std::time::Instant::now() < deadline, "the conversion never landed");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(landing.verdict, RecoveryVerdict::Install));
    assert!(ps.backend_planned_feed_allowed());
    assert_eq!(sink_max_raster(&ps), (1920, 1080));
    assert!(hls_abr_control(&ps).is_none());
    let reqs: Vec<String> = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok()).collect();
    assert!(!reqs.iter().any(|r| r.starts_with("GET /video/:/transcode/universal/stop?")),
        "a live direct play has no physical transcoder to stop: {reqs:?}");
    assert!(reqs.iter().any(|r| {
        r.starts_with("GET /video/:/transcode/universal/decision?")
            && query_param(r, "directPlay") == Some("0")
            && query_param(r, "videoResolution") == Some("1920x1080")
    }), "must cap the refusal conversion to 1920x1080: {reqs:?}");
}

/// **The converted channel's master opens.** Maintainer's webOS 4.5 retest of `d430c7e61` (PR #993):
/// the conversion passed the Feed door, then the reader refused PMS's master with `invalid playlist
/// URI: empty path component`, because the flight sent the DVR path as `session=` too and PMS names
/// the variant `session/{session}/base/index.m3u8`. The DVR source stays in `path`, `session=` is the
/// bare encoder id the planned live transcode uses, and the master PMS builds from that request is
/// followed through the real HLS reader to the variant it plays.
#[test]
fn a_live_conversion_names_a_bare_encoder_and_its_master_variant_opens() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live-variant", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the tune lands");
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    let playback = sess(&ps);
    assert!(!playback.is_empty() && !playback.contains('/'), "premise: a bare playback id: {playback}");
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            assert!(matches!(landing.verdict, RecoveryVerdict::Install), "the conversion installs its route");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the conversion never landed");
        std::thread::sleep(Duration::from_millis(2));
    }
    const DVR: &str = "%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2";
    let decision = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(500)).ok())
        .filter(|line| line.starts_with("GET /video/:/transcode/universal/decision?"))
        .find(|line| query_param(line, "directPlay") == Some("0"))
        .expect("the conversion's decision");
    assert_eq!(query_param(&decision, "path"), Some(DVR), "{decision}");
    assert_eq!(query_param(&decision, "session"), Some(playback.as_str()), "{decision}");
    let master_url = url(&ps);
    let master_path = &master_url[master_url.find("/video/").expect("a PMS transcode URL")..];
    assert!(master_path.starts_with("/video/:/transcode/universal/start.m3u8?"), "{master_path}");
    assert_eq!(query_param(master_path, "path"), Some(DVR), "the DVR source stays in path");
    let encoder = query_param(master_path, "session").expect("an encoder id");
    assert_eq!(encoder, playback, "session= is the bare encoder id, never the DVR path");
    // What PMS answers for that request (`tests/mock_pms.py`, the measured live master).
    let master = format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1280x720,\
        CODECS=\"avc1.64001f,mp4a.40.2\"\nsession/{encoder}/base/index.m3u8\n");
    use plx_play_feed::hls::{parse_master, Resource};
    let source = Resource::new(plx_net::net::origin::Origin::http("127.0.0.1", port), master_path).expect("the master URL is readable");
    let parsed = parse_master(&source, &master).expect("the reader accepts the converted channel's master");
    assert_eq!(parsed.variant.resource.path,
        format!("/video/:/transcode/universal/session/{encoder}/base/index.m3u8"));
}

#[test]
fn a_live_plan_abandoned_after_its_tune_still_stops_the_recording() {
    let live = plx_plex::plex::livetv::LiveSession { key: "/livetv/sessions/abcdef01".into(), rating_key: String::new() };
    let tuned_only = Plan { sid: ServerId::from_raw(3), live: Some(live.clone()), ..Default::default() };
    let resources = abandoned_plan_resources(&tuned_only).expect("a tuned session is a server object to retire");
    assert_eq!(resources.live, Some((live.clone(), String::new())));
    let decided = Plan { sess: "s1".into(), live: Some(live.clone()), ..Default::default() };
    let resources = abandoned_plan_resources(&decided).unwrap();
    assert_eq!((resources.identities, resources.live), (vec!["s1".to_string()], Some((live, "s1".to_string()))));
    assert!(abandoned_plan_resources(&Plan::default()).is_none());
}

/// A successful tune followed by a build panic lands as failed and retires the recording once.
#[test]
fn a_live_build_that_unwinds_after_its_tune_stops_the_recording_once() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("live-build-panic", "127.0.0.1", port, "tok", "cid");
    let client = plx_plex::plex::client_for(sid).unwrap();
    let off = plx_base::task::OffFrame::for_test();
    let tune = LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() };
    let mut plan = Plan { sid, ..Plan::default() };
    build_live_stream(&off, &tune, client, &mut plan, |plan, _, session| {
        plan.url = "http://127.0.0.1/half-built".into();
        plan.tsession = session.to_owned();
        panic!("a fault after the tune");
    });
    let session = plan.sess.clone();
    let request = rx.recv_timeout(Duration::from_secs(5)).expect("PMS received the tune");
    assert!(request.starts_with("POST /livetv/"), "{request}");
    assert_eq!(query_param(&request, "X-Plex-Session-Identifier"), Some(session.as_str()));

    let _ = seed_play_landing_for_test(
        0,
        desired_contract_revision(),
        CandidatePurpose::NewCandidate,
        plan,
        String::new(),
    );
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(pump_play(&mut ps, &mut meta).is_none(), "a half-built source never plays");
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)), "cleanup releases the tune fence");
    let stopped = rx.recv_timeout(Duration::from_secs(5)).expect("cleanup sent stopped");
    assert!(stopped.starts_with("POST /:/timeline?"), "{stopped}");
    assert_eq!(query_param(&stopped, "state"), Some("stopped"));
    assert_eq!(query_param(&stopped, "X-Plex-Session-Identifier"), Some(session.as_str()));
    let encoder_stop = rx.recv_timeout(Duration::from_secs(5)).expect("cleanup stopped the conversion");
    assert!(encoder_stop.starts_with("GET /video/:/transcode/universal/stop?"), "{encoder_stop}");
    assert_eq!(query_param(&encoder_stop, "session"), Some(session.as_str()));
    let still_owned = ps.cur_live.is_some() || !ps.tsession.is_empty();
    scrobble_stop(&mut ps, None, None);
    drain_scrobble();
    assert!(!still_owned, "retirement owns the failed tune and its conversion");
    assert!(rx.try_iter().all(|line| query_param(&line, "state") != Some("stopped")),
        "closing the failed player must not send another stopped");
}

#[test]
fn a_full_stop_retires_the_live_request_but_replacement_keeps_its_descriptor() {
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), ServerId::UNSET,
        "7", "channel-1", "Channel one"));
    assert!(is_live(&ps));
    let mut adapter = crate::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
    assert!(crate::player::stop_for_replacement(&mut ps, &mut adapter));
    assert_eq!(live_request(&ps).unwrap().1.channel, "channel-1", "retry retains its descriptor");
    crate::player::stop_playback(&mut ps, &mut adapter);
    assert!(!is_live(&ps), "Back retires the actual live request, even without a landed engine");
    assert!(!can_retry_current_play(&ps));
    // No library-only facet may ever manufacture /library/metadata/ for a live request.
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), ServerId::UNSET,
        "7", "channel-2", "Channel two"));
    for video in [VideoLane::AsPlanned, VideoLane::Encode, VideoLane::Both] {
        assert!(matches!(dispatch_refusal_conversion(&mut ps, 0, video), RecoveryDispatch::Refused));
    }
    crate::player::stop_playback(&mut ps, &mut adapter);
}

const LIVE_TRANSCODED_VIDEO_ONLY: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{
    "decision":"transcode","Stream":[{"streamType":1,"codec":"h264"}]
    }]}]}]}}"#;

const LIVE_TRANSCODED_EMPTY_AUDIO_CODEC: &[u8] = br#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{
    "decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":""}]
    }]}]}]}}"#;

fn live_decided_video_only(video: &str) -> String {
    format!(
        r#"{{"MediaContainer":{{"Metadata":[{{"Media":[{{"videoCodec":"{video}","Part":[{{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay","Stream":[{{"streamType":1,"codec":"{video}"}}]}}]}}]}}]}}}}"#
    )
}

fn live_pms_custom(
    decision_refused: bool,
    live_decided: String,
    transcoded_body: Option<&'static [u8]>,
) -> (i32, std::sync::mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            match plx_base::testnet::accept(&listener) {
                Ok((mut socket, _)) => {
                    let first = drain_http(&mut socket);
                    let decision = first.starts_with("GET /video/:/transcode/universal/decision?");
                    let transcode_decision = decision && query_param(&first, "directPlay") == Some("0");
                    if first.starts_with("GET /video/:/transcode/universal/ping?") {
                        write_status(&mut socket, 404);
                    } else if decision && (decision_refused || (transcode_decision && transcoded_body.is_none())) {
                        // PMS 1.43.3 on the TV, 2026-10-21: "unable to find a matching profile".
                        write_status(&mut socket, 400);
                    } else {
                        let body = if first.starts_with("POST /livetv/dvrs/7/channels/C101.242.ersatztv.org/tune") {
                            LIVE_TUNED
                        } else if transcode_decision {
                            transcoded_body.expect("checked above")
                        } else if decision {
                            live_decided.as_bytes()
                        } else {
                            EMPTY_MC
                        };
                        write_json(&mut socket, body);
                    }
                    if tx.send(first).is_err() {
                        return;
                    }
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(4)),
            }
        }
    });
    (port, rx)
}

fn live_plan_with_decided(
    mode: plx_plex::plex::session::DirectPlayMode,
    decision_refused: bool,
    live_decided: String,
    transcoded_body: Option<&'static [u8]>,
) -> (Plan, Vec<String>) {
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let (port, rx) = live_pms_custom(decision_refused, live_decided, transcoded_body);
    let sid = plx_plex::plex::register_for_test("live-video-only", "127.0.0.1", port, "tok", "cid");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "");
    let mut caps = (*env.caps).clone();
    caps.hevc = true;
    caps.audio = "aac,ac3,eac3".into();
    env.caps = std::sync::Arc::new(caps);
    env.direct_play_mode = mode;
    env.live = Some(LiveTune { dvr: "7".into(), channel: "C101.242.ersatztv.org".into() });
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "", "", "", &env);
    let mut requests = Vec::new();
    while let Ok(line) = rx.recv_timeout(std::time::Duration::from_millis(400)) {
        requests.push(line);
    }
    (plan, requests)
}

/// Regression for Live TV video-only channels (e.g. broadcast MPEG-TS with H.264 video and zero
/// audio streams): confirmed video-only H.264 plays directly with empty `acodec` under Auto and
/// Forced, converts cleanly with empty `acodec` under Disabled or when video requires transcoding,
/// and missing audio metadata (no `Part.Stream` or an unnamed audio stream) never falsely opens
/// as video-only.
#[test]
fn a_video_only_live_channel_direct_plays_or_converts_without_fabricating_audio() {
    use plx_plex::plex::session::DirectPlayMode;

    // Auto + confirmed H.264 video-only -> direct play, no second /decision, empty acodec.
    let (plan, requests) = live_plan_with_decided(
        DirectPlayMode::Auto, false, live_decided_video_only("h264"), Some(LIVE_TRANSCODED_VIDEO_ONLY),
    );
    assert!(plan.source_decodable, "H.264 video-only live channel is direct-playable");
    assert!(plan.url.contains("/cid-live/index.m3u8?"), "{}", plan.url);
    assert!(plan.tsession.is_empty(), "direct play starts no encoder");
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", ""));
    assert_eq!((plan.src_vcodec.as_str(), plan.src_acodec.as_str()), ("h264", ""));
    assert!(plan.verdict.is_none());
    assert_eq!(requests.len(), 2, "tune + directPlay=1 decision only: {requests:?}");

    // Forced + confirmed H.264 video-only -> direct play with empty acodec (not as_recorded's aac).
    let (plan, requests) = live_plan_with_decided(
        DirectPlayMode::Forced, false, live_decided_video_only("h264"), Some(LIVE_TRANSCODED_VIDEO_ONLY),
    );
    assert!(plan.source_decodable);
    assert!(plan.url.contains("/cid-live/index.m3u8?"), "{}", plan.url);
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", ""));
    assert!(plan.verdict.is_none());
    assert_eq!(requests.len(), 2, "tune + directPlay=1 decision only: {requests:?}");

    // Disabled + confirmed H.264 video-only -> converts via directPlay=0 and keeps empty acodec.
    let (plan, requests) = live_plan_with_decided(
        DirectPlayMode::Disabled, false, live_decided_video_only("h264"), Some(LIVE_TRANSCODED_VIDEO_ONLY),
    );
    assert!(plan.source_decodable);
    assert!(plan.url.contains("/start.m3u8?"), "{}", plan.url);
    assert_eq!(plan.tsession, plan.sess);
    assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", ""));
    assert!(plan.verdict.is_none());
    assert_eq!(requests.len(), 3, "tune + directPlay=1 + directPlay=0: {requests:?}");

    // Disabled + confirmed H.264 video-only when conversion is refused -> DirectPlayDisabled verdict.
    let (plan, requests) = live_plan_with_decided(
        DirectPlayMode::Disabled, false, live_decided_video_only("h264"), None,
    );
    assert!(plan.source_decodable);
    assert!(plan.url.is_empty(), "must not fall back to direct play while Disabled: {}", plan.url);
    assert_eq!(plan.verdict, Some(PlayVerdict::DirectPlayDisabled));
    assert!(plan.live.is_some(), "refused plan still owns the recording it tuned");
    assert_eq!(requests.len(), 3, "tune + directPlay=1 + refused directPlay=0: {requests:?}");

    // Missing metadata (H.264 with omitted audioCodec and NO Part.Stream, or an unnamed audio
    // stream) must NOT direct-play as video-only: convert instead of opening needAudio:false.
    let no_streams = String::from_utf8_lossy(LIVE_DECIDED).replace("\"aac\"", "\"\"");
    let unnamed_audio = r#"{"MediaContainer":{"Metadata":[{"Media":[{"videoCodec":"h264","Part":[{"key":"/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2/cid-live/index.m3u8?offset=-1.000000","decision":"directplay","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":""}]}]}]}]}}"#.to_owned();
    for (label, decided) in [("no Part.Stream", no_streams), ("unnamed audio stream", unnamed_audio)] {
        let (plan, requests) = live_plan_with_decided(
            DirectPlayMode::Auto, false, decided, Some(LIVE_TRANSCODED),
        );
        assert!(!plan.source_decodable, "{label} must stay unknown, not video-only");
        assert!(plan.url.contains("/start.m3u8?"), "{label}: {}", plan.url);
        assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", "aac"), "{label}");
        assert_eq!(requests.len(), 3, "{label} must ask for conversion: {requests:?}");
    }

    // Auto + non-HLS video codec (HEVC / MPEG-2) video-only -> converts to H.264 with empty acodec.
    for vcodec in ["hevc", "mpeg2video"] {
        let (plan, requests) = live_plan_with_decided(
            DirectPlayMode::Auto, false, live_decided_video_only(vcodec), Some(LIVE_TRANSCODED_VIDEO_ONLY),
        );
        assert!(!plan.source_decodable, "{vcodec} video-only requires conversion");
        assert!(plan.contract.no_video_copy);
        assert!(plan.url.contains("/start.m3u8?"), "{vcodec}: {}", plan.url);
        assert_eq!((plan.vcodec.as_str(), plan.acodec.as_str()), ("h264", ""));
        assert!(plan.verdict.is_none());
        assert_eq!(requests.len(), 3, "{vcodec}: {requests:?}");
    }

    // Malformed transcode decision with a streamType=2 audio stream whose codec is empty must fail
    // closed (not be mistaken for a video-only broadcast).
    let (plan, _) = live_plan_with_decided(
        DirectPlayMode::Auto, false, live_decided_video_only("hevc"), Some(LIVE_TRANSCODED_EMPTY_AUDIO_CODEC),
    );
    assert!(plan.url.is_empty(), "empty codec on an existing audio stream must not resolve");

    // VOD `decision_codecs` preserves its existing contract: requires both video and audio codecs.
    let video_only_mc: plx_plex::plex::MediaContainer =
        serde_json::from_slice::<plx_plex::plex::Envelope>(LIVE_TRANSCODED_VIDEO_ONLY)
            .expect("valid fixture")
            .media_container;
    assert_eq!(decision_codecs(&video_only_mc), None, "VOD decision_codecs still requires audio");
}

/// When a video-only Live TV direct play fails at open and falls back to the live universal
/// transcoder, the conversion installs empty `stream_acodec` rather than fabricating `"aac"`.
#[test]
fn a_video_only_live_channel_refusal_conversion_keeps_empty_acodec() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms_custom(false, live_decided_video_only("h264"), Some(LIVE_TRANSCODED_VIDEO_ONLY));
    let sid = plx_plex::plex::register_for_test("route-live-vo-conv", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Video-only channel"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let plan = pump_play(&mut ps, &mut meta).expect("the video-only tune lands");
    assert_eq!((stream_vcodec(&ps).as_str(), stream_acodec(&ps).as_str()), ("h264", ""));
    settle_plan_start_in_unit_test(&mut ps, plan.route_start);
    assert!(matches!(dispatch_live_refusal_conversion(&mut ps), RecoveryDispatch::Flying { .. }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let landing = loop {
        if let Some(landing) = take_ready_recovery_flight(&mut ps) {
            break landing;
        }
        assert!(std::time::Instant::now() < deadline, "the video-only conversion never landed");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(landing.verdict, RecoveryVerdict::Install));
    assert_eq!((stream_vcodec(&ps).as_str(), stream_acodec(&ps).as_str()), ("h264", ""));
    drop(rx);
}

/// **Try again plays the pick it was made for, through the real stop**: the viewer's pick on the failure
/// screen is held, the retry stops the failed playback through `stop_for_replacement` (the one door that
/// means "stop, same visit", which retains the request and the pick), and the retry's selection is the
/// pick. A full stop of the same session ends the visit instead.
#[test]
fn a_retry_through_the_replacement_stop_carries_the_held_pick() {
    use plx_data::metadata::{PreplayPick, SubPick};
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    let mut adapter = crate::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
    seed_request_for_test(&mut ps, "m1");
    let pick = PreplayPick { part_id: 9001, audio_sid: 11, sub: SubPick::Track(21) };
    memory::hold_pick_for_retry(&mut ps, &pick);
    assert!(ps.held_pick.is_some(), "setup: the pick is held");

    assert!(crate::player::stop_for_replacement(&mut ps, &mut adapter));
    assert!(ps.held_pick.is_some(), "the replacement stop is the same visit: the pick stays held");
    let held = |sel: Option<HeldSelection>| sel.map(|s| (s.part_id, s.audio_sid, s.sub_sid));
    assert_eq!(held(current_retry_context(&ps, 0).selection), Some((9001, 11, 21)), "and the retry would carry it");

    let _ = retry_current_play(&mut ps, &mut meta, 0, crate::player::Recovery::RetrySame.overrides());
    assert_eq!(held(ps.carried_selection), Some((9001, 11, 21)), "the retry's request carries the pick");
    assert_eq!(memory::failed_pick(&ps), Some(pick), "and the failure panel still reads it");
    cancel_playback_request(&mut ps, true);

    // a full stop is the end of the visit
    crate::player::stop_playback(&mut ps, &mut adapter);
    assert!(ps.held_pick.is_none(), "a full stop ended the visit");
}

/// A converted channel that fails is tried again by tuning it again, and starts at the live edge.
/// Its playhead names nothing on a channel, and a resume rebuild needs a library ratingKey that a live
/// recording never has: the retry used to carry the position into that rebuild, which is refused
/// without one, so the channel never started again.
#[test]
fn a_live_retry_tunes_again_and_starts_at_the_edge_not_at_the_failed_position() {
    use std::time::Duration;
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, rx) = live_pms(false);
    let sid = plx_plex::plex::register_for_test("route-live-retry", "127.0.0.1", port, "tok-live", "cid-live");
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_live(&mut ps, &mut meta, plx_os::devcaps::caps(), sid, "7",
        "C101.242.ersatztv.org", "Channel one"));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let first = pump_play(&mut ps, &mut meta).expect("the first tune lands");
    assert_eq!(first.resume_ns, 0, "a first tune starts at the edge");
    settle_plan_start_in_unit_test(&mut ps, first.route_start);

    // The channel failed 30 seconds into its picture; the retry is handed that playhead.
    assert!(retry_current_play(&mut ps, &mut meta, 30_000_000_000, crate::player::Recovery::RetrySame.overrides()),
        "a tuned channel can be tuned again");
    assert_eq!(unpresented_resume_ns(&ps), 0, "the retry carries no position to return to");
    assert!(!has_pending_play_resume_for_test(), "and no resume is pending");
    assert!(wait_resolve_workers_for_test(Duration::from_secs(10)));
    let retried = pump_play(&mut ps, &mut meta).expect("the retried tune lands");
    assert_eq!(retried.resume_ns, 0, "the retry starts at the live edge");
    settle_plan_start_in_unit_test(&mut ps, retried.route_start);

    let mut tunes = 0;
    while tunes < 2 {
        let line = rx.recv_timeout(Duration::from_secs(5)).expect("PMS sees the first tune and the retried one");
        tunes += usize::from(line.starts_with("POST /livetv/dvrs/7/channels/C101.242.ersatztv.org/tune?"));
    }
    scrobble_stop(&mut ps, None, None);
    drain_scrobble();
}

#[test]
fn a_channel_change_s_tune_waits_for_the_playing_channel_s_stopped() {
    use std::time::Duration;
    let mut ps = PlaybackSession::IDLE;
    let _guard = fresh_registry(&mut ps);
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)), "no earlier worker is left");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port() as i32;
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            match plx_base::testnet::accept(&listener) {
                Ok((mut socket, _)) => {
                    let first = drain_http(&mut socket);
                    let stopped = first.contains("state=stopped");
                    let _ = seen_tx.send(stopped);
                    if stopped {
                        // One tuner: the server answers the stop only once the test lets it.
                        let _ = release_rx.recv_timeout(Duration::from_secs(10));
                        write_json(&mut socket, EMPTY_MC);
                        return;
                    }
                    write_json(&mut socket, EMPTY_MC);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(4)),
            }
        }
    });
    let sid = plx_plex::plex::register_for_test("live-ch-change", "127.0.0.1", port, "tok", "cid");
    ps.cur_sid = sid;
    ps.cur_live = Some(plx_plex::plex::livetv::LiveSession {
        key: "/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2".into(), rating_key: String::new() });
    scrobble_stop(&mut ps, None, None);
    while !seen_rx.recv_timeout(Duration::from_secs(5)).expect("the stopped reaches the server") {}
    assert!(!wait_resolve_workers_for_test(Duration::from_millis(200)),
        "the next tune's resolve fence must still see the playing channel's stop in flight");
    release_tx.send(()).unwrap();
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)), "the fence opens once the tuner is freed");
    server.join().unwrap();
}

#[test]
fn apply_refreshed_queue_updates_version_and_up_next_and_refuses_mismatch() {
    let mut ps = PlaybackSession::IDLE;
    let sid = ServerId::from_raw(1);
    ps.cur_sid = sid;
    ps.cur_rk = "102".into();
    ps.pq_id = "88".into();
    ps.pq_item_id = "7002".into();
    ps.pq_version = 1;
    let initial = vec![
        plx_plex::plex::QueueRow { item_id: 7001, sid, rk: "101".into(), kind: "episode".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7002, sid, rk: "102".into(), kind: "episode".into(), ..Default::default() },
    ];
    ps.queue = initial.clone();

    assert!(!apply_refreshed_queue(&mut ps, sid, "99", 4, initial.clone()));
    assert!(!apply_refreshed_queue(&mut ps, ServerId::from_raw(2), "88", 4, initial.clone()));
    assert!(!apply_refreshed_queue(
        &mut ps,
        sid,
        "88",
        4,
        vec![plx_plex::plex::QueueRow { item_id: 7001, sid, rk: "101".into(), kind: "episode".into(), ..Default::default() }],
    ));
    assert!(
        !apply_refreshed_queue(
            &mut ps,
            sid,
            "88",
            4,
            vec![plx_plex::plex::QueueRow { item_id: 9999, sid, rk: "102".into(), kind: "episode".into(), ..Default::default() }],
        ),
        "explicit pq_item_id missing from rows must not fall back to duplicate rk"
    );
    assert_eq!(ps.pq_version, 1);

    let updated = vec![
        plx_plex::plex::QueueRow { item_id: 7001, sid, rk: "101".into(), kind: "episode".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7002, sid, rk: "102".into(), kind: "episode".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7003, sid, rk: "103".into(), kind: "episode".into(), ..Default::default() },
    ];
    assert!(apply_refreshed_queue(&mut ps, sid, "88", 4, updated.clone()));
    assert_eq!(ps.pq_version, 4);
    assert_eq!(ps.queue.len(), 3);
    assert_eq!(up_next(&ps).map(|u| u.rk.as_str()), Some("103"));

    // Stale or unversioned refreshes never replace a versioned queue, while equal version updates rows.
    let stale = vec![
        plx_plex::plex::QueueRow { item_id: 7002, sid, rk: "102".into(), kind: "episode".into(), ..Default::default() },
    ];
    assert!(!apply_refreshed_queue(&mut ps, sid, "88", 3, stale.clone()));
    assert!(!apply_refreshed_queue(&mut ps, sid, "88", 0, stale));
    assert_eq!((ps.pq_version, ps.queue.len()), (4, 3));
    assert_eq!(up_next(&ps).map(|u| u.rk.as_str()), Some("103"));

    let reordered_same_version = vec![
        plx_plex::plex::QueueRow { item_id: 7002, sid, rk: "102".into(), kind: "episode".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7004, sid, rk: "104".into(), kind: "episode".into(), ..Default::default() },
    ];
    assert!(apply_refreshed_queue(&mut ps, sid, "88", 4, reordered_same_version));
    assert_eq!(ps.pq_version, 4);
    assert_eq!(up_next(&ps).map(|u| u.rk.as_str()), Some("104"));
}

#[test]
fn report_timeline_detailed_distinguishes_applying_suppression_from_retired_lease() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    drain_scrobble();
    let (port, rx, _server) = recording_pms_answering(4, r#"{"MediaContainer":{}}"#);
    let lease = playing_on_port(&mut ps, "logical-suppress", port);

    force_applying_for_test(99);
    assert_eq!(
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Paused, 12_000, 60_000),
        TimelineReportOutcome::Suppressed
    );

    PLAYER_CONTROL.lock().unwrap().phase = ControlPhase::Stable;
    assert_eq!(
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Paused, 12_000, 60_000),
        TimelineReportOutcome::Sent
    );
    let lines = requests_until_quiet(&rx);
    assert!(lines.iter().any(|l| l.contains("state=paused")));

    begin_engine_teardown(false);
    assert_eq!(
        report_timeline_detailed(&lease, plx_plex::plex::TimelineState::Playing, 15_000, 60_000),
        TimelineReportOutcome::Retired
    );
    leave_recording_pms_case(&mut ps);
    crate::player::SHARED.reset_session();
}

#[test]
fn external_player_readout_maps_idle_preview_resolving_playing_paused_and_stopped() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    set_resolving_for_test(false);
    assert_eq!(external_player_readout(&ps).state, ExternalPlaybackState::Stopped);

    let reg_sid = plx_plex::plex::register_for_test("mach-reg", "127.0.0.1", 32400, "tok", "cid");
    ps.install_backends(plx_playback_contract::BackendSet::URI);
    ps.cur_sid = reg_sid;
    ps.cur_rk = "42".into();
    ps.pq_id = "88".into();
    ps.pq_item_id = "7002".into();
    ps.pq_version = 6;
    ps.cur_audio = Some(CarriedAudio {
        sid: 201,
        ordinal: 0,
        codec: "eac3".into(),
        channels: 6,
        can_normalize_loudness: false,
        immersive: false,
        sample_rate: 0,
        bit_depth: 0,
        dts_extension: false,
    });
    ps.cur_sub_sid = 301;
    ps.requested_rate_permille = 1250;
    ps.queue = vec![
        plx_plex::plex::QueueRow { item_id: 7001, sid: reg_sid, rk: "41".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7002, sid: reg_sid, rk: "42".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 7003, sid: reg_sid, rk: "43".into(), ..Default::default() },
    ];
    let attempt = RouteStartAttempt::fixture();
    ps.begin_attempt_view(attempt, crate::player::attempt_view::Backend::Uri);
    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Playing),
            position_ns: Some(12_345_000_000),
            duration_ns: Some(120_000_000_000),
            seen_frame: Some(true),
            ..Default::default()
        }
    ));

    let playing = external_player_readout(&ps);
    assert_eq!(playing.state, ExternalPlaybackState::Playing);
    assert!(!playing.continuing);
    assert_eq!(playing.sid, reg_sid);
    assert_eq!(playing.machine_id, "mach-reg");
    assert_eq!(playing.key, "/library/metadata/42");
    assert_eq!((playing.time_ms, playing.duration_ms), (12_345, 120_000));
    assert!(playing.first_frame_shown);
    assert_eq!((playing.pq_id.as_str(), playing.pq_item_id.as_str(), playing.pq_version), ("88", "7002", 6));
    assert_eq!((playing.audio_stream_id, playing.subtitle_stream_id), (201, 301));
    assert_eq!((playing.has_prev, playing.has_next, playing.rate_permille), (true, true, 1000));

    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Paused),
            position_ns: Some(15_000_000_000),
            duration_ns: Some(120_000_000_000),
            ..Default::default()
        }
    ));
    assert_eq!(external_player_readout(&ps).state, ExternalPlaybackState::Paused);

    // Position-less SeekLanded retains seek_display_ns while clearing seek_pending_ns; both Playing
    // and Paused readouts report the seek target until post-seek Position clears seek_display_ns.
    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Playing),
            position_ns: Some(15_000_000_000),
            duration_ns: Some(120_000_000_000),
            playing_observed: Some(true),
            seek_display_ns: Some(75_000_000_000),
            ..Default::default()
        }
    ));
    let uri_playing_post_seek = external_player_readout(&ps);
    assert_eq!(uri_playing_post_seek.state, ExternalPlaybackState::Playing);
    assert_eq!(uri_playing_post_seek.time_ms, 75_000);

    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Paused),
            position_ns: Some(15_000_000_000),
            duration_ns: Some(120_000_000_000),
            playing_observed: Some(true),
            seek_display_ns: Some(90_000_000_000),
            ..Default::default()
        }
    ));
    let uri_paused_post_seek = external_player_readout(&ps);
    assert_eq!(uri_paused_post_seek.state, ExternalPlaybackState::Paused);
    assert_eq!(uri_paused_post_seek.time_ms, 90_000);

    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Playing),
            position_ns: Some(15_000_000_000),
            duration_ns: Some(120_000_000_000),
            playing_observed: Some(true),
            seek_display_ns: Some(90_000_000_000),
            ..Default::default()
        }
    ));
    let uri_resumed_before_pos = external_player_readout(&ps);
    assert_eq!(uri_resumed_before_pos.state, ExternalPlaybackState::Playing);
    assert_eq!(uri_resumed_before_pos.time_ms, 90_000);

    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Playing),
            position_ns: Some(90_500_000_000),
            duration_ns: Some(120_000_000_000),
            playing_observed: Some(true),
            seek_display_ns: None,
            ..Default::default()
        }
    ));
    assert_eq!(external_player_readout(&ps).time_ms, 90_500);

    // Resolving replacement keeps the incoming request's identity rather than stale outgoing fields.
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    ps.cur_live = Some(plx_plex::plex::livetv::LiveSession {
        key: "/livetv/sessions/old".into(),
        rating_key: String::new(),
    });
    ps.requested_resume_ns = 30_000_000_000;
    ps.request = Some(PlaybackRequest {
        sid: reg_sid,
        rk: "99".into(),
        part: String::new(),
        vcodec: String::new(),
        acodec: String::new(),
        title: String::new(),
        ctx: String::new(),
        preview: false,
        live: None,
        version: None,
        show_rk: String::new(),
        adopted_play_queue: Some(555),
    });
    ps.step_readout(crate::player::readout::ReadoutEvent::ReleaseQueue { queued: true });
    let resolving = external_player_readout(&ps);
    assert_eq!(resolving.state, ExternalPlaybackState::Buffering);
    assert!(resolving.continuing);
    assert_eq!(resolving.machine_id, "mach-reg");
    assert_eq!((resolving.rk.as_str(), resolving.key.as_str()), ("99", "/library/metadata/99"));
    assert_eq!((resolving.pq_id.as_str(), resolving.pq_item_id.as_str(), resolving.pq_version), ("555", "", 0));
    assert_eq!((resolving.time_ms, resolving.duration_ms), (30_000, 0));
    assert!(!resolving.first_frame_shown);
    assert!(!resolving.has_prev && !resolving.has_next && !resolving.live);
    assert_eq!(resolving.rate_permille, 1000);

    // Post-plan Resolving (same item already landed, waiting on release queue) keeps session queue/duration/tracks.
    ps.cur_rk = "99".into();
    ps.cur_live = None;
    let post_plan_attempt = RouteStartAttempt::fixture_n(2);
    ps.begin_attempt_view(post_plan_attempt, crate::player::attempt_view::Backend::Feed);
    assert!(ps.ingest_attempt_facts(
        post_plan_attempt,
        crate::player::attempt_view::Backend::Feed,
        crate::player::attempt_view::AttemptFacts {
            position_ns: Some(33_000_000_000),
            duration_ns: Some(90_000_000_000),
            ..Default::default()
        }
    ));
    let post_plan = external_player_readout(&ps);
    assert_eq!(post_plan.state, ExternalPlaybackState::Buffering);
    assert!(post_plan.continuing);
    assert_eq!((post_plan.pq_id.as_str(), post_plan.pq_item_id.as_str(), post_plan.pq_version), ("88", "7002", 6));
    assert_eq!((post_plan.time_ms, post_plan.duration_ms), (33_000, 90_000));
    assert_eq!((post_plan.audio_stream_id, post_plan.subtitle_stream_id), (201, 301));

    // Paused Feed attempt (frames > 0 with viewer pause) reports Paused, and ReloadSeek(0) beats stale resume.
    ps.step_readout(crate::player::readout::ReadoutEvent::ReleaseQueue { queued: false });
    ps.step_readout(crate::player::readout::ReadoutEvent::CommitPaused { paused: true });
    ps.step_readout(crate::player::readout::ReadoutEvent::FactsIngested(
        plx_playback_contract::feed::FeedRaw {
            frames: 5,
            playpos_ns: 45_000_000_000,
            applied_rate_permille: 1250,
            ..plx_playback_contract::feed::FeedRaw::IDLE
        },
    ));
    ps.step_readout(crate::player::readout::ReadoutEvent::Presented(
        crate::player::readout::Presentation {
            tick: plx_playback_contract::feed::PresentationTick {
                stage: plx_playback_contract::feed::SinkPhase::Priming,
                eos_pushed: false,
            },
            rebuffering: false,
            duration_ns: 90_000_000_000,
            nothing_in_flight: false,
        },
    ));
    let feed_paused = external_player_readout(&ps);
    assert_eq!(feed_paused.state, ExternalPlaybackState::Paused);
    assert_eq!(feed_paused.rate_permille, 1250);

    ps.step_readout(crate::player::readout::ReadoutEvent::SessionReset);
    ps.begin_attempt_view(RouteStartAttempt::fixture_n(3), crate::player::attempt_view::Backend::Feed);
    ps.step_readout(crate::player::readout::ReadoutEvent::ReloadSeek { target_ns: 0 });
    let reload_zero = external_player_readout(&ps);
    assert_eq!(reload_zero.state, ExternalPlaybackState::Buffering);
    assert!(reload_zero.continuing);
    assert_eq!(reload_zero.time_ms, 0, "reload-seek to 0 must not fall back to requested_resume_ns");

    ps.preview = true;
    assert_eq!(external_player_readout(&ps).state, ExternalPlaybackState::Stopped);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn external_player_readout_preserves_queue_across_resolving_and_feed_reload() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    reset_player_control_for_test(&ps);
    set_resolving_for_test(false);

    let reg_sid = plx_plex::plex::register_for_test("mach-pq", "127.0.0.1", 32400, "tok", "cid");
    let rows = vec![
        plx_plex::plex::QueueRow { item_id: 28840, sid: reg_sid, rk: "2116".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 28841, sid: reg_sid, rk: "2117".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 28842, sid: reg_sid, rk: "2118".into(), ..Default::default() },
    ];
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    ps.cur_sid = reg_sid;
    ps.cur_rk = "2116".into();
    ps.pq_id = "4283".into();
    ps.pq_item_id = "28840".into();
    ps.pq_version = 1;
    ps.queue = rows.clone();

    // 1. Queue-item switch while Resolving preserves pq_id, target pq_item_id, pq_version, and neighbors.
    let pending = super::super::queue_navigation::QueueContinuation::capture(&ps, &rows[1])
        .expect("target queue row captured")
        .pending_identity();
    set_resolving_for_test(true);
    ps.queue.clear();
    ps.pending_queue = Some(pending);
    ps.requested_resume_ns = 0;
    ps.request = Some(PlaybackRequest {
        sid: reg_sid,
        rk: "2117".into(),
        part: String::new(),
        vcodec: String::new(),
        acodec: String::new(),
        title: String::new(),
        ctx: String::new(),
        preview: false,
        live: None,
        version: None,
        show_rk: String::new(),
        adopted_play_queue: None,
    });
    let queue_switch_resolving = external_player_readout(&ps);
    assert_eq!(queue_switch_resolving.state, ExternalPlaybackState::Buffering);
    assert!(queue_switch_resolving.continuing);
    assert_eq!(queue_switch_resolving.rk, "2117");
    assert_eq!(queue_switch_resolving.key, "/library/metadata/2117");
    assert_eq!(
        (
            queue_switch_resolving.pq_id.as_str(),
            queue_switch_resolving.pq_item_id.as_str(),
            queue_switch_resolving.pq_version,
        ),
        ("4283", "28841", 1)
    );
    assert_eq!((queue_switch_resolving.has_prev, queue_switch_resolving.has_next), (true, true));

    // 2. Unrelated new item (no pending_queue, no adopted_play_queue) must NOT leak outgoing pq_id.
    ps.pending_queue = None;
    let unrelated_resolving = external_player_readout(&ps);
    assert_eq!(unrelated_resolving.state, ExternalPlaybackState::Buffering);
    assert_eq!(unrelated_resolving.rk, "2117");
    assert_eq!(
        (
            unrelated_resolving.pq_id.as_str(),
            unrelated_resolving.pq_item_id.as_str(),
            unrelated_resolving.pq_version,
        ),
        ("", "", 0)
    );

    // 3. Same-item re-resolve while Resolving preserves ps.pq_id / ps.pq_item_id / ps.pq_version
    //    even when the cloned request carries a matching adopted_play_queue, while a different
    //    adopted_play_queue supersedes the outgoing queue identity.
    ps.request.as_mut().unwrap().rk = "2116".into();
    let same_item_resolving = external_player_readout(&ps);
    assert_eq!(same_item_resolving.state, ExternalPlaybackState::Buffering);
    assert_eq!(
        (
            same_item_resolving.pq_id.as_str(),
            same_item_resolving.pq_item_id.as_str(),
            same_item_resolving.pq_version,
        ),
        ("4283", "28840", 1)
    );
    ps.request.as_mut().unwrap().adopted_play_queue = Some(4283);
    let same_item_adopted = external_player_readout(&ps);
    assert_eq!(
        (
            same_item_adopted.pq_id.as_str(),
            same_item_adopted.pq_item_id.as_str(),
            same_item_adopted.pq_version,
        ),
        ("4283", "28840", 1)
    );
    ps.request.as_mut().unwrap().adopted_play_queue = Some(4284);
    let replaced_queue = external_player_readout(&ps);
    assert_eq!(
        (
            replaced_queue.pq_id.as_str(),
            replaced_queue.pq_item_id.as_str(),
            replaced_queue.pq_version,
        ),
        ("4284", "", 0)
    );
    set_resolving_for_test(false);

    // 4. Internal reload_at after SessionReset emits Buffering + continuing + target time, never Stopped.
    ps.cur_rk = "2117".into();
    ps.pq_item_id = "28841".into();
    ps.queue = rows;
    ps.begin_attempt_view(RouteStartAttempt::fixture_n(4), crate::player::attempt_view::Backend::Feed);
    ps.step_readout(crate::player::readout::ReadoutEvent::SessionReset);
    ps.step_readout(crate::player::readout::ReadoutEvent::ReloadSeek {
        target_ns: 135_000_000_000,
    });
    let reload_seek = external_player_readout(&ps);
    assert_eq!(reload_seek.state, ExternalPlaybackState::Buffering);
    assert!(reload_seek.continuing);
    assert_eq!(reload_seek.time_ms, 135_000);
    assert_eq!(
        (
            reload_seek.pq_id.as_str(),
            reload_seek.pq_item_id.as_str(),
            reload_seek.pq_version,
        ),
        ("4283", "28841", 1)
    );

    // 5. Non-seek Feed launch (Stage::Loading right after SessionReset, before first pump) stays Buffering.
    ps.step_readout(crate::player::readout::ReadoutEvent::SessionReset);
    let mut loading_raw = plx_playback_contract::feed::FeedRaw::IDLE;
    loading_raw.load.stage = Some(plx_playback_contract::feed::SinkPhase::Opening);
    ps.step_readout(crate::player::readout::ReadoutEvent::FactsIngested(loading_raw));
    let reload_loading = external_player_readout(&ps);
    assert_eq!(reload_loading.state, ExternalPlaybackState::Buffering);
    assert!(reload_loading.continuing);
    assert_eq!(
        (
            reload_loading.pq_id.as_str(),
            reload_loading.pq_item_id.as_str(),
            reload_loading.pq_version,
        ),
        ("4283", "28841", 1)
    );

    // 6. True SessionReset with no Stage::Loading and no ReloadSeek reports Stopped (not continuing).
    ps.step_readout(crate::player::readout::ReadoutEvent::SessionReset);
    let stopped = external_player_readout(&ps);
    assert_eq!(stopped.state, ExternalPlaybackState::Stopped);
    assert!(!stopped.continuing);

    reset_player_control_for_test(&ps);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn external_player_readout_uses_recovery_flight_offset_and_guards_early_uri_position() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    reset_player_control_for_test(&ps);
    set_resolving_for_test(false);

    let reg_sid = plx_plex::plex::register_for_test("mach-flight", "127.0.0.1", 32400, "tok", "cid");
    ps.cur_sid = reg_sid;
    ps.cur_rk = "42".into();
    ps.requested_resume_ns = 0;
    ps.request = Some(PlaybackRequest {
        sid: reg_sid,
        rk: "42".into(),
        part: String::new(),
        vcodec: String::new(),
        acodec: String::new(),
        title: String::new(),
        ctx: String::new(),
        preview: false,
        live: None,
        version: None,
        show_rk: String::new(),
        adopted_play_queue: None,
    });

    // Cold-resume transcode rebuild flight: requested_resume_ns is 0, play_pending() is false,
    // and (cur_sid, cur_rk) matches req, so recovery_flight_offset_ns supplies the resume offset.
    let ticket = begin_route_start().expect("route start ticket");
    begin_engineless_flight(ticket.serial, 180_000_000_000);
    let flight_readout = external_player_readout(&ps);
    assert_eq!(flight_readout.state, ExternalPlaybackState::Buffering);
    assert!(flight_readout.continuing);
    assert_eq!(flight_readout.time_ms, 180_000);

    reset_player_control_for_test(&ps);

    // Early URI Position(0) before Playing with requested_resume_ns > 0 and seek_display_ns == None
    // must not overwrite requested_resume_ns until Playing is observed.
    ps.install_backends(plx_playback_contract::BackendSet::URI);
    ps.requested_resume_ns = 120_000_000_000;
    let attempt = RouteStartAttempt::fixture();
    ps.begin_attempt_view(attempt, crate::player::attempt_view::Backend::Uri);
    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Buffering),
            position_ns: Some(0),
            duration_ns: Some(600_000_000_000),
            seek_display_ns: None,
            ..Default::default()
        }
    ));
    let pre_playing = external_player_readout(&ps);
    assert_eq!(pre_playing.state, ExternalPlaybackState::Buffering);
    assert_eq!(
        pre_playing.time_ms, 120_000,
        "early URI Position(0) before Playing must not shadow requested_resume_ns"
    );

    // Once Playing is observed, the reported URI clock takes over.
    assert!(ps.ingest_attempt_facts(
        attempt,
        crate::player::attempt_view::Backend::Uri,
        crate::player::attempt_view::AttemptFacts {
            status: Some(crate::player::PlaybackState::Playing),
            position_ns: Some(120_500_000_000),
            duration_ns: Some(600_000_000_000),
            playing_observed: Some(true),
            seek_display_ns: None,
            ..Default::default()
        }
    ));
    let playing = external_player_readout(&ps);
    assert_eq!(playing.state, ExternalPlaybackState::Playing);
    assert_eq!(playing.time_ms, 120_500);

    reset_player_control_for_test(&ps);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn queue_row_by_id_or_rk_prefers_exact_item_id_and_falls_back_by_rk() {
    let mut ps = PlaybackSession::IDLE;
    let sid = ServerId::from_raw(1);
    ps.cur_sid = sid;
    ps.queue = vec![
        plx_plex::plex::QueueRow { item_id: 11, sid, rk: "dup".into(), ..Default::default() },
        plx_plex::plex::QueueRow { item_id: 12, sid, rk: "dup".into(), ..Default::default() },
    ];
    assert_eq!(
        crate::route::queue_row_by_id_or_rk(&ps, 12, "dup")
            .unwrap()
            .item_id,
        12
    );
    assert!(
        crate::route::queue_row_by_id_or_rk(&ps, 99, "dup").is_none(),
        "explicit missing item_id never falls back to a duplicate rk"
    );
    assert_eq!(
        crate::route::queue_row_by_id_or_rk(&ps, 0, "dup")
            .unwrap()
            .item_id,
        11
    );
    assert!(crate::route::queue_row_by_id_or_rk(&ps, 0, "").is_none());
}

#[test]
fn ephemeral_guest_teardown_keeps_token_for_off_frame_stop_and_wipes_on_settle() {
    use std::time::{Duration, Instant};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    if !plx_net::net::curl_ready() {
        return;
    }

    let cert = std::sync::Arc::new(plx_net::net::mint_cert(&["127.0.0.1"]));
    let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "ephem-teardown");
    let obs = plx_net::net::spawn_observed(std::sync::Arc::clone(&cert), b"{}".to_vec());
    let origin = plx_plex::plex::Origin::parse(&format!("https://127.0.0.1:{}", obs.port)).unwrap();

    let sid = plx_plex::plex::register_ephemeral_companion_with_client_id(
        "m-guest-scrobble",
        &origin,
        "transient-guest-tok",
        None,
        "cid",
    );
    assert!(sid.is_set());
    let guest_client = plx_plex::plex::client_for(sid).expect("ephemeral client resolves");

    apply_plan(
        &mut ps,
        Plan {
            sid,
            sess: "guest-sess-1".into(),
            ..Default::default()
        },
        "101",
    );

    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    let report_th = std::thread::spawn(move || {
        let _ = gate_rx.recv();
    });
    scrobble_stop(&mut ps, Some(("101".into(), 5_000, 60_000)), Some(report_th));

    // Retire the ephemeral slot on the main thread while ScrobbleWork is still waiting on report_th.
    plx_plex::plex::retire_ephemeral_server(sid);
    assert!(plx_plex::plex::client_for(sid).is_none());
    assert!(!plx_plex::plex::is_ephemeral_server(sid));
    assert_eq!(
        guest_client.token_for_test(),
        "transient-guest-tok",
        "live ScrobbleWork hold preserves the transient token across main-thread retirement"
    );

    let _ = gate_tx.send(());
    drain_scrobble();
    assert_eq!(
        guest_client.token_for_test(),
        "",
        "dropping ScrobbleWork after stop settles wipes the retired token"
    );

    let reqs: Vec<String> = obs
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|raw| String::from_utf8_lossy(raw).into_owned())
        .collect();
    let stop_req = reqs
        .iter()
        .find(|r| r.starts_with("POST /:/timeline?"))
        .expect("PMS received stopped timeline POST");
    assert_eq!(query_param(stop_req, "state"), Some("stopped"));
    assert_eq!(
        query_param(stop_req, "X-Plex-Token"),
        Some("transient-guest-tok"),
        "off-frame scrobble_stop must still send the transient token: {stop_req}"
    );

    // Abandoned-plan retirement after main-thread slot retirement (superseding play/cancel race).
    let obs2 = plx_net::net::spawn_observed(std::sync::Arc::clone(&cert), b"{}".to_vec());
    let origin2 =
        plx_plex::plex::Origin::parse(&format!("https://127.0.0.1:{}", obs2.port)).unwrap();
    let sid2 = plx_plex::plex::register_ephemeral_companion_with_client_id(
        "m-guest-abandon",
        &origin2,
        "transient-abandon-tok",
        None,
        "cid",
    );
    assert!(sid2.is_set());
    let guest2_client = plx_plex::plex::client_for(sid2).expect("second ephemeral client");

    let meta = plx_data::stores::metadata::MetadataStore::default();
    let env = ResolveEnv::snapshot(&ps, meta.view(), sid2, "202");
    let plan = Plan {
        sid: sid2,
        sess: "abandoned-sess".into(),
        tsession: "abandoned-tsess".into(),
        client: Some(guest2_client),
        token_hold: env.token_hold.clone(),
        ..Default::default()
    };
    drop(env);
    let resources = abandoned_plan_resources(&plan).expect("abandoned plan carries identities");
    drop(plan);

    // Simulate a superseding play/cancel retiring the ephemeral slot before retire_plan_resources runs.
    plx_plex::plex::retire_ephemeral_server(sid2);
    assert!(plx_plex::plex::client_for(sid2).is_none());
    assert_eq!(guest2_client.token_for_test(), "transient-abandon-tok");

    retire_plan_resources(resources);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !guest2_client.token_for_test().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        guest2_client.token_for_test(),
        "",
        "abandon-stop worker wipes the retired token on completion"
    );

    let reqs2: Vec<String> = obs2
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|raw| String::from_utf8_lossy(raw).into_owned())
        .collect();
    let stop_lines: Vec<&String> = reqs2
        .iter()
        .filter(|r| r.starts_with("GET /video/:/transcode/universal/stop?"))
        .collect();
    assert_eq!(stop_lines.len(), 2, "expected tsession and sess stops: {reqs2:?}");
    for line in stop_lines {
        assert_eq!(
            query_param(line, "X-Plex-Token"),
            Some("transient-abandon-tok"),
            "abandon-stop must still carry the transient token: {line}"
        );
    }
}

#[test]
fn repointed_permanent_server_after_snapshot_uses_new_client_in_build_stream_and_retire() {
    use std::time::{Duration, Instant};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    if !plx_net::net::curl_ready() {
        return;
    }

    let cert = std::sync::Arc::new(plx_net::net::mint_cert(&["127.0.0.1"]));
    let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "repoint-perm");
    let obs1 = plx_net::net::spawn_observed(std::sync::Arc::clone(&cert), MDE_DIRECTPLAY.to_vec());
    let obs2 = plx_net::net::spawn_observed(std::sync::Arc::clone(&cert), MDE_DIRECTPLAY.to_vec());

    let origin1 = plx_plex::plex::Origin::parse(&format!("https://127.0.0.1:{}", obs1.port)).unwrap();
    let origin2 = plx_plex::plex::Origin::parse(&format!("https://127.0.0.1:{}", obs2.port)).unwrap();

    let sid = plx_plex::plex::register_pinned_with_client_id_and_policy(
        "m-repoint-route",
        &origin1,
        "tok-old",
        None,
        "cid",
        plx_plex::plex::ConnectionFacts::default(),
        plx_plex::plex::CredentialPolicy::HttpsOnly,
    );
    let old_client = plx_plex::plex::client_for(sid).expect("initial permanent client");
    old_client.set_link(plx_plex::plex::probe::Location::Local);

    let meta = plx_data::stores::metadata::MetadataStore::default();
    let mut env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-repoint");
    assert!(env.token_hold.is_none(), "permanent snapshot holds no teardown hold");

    // Re-point the permanent server between ResolveEnv::snapshot and build_stream.
    let sid2 = plx_plex::plex::register_pinned_with_client_id_and_policy(
        "m-repoint-route",
        &origin2,
        "tok-new",
        None,
        "cid",
        plx_plex::plex::ConnectionFacts::default(),
        plx_plex::plex::CredentialPolicy::HttpsOnly,
    );
    assert_eq!(sid2, sid);
    let new_client = plx_plex::plex::client_for(sid).expect("re-pointed permanent client");
    new_client.set_link(plx_plex::plex::probe::Location::Local);
    assert_ne!(new_client.instance_gen(), old_client.instance_gen());
    assert_eq!(old_client.token_for_test(), "");

    let part_path = "/library/parts/9001/1/file.mp4";
    env.set_preview(true);
    env.quality = Quality::Original;
    env.direct_play_mode = DirectPlayMode::Forced;
    let mut item = fourk_item(
        sid,
        vec![plx_data::metadata::Stream {
            id: 2,
            index: 1,
            lang_code: "eng".into(),
            codec: "aac".into(),
            channels: 2,
            default: true,
            selected: true,
            ..Default::default()
        }],
    );
    item.rk = "rk-repoint".into();
    env.cached_item = Some(item);

    let plan = super::super::plan::build_stream(
        &plx_base::task::OffFrame::for_test(),
        "rk-repoint",
        part_path,
        "h264",
        "aac",
        &env,
    );
    assert!(
        plan.url.starts_with(&format!("https://127.0.0.1:{}{part_path}", obs2.port)),
        "build_stream must target the re-pointed origin: {}",
        plan.url
    );
    assert_eq!(
        query_param(&plan.url, "X-Plex-Token"),
        Some("tok-new"),
        "build_stream must carry the newly published token: {}",
        plan.url
    );
    assert_eq!(
        plan.client.map(|c| c.instance_gen()),
        Some(new_client.instance_gen()),
        "Plan must capture the newly published Client"
    );

    // Also verify retire_plan_resources prefers the current published Client even if handed a stale one.
    retire_plan_resources(AbandonedPlanResources {
        sid,
        client: Some(old_client),
        token_hold: None,
        identities: vec!["stale-sess".into()],
        live: None,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !obs2
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|raw| raw.starts_with(b"GET /video/:/transcode/universal/stop?"))
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let reqs2: Vec<String> = obs2
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|raw| String::from_utf8_lossy(raw).into_owned())
        .collect();
    assert!(
        reqs2.iter().any(|r| {
            r.starts_with("GET /video/:/transcode/universal/stop?")
                && query_param(r, "X-Plex-Token") == Some("tok-new")
        }),
        "retire_plan_resources must dial the current published Client: {reqs2:?}"
    );
    assert!(
        obs1.requests.lock().unwrap().is_empty(),
        "superseded old_client origin must receive no requests"
    );
}
