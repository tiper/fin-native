pub const FLASH_S: f32 = 1.4;
pub const HALF_S: f32 = 0.175;
pub const DIM_A: f32 = 0.16;

pub fn lit(remaining_s: f32) -> Option<bool> {
    (remaining_s > 0.0).then(|| (((FLASH_S - remaining_s) / HALF_S) as i32) % 2 == 0)
}

pub fn step(remaining_s: &mut f32, dt: f32) -> bool {
    let was = lit(*remaining_s);
    *remaining_s = (*remaining_s - dt).max(0.0);
    lit(*remaining_s) != was
}

pub fn danger(lit: bool) -> [f32; 4] {
    crate::theme::with_a(crate::theme::DANGER, if lit { 1.0 } else { DIM_A })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flash_opens_lit_blinks_four_times_and_ends() {
        let dt = 1.0 / 60.0;
        let mut remaining_s = FLASH_S;
        assert_eq!(lit(remaining_s), Some(true));
        let mut flips = 0;
        let mut lit_halves = 1;
        while remaining_s > 0.0 {
            if step(&mut remaining_s, dt) {
                flips += 1;
                if lit(remaining_s) == Some(true) {
                    lit_halves += 1;
                }
            }
        }
        assert_eq!(lit(remaining_s), None);
        assert_eq!(lit_halves, 4);
        assert_eq!(flips, 8);
        assert!(!step(&mut remaining_s, dt), "a finished flash never flips again");
    }

    #[test]
    fn a_lit_half_is_full_danger_and_a_dark_one_dimmed() {
        assert_eq!(danger(true), crate::theme::DANGER);
        assert_eq!(danger(false), crate::theme::with_a(crate::theme::DANGER, DIM_A));
    }
}
