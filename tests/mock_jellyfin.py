#!/usr/bin/env python3
"""A SYNTHETIC Jellyfin server: enough of the REST surface `plx_jellyfin` requests for FinNative to
sign in, reach Home, browse a movie and a TV library, open a detail page, a season, a person,
search, mark played, favourite, start a play and report its progress, list Live TV, make and edit
playlists (one is seeded), and delete an item (the user may delete, so try it here, never on a real
server).

Why it exists: the Jellyfin layer was otherwise proven only by its unit tests' canned answers and by
a real server. This one runs anywhere, answers the same way every time, and holds no household
data, so the simulator can be pointed at it and a run against it can be recorded and committed.

Like `mock_pms.py`, every string a real server would fill with a title, a name, a summary or a
genre is drawn from one CLOSED ALPHABET, `s` + eight lowercase hex digits (`s3fa90c12`), plus the
protocol's own constants (`Movie`, `h264`, `tvshows`, ...). Ids are 32 lowercase hex digits, the
form Jellyfin sends. The generated library comes from `--seed`; the Live TV guide (on a fixed
half-hour grid) and the `LastPlayedDate` a play or a mark writes follow the clock.

What it is NOT: a Jellyfin emulator. It answers the paths `rust-modules/jellyfin/src/jellyfin/
paths.rs` and `livetv.rs` build, with the fields `dto.rs` and `playback_info.rs` read. An unknown
path, top-level or under `/Items/{id}` or `/Playlists/{id}`, gets an empty `QueryResult` (GET) or a
204 (a write) and a line on stderr naming it, so extending it is one branch. `/Sessions/...` and
`/Videos/...` answer as play reports and streams without that line.

Signing in:
- Password: `--username` / `--password` (default `mock` / `mock`, test values for this mock only).
- Quick Connect: `/QuickConnect/Initiate` answers code `123456`; the code counts as approved once it
  has been polled `--quick-connect-polls` times (default 1), so the app's flow completes unattended.
- Discovery: with `--discovery`, the mock also answers `Who is JellyfinServer?` on UDP 7359.

Every call after sign-in needs the token (`Token="..."` in `Authorization`, or `api_key` in the
URL), as a real server does; without it the answer is 401. Pictures (`…/Images/…`, the user's avatar
included) answer without one, as a real server's do. `POST /Sessions/Logout` ends the sign-in: the
token is refused (401) from then on, and the next sign-in is given a new one.

Playback: `/Items/{id}/PlaybackInfo` answers a direct play by default. `--transcode-reasons R1,R2`
answers every item with `SupportsDirectPlay: false` and a `TranscodingUrl` naming those
`TranscodeReasons` (commas escaped as `%2C`, as the real server writes them, and the `audioStreamIndex` the request named, else the default audio track), which is how the verdict path (`playback_info::verdict`) is reached.
`--playback-error NotAllowed` refuses every item with that `ErrorCode` and no source. `--media
FILE` serves that one file, with byte ranges, for every `/Videos/{id}/stream*` request; without it
the stream answers 404 (the desktop simulator plays no video). Progress the app reports
(`/Sessions/Playing/Progress`, `/Stopped`) moves the item's resume point, so Continue Watching and
Next Up follow what was played.

SyncPlay (Watch Party): `/SyncPlay/...` keeps groups, and `/socket` is a websocket that carries their
`SyncPlayCommand` and `SyncPlayGroupUpdate` messages to the app. Every group holds one scripted
partner, a member that is always ready, so a group waits only for the app. `--syncplay-room` seeds a
room the partner is in. `POST /_mock/syncplay?do=...` (no token) plays the rest of the world:
`pause`, `unpause`, `seek&ms=N`, `play&item=ID&ms=N`, `stop`, `partner-join&name=X` and
`partner-leave&name=X` act in the app's group, as a second television would; `room&name=X` opens
another room (`&deny=1`: one whose title the app's user may not play; `&playing=1&ms=N`: one already
playing a movie), `delete&group=ID` removes one, `fail-list&n=N` fails the next room lists,
`hold-joins` then `late-join` answers a join only after the app gave up on it, and `forget` drops the
app's membership without a word, as a server restart does; `state` reads the app's group, its
position, and whether the group's messages reach the app's socket (`Heard`).

Sessions: a real server files each request under the session named by its `Authorization` header's
`Client` and `DeviceId`, and where the header leaves one out (and on the socket, which carries only
the token) under the one recorded with the token at sign-in. SyncPlay answers go to the session that
asked, so they reach the socket only when the two agree. `--token-device ID` records the sign-in
under another `DeviceId`, as a token from an older install of the app is.

Subtitles: `--subtitle-codecs pgssub,ass,subrip` sets the codecs of the subtitle streams every item
lists (from index 3), and `--video-kbps` its bitrate (a Part above 30000 kbps is one the app's side
reader is not admitted to read, so a conversion must carry the track). A stream request naming
`SubtitleMethod=Embed` is answered from `--embedded-media`, a file name with `{index}` for the
requested `SubtitleStreamIndex`: the remux the server would make, carrying that one track.

Dates: a release, a birth and a death are calendar dates, which a server stores as its own midnight
and sends in UTC. `--utc-offset HOURS` is the server's zone (`2`: 22:00 the evening before, `-5`:
05:00 the same day); the dates meant stay the same.

Collections: the library seeds some (`Library.add_collections`), listed as `BoxSet`, and
`/Items/{id}/Collections` answers the ones holding an item by name, as Jellyfin 12 does. `--server-version
10.11.5` is a server from before that route, which answers it 404. A collection's members answer under its
id as `parentId`, though none names it as its parent. `--favorite-collections 3,0,60` adds one collection
per number, holding that many films (the generated library grows to hold them; `--titles` does not, so there
it holds at most the titles given), each a favourite of the user's; without it none is.

Videos: `--home-videos N` and `--music-videos N` each add a library, of N home videos or N music videos.
The home videos sit among 40 newer photos, as a phone's do.

Another client of the same user: `POST /_mock/favorite?item=ID` (`&on=0` to take it off; no token) marks a
favourite as one would, and the socket carries the `UserDataChanged` every mark sends, the app's own included.

A request that fails: `POST /_mock/fail?path=TEXT&n=N` (no token) answers the next N requests whose
address holds TEXT (case ignored) with a 500, as a slow or overloaded server does; `n=-1` fails every one
until `n=0` stops it. `path=Items/Latest` fails Recently Added; `path=UserItems/Resume` Continue Watching.

Titles: every generated title starts with `s`, so an A-Z order has one letter. `--titles "9 s,Ábaco,Zebra"`
names the libraries instead: one film and one show per title given, still with generated ids. These
titles are the one exception to the closed alphabet, so a run recorded with them is not committed. A sort
by name ignores case and accents and show order does not, as Jellyfin 10.11 sorts, whatever version
the mock reports (`--server-version`).

Run: python3 -I tests/mock_jellyfin.py --port 8096
Then sign in from the simulator at http://127.0.0.1:8096 as mock / mock.
"""

from __future__ import annotations

import argparse
import calendar
import hashlib
import json
import base64
import os
import queue
import re
import socket
import struct
import sys
import threading
import time
import unicodedata
import urllib.parse
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

TICKS = 10_000_000  # Jellyfin's ticks per second
EPOCH = 1_767_225_600  # 2026-01-01T00:00:00Z: every generated item date is an offset from it
FILMS = ("Movie", "Video", "MusicVideo")
PLAYABLE = (*FILMS, "Episode")  # the types that play, as against those that hold others
QUICK_CONNECT_CODE = "123456"
AUTH_PARAM = re.compile(r'(\w+)="([^"]*)"')  # one `Name="value"` of an Authorization header
SERVER_VERSION = "12.0.0"
COLLECTIONS_OF_ITEM_SINCE = 12  # the first major version with `/Items/{id}/Collections`
DISCOVERY_PORT = 7359  # fixed by the protocol: only `--discovery` binds it, never a test


def iso(unix: int) -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S.0000000Z", time.gmtime(unix))


def iso_ms(t: float) -> str:
    whole = int(t)
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(whole)) + f".{int((t - whole) * 1000):03d}Z"


def iso_to_unix(stamp: str) -> int:
    try:
        return calendar.timegm(time.strptime(stamp[:19], "%Y-%m-%dT%H:%M:%S"))
    except ValueError:
        return 0


def clean(name: str) -> str:
    """A name as the server sorts it: no case, no accents."""
    plain = name.lower().translate(str.maketrans("øł", "ol"))
    return "".join(c for c in unicodedata.normalize("NFD", plain) if not unicodedata.combining(c))


class Words:
    """The closed alphabet: `s` + eight hex digits, one per label, the same for one seed."""

    def __init__(self, seed: int) -> None:
        self.seed = seed

    def _hex(self, label: str, n: int) -> str:
        return hashlib.sha256(f"{self.seed}:{label}".encode()).hexdigest()[:n]

    def word(self, label: str) -> str:
        return "s" + self._hex(label, 8)

    def id(self, label: str) -> str:
        return self._hex("id:" + label, 32)

    def number(self, label: str, lo: int, hi: int) -> int:
        return lo + int(self._hex("n:" + label, 8), 16) % (hi - lo + 1)


def png(rgb: tuple[int, int, int], width: int = 2, height: int = 3) -> bytes:
    """A solid-colour PNG: every image the mock serves, in its item's own colour."""
    row = b"\x00" + bytes(rgb) * width
    raw = row * height

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


SUBTITLES = ("subrip", "subrip")


def streams(w: Words, label: str, subtitles: tuple[str, ...] = SUBTITLES, kbps: int = 8_000,
            audio2: str = "ac3") -> list[dict]:
    """One video, two audio and the given subtitle streams (the codecs, in order), as the server
    describes an mkv."""
    return [
        {"Type": "Video", "Index": 0, "Codec": "h264", "Profile": "High", "Width": 1920, "Height": 1080,
         "BitRate": kbps * 1000, "BitDepth": 8, "AverageFrameRate": 23.976, "RealFrameRate": 23.976,
         "VideoRangeType": "SDR", "IsDefault": True, "DisplayTitle": "1080p H264 SDR"},
        {"Type": "Audio", "Index": 1, "Codec": "aac", "Language": "eng", "Channels": 6, "ChannelLayout": "5.1",
         "SampleRate": 48000, "BitRate": 384_000, "IsDefault": True, "DisplayTitle": "English - AAC - 5.1"},
        {"Type": "Audio", "Index": 2, "Codec": audio2, "Language": "por", "Channels": 2, "ChannelLayout": "stereo",
         "SampleRate": 48000, "BitRate": 192_000, "Title": w.word(label + ":a2"),
         "DisplayTitle": f"Portuguese - {audio2.upper()} - Stereo"},
    ] + [
        {"Type": "Subtitle", "Index": 3 + n, "Codec": codec, "Language": "eng",
         "DisplayTitle": f"English - {codec.upper()}"}
        for n, codec in enumerate(subtitles)
    ]


class Library:
    """The generated items, keyed by id, and the user's play state for them."""

    def __init__(self, seed: int, movies: int = 12, series: int = 3, seasons: int = 2, episodes: int = 4,
                 subtitles: tuple[str, ...] = SUBTITLES, video_kbps: int = 8_000, audio2: str = "ac3",
                 utc_offset: float = 0, titles: tuple[str, ...] = (), favorite_collections: tuple[int, ...] = (),
                 home_videos: int = 0, music_videos: int = 0) -> None:
        if titles:
            movies = series = len(titles)
        else:
            movies = max((movies, *favorite_collections))
        w = self.w = Words(seed)
        self.utc_offset = utc_offset
        self.audio2 = audio2
        self.subtitles = subtitles
        self.video_kbps = video_kbps
        self.items: dict[str, dict] = {}
        self.order: list[str] = []
        self.user_data: dict[str, dict] = {}
        self.playlists: dict[str, list[tuple[str, str]]] = {}  # playlist id -> (entry id, item id), in order
        self.collections: dict[str, list[str]] = {}  # collection id -> item ids
        self.genres = [{"Id": w.id(f"genre{g}"), "Name": w.word(f"genre{g}"), "Type": "Genre"} for g in range(4)]
        # born 1915 to 1970, died 1997 to 2011
        self.people = [{"Id": w.id(f"person{p}"), "Name": w.word(f"person{p}"), "Type": "Person",
                        "PremiereDate": self.midnight(p * 4_000 - 20_000), "EndDate": self.midnight(p * 1_000 + 10_000),
                        "ProviderIds": {}, "ImageTags": {"Primary": w._hex(f"pt{p}", 8)}} for p in range(6)]
        for p in self.people:
            self._add(dict(p))

        self.movies_view = self._add({"Id": w.id("view:movies"), "Name": w.word("view:movies"),
                                      "Type": "CollectionFolder", "CollectionType": "movies"})
        self.shows_view = self._add({"Id": w.id("view:tv"), "Name": w.word("view:tv"),
                                     "Type": "CollectionFolder", "CollectionType": "tvshows"})

        for m in range(movies):
            label = f"movie{m}"
            film = self._add(self._video(label, "Movie", self.movies_view, minutes=w.number(label, 80, 150),
                                         created=EPOCH + m * 86_400, year=2000 + m))
            if titles:
                film["Name"] = titles[m]

        for s in range(series):
            sl = f"series{s}"
            ser = self._add(self._common(sl, "Series", self.shows_view, created=EPOCH + s * 86_400, year=2010 + s))
            if titles:
                ser["Name"] = titles[s]
            ser["ChildCount"] = seasons
            ser["RecursiveItemCount"] = seasons * episodes
            for n in range(1, seasons + 1):
                nl = f"{sl}:season{n}"
                sea = self._add(self._common(nl, "Season", ser["Id"], created=EPOCH + s * 86_400 + n, year=2010 + s))
                sea.update({"IndexNumber": n, "SeriesId": ser["Id"], "SeriesName": ser["Name"],
                            "ChildCount": episodes, "SeriesPrimaryImageTag": ser["ImageTags"]["Primary"]})
                for e in range(1, episodes + 1):
                    el = f"{nl}:episode{e}"
                    ep = self._add(self._video(el, "Episode", sea["Id"], minutes=w.number(el, 22, 50),
                                               created=EPOCH + s * 86_400 + n * 100 + e, year=2010 + s))
                    ep.update({"IndexNumber": e, "ParentIndexNumber": n, "SeriesId": ser["Id"],
                               "SeriesName": ser["Name"], "SeasonId": sea["Id"], "SeasonName": sea["Name"],
                               "SeriesPrimaryImageTag": ser["ImageTags"]["Primary"],
                               "ParentBackdropItemId": ser["Id"],
                               "ParentBackdropImageTags": ser["BackdropImageTags"]})

        for collection_type, kind, count in (("homevideos", "Video", home_videos), ("musicvideos", "MusicVideo", music_videos)):
            if count:
                view = self._add({"Id": w.id(f"view:{collection_type}"), "Name": w.word(f"view:{collection_type}"),
                                  "Type": "CollectionFolder", "CollectionType": collection_type})
                for v in range(count):
                    label = f"{kind}{v}"
                    self._add(self._video(label, kind, view, minutes=w.number(label, 1, 20), created=EPOCH + v * 86_400, year=2020))
        if home_videos:  # a phone's camera roll: its photos are newer than its videos
            for p in range(40):
                self._add({"Id": w.id(f"photo{p}"), "Name": w.word(f"photo{p}"), "Type": "Photo", "MediaType": "Photo",
                           "ParentId": w.id("view:homevideos"), "DateCreated": iso(EPOCH + (home_videos + p) * 86_400), "ImageTags": {}})

        self.channels = []
        for c in range(3):
            cl = f"channel{c}"
            ch = self._add({"Id": w.id(cl), "Name": w.word(cl), "Type": "TvChannel", "ChannelNumber": str(c + 1),
                            "ImageTags": {"Primary": w._hex(cl + ":img", 8)}, "MediaSources": []})
            self.channels.append(ch)
        movies = [i["Id"] for i in self.items.values() if i["Type"] == "Movie"]
        self.add_playlist(w.word("playlist0"), movies[:3])
        self.add_collections(movies, [i["Id"] for i in self.items.values() if i["Type"] == "Series"])
        for n, size in enumerate(favorite_collections):
            collection = self.add_collection(w.word(f"favorite{n}"), movies[:size])
            self.data(collection["Id"])["IsFavorite"] = True

    # ---- generation ----

    def _add(self, item: dict) -> dict:
        self.items[item["Id"]] = item
        self.order.append(item["Id"])
        return item

    def midnight(self, day: int) -> str:
        """The calendar date `day` days after 1970-01-01, as the server's zone stamps it."""
        return iso(day * 86_400 - int(self.utc_offset * 3600))

    def _common(self, label: str, kind: str, parent: str | dict, created: int, year: int) -> dict:
        w = self.w
        parent_id = parent["Id"] if isinstance(parent, dict) else parent
        genre = self.genres[w.number(label + ":g", 0, len(self.genres) - 1)]
        cast = [self.people[(w.number(label + f":p{i}", 0, 5) + i) % len(self.people)] for i in range(2)]
        return {
            "Id": w.id(label), "Name": w.word(label), "Type": kind, "ParentId": parent_id,
            "Overview": " ".join(w.word(f"{label}:o{i}") for i in range(6)),
            "Taglines": [w.word(label + ":t")], "Genres": [genre["Name"]],
            "Studios": [{"Name": w.word(label + ":studio")}], "ProductionLocations": [],
            "ProductionYear": year, "PremiereDate": self.midnight(EPOCH // 86_400 - (2026 - year) * 365),
            "DateCreated": iso(created), "OfficialRating": "PG-13",
            "CommunityRating": round(5 + w.number(label + ":r", 0, 40) / 10, 1),
            "ImageTags": {"Primary": w._hex(label + ":p", 8), "Logo": w._hex(label + ":l", 8)},
            "BackdropImageTags": [w._hex(label + ":b", 8)],
            "People": [{"Id": p["Id"], "Name": p["Name"], "Role": w.word(f"{label}:role{i}"), "Type": "Actor",
                        "PrimaryImageTag": p["ImageTags"]["Primary"]} for i, p in enumerate(cast)],
            "ProviderIds": {},
        }

    def streams(self, label: str) -> list[dict]:
        return streams(self.w, label, self.subtitles, self.video_kbps, self.audio2)

    def _video(self, label: str, kind: str, parent: str | dict, minutes: int, created: int, year: int) -> dict:
        item = self._common(label, kind, parent, created, year)
        runtime = minutes * 60 * TICKS
        item.update({
            "RunTimeTicks": runtime, "Width": 1920, "Height": 1080, "MediaStreams": self.streams(label),
            "MediaSources": [{"Id": item["Id"], "Name": item["Name"], "Container": "mkv",
                              "Size": minutes * 60 * 1_000_000, "Bitrate": (self.video_kbps + 576) * 1000,
                              "MediaStreams": self.streams(label),
                              "DefaultAudioStreamIndex": 1, "DefaultSubtitleStreamIndex": -1}],
            "Chapters": [{"StartPositionTicks": i * runtime // 4, "Name": self.w.word(f"{label}:c{i}")} for i in range(4)],
        })
        return item

    def add_playlist(self, name: str, ids: list[str]) -> dict:
        playlist = self._add({"Id": self.w._hex(f"playlist:{len(self.playlists)}", 32), "Name": name, "Type": "Playlist",
                              "MediaType": "Video", "ParentId": "", "ImageTags": {}})
        self.playlists[playlist["Id"]] = []
        self.append_entries(playlist["Id"], ids)
        return playlist

    def append_entries(self, playlist_id: str, ids: list[str]) -> None:
        entries = self.playlists[playlist_id]
        # a show or a season adds its episodes, as the server does
        ids = [leaf for i in ids if i in self.items
               for leaf in ([i] if self.items[i]["Type"] in PLAYABLE else [e["Id"] for e in self.leaves(i)])]
        entries.extend((self.w._hex(f"entry:{playlist_id}:{len(entries) + n}:{i}", 32), i) for n, i in enumerate(ids))

    def add_collections(self, movies: list[str], series: list[str]) -> None:
        """By film, in the order generated: 0 to 3 share a collection, 4 has one to itself, 5 has one to
        itself and, later by name, one with 6; 7 and 8, and 9 and 10, have two of one name; the rest are in
        none. The first two shows share one. A library too small for a collection goes without it."""
        w = self.w
        alone, pair = sorted((w.word("collection2"), w.word("collection3")))
        for name, ids in ((w.word("collection0"), movies[:4]), (w.word("collection1"), movies[4:5]),
                          (alone, movies[5:6]), (pair, movies[5:7]),
                          (w.word("collection4"), movies[7:9]), (w.word("collection4"), movies[9:11]),
                          (w.word("collection5"), series[:2])):
            if ids:
                self.add_collection(name, ids)

    def add_collection(self, name: str, ids: list[str]) -> dict:
        label = f"collection:{len(self.collections)}"
        collection = self._add({"Id": self.w.id(label), "Name": name, "Type": "BoxSet", "ParentId": "",
                                "ImageTags": {"Primary": self.w._hex(label + ":p", 8)}})
        self.collections[collection["Id"]] = ids
        return collection

    def remove(self, item_id: str) -> None:
        """`DELETE /Items/{id}`: the item, its children and every playlist entry and collection naming them."""
        gone = {item_id} | {i["Id"] for i in self.descendants(item_id)}
        for i in gone:
            self.items.pop(i, None)
            self.playlists.pop(i, None)
            self.collections.pop(i, None)
        self.order = [i for i in self.order if i not in gone]
        for entries in self.playlists.values():
            entries[:] = [e for e in entries if e[1] not in gone]
        for members in self.collections.values():
            members[:] = [i for i in members if i not in gone]

    # ---- reading ----

    def data(self, item_id: str) -> dict:
        d = self.user_data.setdefault(item_id, {"PlaybackPositionTicks": 0, "PlayCount": 0, "Played": False,
                                                "IsFavorite": False, "LastPlayedDate": None})
        item = self.items.get(item_id, {})
        if item.get("Type") in ("Series", "Season"):
            leaves = self.leaves(item_id)
            d["UnplayedItemCount"] = sum(1 for e in leaves if not self.data(e["Id"])["Played"])
            d["Played"] = bool(leaves) and d["UnplayedItemCount"] == 0
        return d

    def view(self, item_id: str) -> dict:
        """An item as the server sends it, its user data folded in."""
        out = dict(self.items[item_id])
        out["UserData"] = dict(self.data(item_id))
        if item_id in self.playlists:
            out["ChildCount"] = len(self.playlists[item_id])
        if item_id in self.collections:
            out["ChildCount"] = len(self.collections[item_id])
        return out

    def children(self, parent_id: str) -> list[dict]:
        return [self.items[i] for i in self.order if self.items[i].get("ParentId") == parent_id]

    def descendants(self, parent_id: str) -> list[dict]:
        out = []
        for c in self.children(parent_id):
            out.append(c)
            out.extend(self.descendants(c["Id"]))
        return out

    def leaves(self, parent_id: str) -> list[dict]:
        return [i for i in self.descendants(parent_id) if i["Type"] in PLAYABLE]

    def episodes(self, series_id: str) -> list[dict]:
        return [i for i in self.descendants(series_id) if i["Type"] == "Episode"]

    def views(self) -> list[dict]:
        return [self.view(i) for i in self.order if self.items[i]["Type"] == "CollectionFolder"]


def page(items: list[dict], start: int, limit: int | None) -> dict:
    total = len(items)
    chunk = items[start:] if limit is None else items[start:start + limit]
    return {"Items": chunk, "TotalRecordCount": total, "StartIndex": start}


def js(value, status: int = 200) -> tuple[int, str, bytes]:
    return status, "application/json", json.dumps(value, separators=(",", ":")).encode()


def none() -> tuple[int, str, bytes]:
    return 204, "text/plain", b""


def first(q: dict, key: str, default: str = "") -> str:
    """A query value, matched without regard to case as ASP.NET does."""
    for k, v in q.items():
        if k.lower() == key.lower():
            return v[0]
    return default


class MockJellyfin:
    def __init__(self, seed: int = 1, username: str = "mock", password: str = "mock",
                 quick_connect_polls: int = 1, transcode_reasons: str = "", media: str | None = None,
                 subtitles: tuple[str, ...] = SUBTITLES, video_kbps: int = 8_000,
                 embedded_media: str | None = None, audio2: str = "ac3", syncplay_room: str = "",
                 token_device: str = "", utc_offset: float = 0, playback_error: str = "",
                 titles: tuple[str, ...] = (), server_version: str = SERVER_VERSION,
                 favorite_collections: tuple[int, ...] = (), video_transcoding: bool = True,
                 home_videos: int = 0, music_videos: int = 0) -> None:
        self.lib = Library(seed, subtitles=subtitles, video_kbps=video_kbps, audio2=audio2, utc_offset=utc_offset,
                           titles=titles, favorite_collections=favorite_collections,
                           home_videos=home_videos, music_videos=music_videos)
        w = self.lib.w
        self.server_id = w.id("server")
        self.server_name = w.word("server")
        self.user = {"Id": w.id(f"user:{username}"), "Name": username, "ServerId": self.server_id, "HasPassword": True,
                     "PrimaryImageTag": w._hex("user:avatar", 8),
                     "Configuration": {"AudioLanguagePreference": "", "PlayDefaultAudioTrack": True,
                                       "SubtitleLanguagePreference": "", "SubtitleMode": "Default",
                                       "OrderedViews": [], "LatestItemsExcludes": [], "MyMediaExcludes": [],
                                       "HidePlayedInLatest": True},
                     "Policy": {"IsAdministrator": False, "EnableVideoPlaybackTranscoding": video_transcoding,
                                "EnableAudioPlaybackTranscoding": True, "EnableContentDeletion": True}}
        self.server_version = server_version
        self.password = password
        self.token = w._hex("token", 32)
        self.logouts = 0
        self.token_device = token_device
        self.signed_in_as: dict[str, str] | None = None  # the token's Client and DeviceId, from its sign-in
        self.quick_connect_polls = quick_connect_polls
        self.quick_connect: dict[str, int] = {}
        self.transcode_reasons = transcode_reasons
        self.playback_error = playback_error
        self.media = media
        self.embedded_media = embedded_media
        self.display_prefs: dict = {"Id": "finnative", "Client": "finnative", "CustomPrefs": {}}
        self.lock = threading.Lock()
        self.requests = 0
        self.failing: dict[str, int] = {}  # address text -> requests left to fail (-1: all), see /_mock/fail
        self.syncplay = SyncPlay(self.user["Name"], w.word("partner"), w)
        if syncplay_room:
            self.syncplay.open_room(syncplay_room)

    # ---- entry point ----

    def handle(self, method: str, url: str, headers: dict[str, str] | None = None,
               body: bytes = b"") -> tuple[int, str, bytes] | tuple[int, str, bytes, dict]:
        """One request: `(status, content type, body)`, plus headers for a byte range."""
        headers = {k.lower(): v for k, v in (headers or {}).items()}
        parts = urllib.parse.urlsplit(url)
        path = urllib.parse.unquote(parts.path)
        q = urllib.parse.parse_qs(parts.query, keep_blank_values=True)
        with self.lock:
            self.requests += 1
            if not self.public(method, path) and not self.authorized(headers, q):
                return 401, "text/plain", b"mock_jellyfin: no token"
            try:
                payload = json.loads(body) if body else {}
            except ValueError:
                payload = {}
            if path.lower() == "/_mock/fail":
                self.failing[first(q, "path").lower()] = int(first(q, "n", "1"))
                return none()
            if self.fails(path.lower()):
                return js({"error": "mock_jellyfin: the request failed as scripted"}, 500)
            return self.route(method, path, q, payload, headers)

    def fails(self, address: str) -> bool:
        """Whether a request to `address` is one `/_mock/fail` scripted to fail; counts it."""
        for text, left in list(self.failing.items()):
            if left and text in address:
                if left > 0:
                    self.failing[text] = left - 1
                return True
        return False

    @staticmethod
    def public(method: str, path: str) -> bool:
        lower = path.lower()
        return (lower in ("/system/info/public", "/_mock/syncplay", "/_mock/favorite", "/_mock/fail", "/users/authenticatebyname", "/quickconnect/initiate",
                          "/quickconnect/connect", "/users/authenticatewithquickconnect", "/quickconnect/enabled")
                or "/images/" in lower)

    def authorized(self, headers: dict[str, str], q: dict) -> bool:
        auth = headers.get("authorization", "") + headers.get("x-emby-authorization", "")
        token = headers.get("x-emby-token", "") or headers.get("x-mediabrowser-token", "")
        return (f'Token="{self.token}"' in auth or token == self.token
                or first(q, "api_key") == self.token or first(q, "ApiKey") == self.token)

    def session(self, headers: dict[str, str]) -> dict[str, str]:
        """The Client and DeviceId a request is filed under: its header's, each one it leaves out the
        token's."""
        said = dict(AUTH_PARAM.findall(headers.get("authorization", "") + headers.get("x-emby-authorization", "")))
        return {k: said.get(k) or (self.signed_in_as or {}).get(k, "") for k in ("Client", "DeviceId")}

    def signed_in(self, headers: dict[str, str]) -> dict:
        self.signed_in_as = self.session(headers)
        if self.token_device:
            self.signed_in_as["DeviceId"] = self.token_device
        return self.auth_result()

    # ---- routing ----

    def route(self, method, path, q, payload, headers):
        lib = self.lib
        seg = [s for s in path.split("/") if s]
        low = [s.lower() for s in seg]
        get = method == "GET"

        # -- the server and signing in --
        if low == ["system", "info", "public"]:
            return js({"Id": self.server_id, "ServerName": self.server_name, "Version": self.server_version,
                       "ProductName": "Jellyfin Server", "LocalAddress": "", "StartupWizardCompleted": True})
        if low == ["users", "authenticatebyname"]:
            if payload.get("Username") == self.user["Name"] and payload.get("Pw") == self.password:
                return js(self.signed_in(headers))
            return js({"error": "Invalid username or password"}, 401)
        if low == ["sessions", "logout"] and method == "POST":
            self.logouts += 1
            self.token = lib.w._hex(f"token{self.logouts}", 32)
            return none()
        if low == ["quickconnect", "enabled"]:
            return js(True)
        if low == ["quickconnect", "initiate"]:
            secret = lib.w._hex(f"qc{len(self.quick_connect)}", 64)
            self.quick_connect[secret] = 0
            return js({"Authenticated": False, "Secret": secret, "Code": QUICK_CONNECT_CODE,
                       "DeviceId": "", "DateAdded": iso(EPOCH)})
        if low == ["quickconnect", "connect"]:
            secret = first(q, "secret")
            if secret not in self.quick_connect:
                return js({"error": "Unknown secret"}, 404)
            self.quick_connect[secret] += 1
            return js({"Authenticated": self.quick_connect[secret] >= self.quick_connect_polls,
                       "Secret": secret, "Code": QUICK_CONNECT_CODE})
        if low == ["users", "authenticatewithquickconnect"]:
            secret = payload.get("Secret", "")
            if self.quick_connect.get(secret, 0) >= self.quick_connect_polls:
                return js(self.signed_in(headers))
            return js({"error": "Quick Connect not authorized"}, 401)
        if low == ["users", "me"] or (len(low) == 2 and low[0] == "users" and seg[1] == self.user["Id"]):
            return js(self.user)
        if low == ["users", "configuration"] and method == "POST":
            self.user["Configuration"].update(payload)
            return none()
        if len(low) == 4 and low[0] == "users" and low[2:] == ["images", "primary"]:
            if seg[1] != self.user["Id"]:
                return 404, "text/plain", b"mock_jellyfin: no such user"
            return 200, "image/png", png(self.colour(self.user["Id"]))
        if low and low[0] == "sessions":
            return self.session_report(low, payload)
        if low == ["socket"]:
            return 400, "text/plain", b"mock_jellyfin: the socket is a websocket upgrade"
        if low == ["getutctime"]:
            now = iso_ms(time.time())
            return js({"RequestReceptionTime": now, "ResponseTransmissionTime": now})
        if low[:1] == ["syncplay"] and len(low) == 2:
            self.syncplay.astray = self.signed_in_as is not None and self.session(headers) != self.signed_in_as
            return self.syncplay.route(method, low[1], payload)
        if low == ["_mock", "syncplay"]:
            return self.syncplay.script(q, lib)
        if low == ["_mock", "favorite"]:
            if first(q, "item") not in lib.items:
                return 404, "text/plain", b"mock_jellyfin: no such item"
            return js(self.mark_favorite(first(q, "item"), first(q, "on", "1") != "0"))

        # -- home --
        if low == ["userviews"]:
            return js(page(lib.views(), 0, None))
        if low == ["useritems", "resume"]:
            return js(self.resume(q))
        if low == ["shows", "nextup"]:
            return js(self.next_up(q))
        if low == ["items", "latest"]:
            return js(self.latest(q))
        if low == ["movies", "recommendations"]:
            return js(self.recommendations(q))
        if low[:1] == ["displaypreferences"]:
            if get:
                return js(self.display_prefs)
            self.display_prefs = payload or self.display_prefs
            return none()

        # -- browsing --
        if low == ["items"]:
            return js(self.query_items(q))
        if low == ["genres"]:
            return js(page(list(lib.genres), 0, None))
        if low == ["persons"]:
            term = first(q, "searchTerm").lower()
            hits = [lib.view(p["Id"]) for p in lib.people if term in p["Name"].lower()]
            return js(page(hits, int(first(q, "startIndex", "0") or 0), None))
        if len(low) == 3 and low[0] == "shows" and low[2] == "seasons":
            return js(page([lib.view(s["Id"]) for s in lib.children(seg[1])], 0, None))
        if len(low) == 3 and low[0] == "shows" and low[2] == "episodes":
            return js(self.episodes(seg[1], q))
        if len(low) == 2 and low[0] == "mediasegments":
            return js(self.segments(seg[1]))
        if low[:1] == ["playlists"]:
            return self.playlist_route(method, seg, low, q, payload)
        if low[:1] == ["items"] and len(seg) >= 2:
            return self.item_route(method, seg, low, q, payload, headers)

        # -- marking --
        if len(low) == 2 and low[0] == "userplayeditems" and seg[1] in lib.items:
            return js(self.mark_played(seg[1], method == "POST"))
        fav = (seg[1] if len(low) == 2 and low[0] == "userfavoriteitems"
               else seg[3] if len(low) == 4 and low[0] == "users" and low[2] == "favoriteitems" else None)
        if fav in lib.items:
            return js(self.mark_favorite(fav, method == "POST"))
        if len(low) == 3 and low[0] == "useritems" and low[2] == "userdata" and seg[1] in lib.items:
            if not get:
                lib.data(seg[1]).update({k: v for k, v in payload.items() if k in lib.data(seg[1])})
            return js(lib.data(seg[1]))

        # -- playback --
        if low[:1] == ["videos"]:
            return self.video(method, seg, low, headers, q)
        if low == ["livestreams", "close"]:
            return none()

        # -- Live TV --
        if low == ["livetv", "channels"]:
            return js(self.live_channels())
        if low == ["livetv", "programs"]:
            return js(self.live_programs(q))

        return self.unhandled(method, seg)

    def item_route(self, method, seg, low, q, payload, headers):
        lib = self.lib
        item_id = seg[1]
        if item_id not in lib.items:
            return 404, "text/plain", b"mock_jellyfin: no such item"
        if len(low) == 2 and method == "DELETE":
            lib.remove(item_id)
            return none()
        if len(low) == 2:
            return js(lib.view(item_id))
        sub = low[2]
        if sub == "images":
            return 200, "image/png", png(self.colour(item_id))
        if sub == "playbackinfo":
            return js(self.playback_info(item_id, first(q, "audioStreamIndex")))
        if sub == "similar":
            item = lib.items[item_id]
            same = [lib.view(i["Id"]) for i in lib.items.values()
                    if i["Type"] == item["Type"] and i["Id"] != item_id and i.get("Genres") == item.get("Genres")]
            return js(page(same, 0, int(first(q, "limit", "12") or 12)))
        if sub == "collections":
            if int(self.server_version.split(".")[0]) < COLLECTIONS_OF_ITEM_SINCE:
                return 404, "text/plain", b"mock_jellyfin: this version has no such route"
            held = self.sort([lib.items[c] for c, members in lib.collections.items() if item_id in members], "SortName", "")
            return js(page([lib.view(c["Id"]) for c in held], 0, None))
        if sub in ("localtrailers", "specialfeatures"):
            return js([])
        if sub == "remotesearch":
            return js([]) if method == "GET" else none()
        return self.unhandled(method, seg)

    def playlist_route(self, method, seg, low, q, payload):
        """`/Playlists`: create one, rename it, list, add, move and remove its entries."""
        lib = self.lib
        if len(low) == 1 and method == "POST":
            return js({"Id": lib.add_playlist(payload.get("Name", ""), payload.get("Ids", []))["Id"]})
        if len(seg) < 2 or seg[1] not in lib.playlists:
            return 404, "text/plain", b"mock_jellyfin: no such playlist"
        playlist, entries = seg[1], lib.playlists[seg[1]]
        if len(low) == 2 and method == "POST":
            lib.items[playlist]["Name"] = payload.get("Name", lib.items[playlist]["Name"])
            return none()
        if low[2:] == ["items"] and method == "GET":
            views = [dict(lib.view(item), PlaylistItemId=entry) for entry, item in entries if item in lib.items]
            limit = first(q, "limit")
            return js(page(views, int(first(q, "startIndex", "0") or 0), int(limit) if limit else None))
        if low[2:] == ["items"] and method == "POST":
            lib.append_entries(playlist, first(q, "ids").split(","))
            return none()
        if low[2:] == ["items"] and method == "DELETE":
            gone = set(first(q, "entryIds").split(","))
            entries[:] = [e for e in entries if e[0] not in gone]
            return none()
        if len(low) == 6 and low[2] == "items" and low[4] == "move" and method == "POST":
            at = next((n for n, e in enumerate(entries) if e[0] == seg[3]), None)
            if at is None:
                return 404, "text/plain", b"mock_jellyfin: no such entry"
            entries.insert(min(int(seg[5]), len(entries) - 1), entries.pop(at))
            return none()
        return self.unhandled(method, seg)

    @staticmethod
    def unhandled(method: str, seg: list[str]) -> tuple[int, str, bytes]:
        print(f"mock_jellyfin: unhandled {method} /{'/'.join(seg)}", file=sys.stderr)
        return js(page([], 0, None)) if method == "GET" else none()

    # ---- answers ----

    def auth_result(self) -> dict:
        return {"User": self.user, "AccessToken": self.token, "ServerId": self.server_id,
                "SessionInfo": {"Id": self.lib.w.id("session"), "UserId": self.user["Id"]}}

    def colour(self, item_id: str) -> tuple[int, int, int]:
        h = bytes.fromhex(item_id[:6]) if len(item_id) >= 6 and all(c in "0123456789abcdef" for c in item_id[:6]) else b"\x40\x40\x40"
        return h[0], h[1], h[2]

    def kinds(self, q: dict) -> set[str]:
        return {t for t in first(q, "includeItemTypes").split(",") if t}

    def within(self, item: dict, parent_id: str) -> bool:
        lib = self.lib
        while item:
            if item.get("ParentId") == parent_id:
                return True
            item = lib.items.get(item.get("ParentId", ""))
        return False

    def query_items(self, q: dict) -> dict:
        lib = self.lib
        parent = first(q, "parentId")
        recursive = first(q, "recursive").lower() == "true"
        kinds = self.kinds(q)
        if first(q, "ids"):
            pool = [lib.items[i] for i in first(q, "ids").split(",") if i in lib.items]
        elif parent in lib.collections:
            pool = [lib.items[i] for i in lib.collections[parent]]
        elif parent:
            pool = lib.descendants(parent) if recursive else lib.children(parent)
        else:
            pool = [lib.items[i] for i in lib.order]
        if kinds:
            pool = [i for i in pool if i["Type"] in kinds]
        elif not first(q, "ids"):
            pool = [i for i in pool if i["Type"] not in ("Person", "Genre", "TvChannel", "CollectionFolder", "Playlist", "BoxSet")]
        term = first(q, "searchTerm").lower()
        if term:
            pool = [i for i in pool if term in i["Name"].lower()]
        people = set(first(q, "personIds").split(",")) - {""}
        if people:
            pool = [i for i in pool if people & {p["Id"] for p in i.get("People", [])}]
        genres = set(first(q, "genreIds").split(",")) - {""}
        if genres:
            names = {g["Name"] for g in lib.genres if g["Id"] in genres}
            pool = [i for i in pool if names & set(i.get("Genres", []))]
        for f in (x.lower() for x in first(q, "filters").split(",") if x):
            if f == "isfavorite":
                pool = [i for i in pool if lib.data(i["Id"])["IsFavorite"]]
            elif f == "isplayed":
                pool = [i for i in pool if lib.data(i["Id"])["Played"]]
            elif f == "isunplayed":
                pool = [i for i in pool if not lib.data(i["Id"])["Played"]]
            elif f == "isresumable":
                pool = [i for i in pool if lib.data(i["Id"])["PlaybackPositionTicks"] > 0]
        if first(q, "isPlayed").lower() == "false":
            pool = [i for i in pool if not lib.data(i["Id"])["Played"]]
        pool = self.sort(pool, first(q, "sortBy"), first(q, "sortOrder"))
        index = int(first(q, "startIndex", "0") or 0)
        limit = first(q, "limit")
        out = page([lib.view(i["Id"]) for i in pool], index, int(limit) if limit else None)
        return out

    def sort(self, pool: list[dict], sort_by: str, order: str) -> list[dict]:
        key = (sort_by.split(",")[0] or "SortName").lower()
        fields = {"sortname": lambda i: clean(i["Name"]), "name": lambda i: clean(i["Name"]),
                  "seriessortname": lambda i: i.get("SeriesName", ""),
                  "datecreated": lambda i: i.get("DateCreated", ""), "premieredate": lambda i: i.get("PremiereDate", ""),
                  "productionyear": lambda i: i.get("ProductionYear", 0),
                  "communityrating": lambda i: i.get("CommunityRating", 0),
                  "runtime": lambda i: i.get("RunTimeTicks", 0),
                  "dateplayed": lambda i: self.lib.data(i["Id"]).get("LastPlayedDate") or "",
                  "random": lambda i: i["Id"]}
        if key == "seriessortname":  # each show's seasons and episodes stay in order when the shows reverse
            pool = sorted(pool, key=lambda i: (i.get("ParentIndexNumber", 0), i.get("IndexNumber", 0)))
        return sorted(pool, key=fields.get(key, fields["sortname"]), reverse=order.split(",")[0].lower() == "descending")

    def resume(self, q: dict) -> dict:
        lib = self.lib
        parent = first(q, "parentId")
        kinds = self.kinds(q) or {"Movie", "Episode"}
        pool = [i for i in lib.items.values() if i["Type"] in kinds
                and lib.data(i["Id"])["PlaybackPositionTicks"] > 0 and not lib.data(i["Id"])["Played"]
                and (not parent or self.within(i, parent) or i.get("SeriesId") == parent)]
        pool.sort(key=lambda i: lib.data(i["Id"]).get("LastPlayedDate") or "", reverse=True)
        return page([lib.view(i["Id"]) for i in pool], int(first(q, "startIndex", "0") or 0),
                    int(first(q, "limit", "0") or 0) or None)

    def next_up(self, q: dict) -> dict:
        lib = self.lib
        only = first(q, "seriesId")
        out = []
        for ser in (i for i in list(lib.items.values()) if i["Type"] == "Series"):
            if only and ser["Id"] != only:
                continue
            eps = lib.episodes(ser["Id"])
            played = [n for n, e in enumerate(eps) if lib.data(e["Id"])["Played"]]
            if not played:
                continue
            following = [e for e in eps[played[-1] + 1:] if not lib.data(e["Id"])["Played"]]
            if following:
                out.append(lib.view(following[0]["Id"]))
        return page(out, int(first(q, "startIndex", "0") or 0), int(first(q, "limit", "0") or 0) or None)

    def latest(self, q: dict) -> list[dict]:
        lib = self.lib
        parent = first(q, "parentId")
        limit = int(first(q, "limit", "16") or 16)
        hide = first(q, "isPlayed").lower() == "false"
        kinds = {t for t in first(q, "includeItemTypes").split(",") if t} or {*PLAYABLE, "Photo"}
        if "Episode" in kinds:  # its episodes come grouped, as the show
            kinds = kinds - {"Episode"} | {"Series"}
        pool = [i for i in lib.descendants(parent) if i["Type"] in kinds] if parent else []
        if hide:
            pool = [i for i in pool if not lib.data(i["Id"])["Played"]]
        pool.sort(key=lambda i: i.get("DateCreated", ""), reverse=True)
        return [lib.view(i["Id"]) for i in pool[:limit]]

    def recommendations(self, q: dict) -> list[dict]:
        lib = self.lib
        limit = int(first(q, "itemLimit", "8") or 8)
        rows = []
        for g in lib.genres[: int(first(q, "categoryLimit", "3") or 3)]:
            items = [lib.view(i["Id"]) for i in lib.items.values() if i["Type"] == "Movie" and g["Name"] in i.get("Genres", [])]
            if items:
                rows.append({"Items": items[:limit], "RecommendationType": "HasDirectorFromRecentlyPlayed",
                             "BaselineItemName": g["Name"], "CategoryId": g["Id"]})
        return rows

    def episodes(self, series_id: str, q: dict) -> dict:
        lib = self.lib
        eps = lib.episodes(series_id)
        season = first(q, "seasonId")
        if season:
            eps = [e for e in eps if e.get("SeasonId") == season]
        start_item = first(q, "startItemId")
        if start_item:
            at = next((n for n, e in enumerate(eps) if e["Id"] == start_item), 0)
            eps = eps[at:]
        adjacent = first(q, "adjacentTo")
        if adjacent:
            at = next((n for n, e in enumerate(eps) if e["Id"] == adjacent), None)
            eps = [] if at is None else eps[max(at - 1, 0):at + 2]
        limit = first(q, "limit")
        return page([lib.view(e["Id"]) for e in eps], int(first(q, "startIndex", "0") or 0),
                    int(limit) if limit else None)

    def segments(self, item_id: str) -> dict:
        item = self.lib.items.get(item_id)
        if not item or item["Type"] != "Episode":
            return page([], 0, None)
        runtime = item["RunTimeTicks"]
        return page([{"Id": self.lib.w.id(item_id + ":intro"), "ItemId": item_id, "Type": "Intro",
                      "StartTicks": 30 * TICKS, "EndTicks": 90 * TICKS},
                     {"Id": self.lib.w.id(item_id + ":outro"), "ItemId": item_id, "Type": "Outro",
                      "StartTicks": runtime - 60 * TICKS, "EndTicks": runtime}], 0, None)

    def mark_favorite(self, item_id: str, favorite: bool) -> dict:
        data = self.lib.data(item_id)
        data["IsFavorite"] = favorite
        self.syncplay.push("UserDataChanged", {"UserId": self.user["Id"], "UserDataList": [dict(data, ItemId=item_id)]})
        return data

    def mark_played(self, item_id: str, played: bool) -> dict:
        lib = self.lib
        targets = [item_id] + [i["Id"] for i in lib.leaves(item_id)]
        for t in targets:
            d = lib.data(t)
            d["Played"] = played
            d["PlaybackPositionTicks"] = 0
            if played:
                d["PlayCount"] += 1
                d["LastPlayedDate"] = iso(int(time.time()))
            if os.environ.get("MOCK_JELLYFIN_VERBOSE"):
                print(f"mock_jellyfin: {'/'.join(low[1:])} {item_id} at {ticks * 1000 // TICKS} ms "
                      f"(paused={payload.get('IsPaused')}) t={time.time():.3f}", file=sys.stderr)
        return lib.data(item_id)

    def session_report(self, low: list[str], payload: dict):
        lib = self.lib
        item_id = payload.get("ItemId", "")
        if item_id in lib.items and low[:2] == ["sessions", "playing"]:
            d = lib.data(item_id)
            ticks = int(payload.get("PositionTicks") or 0)
            runtime = lib.items[item_id].get("RunTimeTicks") or 0
            d["LastPlayedDate"] = iso(int(time.time()))
            if low[2:] == ["stopped"] and runtime and ticks >= runtime * 9 // 10:
                d.update({"Played": True, "PlaybackPositionTicks": 0, "PlayCount": d["PlayCount"] + 1})
            else:
                d["PlaybackPositionTicks"] = ticks
        return 204, "text/plain", b""

    def playback_info(self, item_id: str, audio_index: str = "") -> dict:
        if self.playback_error:
            return {"MediaSources": [], "ErrorCode": self.playback_error}
        lib = self.lib
        item = lib.items[item_id]
        session = lib.w._hex(f"play:{item_id}:{self.requests}", 32)
        sources = [dict(s) for s in item.get("MediaSources", [])]
        if item["Type"] == "TvChannel":
            sources = [{"Id": lib.w.id(item_id + ":live"), "Container": "ts", "MediaStreams": lib.streams(item_id),
                        "LiveStreamId": lib.w._hex(item_id + ":ls", 32), "IsInfiniteStream": True}]
        for s in sources:
            direct = not self.transcode_reasons
            s.update({"SupportsDirectPlay": direct, "SupportsDirectStream": direct, "SupportsTranscoding": True,
                      "Protocol": "File"})
            if not direct:
                s["TranscodingUrl"] = (f"/videos/{item_id}/stream.mkv?MediaSourceId={s['Id']}&PlaySessionId={session}"
                                       f"&VideoCodec=h264&AudioCodec=aac&TranscodeReasons={self.transcode_reasons.replace(',', '%2C')}"
                                       + f"&AudioStreamIndex={audio_index or 1}")
                s["TranscodingSubProtocol"] = "http"
                s["TranscodingContainer"] = "mkv"
        return {"MediaSources": sources, "PlaySessionId": session}

    def stream_file(self, q: dict) -> str | None:
        """The file a stream request is answered from: the remux carrying the subtitle the request
        asks to embed (`--embedded-media`, `{index}` the stream index), else `--media`."""
        index = first(q, "SubtitleStreamIndex")
        if self.embedded_media and first(q, "SubtitleMethod").lower() == "embed" and index.isdigit():
            return self.embedded_media.format(index=index)
        return self.media

    def video(self, method: str, seg: list[str], low: list[str], headers: dict[str, str], q: dict):
        if len(low) >= 3 and low[2] == "trickplay":
            return 404, "text/plain", b"mock_jellyfin: no trickplay"
        if len(low) >= 3 and low[2] == "subtitles" or (len(low) >= 4 and low[3] == "subtitles"):
            return 200, "text/plain", b"1\n00:00:01,000 --> 00:00:04,000\ns0badc0de\n"
        if low[1:2] == ["activeencodings"]:
            return 204, "text/plain", b""
        path = self.stream_file(q)
        if not path or not os.path.isfile(path):
            return 404, "text/plain", b"mock_jellyfin: no media file for this request"
        size = os.path.getsize(path)
        start, end = 0, size - 1
        rng = headers.get("range", "")
        if rng.startswith("bytes="):
            lo, _, hi = rng[6:].partition("-")
            start = int(lo) if lo else max(size - int(hi or 0), 0)
            end = min(int(hi), size - 1) if hi and lo else size - 1
        if start >= size or start > end:
            return 416, "text/plain", b"", {"Content-Range": f"bytes */{size}"}
        with open(path, "rb") as f:
            f.seek(start)
            data = f.read(end - start + 1) if method != "HEAD" else b""
        extra = {"Accept-Ranges": "bytes", "Content-Range": f"bytes {start}-{end}/{size}",
                 "Content-Length": str(end - start + 1)}
        return (206 if rng else 200), "video/x-matroska", data, extra

    def live_channels(self) -> dict:
        now = int(time.time())
        out = []
        for ch in self.lib.channels:
            v = self.lib.view(ch["Id"])
            v["CurrentProgram"] = self.program(ch, now - now % 1800)
            out.append(v)
        return page(out, 0, None)

    def program(self, ch: dict, slot: int) -> dict:
        w = self.lib.w
        label = f"{ch['Id']}:{slot}"
        return {"Id": w.id(label), "Name": w.word(label), "Type": "Program", "ChannelId": ch["Id"],
                "StartDate": iso(slot), "EndDate": iso(slot + 1800), "Overview": w.word(label + ":o"),
                "ImageTags": {"Primary": w._hex(label + ":p", 8)}}

    def live_programs(self, q: dict) -> dict:
        lo = iso_to_unix(first(q, "minEndDate")) or int(time.time())
        hi = iso_to_unix(first(q, "maxStartDate")) or lo + 4 * 3600
        out = []
        slot = lo - lo % 1800
        while slot < hi:
            out.extend(self.program(ch, slot) for ch in self.lib.channels)
            slot += 1800
        out.sort(key=lambda p: p["StartDate"])
        return {"Items": out, "TotalRecordCount": len(out), "StartIndex": 0}


# ---- SyncPlay ----

class SyncPlay:
    """The server's SyncPlay groups as the app sees them: the app's own member, `me`, and in every group
    one scripted partner who is always ready. A group's position is `ticks` at `at` (server seconds),
    moving while it plays. What the server would push lands in `outbox`, which every open socket
    drains; `sent` keeps every message for a test to read."""

    UNPAUSE_LEAD = 0.5  # the server's least lead before an unpause's moment, in seconds

    def __init__(self, me: str, partner: str, words) -> None:
        self.me, self.partner, self.w = me, partner, words
        self.groups: dict[str, dict] = {}
        self.joined: str | None = None
        self.ignoring = False
        self.sockets: list[queue.Queue] = []
        self.sent: list[dict] = []
        self.entries = 0
        self.opened = 0                # rooms ever opened, so a new room's id is never a deleted one's
        self.denied: set[str] = set()  # groups whose queue the app's user may not play
        self.failing_lists = 0         # the next lists that fail with a 500
        self.held_join: str | None = None  # a join taken but not yet answered on the socket
        self.holding_joins = False
        self.astray = False  # the app's requests are filed under a session other than its socket's

    # -- what the app hears --

    def push(self, kind: str, data) -> None:
        message = {"MessageType": kind, "MessageId": self.w._hex(f"msg{len(self.sent)}", 32), "Data": data}
        self.sent.append(message)
        for outbox in [] if self.astray else self.sockets:
            outbox.put(json.dumps(message))

    def update(self, group: dict, kind: str, data) -> None:
        self.push("SyncPlayGroupUpdate", {"GroupId": group["id"], "Type": kind, "Data": data})

    def command(self, group: dict, order: str, when: float) -> None:
        self.push("SyncPlayCommand", {"GroupId": group["id"], "PlaylistItemId": self.entry(group), "When": iso_ms(when),
                                      "PositionTicks": self.ticks(group, when), "Command": order,
                                      "EmittedAt": iso_ms(time.time())})

    def state(self, group: dict, state: str, reason: str) -> None:
        group["state"] = state
        if self.joined == group["id"]:
            self.update(group, "StateUpdate", {"State": state, "Reason": reason})

    # -- a group --

    @staticmethod
    def info(group: dict) -> dict:
        return {"GroupId": group["id"], "GroupName": group["name"], "State": group["state"],
                "Participants": list(group["members"]), "LastUpdatedAt": iso_ms(time.time())}

    @staticmethod
    def entry(group: dict) -> str:
        return group["queue"][0][1] if group["queue"] else ""

    @staticmethod
    def ticks(group: dict, when: float | None = None) -> int:
        moving = group["state"] == "Playing"
        elapsed = max(0.0, (time.time() if when is None else when) - group["at"]) if moving else 0.0
        return group["position"] + int(elapsed * TICKS)

    def open_room(self, name: str) -> dict:
        gid = self.w.id(f"group{self.opened}")
        self.opened += 1
        group = {"id": gid, "name": name, "state": "Idle", "members": [self.partner], "queue": [],
                 "position": 0, "at": time.time(), "resume": False}
        self.groups[gid] = group
        return group

    def queue_update(self, group: dict, reason: str) -> None:
        playlist = [{"ItemId": item, "PlaylistItemId": entry} for item, entry in group["queue"]]
        self.update(group, "PlayQueue", {"Reason": reason, "LastUpdate": iso_ms(time.time()), "Playlist": playlist,
                                         "PlayingItemIndex": 0, "StartPositionTicks": self.ticks(group),
                                         "IsPlaying": group["resume"], "ShuffleMode": "Sorted", "RepeatMode": "RepeatNone"})

    def hold(self, group: dict, resume: bool, reason: str) -> None:
        """The group waits for the app to load and say Ready, unless the app asked it not to wait; it
        plays on after if `resume`."""
        group["position"], group["at"], group["resume"] = self.ticks(group), time.time(), resume
        self.state(group, "Waiting", reason)
        if self.ignoring:
            self.go_on(group)

    def go_on(self, group: dict) -> None:
        """Every member is ready: the group plays, from a moment just ahead, or rests paused."""
        if group["resume"]:
            group["at"] = time.time() + self.UNPAUSE_LEAD
            self.state(group, "Playing", "Unpause")
            self.command(group, "Unpause", group["at"])
        else:
            self.state(group, "Paused", "Pause")
            self.command(group, "Pause", time.time())

    # -- the app's requests --

    def route(self, method: str, action: str, payload: dict):
        if action == "list":
            if self.failing_lists:
                self.failing_lists -= 1
                return js({"error": "mock_jellyfin: the list failed as scripted"}, 500)
            return js([self.info(g) for g in self.groups.values()])
        if method != "POST":
            return MockJellyfin.unhandled(method, ["SyncPlay", action])
        if os.environ.get("MOCK_JELLYFIN_VERBOSE"):
            print(f"mock_jellyfin: SyncPlay/{action} {json.dumps(payload)} t={time.time():.3f}", file=sys.stderr)
        group = self.groups.get(self.joined or "")
        if action == "new":
            self.leave()
            group = self.open_room(payload.get("GroupName") or self.me)
            group["members"] = [self.me]
            self.enter(group)
        elif action == "join":
            group = self.groups.get(payload.get("GroupId", ""))
            if group is None:
                self.push("SyncPlayGroupUpdate", {"GroupId": "", "Type": "GroupDoesNotExist", "Data": ""})
            elif group["id"] in self.denied:
                self.update(group, "LibraryAccessDenied", "")
            elif self.holding_joins:
                self.held_join = group["id"]
            else:
                self.admit(group)
        elif action == "leave":
            self.leave()
        elif action == "setignorewait":
            self.ignoring = bool(payload.get("IgnoreWait"))
            if self.ignoring and group and group["state"] == "Waiting":
                self.go_on(group)
        elif group is None:
            if action != "ping":
                self.push("SyncPlayGroupUpdate", {"GroupId": "", "Type": "NotInGroup", "Data": ""})
        else:
            self.act(group, action, payload)
        return none()

    def admit(self, group: dict) -> None:
        """This client into `group`, out of any other."""
        self.leave()
        group["members"].append(self.me)
        self.enter(group)

    @staticmethod
    def resuming(group: dict) -> bool:
        """Whether `group` plays on once nobody holds it."""
        return group["state"] == "Playing" or (group["state"] == "Waiting" and group["resume"])

    def enter(self, group: dict) -> None:
        self.joined = group["id"]
        self.update(group, "GroupJoined", self.info(group))
        if group["queue"]:
            group["resume"] = self.resuming(group)
            self.queue_update(group, "NewPlaylist")
            self.hold(group, group["resume"], "Join")
        else:
            self.state(group, group["state"], "Join")

    def leave(self) -> None:
        group = self.groups.get(self.joined or "")
        if group is None:
            return
        group["members"] = [m for m in group["members"] if m != self.me]
        self.update(group, "GroupLeft", group["id"])
        self.joined = None
        if not group["members"]:
            del self.groups[group["id"]]

    def act(self, group: dict, action: str, payload: dict) -> None:
        if action == "setnewqueue":
            ids = payload.get("PlayingQueue") or []
            self.entries += 1
            group["queue"] = [(i, self.w.id(f"entry{self.entries}.{n}")) for n, i in enumerate(ids)]
            group["position"], group["at"] = int(payload.get("StartPositionTicks") or 0), time.time()
            group["resume"] = True
            self.queue_update(group, "NewPlaylist")
            self.hold(group, True, "NewPlaylist")
        elif action == "pause" and group["state"] != "Paused":
            group["position"], group["at"] = self.ticks(group), time.time()
            self.state(group, "Paused", "Pause")
            self.command(group, "Pause", time.time())
        elif action == "unpause" and group["queue"] and group["state"] != "Playing":
            group["resume"] = True
            self.go_on(group)
        elif action == "seek":
            group["position"], group["at"] = int(payload.get("PositionTicks") or 0), time.time()
            resume = self.resuming(group)
            self.command(group, "Seek", time.time())
            self.hold(group, resume, "Seek")
        elif action == "buffering" and group["state"] == "Playing":
            self.hold(group, True, "Buffer")
            self.command(group, "Pause", time.time())
        elif action == "ready" and group["state"] == "Waiting":
            if abs(int(payload.get("PositionTicks") or 0) - group["position"]) > TICKS // 2:
                self.command(group, "Seek", time.time())  # off by more than the server allows: seek again
            else:
                self.go_on(group)

    # -- the partner, scripted from the outside --

    def script(self, q: dict, lib) -> tuple[int, str, bytes]:
        what = first(q, "do")
        if what == "room":
            group = self.open_room(first(q, "name") or self.w.word("room"))
            if first(q, "deny"):
                self.denied.add(group["id"])
            if first(q, "playing"):  # the partner already watches a movie in it, from ms=
                self.entries += 1
                movie = next(i for i, v in lib.items.items() if v["Type"] == "Movie")
                group["queue"] = [(movie, self.w.id(f"entry{self.entries}.0"))]
                group["position"], group["at"], group["state"] = int(first(q, "ms", "0")) * TICKS // 1000, time.time(), "Playing"
            return js(self.info(group))
        if what == "delete":
            self.groups.pop(first(q, "group"), None)
            return none()
        if what == "fail-list":
            self.failing_lists = int(first(q, "n", "1"))
            return none()
        if what == "hold-joins":  # joins are taken but not answered until do=late-join
            self.holding_joins = True
            return none()
        if what == "late-join":
            self.holding_joins, held, self.held_join = False, self.groups.get(self.held_join or ""), None
            if held is None:
                return js({"error": "no join held"}, 409)
            self.admit(held)
            return js(self.info(held))
        group = self.groups.get(self.joined or "")
        if group is None:
            return js({"error": "the app is in no group"}, 409)
        if what == "forget":  # the server loses the app's membership (a restart), saying nothing
            group["members"] = [m for m in group["members"] if m != self.me]
            self.joined = None
            return none()
        if what in ("partner-join", "partner-leave"):
            name = first(q, "name") or "Guest"
            joining = what == "partner-join"
            group["members"] = group["members"] + [name] if joining else [m for m in group["members"] if m != name]
            self.update(group, "UserJoined" if joining else "UserLeft", name)
            return js(self.info(group))
        if what == "stop":
            group["position"], group["at"] = self.ticks(group), time.time()
            self.state(group, "Idle", "Stop")
            self.command(group, "Stop", time.time())
            return js(self.info(group))
        if what == "state":
            return js(dict(self.info(group), PositionMs=self.ticks(group) * 1000 // TICKS, Entry=self.entry(group),
                           Heard=not self.astray))
        payload = {}
        if what == "seek":
            payload = {"PositionTicks": int(first(q, "ms", "0")) * TICKS // 1000}
        elif what == "play":
            item = first(q, "item") or next(i for i, v in lib.items.items() if v["Type"] == "Movie")
            payload = {"PlayingQueue": [item], "StartPositionTicks": int(first(q, "ms", "0")) * TICKS // 1000}
            what = "setnewqueue"
        elif what not in ("pause", "unpause"):
            return js({"error": f"unknown do={what}"}, 400)
        self.act(group, what, payload)
        return js(self.info(group))


# ---- serving ----

def websocket(handler, mock: MockJellyfin) -> None:
    """`/socket`: the upgrade, then KeepAlive answered and SyncPlay pushes written until it closes."""
    accept = base64.b64encode(hashlib.sha1((handler.headers.get("Sec-WebSocket-Key", "") +
                                            "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
    handler.send_response(101)
    handler.send_header("Upgrade", "websocket")
    handler.send_header("Connection", "Upgrade")
    handler.send_header("Sec-WebSocket-Accept", accept)
    handler.end_headers()
    handler.close_connection = True
    out: queue.Queue = queue.Queue()
    with mock.lock:
        mock.syncplay.sockets.append(out)
    out.put(json.dumps({"MessageType": "ForceKeepAlive", "Data": 60}))
    done = threading.Event()

    def frame(text: str) -> bytes:
        data = text.encode()
        n = len(data)
        head = bytes([0x81, n]) if n < 126 else bytes([0x81, 126]) + struct.pack(">H", n) if n < 65536 \
            else bytes([0x81, 127]) + struct.pack(">Q", n)
        return head + data

    def read() -> None:
        rfile = handler.rfile
        try:
            while not done.is_set():
                b0, b1 = rfile.read(2)
                n = b1 & 0x7F
                if n == 126:
                    n = struct.unpack(">H", rfile.read(2))[0]
                elif n == 127:
                    n = struct.unpack(">Q", rfile.read(8))[0]
                mask = rfile.read(4) if b1 & 0x80 else b"\0\0\0\0"
                data = bytes(c ^ mask[i % 4] for i, c in enumerate(rfile.read(n)))
                if b0 & 0x0F == 8:
                    break
                if b0 & 0x0F == 1 and json.loads(data or b"{}").get("MessageType") == "KeepAlive":
                    out.put(json.dumps({"MessageType": "KeepAlive"}))
        except (ValueError, OSError):
            pass
        done.set()

    threading.Thread(target=read, daemon=True).start()
    try:
        while not done.is_set():
            try:
                text = out.get(timeout=0.25)
            except queue.Empty:
                continue
            handler.wfile.write(frame(text))
            handler.wfile.flush()
    except OSError:
        pass
    finally:
        done.set()
        with mock.lock:
            mock.syncplay.sockets.remove(out)



def handler_for(mock: MockJellyfin):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def _serve(self) -> None:
            if self.headers.get("Upgrade", "").lower() == "websocket":
                parts = urllib.parse.urlsplit(self.path)
                if parts.path.lower() == "/socket" and mock.authorized(
                        {k.lower(): v for k, v in self.headers.items()}, urllib.parse.parse_qs(parts.query)):
                    websocket(self, mock)
                    return
            n = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(n) if n else b""
            answer = mock.handle(self.command, self.path, dict(self.headers.items()), body)
            status, ctype, data = answer[:3]
            extra = answer[3] if len(answer) > 3 else {}
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            for k, v in extra.items():
                self.send_header(k, v)
            if "Content-Length" not in extra:
                self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(data)

        do_GET = do_POST = do_DELETE = do_HEAD = _serve

        def log_message(self, fmt: str, *args) -> None:
            if os.environ.get("MOCK_JELLYFIN_VERBOSE"):
                super().log_message(fmt, *args)

    return Handler


def answer_discovery(mock: MockJellyfin, address: str) -> None:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("0.0.0.0", DISCOVERY_PORT))
    reply = json.dumps({"Address": address, "Id": mock.server_id, "Name": mock.server_name,
                        "EndpointAddress": None}).encode()
    while True:
        data, peer = sock.recvfrom(2048)
        if data.strip().lower() == b"who is jellyfinserver?":
            sock.sendto(reply, peer)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8096)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--username", default="mock")
    ap.add_argument("--password", default="mock")
    ap.add_argument("--quick-connect-polls", type=int, default=1)
    ap.add_argument("--transcode-reasons", default="")
    ap.add_argument("--playback-error", default="", help="the ErrorCode every PlaybackInfo refuses with, such as NotAllowed")
    ap.add_argument("--no-video-transcoding", action="store_true", help="the user may not have video transcoded")
    ap.add_argument("--media", help="a video file served for every stream request")
    ap.add_argument("--subtitle-codecs", default=",".join(SUBTITLES),
                    help="the codecs of the subtitle streams every item lists, in order (pgssub, dvdsub, ass, subrip)")
    ap.add_argument("--video-kbps", type=int, default=8_000,
                    help="the video bitrate every item lists; a Part above the side reader's cap (30000) is one it is not admitted to read")
    ap.add_argument("--audio2-codec", default="ac3",
                    help="the codec of every item's second audio track (truehd: a track the TV cannot play, so picking it converts)")
    ap.add_argument("--embedded-media", help="a file for a stream request that names SubtitleMethod=Embed; {index} is its SubtitleStreamIndex")
    ap.add_argument("--no-streams", action="store_true",
                    help="every library video lists no MediaStreams, as an RTP .strm does (use with --transcode-reasons)")
    ap.add_argument("--discovery", action="store_true", help="answer Jellyfin discovery on UDP 7359")
    ap.add_argument("--syncplay-room", default="", help="a SyncPlay room the scripted partner is in, by name")
    ap.add_argument("--token-device", default="", help="the DeviceId the sign-in is recorded under, as an older install's")
    ap.add_argument("--utc-offset", type=float, default=0, metavar="HOURS",
                    help="the server's zone, in hours east of UTC: release, birth and death dates are its midnight")
    ap.add_argument("--titles", type=lambda v: tuple(t for t in v.split(",") if t), default=(),
                    help="comma-separated titles: one film and one show each, in place of the generated ones")
    ap.add_argument("--server-version", default=SERVER_VERSION,
                    help=f"the version it reports; before {COLLECTIONS_OF_ITEM_SINCE}, /Items/{{id}}/Collections answers 404")
    ap.add_argument("--favorite-collections", type=lambda v: tuple(int(n) for n in v.split(",") if n), default=(),
                    metavar="N,N", help="one more collection per number, holding that many films, each a favourite")
    ap.add_argument("--home-videos", type=int, default=0, metavar="N",
                    help="one more library, of N home videos")
    ap.add_argument("--music-videos", type=int, default=0, metavar="N", help="one more library, of N music videos")
    a = ap.parse_args(argv)
    if a.media and not os.path.isfile(a.media):
        ap.error(f"--media {a.media}: no such file")
    mock = MockJellyfin(a.seed, a.username, a.password, a.quick_connect_polls, a.transcode_reasons, a.media,
                       tuple(a.subtitle_codecs.split(",")), a.video_kbps, a.embedded_media, a.audio2_codec, a.syncplay_room,
                       a.token_device, a.utc_offset, a.playback_error, a.titles, a.server_version, a.favorite_collections,
                       not a.no_video_transcoding, a.home_videos, a.music_videos)
    if a.no_streams:
        for item in mock.lib.items.values():
            item["MediaStreams"] = []
            for source in item.get("MediaSources", []):
                source["MediaStreams"] = []
    server = ThreadingHTTPServer((a.host, a.port), handler_for(mock))
    address = f"http://{a.host}:{server.server_address[1]}"
    if a.discovery:
        threading.Thread(target=answer_discovery, args=(mock, address), daemon=True).start()
    print(f"mock_jellyfin: {mock.server_name} at {address} (user {a.username})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
