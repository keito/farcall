use super::{Memory, MemoryError, PhysAddr};

pub(crate) struct PhysicalMemory {
    memory: Vec<u8>,
    roms: Vec<Rom>,
}

struct Rom {
    bytes: Vec<u8>,
    base_addresses: Vec<PhysAddr>,
}

impl PhysicalMemory {
    pub(crate) fn new(ram_size: usize) -> Self {
        Self {
            memory: vec![0; ram_size],
            roms: Vec::new(),
        }
    }

    pub(crate) fn ram(&self) -> &[u8] {
        &self.memory
    }

    pub(crate) fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.memory
    }

    pub(crate) fn install_rom(&mut self, bytes: Vec<u8>, base_addresses: Vec<PhysAddr>) {
        self.roms.push(Rom {
            bytes,
            base_addresses,
        });
    }

    fn rom_byte(&self, address: PhysAddr) -> Option<u8> {
        let phys_address = address.as_usize();
        for rom in &self.roms {
            for base_address in &rom.base_addresses {
                let Some(offset) = phys_address.checked_sub(base_address.as_usize()) else {
                    continue;
                };
                if let Some(byte) = rom.bytes.get(offset) {
                    return Some(*byte);
                }
            }
        }
        None
    }
}

impl Memory for PhysicalMemory {
    fn read_byte(&self, address: PhysAddr) -> Result<u8, MemoryError> {
        // Check if this is a read of the ROM at one of its base addresses
        if let Some(byte) = self.rom_byte(address) {
            return Ok(byte);
        }

        self.memory.read_byte(address)
    }

    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError> {
        if self.rom_byte(address).is_some() {
            return Ok(());
        }
        self.memory.validate_write(address)
    }

    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError> {
        if self.rom_byte(address).is_some() {
            return Ok(());
        }
        self.memory.write_byte(address, value)
    }
}
