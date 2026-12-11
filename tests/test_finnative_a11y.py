"""FinNative's additions to the accessibility-id guard, kept out of tests/test_a11y_tool.py so that file
stays PlxNative's. Every FinNative control that writes to the server is subject-bearing, as the watched
toggle is: the favourite toggle's two faces, the playlist picker's rows (Add), the name page's button
(Create / Save), the Edit Playlist page's entries (a held one is dropped there: a move), Remove and
Delete, and the Join room page's rooms (a join opens the title the room plays). `a11y.SUBJECT_BEARING_FINNATIVE` lists them beside PlxNative's list, and tv-session.sh's
`a11y_subject_bearing` carries them on a second case line. Add to Playlist on the Detail hero only opens the
picker, so it is pressed bare."""
import importlib.util
import os
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("a11y_tool_finnative", ROOT / "tools" / "a11y.py")
a11y = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(a11y)

FAVORITE_IDS = ("detail.hero.favorite", "detail.hero.unfavorite")
PLAYLIST_IDS = ("playlist_add.row.*", "playlist_name.submit", "playlist_edit.row.*", "playlist_edit.remove",
                "playlist_edit.delete")
# a join opens the title the room plays, a watch-state write as Watch Party's Watch row is
WATCH_PARTY_IDS = ("watch-party-join.row.*",)
FINNATIVE_IDS = FAVORITE_IDS + PLAYLIST_IDS + WATCH_PARTY_IDS
# a concrete id of each shape, and the ids beside them that write nothing and stay bare
PRESSED = ("detail.hero.favorite", "detail.hero.unfavorite", "playlist_add.row.0", "playlist_name.submit",
           "playlist_edit.row.2", "playlist_edit.remove", "playlist_edit.delete", "watch-party-join.row.0")
BARE = ("detail.hero.add_to_playlist", "playlist_add.new", "playlist_add.status", "playlist_name.field",
        "playlist_edit.rename", "playlist_edit.move", "playlist_edit.status", "watch-party-join.status")


class FinNativeSubjectBearing(unittest.TestCase):
    def test_the_fork_controls_are_the_finnative_list_and_not_in_plxnatives(self):
        self.assertEqual(a11y.SUBJECT_BEARING_FINNATIVE, FINNATIVE_IDS)
        for id_ in FINNATIVE_IDS:
            self.assertNotIn(id_, a11y.SUBJECT_BEARING)

    def test_a_press_of_any_of_them_must_name_its_title(self):
        for id_ in PRESSED:
            self.assertTrue(a11y.subject_bearing(id_), id_)
            with self.assertRaises(ValueError, msg=id_) as e:
                a11y.guarded_press_token(id_)
            self.assertIn("--subject", str(e.exception))
            self.assertEqual(a11y.guarded_press_token(id_, "77"), f"press:{id_}@77")

    def test_the_controls_that_write_nothing_are_pressed_bare(self):
        for id_ in BARE:
            self.assertFalse(a11y.subject_bearing(id_), id_)
            self.assertEqual(a11y.guarded_press_token(id_), f"press:{id_}")

    def test_the_shell_guard_carries_the_same_ids(self):
        text = (ROOT / "tools" / "tv-session.sh").read_text()
        body = re.search(r"^a11y_subject_bearing\(\) \{.*?^  esac", text, re.S | re.M)
        self.assertIsNotNone(body, "tv-session.sh no longer has a11y_subject_bearing")
        found = re.search(r"^\s*(detail\.hero\.favorite(?:\|[a-z_.*-]+)*)\) return 0 ;;", body.group(0), re.M)
        self.assertIsNotNone(found, "the FinNative controls' case line is gone from a11y_subject_bearing")
        self.assertEqual(tuple(found.group(1).split("|")), a11y.SUBJECT_BEARING_FINNATIVE)

    def test_the_hero_ids_are_the_fork_controls_that_write(self):
        """`hero_control_subject` names the page's item for a FinNative control that writes
        (`FinCtl::writes_account`) and none for the rest, so the `detail.hero.*` ids of the fork list are the
        words of the controls whose `writes_account` arm is `true`."""
        fin = (ROOT / "rust-modules" / "screens" / "src" / "detail" / "finnative_hero.rs").read_text()
        body = re.search(r"pub const fn a11y_name\(self\) -> &'static str \{\s*match self \{(.*?)\}", fin, re.S)
        self.assertIsNotNone(body, "finnative_hero.rs no longer has FinCtl::a11y_name")
        words = dict(re.findall(r'FinCtl::(\w+) => "([a-z_]+)"', body.group(1)))
        writes = re.search(r"pub const fn writes_account\(self\) -> bool \{\s*match self \{(.*?)\}", fin, re.S)
        self.assertIsNotNone(writes, "finnative_hero.rs no longer has FinCtl::writes_account as a match")
        writing = set()
        for ctls, flag in re.findall(r"((?:FinCtl::\w+\s*\|?\s*)+)=> (true|false)", writes.group(1)):
            names = re.findall(r"FinCtl::(\w+)", ctls)
            if flag == "true":
                writing.update(names)
        self.assertEqual(set(words), set(re.findall(r"FinCtl::(\w+)", writes.group(1))), "every control is placed")
        listed = {id_ for id_ in a11y.SUBJECT_BEARING_FINNATIVE if id_.startswith("detail.hero.")}
        self.assertEqual({f"detail.hero.{words[c]}" for c in writing}, listed)
        mod = (ROOT / "rust-modules" / "screens" / "src" / "detail" / "mod.rs").read_text()
        self.assertIn("HeroCtl::Fin(c) => c.writes_account().then_some(d.rk.as_str()),", mod)

    def test_the_fork_with_subject_sites_are_the_ones_counted(self):
        """The fork's `.with_subject(` call sites, which upstream's per-file count in tests/test_a11y_tool.py adds
        from `a11y.WITH_SUBJECT_SITES_FINNATIVE`: the playlist screens set every subject through one helper."""
        for path, (n, _) in a11y.WITH_SUBJECT_SITES_FINNATIVE.items():
            self.assertEqual((ROOT / "rust-modules" / path).read_text().count(".with_subject("), n, path)
        base = ROOT / "rust-modules" / "screens" / "src" / "playlists"
        for name in os.listdir(base):
            if name.endswith(".rs") and name != "mod.rs":
                self.assertNotIn(".with_subject(", (base / name).read_text(), f"{name}: set it through naming")

    # file -> the SUBJECT_BEARING_FINNATIVE entries guarding the `PlaylistEdit` writes it constructs
    PLAYLIST_WRITE_FILES = {
        "screens/src/playlists/picker.rs": ("playlist_add.row.*",),
        "screens/src/playlists/name.rs": ("playlist_name.submit",),
        "screens/src/playlists/edit.rs": ("playlist_edit.row.*", "playlist_edit.remove", "playlist_edit.delete"),
    }

    def test_every_file_that_writes_a_playlist_is_covered_by_the_list(self):
        """The census for the playlist writes, as upstream's for its title-acting messages: every non-test file of
        the screens crate that constructs a `PlaylistEdit` is named above with the entries guarding its presses."""
        found = set()
        base = ROOT / "rust-modules" / "screens" / "src"
        for root, _dirs, files in os.walk(base):
            for name in files:
                if not name.endswith(".rs") or name == "tests.rs" or name.endswith("_tests.rs") or name == "fake.rs":
                    continue
                path = pathlib.Path(root, name)
                code = re.sub(r"//.*", "", path.read_text())   # a doc line that names an edit constructs none
                if re.search(r"\bPlaylistEdit::(?:Create|Add|Rename|Move|Remove|Delete)\b", code):
                    found.add(path.relative_to(ROOT / "rust-modules").as_posix())
        self.assertEqual(found, set(self.PLAYLIST_WRITE_FILES))
        for file, globs in self.PLAYLIST_WRITE_FILES.items():
            for glob in globs:
                self.assertIn(glob, a11y.SUBJECT_BEARING_FINNATIVE, f"{file}: its presses are guarded by {glob}")


if __name__ == "__main__":
    unittest.main()
