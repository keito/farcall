use crate::{
    cpu::{CpuError, CpuFault, MemoryAccess, SegmentState},
    memory::{PhysAddr, read_buffer, read_byte, write_byte},
};

use super::Cpu;

pub(crate) struct SegmentDescriptor {
    pub(crate) base: u32, // 24-bit physical address
    pub(crate) limit: u16,
    pub(crate) access: u8,
}

impl SegmentDescriptor {
    pub fn decode(bytes: [u8; 8]) -> Self {
        Self {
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

pub(crate) struct CallGateDescriptor {
    pub(super) destination_offset: u16,
    pub(super) destination_selector: u16,
    pub(super) word_count: u8,
    access: u8,
}

impl CallGateDescriptor {
    pub fn decode(bytes: [u8; 8]) -> Self {
        Self {
            destination_offset: u16::from_le_bytes([bytes[0], bytes[1]]),
            destination_selector: u16::from_le_bytes([bytes[2], bytes[3]]),
            word_count: bytes[4] & 0x1F,
            access: bytes[5],
        }
    }

    pub(crate) fn dpl(&self) -> u8 {
        (self.access & 0x60) >> 5
    }

    pub(crate) fn is_present(&self) -> bool {
        self.access & 0x80 != 0
    }
}

pub(crate) struct InterruptGateDescriptor {
    pub(super) destination_offset: u16,
    pub(super) destination_selector: u16,
    access: u8,
}

impl InterruptGateDescriptor {
    pub(crate) fn decode(bytes: [u8; 8]) -> Self {
        Self {
            destination_offset: u16::from_le_bytes([bytes[0], bytes[1]]),
            destination_selector: u16::from_le_bytes([bytes[2], bytes[3]]),
            access: bytes[5],
        }
    }

    pub(crate) fn dpl(&self) -> u8 {
        (self.access & 0x60) >> 5
    }

    pub(crate) fn is_present(&self) -> bool {
        self.access & 0x80 != 0
    }

    pub(crate) fn is_task_gate(&self) -> bool {
        (self.access & 0x1F) == 0x05
    }

    pub(crate) fn is_interrupt_gate(&self) -> bool {
        (self.access & 0x1F) == 0x06
    }

    pub(crate) fn is_trap_gate(&self) -> bool {
        (self.access & 0x1F) == 0x07
    }
}

impl Cpu {
    pub(crate) fn lookup_descriptor_bytes(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<[u8; 8]>, CpuError> {
        // 0000h..0003h are null (ignore RPL = last 2 bits)
        if selector & 0xFFFC == 0 {
            return Ok(None);
        }

        // Read TI bit
        let (base, limit) = if selector & 0x0004 != 0 {
            let cache = self
                .ldtr
                .cache
                .as_ref()
                .ok_or(CpuFault::GeneralProtection(selector & 0xFFFC))?;
            (cache.base, cache.limit)
        } else {
            (self.gdtr.base, self.gdtr.limit)
        };

        // Read index
        let offset = selector & 0xFFF8;
        if offset + 7 > limit {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC))?;
        }

        let address = base + u32::from(offset);
        // TODO: Remove this once we stop wrapping at 20 bits in PhysAddr
        if address + 7 > 0xFFFFF {
            panic!("20-bit oops");
        }

        let source = read_buffer(memory, PhysAddr::from_u32(address), 8)?;
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&source);

        Ok(Some(bytes))
    }

    pub(crate) fn lookup_segment_descriptor(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, CpuError> {
        Ok(self
            .lookup_descriptor_bytes(memory, selector)?
            .map(SegmentDescriptor::decode))
    }

    pub(crate) fn is_protected_mode(&self) -> bool {
        self.msw & 0b1 != 0
    }

    pub(crate) fn validate_direct_code_segment(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Err(CpuFault::GeneralProtection(0).into());
        };

        if !descriptor.is_code() {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        let dpl = descriptor.dpl();
        if descriptor.is_conforming_code() {
            // DPL <= CPL
            if dpl > self.cpl {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
            }
        } else {
            // DPL == CPL and RPL <= CPL
            let rpl = (selector & 0x3) as u8;
            if dpl != self.cpl || rpl > self.cpl {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
            }
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC).into());
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_far_jump_target(
        &self,
        memory: &[u8],
        selector: u16,
        offset: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        let descriptor = self.validate_direct_code_segment(memory, selector)?;

        // Check Destination offset <= descriptor limit
        if offset > descriptor.limit {
            return Err(CpuFault::GeneralProtection(0).into());
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_iret_cs_load(
        &self,
        memory: &[u8],
        selector: u16,
        target_level: u8,
    ) -> Result<SegmentDescriptor, CpuError> {
        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Err(CpuFault::GeneralProtection(0).into());
        };

        if !descriptor.is_code() {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        let dpl = descriptor.dpl();
        if descriptor.is_conforming_code() {
            // DPL <= CPL
            if dpl > target_level {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
            }
        } else {
            // DPL == CPL
            if dpl != target_level {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
            }
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC).into());
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_ds_es_load(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, CpuError> {
        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Ok(None);
        };

        // Reject descriptors that are neither data nor readable code
        if !descriptor.is_data() && !descriptor.is_readable_code() {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        if !descriptor.is_conforming_code() {
            // Data or non-conforming code
            // DPL must be at least both CPL and the selector's RPL
            let rpl = (selector & 0x3) as u8;
            let dpl = descriptor.dpl();
            if dpl < self.cpl || dpl < rpl {
                return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
            }
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC))?;
        }

        Ok(Some(descriptor))
    }

    pub(crate) fn validate_ss_load(
        &self,
        memory: &[u8],
        selector: u16,
        target_level: u8,
    ) -> Result<SegmentDescriptor, CpuError> {
        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        };

        // Selector's RPL must equal CPL
        let rpl = (selector & 0x3) as u8;
        if rpl != target_level {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        // Descriptor must be writable data
        if !descriptor.is_writable_data() {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        // Descriptor's DPL must equal the target level
        if descriptor.dpl() != target_level {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        // Descriptor must be present; otherwise, stack-segment fault
        if !descriptor.is_present() {
            return Err(CpuFault::StackSegment(selector & 0xFFFC).into());
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_ss_load_for_tss(
        &self,
        memory: &[u8],
        selector: u16,
        target_level: u8,
    ) -> Result<SegmentDescriptor, CpuError> {
        // Reject null selectors
        if selector <= 0x3 {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        let Some(descriptor) = self
            .lookup_segment_descriptor(memory, selector)
            .map_err(|err| match err {
                CpuError::Fault(CpuFault::GeneralProtection(_)) => {
                    CpuFault::InvalidTSS(selector & 0xFFFC).into()
                }
                err => err,
            })?
        else {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        };

        // Selector's RPL must equal the target level
        let rpl = (selector & 0x3) as u8;
        if rpl != target_level {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        // Descriptor's DPL must equal the target level
        if descriptor.dpl() != target_level {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        // Descriptor must be writable data
        if !descriptor.is_writable_data() {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        // Descriptor must be present; otherwise, stack-segment fault
        if !descriptor.is_present() {
            return Err(CpuFault::StackSegment(selector & 0xFFFC).into());
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_ldt_load(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, CpuError> {
        if (selector & 0x4) != 0 {
            // Reject TI = 1
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Ok(None);
        };

        // Require an LDT system descriptor
        if descriptor.access & 0x1F != 0x02 {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC))?;
        }

        Ok(Some(descriptor))
    }

    pub(crate) fn validate_tss_return(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        if selector & 0x4 != 0 {
            // TI = 1
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        let Some(descriptor) = self
            .lookup_segment_descriptor(memory, selector)
            .map_err(|err| match err {
                CpuError::Fault(CpuFault::GeneralProtection(code)) => {
                    CpuFault::InvalidTSS(code).into()
                }
                _ => err,
            })?
        else {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        };

        // Require a busy TSS
        if descriptor.access & 0x1F != 0x03 {
            return Err(CpuFault::InvalidTSS(selector & 0xFFFC).into());
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC))?;
        }

        Ok(descriptor)
    }

    pub(crate) fn validate_tss_load(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        if (selector & 0x4) != 0 {
            // Reject TI = 1
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        let Some(descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Err(CpuFault::GeneralProtection(0).into());
        };

        // Require an available TSS
        if descriptor.access & 0x1F != 0x01 {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC))?;
        }

        Ok(descriptor)
    }

    pub(crate) fn mark_descriptor_accessed(
        &self,
        memory: &mut [u8],
        selector: u16,
    ) -> Result<(), CpuError> {
        // Set accessed bit in the in-memory copy of the descriptor
        let base = if selector & 0x4 != 0 {
            self.ldtr
                .cache
                .as_ref()
                .ok_or(CpuFault::GeneralProtection(0))?
                .base
        } else {
            self.gdtr.base
        };
        let rights_byte_addr = PhysAddr::from_u32(base + (selector as u32 & 0xFFF8) + 5);
        let rights_byte = read_byte(memory, rights_byte_addr)?;
        write_byte(memory, rights_byte_addr, rights_byte | 0x01)?;
        Ok(())
    }

    pub(crate) fn mark_tss(
        &self,
        memory: &mut [u8],
        selector: u16,
        busy: bool,
    ) -> Result<(), CpuError> {
        let address = self.gdtr.base + u32::from(selector & 0xFFF8) + 5;
        let orig_byte = read_byte(memory, PhysAddr::from_u32(address))?;
        let busy = if busy {
            orig_byte | 0x02
        } else {
            orig_byte & !0x02
        };
        write_byte(memory, PhysAddr::from_u32(address), busy)?;
        Ok(())
    }

    /// Takes flags already normalized with normalize_flags and applies Protected Mode
    /// permission filtering on them based on the current CPL/IOPL.
    pub(crate) fn apply_flags_permissions(&self, flags: u16) -> u16 {
        if !self.is_protected_mode() {
            return flags;
        }
        let mut flags = flags;
        if self.cpl != 0 {
            // Replace IOPL in new flags with the old IOPL
            flags = (flags & !0x3000) | (self.flags & 0x3000);
        }
        if self.cpl > ((self.flags & 0x3000) >> 12) as u8 {
            // Preserve IF when original CPL > original IOPL
            flags = (flags & !0x200) | (self.flags & 0x200);
        }
        flags
    }

    pub(crate) fn is_register_valid_for_rpl(&self, segment: &SegmentState, rpl: u8) -> bool {
        let Some(cache) = &segment.cache else {
            return true;
        };
        !cache.is_data() && (!cache.is_code() || cache.is_conforming_code()) || cache.dpl() >= rpl
    }

    pub(crate) fn read_idt_descriptor_bytes(
        &self,
        memory: &[u8],
        vector: u8,
    ) -> Result<[u8; 8], CpuError> {
        let offset = vector as u16 * 8;
        if offset + 7 > self.idtr.limit {
            return Err(CpuFault::GeneralProtection(vector as u16 * 8 + 2).into());
        }

        let address = self.idtr.base + offset as u32;

        let source = read_buffer(memory, PhysAddr::from_u32(address), 8)?;
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&source);

        Ok(bytes)
    }

    pub(crate) fn validate_interrupt_gate(
        &self,
        memory: &[u8],
        vector: u8,
        is_software_interrupt: bool,
    ) -> Result<InterruptGateDescriptor, CpuError> {
        let err_code = vector as u16 * 8 + 2;
        let bytes = self.read_idt_descriptor_bytes(memory, vector)?;
        let descriptor = InterruptGateDescriptor::decode(bytes);

        if !descriptor.is_interrupt_gate()
            && !descriptor.is_trap_gate()
            && !descriptor.is_task_gate()
        {
            return Err(CpuFault::GeneralProtection(err_code).into());
        }

        if is_software_interrupt {
            if self.cpl > descriptor.dpl() {
                return Err(CpuFault::GeneralProtection(err_code).into());
            }
        }

        if !descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(err_code).into());
        }

        Ok(descriptor)
    }

    pub(super) fn validate_gate_code_segment(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<SegmentDescriptor, CpuError> {
        let Some(dest_descriptor) = self.lookup_segment_descriptor(memory, selector)? else {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        };

        if !dest_descriptor.is_code() || dest_descriptor.dpl() > self.cpl {
            return Err(CpuFault::GeneralProtection(selector & 0xFFFC).into());
        }

        if !dest_descriptor.is_present() {
            return Err(CpuFault::SegmentNotPresent(selector & 0xFFFC).into());
        }

        Ok(dest_descriptor)
    }

    pub(super) fn check_io_privilege(&self) -> Result<(), CpuError> {
        if self.is_protected_mode() && self.cpl > self.iopl() {
            return Err(CpuFault::GeneralProtection(0).into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
