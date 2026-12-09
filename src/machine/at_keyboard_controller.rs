#[cfg(test)]
mod tests;

pub(super) struct AtKeyboardController {
    output_buffer: Option<u8>,
    output_port: u8,
    reset_requested: bool,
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
            output_port: 0xCF,
            reset_requested: false,
            state: AtKeyboardState::Idle,
        }
    }

    pub(super) fn a20_enabled(&self) -> bool {
        self.output_port & 0x2 != 0
    }

    pub(super) fn take_reset_request(&mut self) -> bool {
        std::mem::take(&mut self.reset_requested)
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
            0x64 => match value {
                0xD0 => {
                    self.output_buffer = Some(self.output_port);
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
}
