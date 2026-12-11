use std::{range::Range, sync::Arc};

use crate::machine::VgaVideo;

use super::{Memory, MemoryError, PhysAddr};

// 2048 x 8 KiB regions = 16 MiB
const REGION_COUNT: usize = 2048;
const REGION_SIZE: usize = 8 * 1024;

pub(crate) struct PhysicalMemory {
    device_ranges: Vec<DeviceMapping>,
    /// Stores the span of the high end of (i.e., ~extended) RAM for quick access
    high_ram_start: usize,
    high_ram_length: usize,
    /// Stores the end of the low part of (i.e., ~conventional) RAM for quick access
    low_ram_end: usize,
    ram: Vec<u8>,
    regions: Box<[Region; REGION_COUNT]>,
    roms: Vec<Rom>,
}

struct DeviceMapping {
    range: Range<usize>,
    device: DeviceId,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum DeviceId {
    Vga,
}

struct Rom {
    bytes: Arc<[u8]>,
    base_addresses: Vec<PhysAddr>,
}

/// Stores the type of region of memory
#[derive(PartialEq, Eq)]
enum Region {
    Ram,
    Rom { bytes: Arc<[u8]>, base: usize },
    Device(DeviceId),
    Mixed,
    Unmapped,
}

impl PhysicalMemory {
    pub(crate) fn new(ram_size: usize) -> Self {
        let mut instance = Self {
            device_ranges: Vec::new(),
            high_ram_start: 0,
            high_ram_length: 0,
            low_ram_end: 0,
            ram: vec![0; ram_size],
            // Start off with RAM mapped, rest unmapped
            regions: Box::new(std::array::from_fn(|i| {
                if i * REGION_SIZE < ram_size {
                    Region::Ram
                } else {
                    Region::Unmapped
                }
            })),
            roms: Vec::new(),
        };
        instance.calc_ram_shortcuts();
        instance
    }

    fn calc_ram_shortcuts(&mut self) {
        // Calculate low ram
        let mut first_non_ram_region = None;
        for (i, region) in self.regions.iter().enumerate() {
            if *region != Region::Ram {
                first_non_ram_region = Some(i);
                break;
            }
        }
        self.low_ram_end = match first_non_ram_region {
            Some(i) => (i * REGION_SIZE).min(self.ram.len()),
            None => self.ram.len(),
        };

        // Calculate high ram
        self.high_ram_start = 0;
        self.high_ram_length = 0;

        let Some(first_non_ram_region) = first_non_ram_region else {
            return;
        };

        let mut run_start_addr = 0;
        for (i, region) in self.regions.iter().enumerate().skip(first_non_ram_region) {
            if *region != Region::Ram {
                run_start_addr = (i + 1) * REGION_SIZE;
            } else {
                let end = ((i + 1) * REGION_SIZE).min(self.ram.len());
                let length = end - run_start_addr;
                if length > self.high_ram_length {
                    self.high_ram_start = run_start_addr;
                    self.high_ram_length = length;
                }
            }
        }
    }

    pub(crate) fn ram(&self) -> &[u8] {
        &self.ram
    }

    pub(crate) fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    pub(crate) fn install_rom(&mut self, bytes: Vec<u8>, base_addresses: Vec<PhysAddr>) {
        self.roms.push(Rom {
            bytes: Arc::from(bytes),
            base_addresses,
        });
        self.rebuild_region_map();
    }

    pub(crate) fn add_device(&mut self, device: DeviceId, range: impl Into<Range<usize>>) {
        self.device_ranges.push(DeviceMapping {
            range: range.into(),
            device,
        });
        self.rebuild_region_map();
    }

    pub(crate) fn device_at(&self, address: PhysAddr) -> Option<DeviceId> {
        let phys_address = address.as_usize();
        for device_range in &self.device_ranges {
            let base = device_range.range.start;
            let limit = device_range.range.end;
            if base <= phys_address && phys_address < limit {
                return Some(device_range.device);
            }
        }
        None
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

    /// Finds the region type for the given span of memory ([start, end))
    fn region_for(&self, start: usize, end: usize) -> Region {
        let mut candidate = None;
        for rom in &self.roms {
            // Ignore empty ROMs
            if rom.bytes.len() == 0 {
                continue;
            }
            for base in &rom.base_addresses {
                let base = base.as_usize();
                let limit = base.saturating_add(rom.bytes.len());
                if end > base && start < limit {
                    if candidate.is_some() {
                        // We already found a ROM overlap earlier
                        return Region::Mixed;
                    }
                    candidate = Some(Region::Rom {
                        bytes: rom.bytes.clone(),
                        base,
                    });
                }
            }
        }

        for device_range in &self.device_ranges {
            // Ignore empty device ranges
            if device_range.range.is_empty() {
                continue;
            }
            let base = device_range.range.start;
            let limit = device_range.range.end;
            if base <= start && end <= limit {
                // Complete intersection
                if candidate.is_some() {
                    return Region::Mixed;
                }
                candidate = Some(Region::Device(device_range.device));
            } else if end > base && start < limit {
                // Partial intersection
                return Region::Mixed;
            }
        }

        if let Some(candidate) = candidate {
            candidate
        } else {
            if start < self.ram.len() {
                Region::Ram
            } else {
                Region::Unmapped
            }
        }
    }

    fn rebuild_region_map(&mut self) {
        self.regions = Box::new(std::array::from_fn(|i| {
            self.region_for(i * REGION_SIZE, (i + 1) * REGION_SIZE)
        }));
        self.calc_ram_shortcuts();
    }
}

pub(crate) struct MemoryBus<'a> {
    memory: &'a mut PhysicalMemory,
    vga_video: Option<&'a mut VgaVideo>,
}

impl<'a> MemoryBus<'a> {
    pub(crate) fn new(memory: &'a mut PhysicalMemory, vga_video: Option<&'a mut VgaVideo>) -> Self {
        Self { memory, vga_video }
    }

    fn read_device(&mut self, device: DeviceId, address: usize) -> u8 {
        match device {
            DeviceId::Vga => match self.vga_video.as_deref_mut() {
                None => 0xFF,
                Some(vga) => vga.read_memory(address),
            },
        }
    }

    fn write_device(&mut self, device: DeviceId, address: usize, value: u8) {
        match device {
            DeviceId::Vga => {
                if let Some(vga) = self.vga_video.as_deref_mut() {
                    vga.write_memory(address, value);
                }
            }
        }
    }
}

impl<'a> Memory for MemoryBus<'a> {
    #[inline(always)]
    fn read_byte(&mut self, address: PhysAddr) -> Result<u8, MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.memory.low_ram_end
            || address_us.wrapping_sub(self.memory.high_ram_start) < self.memory.high_ram_length
        {
            return self.memory.ram.read_byte(address);
        }

        let region = &self.memory.regions[address_us / REGION_SIZE];
        let byte = match region {
            Region::Ram | Region::Unmapped => None,
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .and_then(|offset| bytes.get(offset))
                .copied(),
            Region::Mixed => {
                if let Some(device) = self.memory.device_at(address) {
                    Some(self.read_device(device, address_us))
                } else {
                    self.memory.rom_byte(address)
                }
            }
            Region::Device(device_id) => Some(self.read_device(*device_id, address_us)),
        };
        byte.map(Ok)
            .unwrap_or_else(|| self.memory.ram.read_byte(address))
    }

    #[inline(always)]
    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.memory.low_ram_end
            || address_us.wrapping_sub(self.memory.high_ram_start) < self.memory.high_ram_length
        {
            return self.memory.ram.validate_write(address);
        }

        let region = &self.memory.regions[address_us / REGION_SIZE];
        let is_mapped = match region {
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .is_some_and(|offset| offset < bytes.len()),
            Region::Mixed => {
                self.memory.device_at(address).is_some() || self.memory.rom_byte(address).is_some()
            }
            Region::Ram | Region::Unmapped => false,
            Region::Device(_) => true,
        };

        if is_mapped {
            Ok(())
        } else {
            self.memory.ram.validate_write(address)
        }
    }

    #[inline(always)]
    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.memory.low_ram_end
            || address_us.wrapping_sub(self.memory.high_ram_start) < self.memory.high_ram_length
        {
            return self.memory.ram.write_byte(address, value);
        }

        let region = &self.memory.regions[address_us / REGION_SIZE];
        let is_rom = match region {
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .is_some_and(|offset| offset < bytes.len()),
            Region::Mixed => {
                if let Some(device) = self.memory.device_at(address) {
                    self.write_device(device, address_us, value);
                    return Ok(());
                } else {
                    self.memory.rom_byte(address).is_some()
                }
            }
            Region::Ram | Region::Unmapped => false,
            Region::Device(device_id) => {
                self.write_device(*device_id, address_us, value);
                return Ok(());
            }
        };

        if is_rom {
            Ok(())
        } else {
            self.memory.ram.write_byte(address, value)
        }
    }
}
