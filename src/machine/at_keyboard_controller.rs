use std::collections::VecDeque;

#[cfg(test)]
mod tests;

pub(super) struct AtKeyboardController {
    command_byte: u8,
    output_buffer: VecDeque<u8>,
    output_port: u8,
    led_state: u8,
    reset_requested: bool,
    scan_enabled: bool,
    state: AtKeyboardState,
    typematic: u8,
}

#[derive(PartialEq, Eq)]
enum AtKeyboardState {
    Idle,
    CommandByteExpected,
    LedDataExpected,
    OutputDataExpected,
    TypematicDataExpected,
}

impl AtKeyboardController {
    const DEFAULT_TYPEMATIC: u8 = 0x2B; // 500ms delay, ~10.9 repetitions per second

    pub(super) fn new() -> Self {
        Self {
            command_byte: 0,
            output_buffer: VecDeque::new(),
            output_port: 0xCF,
            led_state: 0,
            reset_requested: false,
            scan_enabled: true,
            state: AtKeyboardState::Idle,
            typematic: Self::DEFAULT_TYPEMATIC,
        }
    }

    pub(super) fn a20_enabled(&self) -> bool {
        self.output_port & 0x2 != 0
    }

    pub(super) fn take_reset_request(&mut self) -> bool {
        std::mem::take(&mut self.reset_requested)
    }

    pub(super) fn can_receive_scan_code(&self) -> bool {
        let interface_enabled = self.command_byte & 0x10 == 0;
        self.scan_enabled
            && self.output_buffer.is_empty()
            && interface_enabled
            && !matches!(
                self.state,
                AtKeyboardState::TypematicDataExpected | AtKeyboardState::LedDataExpected
            )
    }

    pub(super) fn try_receive_scan_code(&mut self, scan_code: u8) -> bool {
        if !self.can_receive_scan_code() {
            return false;
        }
        self.output_buffer.push_back(scan_code);
        true
    }

    pub(super) fn irq_output(&self) -> bool {
        self.command_byte & 0x1 != 0 && !self.output_buffer.is_empty()
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        match port {
            0x60 => self.output_buffer.pop_front().unwrap_or(0),
            0x64 => {
                // Read status register
                let bit_0 = if self.output_buffer.is_empty() {
                    0x00
                } else {
                    0x01
                };
                let bit_2 = self.command_byte & 0x04;
                bit_0 | bit_2
            }
            _ => 0,
        }
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x60 => {
                match value {
                    _ if self.state == AtKeyboardState::OutputDataExpected => {
                        self.output_port = value;
                        self.state = AtKeyboardState::Idle;
                    }
                    _ if self.state == AtKeyboardState::CommandByteExpected => {
                        self.command_byte = value;
                        self.state = AtKeyboardState::Idle;
                    }
                    _ if self.state == AtKeyboardState::LedDataExpected => {
                        self.led_state = value & 0x07;
                        self.output_buffer.push_back(0xFA);
                        self.state = AtKeyboardState::Idle;
                    }
                    _ if self.state == AtKeyboardState::TypematicDataExpected => {
                        self.typematic = value & 0x7F;
                        self.output_buffer.push_back(0xFA);
                        self.state = AtKeyboardState::Idle;
                    }
                    0xED => {
                        self.output_buffer.push_back(0xFA);
                        self.state = AtKeyboardState::LedDataExpected;
                    }
                    0xEE => {
                        // Echo
                        self.output_buffer.push_back(0xEE);
                    }
                    0xF2 => {
                        // Read Keyboard ID
                        self.output_buffer.push_back(0xFA);
                        self.output_buffer.push_back(0xAB);
                        self.output_buffer.push_back(if self.translation_enabled() {
                            0x41
                        } else {
                            0x83
                        });
                    }
                    0xF3 => {
                        // Expect Typematic data
                        self.output_buffer.push_back(0xFA);
                        self.state = AtKeyboardState::TypematicDataExpected;
                    }
                    0xF4 => {
                        // Enable
                        self.output_buffer.push_back(0xFA);
                        self.scan_enabled = true;
                    }
                    0xF5 => {
                        // Default Disable
                        self.scan_enabled = false;
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(0xFA);
                    }
                    0xF6 => {
                        // Set Defaults
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(0xFA);
                        self.scan_enabled = true;
                    }
                    0xFF => {
                        // Keyboard reset
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(0xFA);
                        self.output_buffer.push_back(0xAA);
                        self.scan_enabled = true;
                    }
                    _ => {}
                }
            }
            0x64 => match value {
                // Commands
                0x20 => {
                    self.output_buffer.push_back(self.command_byte);
                }
                0x60 => {
                    self.state = AtKeyboardState::CommandByteExpected;
                }
                0xAA => {
                    // Self test
                    self.output_buffer.push_back(0x55);
                    self.command_byte |= 0x04; // set bit 2, system flag
                }
                0xAB => {
                    self.output_buffer.push_back(0x00);
                }
                0xAD => {
                    // Disable keyboard interface
                    self.command_byte |= 0x10;
                }
                0xAE => {
                    // Enable keyboard interface
                    self.command_byte &= !0x10;
                }
                0xD0 => {
                    self.output_buffer.push_back(self.output_port);
                }
                0xD1 => {
                    self.state = AtKeyboardState::OutputDataExpected;
                }
                0xFE => {
                    self.reset_requested = true;
                }
                _ => (),
            },
            _ => (),
        }
    }

    /// Whether we're doing the 8042 translation from Scan Code Set 2 to Set 1
    fn translation_enabled(&self) -> bool {
        self.command_byte & 0x40 != 0
    }
}
