use crate::registers::SegmentReg;

use super::{Cpu, CpuError, CpuFault, FarPointer, MemoryAccess, SegmentState};

impl Cpu {
    pub(super) fn jump_far(&mut self, memory: &[u8], target: FarPointer) -> Result<(), CpuError> {
        let FarPointer { offset, segment } = target;
        if self.is_protected_mode() {
            let descriptor = self.validate_far_jump_target(memory, segment, offset)?;
            // Preserve the CPL in the RPL bits (2 least significant bits)
            self.cs =
                SegmentState::from_descriptor((segment & 0xFFFC) | self.cpl as u16, descriptor);
        } else {
            self.set_real_mode_segment(SegmentReg::Cs, segment);
        }
        self.ip = offset;
        Ok(())
    }

    pub(super) fn call_far(
        &mut self,
        memory: &mut [u8],
        target: FarPointer,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            let descriptor = self.validate_direct_code_segment(memory, target.segment)?;

            // Make sure there's enough space for CS and IP to be pushed
            let new_sp = self.sp.wrapping_sub(4);
            self.validate_stack_span(new_sp, 4)?;

            if target.offset > descriptor.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            // Save caller CS:IP
            let cs = self.cs.value;
            let ip = self.ip;

            self.mark_descriptor_accessed(memory, target.segment)?;

            self.push_onto_stack(memory, cs)?;
            self.push_onto_stack(memory, ip)?;

            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState::from_descriptor(
                    (target.segment & 0xFFFC) | u16::from(self.cpl),
                    descriptor,
                ),
            );
            self.ip = target.offset;
        } else {
            self.push_onto_stack(memory, self.segment_reg(SegmentReg::Cs))?;
            self.push_onto_stack(memory, self.ip)?;
            self.set_real_mode_segment(SegmentReg::Cs, target.segment);
            self.ip = target.offset;
        }
        Ok(())
    }

    pub(super) fn return_far(
        &mut self,
        memory: &mut [u8],
        cleanup_bytes: u16,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            self.validate_stack_span(self.sp, 4)?;
            let ip: u16 = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp)?;
            let cs: u16 =
                self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 2)?;
            let return_level = (cs & 3) as u8;
            if return_level < self.cpl {
                return Err(CpuFault::GeneralProtection(cs & 0xFFFC).into());
            } else if return_level == self.cpl {
                // Same level return
                let descriptor = self.validate_iret_cs_load(memory, cs, return_level)?;

                if ip > descriptor.limit {
                    return Err(CpuFault::GeneralProtection(0).into());
                }

                self.mark_descriptor_accessed(memory, cs)?;
                self.set_segment_state(
                    SegmentReg::Cs,
                    SegmentState::from_descriptor(cs, descriptor),
                );
                self.ip = ip;
                self.sp = self.sp.wrapping_add(4).wrapping_add(cleanup_bytes);
            } else {
                // Higher level return
                let frame_bytes = 8 + u32::from(cleanup_bytes);
                self.validate_stack_span(self.sp, frame_bytes)?;

                let cs_descriptor = self.validate_iret_cs_load(memory, cs, return_level)?;

                let outer_sp: u16 = self.read_memory(
                    memory,
                    MemoryAccess::Read,
                    SegmentReg::Ss,
                    self.sp + 4 + cleanup_bytes,
                )?;
                let outer_ss = self.read_memory(
                    memory,
                    MemoryAccess::Read,
                    SegmentReg::Ss,
                    self.sp + 6 + cleanup_bytes,
                )?;

                let ss_descriptor = self.validate_ss_load(memory, outer_ss, return_level)?;

                if ip > cs_descriptor.limit {
                    return Err(CpuFault::GeneralProtection(0).into());
                }

                self.mark_descriptor_accessed(memory, cs)?;
                self.mark_descriptor_accessed(memory, outer_ss)?;
                self.set_segment_state(
                    SegmentReg::Cs,
                    SegmentState::from_descriptor(cs, cs_descriptor),
                );
                self.set_segment_state(
                    SegmentReg::Ss,
                    SegmentState::from_descriptor(outer_ss, ss_descriptor),
                );
                self.ip = ip;
                self.sp = outer_sp.wrapping_add(cleanup_bytes);
                self.cpl = return_level;

                if !self.is_register_valid_for_rpl(&self.es, return_level) {
                    self.es = SegmentState::from_null_segment(0);
                }
                if !self.is_register_valid_for_rpl(&self.ds, return_level) {
                    self.ds = SegmentState::from_null_segment(0);
                }
            }
        } else {
            let ip = self.pop_from_stack(memory)?;
            let cs = self.pop_from_stack(memory)?;
            self.ip = ip;
            self.set_real_mode_segment(SegmentReg::Cs, cs);
            self.sp = self.sp.wrapping_add(cleanup_bytes);
        }
        Ok(())
    }

    pub(super) fn iret(&mut self, memory: &mut [u8]) -> Result<(), CpuError> {
        if self.is_protected_mode() {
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
                let sp =
                    self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 6)?;
                let ss =
                    self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp + 8)?;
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
        } else {
            self.ip = self.pop_from_stack(memory)?;
            let value = self.pop_from_stack(memory)?;
            self.set_real_mode_segment(SegmentReg::Cs, value);
            let flags = self.pop_from_stack(memory)?;
            self.flags = self.normalize_flags(flags);
        }

        Ok(())
    }
}
