use super::*;

fn display_size(width: u16, height: u16) -> (usize, usize) {
    calc_display_size(Winsize {
        ws_row: 25,
        ws_col: 80,
        ws_xpixel: width,
        ws_ypixel: height,
    })
}

#[test]
fn width_limited_image_reserves_padding_and_preserves_aspect_ratio() {
    assert_eq!(display_size(816, 1016), (800, 600));
}

#[test]
fn height_limited_image_reserves_padding_and_preserves_aspect_ratio() {
    assert_eq!(display_size(2016, 616), (800, 600));
}

#[test]
fn large_terminal_sizes_cap_both_image_dimensions() {
    assert_eq!(display_size(1295, 976), (1279, 959));
    assert_eq!(display_size(1296, 976), (1280, 960));
    assert_eq!(display_size(1297, 976), (1280, 960));
    assert_eq!(display_size(u16::MAX, u16::MAX), (1280, 960));
}

#[test]
fn terminals_without_room_for_padding_produce_zero_size() {
    for dimension in [0, 1, 15, 16] {
        assert_eq!(display_size(dimension, u16::MAX), (0, 0));
        assert_eq!(display_size(u16::MAX, dimension), (0, 0));
    }
    assert_eq!(display_size(0, 0), (0, 0));
}

#[test]
fn tiny_images_round_down_without_exceeding_available_space() {
    assert_eq!(display_size(17, u16::MAX), (1, 0));
    assert_eq!(display_size(u16::MAX, 17), (1, 1));
}

#[test]
fn image_dimensions_stay_bounded_and_fit_available_space() {
    for width in 0..=u16::MAX {
        for height in [0, 15, 16, 17, 18, 200, 600, 976, u16::MAX] {
            let (image_width, image_height) = display_size(width, height);
            assert!(image_width <= MAX_DISPLAY_WIDTH);
            assert!(image_height <= 960);
            assert!(image_width <= usize::from(width.saturating_sub(16)));
            assert!(image_height <= usize::from(height.saturating_sub(16)));
        }
    }
}

#[test]
fn indexed_png_preserves_palette_and_pixels_at_four_and_eight_bit_depths() {
    let palette: [[u8; 3]; 256] = std::array::from_fn(|index| [index as u8, 255 - index as u8, 42]);
    for (pixels, depth, palette_entries) in [
        ([15, 0, 2, 3, 4, 5], png::BitDepth::Four, 16),
        ([0, 16, 255, 2, 3, 4], png::BitDepth::Eight, 256),
    ] {
        // Scale a 3x2 source to an odd width and repeat each source row.
        let commands = encode_image(&pixels, 3, 2, 5, 4, &palette).unwrap();
        let payload: String = commands
            .iter()
            .map(|command| {
                command
                    .split_once(';')
                    .unwrap()
                    .1
                    .strip_suffix("\x1b\\")
                    .unwrap()
            })
            .collect();
        let bytes = STANDARD.decode(payload).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().bit_depth, depth);
        assert_eq!(reader.info().color_type, png::ColorType::Indexed);
        assert_eq!(
            reader.info().palette.as_deref(),
            Some(palette[..palette_entries].as_flattened())
        );

        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!((info.width, info.height), (21, 20));
        let row_bytes = info.line_size;
        for y in 0..20 {
            for x in 0..21 {
                let actual = if depth == png::BitDepth::Four {
                    let byte = decoded[y * row_bytes + x / 2];
                    if x % 2 == 0 { byte >> 4 } else { byte & 15 }
                } else {
                    decoded[y * row_bytes + x]
                };
                let expected = if (8..12).contains(&y) && (8..13).contains(&x) {
                    let source_y = (y - 8) / 2;
                    let source_x = (x - 8) * 3 / 5;
                    pixels[source_y * 3 + source_x]
                } else {
                    0 // Padding uses palette index zero.
                };
                assert_eq!(actual, expected, "depth={depth:?}, pixel=({x}, {y})");
            }
        }
    }
}
