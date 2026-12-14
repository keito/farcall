use crate::{
    cpu::{
        CpuFault, DescriptorTableRegister, MemoryAccess, SegmentState,
        protected_mode::SegmentDescriptor,
    },
    memory::{Memory, PhysAddr, read_buffer, validate_buffer, write_buffer},
    registers::{Reg8, Reg16, SegmentReg},
};

use super::{
    Cpu, CpuError, CpuStepResult, Flag, InstructionContext, PortReadDest8, PortReadDest16, ShiftOp,
    mod_rm::RegisterOrMemoryOperand, parse_mod_rm,
};

impl Cpu {
    /// Opcode Escape
    fn execute_0fh(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        context: &InstructionContext,
    ) -> Result<CpuStepResult, CpuError> {
        let second_opcode = self.fetch_next_byte_and_advance_ip(memory)?;
        let seg_override = context.segment_override;
        match second_opcode {
            0x00 => {
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                match parsed.reg_field {
                    0 => {
                        // /0: SLDT r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("sldt {}", rm));

                        // Require PE
                        if !self.is_protected_mode() {
                            return Err(CpuFault::UndefinedOpcode.into());
                        }

                        self.write_operand(memory, &rm, self.ldtr.value)?;
                    }
                    1 => {
                        // /1: STR r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("str {}", rm));

                        // Require PE
                        if !self.is_protected_mode() {
                            return Err(CpuFault::UndefinedOpcode.into());
                        }

                        self.write_operand(memory, &rm, self.tr.value)?;
                    }
                    2 => {
                        // /2: LLDT r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("lldt {}", rm));

                        // Require PE
                        if !self.is_protected_mode() {
                            return Err(CpuFault::UndefinedOpcode.into());
                        }

                        // Require ring 0
                        if self.cpl != 0 {
                            return Err(CpuFault::GeneralProtection(0).into());
                        }

                        let selector = self.read_operand(memory, &rm)?;
                        let state =
                            if let Some(descriptor) = self.validate_ldt_load(memory, selector)? {
                                SegmentState::from_descriptor(selector, descriptor)
                            } else {
                                SegmentState::from_null_segment(selector)
                            };

                        self.ldtr = state;
                    }
                    3 => {
                        // /3: LTR r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("ltr {}", rm));

                        // Require PE
                        if !self.is_protected_mode() {
                            return Err(CpuFault::UndefinedOpcode.into());
                        }

                        // Require ring 0
                        if self.cpl != 0 {
                            return Err(CpuFault::GeneralProtection(0).into());
                        }

                        let selector = self.read_operand(memory, &rm)?;
                        let descriptor = self.validate_tss_load(memory, selector)?;

                        // Set TSS busy bit
                        self.mark_tss(memory, selector, true)?;

                        self.tr = SegmentState::from_descriptor(selector, descriptor);
                    }
                    4 | 5 => {
                        // VERR ew: Verify a Segment for Reading
                        // VERW ew: Verify a Segment for Writing
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        let (mnemonic, is_writing) = match parsed.reg_field {
                            4 => ("verr", false),
                            5 => ("verw", true),
                            _ => unreachable!(),
                        };
                        self.print_instruction(&format_args!("{mnemonic} {rm}"));

                        if !self.is_protected_mode() {
                            return Err(CpuFault::UndefinedOpcode.into());
                        }

                        let selector = self.read_operand(memory, &rm)?;
                        let Some(descriptor) =
                            self.lookup_descriptor_for_query(memory, selector)?
                        else {
                            self.set_flag(Flag::Zero, false);
                            return Ok(CpuStepResult::Continue);
                        };

                        // VERR: segment must be readable (i.e., data or readable code)
                        // VERW: segment must be writable data
                        let valid = (!is_writing
                            && (descriptor.is_data() || descriptor.is_readable_code()))
                            || (is_writing && descriptor.is_writable_data());
                        if !valid {
                            self.set_flag(Flag::Zero, false);
                            return Ok(CpuStepResult::Continue);
                        }

                        if !descriptor.is_code() || !descriptor.is_conforming_code() {
                            // If the code segment is readable and non-conforming, DPL must
                            // be >= CPL and selector RPL
                            let dpl = descriptor.dpl();
                            let rpl = (selector & 0x03) as u8;
                            if self.cpl > dpl || rpl > dpl {
                                self.set_flag(Flag::Zero, false);
                                return Ok(CpuStepResult::Continue);
                            }
                        }

                        self.set_flag(Flag::Zero, true);
                    }
                    _ => return Err(CpuError::UnsupportedOpcodeEscape(second_opcode)),
                }
            }
            0x01 => {
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                match parsed.reg_field {
                    0..=3 => {
                        // /0 SGDT - Store Global Descriptor Table Register
                        // /1 SIDT - Store Interrupt Descriptor Table Register
                        // /2 LGDT - Load Global Descriptor Table Register
                        // /3 LIDT - Load Interrupt Descriptor Table Register
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;

                        let address = match rm {
                            RegisterOrMemoryOperand::Register(_) => {
                                return Err(CpuFault::UndefinedOpcode.into());
                            }
                            RegisterOrMemoryOperand::Memory(segment, offset) => {
                                let access = match parsed.reg_field {
                                    0 | 1 => MemoryAccess::Write,
                                    2 | 3 => MemoryAccess::Read,
                                    _ => unreachable!(),
                                };
                                // TODO: Confirm with real hardware whether we need to check all 6
                                // bytes or just the first word.
                                let cache =
                                    self.resolve_segment_descriptor(access, segment, offset, 2)?;
                                self.physical_address(cache.base + offset as u32)
                            }
                        };

                        match parsed.reg_field {
                            0 | 1 => {
                                // Store register
                                let (mnemonic, table) = if parsed.reg_field == 0 {
                                    ("sgdt", &self.gdtr)
                                } else {
                                    ("sidt", &self.idtr)
                                };
                                self.print_instruction(&format_args!("{} {}", mnemonic, rm));

                                let limit = table.limit.to_le_bytes(); // first word
                                let base = table.base.to_le_bytes(); // next three bytes
                                // last byte is undefined, but is 0xFF in practice
                                let bytes = [limit[0], limit[1], base[0], base[1], base[2], 0xFF];
                                let dest = validate_buffer(memory, address, bytes.len())?;
                                write_buffer(dest, &bytes)?;
                            }
                            2 | 3 => {
                                // Load register
                                let mnemonic = if parsed.reg_field == 2 {
                                    "lgdt"
                                } else {
                                    "lidt"
                                };
                                self.print_instruction(&format_args!("{} {}", mnemonic, rm));
                                let table = if parsed.reg_field == 2 {
                                    &mut self.gdtr
                                } else {
                                    &mut self.idtr
                                };

                                let bytes = read_buffer(memory, address, 6)?;
                                table.limit = u16::from_le_bytes([bytes[0], bytes[1]]);
                                table.base =
                                    u32::from_le_bytes([bytes[2], bytes[3], bytes[4], 0x00]);
                            }
                            _ => unreachable!(),
                        }
                    }
                    4 => {
                        // SMSW r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("smsw {}", rm));

                        if matches!(&rm, RegisterOrMemoryOperand::Memory(_, 0xFFFF)) {
                            return Err(CpuFault::GeneralProtection(0).into());
                        }

                        self.write_operand(memory, &rm, self.msw)?;
                    }
                    6 => {
                        // LMSW r/m16
                        let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, seg_override)?;
                        self.print_instruction(&format_args!("lmsw {}", rm));

                        // Require ring 0
                        if self.cpl != 0 {
                            return Err(CpuFault::GeneralProtection(0).into());
                        }

                        if matches!(&rm, RegisterOrMemoryOperand::Memory(_, 0xFFFF)) {
                            return Err(CpuFault::GeneralProtection(0).into());
                        }

                        let msw_bits = self.read_operand(memory, &rm)?;
                        let bitmask = if msw_bits & 0b1 != 0 && !self.is_protected_mode() {
                            // Entering protected mode
                            0xF
                        } else {
                            // Don't overwrite PE bit once set
                            0xE
                        };

                        // Preserve upper 12 bits and PE bit
                        self.msw = (self.msw & 0xFFF1) | (msw_bits & bitmask);
                    }
                    _ => {
                        return Err(CpuError::UnsupportedRegisterField(0x01, parsed.reg_field));
                    }
                }
            }
            0x02 => {
                // LAR rw,ew - Load Access Rights Byte
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, seg_override)?;
                self.print_instruction(&format_args!("lar {}", rm));

                if !self.is_protected_mode() {
                    return Err(CpuFault::UndefinedOpcode.into());
                }

                let selector = self.read_operand(memory, &rm)?;
                let Some(descriptor) = self.lookup_descriptor_for_query(memory, selector)? else {
                    self.set_flag(Flag::Zero, false);
                    return Ok(CpuStepResult::Continue);
                };

                if !descriptor.is_conforming_code() {
                    let dpl = descriptor.dpl();
                    let rpl = (selector & 0x03) as u8;
                    if self.cpl > dpl || rpl > dpl {
                        self.set_flag(Flag::Zero, false);
                        return Ok(CpuStepResult::Continue);
                    }
                }

                let reg_value = u16::from_le_bytes([0, descriptor.access]);
                self.set_reg(reg, reg_value);

                self.set_flag(Flag::Zero, true);
            }
            0x03 => {
                // LSL rw,ew - Load Segment Limit
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, seg_override)?;
                self.print_instruction(&format_args!("lsl {}", rm));

                if !self.is_protected_mode() {
                    return Err(CpuFault::UndefinedOpcode.into());
                }

                let selector = self.read_operand(memory, &rm)?;
                let Some(descriptor) = self.lookup_descriptor_for_query(memory, selector)? else {
                    self.set_flag(Flag::Zero, false);
                    return Ok(CpuStepResult::Continue);
                };

                let desc_type = descriptor.access & 0x1F;
                if !descriptor.is_code()
                    && !descriptor.is_data()
                    && desc_type != 0x01
                    && desc_type != 0x02
                    && desc_type != 0x03
                {
                    self.set_flag(Flag::Zero, false);
                    return Ok(CpuStepResult::Continue);
                }

                if !descriptor.is_conforming_code() {
                    let dpl = descriptor.dpl();
                    let rpl = (selector & 0x03) as u8;
                    if self.cpl > dpl || rpl > dpl {
                        self.set_flag(Flag::Zero, false);
                        return Ok(CpuStepResult::Continue);
                    }
                }

                self.set_reg(reg, descriptor.limit);
                self.set_flag(Flag::Zero, true);
            }
            0x05 => {
                // LOADALL - Restore CPU state
                self.print_instruction(&format_args!("loadall"));
                if self.is_protected_mode() && self.cpl != 0 {
                    return Err(CpuFault::GeneralProtection(0).into());
                }
                let address = PhysAddr::from_20bit(0x800);
                let state = read_buffer(memory, address, 102)?;
                let word = |offset: usize| u16::from_le_bytes([state[offset], state[offset + 1]]);
                let descriptor = |offset: usize| {
                    let bytes = state[offset..offset + 6].try_into().unwrap();
                    SegmentDescriptor::decode_loadall(bytes)
                };
                let segment = |value_offset: usize, cache_offset: usize| {
                    SegmentState::from_descriptor(word(value_offset), descriptor(cache_offset))
                };
                let table = |offset: usize| {
                    let descriptor = descriptor(offset);
                    DescriptorTableRegister {
                        base: descriptor.base,
                        limit: descriptor.limit,
                    }
                };

                self.di = word(0x26);
                self.si = word(0x28);
                self.bp = word(0x2A);
                self.sp = word(0x2C);
                self.bx = word(0x2E);
                self.dx = word(0x30);
                self.cx = word(0x32);
                self.ax = word(0x34);

                self.es = segment(0x24, 0x36);
                self.cs = segment(0x22, 0x3C);
                self.ldtr = segment(0x1C, 0x54);
                self.tr = segment(0x16, 0x60);
                self.gdtr = table(0x4E);
                self.idtr = table(0x5A);
                self.ss = segment(0x20, 0x42);
                self.ds = segment(0x1E, 0x48);

                // Read MSW, while preserving PE bit
                self.msw = (self.msw & 0xFFF1) | (word(0x06) & 0x000F);

                self.flags = self.normalize_flags(word(0x18));
                self.ip = word(0x1A);
                // CPL in protected mode is derived from SS and CS's DPL
                self.cpl = if self.is_protected_mode() {
                    self.ss.cache.as_ref().unwrap().dpl()
                } else {
                    0
                };
            }
            0x06 => {
                // CLTS - Clear Task Switched
                self.print_instruction(&format_args!("clts"));
                self.msw &= !0x0008; // Clear bit 3
            }
            0xFF => return Err(CpuFault::UndefinedOpcode.into()),
            _ => return Err(CpuError::UnsupportedOpcodeEscape(second_opcode)),
        }
        Ok(CpuStepResult::Continue)
    }

    pub(crate) fn execute_80286(
        &mut self,
        opcode: u8,
        memory: &mut (impl Memory + ?Sized),
        context: &InstructionContext,
    ) -> Result<CpuStepResult, CpuError> {
        let InstructionContext {
            start_ip: _,
            segment_override,
            rep_prefix,
        } = *context;

        match opcode {
            0x0F => return self.execute_0fh(memory, context),
            0x60 => {
                // 286: PUSHA (save all general purpose registers)
                self.print_instruction(&format_args!("pusha"));
                let original_sp = self.sp;
                self.push_onto_stack(memory, self.ax)?;
                self.push_onto_stack(memory, self.cx)?;
                self.push_onto_stack(memory, self.dx)?;
                self.push_onto_stack(memory, self.bx)?;
                self.push_onto_stack(memory, original_sp)?;
                self.push_onto_stack(memory, self.bp)?;
                self.push_onto_stack(memory, self.si)?;
                self.push_onto_stack(memory, self.di)?;
            }
            0x61 => {
                // 286: POPA (restore all general purpose registers)
                self.print_instruction(&format_args!("popa"));
                self.di = self.pop_from_stack(memory)?;
                self.si = self.pop_from_stack(memory)?;
                self.bp = self.pop_from_stack(memory)?;
                self.sp = self.sp.wrapping_add(2);
                self.bx = self.pop_from_stack(memory)?;
                self.dx = self.pop_from_stack(memory)?;
                self.cx = self.pop_from_stack(memory)?;
                self.ax = self.pop_from_stack(memory)?;
            }
            0x62 => {
                // BOUND /r
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, segment_override)?;
                self.print_instruction(&format_args!("bound {}, {}", reg, rm));

                // The second operand must be a memory operand
                let RegisterOrMemoryOperand::Memory(segment, offset) = rm else {
                    return Err(CpuFault::UndefinedOpcode.into());
                };

                // All two words must fit be below 0FFDh in real mode
                if offset >= 0xFFFD {
                    return Err(self.segment_limit_fault(segment).into());
                }

                let lower_word =
                    self.read_memory::<u16>(memory, MemoryAccess::Read, segment, offset)? as i16;
                let upper_word =
                    self.read_memory::<u16>(memory, MemoryAccess::Read, segment, offset + 2)?
                        as i16;
                let index = self.reg16(reg) as i16;

                if index < lower_word || index > upper_word {
                    return Err(CpuFault::BoundRangeExceeded.into());
                }
            }
            0x63 => {
                // ARPL r/m16, r16: Adjust RPL Field of Selector
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, segment_override)?;
                self.print_instruction(&format_args!("arpl {}, {}", rm, reg));

                if !self.is_protected_mode() {
                    return Err(CpuFault::UndefinedOpcode.into());
                }

                let dest = self.read_operand(memory, &rm)?;
                let source = self.reg(reg);
                let zero_flag = if (dest & 0x3) < (source & 0x3) {
                    let new_value = dest & 0xFFFC | (source & 0x3);
                    self.write_operand(memory, &rm, new_value)?;
                    true
                } else {
                    false
                };
                self.set_flag(Flag::Zero, zero_flag);
            }
            0x68 => {
                // 286: PUSH imm16
                let operand = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("push {:X}h", operand));
                self.push_onto_stack(memory, operand)?;
            }
            0x69 => {
                // IMUL r16, r/m16, imm16
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                let source = self.read_operand(memory, &rm)?;
                let dest_reg = Reg16::try_from(parsed.reg_field)?;

                self.print_instruction(&format_args!("imul {}, {}, {}", dest_reg, rm, immediate));
                let result = (source as i16 as i32) * (immediate as i16 as i32);
                self.set_reg16(dest_reg, result as u16);
                let overflow = !(-32768..=32767).contains(&result);
                self.set_flag(Flag::Carry, overflow);
                self.set_flag(Flag::Overflow, overflow);
            }
            0x6A => {
                // 286: PUSH imm8
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("push {:X}h", operand));
                self.push_onto_stack(memory, operand as i8 as u16)?;
            }
            0x6B => {
                // 286: IMUL r16, r/m16, imm8
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                let source = self.read_operand(memory, &rm)?;
                let dest_reg = Reg16::try_from(parsed.reg_field)?;

                self.print_instruction(&format_args!("imul {}, {}, {}", dest_reg, rm, immediate));
                let result = (source as i16 as i32) * (immediate as i8 as i16 as i32);
                self.set_reg16(dest_reg, result as u16);
                let overflow = !(-32768..=32767).contains(&result);
                self.set_flag(Flag::Carry, overflow);
                self.set_flag(Flag::Overflow, overflow);
            }
            0x6C => {
                // 286: INSB
                self.print_instruction(&format_args!("insb"));

                // We go back through step() for each REP repetition
                if rep_prefix.is_some() && self.cx == 0 {
                    return Ok(CpuStepResult::Continue);
                }

                let seg_desc = self.resolve_segment_descriptor(
                    MemoryAccess::Write,
                    SegmentReg::Es,
                    self.di,
                    1,
                )?;
                let dest_addr = seg_desc.base + self.di as u32;

                if self.flag(Flag::Direction) {
                    self.di = self.di.wrapping_sub(1);
                } else {
                    self.di = self.di.wrapping_add(1);
                }

                // Go back for another repetition, since cx wasn't 0
                if rep_prefix.is_some() {
                    self.cx = self.cx.wrapping_sub(1);
                    if self.cx > 0 {
                        self.ip = context.start_ip;
                    }
                }

                return Ok(CpuStepResult::PortRead8 {
                    port: self.dx,
                    dest: PortReadDest8::Memory(self.physical_address(dest_addr)),
                });
            }
            0x6D => {
                // 286: INSW
                self.print_instruction(&format_args!("insw"));

                // We go back through step() for each REP repetition
                if rep_prefix.is_some() && self.cx == 0 {
                    return Ok(CpuStepResult::Continue);
                }

                let seg_desc = self.resolve_segment_descriptor(
                    MemoryAccess::Write,
                    SegmentReg::Es,
                    self.di,
                    2,
                )?;
                let dest_addr = seg_desc.base + self.di as u32;

                if self.flag(Flag::Direction) {
                    self.di = self.di.wrapping_sub(2);
                } else {
                    self.di = self.di.wrapping_add(2);
                }

                // Go back for another repetition, since cx wasn't 0
                if rep_prefix.is_some() {
                    self.cx = self.cx.wrapping_sub(1);
                    if self.cx > 0 {
                        self.ip = context.start_ip;
                    }
                }

                return Ok(CpuStepResult::PortRead16 {
                    port: self.dx,
                    dest: PortReadDest16::Memory(self.physical_address(dest_addr)),
                });
            }
            0x6E => {
                // 286: OUTSB
                self.print_instruction(&format_args!("outsb"));

                // We go back through step() for each REP repetition
                if rep_prefix.is_some() && self.cx == 0 {
                    return Ok(CpuStepResult::Continue);
                }

                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                let value = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                if self.flag(Flag::Direction) {
                    self.si = self.si.wrapping_sub(1);
                } else {
                    self.si = self.si.wrapping_add(1);
                }

                // Go back for another repetition, since cx wasn't 0
                if rep_prefix.is_some() {
                    self.cx = self.cx.wrapping_sub(1);
                    if self.cx > 0 {
                        self.ip = context.start_ip;
                    }
                }

                return Ok(CpuStepResult::PortWrite8 {
                    port: self.dx as u16,
                    value,
                });
            }
            0x6F => {
                // OUTSW
                self.print_instruction(&format_args!("outsw"));

                // We go back through step() for each REP repetition
                if rep_prefix.is_some() && self.cx == 0 {
                    return Ok(CpuStepResult::Continue);
                }

                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                let value = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                if self.flag(Flag::Direction) {
                    self.si = self.si.wrapping_sub(2);
                } else {
                    self.si = self.si.wrapping_add(2);
                }

                // Go back for another repetition, since cx wasn't 0
                if rep_prefix.is_some() {
                    self.cx = self.cx.wrapping_sub(1);
                    if self.cx > 0 {
                        self.ip = context.start_ip;
                    }
                }

                return Ok(CpuStepResult::PortWrite16 {
                    port: self.dx as u16,
                    value,
                });
            }
            0xC0 => {
                // 286: Shift/rotate an 8-bit operand by an immediate count
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                let op = ShiftOp::try_from(parsed.reg_field)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("{} {}, {}", op, rm, immediate));

                let operand = self.read_operand(memory, &rm)?;
                let count = self.effective_shift_count(immediate);
                if count != 0 {
                    let result = self.shift_op8(op, operand, count);
                    self.write_operand(memory, &rm, result)?;
                }
            }
            0xC1 => {
                // 286: Shift/rotate a 16-bit operand by an immediate count
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let op = ShiftOp::try_from(parsed.reg_field)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("{} {}, {}", op, rm, immediate));

                let operand = self.read_operand(memory, &rm)?;
                let count = self.effective_shift_count(immediate);
                if count != 0 {
                    let result = self.shift_op16(op, operand, count);
                    self.write_operand(memory, &rm, result)?;
                }
            }
            0xC8 => {
                // ENTER imm16, imm8
                let dyn_storage_size = self.fetch_next_word_and_advance_ip(memory)?;
                let nesting_level = self.fetch_next_byte_and_advance_ip(memory)? & 0x1F;
                self.print_instruction(&format_args!(
                    "enter {}, {}",
                    dyn_storage_size, nesting_level
                ));

                self.push_onto_stack(memory, self.bp)?;
                let frame_ptr = self.sp;

                if nesting_level > 0 {
                    for _ in 1..nesting_level {
                        self.bp = self.bp.wrapping_sub(2);
                        let pointer =
                            self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.bp)?;
                        self.push_onto_stack(memory, pointer)?;
                    }
                    self.push_onto_stack(memory, frame_ptr)?;
                }

                self.bp = frame_ptr;
                self.sp = self.sp.wrapping_sub(dyn_storage_size);
            }
            0xC9 => {
                // LEAVE
                self.print_instruction(&format_args!("leave"));
                self.sp = self.bp;
                self.bp = self.pop_from_stack(memory)?;
            }
            _ => return Err(CpuError::UnsupportedInstruction(opcode)),
        }

        Ok(CpuStepResult::Continue)
    }

    fn lookup_descriptor_for_query(
        &self,
        memory: &mut (impl Memory + ?Sized),
        selector: u16,
    ) -> Result<Option<SegmentDescriptor>, CpuError> {
        let descriptor = match self.lookup_segment_descriptor(memory, selector) {
            Ok(None) | Err(CpuError::Fault(CpuFault::GeneralProtection(_))) => {
                return Ok(None);
            }
            Err(err) => Err(err),
            Ok(Some(descriptor)) => Ok(Some(descriptor)),
        }?;
        Ok(descriptor)
    }
}
