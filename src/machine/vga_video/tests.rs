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
}
