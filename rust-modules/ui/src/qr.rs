//! Offline QR links with a four-module quiet zone and integer-sized modules.
//! Encode on mount, upload once in `prepare`, then paint one texture per frame.
use super::{theme, Painter, Rect};
use plx_machine::machine::Measure;
use super::hstack::Item;
use super::label::HAlign;
use super::text_view::TextView;
use super::vstack::VFlow;

/// Caption-sized link text with a 32 px cap-top pitch. At the shared 24 px face this leaves
/// roughly 10–14 px of visible air between address lines, without a paragraph-sized gap.
const LINK_LINE_H: f32 = theme::size::CAPTION as f32 + theme::space::XS;

/// The QR allocation is unchanged; text rectangles describe their actual cap-band extents.
/// `height` is the complete composition measured down from the supplied frame's top.
#[derive(Clone, Copy, Debug)]
pub struct QrLinkLayout {
    pub code: Rect,
    pub caption: Rect,
    pub address: Rect,
    pub height: f32,
}

/// Measured caption and address blocks for [`QrLink::text_layout`] / [`QrLink::draw_text`],
/// relative to the caller's top-left origin (`0.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QrLinkTextLayout {
    pub caption_y: f32,
    pub caption_h: f32,
    pub address_y: f32,
    pub address_h: f32,
    pub height: f32,
}

fn styled_text<'a>(
    text: &'a str,
    color: [f32; 4],
    align: HAlign,
    measure: &'a dyn Measure,
) -> TextView<'a> {
    TextView::new(text, theme::size::CAPTION, color)
        .with_measure(measure)
        .h(align)
        .leading(LINK_LINE_H)
        .break_long_words()
}

fn ink_height_from_pitches(pitches: f32, measure: &dyn Measure) -> f32 {
    if pitches <= 0.0 {
        0.0
    } else {
        // TextView reserves a full pitch after its final line; inter-block gaps start at the ink.
        (pitches - LINK_LINE_H + measure.cap_h(theme::size::CAPTION)).max(0.0)
    }
}

/// Pack a URL into lines that fit `width`, breaking cleanly after `/` boundaries before falling
/// back to character wrapping for any single segment wider than `width`.
pub fn pack_url_lines(addr: &str, width: f32, align: HAlign, measure: &dyn Measure) -> Vec<String> {
    if addr.is_empty() {
        return Vec::new();
    }
    let w = width.max(1.0);
    let fits_one = |s: &str| styled_text(s, theme::TEXT_READING, align, measure).measure_h(w) <= LINK_LINE_H;
    let mut lines: Vec<String> = Vec::new();
    for raw_line in addr.lines() {
        if raw_line.is_empty() || fits_one(raw_line) {
            lines.push(raw_line.to_owned());
            continue;
        }
        let mut current = String::new();
        for seg in raw_line.split_inclusive('/') {
            if current.is_empty() {
                current.push_str(seg);
                continue;
            }
            let mut candidate = String::with_capacity(current.len() + seg.len());
            candidate.push_str(&current);
            candidate.push_str(seg);
            if fits_one(&candidate) {
                current = candidate;
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(seg);
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    lines
}

fn block_lines(text: &str, width: f32, align: HAlign, wrap_slashes: bool, measure: &dyn Measure) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if wrap_slashes {
        pack_url_lines(text, width, align, measure)
    } else {
        text.lines().map(str::to_owned).collect()
    }
}

/// Explicit newlines belong to the address's presentation. TextView wraps each requested line
/// as necessary, while this block preserves those breaks without inserting paragraph spacing.
fn text_block_height(
    text: &str,
    width: f32,
    color: [f32; 4],
    align: HAlign,
    wrap_slashes: bool,
    measure: &dyn Measure,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let w = width.max(1.0);
    let lines = block_lines(text, w, align, wrap_slashes, measure);
    let pitches: f32 = lines
        .iter()
        .map(|line| styled_text(line, color, align, measure).measure_h(w))
        .sum();
    ink_height_from_pitches(pitches, measure)
}

impl QrLinkLayout {
    pub fn new(frame: Rect, caption: &str, address: &str, measure: &dyn Measure) -> Self {
        QrLink::new(caption, address).layout(frame, measure)
    }
}

/// Passive caption/address composition for a QR link. The owner keeps its encoded QrCode and
/// passes `layout.code` (or its own QR column rect) to prepare/draw; this component owns the
/// shared caption/address text rhythm, ink-height measurement, URL slash-wrapping, and styling.
pub struct QrLink<'a> {
    caption: &'a str,
    address: &'a str,
    align: HAlign,
    caption_color: [f32; 4],
    gap: f32,
    wrap_slashes: bool,
}

impl<'a> QrLink<'a> {
    pub fn new(caption: &'a str, address: &'a str) -> Self {
        Self {
            caption,
            address,
            align: HAlign::Center,
            caption_color: theme::TEXT_READING,
            gap: theme::space::MD,
            wrap_slashes: false,
        }
    }

    /// Horizontal text alignment for caption and address (default: centered under the QR square).
    pub fn align(mut self, align: HAlign) -> Self {
        self.align = align;
        self
    }

    /// Ink colour for the caption line above the address (default: [`theme::TEXT_READING`]).
    pub fn caption_color(mut self, color: [f32; 4]) -> Self {
        self.caption_color = color;
        self
    }

    /// Vertical gap between caption ink and address ink (default: [`theme::space::MD`]).
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// Break overflowing URLs cleanly after `/` boundaries before falling back to character wrapping.
    pub fn wrap_slashes(mut self) -> Self {
        self.wrap_slashes = true;
        self
    }

    /// Measure only the caption + address text stack inside `width` (for two-column sheets where
    /// the QR plate sits beside the text rather than directly above it).
    pub fn text_layout(&self, width: f32, measure: &dyn Measure) -> QrLinkTextLayout {
        let mut flow = VFlow::new(0.0, self.gap);
        let push = |flow: &mut VFlow, h: f32| {
            let span = flow.push(if h > 0.0 { Item::new(h) } else { Item::absent() });
            span.map_or_else(|| flow.next_y(), |s| s.y)
        };
        let caption_h = text_block_height(
            self.caption,
            width,
            self.caption_color,
            self.align,
            false,
            measure,
        );
        let caption_y = push(&mut flow, caption_h);
        let address_h = text_block_height(
            self.address,
            width,
            theme::TEXT_READING,
            self.align,
            self.wrap_slashes,
            measure,
        );
        let address_y = push(&mut flow, address_h);
        QrLinkTextLayout {
            caption_y,
            caption_h,
            address_y,
            address_h,
            height: flow.end(),
        }
    }

    /// Draw the caption + address text stack starting at `origin` inside `width`.
    pub fn draw_text(
        &self,
        painter: Painter,
        origin: (f32, f32),
        width: f32,
        measure: &dyn Measure,
    ) -> QrLinkTextLayout {
        let layout = self.text_layout(width, measure);
        if layout.height <= 0.0 {
            return layout;
        }
        let w = width.max(1.0);
        for (text, y_off, h, color, slash_wrap) in [
            (self.caption, layout.caption_y, layout.caption_h, self.caption_color, false),
            (self.address, layout.address_y, layout.address_h, theme::TEXT_READING, self.wrap_slashes),
        ] {
            if h <= 0.0 {
                continue;
            }
            let mut y = origin.1 + y_off;
            for line in block_lines(text, w, self.align, slash_wrap, measure) {
                let view = styled_text(&line, color, self.align, measure);
                let line_h = view.measure_h(w);
                view.draw(painter, Rect::new(origin.0, y, w, line_h));
                y += line_h;
            }
        }
        layout
    }

    pub fn layout(&self, frame: Rect, measure: &dyn Measure) -> QrLinkLayout {
        let side = frame.w.min(frame.h * 0.60).max(0.0);
        let code = Rect::new(frame.cx() - side / 2.0, frame.y, side, side);
        let text = self.text_layout(code.w, measure);
        let mut flow = VFlow::new(code.y, theme::space::MD);
        flow.push(Item::new(code.h));
        let text_top = flow
            .push(if text.height > 0.0 { Item::new(text.height) } else { Item::absent() })
            .map_or_else(|| flow.next_y(), |s| s.y);
        let caption_y = if text.caption_h > 0.0 { text_top + text.caption_y } else { text_top };
        let address_y = if text.address_h > 0.0 { text_top + text.address_y } else { flow.next_y() };
        QrLinkLayout {
            code,
            caption: Rect::new(code.x, caption_y, code.w, text.caption_h),
            address: Rect::new(code.x, address_y, code.w, text.address_h),
            height: flow.end() - frame.y,
        }
    }

    /// Draw caption and address under the QR square inside its allocated width, using the
    /// configured alignment (`Center` by default). Measuring and painting share the same text
    /// view, explicit line breaks, and line pitch.
    pub fn draw(&self, painter: Painter, frame: Rect, measure: &dyn Measure) -> QrLinkLayout {
        let layout = self.layout(frame, measure);
        if layout.height <= 0.0 {
            return layout;
        }
        for (text, block, color, slash_wrap) in [
            (self.caption, layout.caption, self.caption_color, false),
            (self.address, layout.address, theme::TEXT_READING, self.wrap_slashes),
        ] {
            if block.h <= 0.0 {
                continue;
            }
            let mut y = block.y;
            let w = block.w.max(1.0);
            for line in block_lines(text, w, self.align, slash_wrap, measure) {
                let view = styled_text(&line, color, self.align, measure);
                let line_h = view.measure_h(w);
                view.draw(painter, Rect::new(block.x, y, w, line_h));
                y += line_h;
            }
        }
        layout
    }
}

pub struct QrCode {
    code: qrcodegen::QrCode,
    texture: u32,
    pixels: i32,
    scale: i32,
}

impl QrCode {
    pub fn new(text: &str) -> Result<Self, qrcodegen::DataTooLong> {
        qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium)
            .map(|code| Self { code, texture: 0, pixels: 0, scale: 0 })
    }

    /// Exact integer-scaled texture side (in px) this code renders at inside `max_side`.
    pub fn pixel_side(&self, max_side: f32) -> f32 {
        let modules = self.code.size() + 8;
        let scale = (max_side / modules as f32).floor() as i32;
        if scale < 1 { 0.0 } else { (modules * scale) as f32 }
    }

    /// Corner radius for the QR plate, capped strictly to the ISO 4-module quiet zone so the
    /// rounded corners never clip a finder pattern at any version or module scale.
    pub fn corner_radius(scale: i32) -> f32 {
        if scale <= 0 {
            return 0.0;
        }
        theme::CARD_RING_RAD.min(4.0 * scale as f32)
    }

    /// Main-thread GL preparation, like the sign-in screen's downloaded QR image.
    pub fn prepare(&mut self, frame: Rect) {
        let modules = self.code.size() + 8;
        let scale = (frame.w.min(frame.h) / modules as f32).floor() as i32;
        let side = modules * scale;
        if scale < 1 || (self.texture != 0 && self.pixels == side) { return; }
        let mut rgba = vec![255u8; side as usize * side as usize * 4];
        for y in 0..side {
            for x in 0..side {
                // Encoder reads outside the matrix as light, preserving the quiet zone.
                if self.code.get_module(x / scale - 4, y / scale - 4) {
                    let offset = (y as usize * side as usize + x as usize) * 4;
                    rgba[offset..offset + 3].fill(0);
                }
            }
        }
        plx_gfx::gfx::delete_tex(self.texture);
        self.texture = plx_gfx::img::img_upload_rgba(rgba.as_ptr(), side, side);
        self.pixels = side;
        self.scale = scale;
    }

    pub fn draw(&self, painter: Painter, frame: Rect) {
        if self.texture == 0 { return; }
        let side = self.pixels as f32;
        let square = Rect::new((frame.cx() - side / 2.0).round(), (frame.cy() - side / 2.0).round(), side, side);
        painter.tex(self.texture, square, Self::corner_radius(self.scale), theme::SURFACE_QR_PLATE);
    }
}

impl Drop for QrCode {
    fn drop(&mut self) { plx_gfx::gfx::delete_tex(self.texture); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    struct CaptionMetrics;
    impl Measure for CaptionMetrics {
        fn width(&self, text: &CStr, size: i32, bold: bool) -> f32 {
            assert_eq!(size, theme::size::CAPTION);
            assert!(!bold, "caption and address use the same regular face");
            text.to_str().unwrap().chars().count() as f32 * 12.0
        }
        fn cap_h(&self, size: i32) -> f32 {
            assert_eq!(size, theme::size::CAPTION);
            18.0
        }
        fn line_h(&self, _: i32) -> f32 { LINK_LINE_H }
    }

    const ADDRESS: &str = "github.com/plyn-tv/plyn\n/blob/main/docs/localization.md";

    #[test]
    fn qr_link_preserves_code_size_and_centres_text_within_its_width() {
        let frame = Rect::new(960.0, 180.0, 864.0, 720.0);
        let link = QrLink::new("Scan the QR code", ADDRESS);
        let layout = link.layout(frame, &CaptionMetrics);
        assert!((layout.code.w - 432.0).abs() < 0.001);
        assert_eq!(layout.code.w, layout.code.h);
        assert_eq!(layout.code.cx(), frame.cx());
        assert_eq!(layout.code.y, frame.y);
        for block in [layout.caption, layout.address] {
            assert_eq!(block.x, layout.code.x);
            assert_eq!(block.w, layout.code.w);
            assert_eq!(block.cx(), layout.code.cx());
        }
        assert_eq!(link.address, ADDRESS, "display address must remain literal, including /blob/main/");
    }

    #[test]
    fn qr_link_spaces_caption_and_two_address_lines_from_their_ink() {
        let frame = Rect::new(960.0, 180.0, 864.0, 720.0);
        let layout = QrLinkLayout::new(frame, "Скануйце QR-код", ADDRESS, &CaptionMetrics);
        assert_eq!(theme::size::CAPTION, 24);
        assert_eq!(layout.caption.y - (layout.code.y + layout.code.h), 24.0);
        assert_eq!(layout.address.y - (layout.caption.y + layout.caption.h), 24.0);
        assert_eq!(layout.caption.h, 18.0);
        assert_eq!(layout.address.h, 50.0, "two lines form one block with one 32 px pitch");
        assert_eq!(LINK_LINE_H - CaptionMetrics.cap_h(theme::size::CAPTION), 14.0);
        assert_eq!(layout.height, layout.address.y + layout.address.h - frame.y);
        assert!(layout.height <= frame.h);
        let old_caption_top = layout.code.y + layout.code.h + theme::space::LG;
        assert_eq!(old_caption_top - layout.caption.y, 16.0, "the text starts 16 px above the old reader");
    }

    #[test]
    fn qr_link_flows_wrapped_captions_without_adding_address_paragraph_gaps() {
        let frame = Rect::new(972.0, 180.0, 520.0, 800.0);
        let short = QrLinkLayout::new(frame, "Скануйце QR-код", ADDRESS, &CaptionMetrics);
        let long = QrLinkLayout::new(frame,
            "Скануйце QR-код на тэлефоне, каб адкрыць інструкцыю для перакладчыкаў.",
            ADDRESS, &CaptionMetrics);
        assert!(long.caption.h > short.caption.h);
        assert_eq!(long.address.y - short.address.y, long.caption.h - short.caption.h);
        assert_eq!(long.address.h, short.address.h);
        assert_eq!(long.address.h, 50.0);
        assert_eq!(long.code.y, short.code.y);
        assert_eq!(long.code.w, short.code.w);
    }

    /// The blocks stand one MD apart, and an empty block is absent: no room, no gap, and the block
    /// below it stands under the code (or the caption) with the one gap.
    #[test]
    fn an_empty_block_is_absent_and_the_one_gap_stands_between_the_rest() {
        let frame = Rect::new(960.0, 180.0, 864.0, 720.0);
        let code_bottom = |l: &QrLinkLayout| l.code.y + l.code.h;
        let full = QrLinkLayout::new(frame, "Scan", ADDRESS, &CaptionMetrics);
        assert_eq!(full.caption.y - code_bottom(&full), theme::space::MD);
        assert_eq!(full.address.y - (full.caption.y + full.caption.h), theme::space::MD);
        let no_caption = QrLinkLayout::new(frame, "", ADDRESS, &CaptionMetrics);
        assert_eq!(no_caption.caption.h, 0.0);
        assert_eq!(no_caption.address.y - code_bottom(&no_caption), theme::space::MD, "one gap, not two");
        assert_eq!(no_caption.height, no_caption.address.y + no_caption.address.h - frame.y);
        let no_address = QrLinkLayout::new(frame, "Scan", "", &CaptionMetrics);
        assert_eq!(no_address.address.h, 0.0);
        assert_eq!(no_address.height, no_address.caption.y + no_address.caption.h - frame.y);
        let code_only = QrLinkLayout::new(frame, "", "", &CaptionMetrics);
        assert_eq!(code_only.height, code_bottom(&code_only) - frame.y);
    }

    #[test]
    fn qr_code_corner_radius_stays_within_four_module_quiet_zone() {
        assert_eq!(QrCode::corner_radius(0), 0.0);
        assert_eq!(QrCode::corner_radius(2), 8.0);
        assert_eq!(QrCode::corner_radius(3), 12.0);
        assert_eq!(QrCode::corner_radius(7), theme::CARD_RING_RAD);
        let qr = QrCode::new("https://github.com/plyn-tv/plyn/releases/tag/v9.9.9").unwrap();
        let side = qr.pixel_side(300.0);
        assert!(side > 250.0 && side <= 300.0, "expected crisp integer side near 300, got {side}");
    }

    #[test]
    fn qr_link_text_layout_packs_urls_on_slashes_and_uses_custom_gap() {
        let link = QrLink::new("Release page", "github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/very-long-artifact")
            .align(HAlign::Left)
            .caption_color(theme::TEXT_TERTIARY)
            .gap(theme::space::SM)
            .wrap_slashes();
        let lines = pack_url_lines(
            "github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/very-long-artifact",
            660.0,
            HAlign::Left,
            &CaptionMetrics,
        );
        assert_eq!(
            lines,
            vec![
                "github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/",
                "very-long-artifact",
            ]
        );
        let layout = link.text_layout(660.0, &CaptionMetrics);
        assert_eq!(layout.caption_y, 0.0);
        assert_eq!(layout.caption_h, 18.0);
        assert_eq!(layout.address_y, 18.0 + theme::space::SM);
        assert_eq!(layout.address_h, 50.0);
        assert_eq!(layout.height, layout.address_y + layout.address_h);
    }
}
