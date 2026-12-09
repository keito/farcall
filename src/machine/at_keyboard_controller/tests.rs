use super::AtKeyboardController;

#[test]
fn output_port_reply_is_buffered_until_data_is_read() {
    let mut controller = AtKeyboardController::new();
    assert_eq!(controller.read(0x64) & 1, 0);

    controller.write(0x64, 0xD1);
    controller.write(0x60, 0xA3);
    controller.write(0x64, 0xD0);
    assert_eq!(controller.read(0x64) & 1, 1);
    assert_eq!(controller.read(0x64) & 1, 1);

    // Changing the output port must not change the already buffered reply.
    controller.write(0x64, 0xD1);
    controller.write(0x60, 0xA1);
    assert_eq!(controller.read(0x60), 0xA3);
    assert_eq!(controller.read(0x64) & 1, 0);
    assert!(!controller.a20_enabled());

    // Consuming the reply leaves the output-port register intact.
    controller.write(0x64, 0xD0);
    assert_eq!(controller.read(0x60), 0xA1);
    assert_eq!(controller.read(0x64) & 1, 0);
}

#[test]
fn output_port_write_consumes_one_data_byte_and_a20_follows_bit_one() {
    let mut controller = AtKeyboardController::new();
    let original = controller.output_port;
    controller.write(0x60, original ^ 0x02);
    assert_eq!(controller.output_port, original);

    for (value, a20_enabled) in [(0xA3, true), (0xA1, false)] {
        let before = controller.output_port;
        controller.write(0x64, 0xD1);
        assert_eq!(controller.output_port, before);

        controller.write(0x60, value);
        assert_eq!(controller.output_port, value);
        assert_eq!(controller.a20_enabled(), a20_enabled);

        // The command authorizes one output-port byte, not every later
        // data write. Other output-port bits must also be preserved.
        controller.write(0x60, value ^ 0x02);
        assert_eq!(controller.output_port, value);
        assert_eq!(controller.a20_enabled(), a20_enabled);
    }
}
