//! **Image tags**: the cache tag Jellyfin gives each image, which changes when the image does.
//!
//! The app asks for some images by a Plex-shaped path built from a ratingKey alone (a clearLogo at
//! `/library/metadata/{id}/clearLogo`), so the request carries nothing that changes when the server
//! gets a new one, and the disk cache would serve the old picture for good. [`super::translate`]
//! records each tag as it reads the item ([`note`]) and [`super::client::plex_image_path`] reads it
//! back ([`tag`]) to put it in the request, so a new image is a new request and a new cache entry.

use std::sync::{LazyLock, Mutex};

use super::bounded::Bounded;
use super::paths::ImageKind;

/// Tags remembered at once. Every listing the backend reads notes its items, so this bounds a
/// long browse; the oldest is forgotten first, and reads as "unknown" until the item is read again.
const KEPT: usize = 4096;

static TAGS: LazyLock<Mutex<Bounded<(String, &'static str), String>>> = LazyLock::new(|| Mutex::new(Bounded::new(KEPT)));

fn put(item_id: &str, key: &'static str, value: &str) {
    TAGS.lock().unwrap_or_else(|p| p.into_inner()).insert((item_id.to_string(), key), value.to_string());
}

fn get(item_id: &str, key: &'static str) -> Option<String> {
    TAGS.lock().unwrap_or_else(|p| p.into_inner()).get(&(item_id.to_string(), key)).cloned()
}

/// Record `tag` as the current tag of `item_id`'s image of `kind`, as the server stated it.
pub fn note(item_id: &str, kind: ImageKind, tag: &str) {
    if item_id.is_empty() || tag.is_empty() {
        return;
    }
    put(item_id, kind.as_str(), tag);
}

/// The tag `item_id`'s image of `kind` had when last read, if it was read.
pub fn tag(item_id: &str, kind: ImageKind) -> Option<String> {
    get(item_id, kind.as_str())
}

/// The key an item's kind is kept under, beside its image tags.
const KIND: &str = "Kind";

/// Remember what an item is (`movie`, `show`, ...), so its page can ask in one round for exactly
/// what that kind needs. A kind never changes, so this is a fact about the id, not a cached answer.
pub fn note_kind(item_id: &str, kind: &'static str) {
    if item_id.is_empty() {
        return;
    }
    put(item_id, KIND, kind);
}

/// The kind noted for an item, when a listing or page has shown it.
pub fn kind(item_id: &str) -> Option<String> {
    get(item_id, KIND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_tag_replaces_the_old_and_kinds_are_apart() {
        note("img-t-1", ImageKind::Logo, "l1");
        note("img-t-1", ImageKind::Primary, "p1");
        assert_eq!(tag("img-t-1", ImageKind::Logo).as_deref(), Some("l1"));
        note("img-t-1", ImageKind::Logo, "l2");
        assert_eq!(tag("img-t-1", ImageKind::Logo).as_deref(), Some("l2"));
        assert_eq!(tag("img-t-1", ImageKind::Primary).as_deref(), Some("p1"));
        assert_eq!(tag("img-t-unknown", ImageKind::Logo), None);
    }

    #[test]
    fn a_long_browse_forgets_the_oldest_and_keeps_the_latest() {
        note("img-t-first", ImageKind::Logo, "t");
        for n in 0..KEPT {
            note(&format!("img-t-browse-{n}"), ImageKind::Logo, "t");
        }
        note_kind("img-t-last", "movie");
        assert_eq!(kind("img-t-last").as_deref(), Some("movie"));
        assert!(tag(&format!("img-t-browse-{}", KEPT - 1), ImageKind::Logo).is_some(), "the latest keeps its tag");
        assert_eq!(tag("img-t-first", ImageKind::Logo), None, "the oldest is the one forgotten");
    }
}
