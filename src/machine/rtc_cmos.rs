/// Emulates the MC146818
pub(crate) struct RtcCmos {
    registers: [u8; 64],
    selected_register: usize,
}

impl RtcCmos {
    pub(crate) fn new() -> Self {
        Self {
            registers: [0; 64],
            selected_register: 0,
        }
    }

    pub(crate) fn initialize(&mut self, extended_memory_kib: u16) {
        // Equipment byte: PS/2 mouse installed
        self.set_register(0x14, 0x04);

        // Set base memory size to 640 KiB
        self.set_register(0x15, 0x80);
        self.set_register(0x16, 0x02);

        let [ext_low, ext_high] = extended_memory_kib.to_le_bytes();
        // Configured extended memory
        self.set_register(0x17, ext_low);
        self.set_register(0x18, ext_high);

        // Detected extended memory
        self.set_register(0x30, ext_low);
        self.set_register(0x31, ext_high);
    }

    pub(crate) fn set_register(&mut self, register: usize, value: u8) {
        self.registers[register] = value;
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        match port {
            0x71 => self.registers[self.selected_register],
            _ => 0,
        }
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x70 => self.selected_register = (value & 0x3F) as usize,
            0x71 => self.registers[self.selected_register] = value,
            _ => {}
        }
    }
}
