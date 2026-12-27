//! A collection on the Favorites tab. The page is the Watchlist's, whose rows are movies and shows, so a
//! favourite collection travels as a movie row whose listing carries a `leaf_count`: how many titles it
//! holds. A movie's listing never carries one (it counts the episodes of a show or a season), so no title
//! of a Watchlist reads as a collection. [`collection_listing`] writes that rule and [`collection_size`]
//! reads it; nothing else knows it.

use plx_data::pms::{PmsMovie, KIND_COLLECTION};
use plx_data::watchlist::model::{Kind, WatchRow};
use plx_plex::plex::ListingFacts;
use plx_ui::caption_policy::CaptionPolicy;
use plx_ui::cards::TileLabel;

use crate::registry::{captions, tile_facts::caption_facts};

/// The listing of a collection holding `titles` titles, whose row is a movie's.
pub fn collection_listing(titles: i64) -> ListingFacts {
    ListingFacts { leaf_count: Some(titles.try_into().unwrap_or(0)), ..Default::default() }
}

/// How many titles the collection `row` stands for holds; `None` for a movie or a show.
pub(super) fn collection_size(row: &WatchRow, listing: &ListingFacts) -> Option<u32> {
    listing.leaf_count.filter(|_| row.kind == Kind::Movie)
}

/// The label under a collection's tile, worded as on every other poster surface; `None` for a movie or a show.
pub(super) fn collection_label(row: &WatchRow, policy: &CaptionPolicy, listing: &ListingFacts) -> Option<TileLabel> {
    let size = collection_size(row, listing)?;
    let collection = PmsMovie {
        kind: KIND_COLLECTION,
        title: row.title.clone(),
        thumb: row.thumb.clone(),
        child_count: size.into(),
        ..Default::default()
    };
    Some(captions::label(policy, &caption_facts(&collection), None))
}

#[cfg(test)]
mod tests {
    use super::super::{caption, cards_harness::row};
    use super::*;
    use plx_data::watchlist::model::TileState;
    use plx_os::i18n::{language_on_this_thread_for_test, Preference};
    use plx_plex::plex::Metadata;

    fn lines(row: &WatchRow, policy: &CaptionPolicy, listing: &ListingFacts) -> [Option<String>; 2] {
        let label = caption::label(row, TileState::Available, policy, listing);
        [label.title, label.caption].map(|line| line.map(|l| l.to_string_lossy().into_owned()))
    }

    #[test]
    fn a_collection_is_captioned_by_its_size_and_a_movie_by_its_year() {
        let _guard = language_on_this_thread_for_test(Preference::En);
        let row = WatchRow { title: "Heat".into(), thumb: "/poster".into(), ..row(1) };
        let policy = CaptionPolicy::DEFAULT;
        assert_eq!(lines(&row, &policy, &collection_listing(7)), [None, Some("7 items".into())]);
        assert_eq!(lines(&row, &policy, &collection_listing(0)), [None, Some("Collection".into())], "an empty one");
        let titled = CaptionPolicy { title: true, ..policy };
        assert_eq!(lines(&row, &titled, &collection_listing(7)), [Some("Heat".into()), Some("7 items".into())]);
        assert_eq!(lines(&row, &policy, &ListingFacts::default()), [None, Some("2001".into())]);
    }

    /// The tile of a collection with no poster is its name; one cut there is told whole in the caption.
    #[test]
    fn a_name_the_tile_cuts_is_told_in_the_caption() {
        let _guard = language_on_this_thread_for_test(Preference::En);
        let name = ["The Complete Extended Director's Cut Anniversary Edition Saga Collection Box Set"; 3].join(" ");
        let row = WatchRow { title: name.clone(), thumb: String::new(), ..row(1) };
        assert_eq!(lines(&row, &CaptionPolicy::DEFAULT, &collection_listing(2)), [None, Some(format!("{name} \u{b7} 2 items"))]);
    }

    /// What Plex answers for a watched movie and for a show: only the show counts leaves.
    #[test]
    fn no_title_of_a_watchlist_reads_as_a_collection() {
        let listing = |json: &str| serde_json::from_str::<Metadata>(json).unwrap().listing_facts();
        let movie = listing(r#"{"type":"movie","title":"M","year":2001,"duration":6000000,"viewCount":2,"viewOffset":1000,
            "contentRating":"PG","audienceRating":7.8,"Genre":[{"tag":"Drama"}],"Media":[{"videoResolution":"4k"}]}"#);
        let show = listing(r#"{"type":"show","title":"S","leafCount":62,"viewedLeafCount":3,"childCount":5}"#);
        assert_eq!(show.leaf_count, Some(62));
        assert_eq!(collection_size(&row(1), &movie), None);
        assert_eq!(collection_size(&WatchRow { kind: Kind::Show, ..row(2) }, &show), None);
    }
}
