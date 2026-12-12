use std::iter::zip;

use crate::{
    cpu::protected_mode::SegmentDescriptor,
    memory::{Memory, read_buffer, validate_buffer, write_buffer},
    registers::SegmentReg,
};

use super::{
    Cpu, CpuError, CpuFault, CpuModel, FarPointer, Flag, MemoryAccess, SegmentState,
    protected_mode::CallGateDescriptor,
};

#[cfg(test)]
mod tests;

impl Cpu {
    pub(super) fn jump_far(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        target: FarPointer,
    ) -> Result<(), CpuError> {
        let FarPointer { offset, segment } = target;
        if self.is_protected_mode() {
            let Some(bytes) = self.lookup_descriptor_bytes(memory, segment)? else {
                return Err(CpuFault::GeneralProtection(0).into());
            };
            let descriptor_type = bytes[5] & 0x1F;
            // Available and Busy TSS descriptors
            if descriptor_type == 0x01 || descriptor_type == 0x03 {
                let dpl = (bytes[5] & 0x60) >> 5;
                let rpl = (segment & 0x03) as u8;
                if dpl < self.cpl || dpl < rpl {
                    return Err(CpuFault::GeneralProtection(segment & 0xFFFC).into());
                }

                let tss_descriptor = self.validate_tss_load(memory, segment)?;
                self.mark_tss(memory, segment, true)?;
                self.save_current_task_state(memory, self.ip, self.flags)?;
                self.mark_tss(memory, self.tr.value, false)?;

                let tss_desc_base = tss_descriptor.base;
                let tss_desc_limit = tss_descriptor.limit;
                self.tr = SegmentState::from_descriptor(segment, tss_descriptor);

                if tss_desc_limit < 0x2B {
                    unimplemented!();
                }

                self.load_current_task_state(memory, tss_desc_base)?;

                self.set_flag(Flag::NestedTask, false);
                self.msw |= 0x0008; // Set TS
                let cs_limit = self.load_current_task_segments(memory)?;

                if self.ip > cs_limit {
                    return Err(CpuFault::GeneralProtection(0).into());
                }

                return Ok(());
            }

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

    pub(super) fn call_via_gate(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        target: FarPointer,
        gate: CallGateDescriptor,
    ) -> Result<(), CpuError> {
        // Validate the gate
        let dpl = gate.dpl();
        let rpl = (target.segment & 0x3) as u8;
        if dpl < self.cpl || dpl < rpl {
            return Err(CpuFault::GeneralProtection(target.segment & 0xFFFC).into());
        }

        if !gate.is_present() {
            return Err(CpuFault::SegmentNotPresent(target.segment & 0xFFFC).into());
        }

        let dest_descriptor = self.validate_gate_code_segment(memory, gate.destination_selector)?;

        let dpl = dest_descriptor.dpl();
        let new_cpl = if !dest_descriptor.is_conforming_code() {
            // Use destination descriptor's DPL as the new CPL
            dpl
        } else {
            self.cpl
        };

        // Obtain and validate candidate stack from the current TSS
        if new_cpl < self.cpl {
            let param_size = 2 * u16::from(gate.word_count);

            let candidate = self.tss_candidate_stack_pointer(memory, dpl)?;
            let stack_descriptor =
                self.validate_ss_load_for_tss(memory, candidate.segment, new_cpl)?;
            let frame_sp = candidate.offset.wrapping_sub(8 + param_size);
            self.validate_candidate_stack_span(frame_sp, 8 + param_size as u32, &stack_descriptor)?;

            if gate.destination_offset > dest_descriptor.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            let param_bytes = if param_size > 0 {
                self.validate_stack_span(self.sp, u32::from(param_size))?;

                // Fetch params
                let Some(ss_cache) = self.ss.cache.as_ref() else {
                    return Err(CpuFault::StackSegment(0).into());
                };
                let param_address =
                    self.physical_address(u32::from(ss_cache.base) + u32::from(self.sp));
                read_buffer(memory, param_address, param_size as usize)?
            } else {
                Vec::new()
            };

            // Create return frame
            let mut frame_bytes: Vec<u8> = Vec::with_capacity(8 + gate.word_count as usize * 2);
            frame_bytes.extend_from_slice(&self.ip.to_le_bytes());
            frame_bytes.extend_from_slice(&self.cs.value.to_le_bytes());
            frame_bytes.extend_from_slice(&param_bytes);
            frame_bytes.extend_from_slice(&self.sp.to_le_bytes());
            frame_bytes.extend_from_slice(&self.ss.value.to_le_bytes());

            let address = self.physical_address(stack_descriptor.base + u32::from(frame_sp));
            let destination = validate_buffer(memory, address, frame_bytes.len())?;
            write_buffer(destination, &frame_bytes)?;

            // Mark descriptors accessed and install values
            self.mark_descriptor_accessed(memory, gate.destination_selector)?;
            self.mark_descriptor_accessed(memory, candidate.segment)?;
            self.set_segment_state(
                SegmentReg::Ss,
                SegmentState {
                    value: candidate.segment,
                    cache: Some(stack_descriptor),
                },
            );
            self.sp = frame_sp;
            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState {
                    // Destination selector, with RPL set to new_cpl
                    value: (gate.destination_selector & 0xFFFC) | u16::from(new_cpl),
                    cache: Some(dest_descriptor),
                },
            );
            self.ip = gate.destination_offset;
            self.cpl = new_cpl;

            return Ok(());
        }

        // Same-privilege call
        let destination = FarPointer {
            segment: gate.destination_selector,
            offset: gate.destination_offset,
        };
        self.call_same_privilege(memory, destination, dest_descriptor)
    }

    pub(super) fn tss_candidate_stack_pointer(
        &self,
        memory: &mut (impl Memory + ?Sized),
        dpl: u8,
    ) -> Result<FarPointer, CpuError> {
        let Some(cache) = self.tr.cache.as_ref() else {
            return Err(CpuFault::GeneralProtection(0).into());
        };

        let offset = 2 + 4 * dpl as u16;

        // Do the 4 bytes fit within the TSS limit
        if offset + 3 > cache.limit {
            return Err(CpuFault::InvalidTSS(self.tr.value & 0xFFFC).into());
        }

        // Read the bytes
        let mut bytes = [0u8; 4];
        for (i, byte) in bytes.iter_mut().enumerate() {
            let byte_offset = offset.wrapping_add(i as u16);
            let address = self.physical_address(cache.base + u32::from(byte_offset));
            *byte = memory.read_byte(address)?;
        }

        let offset = u16::from_le_bytes([bytes[0], bytes[1]]);
        let segment = u16::from_le_bytes([bytes[2], bytes[3]]);

        Ok(FarPointer { segment, offset })
    }

    pub(super) fn call_far(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        target: FarPointer,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            // Figure out the type of descriptor of the target segment
            let Some(descriptor_bytes) = self.lookup_descriptor_bytes(memory, target.segment)?
            else {
                return Err(CpuFault::GeneralProtection(0).into());
            };

            let access = descriptor_bytes[5];
            let is_call_gate = access & 0x1F == 0x04;
            if is_call_gate {
                let call_gate = CallGateDescriptor::decode(descriptor_bytes);
                return self.call_via_gate(memory, target, call_gate);
            }

            // Is a direct code segment
            let descriptor = self.validate_direct_code_segment(memory, target.segment)?;

            self.call_same_privilege(memory, target, descriptor)?;
        } else {
            self.push_onto_stack(memory, self.segment_reg(SegmentReg::Cs))?;
            self.push_onto_stack(memory, self.ip)?;
            self.set_real_mode_segment(SegmentReg::Cs, target.segment);
            self.ip = target.offset;
        }
        Ok(())
    }

    fn call_same_privilege(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        target: FarPointer,
        descriptor: SegmentDescriptor,
    ) -> Result<(), CpuError> {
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

        Ok(())
    }

    pub(super) fn return_far(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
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

    pub(super) fn iret(&mut self, memory: &mut (impl Memory + ?Sized)) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            if self.flag(Flag::NestedTask) {
                let Some(tr_cache) = self.tr.cache.as_ref() else {
                    unimplemented!()
                };

                if tr_cache.limit < 1 {
                    unimplemented!()
                }

                let address = self.physical_address(tr_cache.base);
                let buffer = read_buffer(memory, address, 2)?;
                let return_task_selector = u16::from_le_bytes([buffer[0], buffer[1]]);

                let return_tss = self.validate_tss_return(memory, return_task_selector)?;

                // Flags with NT cleared
                self.save_current_task_state(memory, self.ip, self.flags & !0x4000)?;

                self.mark_tss(memory, self.tr.value, false)?;
                let return_tss_base = return_tss.base;
                let return_tss_limit = return_tss.limit;
                self.tr = SegmentState::from_descriptor(return_task_selector, return_tss);
                if return_tss_limit < 0x2B {
                    unimplemented!()
                }
                self.load_current_task_state(memory, return_tss_base)?;

                self.msw |= 0x0008; // Set TS
                let cs_limit = self.load_current_task_segments(memory)?;
                if self.ip > cs_limit {
                    return Err(CpuFault::GeneralProtection(0).into());
                }

                return Ok(());
            }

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

    pub(crate) fn enter_fault(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        fault: CpuFault,
        restart_ip: u16,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            match self.enter_protected_mode_interrupt(
                memory,
                fault.vector(),
                restart_ip,
                false,
                fault.error_code(),
            ) {
                Ok(()) => Ok(()),
                // Check for triple fault
                Err(CpuError::Fault(_)) if matches!(fault, CpuFault::DoubleFault) => {
                    Err(CpuError::Shutdown)
                }
                // Check for a double fault, if original fault can cause double fault
                Err(CpuError::Fault(_)) if fault.can_cause_double_fault() => {
                    self.enter_fault(memory, CpuFault::DoubleFault, restart_ip)
                }
                Err(err) => Err(err),
            }
        } else {
            self.enter_interrupt(memory, fault.vector(), restart_ip, false)
        }
    }

    /// On 286, `restart_ip` defines the IP to return to when the provided
    /// vector exceeds the IDTR limit. On 8088, the return address is always
    /// the current IP.
    pub(crate) fn enter_interrupt(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        vector: u8,
        restart_ip: u16,
        is_software_interrupt: bool,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            let result = self
                .enter_protected_mode_interrupt(
                    memory,
                    vector,
                    self.ip,
                    is_software_interrupt,
                    None,
                )
                // Faults raised during hardware interrupt delivery have
                // error codes with EXT bit set to 1
                .map_err(|err| match err {
                    err if is_software_interrupt => err,
                    CpuError::Fault(CpuFault::SegmentNotPresent(code)) => {
                        CpuFault::SegmentNotPresent(code | 0x1).into()
                    }
                    CpuError::Fault(CpuFault::GeneralProtection(code)) => {
                        CpuFault::GeneralProtection(code | 0x1).into()
                    }
                    CpuError::Fault(CpuFault::StackSegment(code)) => {
                        CpuFault::StackSegment(code | 0x1).into()
                    }
                    CpuError::Fault(CpuFault::InvalidTSS(code)) => {
                        CpuFault::InvalidTSS(code | 0x1).into()
                    }
                    err => err,
                });
            return match result {
                Err(CpuError::Fault(fault)) => self.enter_fault(memory, fault, restart_ip),
                other => other,
            };
        } else {
            self.enter_real_mode_interrupt(memory, vector, restart_ip)?;
        }
        Ok(())
    }

    pub(crate) fn enter_real_mode_interrupt(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        interrupt: u8,
        restart_ip: u16,
    ) -> Result<(), CpuError> {
        let (interrupt, return_ip) = if self.model == CpuModel::I80286 {
            // Check IDTR.limit
            let offset = u16::from(interrupt) * 4;
            // Each interrupt vector entry is 4 bytes
            let outside_table = offset + 3 > self.idtr.limit;
            if outside_table {
                (8, restart_ip)
            } else {
                (interrupt, self.ip)
            }
        } else {
            (interrupt, self.ip)
        };

        // Push the original FLAGS
        self.push_onto_stack(memory, self.flags)?;
        // Clear IF and TF
        self.set_flag(Flag::InterruptEnable, false);
        self.set_flag(Flag::Trap, false);
        // Push CS
        self.push_onto_stack(memory, self.segment_reg(SegmentReg::Cs))?;
        // Push the return IP
        self.push_onto_stack(memory, return_ip)?;

        // Load IP and CS from the interrupt vector table
        let base = if self.model == CpuModel::I80286 {
            self.idtr.base
        } else {
            0
        };
        let address = self.physical_address(base + u32::from(interrupt) * 4);
        let bytes = read_buffer(memory, address, 4)?;
        self.ip = u16::from_le_bytes([bytes[0], bytes[1]]);
        self.set_real_mode_segment(SegmentReg::Cs, u16::from_le_bytes([bytes[2], bytes[3]]));

        if self.ip == 0 && self.segment_reg(SegmentReg::Cs) == 0 && self.verbosity > 0 {
            eprintln!("Warning: INT {interrupt:02X}h vector points to 0000:0000");
        }

        self.halted = false;

        Ok(())
    }

    fn save_current_task_state(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        saved_ip: u16,
        saved_flags: u16,
    ) -> Result<(), CpuError> {
        let Some(tr_cache) = self.tr.cache.as_ref() else {
            unimplemented!();
        };
        if tr_cache.limit < 0x29 {
            unimplemented!();
        }

        // Write task's machine state
        let words = [
            saved_ip,
            saved_flags,
            self.ax,
            self.cx,
            self.dx,
            self.bx,
            self.sp,
            self.bp,
            self.si,
            self.di,
            self.es.value,
            self.cs.value,
            self.ss.value,
            self.ds.value,
        ];
        let address = self.physical_address(tr_cache.base + 0x0E);
        let destination = validate_buffer(memory, address, words.len() * 2)?;
        let frame_bytes = words
            .iter()
            .flat_map(|&w| w.to_le_bytes())
            .collect::<Vec<_>>();
        write_buffer(destination, &frame_bytes)?;
        Ok(())
    }

    fn load_current_task_state(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        tss_base: u32,
    ) -> Result<(), CpuError> {
        // Read new machine state from the incoming task
        let address = self.physical_address(tss_base + 0x0E);
        let buffer = read_buffer(memory, address, 30)?;
        self.ip = u16::from_le_bytes([buffer[0], buffer[1]]);
        self.flags = self.normalize_flags(u16::from_le_bytes([buffer[2], buffer[3]]));
        self.ax = u16::from_le_bytes([buffer[4], buffer[5]]);
        self.cx = u16::from_le_bytes([buffer[6], buffer[7]]);
        self.dx = u16::from_le_bytes([buffer[8], buffer[9]]);
        self.bx = u16::from_le_bytes([buffer[10], buffer[11]]);
        self.sp = u16::from_le_bytes([buffer[12], buffer[13]]);
        self.bp = u16::from_le_bytes([buffer[14], buffer[15]]);
        self.si = u16::from_le_bytes([buffer[16], buffer[17]]);
        self.di = u16::from_le_bytes([buffer[18], buffer[19]]);
        self.es = SegmentState::from_null_segment(u16::from_le_bytes([buffer[20], buffer[21]]));
        self.cs = SegmentState::from_null_segment(u16::from_le_bytes([buffer[22], buffer[23]]));
        self.ss = SegmentState::from_null_segment(u16::from_le_bytes([buffer[24], buffer[25]]));
        self.ds = SegmentState::from_null_segment(u16::from_le_bytes([buffer[26], buffer[27]]));
        self.ldtr = SegmentState::from_null_segment(u16::from_le_bytes([buffer[28], buffer[29]]));
        self.cpl = (self.cs.value & 0x03) as u8;
        Ok(())
    }

    fn load_current_task_segments(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
    ) -> Result<u16, CpuError> {
        // Validate and load incoming LDT descriptor
        if let Some(ldt_descriptor) =
            self.validate_ldt_load(memory, self.ldtr.value)
                .map_err(|e| match e {
                    CpuError::Fault(CpuFault::GeneralProtection(code)) => {
                        CpuFault::InvalidTSS(code).into()
                    }
                    CpuError::Fault(CpuFault::SegmentNotPresent(code)) => {
                        CpuFault::InvalidTSS(code).into()
                    }
                    _ => e,
                })?
        {
            self.ldtr = SegmentState::from_descriptor(self.ldtr.value, ldt_descriptor);
        }

        // Validate and load incoming SS
        let ss_descriptor = self.validate_ss_load_for_tss(memory, self.ss.value, self.cpl)?;
        self.mark_descriptor_accessed(memory, self.ss.value)?;
        self.ss = SegmentState::from_descriptor(self.ss.value, ss_descriptor);

        // Validate and load incoming CS
        let cs_descriptor = self
            .validate_iret_cs_load(memory, self.cs.value, self.cpl)
            .map_err(CpuError::gp_to_invalid_tss)?;
        self.mark_descriptor_accessed(memory, self.cs.value)?;
        let cs_limit = cs_descriptor.limit;
        self.cs = SegmentState::from_descriptor(self.cs.value, cs_descriptor);

        // Validate and load DS and ES
        for reg in [SegmentReg::Ds, SegmentReg::Es] {
            let reg_value = self.segment_reg(reg);
            if let Some(seg_descriptor) = self
                .validate_ds_es_load(memory, reg_value)
                .map_err(CpuError::gp_to_invalid_tss)?
            {
                self.mark_descriptor_accessed(memory, reg_value)?;
                self.set_segment_state(
                    reg,
                    SegmentState::from_descriptor(reg_value, seg_descriptor),
                );
            }
        }
        Ok(cs_limit)
    }

    pub(crate) fn enter_protected_mode_interrupt(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        vector: u8,
        return_ip: u16,
        is_software_interrupt: bool,
        error_code: Option<u16>,
    ) -> Result<(), CpuError> {
        let gate = self.validate_interrupt_gate(memory, vector, is_software_interrupt)?;

        if gate.is_task_gate() {
            // Examine selector to TSS, given in Task Gate descriptor:
            let tss = self.validate_tss_load(memory, gate.destination_selector)?;

            // SWITCH_TASKS with nesting to TSS
            self.mark_tss(memory, gate.destination_selector, true)?;

            // Save machine state
            self.save_current_task_state(memory, return_ip, self.flags)?;

            // Write back link to the current TSS
            let address = self.physical_address(tss.base);
            let destination = validate_buffer(memory, address, 2)?;
            write_buffer(destination, &self.tr.value.to_le_bytes())?;

            // Make sure new TSS is long enough
            let tss_limit = tss.limit;
            let tss_base = tss.base;
            self.tr = SegmentState::from_descriptor(gate.destination_selector, tss);
            if tss_limit < 0x2B {
                unimplemented!();
            }

            self.load_current_task_state(memory, tss_base)?;

            self.set_flag(Flag::NestedTask, true);
            self.msw |= 0x0008; // Set TS

            let cs_limit = self.load_current_task_segments(memory)?;

            if let Some(code) = error_code {
                self.push_onto_stack(memory, code)?;
            }

            if self.ip > cs_limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            self.halted = false;

            return Ok(());
        }

        let segment = self.validate_gate_code_segment(memory, gate.destination_selector)?;

        let dpl = segment.dpl();
        let new_cpl = if !segment.is_conforming_code() {
            // Use destination descriptor's DPL as the new CPL
            dpl
        } else {
            self.cpl
        };

        if new_cpl == self.cpl {
            let frame_size = 6u16 + error_code.map(|_| 2).unwrap_or(0);
            let candidate_sp = self.sp.wrapping_sub(frame_size);
            self.validate_stack_span(candidate_sp, frame_size as u32)?;

            if gate.destination_offset > segment.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            let frame_words = [
                error_code.unwrap_or(0),
                return_ip,
                self.cs.value,
                self.flags,
            ];
            let mut frame_bytes: [u8; 8] = [0; 8];
            for (word, chunk) in zip(frame_words.iter(), frame_bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&word.to_le_bytes());
            }

            let frame_bytes_slice = match error_code {
                Some(_) => &frame_bytes[..],
                None => &frame_bytes[2..],
            };

            let Some(cached_ss) = self.ss.cache.as_ref() else {
                return Err(CpuFault::StackSegment(0).into());
            };
            let address = self.physical_address(cached_ss.base + u32::from(candidate_sp));
            let destination = validate_buffer(memory, address, frame_bytes_slice.len())?;
            write_buffer(destination, frame_bytes_slice)?;

            self.mark_descriptor_accessed(memory, gate.destination_selector)?;
            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState {
                    value: (gate.destination_selector & 0xFFFC) | u16::from(self.cpl),
                    cache: Some(segment),
                },
            );
            self.ip = gate.destination_offset;
            self.sp = candidate_sp;
        } else {
            let candidate = self.tss_candidate_stack_pointer(memory, new_cpl)?;
            let stack_descriptor =
                self.validate_ss_load_for_tss(memory, candidate.segment, new_cpl)?;

            // Validate space for the interrupt frame
            let frame_size = 10u16 + error_code.map(|_| 2).unwrap_or(0);
            let candidate_sp = candidate.offset.wrapping_sub(frame_size);
            self.validate_candidate_stack_span(candidate_sp, frame_size as u32, &stack_descriptor)?;

            if gate.destination_offset > segment.limit {
                return Err(CpuFault::GeneralProtection(0).into());
            }

            let frame_words = [
                error_code.unwrap_or(0),
                return_ip,
                self.cs.value,
                self.flags,
                self.sp,
                self.ss.value,
            ];
            let mut frame_bytes: [u8; 12] = [0; 12];
            for (word, chunk) in zip(frame_words.iter(), frame_bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&word.to_le_bytes());
            }

            let frame_bytes_slice = match error_code {
                Some(_) => &frame_bytes[..],
                None => &frame_bytes[2..],
            };

            let address = self.physical_address(stack_descriptor.base + u32::from(candidate_sp));
            let destination = validate_buffer(memory, address, frame_bytes_slice.len())?;
            write_buffer(destination, frame_bytes_slice)?;

            self.mark_descriptor_accessed(memory, gate.destination_selector)?;
            self.mark_descriptor_accessed(memory, candidate.segment)?;
            self.set_segment_state(
                SegmentReg::Ss,
                SegmentState {
                    value: candidate.segment,
                    cache: Some(stack_descriptor),
                },
            );
            self.sp = candidate_sp;
            self.set_segment_state(
                SegmentReg::Cs,
                SegmentState {
                    value: (gate.destination_selector & 0xFFFC) | u16::from(new_cpl),
                    cache: Some(segment),
                },
            );
            self.ip = gate.destination_offset;
            self.cpl = new_cpl;
        }

        self.set_flag(Flag::Trap, false);
        self.set_flag(Flag::NestedTask, false);
        if gate.is_interrupt_gate() {
            self.set_flag(Flag::InterruptEnable, false);
        }
        self.halted = false;
        return Ok(());
    }
}
