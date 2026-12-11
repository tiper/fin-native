use crate::label::{HAlign, Label, VAlign};
use crate::{theme, Painter, Rect};

pub const LENGTH: usize = 6;
pub const GROUP: usize = 3;
pub const BOX_W: f32 = 96.0;
pub const BOX_H: f32 = 116.0;
pub const BOX_R: f32 = 16.0;
pub const GAP: f32 = 14.0;
pub const DASH_W: f32 = 22.0;
pub const DASH_H: f32 = 4.0;
pub const RIM_W: f32 = 2.0;
pub const WIDTH: f32 = LENGTH as f32 * BOX_W + (LENGTH - 2) as f32 * GAP + 2.0 * GAP + DASH_W;

pub fn boxes(x: f32, y: f32) -> [Rect; LENGTH] {
    std::array::from_fn(|i| {
        let past_dash = if i >= GROUP { 2.0 * GAP + DASH_W - GAP } else { 0.0 };
        Rect::new(x + i as f32 * (BOX_W + GAP) + past_dash, y, BOX_W, BOX_H)
    })
}

pub fn dash(x: f32, y: f32) -> Rect {
    let left = x + GROUP as f32 * BOX_W + (GROUP - 1) as f32 * GAP + GAP;
    Rect::new(left, y + (BOX_H - DASH_H) * 0.5, DASH_W, DASH_H)
}

pub fn rim(index: usize, caret: Option<usize>, flash: Option<bool>) -> [f32; 4] {
    match flash {
        Some(lit) => crate::error_flash::danger(lit),
        None if caret == Some(index) => theme::CONTROL_RIM_FOCUS_UNKEYED,
        None => theme::CONTROL_RIM_IDLE_UNKEYED,
    }
}

pub fn draw(p: Painter, x: f32, y: f32, typed: &str, caret: Option<usize>, flash: Option<bool>) {
    let mut chars = typed.chars();
    for (index, cell) in boxes(x, y).into_iter().enumerate() {
        p.rect(cell, BOX_R, theme::CONTROL_IDLE_FILL_UNKEYED, theme::CONTROL_IDLE_FILL_UNKEYED, 0.0);
        p.rring(cell, BOX_R, RIM_W, rim(index, caret, flash));
        let Some(c) = chars.next() else { continue };
        let Ok(text) = std::ffi::CString::new(c.to_string()) else { continue };
        Label::new(text.as_ptr(), theme::size::DISPLAY, theme::TEXT_HEADING)
            .bold()
            .h(HAlign::Center)
            .v(VAlign::Middle)
            .draw(p, cell);
    }
    p.rect(dash(x, y), DASH_H * 0.5, theme::TEXT_TERTIARY, theme::TEXT_TERTIARY, 0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_boxes_in_two_threes_around_a_dash_fill_the_width() {
        let cells = boxes(100.0, 50.0);
        let gaps: Vec<f32> = cells.windows(2).map(|pair| pair[1].x - (pair[0].x + pair[0].w)).collect();
        assert_eq!(gaps, [GAP, GAP, 2.0 * GAP + DASH_W, GAP, GAP]);
        assert_eq!(cells[0].x, 100.0);
        assert_eq!(cells[LENGTH - 1].x + BOX_W - 100.0, WIDTH);
        let mark = dash(100.0, 50.0);
        assert_eq!(mark.x - (cells[GROUP - 1].x + BOX_W), GAP);
        assert_eq!(cells[GROUP].x - (mark.x + mark.w), GAP);
        assert_eq!(mark.y + mark.h * 0.5, 50.0 + BOX_H * 0.5);
        assert!(cells.iter().all(|cell| cell.y == 50.0 && cell.h == BOX_H));
    }

    #[test]
    fn the_caret_box_is_rimmed_white_and_a_flash_rims_every_box_red() {
        assert_eq!(rim(2, Some(2), None), theme::CONTROL_RIM_FOCUS_UNKEYED);
        assert_eq!(rim(1, Some(2), None), theme::CONTROL_RIM_IDLE_UNKEYED);
        assert_eq!(rim(0, None, None), theme::CONTROL_RIM_IDLE_UNKEYED);
        for index in 0..LENGTH {
            assert_eq!(rim(index, Some(2), Some(true)), theme::DANGER);
            assert_eq!(rim(index, None, Some(false)), crate::error_flash::danger(false));
        }
    }
}
