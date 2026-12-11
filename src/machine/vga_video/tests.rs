use super::VgaVideo;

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
}
