//! Framebuffer arithmetic for the double-buffered RGB panel: write a key's
//! RGBA pixels into an RGB565 frame, copy a window from one frame into the
//! other, and the [`Damage`] list of windows a batch of draws changed.
//!
//! A frame is `screen.w * screen.h` RGB565 pixels, row-major, stride
//! `screen.w` (no rotation, no gap), as ESP-IDF's RGB driver lays out its
//! framebuffers.

use deckd_core::layout::{Rect, Size};

use crate::hw::rgb565;

/// Framebuffer helper errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The rect does not lie inside the screen.
    #[error("rect {rect:?} leaves the {}x{} screen", screen.w, screen.h)]
    OutOfScreen {
        /// The offending rect.
        rect: Rect,
        /// The screen it was checked against.
        screen: Size,
    },
    /// A frame slice of the wrong length.
    #[error("frame has {got} pixels, the screen needs {need}")]
    FrameSize {
        /// Pixels in the slice.
        got: usize,
        /// `screen.w * screen.h`.
        need: usize,
    },
    /// RGBA input of the wrong length for the rect.
    #[error("rect {w}x{h} needs {need} RGBA bytes, got {got}")]
    RgbaLength {
        /// Rect width.
        w: u16,
        /// Rect height.
        h: u16,
        /// `w * h * 4`.
        need: usize,
        /// Bytes given.
        got: usize,
    },
}

/// Pixels in one frame of `screen`.
#[must_use]
pub fn frame_pixels(screen: Size) -> usize {
    usize::from(screen.w) * usize::from(screen.h)
}

/// Check that `frame` is one whole frame and `rect` lies inside the screen.
fn check(frame_len: usize, screen: Size, rect: Rect) -> Result<(), FrameError> {
    let need = frame_pixels(screen);
    if frame_len != need {
        return Err(FrameError::FrameSize {
            got: frame_len,
            need,
        });
    }
    let fits = |start: u16, len: u16, max: u16| start.checked_add(len).is_some_and(|e| e <= max);
    if fits(rect.x, rect.w, screen.w) && fits(rect.y, rect.h, screen.h) {
        Ok(())
    } else {
        Err(FrameError::OutOfScreen { rect, screen })
    }
}

/// Row ranges `(start, end)` of `rect` inside a frame of `screen`.
fn rows(screen: Size, rect: Rect) -> impl Iterator<Item = (usize, usize)> {
    let stride = usize::from(screen.w);
    let x = usize::from(rect.x);
    let w = usize::from(rect.w);
    (usize::from(rect.y)..usize::from(rect.y) + usize::from(rect.h)).map(move |row| {
        let start = row * stride + x;
        (start, start + w)
    })
}

/// Convert `rgba` (`rect.w * rect.h` RGBA8888 pixels, row-major, opaque)
/// to RGB565 into the window `rect` of `frame`.
///
/// # Errors
/// [`FrameError`] if `frame` is not one frame of `screen`, `rect` leaves
/// the screen or `rgba` has the wrong length. Nothing is written then.
pub fn write_rgba(
    frame: &mut [u16],
    screen: Size,
    rect: Rect,
    rgba: &[u8],
) -> Result<(), FrameError> {
    check(frame.len(), screen, rect)?;
    let need = usize::from(rect.w) * usize::from(rect.h) * 4;
    if rgba.len() != need {
        return Err(FrameError::RgbaLength {
            w: rect.w,
            h: rect.h,
            need,
            got: rgba.len(),
        });
    }
    let row_bytes = usize::from(rect.w) * 4;
    if row_bytes == 0 {
        return Ok(());
    }
    for ((start, end), src) in rows(screen, rect).zip(rgba.chunks_exact(row_bytes)) {
        let (pixels, _) = src.as_chunks::<4>();
        for (dst, &[r, g, b, _]) in frame[start..end].iter_mut().zip(pixels) {
            *dst = rgb565(r, g, b);
        }
    }
    Ok(())
}

/// Fill the window `rect` of `frame` with one RGB565 color.
///
/// # Errors
/// [`FrameError`] if `frame` is not one frame of `screen` or `rect` leaves
/// the screen. Nothing is written then.
pub fn fill_rect(
    frame: &mut [u16],
    screen: Size,
    rect: Rect,
    color: u16,
) -> Result<(), FrameError> {
    check(frame.len(), screen, rect)?;
    for (start, end) in rows(screen, rect) {
        frame[start..end].fill(color);
    }
    Ok(())
}

/// Blend the RGB888 color `fg` at `alpha` (0-255) over the RGB565 pixel
/// `dst`, in 8-bit channels (each 565 channel widened by bit replication),
/// with the same rounding as `deckd-core`'s text blending; result in RGB565.
#[must_use]
pub fn blend565(dst: u16, fg: (u8, u8, u8), alpha: u8) -> u16 {
    let widen = |value: u16, bits: u32| -> u8 {
        let max = (1u16 << bits) - 1;
        u8::try_from(value * 255 / max).unwrap_or(u8::MAX)
    };
    let r = widen(dst >> 11, 5);
    let g = widen((dst >> 5) & 0x3F, 6);
    let b = widen(dst & 0x1F, 5);
    let inv = 255 - alpha;
    // fg * a + bg * (255 - a) is at most 255 * 255, so the quotient fits u8.
    let mix = |fg: u8, bg: u8| -> u8 {
        let mixed = (u16::from(fg) * u16::from(alpha) + u16::from(bg) * u16::from(inv)) / 255;
        u8::try_from(mixed).unwrap_or(u8::MAX)
    };
    rgb565(mix(fg.0, r), mix(fg.1, g), mix(fg.2, b))
}

/// Copy the window `rect` from `src` into the same window of `dst`.
///
/// # Errors
/// [`FrameError`] if a slice is not one frame of `screen` or `rect` leaves
/// the screen. Nothing is copied then.
pub fn copy_rect(src: &[u16], dst: &mut [u16], screen: Size, rect: Rect) -> Result<(), FrameError> {
    check(src.len(), screen, rect)?;
    check(dst.len(), screen, rect)?;
    for (start, end) in rows(screen, rect) {
        dst[start..end].copy_from_slice(&src[start..end]);
    }
    Ok(())
}

/// Whether `outer` covers all of `inner`.
fn covers(outer: Rect, inner: Rect) -> bool {
    let end = |start: u16, len: u16| u32::from(start) + u32::from(len);
    outer.x <= inner.x
        && outer.y <= inner.y
        && end(inner.x, inner.w) <= end(outer.x, outer.w)
        && end(inner.y, inner.h) <= end(outer.y, outer.h)
}

/// The windows a batch of draws changed, so they can be copied into the
/// other framebuffer once it is no longer scanned out. A rect covered by
/// one already listed adds nothing; a new rect drops those it covers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Damage {
    rects: Vec<Rect>,
}

impl Damage {
    /// No damage.
    #[must_use]
    pub const fn new() -> Self {
        Self { rects: Vec::new() }
    }

    /// Record `rect` (an empty rect is ignored).
    pub fn push(&mut self, rect: Rect) {
        if rect.w == 0 || rect.h == 0 || self.rects.iter().any(|&r| covers(r, rect)) {
            return;
        }
        self.rects.retain(|&r| !covers(rect, r));
        self.rects.push(rect);
    }

    /// Nothing recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// The recorded rects, in the order they were added.
    #[must_use]
    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    /// Sum of the recorded areas (pixels to copy; overlaps count twice).
    #[must_use]
    pub fn pixels(&self) -> usize {
        self.rects
            .iter()
            .map(|r| usize::from(r.w) * usize::from(r.h))
            .sum()
    }

    /// Take the recorded rects, leaving no damage.
    #[must_use]
    pub fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}
