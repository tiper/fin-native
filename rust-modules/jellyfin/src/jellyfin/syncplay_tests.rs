use super::*;

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("test JSON")
}

#[test]
fn a_command_reads_its_order_moment_and_position() {
    let data = json(
        r#"{"GroupId":"6d1e-g","PlaylistItemId":"AB-CD","When":"2026-12-11T09:00:00.250Z","PositionTicks":600000000,"Command":"Unpause","EmittedAt":"2026-12-11T08:59:59Z"}"#,
    );
    let heard = read("SyncPlayCommand", &data).expect("a command");
    assert_eq!(
        heard,
        Heard::Command(Command {
            group: "6d1e-g".into(),
            entry: Some("abcd".into()),
            order: Order::Unpause,
            when_ms: iso_to_unix_ms("2026-12-11T09:00:00.250Z").unwrap(),
            position_ms: Some(60_000),
        })
    );
    let stop = json(r#"{"GroupId":"g","PlaylistItemId":"","When":"2026-12-11T09:00:00Z","Command":"Stop"}"#);
    let Some(Heard::Command(stop)) = read("SyncPlayCommand", &stop) else { panic!("a stop") };
    assert_eq!((stop.order, stop.position_ms, stop.entry), (Order::Stop, None, None), "an empty entry names none");
    assert_eq!(read("SyncPlayCommand", &json(r#"{"GroupId":"g","When":"x","Command":"Pause"}"#)), None, "no moment, no command");
    assert_eq!(read("SyncPlayCommand", &json(r#"{"GroupId":"g","When":"2026-12-11T09:00:00Z","Command":"Dance"}"#)), None);
}

#[test]
fn group_updates_read_as_the_changes_they_are() {
    let update = |text: &str| match read("SyncPlayGroupUpdate", &json(text)) {
        Some(Heard::Update(update)) => update,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        update(r#"{"GroupId":"g1","Type":"GroupJoined","Data":{"GroupId":"g1","GroupName":"Ana","State":"Paused","Participants":["Ana","Ben"],"LastUpdatedAt":"2026-12-11T09:00:00Z"}}"#),
        Update::Joined(Group { id: "g1".into(), name: "Ana".into(), people: vec!["Ana".into(), "Ben".into()] })
    );
    assert_eq!(update(r#"{"GroupId":"g1","Type":"GroupLeft","Data":"g1"}"#), Update::Left("g1".into()));
    assert_eq!(update(r#"{"GroupId":"g1","Type":"UserLeft","Data":"Ben"}"#), Update::UserLeft("Ben".into()));
    assert_eq!(read("SyncPlayGroupUpdate", &json(r#"{"GroupId":"g1","Type":"StateUpdate","Data":{"State":"Waiting","Reason":"Seek"}}"#)), None);
    assert_eq!(update(r#"{"GroupId":"g1","Type":"GroupDoesNotExist","Data":""}"#), Update::Gone);
    assert_eq!(update(r#"{"GroupId":"g1","Type":"NotInGroup","Data":""}"#), Update::NotInGroup);
    assert_eq!(update(r#"{"GroupId":"g1","Type":"LibraryAccessDenied","Data":""}"#), Update::Denied);
    assert_eq!(read("SyncPlayGroupUpdate", &json(r#"{"GroupId":"g1","Type":"Unknown"}"#)), None);
}

#[test]
fn a_play_queue_names_the_entry_everyone_plays_and_where() {
    let text = r#"{"GroupId":"g1","Type":"PlayQueue","Data":{"Reason":"NewPlaylist","LastUpdate":"2026-12-11T09:00:00Z",
        "Playlist":[{"ItemId":"11111111-AAAA-0000-0000-000000000000","PlaylistItemId":"E-1"},{"ItemId":"22222222-0000-0000-0000-000000000000","PlaylistItemId":"E-2"}],
        "PlayingItemIndex":1,"StartPositionTicks":12340000,"IsPlaying":true,"ShuffleMode":"Sorted","RepeatMode":"RepeatNone"}}"#;
    let Some(Heard::Update(Update::Queue(queue))) = read("SyncPlayGroupUpdate", &json(text)) else { panic!("a queue") };
    assert_eq!(queue.playing, Some(Entry { item: "22222222000000000000000000000000".into(), entry: "e2".into() }));
    assert_eq!(queue.start_ms, 1234);
    let empty = r#"{"GroupId":"g1","Type":"PlayQueue","Data":{"Playlist":[],"PlayingItemIndex":-1,"StartPositionTicks":0,"IsPlaying":false}}"#;
    let Some(Heard::Update(Update::Queue(queue))) = read("SyncPlayGroupUpdate", &json(empty)) else { panic!("a queue") };
    assert_eq!(queue.playing, None);
}

#[test]
fn requests_go_to_their_endpoints_with_the_bodies_the_server_reads() {
    assert_eq!(Request::List.verb_path(), (Verb::Get, "/SyncPlay/List".into()));
    assert_eq!(Request::Time.verb_path(), (Verb::Get, "/GetUtcTime".into()));
    assert_eq!(Request::Play { item: "i".into(), position_ms: 0 }.verb_path(), (Verb::Post, "/SyncPlay/SetNewQueue".into()));
    let body = |r: Request| serde_json::from_str::<serde_json::Value>(&r.body().expect("a body")).unwrap();
    assert_eq!(body(Request::Create { name: "Ana".into() }), json(r#"{"GroupName":"Ana"}"#));
    assert_eq!(body(Request::Seek { position_ms: 1500 }), json(r#"{"PositionTicks":15000000}"#));
    assert_eq!(
        body(Request::Play { item: "abc".into(), position_ms: 2000 }),
        json(r#"{"PlayingQueue":["abc"],"PlayingItemPosition":0,"StartPositionTicks":20000000}"#)
    );
    let report = Report { when_ms: 1_764_151_200_045, position_ms: 1000, playing: false, entry: "e2".into() };
    assert_eq!(
        body(Request::Ready(report)),
        json(r#"{"When":"2025-11-26T10:00:00.045Z","PositionTicks":10000000,"IsPlaying":false,"PlaylistItemId":"e2"}"#)
    );
    assert_eq!(Request::Pause.body(), None);
}

#[test]
fn answers_read_the_list_and_the_servers_clock() {
    let list = br#"[{"GroupId":"g1","GroupName":"Ana","State":"Playing","Participants":["Ana"]},{"GroupName":"no id"}]"#;
    let Answer::Groups(Some(groups)) = answer(&Request::List, Some(200), list) else { panic!("groups") };
    assert_eq!(groups.len(), 1, "a group without an id is no group");
    assert_eq!(answer(&Request::List, Some(403), list), Answer::Groups(None));
    assert_eq!(answer(&Request::List, None, b""), Answer::Groups(None));
    let time = br#"{"RequestReceptionTime":"2026-12-11T09:00:00.100Z","ResponseTransmissionTime":"2026-12-11T09:00:00.104Z"}"#;
    assert_eq!(answer(&Request::Time, Some(200), time), Answer::Time(iso_to_unix_ms("2026-12-11T09:00:00.102Z")));
    assert!(answer(&Request::Pause, Some(204), b"").took());
    assert_eq!(answer(&Request::Pause, Some(403), b""), Answer::Done(Some(403)));
    assert!(!answer(&Request::Pause, None, b"").took());
}

#[test]
fn heard_messages_wait_for_the_frame_in_order() {
    take();
    hear(Heard::Update(Update::Left("g1".into())));
    hear(Heard::Update(Update::NotInGroup));
    assert_eq!(take(), [Heard::Update(Update::Left("g1".into())), Heard::Update(Update::NotInGroup)]);
    assert_eq!(take(), []);
}
