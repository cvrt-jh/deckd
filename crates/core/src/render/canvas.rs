use crate::error::CoreError;
use tiny_skia::{Color, Paint, Pixmap, Rect, Transform};

/// Create a square `key_px` x `key_px` pixmap filled with a solid color.
///
/// # Errors
/// Returns `CoreError::Render` if the hex color is invalid or `key_px` is 0.
pub fn create_canvas(bg_hex: &str, key_px: u32) -> Result<Pixmap, CoreError> {
    let mut pixmap = Pixmap::new(key_px, key_px)
        .ok_or_else(|| CoreError::Render("failed to create pixmap".into()))?;
    fill_canvas(&mut pixmap, bg_hex)?;
    Ok(pixmap)
}

/// Fill an existing pixmap with a solid color (the allocation-free form of
/// [`create_canvas`]).
///
/// # Errors
/// Returns `CoreError::Render` if the hex color is invalid; the pixmap is
/// left unchanged then.
pub fn fill_canvas(pixmap: &mut Pixmap, bg_hex: &str) -> Result<(), CoreError> {
    pixmap.fill(parse_hex_color(bg_hex)?);
    Ok(())
}

/// Draw an inset outline of `width` pixels around the whole pixmap.
///
/// Four filled pixel-aligned rects, so a 1 px line has no anti-aliasing blur.
/// A `width` of half the key or more fills the whole key.
///
/// # Errors
/// Returns `CoreError::Render` if the hex color is invalid.
pub fn draw_border(pixmap: &mut Pixmap, color_hex: &str, width: u32) -> Result<(), CoreError> {
    let mut paint = Paint::default();
    paint.set_color(parse_hex_color(color_hex)?);
    paint.anti_alias = false;

    let too_big = || CoreError::Render("key too large for an outline".into());
    let size = u16::try_from(pixmap.width()).map_err(|_| too_big())?;
    let w = u16::try_from(width.min(pixmap.width())).map_err(|_| too_big())?;
    let (size, w) = (f32::from(size), f32::from(w));
    let rects = [
        Rect::from_xywh(0.0, 0.0, size, w),
        Rect::from_xywh(0.0, size - w, size, w),
        Rect::from_xywh(0.0, 0.0, w, size),
        Rect::from_xywh(size - w, 0.0, w, size),
    ];
    for rect in rects.into_iter().flatten() {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
    Ok(())
}

/// Composite a source pixmap onto the canvas at the given position.
pub fn composite(canvas: &mut Pixmap, src: &Pixmap, x: i32, y: i32) {
    canvas.draw_pixmap(
        x,
        y,
        src.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        Transform::identity(),
        None,
    );
}

/// Parse a hex color string like "#1a1a2e" or "#fff" into a tiny-skia Color.
///
/// # Errors
/// Returns `CoreError::Render` if the hex string is malformed.
pub fn parse_hex_color(hex: &str) -> Result<Color, CoreError> {
    let hex = hex.trim_start_matches('#');
    let parse_err = || CoreError::Render(format!("invalid hex color: #{hex}"));

    let (r, g, b) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).map_err(|_| parse_err())?;
            let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).map_err(|_| parse_err())?;
            let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).map_err(|_| parse_err())?;
            (r, g, b)
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| parse_err())?;
            let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| parse_err())?;
            let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| parse_err())?;
            (r, g, b)
        }
        _ => return Err(parse_err()),
    };

    Ok(Color::from_rgba8(r, g, b, 255))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_6_digit_hex() {
        let c = parse_hex_color("#1a1a2e").unwrap();
        assert!((c.red() - f32::from(0x1a_u8) / 255.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_3_digit_hex() {
        let c = parse_hex_color("#fff").unwrap();
        assert!((c.red() - 1.0).abs() < f32::EPSILON);
        assert!((c.green() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_rejects_malformed_hex() {
        assert!(parse_hex_color("#12345").is_err());
        assert!(parse_hex_color("#zzz").is_err());
    }

    #[test]
    fn create_canvas_basic() {
        let pm = create_canvas("#000000", 72).unwrap();
        assert_eq!(pm.width(), 72);
        assert_eq!(pm.height(), 72);
    }

    #[test]
    fn create_canvas_rejects_zero_size() {
        assert!(create_canvas("#000000", 0).is_err());
    }
}
