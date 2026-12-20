//! The active viewport hold band of a paged store, the one cut it applies to what a screen asks,
//! and the shared Adaptive Replacement Cache ([`arc::ArcCache`]) that bounds retained row metadata
//! (Home's hub rows and a Library section's Recommended page).
//!
//! A screen tells its store which rows are in view (`ui::cards::HoldBand` decides when to say
//! so). Fetched row metadata is retained in memory through [`arc::ArcCache`] up to
//! [`RETAIN_ROWS_MAX`] rows and [`RETAIN_BYTES_MAX`] estimated metadata bytes so scrolling past
//! [`HOLD_ROWS`] and back up is instant with zero reload requests on normal large libraries while
//! strictly bounding memory against hostile or oversized servers (falling back to lightweight
//! descriptors beyond the ARC budget). The clamped hold band ([`clamp_hold`], at most [`HOLD_ROWS`]
//! rows) remains the pinned active viewport window used for ARC pin immunity, view-state re-reads
//! (`held_keys`), quiet-refresh publish gating, and prioritizing any descriptor reload.
//!
//! It is defined here, in `base`, and not in `data` or `ui`: the store (`data`) applies the cut and
//! the band (`ui`) must apply the same one to know what is held, and neither may name the other
//! (the same reason as [`tile`](crate::tile)). Both call this function, so there is one cut.

pub mod arc;

/// Active viewport hold band of Home (and of a Library section's Recommended page): the rows in
/// view plus a margin, bounded to at most 16 rows for ARC pin immunity, view-state re-reads
/// (`held_keys`), quiet-publish gating, and descriptor reload priority.
///
/// Already-loaded row metadata is retained in memory via [`arc::ArcCache`] up to
/// [`RETAIN_ROWS_MAX`] rows and [`RETAIN_BYTES_MAX`] estimated bytes (each row's horizontal window
/// stays bounded to `MAX_SHELF_ITEMS`, and GPU textures stay bounded by `TexCache` residency and
/// viewport culling). Rows evicted beyond the ARC budget drop back to lightweight descriptors and
/// reload seamlessly on scroll-back.
///
/// **The rule a screen's band has to keep:** the rows in view plus `2 * (HOLD_MARGIN + HOLD_SLACK)`
/// (`ui::cards`) fit in `HOLD_ROWS`, or the active band covers less than the view needs.
/// `ui::cards` states it as a compile-time assertion against this constant.
pub const HOLD_ROWS: usize = 16;

/// Maximum number of hub rows whose card metadata is retained simultaneously in one ARC cache
/// (globally across all Home sources, or per Library section). Rows beyond this cache budget drop
/// back to lightweight descriptors and reload on demand, so every row remains reachable.
pub const RETAIN_ROWS_MAX: usize = 256;

/// Maximum estimated metadata byte weight retained simultaneously in one ARC cache (8 MiB),
/// bounding server-supplied `PmsMovie` string allocations well below the TV's 160 MiB ceiling
/// while comfortably holding normal large libraries (170 rows / 2,048 items ≈ 1.9 MiB).
pub const RETAIN_BYTES_MAX: usize = 8 * 1024 * 1024;

/// Maximum estimated metadata byte weight of a single unpinned row admitted into ARC residency
/// (512 KiB). An adversarial padded row outside the active [`HOLD_ROWS`] band drops straight to a
/// descriptor without evicting healthy retained rows.
pub const RETAIN_ROW_BYTES_MAX: usize = 512 * 1024;

/// The held range as the store keeps it: at most [`HOLD_ROWS`] rows, centred on what the screen
/// asked for when it asked for more.
pub fn clamp_hold((lo, hi): (usize, usize)) -> (usize, usize) {
    let hi = hi.max(lo);
    if hi - lo < HOLD_ROWS { return (lo, hi); }
    let lo = ((lo + hi) / 2).saturating_sub(HOLD_ROWS / 2);
    (lo, lo + HOLD_ROWS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_band_that_fits_is_kept_whole_and_a_taller_one_is_cut_to_the_rows_around_its_middle() {
        assert_eq!(clamp_hold((3, 3)), (3, 3));
        assert_eq!(clamp_hold((4, 4 + HOLD_ROWS - 1)), (4, 4 + HOLD_ROWS - 1), "exactly the bound fits");
        assert_eq!(clamp_hold((0, 27)), (5, 20), "the review's BACK: rows 0..27 asked, 5..20 kept");
        let (lo, hi) = clamp_hold((0, 100));
        assert_eq!(hi - lo + 1, HOLD_ROWS);
        assert_eq!(clamp_hold((9, 2)), (9, 9), "an inverted ask is its first row");
    }

    #[test]
    fn the_cut_is_idempotent() {
        for (lo, hi) in [(0, 27), (3, 90), (40, 41), (0, 15), (0, 16)] {
            let once = clamp_hold((lo, hi));
            assert_eq!(clamp_hold(once), once, "{lo}..{hi}");
        }
    }
}
