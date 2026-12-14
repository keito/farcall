/// Implements a subset of the DOSLIB protocol for communicating with
/// the DOSBox integration device (DBOXMPI.DRV), currently for absolutely
/// positioned mouse support.
pub(super) struct DosBoxIntegration {
    index: u32,
    data: u32,
    index_position: u8,
    data_position: u8,
    mouse_x: u16,
    mouse_y: u16,
    mouse_notify_enabled: bool,
}

impl DosBoxIntegration {
    const RESET_INDEX: u32 = 0xAA55_BB66;
    const RESET_DATA: u32 = 0x0D05_B0C5;
    const REG_IDENTIFY: u32 = 0x0000_0000;
    const IDENTIFICATION: u32 = 0xD05B_0740;
    const REG_MOUSE_STATUS: u32 = 0x0043_4D54;
    const REG_MOUSE_CURSOR_NORMALIZED: u32 = 0x0043_4D56;

    pub(super) fn new() -> Self {
        Self {
            index: Self::RESET_INDEX,
            data: Self::RESET_DATA,
            index_position: 0,
            data_position: 0,
            mouse_x: 0x8000,
            mouse_y: 0x8000,
            mouse_notify_enabled: false,
        }
    }

    pub(super) fn read8(&mut self, port: u16) -> u8 {
        match port {
            0x28 => Self::read_byte(self.index, &mut self.index_position),
            0x29 => {
                if self.data_position == 0 {
                    self.load_register();
                }
                Self::read_byte(self.data, &mut self.data_position)
            }
            0x2A => {
                // Device status
                (self.index_position << 6) | (self.data_position << 4)
            }
            _ => 0xFF,
        }
    }

    pub(super) fn write8(&mut self, port: u16, value: u8) {
        match port {
            0x28 => Self::write_byte(&mut self.index, &mut self.index_position, value),
            0x29 => {
                Self::write_byte(&mut self.data, &mut self.data_position, value);
                if self.data_position == 0 {
                    self.store_register();
                }
            }
            0x2A => self.command(value),
            _ => (),
        }
    }

    pub(super) fn read16(&mut self, port: u16) -> u16 {
        u16::from_le_bytes([self.read8(port), self.read8(port)])
    }

    pub(super) fn write16(&mut self, port: u16, value: u16) {
        let value = value.to_le_bytes();
        self.write8(port, value[0]);
        self.write8(port, value[1]);
    }

    /// Returns true if the guest should be notified
    pub(super) fn set_mouse_position(&mut self, x: u16, y: u16) -> bool {
        let changed = self.mouse_x != x || self.mouse_y != y;
        self.mouse_x = x;
        self.mouse_y = y;
        changed && self.mouse_notify_enabled
    }

    pub(super) fn mouse_notify_enabled(&self) -> bool {
        self.mouse_notify_enabled
    }

    fn command(&mut self, value: u8) {
        match value {
            0x00 => {
                self.index_position = 0;
                self.data_position = 0;
            }
            0xFF => {
                *self = Self::new();
            }
            _ => (),
        }
    }

    fn read_byte(value: u32, position: &mut u8) -> u8 {
        let byte = value.to_le_bytes()[*position as usize];
        *position = (*position + 1) & 3;
        byte
    }

    fn write_byte(value: &mut u32, position: &mut u8, write_byte: u8) {
        let mut dest = value.to_le_bytes();
        dest[*position as usize] = write_byte;
        *value = u32::from_le_bytes(dest);
        *position = (*position + 1) & 3;
    }

    fn load_register(&mut self) {
        match self.index {
            Self::REG_IDENTIFY => self.data = Self::IDENTIFICATION,
            Self::REG_MOUSE_STATUS => self.data = 0, // Absolute positioning
            Self::REG_MOUSE_CURSOR_NORMALIZED => {
                self.data = self.mouse_x as u32 | ((self.mouse_y as u32) << 16);
            }
            _ => (),
        }
    }

    fn store_register(&mut self) {
        match self.index {
            Self::REG_MOUSE_CURSOR_NORMALIZED => {
                self.mouse_notify_enabled = self.data & 1 != 0;
            }
            _ => (),
        }
    }
}
