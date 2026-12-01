use thiserror::Error;

use crate::{
    cpu::MemoryAccess,
    memory::{MemoryError, PhysAddr, read_buffer},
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
    #[error("LDT not implemented for selector: {0:#06X}")]
    LdtNotImplemented(u16),
    #[error("Outside GDT limit for selector: {0:#06X}")]
    OutsideGdtLimit(u16),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

#[derive(Debug, Error)]
pub(crate) enum SegmentLoadError {
    #[error(transparent)]
    DescriptorLookup(#[from] DescriptorLookupError),
    #[error("General Protection Fault for selector {selector:#06X}")]
    GeneralProtection { selector: u16 },
    #[error("Segment not present: {selector:#06X}")]
    SegmentNotPresent { selector: u16 },
    #[error("Stack Segment Fault: {selector:#06X}")]
    StackSegmentFault { selector: u16 },
}

impl Cpu {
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
            return Err(DescriptorLookupError::LdtNotImplemented(selector));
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

    fn validate_ds_es_load(
        &self,
        memory: &[u8],
        selector: u16,
        cpl: u8,
    ) -> Result<Option<SegmentDescriptor>, SegmentLoadError> {
        let Some(descriptor) = self.lookup_gdt_descriptor(memory, selector)? else {
            return Ok(None);
        };

        // Reject descriptors that are neither data nor readable code
        if !descriptor.is_data() && !descriptor.is_readable_code() {
            return Err(SegmentLoadError::GeneralProtection { selector });
        }

        if !descriptor.is_conforming_code() {
            // Data or non-conforming code
            // DPL must be at least both CPL and the selector's RPL
            let rpl = (selector & 0x3) as u8;
            let dpl = descriptor.dpl();
            if dpl < cpl || dpl < rpl {
                return Err(SegmentLoadError::GeneralProtection { selector });
            }
        }

        if !descriptor.is_present() {
            return Err(SegmentLoadError::SegmentNotPresent { selector });
        }

        Ok(Some(descriptor))
    }

    fn validate_ss_load(
        &self,
        memory: &[u8],
        selector: u16,
        cpl: u8,
    ) -> Result<SegmentDescriptor, SegmentLoadError> {
        let Some(descriptor) = self.lookup_gdt_descriptor(memory, selector)? else {
            return Err(SegmentLoadError::GeneralProtection { selector });
        };

        // Selector's RPL must equal CPL
        let rpl = (selector & 0x3) as u8;
        if rpl != cpl {
            return Err(SegmentLoadError::GeneralProtection { selector });
        }

        // Descriptor must be writable data
        if !descriptor.is_writable_data() {
            return Err(SegmentLoadError::GeneralProtection { selector });
        }

        // Descriptor's DPL must equal CPL
        if descriptor.dpl() != cpl {
            return Err(SegmentLoadError::GeneralProtection { selector });
        }

        // Descriptor must be present; otherwise, stack-segment fault, vector 12
        if !descriptor.is_present() {
            return Err(SegmentLoadError::StackSegmentFault { selector });
        }

        Ok(descriptor)
    }
}

#[cfg(test)]
mod tests;
