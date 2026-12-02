use crate::{
    cpu::{CpuError, CpuFault, MemoryAccess, SegmentState},
    memory::{PhysAddr, read_buffer, read_byte, write_byte},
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

impl Cpu {
    pub(crate) fn lookup_segment_descriptor(
        &self,
        memory: &[u8],
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, CpuError> {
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

        Ok(Some(SegmentDescriptor::decode(bytes)))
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

    pub(crate) fn protected_mode_iret(&mut self, memory: &mut [u8]) -> Result<(), CpuError> {
        // TODO: This is for NT=0 only. Implement NT=1 as well

        // Stack Limit checks
        self.validate_stack_span(self.sp, 4)?;

        // Read candidate IP and CS from the current stack without changing SP
        let ip = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp)?;
        let cs = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 2)?;

        // Check return CS's RPL. IRET rejects RPL < CPL
        let rpl = (cs & 0x03) as u8;
        if rpl < self.cpl {
            return Err(CpuFault::GeneralProtection(cs & 0xFFFC).into());
        }

        if rpl == self.cpl {
            // Top 6 bytes on stack must be within limits
            self.validate_stack_span(self.sp, 6)?;

            let descriptor = self.validate_iret_cs_load(memory, cs, self.cpl)?;
            if ip > descriptor.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            let flags =
                self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 4)?;

            self.mark_descriptor_accessed(memory, cs)?;
            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState::from_descriptor(cs, descriptor),
            );
            self.ip = ip;

            // Normalize and apply permission checks on flags
            self.flags = self.apply_flags_permissions(self.normalize_flags(flags));

            self.sp = self.sp.wrapping_add(6);
        } else {
            // RPL > CPL
            self.validate_stack_span(self.sp, 10)?;
            let sp = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 6)?;
            let ss = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 8)?;
            let cs_descriptor = self.validate_iret_cs_load(memory, cs, rpl)?;
            let ss_descriptor = self.validate_ss_load(memory, ss, rpl)?;

            if ip > cs_descriptor.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            self.mark_descriptor_accessed(memory, cs)?;
            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState::from_descriptor(cs, cs_descriptor),
            );
            self.ip = ip;

            let flags =
                self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 4)?;
            self.flags = self.apply_flags_permissions(self.normalize_flags(flags));

            self.mark_descriptor_accessed(memory, ss)?;
            self.set_segment_state(
                SegmentReg::Ss,
                SegmentState::from_descriptor(ss, ss_descriptor),
            );
            self.sp = sp;

            self.cpl = rpl;

            if !self.is_register_valid_for_rpl(&self.es, rpl) {
                self.es = SegmentState::from_null_segment(0);
            }
            if !self.is_register_valid_for_rpl(&self.ds, rpl) {
                self.ds = SegmentState::from_null_segment(0);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests;
