"""The synthetic Jellyfin server (`tests/mock_jellyfin.py`): the token it demands, the same answers
for the same seed, no string outside the closed alphabet, the paging and play state the app reads,
and byte ranges on `--media`. Direct `handle()` calls, no sockets; the client's own reading of these
answers over HTTP is `plx_jellyfin`'s `client::mock_server_tests`.

-I drops the script's directory from sys.path, so the module adds it below.
Run: python3 -I tests/test_mock_jellyfin.py
"""
import json
import pathlib
import re
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from mock_jellyfin import TICKS, MockJellyfin  # noqa: E402

WORD = re.compile(r"^s[0-9a-f]{8}$")
ID = re.compile(r"^[0-9a-f]{32}$")
# Strings the protocol itself spells, which the closed alphabet does not cover.
FREE_KEYS = {"Type", "CollectionType", "Codec", "Profile", "Language", "ChannelLayout", "VideoRangeType",
             "DisplayTitle", "Container", "OfficialRating", "ChannelNumber",
             "PremiereDate", "DateCreated", "MediaType", "StartDate", "EndDate", "LastPlayedDate", "Protocol"}


def call(mock, method, url, body=None, token=True):
    headers = {"Authorization": f'MediaBrowser Client="t", Token="{mock.token}"'} if token else {}
    raw = json.dumps(body).encode() if body is not None else b""
    return mock.handle(method, url, headers, raw)


def get(mock, url):
    status, ctype, data = call(mock, "GET", url)[:3]
    assert status == 200, (url, status, data)
    return json.loads(data)


def strings(value, key=""):
    if isinstance(value, dict):
        for k, v in value.items():
            yield from strings(v, k)
    elif isinstance(value, list):
        for v in value:
            yield from strings(v, key)
    elif isinstance(value, str):
        yield key, value


class Auth(unittest.TestCase):
    def setUp(self):
        self.m = MockJellyfin()

    def test_the_public_description_needs_no_token_and_the_library_does(self):
        self.assertEqual(call(self.m, "GET", "/System/Info/Public", token=False)[0], 200)
        self.assertEqual(call(self.m, "GET", "/UserViews?userId=x", token=False)[0], 401)
        self.assertEqual(call(self.m, "GET", "/UserViews?userId=x")[0], 200)
        self.assertEqual(call(self.m, "GET", f"/UserViews?api_key={self.m.token}", token=False)[0], 200)

    def test_only_the_configured_password_signs_in(self):
        ok = call(self.m, "POST", "/Users/AuthenticateByName", {"Username": "mock", "Pw": "mock"}, token=False)
        bad = call(self.m, "POST", "/Users/AuthenticateByName", {"Username": "mock", "Pw": "nope"}, token=False)
        self.assertEqual((ok[0], bad[0]), (200, 401))
        self.assertEqual(json.loads(ok[2])["AccessToken"], self.m.token)

    def test_quick_connect_is_approved_after_the_set_number_of_polls(self):
        m = MockJellyfin(quick_connect_polls=3)
        secret = json.loads(call(m, "POST", "/QuickConnect/Initiate", token=False)[2])["Secret"]
        polls = [json.loads(call(m, "GET", f"/QuickConnect/Connect?secret={secret}", token=False)[2])["Authenticated"]
                 for _ in range(3)]
        self.assertEqual(polls, [False, False, True])
        self.assertEqual(call(m, "POST", "/Users/AuthenticateWithQuickConnect", {"Secret": secret}, token=False)[0], 200)


class Determinism(unittest.TestCase):
    PATHS = ["/UserViews", "/Items?recursive=true&includeItemTypes=Movie,Series&sortBy=SortName",
             "/Persons?searchTerm=", "/Genres"]

    def test_one_seed_answers_byte_for_byte_and_another_does_not(self):
        a, b, c = MockJellyfin(seed=7), MockJellyfin(seed=7), MockJellyfin(seed=8)
        for p in self.PATHS:
            self.assertEqual(call(a, "GET", p)[2], call(b, "GET", p)[2], p)
        self.assertNotEqual(call(a, "GET", self.PATHS[1])[2], call(c, "GET", self.PATHS[1])[2])

    def test_every_free_text_string_is_in_the_closed_alphabet(self):
        m = MockJellyfin()
        everything = get(m, "/Items?recursive=true")["Items"] + get(m, "/UserViews")["Items"]
        everything += get(m, "/LiveTv/Channels")["Items"]
        everything += get(m, "/Items?recursive=true&includeItemTypes=Playlist,BoxSet")["Items"]
        for key, value in strings(everything):
            if key in FREE_KEYS or key.endswith("Id") or key.endswith("Ids") or key.endswith("Tag") or key.endswith("Tags"):
                continue
            if key in ("Primary", "Logo"):  # image tags, keyed by image kind
                continue
            for word in value.split(" "):  # an overview is several words
                self.assertRegex(word, WORD, f"{key}={value!r}")

    def test_a_date_is_midnight_in_the_servers_zone(self):
        for hours, clock in ((0, "00:00"), (2, "22:00"), (-5, "05:00"), (5.5, "18:30")):
            person = MockJellyfin(utc_offset=hours).lib.people[0]
            self.assertEqual([person[k][11:16] for k in ("PremiereDate", "EndDate")], [clock] * 2, hours)

    def test_ids_have_jellyfins_shape(self):
        m = MockJellyfin()
        for item in get(m, "/Items?recursive=true")["Items"]:
            self.assertRegex(item["Id"], ID)


class Library(unittest.TestCase):
    def setUp(self):
        self.m = MockJellyfin()
        views = get(self.m, "/UserViews")["Items"]
        self.movies = next(v["Id"] for v in views if v["CollectionType"] == "movies")
        self.shows = next(v["Id"] for v in views if v["CollectionType"] == "tvshows")

    def test_a_grid_pages_with_a_total(self):
        url = f"/Items?parentId={self.movies}&includeItemTypes=Movie&recursive=true&sortBy=SortName&startIndex=10&limit=5"
        page = get(self.m, url)
        self.assertEqual((len(page["Items"]), page["TotalRecordCount"], page["StartIndex"]), (2, 12, 10))
        count = get(self.m, url.replace("limit=5", "limit=0"))
        self.assertEqual((count["Items"], count["TotalRecordCount"]), ([], 12))

    def test_a_show_has_seasons_and_episodes_in_order(self):
        series = get(self.m, f"/Items?parentId={self.shows}&includeItemTypes=Series")["Items"][0]
        seasons = get(self.m, f"/Shows/{series['Id']}/Seasons")["Items"]
        self.assertEqual([s["IndexNumber"] for s in seasons], [1, 2])
        eps = get(self.m, f"/Shows/{series['Id']}/Episodes?seasonId={seasons[1]['Id']}")["Items"]
        self.assertEqual([(e["ParentIndexNumber"], e["IndexNumber"]) for e in eps], [(2, 1), (2, 2), (2, 3), (2, 4)])
        around = get(self.m, f"/Shows/{series['Id']}/Episodes?adjacentTo={eps[1]['Id']}")["Items"]
        self.assertEqual([e["Id"] for e in around], [e["Id"] for e in eps[:3]])

    def test_show_order_reversed_keeps_each_shows_episodes_in_order(self):
        def listed(order):
            rows = get(self.m, "/Items?recursive=true&includeItemTypes=Episode"
                               f"&sortBy=SeriesSortName,ParentIndexNumber,IndexNumber&sortOrder={order}")["Items"]
            shows = list(dict.fromkeys(e["SeriesName"] for e in rows))
            return shows, [[e["Id"] for e in rows if e["SeriesName"] == show] for show in shows]

        shows, episodes = listed("Ascending,Ascending,Ascending")
        self.assertGreater(len(shows), 1)
        self.assertEqual(listed("Descending,Ascending,Ascending"), (shows[::-1], episodes[::-1]))

    def test_a_reported_position_continues_and_finishing_an_episode_offers_the_next(self):
        series = get(self.m, f"/Items?parentId={self.shows}&includeItemTypes=Series")["Items"][0]
        eps = get(self.m, f"/Shows/{series['Id']}/Episodes")["Items"]
        call(self.m, "POST", "/Sessions/Playing/Stopped", {"ItemId": eps[0]["Id"], "PositionTicks": 60 * TICKS})
        resume = get(self.m, "/UserItems/Resume?includeItemTypes=Movie,Episode")["Items"]
        self.assertEqual([i["Id"] for i in resume], [eps[0]["Id"]])
        self.assertEqual(resume[0]["UserData"]["PlaybackPositionTicks"], 60 * TICKS)
        call(self.m, "POST", "/Sessions/Playing/Stopped", {"ItemId": eps[0]["Id"], "PositionTicks": eps[0]["RunTimeTicks"]})
        self.assertEqual(get(self.m, "/UserItems/Resume")["Items"], [])
        self.assertEqual([i["Id"] for i in get(self.m, "/Shows/NextUp")["Items"]], [eps[1]["Id"]])

    def test_marking_a_series_played_marks_every_episode(self):
        series = get(self.m, f"/Items?parentId={self.shows}&includeItemTypes=Series")["Items"][0]
        call(self.m, "POST", f"/UserPlayedItems/{series['Id']}")
        eps = get(self.m, f"/Shows/{series['Id']}/Episodes")["Items"]
        self.assertTrue(all(e["UserData"]["Played"] for e in eps))
        self.assertEqual(get(self.m, f"/Items/{series['Id']}")["UserData"]["UnplayedItemCount"], 0)

    def test_a_favourite_is_filterable(self):
        movie = get(self.m, f"/Items?parentId={self.movies}&includeItemTypes=Movie&recursive=true")["Items"][3]
        call(self.m, "POST", f"/UserFavoriteItems/{movie['Id']}")
        favs = get(self.m, "/Items?recursive=true&filters=IsFavorite&includeItemTypes=Movie")["Items"]
        self.assertEqual([f["Id"] for f in favs], [movie["Id"]])

    def test_a_mark_made_by_another_client_reaches_the_socket(self):
        collection = get(self.m, "/Items?recursive=true&includeItemTypes=BoxSet")["Items"][0]["Id"]
        favorites = "/Items?recursive=true&filters=IsFavorite&includeItemTypes=BoxSet"
        for on in (True, False):
            self.assertEqual(call(self.m, "POST", f"/_mock/favorite?item={collection}&on={int(on)}", token=False)[0], 200)
            self.assertEqual([c["Id"] for c in get(self.m, favorites)["Items"]], [collection] * on)
            sent = self.m.syncplay.sent[-1]
            self.assertEqual((sent["MessageType"], sent["Data"]["UserId"]), ("UserDataChanged", self.m.user["Id"]))
            self.assertEqual([(d["ItemId"], d["IsFavorite"]) for d in sent["Data"]["UserDataList"]], [(collection, on)])
        self.assertEqual(call(self.m, "POST", "/_mock/favorite?item=none", token=False)[0], 404)

    def test_favorite_collections_hold_as_many_films_as_asked(self):
        favorites = "/Items?recursive=true&filters=IsFavorite&includeItemTypes=BoxSet"
        self.assertEqual(get(self.m, favorites)["Items"], [])
        m = MockJellyfin(favorite_collections=(3, 0, 60))
        sets = get(m, favorites)["Items"]
        self.assertEqual(sorted(c["ChildCount"] for c in sets), [0, 3, 60])
        big = next(c["Id"] for c in sets if c["ChildCount"] == 60)
        page = get(m, f"/Items?parentId={big}&sortBy=PremiereDate&startIndex=48&limit=24")
        self.assertEqual((len(page["Items"]), page["TotalRecordCount"]), (12, 60))

    def test_a_playlist_keeps_its_order_through_add_move_and_remove(self):
        films = [f["Id"] for f in get(self.m, f"/Items?parentId={self.movies}&includeItemTypes=Movie&recursive=true")["Items"][:3]]
        made = call(self.m, "POST", "/Playlists", {"Name": "s0000aaaa", "Ids": films[:2], "UserId": "u"})
        playlist = json.loads(made[2])["Id"]
        self.assertEqual(call(self.m, "POST", f"/Playlists/{playlist}/Items?ids={films[2]}")[0], 204)
        entries = get(self.m, f"/Playlists/{playlist}/Items")["Items"]
        self.assertEqual([e["Id"] for e in entries], films)
        call(self.m, "POST", f"/Playlists/{playlist}/Items/{entries[2]['PlaylistItemId']}/Move/0")
        call(self.m, "DELETE", f"/Playlists/{playlist}/Items?entryIds={entries[0]['PlaylistItemId']}")
        self.assertEqual([e["Id"] for e in get(self.m, f"/Playlists/{playlist}/Items")["Items"]], [films[2], films[1]])
        listed = get(self.m, "/Items?recursive=true&includeItemTypes=Playlist")["Items"]
        self.assertEqual(next(p["ChildCount"] for p in listed if p["Id"] == playlist), 2)

    def test_a_series_added_to_a_playlist_adds_its_episodes(self):
        series = get(self.m, f"/Items?parentId={self.shows}&includeItemTypes=Series")["Items"][0]
        playlist = json.loads(call(self.m, "POST", "/Playlists", {"Name": "s0000aaaa", "Ids": [series["Id"]]})[2])["Id"]
        eps = [e["Id"] for e in get(self.m, f"/Shows/{series['Id']}/Episodes")["Items"]]
        self.assertEqual([e["Id"] for e in get(self.m, f"/Playlists/{playlist}/Items")["Items"]], eps)

    def test_deleting_a_series_takes_its_episodes_and_their_playlist_entries(self):
        series = get(self.m, f"/Items?parentId={self.shows}&includeItemTypes=Series")["Items"][0]
        eps = get(self.m, f"/Shows/{series['Id']}/Episodes")["Items"]
        playlist = json.loads(call(self.m, "POST", "/Playlists", {"Name": "s0000aaaa", "Ids": [eps[0]["Id"]]})[2])["Id"]
        self.assertEqual(call(self.m, "DELETE", f"/Items/{series['Id']}")[0], 204)
        self.assertEqual(call(self.m, "GET", f"/Items/{eps[0]['Id']}")[0], 404)
        self.assertEqual(get(self.m, f"/Playlists/{playlist}/Items")["Items"], [])

    def test_an_items_collections_are_listed_by_name_with_their_members(self):
        def held(item):
            return get(self.m, f"/Items/{item['Id']}/Collections?fields=ChildCount")["Items"]

        films = [i for i in self.m.lib.items.values() if i["Type"] == "Movie"]
        self.assertEqual([[c["ChildCount"] for c in held(f)] for f in films],
                         [[4]] * 4 + [[1], [1, 2], [2], [2], [2], [2], [2], []])
        self.assertEqual(held(films[7])[0]["Name"], held(films[9])[0]["Name"])
        self.assertNotEqual(held(films[7])[0]["Id"], held(films[9])[0]["Id"])
        collection = held(films[0])[0]["Id"]
        members = get(self.m, f"/Items?parentId={collection}&sortBy=PremiereDate,Name")["Items"]
        self.assertEqual([i["Id"] for i in members], [f["Id"] for f in films[:4]])
        call(self.m, "DELETE", f"/Items/{films[1]['Id']}")
        self.assertEqual(held(films[0])[0]["ChildCount"], 3)
        call(self.m, "DELETE", f"/Items/{collection}")
        self.assertEqual((held(films[0]), films[0]["Id"] in self.m.lib.items), ([], True))

    def test_a_server_before_12_has_no_collections_of_an_item(self):
        old = MockJellyfin(server_version="10.11.5")
        film = next(i["Id"] for i in old.lib.items.values() if i["Type"] == "Movie")
        self.assertEqual(call(old, "GET", f"/Items/{film}/Collections")[0], 404)

    def test_an_image_is_a_png(self):
        movie = get(self.m, f"/Items?parentId={self.movies}&includeItemTypes=Movie&recursive=true")["Items"][0]
        status, ctype, data = call(self.m, "GET", f"/Items/{movie['Id']}/Images/Primary?quality=90", token=False)[:3]
        self.assertEqual((status, ctype, data[:8]), (200, "image/png", b"\x89PNG\r\n\x1a\n"))


class Playback(unittest.TestCase):
    def movie(self, m):
        return get(m, "/Items?includeItemTypes=Movie&recursive=true&limit=1")["Items"][0]["Id"]

    def test_a_direct_play_by_default_and_the_named_reasons_with_a_flag(self):
        m = MockJellyfin()
        direct = json.loads(call(m, "POST", f"/Items/{self.movie(m)}/PlaybackInfo", {})[2])["MediaSources"][0]
        self.assertTrue(direct["SupportsDirectPlay"])
        self.assertNotIn("TranscodingUrl", direct)
        m = MockJellyfin(transcode_reasons="AudioCodecNotSupported,ContainerBitrateExceedsLimit")
        conv = json.loads(call(m, "POST", f"/Items/{self.movie(m)}/PlaybackInfo", {})[2])["MediaSources"][0]
        self.assertFalse(conv["SupportsDirectPlay"])
        self.assertIn("TranscodeReasons=AudioCodecNotSupported%2CContainerBitrateExceedsLimit", conv["TranscodingUrl"])

    def test_the_named_error_refuses_every_item(self):
        m = MockJellyfin(playback_error="NotAllowed")
        refused = json.loads(call(m, "POST", f"/Items/{self.movie(m)}/PlaybackInfo", {})[2])
        self.assertEqual(refused, {"MediaSources": [], "ErrorCode": "NotAllowed"})

    def test_media_is_served_whole_and_by_range(self):
        with tempfile.NamedTemporaryFile(suffix=".mkv") as f:
            f.write(bytes(range(256)) * 4)
            f.flush()
            m = MockJellyfin(media=f.name)
            item = self.movie(m)
            whole = m.handle("GET", f"/Videos/{item}/stream.mkv?static=true&api_key={m.token}")
            self.assertEqual((whole[0], len(whole[2])), (200, 1024))
            part = m.handle("GET", f"/Videos/{item}/stream.mkv?api_key={m.token}", {"Range": "bytes=256-511"})
            self.assertEqual((part[0], part[2], part[3]["Content-Range"]), (206, bytes(range(256)), "bytes 256-511/1024"))
            tail = m.handle("GET", f"/Videos/{item}/stream.mkv?api_key={m.token}", {"Range": "bytes=-16"})
            self.assertEqual(tail[2], bytes(range(240, 256)))
            past = m.handle("GET", f"/Videos/{item}/stream.mkv?api_key={m.token}", {"Range": "bytes=5000-"})
            self.assertEqual(past[0], 416)
            over = m.handle("GET", f"/Videos/{item}/stream.mkv?api_key={m.token}", {"Range": "bytes=1000-99999"})
            self.assertEqual((over[0], len(over[2]), over[3]["Content-Range"], over[3]["Content-Length"]),
                             (206, 24, "bytes 1000-1023/1024", "24"))

    def test_a_stream_that_embeds_a_subtitle_is_the_remux_carrying_it(self):
        with tempfile.NamedTemporaryFile(suffix=".mkv") as plain, tempfile.TemporaryDirectory() as d:
            plain.write(b"p" * 8)
            plain.flush()
            with open(f"{d}/emb-5.mkv", "wb") as f:
                f.write(b"e" * 16)
            m = MockJellyfin(media=plain.name, subtitles=("pgssub", "ass", "subrip"), video_kbps=40_000,
                             embedded_media=f"{d}/emb-{{index}}.mkv")
            item = self.movie(m)
            url = f"/Videos/{item}/stream.mkv?api_key={m.token}"
            self.assertEqual(len(m.handle("GET", url)[2]), 8)
            self.assertEqual(len(m.handle("GET", url + "&SubtitleStreamIndex=5&SubtitleMethod=Encode")[2]), 8)
            self.assertEqual(len(m.handle("GET", url + "&subtitleStreamIndex=5&subtitleMethod=Embed")[2]), 16)
            self.assertEqual(m.handle("GET", url + "&SubtitleStreamIndex=4&SubtitleMethod=Embed")[0], 404, "no remux for it")
            streams = get(m, f"/Items/{item}")["MediaSources"][0]["MediaStreams"]
            self.assertEqual([s["Codec"] for s in streams if s["Type"] == "Subtitle"], ["pgssub", "ass", "subrip"])
            self.assertEqual(streams[0]["BitRate"], 40_000_000)

    def test_without_media_a_stream_is_404(self):
        m = MockJellyfin()
        self.assertEqual(m.handle("GET", f"/Videos/{self.movie(m)}/stream.mkv?api_key={m.token}")[0], 404)


class LiveTv(unittest.TestCase):
    def test_the_guide_fills_the_window_on_a_half_hour_grid(self):
        m = MockJellyfin()
        progs = get(m, "/LiveTv/Programs?minEndDate=2026-11-29T10:10:00Z&maxStartDate=2026-11-29T12:00:00Z")["Items"]
        starts = sorted({p["StartDate"][:16] for p in progs})
        self.assertEqual(starts, ["2026-11-29T10:00", "2026-11-29T10:30", "2026-11-29T11:00", "2026-11-29T11:30"])
        self.assertEqual(len(progs), 4 * 3)
        channels = get(m, "/LiveTv/Channels")["Items"]
        self.assertTrue(all(c["CurrentProgram"]["ChannelId"] == c["Id"] for c in channels))


class SyncPlay(unittest.TestCase):
    def setUp(self):
        self.m = MockJellyfin(syncplay_room="sroom")
        self.sp = self.m.syncplay

    def heard(self):
        out = [(msg["MessageType"], msg["Data"].get("Type") or msg["Data"].get("Command")) for msg in self.sp.sent]
        self.sp.sent.clear()
        return out

    def post(self, action, body=None):
        self.assertEqual(call(self.m, "POST", f"/SyncPlay/{action}", body or {})[0], 204)

    def test_the_seeded_room_is_listed_with_the_partner_in_it(self):
        (room,) = get(self.m, "/SyncPlay/List")
        self.assertEqual((room["GroupName"], room["Participants"], room["State"]), ("sroom", [self.sp.partner], "Idle"))

    def test_a_title_started_for_the_group_waits_for_the_app_then_plays_at_a_moment_ahead(self):
        (room,) = get(self.m, "/SyncPlay/List")
        self.post("Join", {"GroupId": room["GroupId"]})
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "GroupJoined"), ("SyncPlayGroupUpdate", "StateUpdate")])
        movie = next(i for i, v in self.m.lib.items.items() if v["Type"] == "Movie")
        self.post("SetNewQueue", {"PlayingQueue": [movie], "PlayingItemPosition": 0, "StartPositionTicks": 60 * TICKS})
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "PlayQueue"), ("SyncPlayGroupUpdate", "StateUpdate")])
        self.post("Ready", {"PositionTicks": 60 * TICKS, "IsPlaying": False})
        unpause = self.sp.sent[-1]["Data"]
        self.assertEqual((unpause["Command"], unpause["PositionTicks"]), ("Unpause", 60 * TICKS))
        self.post("Pause")
        self.assertEqual(self.heard()[-1], ("SyncPlayCommand", "Pause"))
        self.post("Seek", {"PositionTicks": 90 * TICKS})
        self.assertEqual(self.heard(), [("SyncPlayCommand", "Seek"), ("SyncPlayGroupUpdate", "StateUpdate")])
        self.post("Ready", {"PositionTicks": 89 * TICKS})
        self.assertEqual(self.heard(), [("SyncPlayCommand", "Seek")], "a member a second off is sent to the mark again")
        self.post("Ready", {"PositionTicks": 90 * TICKS})
        self.assertEqual(self.heard()[-1], ("SyncPlayCommand", "Pause"), "a seek while paused rests paused")
        self.post("Leave")
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "GroupLeft")])
        self.assertEqual(get(self.m, "/SyncPlay/List")[0]["Participants"], [self.sp.partner])

    def test_a_group_does_not_wait_for_an_app_that_asked_it_not_to(self):
        self.post("New", {"GroupName": "mine"})
        self.post("SetIgnoreWait", {"IgnoreWait": True})
        call(self.m, "POST", "/_mock/syncplay?do=play", token=False)
        self.assertEqual(self.heard()[-1], ("SyncPlayCommand", "Unpause"))

    def test_the_partner_acts_in_the_apps_group_and_a_gone_group_says_so(self):
        self.assertEqual(call(self.m, "POST", "/_mock/syncplay?do=pause", token=False)[0], 409)
        self.post("New", {"GroupName": "mine"})
        self.assertEqual(json.loads(call(self.m, "POST", "/_mock/syncplay?do=play&ms=5000", token=False)[2])["State"], "Waiting")
        self.heard()
        self.post("Join", {"GroupId": "0" * 32})
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "GroupDoesNotExist")])

    def test_the_world_around_the_app_is_scripted(self):
        script = lambda what: json.loads(call(self.m, "POST", f"/_mock/syncplay?do={what}", token=False)[2] or b"null")
        denied = script("room&name=locked&deny=1")
        self.post("Join", {"GroupId": denied["GroupId"]})
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "LibraryAccessDenied")])
        script(f"delete&group={denied['GroupId']}")
        self.assertEqual([g["GroupName"] for g in get(self.m, "/SyncPlay/List")], ["sroom"])
        script("fail-list&n=1")
        self.assertEqual(call(self.m, "GET", "/SyncPlay/List")[0], 500)
        self.assertEqual(call(self.m, "GET", "/SyncPlay/List")[0], 200, "one failure, as asked")
        playing = script("room&name=busy&playing=1&ms=30000")
        self.assertEqual(playing["State"], "Playing")
        script("hold-joins")
        self.post("Join", {"GroupId": playing["GroupId"]})
        self.assertEqual(self.heard(), [], "taken, not answered")
        script("late-join")
        self.assertEqual(self.heard()[0], ("SyncPlayGroupUpdate", "GroupJoined"))
        script("partner-join&name=Cy")
        script("partner-leave&name=Cy")
        script("stop")
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "UserJoined"), ("SyncPlayGroupUpdate", "UserLeft"),
                                        ("SyncPlayGroupUpdate", "StateUpdate"), ("SyncPlayCommand", "Stop")])
        script("forget")
        self.post("Pause")
        self.assertEqual(self.heard(), [("SyncPlayGroupUpdate", "NotInGroup")], "a restarted server knows no group")

    def test_an_answer_reaches_the_socket_only_from_the_session_the_token_was_signed_in_under(self):
        import queue
        m = MockJellyfin(syncplay_room="sroom", token_device="older-install")
        (room,) = get(m, "/SyncPlay/List")
        socket = queue.Queue()
        m.syncplay.sockets.append(socket)
        identity = 'MediaBrowser Client="FinNative", Device="TV", DeviceId="install", Version="1"'
        sign_in = json.dumps({"Username": "mock", "Pw": "mock"}).encode()
        self.assertEqual(m.handle("POST", "/Users/AuthenticateByName", {"Authorization": identity}, sign_in)[0], 200)

        def join(header):
            m.handle("POST", "/SyncPlay/Join", {"Authorization": f'{header}, Token="{m.token}"'},
                     json.dumps({"GroupId": room["GroupId"]}).encode())
            return [json.loads(socket.get_nowait())["Data"]["Type"] for _ in range(socket.qsize())]

        self.assertEqual(join(identity), [], "the header names another device than the token's: another session")
        self.assertIn("GroupJoined", join('MediaBrowser Device="TV", Version="1"'), "the token's own session")

    def test_the_socket_carries_the_pushes_and_answers_keepalive(self):
        import base64
        import os
        import socket
        import threading
        from http.server import ThreadingHTTPServer

        from mock_jellyfin import handler_for
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(self.m))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        sock = socket.create_connection(server.server_address, timeout=5)
        self.addCleanup(sock.close)
        key = base64.b64encode(os.urandom(16)).decode()
        sock.sendall(f"GET /socket?api_key={self.m.token}&deviceId=t HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
                     f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
        f = sock.makefile("rb")
        self.assertIn(b"101", f.readline())
        while f.readline() not in (b"\r\n", b""):
            pass

        def message():
            b0, n = f.read(2)
            if n == 126:
                n = int.from_bytes(f.read(2), "big")
            return json.loads(f.read(n))

        self.assertEqual(message()["MessageType"], "ForceKeepAlive")
        body, mask = json.dumps({"MessageType": "KeepAlive"}).encode(), b"\x01\x02\x03\x04"
        sock.sendall(bytes([0x81, 0x80 | len(body)]) + mask + bytes(c ^ mask[i % 4] for i, c in enumerate(body)))
        self.assertEqual(message()["MessageType"], "KeepAlive")
        call(self.m, "POST", "/SyncPlay/New", {"GroupName": "mine"})
        self.assertEqual(message()["Data"]["Type"], "GroupJoined")


if __name__ == "__main__":
    unittest.main()
