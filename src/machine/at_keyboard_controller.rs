use std::collections::VecDeque;

use super::ps2_mouse::Ps2Mouse;

#[cfg(test)]
mod tests;

pub(super) struct AtKeyboardController {
    command_byte: u8,
    output_buffer: VecDeque<OutputByte>,
    output_port: u8,
    led_state: u8,
    mouse: Ps2Mouse,
    reset_requested: bool,
    scan_enabled: bool,
    state: AtKeyboardState,
    typematic: u8,
}

enum OutputByte {
    Keyboard(u8),
    Auxiliary(u8),
    Controller(u8),
}

impl OutputByte {
    fn value(self) -> u8 {
        match self {
            Self::Keyboard(byte) | Self::Auxiliary(byte) | Self::Controller(byte) => byte,
        }
    }
}

#[derive(PartialEq, Eq)]
enum AtKeyboardState {
    AuxiliaryDataExpected,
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
            mouse: Ps2Mouse::new(),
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
        self.output_buffer
            .push_back(OutputByte::Keyboard(scan_code));
        true
    }

    pub(super) fn try_receive_mouse_report(&mut self) {
        if !self.output_buffer.is_empty() || self.command_byte & 0x20 != 0 {
            return;
        }
        if let Some(report) = self.mouse.take_report() {
            for byte in report {
                self.output_buffer.push_back(OutputByte::Auxiliary(byte));
            }
        }
    }

    pub(super) fn irq_output(&self) -> bool {
        self.command_byte & 0x1 != 0
            && matches!(
                self.output_buffer.front(),
                Some(OutputByte::Keyboard(_)) | Some(OutputByte::Controller(_))
            )
    }

    pub(super) fn auxiliary_irq_output(&self) -> bool {
        let aux_ints_enabled = self.command_byte & 0x2 != 0;
        aux_ints_enabled && matches!(self.output_buffer.front(), Some(OutputByte::Auxiliary(_)))
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        match port {
            0x60 => self
                .output_buffer
                .pop_front()
                .map(OutputByte::value)
                .unwrap_or(0),
            0x64 => {
                // Read status register
                // Output buffer full
                let bit_0 = if self.output_buffer.is_empty() {
                    0x00
                } else {
                    0x01
                };
                // System flag
                let bit_2 = self.command_byte & 0x04;
                // Auxiliary device data available
                let bit_5 = if matches!(self.output_buffer.front(), Some(OutputByte::Auxiliary(_)))
                {
                    0x20
                } else {
                    0x00
                };
                bit_0 | bit_2 | bit_5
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
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.state = AtKeyboardState::Idle;
                    }
                    _ if self.state == AtKeyboardState::TypematicDataExpected => {
                        self.typematic = value & 0x7F;
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.state = AtKeyboardState::Idle;
                    }
                    _ if self.state == AtKeyboardState::AuxiliaryDataExpected => {
                        for &byte in self.mouse.write(value) {
                            self.output_buffer.push_back(OutputByte::Auxiliary(byte));
                        }
                        self.state = AtKeyboardState::Idle;
                    }
                    0xED => {
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.state = AtKeyboardState::LedDataExpected;
                    }
                    0xEE => {
                        // Echo
                        self.output_buffer.push_back(OutputByte::Keyboard(0xEE));
                    }
                    0xF2 => {
                        // Read Keyboard ID0
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.output_buffer.push_back(OutputByte::Keyboard(0xAB));
                        self.output_buffer.push_back(OutputByte::Keyboard(
                            if self.translation_enabled() {
                                0x41
                            } else {
                                0x83
                            },
                        ));
                    }
                    0xF3 => {
                        // Expect Typematic data
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.state = AtKeyboardState::TypematicDataExpected;
                    }
                    0xF4 => {
                        // Enable
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.scan_enabled = true;
                    }
                    0xF5 => {
                        // Default Disable
                        self.scan_enabled = false;
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                    }
                    0xF6 => {
                        // Set Defaults
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.scan_enabled = true;
                    }
                    0xFF => {
                        // Keyboard reset
                        self.typematic = Self::DEFAULT_TYPEMATIC;
                        self.output_buffer.push_back(OutputByte::Keyboard(0xFA));
                        self.output_buffer.push_back(OutputByte::Keyboard(0xAA));
                        self.scan_enabled = true;
                    }
                    _ => {}
                }
            }
            0x64 => match value {
                // Commands
                0x20 => self
                    .output_buffer
                    .push_back(OutputByte::Controller(self.command_byte)),
                0x60 => self.state = AtKeyboardState::CommandByteExpected,
                // Disable auxiliary interface
                0xA7 => self.command_byte |= 0x20,
                // Enable auxiliary interface
                0xA8 => self.command_byte &= !0x20,
                // Self test
                0xAA => {
                    self.output_buffer.push_back(OutputByte::Controller(0x55));
                    self.command_byte |= 0x04; // set bit 2, system flag
                }
                0xAB => self.output_buffer.push_back(OutputByte::Controller(0x00)),
                // Disable keyboard interface
                0xAD => self.command_byte |= 0x10,
                // Enable keyboard interface
                0xAE => self.command_byte &= !0x10,
                0xD0 => self
                    .output_buffer
                    .push_back(OutputByte::Controller(self.output_port)),
                0xD1 => self.state = AtKeyboardState::OutputDataExpected,
                0xD4 => self.state = AtKeyboardState::AuxiliaryDataExpected,
                0xFE => self.reset_requested = true,

                _ => (),
            },
            _ => (),
        }
    }

    pub(super) fn advance(&mut self, cpu_cycles: u32, cpu_hz: u64) {
        if self.mouse.advance(cpu_cycles, cpu_hz) {
            self.try_receive_mouse_report();
        }
    }

    pub(super) fn move_mouse_by(&mut self, dx: i16, dy: i16) {
        self.mouse.move_by(dx, dy);
    }

    pub(super) fn request_mouse_report(&mut self) {
        self.mouse.request_report();
    }

    pub(super) fn set_mouse_buttons(&mut self, left: bool, right: bool, middle: bool) {
        self.mouse.set_buttons(left, right, middle);
    }

    /// Whether we're doing the 8042 translation from Scan Code Set 2 to Set 1
    fn translation_enabled(&self) -> bool {
        self.command_byte & 0x40 != 0
    }
}
