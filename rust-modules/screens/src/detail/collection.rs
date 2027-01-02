//! The collection shelf of [`super::DetailScreen`]: a member movie's collection, split out of the
//! Related row. It is headed by the shared linked heading (`ui::linked_heading`), whose own focus
//! group sits above the shelf's cards: UP from any card reaches it, DOWN returns to the card the
//! shelf remembered, OK opens the collection page. The members are ordinary poster cards drawn by
//! the same shared shelf as Related (`plx_ui::cards::Shelf`, driven by [`super::cards::Cards`]).
//!
//! **On a catalog page the heading is not a link** (discussion #1659): the collection of a title no
//! server holds is Plex's own, and no page of the app shows it, so its name is drawn as a plain
//! shelf heading (`plx_ui::cards::draw_heading`) and it takes no focus ([`linked`]).

use plx_data::metadata::{CollectionShelf, Detail};
use plx_data::pms::PmsMovie;
use plx_ui::linked_heading::LinkedHeading;
use plx_machine::machine::{GroupId, Measure};
use plx_ui::{Painter, Rect};

use super::related;

pub const COLLECTION_ELEM_RANGE_START: u32 = 6 * super::SECTION_BLOCK;
/// The heading's element. It names a slot, not a server item, so it needs no interned identity:
/// it is the same key whichever collection the page is showing.
pub const HEADING_ELEM: u32 = COLLECTION_ELEM_RANGE_START;
const MEMBERS_START: u32 = COLLECTION_ELEM_RANGE_START + 1;
pub const COLLECTION_ELEM_RANGE_END: u32 = 7 * super::SECTION_BLOCK;
pub const COLLECTION_GROUP: GroupId = GroupId(7);
pub const HEADING_GROUP: GroupId = GroupId(8);

const _: () = assert!(
    (COLLECTION_ELEM_RANGE_END - MEMBERS_START) as usize >= plx_data::metadata::COLLECTION_PREVIEW
);

pub fn elem(index: usize) -> Option<u32> {
    (index < (COLLECTION_ELEM_RANGE_END - MEMBERS_START) as usize)
        .then_some(MEMBERS_START + index as u32)
}

pub fn locate(key: u32) -> Option<usize> {
    (MEMBERS_START..COLLECTION_ELEM_RANGE_END)
        .contains(&key)
        .then(|| (key - MEMBERS_START) as usize)
}

pub fn members(d: &Detail) -> &[PmsMovie] {
    d.collection.as_ref().map_or(&[], |c| c.members.as_slice())
}

pub fn len(d: &Detail) -> usize {
    members(d).len()
}

pub fn item<'a>(d: &'a Detail, key: u32) -> Option<&'a PmsMovie> {
    members(d).get(locate(key)?)
}

/// OK on a member card: what a Related card opens ([`related::open`]).
pub fn action(d: &Detail, key: u32) -> related::Action {
    item(d, key).map_or(related::Action::None, related::open)
}

/// Does the page's collection heading open a page? A server page's does (its server's collection
/// page, [`target`]); a catalog page's does not: nothing shows Plex's own collection, so that heading
/// is a plain one and no focus stop.
pub fn linked(d: &Detail) -> bool {
    d.collection.is_some() && super::source::catalog_hex(d.sid, &d.rk).is_none()
}

/// Where OK on the heading goes: the collection page, by section and tag — `/related` names the
/// collection by its TAG id, and the collection store resolves the rating key from it.
pub fn target(d: &Detail) -> Option<crate::registry::ContentArg> {
    let c = d.collection.as_ref().filter(|_| linked(d))?;
    Some(crate::registry::ContentArg::Collection(c.link(d.sid)))
}

pub fn heading(c: &CollectionShelf) -> LinkedHeading<'_> {
    LinkedHeading::heading(&c.title, "").total(c.count)
}

/// The heading's face at `top` (the section's top on the caller's scroll basis), `lift` being the
/// row's live label lift — 0 on a settled basis.
pub fn heading_rect(
    c: &CollectionShelf,
    top: f32,
    lift: f32,
    focused: bool,
    measure: &dyn Measure,
) -> Rect {
    let h = heading(c);
    let m = h.measure(measure);
    h.face_rect(plx_ui::consts::MARGIN_X, top - lift, f32::from(focused), &m)
}

/// The heading above the member cards, `lift` being the shelf's live label lift
/// (`Shelf::heading_lift`): the linked heading, or on a catalog page the plain shelf heading
/// ([`linked`]).
pub fn draw_heading(
    p: Painter,
    d: &Detail,
    top: f32,
    lift: f32,
    focused: bool,
    measure: &dyn Measure,
) {
    let Some(c) = d.collection.as_ref() else { return };
    if !linked(d) {
        plx_ui::cards::draw_heading(p, &c.title, "", plx_ui::consts::MARGIN_X, top - lift, f32::INFINITY, measure);
        return;
    }
    let h = heading(c);
    let m = h.measure(measure);
    h.draw(p, plx_ui::consts::MARGIN_X, top - lift, f32::from(focused), &m, measure);
}

/// The shelf's block height at label-band expansion `band` — Related's, under a linked heading.
pub fn block_h(band: f32) -> f32 {
    related::block_h(band)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_member_key_round_trips_and_never_names_the_heading() {
        for i in 0..plx_data::metadata::COLLECTION_PREVIEW {
            assert_eq!(locate(elem(i).unwrap()), Some(i));
        }
        assert_eq!(locate(HEADING_ELEM), None);
        assert_eq!(elem((COLLECTION_ELEM_RANGE_END - MEMBERS_START) as usize), None);
    }
}
