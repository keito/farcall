use std::sync::Arc;

use super::{Memory, MemoryError, PhysAddr};

// 2048 x 8 KiB regions = 16 MiB
const REGION_COUNT: usize = 2048;
const REGION_SIZE: usize = 8 * 1024;

pub(crate) struct PhysicalMemory {
    /// Stores the span of the high end of (i.e., ~extended) RAM for quick access
    high_ram_start: usize,
    high_ram_length: usize,
    /// Stores the end of the low part of (i.e., ~conventional) RAM for quick access
    low_ram_end: usize,
    ram: Vec<u8>,
    regions: Box<[Region; REGION_COUNT]>,
    roms: Vec<Rom>,
}

struct Rom {
    bytes: Arc<[u8]>,
    base_addresses: Vec<PhysAddr>,
}

/// Stores the type of region of memory
#[allow(dead_code)]
#[derive(PartialEq, Eq)]
enum Region {
    Ram,
    Rom { bytes: Arc<[u8]>, base: usize },
    Device,
    Mixed,
    Unmapped,
}

impl PhysicalMemory {
    pub(crate) fn new(ram_size: usize) -> Self {
        let mut instance = Self {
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

impl Memory for PhysicalMemory {
    #[inline(always)]
    fn read_byte(&self, address: PhysAddr) -> Result<u8, MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.low_ram_end
            || address_us.wrapping_sub(self.high_ram_start) < self.high_ram_length
        {
            return self.ram.read_byte(address);
        }

        let region = &self.regions[address_us / REGION_SIZE];
        let byte = match region {
            Region::Ram | Region::Unmapped => None,
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .and_then(|offset| bytes.get(offset))
                .copied(),
            Region::Mixed => self.rom_byte(address),
            Region::Device => unimplemented!(),
        };
        byte.map(Ok).unwrap_or_else(|| self.ram.read_byte(address))
    }

    #[inline(always)]
    fn validate_write(&self, address: PhysAddr) -> Result<(), MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.low_ram_end
            || address_us.wrapping_sub(self.high_ram_start) < self.high_ram_length
        {
            return self.ram.validate_write(address);
        }

        let region = &self.regions[address_us / REGION_SIZE];
        let is_rom = match region {
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .is_some_and(|offset| offset < bytes.len()),
            Region::Mixed => self.rom_byte(address).is_some(),
            Region::Ram | Region::Unmapped => false,
            Region::Device => unimplemented!(),
        };

        if is_rom {
            Ok(())
        } else {
            self.ram.validate_write(address)
        }
    }

    #[inline(always)]
    fn write_byte(&mut self, address: PhysAddr, value: u8) -> Result<(), MemoryError> {
        let address_us = address.as_usize();

        // Performance shortcut for low part of RAM
        if address_us < self.low_ram_end
            || address_us.wrapping_sub(self.high_ram_start) < self.high_ram_length
        {
            return self.ram.write_byte(address, value);
        }

        let region = &self.regions[address_us / REGION_SIZE];
        let is_rom = match region {
            Region::Rom { bytes, base } => address_us
                .checked_sub(*base)
                .is_some_and(|offset| offset < bytes.len()),
            Region::Mixed => self.rom_byte(address).is_some(),
            Region::Ram | Region::Unmapped => false,
            Region::Device => unimplemented!(),
        };

        if is_rom {
            Ok(())
        } else {
            self.ram.write_byte(address, value)
        }
    }
}
