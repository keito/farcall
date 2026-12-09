use super::AtKeyboardController;

#[test]
fn successful_self_test_sets_system_flag_and_buffers_its_reply() {
    // IBM AT Technical Reference, March 1986, PDF pages 69 and 71:
    // System Flag starts clear and remains set after a successful self-test;
    // command AAh places 55h in the output buffer.
    let mut controller = AtKeyboardController::new();
    assert_eq!(controller.read(0x64) & 0x05, 0);

    controller.write(0x64, 0xAA);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert_eq!(controller.read(0x60), 0x55);
    assert_eq!(controller.read(0x64) & 0x05, 0x04);
}

#[test]
fn keyboard_reset_replies_in_order_without_resetting_the_cpu_or_a20() {
    let mut controller = AtKeyboardController::new();
    controller.write(0x64, 0xAA);
    assert_eq!(controller.read(0x60), 0x55);
    controller.write(0x64, 0xD1);
    controller.write(0x60, 0xCD); // Keep reset inactive and disable A20.

    controller.write(0x60, 0xFF);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert_eq!(controller.read(0x60), 0xFA);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert_eq!(controller.read(0x60), 0xAA);
    assert_eq!(controller.read(0x64) & 0x05, 0x04);
    assert_eq!(controller.output_port, 0xCD);
    assert!(!controller.a20_enabled());
    assert!(!controller.take_reset_request());
}

#[test]
fn keyboard_enable_preserves_a_pending_controller_reply() {
    let mut controller = AtKeyboardController::new();
    controller.write(0x64, 0xD0); // The controller's output-port reply is pending.
    controller.write(0x60, 0xF4); // Keyboard acknowledgement follows that reply.

    assert_eq!(controller.read(0x60), 0xCF);
    assert_eq!(controller.read(0x64) & 1, 1);
    assert_eq!(controller.read(0x60), 0xFA);
    assert_eq!(controller.read(0x64) & 1, 0);
}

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
fn command_byte_write_consumes_one_data_byte_and_preserves_the_output_port() {
    let mut controller = AtKeyboardController::new();
    controller.write(0x64, 0xD1);
    controller.write(0x60, 0xCD); // A20 disabled, distinct from command byte FFh.

    controller.write(0x64, 0x60);
    controller.write(0x60, 0xFF); // Command-byte data, not keyboard reset.
    assert_eq!(controller.command_byte, 0xFF);
    assert_eq!(controller.read(0x64) & 0x05, 0x04); // System Flag, no reply.
    assert_eq!(controller.output_port, 0xCD);
    assert!(!controller.a20_enabled());
    assert!(!controller.take_reset_request());

    // The next byte must be decoded as a keyboard command again.
    controller.write(0x60, 0xF5);
    assert!(!controller.scan_enabled);
    assert_eq!(controller.command_byte, 0xFF);
    assert_eq!(controller.read(0x60), 0xFA);
    assert_eq!(controller.read(0x64) & 0x05, 0x04);

    controller.write(0x64, 0x20); // Buffer the current command byte.
    controller.write(0x64, 0x60);
    controller.write(0x60, 0x00);
    // The System Flag follows the new byte; the queued reply is a snapshot.
    assert_eq!(controller.read(0x64) & 0x05, 0x01);
    assert_eq!(controller.read(0x60), 0xFF);
    controller.write(0x64, 0x20);
    assert_eq!(controller.read(0x64) & 0x05, 0x01); // Zero is still a valid reply.
    assert_eq!(controller.read(0x60), 0x00);
    assert_eq!(controller.read(0x64) & 0x05, 0x00);
    assert_eq!(controller.output_port, 0xCD);
}

#[test]
fn output_port_write_consumes_one_data_byte_and_a20_follows_bit_one() {
    let mut controller = AtKeyboardController::new();
    let original = controller.output_port;
    controller.write(0x60, original ^ 0x02);
    assert_eq!(controller.output_port, original);

    // FFh after D1h is output-port data, not a keyboard reset command.
    for (value, a20_enabled) in [(0xA3, true), (0xA1, false), (0xFF, true)] {
        let before = controller.output_port;
        controller.write(0x64, 0xD1);
        assert_eq!(controller.output_port, before);

        controller.write(0x60, value);
        assert_eq!(controller.output_port, value);
        assert_eq!(controller.a20_enabled(), a20_enabled);
        assert_eq!(
            controller.read(0x64) & 1,
            0,
            "output-port data has no reply"
        );

        // The command authorizes one output-port byte, not every later
        // data write. Other output-port bits must also be preserved.
        controller.write(0x60, value ^ 0x02);
        assert_eq!(controller.output_port, value);
        assert_eq!(controller.a20_enabled(), a20_enabled);
    }
}
