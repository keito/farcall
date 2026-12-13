use super::VgaVideo;

fn write_registers(vga: &mut VgaVideo, index_port: u16, registers: &[(u8, u8)]) {
    for &(index, value) in registers {
        vga.write(index_port, index);
        vga.write(index_port + 1, value);
    }
}

#[test]
fn text_mode_wraps_the_start_cell_and_skips_row_padding() {
    let mut vga = VgaVideo::new();
    vga.write(0x3C2, 0x03);
    // Odd/even character and attribute writes at B8000h.
    write_registers(&mut vga, 0x3C4, &[(2, 0x03), (4, 0x02)]);
    write_registers(&mut vga, 0x3CE, &[(5, 0x10), (6, 0x0E), (8, 0xFF)]);
    write_registers(&mut vga, 0x3D4, &[(0x0C, 0xFF), (0x0D, 0xFF), (0x13, 41)]);

    // Cell 0xFFFF wraps to cell 0 in column 1. With 82 cells per row,
    // the next row starts at cell 81. Equal foreground and background
    // colors keep the check independent of the installed font.
    vga.write_memory(0xB8001, 0x33);
    vga.write_memory(0xB80A3, 0x55);

    let (width, height) = vga.dimensions();
    let mut frame = vec![0xFF; width * height];
    vga.render(&mut frame);
    assert_eq!(frame[0], 0);
    assert_eq!(frame[super::CELL_WIDTH], 3);
    assert_eq!(frame[super::GLYPH_HEIGHT * width], 5);
}

#[test]
fn text_mode_duplicates_the_eighth_pixel_only_for_enabled_line_graphics() {
    let mut vga = VgaVideo::new();
    vga.write(0x3C2, 0x03);
    let characters = [0xBF, 0xC0, 0xC4, 0xDF, 0xE0];

    // Upload two rows to each plane 2 glyph. Only the first ends in a lit pixel.
    write_registers(&mut vga, 0x3C4, &[(2, 0x04), (4, 0x06)]);
    write_registers(&mut vga, 0x3CE, &[(6, 0x04), (8, 0xFF)]);
    for character in characters {
        let glyph = 0xA0000 + usize::from(character) * 32;
        vga.write_memory(glyph + 14, 0x01);
        vga.write_memory(glyph + 15, 0xFE);
    }

    // Restore odd/even text access and display the glyphs in yellow on blue.
    write_registers(&mut vga, 0x3C4, &[(2, 0x03), (4, 0x02)]);
    write_registers(&mut vga, 0x3CE, &[(5, 0x10), (6, 0x0E)]);
    write_registers(&mut vga, 0x3D4, &[(9, 15), (0x13, 40)]);
    for (column, character) in characters.into_iter().enumerate() {
        vga.write_memory(0xB8000 + column * 2, character);
        vga.write_memory(0xB8001 + column * 2, 0x1E);
    }

    let (width, height) = vga.dimensions();
    assert_eq!((width, height), (720, 400));
    let mut frame = vec![0xFF; width * height];
    for (mode, ninth_pixels) in [(0x04, [1, 14, 14, 14, 1]), (0x00, [1; 5])] {
        vga.read(0x3DA);
        vga.write(0x3C0, 0x30); // Attribute Mode Control, display enabled.
        vga.write(0x3C0, mode);
        vga.render(&mut frame);
        for (column, ninth) in ninth_pixels.into_iter().enumerate() {
            let start = 14 * width + column * 9;
            assert_eq!(&frame[start + 6..start + 9], &[1, 14, ninth]);
            let start = start + width;
            assert_eq!(&frame[start + 6..start + 9], &[14, 1, 1]);
        }
    }
}

#[test]
fn mode_13h_wraps_chain4_pixels_and_skips_row_padding() {
    let mut vga = VgaVideo::new();
    vga.write(0x3C2, 0x03);
    // Chain-4 addressing and 256-color shift mode at A0000h.
    write_registers(&mut vga, 0x3C4, &[(2, 0x0F), (4, 0x0E)]);
    write_registers(&mut vga, 0x3CE, &[(5, 0x40), (6, 0x05), (8, 0xFF)]);
    write_registers(&mut vga, 0x3D4, &[(0x0C, 0x3F), (0x0D, 0xFF), (0x13, 41)]);

    // Doubleword 0x3FFF starts at byte 0xFFFC. Each plane supplies one
    // pixel before the display wraps to byte zero.
    for (i, color) in [17, 42, 128, 255].into_iter().enumerate() {
        vga.write_memory(0xAFFFC + i, color);
    }
    vga.write_memory(0xA0000, 64);
    // A 328-byte stride puts the second scanline at byte 324.
    vga.write_memory(0xA0144, 99);

    let (width, height) = vga.dimensions();
    let mut frame = vec![0xFF; width * height];
    vga.render(&mut frame);
    assert_eq!(&frame[..10], &[17, 17, 42, 42, 128, 128, 255, 255, 64, 64]);
    assert_eq!(&frame[width..width + 2], &[99, 99]);
}

#[test]
fn dac_readback_preserves_rgb_order_across_index_wraparound() {
    let mut vga = VgaVideo::new();

    // Write entries 255 and 0. Polling the DAC state must not interrupt RGB.
    vga.write(0x3C8, 0xFF);
    for component in [0xFF, 0xA2, 0x40, 1, 2, 3] {
        vga.write(0x3C9, component);
        assert_eq!(vga.read(0x3C7), 0x00);
    }
    assert_eq!(vga.read(0x3C8), 1);

    // The PEL mask affects display only. Read back the stored six-bit values.
    vga.write(0x3C6, 0);
    vga.write(0x3C7, 0xFF);
    for expected in [63, 34, 0, 1, 2, 3] {
        assert_eq!(vga.read(0x3C7), 0x03);
        assert_eq!(vga.read(0x3C9), expected);
    }

    // Switching to writes halfway through a read must restart at red.
    vga.write(0x3C7, 0);
    assert_eq!(vga.read(0x3C9), 1);
    vga.write(0x3C8, 7);
    assert_eq!(vga.read(0x3C7), 0x00);
    for component in [9, 8, 7] {
        vga.write(0x3C9, component);
    }
    vga.write(0x3C7, 7);
    assert_eq!(
        [vga.read(0x3C9), vga.read(0x3C9), vga.read(0x3C9)],
        [9, 8, 7]
    );
}

#[test]
fn mode_12h_cpu_write_renders_the_bottom_right_pixel() {
    let mut vga = VgaVideo::new();

    // Enable video RAM and the color CRTC ports.
    vga.write(0x3C2, 0x03);
    for (index, value) in [
        (0x01, 0x01), // Eight dots per character clock.
        (0x02, 0x05), // Map Mask: write planes 0 and 2, giving color 5.
        (0x04, 0x06), // Sequential addressing, without odd/even or chain-4.
    ] {
        vga.write(0x3C4, index);
        vga.write(0x3C5, value);
    }
    for (index, value) in [
        (0x05, 0x00), // Write mode 0 and the 16-color shift mode.
        (0x06, 0x05), // Graphics mode, A0000h..AFFFFh memory window.
        (0x08, 0xFF), // Write all eight bits of the CPU byte.
    ] {
        vga.write(0x3CE, index);
        vga.write(0x3CF, value);
    }
    for (index, value) in [
        (0x01, 79),   // 80 character clocks give 640 visible pixels.
        (0x07, 0x02), // Vertical Display End bit 8.
        (0x12, 0xDF), // Vertical Display End = 479, giving 480 lines.
        (0x13, 40),   // Offset: 80 bytes per scanline in each plane.
    ] {
        vga.write(0x3D4, index);
        vga.write(0x3D5, value);
    }

    // Enable all display color planes and map pixel color 5 to DAC entry 5.
    vga.read(0x3DA); // Reset the Attribute Controller to expect an index.
    for (index, value) in [(0x12, 0x0F), (0x05, 0x05)] {
        vga.write(0x3C0, index);
        vga.write(0x3C0, value);
    }
    vga.write(0x3C0, 0x20); // Select normal palette operation.

    // Program magenta at entry 5 and green at entry 1, using six-bit components.
    for (index, rgb) in [(5, [63, 0, 63]), (1, [0, 63, 0])] {
        vga.write(0x3C8, index);
        for component in rgb {
            vga.write(0x3C9, component);
        }
    }

    // The last visible byte is at A0000h + 479 * 80 + 79.
    // Its least significant bit is pixel (639, 479).
    vga.write_memory(0xA95FF, 0x01);

    let (width, height) = vga.dimensions();
    assert_eq!((width, height), (640, 480));
    let mut frame = vec![0xFF; width * height];
    vga.render(&mut frame);

    let last_pixel = frame.len() - 1;
    assert_eq!(frame[last_pixel], 5);
    assert!(
        frame[..last_pixel].iter().all(|&pixel| pixel == 0),
        "only the bottom-right pixel should be colored"
    );

    assert_eq!(vga.read(0x3C6), 0xFF);
    assert_eq!(vga.palette_color_to_rgb(frame[last_pixel]), [255, 0, 255]);

    // Masking changes the displayed color, while preserving the pixel index
    // and the programmed DAC entries for when the mask is restored.
    for (mask, expected_rgb) in [(0x01, [0, 255, 0]), (0xFF, [255, 0, 255])] {
        vga.write(0x3C6, mask);
        assert_eq!(vga.read(0x3C6), mask);
        vga.render(&mut frame);
        assert_eq!(frame[last_pixel], 5);
        assert_eq!(
            vga.palette_color_to_rgb(frame[last_pixel]),
            expected_rgb,
            "PEL mask {mask:02X}"
        );
    }

    // Start at 0xFFFF with two padding bytes after each visible row.
    for (index, value) in [(0x0C, 0xFF), (0x0D, 0xFF), (0x13, 41)] {
        vga.write(0x3D4, index);
        vga.write(0x3D5, value);
    }
    // The second row begins at (0xFFFF + 82) mod 65536 = 0x0051.
    vga.write_memory(0xA0051, 0x80);
    vga.render(&mut frame);
    assert_eq!(frame[width], 5);
}
