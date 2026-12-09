use thiserror::Error;

#[cfg(test)]
mod tests;

#[derive(Error, Debug)]
pub(crate) enum MemoryError {
    #[error("Out of bounds memory access: {0}")]
    OutOfBoundsAccess(String),
}

#[derive(Copy, Clone)]
pub(crate) struct PhysAddr {
    value: u32,
    mask: u32,
}

#[derive(Copy, Clone)]
pub(crate) struct RealModeAddr {
    pub(crate) segment: u16,
    pub(crate) offset: u16,
}

impl PhysAddr {
    pub(crate) fn as_usize(&self) -> usize {
        self.value as usize
    }

    pub(crate) fn wrapping_add(&self, rhs: u16) -> Self {
        Self {
            value: (self.value + (rhs as u32)) & self.mask,
            mask: self.mask,
        }
    }

    pub(crate) fn from_20bit(value: u32) -> Self {
        Self {
            value: value & 0xFFFFF,
            mask: 0xFFFFF,
        }
    }

    pub(crate) fn from_24bit(value: u32) -> Self {
        Self {
            value: value & 0xFFFFFF,
            mask: 0xFFFFFF,
        }
    }
}

impl std::fmt::UpperHex for PhysAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::UpperHex::fmt(&self.as_usize(), f)
    }
}

impl RealModeAddr {
    pub(crate) fn new(segment: u16, offset: u16) -> Self {
        Self { segment, offset }
    }

    pub(crate) fn wrapping_add(&self, rhs: u16) -> Self {
        Self {
            segment: self.segment,
            offset: self.offset.wrapping_add(rhs),
        }
    }

    pub(crate) fn to_physical_20bit(&self) -> PhysAddr {
        PhysAddr::from_20bit(((self.segment as u32) << 4) + self.offset as u32)
    }
}

impl std::fmt::UpperHex for RealModeAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04X}:{:04X}", self.segment, self.offset)
    }
}

pub(crate) fn write_byte(
    memory: &mut [u8],
    address: PhysAddr,
    value: u8,
) -> Result<(), MemoryError> {
    let Some(mem_mut) = memory.get_mut(address.as_usize()) else {
        return Err(MemoryError::OutOfBoundsAccess(format!("{:#X}", address)));
    };
    *mem_mut = value;
    Ok(())
}

pub(crate) fn read_byte(memory: &[u8], address: PhysAddr) -> Result<u8, MemoryError> {
    let Some(data) = memory.get(address.as_usize()) else {
        return Err(MemoryError::OutOfBoundsAccess(format!("{:#X}", address)));
    };
    Ok(*data)
}

pub(crate) fn read_buffer<M: Memory + ?Sized>(
    memory: &M,
    address: PhysAddr,
    length: usize,
) -> Result<Vec<u8>, MemoryError> {
    let mut cur_byte = address;
    let mut bytes = Vec::<u8>::with_capacity(length);
    while bytes.len() < length {
        let byte = memory.read_byte(cur_byte)?;
        bytes.push(byte);
        cur_byte = cur_byte.wrapping_add(1);
    }
    Ok(bytes)
}

pub(crate) struct ValidatedBuffer<'a, M: Memory + ?Sized> {
    memory: &'a mut M,
    address: PhysAddr,
    max_bytes: usize,
}

pub(crate) fn validate_buffer<'a, M: Memory + ?Sized>(
    memory: &'a mut M,
    address: PhysAddr,
    num_bytes: usize,
) -> Result<ValidatedBuffer<'a, M>, MemoryError> {
    let mut cur_byte = address;
    // Validate every destination address
    for _ in 0..num_bytes {
        memory.validate_write(cur_byte)?;
        cur_byte = cur_byte.wrapping_add(1);
    }
    Ok(ValidatedBuffer {
        memory,
        address,
        max_bytes: num_bytes,
    })
}

pub(crate) fn write_buffer<M: Memory + ?Sized>(
    destination: ValidatedBuffer<'_, M>,
    bytes: &[u8],
) -> Result<(), MemoryError> {
    let bytes_len = bytes.len();
    if bytes_len > destination.max_bytes {
        let max_bytes = destination.max_bytes;
        return Err(MemoryError::OutOfBoundsAccess(format!(
            "Buffer is too large for memory: {bytes_len:?} > {max_bytes:?}",
        )));
    }

    // Actually perform the writes
    let mut cur_byte = destination.address;
    for i in 0..bytes.len() {
        destination.memory.write_byte(cur_byte, bytes[i])?;
        cur_byte = cur_byte.wrapping_add(1);
    }

    Ok(())
}

pub(crate) struct PhysicalMemory {
    memory: Vec<u8>,
    roms: Vec<Rom>,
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

struct Rom {
    bytes: Vec<u8>,
    base_addresses: Vec<PhysAddr>,
}

pub(crate) struct MemoryView<'a> {
    a20_enabled: bool,
    memory: &'a mut PhysicalMemory,
}

pub(crate) trait Memory {
    fn read_byte(&self, address: PhysAddr) -> Result<u8, MemoryError>;
    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError>;
    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError>;
}

impl<'a> MemoryView<'a> {
    pub(crate) fn new(memory: &'a mut PhysicalMemory, a20_enabled: bool) -> Self {
        Self {
            memory,
            a20_enabled,
        }
    }

    fn adjusted_address(&self, address: PhysAddr) -> PhysAddr {
        if self.a20_enabled {
            address
        } else {
            PhysAddr {
                value: address.as_usize() as u32 & !0x100000,
                mask: address.mask,
            }
        }
    }
}

impl<'a> Memory for MemoryView<'a> {
    fn read_byte(&self, address: PhysAddr) -> Result<u8, MemoryError> {
        self.memory.read_byte(self.adjusted_address(address))
    }

    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError> {
        self.memory.validate_write(self.adjusted_address(address))
    }

    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError> {
        self.memory
            .write_byte(self.adjusted_address(address), value)
    }
}

impl Memory for [u8] {
    fn read_byte(&self, address: PhysAddr) -> Result<u8, MemoryError> {
        read_byte(self, address)
    }

    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError> {
        if address.as_usize() >= self.len() {
            return Err(MemoryError::OutOfBoundsAccess(format!(
                "Address {:#x}",
                address.as_usize()
            )));
        }
        Ok(())
    }

    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError> {
        write_byte(self, address, value)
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
