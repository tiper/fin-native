"""FinNative's additions to the accessibility-id guard, kept out of tests/test_a11y_tool.py so that file
stays PlxNative's. The favourite toggle writes to the server, so its two ids are subject-bearing like the
watched toggle's, and Add to Playlist names the page's item it adds: `a11y.SUBJECT_BEARING_FINNATIVE` lists
the three beside PlxNative's list, and tv-session.sh's `a11y_subject_bearing` carries them on a second case
line."""
import importlib.util
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("a11y_tool_finnative", ROOT / "tools" / "a11y.py")
a11y = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(a11y)

FAVORITE_IDS = ("detail.hero.favorite", "detail.hero.unfavorite")
HERO_IDS = FAVORITE_IDS + ("detail.hero.add_to_playlist",)


class FinNativeHeroSubjectBearing(unittest.TestCase):
    def test_the_hero_controls_are_the_finnative_list_and_not_in_plxnatives(self):
        self.assertEqual(a11y.SUBJECT_BEARING_FINNATIVE, HERO_IDS)
        for id_ in HERO_IDS:
            self.assertNotIn(id_, a11y.SUBJECT_BEARING)

    def test_a_press_of_any_of_them_must_name_its_title(self):
        for id_ in HERO_IDS:
            self.assertTrue(a11y.subject_bearing(id_), id_)
            with self.assertRaises(ValueError, msg=id_) as e:
                a11y.guarded_press_token(id_)
            self.assertIn("--subject", str(e.exception))
            self.assertEqual(a11y.guarded_press_token(id_, "77"), f"press:{id_}@77")

    def test_the_shell_guard_carries_the_same_ids(self):
        text = (ROOT / "tools" / "tv-session.sh").read_text()
        body = re.search(r"^a11y_subject_bearing\(\) \{.*?^  esac", text, re.S | re.M)
        self.assertIsNotNone(body, "tv-session.sh no longer has a11y_subject_bearing")
        found = re.search(r"^\s*(detail\.hero\.favorite(?:\|detail\.hero\.[a-z_]+)*)\) return 0 ;;", body.group(0), re.M)
        self.assertIsNotNone(found, "the FinNative hero controls' case line is gone from a11y_subject_bearing")
        self.assertEqual(tuple(found.group(1).split("|")), a11y.SUBJECT_BEARING_FINNATIVE)

    def test_the_hero_words_of_the_fork_controls_are_the_finnative_list(self):
        fin = (ROOT / "rust-modules" / "screens" / "src" / "detail" / "finnative_hero.rs").read_text()
        body = re.search(r"pub const fn a11y_name\(self\) -> &'static str \{\s*match self \{(.*?)\}", fin, re.S)
        self.assertIsNotNone(body, "finnative_hero.rs no longer has FinCtl::a11y_name")
        words = re.findall(r'FinCtl::\w+ => "([a-z_]+)"', body.group(1))
        self.assertEqual(tuple(f"detail.hero.{w}" for w in words), a11y.SUBJECT_BEARING_FINNATIVE)

if __name__ == "__main__":
    unittest.main()
