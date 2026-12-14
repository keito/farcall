use super::AtKeyboardController;

#[test]
fn mouse_status_returns_flags_resolution_and_sample_rate_after_ack() {
    let mut controller = AtKeyboardController::new();
    let mut exchange = |byte, reply: &[u8]| {
        controller.write(0x64, 0xD4);
        controller.write(0x60, byte);
        for &expected in reply {
            assert_eq!(controller.read(0x64) & 0x21, 0x21, "missing auxiliary byte");
            assert_eq!(controller.read(0x60), expected);
        }
        assert_eq!(controller.read(0x64) & 1, 0);
    };

    exchange(0xE9, &[0xFA, 0, 2, 100]);
    for byte in [0xE7, 0xE8, 3, 0xF3, 200] {
        exchange(byte, &[0xFA]);
    }
    exchange(0xE9, &[0xFA, 0x10, 3, 200]);
    exchange(0xF4, &[0xFA]);
    exchange(0xE9, &[0xFA, 0x30, 3, 200]);

    exchange(0xF6, &[0xFA]); // Set Defaults omits the reset self-test and device ID.
    exchange(0xE9, &[0xFA, 0, 2, 100]);
}

#[test]
fn mouse_report_waits_for_keyboard_and_auxiliary_interface_then_allows_polling() {
    // Choose a clock that leaves fractional cycles at the default 100 Hz.
    let cpu_hz = 8_000_033_u64;
    let sample_cycle = |n: u64| (n * cpu_hz).div_ceil(100) as u32;
    let mut controller = AtKeyboardController::new();
    controller.write(0x64, 0xD4);
    controller.write(0x60, 0xF4);
    assert_eq!(controller.read(0x60), 0xFA);

    assert!(controller.try_receive_scan_code(0x1E));
    controller.mouse.move_by(5, -10);
    controller.advance(sample_cycle(1), cpu_hz);
    assert_eq!(controller.read(0x60), 0x1E);
    assert_eq!(controller.read(0x64) & 1, 0);

    controller.write(0x64, 0xA7); // Disable the auxiliary interface.
    assert_eq!(controller.read(0x64) & 1, 0);
    controller.advance(sample_cycle(2) - sample_cycle(1), cpu_hz);
    assert_eq!(controller.read(0x64) & 1, 0);

    controller.write(0x64, 0xA8); // Enable the interface with IRQ12 still disabled.
    assert_eq!(controller.read(0x64) & 1, 0);
    controller.advance(sample_cycle(3) - sample_cycle(2) - 1, cpu_hz);
    assert_eq!(controller.read(0x64) & 1, 0);
    controller.advance(1, cpu_hz);
    for expected in [0x28, 5, 0xF6] {
        assert!(!controller.auxiliary_irq_output());
        assert_eq!(controller.read(0x64) & 0x21, 0x21);
        assert_eq!(controller.read(0x60), expected);
    }
    controller.advance(sample_cycle(4) - sample_cycle(3), cpu_hz);
    assert_eq!(controller.read(0x64) & 1, 0);
}

#[test]
fn read_keyboard_id_reflects_the_current_controller_translation_bit() {
    let mut controller = AtKeyboardController::new();
    // The controller translates the second ID byte like the Set 2 code for F7.
    for (command_byte, last_byte) in [(0x45, 0x41), (0x05, 0x83)] {
        controller.write(0x64, 0x60);
        controller.write(0x60, command_byte);
        controller.write(0x60, 0xF2);
        for expected in [0xFA, 0xAB, last_byte] {
            assert_eq!(controller.read(0x60), expected);
        }
        assert_eq!(controller.read(0x64) & 1, 0);
    }
}

#[test]
fn set_leds_consumes_one_data_byte_without_changing_scanning() {
    let mut controller = AtKeyboardController::new();
    // F5h would disable scanning if interpreted as a command.
    for (data, expected) in [(0x06, 0x06), (0xF5, 0x05), (0x00, 0x00)] {
        let previous = controller.led_state;
        controller.write(0x60, 0xED);
        assert_eq!(controller.led_state, previous);
        assert_eq!(controller.read(0x60), 0xFA);
        controller.write(0x60, data);
        assert_eq!(controller.read(0x60), 0xFA);
        assert_eq!(controller.led_state, expected);
        assert!(controller.scan_enabled);
    }
    controller.write(0x60, 0xF5);
    assert_eq!(controller.read(0x60), 0xFA);
    assert!(!controller.try_receive_scan_code(0x1E));
}

#[test]
fn interface_commands_preserve_other_command_bits_and_allow_polling_without_irq1() {
    let mut controller = AtKeyboardController::new();
    controller.write(0x64, 0x60);
    controller.write(0x60, 0x44); // Translation and system flag, IRQ1 disabled.
    for (command, expected) in [(0xAD, 0x54), (0xA7, 0x74), (0xA8, 0x54), (0xAE, 0x44)] {
        controller.write(0x64, command);
        controller.write(0x64, 0x20);
        assert!(!controller.try_receive_scan_code(0x1E));
        assert_eq!(controller.read(0x60), expected);
    }
    assert!(controller.try_receive_scan_code(0x1E));
    assert!(!controller.irq_output());
    assert_eq!(controller.read(0x64) & 1, 1);
    assert_eq!(controller.read(0x60), 0x1E);
}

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

    controller.write(0x60, 0xF5); // Disable scanning before reset.
    assert_eq!(controller.read(0x60), 0xFA);
    assert!(!controller.try_receive_scan_code(0x1E));

    controller.write(0x60, 0xFF);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert!(!controller.try_receive_scan_code(0x1E));
    assert_eq!(controller.read(0x60), 0xFA);
    assert_eq!(controller.read(0x64) & 0x05, 0x05);
    assert!(!controller.try_receive_scan_code(0x1E));
    assert_eq!(controller.read(0x60), 0xAA);
    assert_eq!(controller.read(0x64) & 0x05, 0x04);
    assert!(controller.try_receive_scan_code(0x1E));
    assert_eq!(controller.read(0x60), 0x1E);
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
