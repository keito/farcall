use thiserror::Error;

use crate::{
    cpu::{CpuError, CpuFault, MemoryAccess},
    memory::{MemoryError, PhysAddr, read_buffer},
    registers::SegmentReg,
};

use super::Cpu;

pub(crate) struct SegmentDescriptor {
    pub(crate) base: u32, // 24-bit physical address
    pub(crate) limit: u16,
    pub(crate) access: u8,
}

impl SegmentDescriptor {
    pub fn decode(bytes: [u8; 8]) -> SegmentDescriptor {
        SegmentDescriptor {
            base: u32::from_le_bytes([bytes[2], bytes[3], bytes[4], 0]),
            limit: u16::from_le_bytes([bytes[0], bytes[1]]),
            access: bytes[5],
        }
    }

    pub(crate) fn is_code(&self) -> bool {
        (self.access & 0x18) == 0x18
    }

    pub(crate) fn is_data(&self) -> bool {
        (self.access & 0x18) == 0x10
    }

    pub(crate) fn is_readable_code(&self) -> bool {
        self.is_code() && (self.access & 0x2 != 0)
    }

    pub(crate) fn is_conforming_code(&self) -> bool {
        self.is_code() && (self.access & 0x4 != 0)
    }

    pub(crate) fn is_writable_data(&self) -> bool {
        self.is_data() && (self.access & 0x2 != 0)
    }

    pub(crate) fn is_expand_down_data(&self) -> bool {
        self.is_data() && (self.access & 0x04 != 0)
    }

    pub(super) fn can_access(&self, access: MemoryAccess) -> bool {
        match access {
            // Fetching must allow executeonly code and real mode CS access
            MemoryAccess::Fetch => true,
            MemoryAccess::Read => self.is_data() || self.is_readable_code(),
            MemoryAccess::Write => self.is_writable_data(),
        }
    }

    pub(crate) fn dpl(&self) -> u8 {
        (self.access & 0x60) >> 5
    }

    pub(crate) fn is_present(&self) -> bool {
        self.access & 0x80 != 0
    }
}

#[derive(Debug, Error)]
pub(crate) enum DescriptorLookupError {
    #[error("Outside GDT limit for selector: {0:#06X}")]
    OutsideGdtLimit(u16),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

impl Cpu {
    pub(crate) fn cpl(&self) -> u8 {
        // TODO: Upon entering protected mode, this is not always valid.
        // So we need to track a flag to check if we've set a CS after we've entered PE
        // If not, we should return 0
        (self.segment_reg(SegmentReg::Cs) & 0b11) as u8
    }

    pub(crate) fn lookup_gdt_descriptor(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, DescriptorLookupError> {
        // 0000h..0003h are null (ignore RPL = last 2 bits)
        if selector & 0xFFFC == 0 {
            return Ok(None);
        }

        // Read TI bit
        if selector & 0x0004 != 0 {
            panic!("LDT not implemented");
        }

        // Read index
        let offset = selector & 0xFFF8;
        if offset + 7 > self.gdtr.limit {
            return Err(DescriptorLookupError::OutsideGdtLimit(selector));
        }

        let address = self.gdtr.base + u32::from(offset);
        // TODO: Remove this once we stop wrapping at 20 bits in PhysAddr
        if address + 7 > 0xFFFFF {
            panic!("20-bit oops");
        }

        let source = read_buffer(memory, PhysAddr::from_u32(address), 8)?;
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&source);

        Ok(Some(SegmentDescriptor::decode(bytes)))
    }

    pub(crate) fn is_protected_mode(&self) -> bool {
        self.msw & 0b1 != 0
    }

    pub(crate) fn validate_cs_load(
        &self,
        memory: &[u8],
        selector: u16,
        cpl: u8,
        offset: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        let descriptor = match self.lookup_gdt_descriptor(memory, selector) {
            Err(DescriptorLookupError::OutsideGdtLimit(_)) => {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC))?;
            }
            Err(DescriptorLookupError::Memory(err)) => return Err(CpuError::MemoryError(err)),
            Ok(Some(descriptor)) => descriptor,
            Ok(None) => return Err(CpuFault::GeneralProtection(0))?,
        };

        if !descriptor.is_code() {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC))?;
        }

        let dpl = descriptor.dpl();
        if descriptor.is_conforming_code() {
            // DPL <= CPL
            if dpl > cpl {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC))?;
            }
        } else {
            // DPL == CPL and RPL <= CPL
            let rpl = (selector & 0x3) as u8;
            if dpl != cpl || rpl > cpl {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC))?;
            }
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC))?;
        }

        // Check Destination offset <= descriptor limit
        if offset > descriptor.limit {
            return Err(CpuFault::GeneralProtection(0))?;
        }

        Ok(descriptor)
    }
}

#[cfg(test)]
mod tests;
