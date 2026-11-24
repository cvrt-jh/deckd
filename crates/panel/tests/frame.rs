use deckd_core::layout::{Layout, Rect, Size};
use deckd_panel_logic::frame::{
    blend565, copy_rect, fill_rect, frame_pixels, write_rgba, Damage, FrameError,
};
use deckd_panel_logic::hw::rgb565;

const SCREEN: Size = Size { w: 480, h: 480 };
const SMALL: Size = Size { w: 6, h: 4 };

fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
    Rect { x, y, w, h }
}

/// `w * h` opaque pixels of one color.
fn solid(w: u16, h: u16, rgb: (u8, u8, u8)) -> Vec<u8> {
    let n = usize::from(w) * usize::from(h);
    (0..n).flat_map(|_| [rgb.0, rgb.1, rgb.2, 0xFF]).collect()
}

#[test]
fn frame_pixels_480() {
    assert_eq!(frame_pixels(SCREEN), 230_400);
}

#[test]
fn write_rgba_fills_exactly_the_window() {
    let mut frame = vec![0u16; frame_pixels(SMALL)];
    write_rgba(
        &mut frame,
        SMALL,
        rect(2, 1, 3, 2),
        &solid(3, 2, (255, 0, 0)),
    )
    .expect("fits");
    let expected: Vec<u16> = (0..4u16)
        .flat_map(|y| (0..6u16).map(move |x| (x, y)))
        .map(|(x, y)| {
            if (2..5).contains(&x) && (1..3).contains(&y) {
                0xF800
            } else {
                0
            }
        })
        .collect();
    assert_eq!(frame, expected);
}

#[test]
fn write_rgba_keeps_pixel_order() {
    let mut frame = vec![0u16; frame_pixels(SMALL)];
    // Row 0: red, green; row 1: blue, white.
    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, //
        0, 0, 255, 255, 255, 255, 255, 255,
    ];
    write_rgba(&mut frame, SMALL, rect(4, 2, 2, 2), &rgba).expect("fits");
    assert_eq!(&frame[2 * 6 + 4..2 * 6 + 6], &[0xF800, 0x07E0]);
    assert_eq!(&frame[3 * 6 + 4..3 * 6 + 6], &[0x001F, 0xFFFF]);
}

#[test]
fn write_rgba_rejects_bad_input_and_writes_nothing() {
    let mut frame = vec![7u16; frame_pixels(SMALL)];
    assert_eq!(
        write_rgba(&mut frame, SMALL, rect(5, 0, 2, 1), &solid(2, 1, (1, 2, 3))),
        Err(FrameError::OutOfScreen {
            rect: rect(5, 0, 2, 1),
            screen: SMALL
        })
    );
    assert!(matches!(
        write_rgba(&mut frame, SMALL, rect(0, 3, 1, 2), &solid(1, 2, (1, 2, 3))),
        Err(FrameError::OutOfScreen { .. })
    ));
    assert_eq!(
        write_rgba(&mut frame, SMALL, rect(0, 0, 2, 2), &solid(2, 1, (1, 2, 3))),
        Err(FrameError::RgbaLength {
            w: 2,
            h: 2,
            need: 16,
            got: 8
        })
    );
    assert_eq!(
        write_rgba(
            &mut frame[1..],
            SMALL,
            rect(0, 0, 1, 1),
            &solid(1, 1, (1, 2, 3))
        ),
        Err(FrameError::FrameSize { got: 23, need: 24 })
    );
    // u16 overflow of x + w is out of screen, not a panic.
    assert!(matches!(
        write_rgba(
            &mut frame,
            SMALL,
            rect(u16::MAX, 0, 2, 1),
            &solid(2, 1, (1, 2, 3))
        ),
        Err(FrameError::OutOfScreen { .. })
    ));
    assert!(frame.iter().all(|&px| px == 7));
}

#[test]
fn write_rgba_empty_rect_is_a_no_op() {
    let mut frame = vec![7u16; frame_pixels(SMALL)];
    write_rgba(&mut frame, SMALL, rect(6, 4, 0, 0), &[]).expect("empty rect at the edge fits");
    assert!(frame.iter().all(|&px| px == 7));
}

#[test]
fn copy_rect_copies_only_the_window() {
    let src: Vec<u16> = (0..24).collect();
    let mut dst = vec![0u16; 24];
    copy_rect(&src, &mut dst, SMALL, rect(1, 1, 2, 2)).expect("fits");
    let mut expected = vec![0u16; 24];
    for i in [7, 8, 13, 14] {
        expected[i] = u16::try_from(i).expect("small");
    }
    assert_eq!(dst, expected);
}

#[test]
fn copy_rect_rejects_out_of_screen_and_bad_frames() {
    let src = vec![1u16; 24];
    let mut dst = vec![0u16; 24];
    assert!(matches!(
        copy_rect(&src, &mut dst, SMALL, rect(0, 0, 7, 1)),
        Err(FrameError::OutOfScreen { .. })
    ));
    assert!(matches!(
        copy_rect(&src[..23], &mut dst, SMALL, rect(0, 0, 1, 1)),
        Err(FrameError::FrameSize { .. })
    ));
    assert!(matches!(
        copy_rect(&src, &mut dst[..23], SMALL, rect(0, 0, 1, 1)),
        Err(FrameError::FrameSize { .. })
    ));
    assert!(dst.iter().all(|&px| px == 0));
}

/// A full page drawn into the back frame, then the damage copied into the
/// other frame, leaves both frames identical (the invariant the firmware
/// keeps between presents).
#[test]
fn page_damage_copy_makes_frames_equal() {
    let mut front = vec![0x1234u16; frame_pixels(SCREEN)];
    let mut back = front.clone();
    let mut damage = Damage::new();
    for key in 0..Layout::Grid4x4.key_count() {
        let r = Layout::Grid4x4.key_rect(key, SCREEN).expect("key fits");
        let shade = key * 15;
        write_rgba(
            &mut back,
            SCREEN,
            r,
            &solid(r.w, r.h, (shade, 0, 255 - shade)),
        )
        .expect("fits");
        damage.push(r);
    }
    assert_eq!(damage.rects().len(), 16);
    assert_eq!(damage.pixels(), 16 * 114 * 114);
    // Swap: the back frame is shown, the old front must catch up.
    std::mem::swap(&mut front, &mut back);
    assert_ne!(front, back);
    for &r in damage.take().rects() {
        copy_rect(&front, &mut back, SCREEN, r).expect("fits");
    }
    assert_eq!(front, back);
    assert!(damage.is_empty());
}

#[test]
fn damage_skips_covered_and_empty_rects() {
    let mut damage = Damage::new();
    damage.push(rect(0, 0, 0, 5));
    assert!(damage.is_empty());
    damage.push(rect(10, 10, 20, 20));
    damage.push(rect(10, 10, 20, 20));
    damage.push(rect(15, 15, 5, 5));
    assert_eq!(damage.rects(), &[rect(10, 10, 20, 20)]);
    // Partly overlapping: kept.
    damage.push(rect(25, 25, 10, 10));
    assert_eq!(damage.rects().len(), 2);
}

#[test]
fn damage_drops_rects_a_new_one_covers() {
    let mut damage = Damage::new();
    damage.push(rect(0, 0, 114, 114));
    damage.push(rect(123, 0, 114, 114));
    damage.push(rect(300, 300, 10, 10));
    // The banner covers the top row.
    damage.push(rect(0, 0, 480, 120));
    assert_eq!(
        damage.rects(),
        &[rect(300, 300, 10, 10), rect(0, 0, 480, 120)]
    );
    assert_eq!(damage.pixels(), 100 + 480 * 120);
}

#[test]
fn damage_take_leaves_it_empty() {
    let mut damage = Damage::new();
    damage.push(rect(1, 2, 3, 4));
    let taken = damage.take();
    assert!(damage.is_empty());
    assert_eq!(taken.rects(), &[rect(1, 2, 3, 4)]);
}

#[test]
fn fill_rect_fills_exactly_the_window() {
    let mut frame = vec![0u16; frame_pixels(SMALL)];
    fill_rect(&mut frame, SMALL, rect(1, 2, 4, 2), 0xABCD).expect("fits");
    for (i, &px) in frame.iter().enumerate() {
        let (x, y) = (i % 6, i / 6);
        let inside = (1..5).contains(&x) && (2..4).contains(&y);
        assert_eq!(px, if inside { 0xABCD } else { 0 }, "({x},{y})");
    }
}

#[test]
fn fill_rect_rejects_out_of_screen() {
    let mut frame = vec![0u16; frame_pixels(SMALL)];
    assert!(matches!(
        fill_rect(&mut frame, SMALL, rect(0, 0, 6, 5), 1),
        Err(FrameError::OutOfScreen { .. })
    ));
    assert!(frame.iter().all(|&px| px == 0));
}

#[test]
fn blend565_ends_and_middle() {
    let bg = rgb565(0x2A, 0x2A, 0x2A);
    // Every RGB565 value survives alpha 0 unchanged.
    for dst in [0u16, 0xFFFF, 0xF800, 0x07E0, 0x001F, bg, 0x1234, 0x8410] {
        assert_eq!(blend565(dst, (255, 255, 255), 0), dst, "{dst:#06x}");
    }
    assert_eq!(
        blend565(bg, (0xFF, 0xC1, 0x07), 255),
        rgb565(0xFF, 0xC1, 0x07)
    );
    // Half white over black is mid grey.
    assert_eq!(blend565(0, (255, 255, 255), 128), rgb565(128, 128, 128));
}

#[test]
fn blend565_alpha_zero_is_identity_for_every_value() {
    for dst in 0..=u16::MAX {
        assert_eq!(blend565(dst, (1, 2, 3), 0), dst);
    }
}
