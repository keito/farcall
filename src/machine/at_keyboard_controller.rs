pub(super) struct AtKeyboardController {
    output_buffer: Option<u8>,
    output_port: u8,
    state: AtKeyboardState,
}

#[derive(PartialEq, Eq)]
enum AtKeyboardState {
    Idle,
    OutputDataExpected,
}

impl AtKeyboardController {
    pub(super) fn new() -> Self {
        Self {
            output_buffer: None,
            output_port: 0x01,
            state: AtKeyboardState::Idle,
        }
    }

    pub(super) fn a20_enabled(&self) -> bool {
        self.output_port & 0x2 != 0
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        match port {
            0x60 => self.output_buffer.take().unwrap_or(0),
            0x64 => {
                if self.output_buffer.is_some() {
                    0x01
                } else {
                    0x00
                }
            }
            _ => 0,
        }
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x60 => {
                if self.state == AtKeyboardState::OutputDataExpected {
                    self.output_port = value;
                    self.state = AtKeyboardState::Idle;
                }
            }
            0x64 => {
                match value {
                    0xD0 => {
                        self.output_buffer = Some(self.output_port);
                    }
                    0xD1 => {
                        // Output port data is expected
                        self.state = AtKeyboardState::OutputDataExpected;
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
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
}
