//! Detail's continuous shade at rest, during trailer preview and as the hero fades out.

use super::*;

fn titled(sid: ServerId) -> Detail {
    let mut d = detail(sid, "show");
    d.title = "A Test Title".into();
    d
}

#[test]
fn detail_shade_regression_credits_do_not_create_a_second_patch() {
    let sid = ServerId::UNSET;
    let bare_guard = install(titled(sid));
    let without_cast = bare(&bare_guard, sid, "show").hero_shade(1.0);
    clear();
    drop(bare_guard);

    let mut d = titled(sid);
    d.cast.push(plx_data::metadata::Cast {
        tag: "An Actor".into(), role: String::new(), thumb: String::new(), id: 0, tag_key: String::new(),
    });
    let guard = install(d);
    let screen = bare(&guard, sid, "show");
    let meta = test_store().view();
    let measure = &plx_ui::fixture::FixtureMeasure;
    let y = screen.hero_chain(measure, meta).btn_y + plx_ui::widgets::StatusOverlay::CTRL_H;
    let with_cast = screen.hero_shade(1.0);
    for x in (0..=1920).step_by(40) {
        assert_eq!(
            with_cast.alpha(x as f32, y),
            without_cast.alpha(x as f32, y),
            "credits must not add a second shade patch at x={x}"
        );
    }
    assert!(with_cast.alpha(1824.0, y) > 0.3, "the bottom vignette protects the credits");
    clear();
}

#[test]
fn the_edge_shade_rises_with_the_preview_and_clears_for_full_trailer() {
    let sid = ServerId::UNSET;
    let guard = install(titled(sid));
    let mut screen = bare(&guard, sid, "show");
    let x = plx_ui::detail_layout::PREVIEW_LOGO_X;
    let y = plx_ui::detail_layout::PREVIEW_LOGO_Y;
    let mut previous = screen.hero_shade(1.0).alpha(x, y);
    let mid_right_rest = screen.hero_shade(1.0).alpha(1200.0, 650.0);
    assert!(previous < 0.35, "rest vignette is light at the top-left corner ({previous})");
    for t in [0.01, 0.25, 0.5, 0.75, 1.0] {
        screen.preview_logo = Spring::at(t);
        let shade = screen.hero_shade(1.0);
        let alpha = shade.alpha(x, y);
        assert!(alpha >= previous, "the fade should follow the logo monotonically at {t} ({previous} -> {alpha})");
        if t == 0.01 {
            assert!(
                (shade.alpha(1200.0, 650.0) - mid_right_rest).abs() < 0.02,
                "leaving rest must not jump at (1200, 650): rest={mid_right_rest}, t=0.01={}",
                shade.alpha(1200.0, 650.0)
            );
        }
        previous = alpha;
    }
    assert!(previous > 0.4);
    screen.preview_field = 0.0;
    screen.preview_base_scrim = 0.0;
    let shade = screen.hero_shade(1.0);
    assert_eq!(shade.alpha(x, y), 0.0);
    assert_eq!(shade.alpha(x, 1000.0), 0.0);
    clear();
}
