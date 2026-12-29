//! The progress bar must not end a clip it did not open. (On the recording painter a `ClipScope` is
//! inert, so this grades that the bar no longer issues the bare `clip_clear` that dropped the page's.)

use super::*;

#[test]
fn a_progress_bar_leaves_the_clip_it_was_drawn_under_in_force() {
    let page = Rect::new(0.0, 130.0, 1920.0, 950.0);
    let p = Painter::recording();
    p.clip(page);
    progress_bar(p, Rect::new(412.0, 1021.0, 100.0, 60.0), 8.0, 6.0, 0.4);
    assert_eq!(crate::draw_census::clip(), Some(page), "what is drawn after the bar is still cut at the page's edge");
    p.clip_clear();
}
