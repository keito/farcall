use crate::{
    cpu::SegmentState,
    registers::{Reg8, Reg16, SegmentReg},
};

use super::{
    AluOp, Cpu, CpuError, CpuFault, CpuModel, CpuStepResult, FarPointer, Flag, InstructionContext,
    MemoryAccess, PortReadDest8, PortReadDest16, ShiftOp, mod_rm::RegisterOrMemoryOperand,
    parse_mod_rm,
};

impl Cpu {
    pub(crate) fn execute_common(
        &mut self,
        opcode: u8,
        memory: &mut [u8],
        context: &InstructionContext,
    ) -> Result<CpuStepResult, CpuError> {
        let InstructionContext {
            start_ip: _,
            segment_override,
            rep_prefix,
        } = *context;

        match opcode {
            // ALU ops
            0x00 | 0x08 | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 | 0x02 | 0x0A | 0x12 | 0x1A
            | 0x22 | 0x2A | 0x32 | 0x3A => {
                // ALU ops on r/m8, r8 and r8, r/m8
                let op = AluOp::try_from((opcode >> 3) & 7)?;
                let (reg, rm) = self.fetch_reg_rm::<Reg8>(memory, segment_override)?;
                let reg = RegisterOrMemoryOperand::Register(reg);
                let (dest, source) = if opcode & 2 == 0 {
                    (rm, reg)
                } else {
                    (reg, rm)
                };
                self.print_instruction(&format_args!("{} {}, {}", op, dest, source));

                let lhs = self.read_operand(memory, &dest)?;
                let rhs = self.read_operand(memory, &source)?;
                let result = self.alu8(op, lhs, rhs);

                if op != AluOp::Cmp {
                    self.write_operand(memory, &dest, result)?;
                }
            }
            0x01 | 0x09 | 0x11 | 0x19 | 0x21 | 0x29 | 0x31 | 0x39 | 0x03 | 0x0B | 0x13 | 0x1B
            | 0x23 | 0x2B | 0x33 | 0x3B => {
                // ALU ops on r/m16, r16 and r16, r/m16
                let op = AluOp::try_from((opcode >> 3) & 7)?;
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, segment_override)?;
                let reg = RegisterOrMemoryOperand::Register(reg);
                let (dest, source) = if opcode & 2 == 0 {
                    (rm, reg)
                } else {
                    (reg, rm)
                };
                self.print_instruction(&format_args!("{} {}, {}", op, dest, source));

                let lhs = self.read_operand(memory, &dest)?;
                let rhs = self.read_operand(memory, &source)?;
                let result = self.alu16(op, lhs, rhs);

                if op != AluOp::Cmp {
                    self.write_operand(memory, &dest, result)?;
                }
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                // ALU ops on AL, IMMED8
                let op = AluOp::try_from((opcode >> 3) & 7)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("{} al, {:X}h", op, immediate));

                let result = self.alu8(op, self.reg(Reg8::Al), immediate);
                if op != AluOp::Cmp {
                    self.set_reg(Reg8::Al, result);
                }
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                // ALU ops on AX, IMMED16
                let op = AluOp::try_from((opcode >> 3) & 7)?;
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("{} ax, {:04X}h", op, immediate));

                let result = self.alu16(op, self.reg(Reg16::Ax), immediate);
                if op != AluOp::Cmp {
                    self.set_reg(Reg16::Ax, result);
                }
            }
            0x06 => {
                // PUSH ES
                self.print_instruction(&format_args!("push es"));
                self.push_onto_stack(memory, self.segment_reg(SegmentReg::Es))?;
            }
            0x07 | 0x17 | 0x1F => {
                // POP {ES, SS, DS}
                let reg = match opcode {
                    0x07 => SegmentReg::Es,
                    0x17 => SegmentReg::Ss,
                    0x1F => SegmentReg::Ds,
                    _ => unreachable!(),
                };
                self.print_instruction(&format_args!("pop {}", reg));
                self.pop_segment_reg(memory, reg)?;
                // TODO: For POP SS, delay interrupt recognition until after next instruction
            }
            0x0E => {
                // PUSH CS
                self.print_instruction(&format_args!("push cs"));
                self.push_onto_stack(memory, self.segment_reg(SegmentReg::Cs))?;
            }
            0x16 => {
                // PUSH SS
                self.print_instruction(&format_args!("push ss"));
                self.push_onto_stack(memory, self.segment_reg(SegmentReg::Ss))?;
            }
            0x1E => {
                // PUSH DS
                self.print_instruction(&format_args!("push ds"));
                self.push_onto_stack(memory, self.segment_reg(SegmentReg::Ds))?;
            }
            0x27 => {
                // Decimal Adjust AL After Addition
                self.print_instruction(&format_args!("daa"));
                let al = self.reg(Reg8::Al);
                let original_af = self.flag(Flag::AuxiliaryCarry);
                let mut result = al;
                // If low nibble is greater than 9 or incoming AF is set
                if (al & 0x0f) > 0b1001 || self.flag(Flag::AuxiliaryCarry) {
                    result = result.wrapping_add(0x06);
                    self.set_flag(Flag::AuxiliaryCarry, true);
                } else {
                    self.set_flag(Flag::AuxiliaryCarry, false);
                }
                if al > if original_af { 0x9F } else { 0x99 } || self.flag(Flag::Carry) {
                    result = result.wrapping_add(0x60);
                    self.set_flag(Flag::Carry, true);
                } else {
                    self.set_flag(Flag::Carry, false);
                }
                self.set_reg(Reg8::Al, result);
                self.set_result_flags(result);
            }
            0x2F => {
                // DAS - Decimal Adjust AL After Subtraction
                self.print_instruction(&format_args!("das"));
                let original_al = self.reg(Reg8::Al);
                let original_cf = self.flag(Flag::Carry);
                let original_af = self.flag(Flag::AuxiliaryCarry);
                let mut result = original_al;

                if (result & 0x0F) > 9 || self.flag(Flag::AuxiliaryCarry) {
                    result = result.wrapping_sub(0x06) & 0xFF;
                    self.set_flag(Flag::AuxiliaryCarry, true);
                } else {
                    self.set_flag(Flag::AuxiliaryCarry, false);
                }

                if original_al > (if original_af { 0x9F } else { 0x99 }) || original_cf {
                    result = result.wrapping_sub(0x60) & 0xFF;
                    self.set_flag(Flag::Carry, true);
                } else {
                    self.set_flag(Flag::Carry, false);
                }

                self.set_reg(Reg8::Al, result);
                self.set_result_flags(result);
            }
            0x37 => {
                // AAA: ASCII Adjust After Addition
                self.print_instruction(&format_args!("aaa"));
                let mut al = self.reg(Reg8::Al);
                let flag;
                if (al & 0x0F) > 9 || self.flag(Flag::AuxiliaryCarry) {
                    al = al.wrapping_add(6);
                    self.set_reg(Reg8::Ah, self.reg(Reg8::Ah).wrapping_add(1));
                    flag = true;
                } else {
                    flag = false;
                }
                self.set_flag(Flag::AuxiliaryCarry, flag);
                self.set_flag(Flag::Carry, flag);
                self.set_reg(Reg8::Al, al & 0x0F);
            }
            0x3F => {
                // AAS: ASCII Adjust After Subtraction
                self.print_instruction(&format_args!("aas"));
                let mut al = self.reg(Reg8::Al);
                if (al & 0xf) > 9 || self.flag(Flag::AuxiliaryCarry) {
                    al = al.wrapping_sub(6);
                    self.set_reg(Reg8::Ah, self.reg(Reg8::Ah).wrapping_sub(1));
                    self.set_flag(Flag::AuxiliaryCarry, true);
                    self.set_flag(Flag::Carry, true);
                } else {
                    self.set_flag(Flag::AuxiliaryCarry, false);
                    self.set_flag(Flag::Carry, false);
                }
                // Clear the upper nibble
                self.set_reg(Reg8::Al, al & 0xf);
            }
            // Register INC/DEC
            0x40..=0x47 => self.inc16(Reg16::try_from(opcode & 7)?),
            0x48..=0x4F => self.dec16(Reg16::try_from(opcode & 7)?),
            // PUSH/POP 50-5F
            0x50..=0x57 => {
                let reg = Reg16::try_from(opcode & 7)?;
                self.print_instruction(&format_args!("push {}", reg));
                let value = if self.model == CpuModel::I8088 && reg == Reg16::Sp {
                    // 8086/8088 hardware quirk
                    self.sp.wrapping_sub(2)
                } else {
                    self.reg(reg)
                };
                self.push_onto_stack(memory, value)?;
            }
            0x58..=0x5F => {
                let reg = Reg16::try_from(opcode & 7)?;
                self.print_instruction(&format_args!("pop {}", reg));
                let value = self.pop_from_stack(memory)?;
                self.set_reg(reg, value);
            }
            // Jumps
            0x70 => {
                // Jump if Overflow
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jo {:X}h", operand));
                if self.flag(Flag::Overflow) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x71 => {
                // Jump if No Overflow
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jno {:X}h", operand));
                if !self.flag(Flag::Overflow) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x72 => {
                // Jump if Below
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jb {:X}h", operand));
                // If CF is 1, then jump ("jump if carry")
                if self.flag(Flag::Carry) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x73 => {
                // JAE/JNC/JNB
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jae {:X}h", operand));
                // Jump if CF is clear
                if !self.flag(Flag::Carry) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x74 => {
                // JE/JZ
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("je short {:X}h", operand));
                // If zero flag is set, then jump
                if self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x75 => {
                // JNE/JNZ
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jnz short {:X}h", operand));
                // If zero flag is not set, then jump
                if !self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x76 => {
                // JBE/JNA (jump if below or equal)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jbe short {:X}h", operand));
                // If CF or ZF are set, jump
                if self.flag(Flag::Carry) || self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x77 => {
                // Jump if Above
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("ja {:X}h", operand));
                // If CF is 0 AND ZF = 0, jump
                if !self.flag(Flag::Carry) && !self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x78 => {
                // JS (jump if sign)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("js {:X}h", operand));
                if self.flag(Flag::Sign) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x79 => {
                // JNS (jump if not sign)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jns {:X}h", operand));
                if !self.flag(Flag::Sign) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7A => {
                // JP (jump if parity)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jp {:X}h", operand));
                if self.flag(Flag::Parity) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7B => {
                // JNP (jump if not parity)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jnp {:X}h", operand));
                if !self.flag(Flag::Parity) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7C => {
                // JL/JNGE (jump if signed less-than)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jl {:X}h", operand));
                // If SF != OF, jump
                if self.flag(Flag::Sign) != self.flag(Flag::Overflow) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7D => {
                // JNL/JGE (jump if not signed less-than)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jnl {:X}h", operand));
                // If SF == OF, jump
                if self.flag(Flag::Sign) == self.flag(Flag::Overflow) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7E => {
                // JLE/JNG
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jle {:X}h", operand));
                // If ZF or SF != OF
                if self.flag(Flag::Zero) || (self.flag(Flag::Sign) != self.flag(Flag::Overflow)) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x7F => {
                // JNLE/JG (jump if not less than or equal)
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jg {:X}h", operand));
                // If not ZF and SF == OF
                if !self.flag(Flag::Zero) && (self.flag(Flag::Sign) == self.flag(Flag::Overflow)) {
                    self.ip = self.ip.wrapping_add_signed(operand as i16);
                }
            }
            0x80 | 0x82 => {
                // Does a lot of ALU ops on REG8/MEM8, IMMED8
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                let destination = self.read_operand(memory, &rm)?;
                let op = AluOp::try_from(parsed.reg_field)?;
                self.print_instruction(&format_args!("{} {}, {:X}h", op, rm, immediate));
                let value = self.alu8(op, destination, immediate);
                if op != AluOp::Cmp {
                    self.write_operand(memory, &rm, value)?;
                }
            }
            0x81 | 0x83 => {
                // 0x81: Does a lot of ALU ops on R/M16, IMMED16
                // 0x83: Various ALU ops on r/m16, immed8
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let immediate = if opcode == 0x81 {
                    self.fetch_next_word_and_advance_ip(memory)?
                } else {
                    self.fetch_next_byte_and_advance_ip(memory)? as i8 as i16 as u16
                };
                let destination = self.read_operand(memory, &rm)?;
                let op = AluOp::try_from(parsed.reg_field)?;
                self.print_instruction(&format_args!("{} {}, {:X}h", op, rm, immediate));
                let value = self.alu16(op, destination, immediate);
                if op != AluOp::Cmp {
                    self.write_operand(memory, &rm, value)?;
                }
            }
            0x84 => {
                // TEST R/M8, REG8
                let (reg, rm) = self.fetch_reg_rm::<Reg8>(memory, segment_override)?;
                let operand = self.read_operand(memory, &rm)?;
                let reg_value = self.reg(reg);

                self.print_instruction(&format_args!("test {}, {}", rm, reg));
                let result = operand & reg_value;
                self.update_logic_flags(result);
            }
            0x85 => {
                // TEST R/M16, REG16
                let (reg, rm) = self.fetch_reg_rm::<Reg16>(memory, segment_override)?;
                let operand = self.read_operand(memory, &rm)?;
                let reg_value = self.reg(reg);

                self.print_instruction(&format_args!("test {}, {}", rm, reg));
                let result = operand & reg_value;
                self.update_logic_flags(result);
            }
            0x86 => {
                // XCHG REG8,REG8/MEM8
                let (first_reg, rm) = self.fetch_reg_rm::<Reg8>(memory, segment_override)?;
                self.print_instruction(&format_args!("xchg {}, {}", first_reg, rm));

                let first_value = self.reg(first_reg);
                let second_value = self.read_operand(memory, &rm)?;
                self.set_reg(first_reg, second_value);
                self.write_operand(memory, &rm, first_value)?;
            }
            0x87 => {
                // XCHG REG16, R/M16
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let first_reg = Reg16::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("xchg {}, {}", first_reg, rm));

                let first_value = self.reg(first_reg);
                let second_value = self.read_operand(memory, &rm)?;
                self.set_reg(first_reg, second_value);
                self.write_operand(memory, &rm, first_value)?;
            }
            // MOVs
            0x88 => {
                // Mov reg8/mem8, reg8
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let reg = Reg8::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;

                self.print_instruction(&format_args!("mov {}, {}", rm, reg));

                let value = self.reg(reg);
                self.write_operand(memory, &rm, value)?;
            }
            0x89 => {
                // mov reg16/mem16, reg16
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let reg = Reg16::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("mov {}, {}", rm, reg));
                let value = self.reg(reg);
                self.write_operand(memory, &rm, value)?;
            }
            0x8A => {
                // MOV REG8, R/M8
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let reg = Reg8::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("mov {}, {}", reg, rm));
                let value = self.read_operand(memory, &rm)?;
                self.set_reg(reg, value);
            }
            0x8B => {
                // MOV REG16, R/M16
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let reg = Reg16::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("mov {}, {}", reg, rm));
                let value = self.read_operand(memory, &rm)?;
                self.set_reg(reg, value);
            }
            0x8C => {
                // MOV r/m16, segment register
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                // 8088 ignores the high order bit of the reg field
                let source_segment = SegmentReg::try_from(parsed.reg_field & 3)?;
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("mov {}, {}", rm, source_segment));

                let value = self.segment_reg(source_segment);
                self.write_operand(memory, &rm, value)?;
            }
            0x8D => {
                // LEA REG16,MEM16
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let dest_reg = Reg16::try_from(parsed.reg_field)?;
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("lea {}, {}", dest_reg, rm));
                match rm {
                    // We write the address, not the memory at address. We ignore the segment.
                    RegisterOrMemoryOperand::Memory(_, addr) => self.set_reg(dest_reg, addr),
                    RegisterOrMemoryOperand::Register(_) => {
                        // LEA can only have a memory source
                        return Err(CpuError::UnsupportedModField(parsed.mod_field));
                    }
                }
            }
            0x8E => {
                // MOV SEGREG, REG16/MEM16
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let dest_segment = match self.model {
                    CpuModel::I8088 => {
                        // 8088 ignores the high order bit of the reg field
                        SegmentReg::try_from(parsed.reg_field & 3)?
                    }
                    CpuModel::I80286 => {
                        // CS and 100-111 generate exceptions
                        match SegmentReg::try_from(parsed.reg_field) {
                            Ok(SegmentReg::Cs) | Err(_) => {
                                return Err(CpuFault::UndefinedOpcode.into());
                            }
                            Ok(segment) => segment,
                        }
                    }
                };
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("mov {}, {}", dest_segment, rm));

                let value = self.read_operand(memory, &rm)?;
                self.load_segment_reg(memory, dest_segment, value)?;
            }
            0x8F => {
                // POP R/M16
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                if parsed.reg_field != 0 {
                    // The register value is required to be 0
                    return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field));
                }
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!("pop {}", rm));

                let value = self.pop_from_stack(memory)?;
                self.write_operand(memory, &rm, value)?;
            }
            // XCHG AX,
            0x90..=0x97 => {
                let reg = Reg16::try_from(opcode & 7)?;
                self.print_instruction(&format_args!("xchg ax, {}", reg));
                let other_reg_val = self.reg(reg);
                self.set_reg(reg, self.ax);
                self.ax = other_reg_val;
            }
            0x98 => {
                // CBW
                let al = self.reg(Reg8::Al);
                let value = (al as i8) as i16 as u16;
                self.print_instruction(&format_args!("cbw"));
                self.set_reg(Reg16::Ax, value);
            }
            0x99 => {
                // CWD
                let result = if (self.ax & 0x8000) != 0 {
                    0xFFFF
                } else {
                    0x0000
                };
                self.print_instruction(&format_args!("cwd"));
                self.set_reg(Reg16::Dx, result);
            }
            0x9A => {
                // CALL FAR_PROC
                let offset = self.fetch_next_word_and_advance_ip(memory)?;
                let segment = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("call far {:04X}h:{:04X}h", segment, offset));
                self.call_far(memory, FarPointer { segment, offset })?;
            }
            0x9C => {
                // PUSHF
                self.print_instruction(&format_args!("pushf"));
                self.push_onto_stack(memory, self.flags)?;
            }
            0x9D => {
                // POPF
                self.print_instruction(&format_args!("popf"));
                let flags = self.pop_from_stack(memory)?;
                self.flags = self.apply_flags_permissions(self.normalize_flags(flags));
            }
            0x9E => {
                // SAHF
                self.print_instruction(&format_args!("sahf"));
                let ah = self.reg(Reg8::Ah) as u16;
                self.flags = (self.flags & !0x00D5) | (ah & 0xD5);
            }
            0x9F => {
                // LAHF
                self.print_instruction(&format_args!("lahf"));
                self.set_reg(Reg8::Ah, (self.flags as u8 & 0xD5) | 0x02);
            }
            0xA0 => {
                // MOV AL, MEM8
                let mem_addr = self.fetch_next_word_and_advance_ip(memory)?;
                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                self.print_instruction(&format_args!("mov al, [{}:{:04X}h]", seg, mem_addr));
                let mem_value = self.read_memory(memory, MemoryAccess::Read, seg, mem_addr)?;
                self.set_reg(Reg8::Al, mem_value);
            }
            0xA1 => {
                // MOV AX, MEM16
                let mem_addr = self.fetch_next_word_and_advance_ip(memory)?;
                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                self.print_instruction(&format_args!("mov ax, [{}:{:04X}h]", seg, mem_addr));
                let mem_value = self.read_memory(memory, MemoryAccess::Read, seg, mem_addr)?;
                self.set_reg(Reg16::Ax, mem_value);
            }
            0xA2 => {
                // MOV MEM8, AL
                let mem_addr = self.fetch_next_word_and_advance_ip(memory)?;
                let al = self.reg(Reg8::Al);
                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                self.print_instruction(&format_args!("mov [{}:{:04X}h], al", seg, mem_addr));
                self.write_memory(memory, seg, mem_addr, al)?;
            }
            0xA3 => {
                // MOV MEM16, AX
                let mem_addr = self.fetch_next_word_and_advance_ip(memory)?;
                let ax = self.reg(Reg16::Ax);
                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                self.print_instruction(&format_args!("mov [{}:{:04X}h], ax", seg, mem_addr));
                self.write_memory(memory, seg, mem_addr, ax)?;
            }
            0xA4 => {
                // MOVSB
                self.print_instruction(&format_args!("movsb"));
                // Repeat if REP prefix was set (actual hardware treats F2/F3 interchangeably)
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                // TODO: Support interrupt/resume between repetitions
                for _ in 0..reps {
                    let seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let value: u8 = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                    self.write_memory(memory, SegmentReg::Es, self.di, value)?;
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(1);
                        self.si = self.si.wrapping_sub(1);
                    } else {
                        self.di = self.di.wrapping_add(1);
                        self.si = self.si.wrapping_add(1);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xA5 => {
                // MOVSW
                self.print_instruction(&format_args!("movsw"));
                // Repeat if REP prefix was set (actual hardware treats F2/F3 interchangeably)
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                // TODO: Support interrupt/resume between repetitions
                for _ in 0..reps {
                    let seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let value: u16 = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                    self.write_memory(memory, SegmentReg::Es, self.di, value)?;
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(2);
                        self.si = self.si.wrapping_sub(2);
                    } else {
                        self.di = self.di.wrapping_add(2);
                        self.si = self.si.wrapping_add(2);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xA6 => {
                // CMPSB DEST-STR8, SRC-STR8
                self.print_instruction(&format_args!("cmpsb"));
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    let source_seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let source_byte =
                        self.read_memory(memory, MemoryAccess::Read, source_seg, self.si)?;
                    let dest_byte =
                        self.read_memory(memory, MemoryAccess::Read, SegmentReg::Es, self.di)?;
                    self.subtract8(source_byte, dest_byte, false);
                    if self.flag(Flag::Direction) {
                        self.si = self.si.wrapping_sub(1);
                        self.di = self.di.wrapping_sub(1);
                    } else {
                        self.si = self.si.wrapping_add(1);
                        self.di = self.di.wrapping_add(1);
                    }
                    if rep_prefix == Some(0xF3) {
                        // Compare until a mismatch or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if !self.flag(Flag::Zero) {
                            break;
                        }
                    } else if rep_prefix == Some(0xF2) {
                        // Compare until a match or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if self.flag(Flag::Zero) {
                            break;
                        }
                    }
                }
            }
            0xA7 => {
                // CMPSW DEST-STR16, SRC-STR16
                self.print_instruction(&format_args!("cmpsw"));
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    let source_seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let source_word =
                        self.read_memory(memory, MemoryAccess::Read, source_seg, self.si)?;
                    let dest_word =
                        self.read_memory(memory, MemoryAccess::Read, SegmentReg::Es, self.di)?;
                    self.subtract16(source_word, dest_word, false);
                    if self.flag(Flag::Direction) {
                        self.si = self.si.wrapping_sub(2);
                        self.di = self.di.wrapping_sub(2);
                    } else {
                        self.si = self.si.wrapping_add(2);
                        self.di = self.di.wrapping_add(2);
                    }
                    if rep_prefix == Some(0xF3) {
                        // Compare until a mismatch or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if !self.flag(Flag::Zero) {
                            break;
                        }
                    } else if rep_prefix == Some(0xF2) {
                        // Compare until a match or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if self.flag(Flag::Zero) {
                            break;
                        }
                    }
                }
            }
            0xA8 => {
                // TEST AL, IMMED8
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("test al, {:X}h", immediate));
                let reg_val = self.reg(Reg8::Al);
                let result = reg_val & immediate;
                self.update_logic_flags(result);
            }
            0xA9 => {
                // TEST AX, IMMED16
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("test ax, {:X}h", immediate));
                let reg_val = self.reg(Reg16::Ax);
                let result = reg_val & immediate;
                self.update_logic_flags(result);
            }
            0xAA => {
                // STOSB ("store string byte")
                self.print_instruction(&format_args!("stosb"));
                // Documentation says only F3 works, but actual hardware allows F2
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    self.write_memory(memory, SegmentReg::Es, self.di, self.reg(Reg8::Al))?;
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(1);
                    } else {
                        self.di = self.di.wrapping_add(1);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xAB => {
                // STOSW ("store string word")
                self.print_instruction(&format_args!("stosw"));
                // Documentation says only F3 works, but actual hardware allows F2
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    self.write_memory(memory, SegmentReg::Es, self.di, self.ax)?;
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(2);
                    } else {
                        self.di = self.di.wrapping_add(2);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xAC => {
                // LODSB
                self.print_instruction(&format_args!("lodsb"));
                // Repeat if REP prefix was set (actual hardware supports F3/F2)
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                // TODO: Support interrupt/resume between repetitions
                for _ in 0..reps {
                    let seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let byte = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                    self.set_reg(Reg8::Al, byte);
                    if self.flag(Flag::Direction) {
                        self.si = self.si.wrapping_sub(1);
                    } else {
                        self.si = self.si.wrapping_add(1);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xAD => {
                // LODSW
                self.print_instruction(&format_args!("lodsw"));
                // Repeat if REP prefix was set
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                // TODO: Support interrupt/resume between repetitions
                for _ in 0..reps {
                    let seg = segment_override.unwrap_or(SegmentReg::Ds);
                    let word = self.read_memory(memory, MemoryAccess::Read, seg, self.si)?;
                    self.set_reg(Reg16::Ax, word);
                    if self.flag(Flag::Direction) {
                        self.si = self.si.wrapping_sub(2);
                    } else {
                        self.si = self.si.wrapping_add(2);
                    }
                    if rep_prefix.is_some() {
                        self.cx = self.cx.wrapping_sub(1);
                    }
                }
            }
            0xAE => {
                // SCASB: compare AL with [ES:DI], then advance DI
                self.print_instruction(&format_args!("scasb"));
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    let al = self.reg(Reg8::Al);
                    let esdi_byte =
                        self.read_memory(memory, MemoryAccess::Read, SegmentReg::Es, self.di)?;
                    self.subtract8(al, esdi_byte, false);
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(1);
                    } else {
                        self.di = self.di.wrapping_add(1);
                    }
                    if rep_prefix == Some(0xF3) {
                        // Compare until a mismatch or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if !self.flag(Flag::Zero) {
                            break;
                        }
                    } else if rep_prefix == Some(0xF2) {
                        // Compare until a match or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if self.flag(Flag::Zero) {
                            break;
                        }
                    }
                }
            }
            0xAF => {
                // SCASW: compare AX with [ES:DI], then advance DI
                self.print_instruction(&format_args!("scasw"));
                let reps = if rep_prefix.is_some() { self.cx } else { 1 };
                for _ in 0..reps {
                    let ax = self.reg(Reg16::Ax);
                    let esdi_word =
                        self.read_memory(memory, MemoryAccess::Read, SegmentReg::Es, self.di)?;
                    self.subtract16(ax, esdi_word, false);
                    if self.flag(Flag::Direction) {
                        self.di = self.di.wrapping_sub(2);
                    } else {
                        self.di = self.di.wrapping_add(2);
                    }
                    if rep_prefix == Some(0xF3) {
                        // Compare until a mismatch or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if !self.flag(Flag::Zero) {
                            break;
                        }
                    } else if rep_prefix == Some(0xF2) {
                        // Compare until a match or CX reaches zero
                        self.cx = self.cx.wrapping_sub(1);
                        if self.flag(Flag::Zero) {
                            break;
                        }
                    }
                }
            }
            // B0-B7: move an 8-bit immediate into an 8-bit register
            0xB0..=0xB7 => {
                let reg = Reg8::try_from(opcode & 7)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("mov {}, {:X}h", reg, immediate));
                self.set_reg(reg, immediate);
            }
            // B8-BF: move a 16-bit immediate into a 16-bit register
            0xB8..=0xBF => {
                let reg = Reg16::try_from(opcode & 7)?;
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("mov {}, {:X}h", reg, immediate));
                self.set_reg(reg, immediate);
            }
            0xC2 => {
                // RET IMMED16 (intrasegment)
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("ret {:X}h", immediate));
                self.ip = self.pop_from_stack(memory)?;
                self.sp = self.sp.wrapping_add(immediate);
            }
            0xC3 => {
                // RET
                self.print_instruction(&format_args!("ret"));
                self.ip = self.pop_from_stack(memory)?;
            }
            0xC4 | 0xC5 => {
                // C4: LES: Load a far pointer into ES and a reg16
                // C5: LDS: Load a far pointer into DS and a reg16
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let RegisterOrMemoryOperand::Memory(operand_seg_reg, mem_addr) = rm else {
                    return Err(CpuError::UnsupportedRmField(parsed.rm_field));
                };
                let dest_reg = Reg16::try_from(parsed.reg_field)?;
                let (mnemonic, dest_segment) = match opcode {
                    0xC4 => ("les", SegmentReg::Es),
                    0xC5 => ("lds", SegmentReg::Ds),
                    _ => unreachable!(),
                };
                self.print_instruction(&format_args!("{} {}, {}", mnemonic, dest_reg, rm));
                let pointer = self.read_far_pointer(memory, operand_seg_reg, mem_addr)?;
                self.load_segment_reg(memory, dest_segment, pointer.segment)?;
                self.set_reg(dest_reg, pointer.offset);
            }
            // MOV r/m8, imm8
            0xC6 => {
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                if parsed.reg_field != 0 {
                    // The register value is required to be 0
                    return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field));
                }
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                let immediate = self.fetch_next_byte_and_advance_ip(memory)?;

                self.print_instruction(&format_args!("mov {}, {}", rm, immediate));
                self.write_operand(memory, &rm, immediate)?;
            }
            // MOV r/m16, imm16
            0xC7 => {
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                if parsed.reg_field != 0 {
                    // The register value is required to be 0
                    return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field));
                }
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;

                self.print_instruction(&format_args!("mov {}, {:X}h", rm, immediate));
                self.write_operand(memory, &rm, immediate)?;
            }
            0xCA => {
                // Far return (pops IP and CS *and* applies immed16 amount of cleanup)
                let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("retf {:X}h", immediate));
                self.return_far(memory, immediate)?;
            }
            0xCB => {
                // Far return (pops IP and CS)
                self.print_instruction(&format_args!("retf"));
                self.return_far(memory, 0)?;
            }
            0xCC => {
                // INT3
                self.print_instruction(&format_args!("int3"));
                return Ok(CpuStepResult::Interrupt {
                    vector: 3,
                    restart_ip: context.start_ip,
                });
            }
            0xCD => {
                // INT
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("int {:X}h", operand));
                return Ok(CpuStepResult::Interrupt {
                    vector: operand,
                    restart_ip: context.start_ip,
                });
            }
            0xCE => {
                // INTO: Interrupt on Overflow
                self.print_instruction(&format_args!("into"));
                if self.flag(Flag::Overflow) {
                    return Ok(CpuStepResult::Interrupt {
                        vector: 4,
                        restart_ip: context.start_ip,
                    });
                }
            }
            0xCF => {
                // IRET
                self.print_instruction(&format_args!("iret"));
                if self.is_protected_mode() {
                    self.protected_mode_iret(memory)?;
                } else {
                    self.ip = self.pop_from_stack(memory)?;
                    let value = self.pop_from_stack(memory)?;
                    self.set_real_mode_segment(SegmentReg::Cs, value);
                    let flags = self.pop_from_stack(memory)?;
                    self.flags = self.normalize_flags(flags);
                }
            }
            0xD0 | 0xD2 => {
                // 0xD0: Shift ops with R/M8, 1
                // 0xD2: Shift ops with R/M8, CL
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                let op = ShiftOp::try_from(parsed.reg_field)?;
                self.print_instruction(&format_args!(
                    "{} {}, {}",
                    op,
                    rm,
                    if opcode == 0xD2 { "cl" } else { "1" }
                ));

                let operand = self.read_operand(memory, &rm)?;
                let count = self.effective_shift_count(match opcode {
                    0xD2 => self.reg(Reg8::Cl),
                    _ => 1,
                });
                if count != 0 {
                    let result = self.shift_op8(op, operand, count);
                    self.write_operand(memory, &rm, result)?;
                }
            }
            0xD1 | 0xD3 => {
                // 0xD1: Shift ops with R/M16, 1
                // 0xD3: Shift ops with R/M16, CL
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let op = ShiftOp::try_from(parsed.reg_field)?;
                self.print_instruction(&format_args!(
                    "{} {}, {}",
                    op,
                    rm,
                    if opcode == 0xD3 { "cl" } else { "1" }
                ));

                let operand = self.read_operand(memory, &rm)?;
                let count = self.effective_shift_count(match opcode {
                    0xD3 => self.reg(Reg8::Cl),
                    _ => 1,
                });
                if count != 0 {
                    let result = self.shift_op16(op, operand, count);
                    self.write_operand(memory, &rm, result)?;
                }
            }
            0xD4 => {
                // AAM: ASCII Adjust after Multiply
                let base = self.fetch_next_byte_and_advance_ip(memory)?;
                if base == 0 {
                    return Ok(self.fault(0, context.start_ip));
                }
                self.print_instruction(&format_args!("aam {:X}h", base));
                let al = self.reg(Reg8::Al);
                let remainder = al % base;
                self.set_reg(Reg8::Ah, al / base);
                self.set_reg(Reg8::Al, remainder);
                self.set_result_flags(remainder);
            }
            0xD5 => {
                // AAD: ASCII Adjust AX before Division
                let base = self.fetch_next_byte_and_advance_ip(memory)? as u16;
                self.print_instruction(&format_args!("aad {:X}h", base));
                let al = self.reg(Reg8::Al) as u16;
                let ah = self.reg(Reg8::Ah) as u16;
                let new_al = (al + ah * base) as u8;
                self.set_reg(Reg8::Ah, 0);
                self.set_reg(Reg8::Al, new_al);
                self.set_result_flags(new_al);
            }
            0xD7 => {
                // XLAT SOURCE-TABLE
                self.print_instruction(&format_args!("xlat"));
                let offset = self.bx.wrapping_add(self.reg(Reg8::Al) as u16);
                let seg = segment_override.unwrap_or(SegmentReg::Ds);
                let result = self.read_memory(memory, MemoryAccess::Read, seg, offset)?;
                self.set_reg(Reg8::Al, result);
            }
            0xD8..=0xDF => {
                // ESC: 8087 instruction
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                if let RegisterOrMemoryOperand::Memory(_, _) = rm {
                    // Perform dummy read of the word at that location
                    self.read_operand(memory, &rm)?;
                }
            }
            0xE0 => {
                // LOOPNE rel8
                let displacement = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("loopne {:X}h", displacement));
                self.cx = self.cx.wrapping_sub(1);
                if self.cx != 0 && !self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed((displacement as i8) as i16);
                }
            }
            0xE1 => {
                // LOOPE rel8
                let displacement = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("loope {:X}h", displacement));
                self.cx = self.cx.wrapping_sub(1);
                if self.cx != 0 && self.flag(Flag::Zero) {
                    self.ip = self.ip.wrapping_add_signed((displacement as i8) as i16);
                }
            }
            0xE2 => {
                // LOOP rel8
                let displacement = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("loop {:X}h", displacement));
                self.cx = self.cx.wrapping_sub(1);
                if self.cx != 0 {
                    self.ip = self.ip.wrapping_add_signed((displacement as i8) as i16);
                }
            }
            0xE3 => {
                // JCXZ: Jump if CX is zero
                let displacement = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jcxz {:X}h", displacement));
                if self.cx == 0 {
                    self.ip = self.ip.wrapping_add_signed(displacement as i16);
                }
            }
            0xE4 => {
                // IN AL, imm8
                let port = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("in al, {:X}h", port));
                return Ok(CpuStepResult::PortRead8 {
                    port: port as u16,
                    dest: PortReadDest8::Al,
                });
            }
            0xE5 => {
                // IN AX, imm8
                let port = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("in ax, {:X}h", port));
                return Ok(CpuStepResult::PortRead16 {
                    port: port as u16,
                    dest: PortReadDest16::Ax,
                });
            }
            0xE6 => {
                // OUT imm8, AL
                let port = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("out {:X}h, al", port));
                return Ok(CpuStepResult::PortWrite8 {
                    port: port as u16,
                    value: self.reg(Reg8::Al),
                });
            }
            0xE7 => {
                // OUT imm8, AX
                let port = self.fetch_next_byte_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("out {:X}h, ax", port));
                return Ok(CpuStepResult::PortWrite16 {
                    port: port as u16,
                    value: self.reg(Reg16::Ax),
                });
            }
            // CALL
            0xE8 => {
                // Fetch 16-bit relative displacement
                let displacement = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("call {:X}h", displacement));
                // Push the current IP - it now points after the entire CALL instruction
                self.push_onto_stack(memory, self.ip)?;
                // Add the displacement to IP with 16-bit wrapping
                self.ip = self.ip.wrapping_add(displacement)
            }
            0xE9 => {
                // near relative JMP
                let displacement = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("jmp {:X}h", displacement));
                // Add the displacement to IP with 16-bit wrapping
                self.ip = self.ip.wrapping_add(displacement)
            }
            0xEA => {
                // JMP FAR-LABEL
                let offset = self.fetch_next_word_and_advance_ip(memory)?;
                let segment = self.fetch_next_word_and_advance_ip(memory)?;
                self.print_instruction(&format_args!("jmp {:04X}h:{:04X}h", segment, offset));
                self.jump_far(memory, FarPointer { offset, segment })?;
            }
            // JMP
            0xEB => {
                let operand = self.fetch_next_byte_and_advance_ip(memory)? as i8;
                self.print_instruction(&format_args!("jmp {:X}h", operand));
                self.ip = self.ip.wrapping_add_signed(operand as i16);
            }
            0xEC => {
                // IN AL, DX
                self.print_instruction(&format_args!("in al, dx"));
                let port = self.dx;
                return Ok(CpuStepResult::PortRead8 {
                    port: port,
                    dest: PortReadDest8::Al,
                });
            }
            0xED => {
                // IN AX, DX
                self.print_instruction(&format_args!("in ax, dx"));
                let port = self.dx;
                return Ok(CpuStepResult::PortRead16 {
                    port: port,
                    dest: PortReadDest16::Ax,
                });
            }
            0xEE => {
                // OUT DX, AL
                self.print_instruction(&format_args!("out dx, al"));
                let port = self.dx;
                return Ok(CpuStepResult::PortWrite8 {
                    port: port,
                    value: self.reg(Reg8::Al),
                });
            }
            0xEF => {
                // OUT DX, AX
                self.print_instruction(&format_args!("out dx, ax"));
                return Ok(CpuStepResult::PortWrite16 {
                    port: self.dx,
                    value: self.ax,
                });
            }
            0xF4 => {
                // HLT
                self.halted = true;
                return Ok(CpuStepResult::Continue);
            }
            0xF6 => {
                // Does many things with REG8/MEM8(, IMMED8)
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                let operand = self.read_operand(memory, &rm)?;
                match parsed.reg_field {
                    0b000 | 0b001 => {
                        // TEST R/M8, IMMED8
                        let immediate = self.fetch_next_byte_and_advance_ip(memory)?;
                        self.print_instruction(&format_args!("test {}, {:X}h", rm, immediate));
                        let result = operand & immediate;
                        self.update_logic_flags(result);
                    }
                    0b010 => {
                        // NOT r/m8
                        self.print_instruction(&format_args!("not {}", rm));
                        let result = !operand;
                        self.write_operand(memory, &rm, result)?;
                    }
                    0b011 => {
                        // NEG r/m8
                        self.print_instruction(&format_args!("neg {}", rm));
                        let result = self.subtract8(0, operand, false);
                        self.write_operand(memory, &rm, result)?;
                    }
                    0b100 => {
                        // MUL R/M8 (AX := AL * r/m8).
                        self.print_instruction(&format_args!("mul {}", rm));
                        let al = self.reg(Reg8::Al);
                        let value = (al as u16) * (operand as u16);
                        self.ax = value;
                        let upper_half_non_zero = value >> 8 != 0;
                        self.set_flag(Flag::Carry, upper_half_non_zero);
                        self.set_flag(Flag::Overflow, upper_half_non_zero);
                    }
                    0b101 => {
                        // IMUL r/m 8
                        self.print_instruction(&format_args!("imul {}", rm));
                        let result = (self.ax as i8 as i16) * (operand as i8 as i16);
                        self.set_reg(Reg8::Al, result as u8);
                        self.set_reg(Reg8::Ah, (result >> 8) as u8);
                        let upper_half_non_zero = !(-128..=127).contains(&result);
                        self.set_flag(Flag::Carry, upper_half_non_zero);
                        self.set_flag(Flag::Overflow, upper_half_non_zero);
                    }
                    0b110 => {
                        // DIV R/M8 (divide AX by r/m8, AL := quotient, AH := remainder)
                        self.print_instruction(&format_args!("div {}", rm));
                        let ax = self.reg(Reg16::Ax);
                        let operand = operand as u16;
                        if operand == 0 {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let quotient = ax / operand;
                        let remainder = ax % operand;
                        if quotient > 0xFF {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        self.set_reg(Reg8::Al, quotient as u8);
                        self.set_reg(Reg8::Ah, remainder as u8);
                    }
                    0b111 => {
                        // IDIV r/m8
                        self.print_instruction(&format_args!("idiv {}", rm));
                        let dividend = self.ax as i16 as i32;
                        let divisor = operand as i8 as i32;
                        if divisor == 0 {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let quotient = dividend / divisor;
                        let remainder = dividend % divisor;
                        let min_quotient = match self.model {
                            CpuModel::I8088 => -127,
                            CpuModel::I80286 => -128,
                        };
                        if !(min_quotient..=127).contains(&quotient) {
                            return Ok(self.fault(0, context.start_ip));
                        };
                        self.set_reg(Reg8::Al, quotient as u8);
                        self.set_reg(Reg8::Ah, remainder as u8);
                    }
                    _ => return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field)),
                };
            }
            0xF7 => {
                // Does a lot of things! on REG16/MEM16 (and on IMMED16 for TEST only)
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                let operand = self.read_operand(memory, &rm)?;
                match parsed.reg_field {
                    0b000 | 0b001 => {
                        // TEST r/m 16, imm16
                        let immediate = self.fetch_next_word_and_advance_ip(memory)?;
                        self.print_instruction(&format_args!("test {}, {:X}h", rm, immediate));
                        let result = operand & immediate;
                        self.update_logic_flags(result);
                    }
                    0b010 => {
                        // NOT r/m16
                        self.print_instruction(&format_args!("not {}", rm));
                        let result = !operand;
                        self.write_operand(memory, &rm, result)?;
                    }
                    0b011 => {
                        // NEG r/m 16
                        self.print_instruction(&format_args!("neg {}", rm));
                        let result = self.subtract16(0, operand, false);
                        self.write_operand(memory, &rm, result)?;
                    }
                    0b100 => {
                        // MUL r/m 16
                        self.print_instruction(&format_args!("mul {}", rm));
                        let ax = self.reg(Reg16::Ax);
                        let value = (ax as u32) * (operand as u32);
                        self.dx = (value >> 16) as u16; // dx has the upper half
                        self.ax = (value & 0xFFFF) as u16; // ax holds the lower half
                        let upper_half_non_zero = self.dx != 0;
                        self.set_flag(Flag::Carry, upper_half_non_zero);
                        self.set_flag(Flag::Overflow, upper_half_non_zero);
                    }
                    0b101 => {
                        // IMUL r/m 16
                        self.print_instruction(&format_args!("imul {}", rm));
                        let result = (self.ax as i16 as i32) * (operand as i16 as i32);
                        self.ax = result as u16;
                        self.dx = (result >> 16) as u16;
                        let overflow = !(-32768..=32767).contains(&result);
                        self.set_flag(Flag::Carry, overflow);
                        self.set_flag(Flag::Overflow, overflow);
                    }
                    0b110 => {
                        // DIV r/m 16
                        self.print_instruction(&format_args!("div {}", rm));
                        let dx = self.reg(Reg16::Dx);
                        let ax = self.reg(Reg16::Ax);
                        let lhs = ((dx as u32) << 16) + (ax as u32);
                        if operand == 0 {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let quotient = lhs / operand as u32;
                        if quotient > 0xFFFF {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let remainder = lhs % operand as u32;
                        self.ax = quotient as u16;
                        self.dx = remainder as u16;
                    }
                    0b111 => {
                        // IDIV r/m 16
                        self.print_instruction(&format_args!("idiv {}", rm));
                        let dx = self.reg(Reg16::Dx);
                        let ax = self.reg(Reg16::Ax);
                        let dividend = (((dx as u32) << 16) | ax as u32) as i32 as i64;
                        let divisor = operand as i16 as i64;
                        if divisor == 0 {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let quotient = dividend / divisor;
                        let min_quotient = match self.model {
                            CpuModel::I8088 => -32767,
                            CpuModel::I80286 => -32768,
                        };
                        if !(min_quotient..=32767).contains(&quotient) {
                            return Ok(self.fault(0, context.start_ip));
                        }
                        let remainder = dividend % divisor;
                        self.ax = quotient as u16;
                        self.dx = remainder as u16;
                    }
                    _ => return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field)),
                }
            }
            // Flag operations
            0xF5 => {
                // CMC
                self.print_instruction(&format_args!("cmc"));
                self.set_flag(Flag::Carry, !self.flag(Flag::Carry));
            }
            0xF8 => {
                // CLC
                self.print_instruction(&format_args!("clc"));
                self.set_flag(Flag::Carry, false);
            }
            0xF9 => {
                // STC
                self.print_instruction(&format_args!("stc"));
                self.set_flag(Flag::Carry, true);
            }
            0xFA => {
                // CLI
                self.print_instruction(&format_args!("cli"));
                self.set_flag(Flag::InterruptEnable, false);
            }
            0xFB => {
                // STI
                // TODO: When hardware IRQs are implemented, defer maskable interrupt delivery
                // until after the next instruction.
                self.print_instruction(&format_args!("sti"));
                self.set_flag(Flag::InterruptEnable, true);
            }
            0xFC => {
                // CLD
                self.print_instruction(&format_args!("cld"));
                self.set_flag(Flag::Direction, false);
            }
            0xFD => {
                // STD
                self.print_instruction(&format_args!("std"));
                self.set_flag(Flag::Direction, true);
            }
            // INC r/m8 or DEC r/m8
            0xFE => {
                let operand = self.fetch_next_byte_and_advance_ip(memory)?;
                let parsed = parse_mod_rm(operand);
                let is_inc = match parsed.reg_field {
                    0 => true,
                    1 => false,
                    _ => return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field)),
                };
                let rm = self.decode_rm_operand::<Reg8>(memory, &parsed, segment_override)?;
                self.print_instruction(&format_args!(
                    "{} {}",
                    if is_inc { "inc" } else { "dec" },
                    rm
                ));
                let old_value = self.read_operand(memory, &rm)?;
                let new_value = (old_value as i8).wrapping_add(if is_inc { 1 } else { -1 }) as u8;
                self.write_operand(memory, &rm, new_value)?;

                self.set_result_flags(new_value);
                if is_inc {
                    // Signed overflow: 0x7F became 0x80, meaning +127 became -128
                    self.set_flag(Flag::Overflow, old_value == 0x7F);
                    // Was original low nibble 0b1111
                    self.set_flag(Flag::AuxiliaryCarry, old_value & 0xF == 0xF);
                } else {
                    // decrement
                    // Overflow: 0x80 became 0x7F, meaning -128 became +127
                    self.set_flag(Flag::Overflow, old_value == 0x80);
                    // Did decrementing borrowing into lower nibble (was it 0)
                    self.set_flag(Flag::AuxiliaryCarry, old_value & 0x0F == 0);
                }
            }
            0xFF => {
                // Does a lot of things! on MEM16 and R/M16
                let parsed = parse_mod_rm(self.fetch_next_byte_and_advance_ip(memory)?);
                let rm = self.decode_rm_operand::<Reg16>(memory, &parsed, segment_override)?;
                match parsed.reg_field {
                    0b000 => {
                        // INC r/m 16
                        self.print_instruction(&format_args!("inc {}", rm));
                        let carry = self.flag(Flag::Carry);
                        let operand = self.read_operand(memory, &rm)?;
                        let new_value = self.add16(operand, 1, false);
                        // Must preserve carry
                        self.set_flag(Flag::Carry, carry);
                        self.write_operand(memory, &rm, new_value)?;
                    }
                    0b001 => {
                        // DEC r/m 16
                        self.print_instruction(&format_args!("dec {}", rm));
                        let carry = self.flag(Flag::Carry);
                        let operand = self.read_operand(memory, &rm)?;
                        let new_value = self.subtract16(operand, 1, false);
                        // Must preserve carry
                        self.set_flag(Flag::Carry, carry);
                        self.write_operand(memory, &rm, new_value)?;
                    }
                    0b010 => {
                        // CALL R/M16 (intrasegment)
                        self.print_instruction(&format_args!("call {}", rm));
                        let target_ip = self.read_operand(memory, &rm)?;
                        self.push_onto_stack(memory, self.ip)?;
                        self.ip = target_ip;
                    }
                    0b011 => {
                        // CALL MEM16 (intersegment)
                        self.print_instruction(&format_args!("call {}", rm));
                        let RegisterOrMemoryOperand::Memory(seg_reg, mem_addr) = rm else {
                            return Err(CpuError::UnsupportedRmField(parsed.rm_field));
                        };
                        let pointer = self.read_far_pointer(memory, seg_reg, mem_addr)?;
                        self.call_far(memory, pointer)?;
                    }
                    0b100 => {
                        // JMP R/M16 (intra)
                        self.print_instruction(&format_args!("jmp {}", rm));
                        self.ip = self.read_operand(memory, &rm)?;
                    }
                    0b101 => {
                        // JMP MEM16 (intersegment)
                        let RegisterOrMemoryOperand::Memory(seg_reg, mem_addr) = rm else {
                            return Err(CpuError::UnsupportedRmField(parsed.rm_field));
                        };
                        let pointer = self.read_far_pointer(memory, seg_reg, mem_addr)?;
                        self.print_instruction(&format_args!(
                            "jmp far {:04X}h:{:04X}h",
                            pointer.segment, pointer.offset
                        ));
                        self.jump_far(memory, pointer)?;
                    }
                    0b110 | 0b111 => {
                        // PUSH r/m16
                        self.print_instruction(&format_args!("push {}", rm));
                        let value = match rm {
                            RegisterOrMemoryOperand::Register(Reg16::Sp)
                                if self.model == CpuModel::I8088 =>
                            {
                                // 8086/8088 hardware quirk for PUSH SP
                                self.sp.wrapping_sub(2)
                            }
                            _ => self.read_operand(memory, &rm)?,
                        };
                        self.push_onto_stack(memory, value)?;
                    }
                    _ => return Err(CpuError::UnsupportedRegisterField(opcode, parsed.reg_field)),
                };
            }
            _ => return Err(CpuError::UnsupportedInstruction(opcode)),
        }

        Ok(CpuStepResult::Continue)
    }

    #[must_use]
    pub(crate) fn fault(&mut self, vector: u8, start_ip: u16) -> CpuStepResult {
        if self.model == CpuModel::I80286 {
            self.ip = start_ip;
        }

        CpuStepResult::Interrupt {
            vector,
            restart_ip: start_ip,
        }
    }

    pub(crate) fn read_far_pointer(
        &self,
        memory: &[u8],
        segment_reg: SegmentReg,
        offset_addr: u16,
    ) -> Result<FarPointer, CpuError> {
        let offset = self.read_memory(memory, MemoryAccess::Read, segment_reg, offset_addr)?;
        let second_offset = if self.model == CpuModel::I8088 {
            offset_addr.wrapping_add(2)
        } else {
            offset_addr
                .checked_add(2)
                .ok_or_else(|| CpuFault::GeneralProtection(0))?
        };
        let segment = self.read_memory(memory, MemoryAccess::Read, segment_reg, second_offset)?;
        Ok(FarPointer { segment, offset })
    }

    pub(crate) fn load_segment_reg(
        &mut self,
        memory: &mut [u8],
        dest_segment: SegmentReg,
        value: u16,
    ) -> Result<(), CpuError> {
        match (self.is_protected_mode(), dest_segment) {
            (true, SegmentReg::Ds | SegmentReg::Es) => {
                let state = if let Some(descriptor) = self.validate_ds_es_load(memory, value)? {
                    self.mark_descriptor_accessed(memory, value)?;
                    SegmentState::from_descriptor(value, descriptor)
                } else {
                    SegmentState::from_null_segment(value)
                };
                self.set_segment_state(dest_segment, state);
            }
            (true, SegmentReg::Ss) => {
                let descriptor = self.validate_ss_load(memory, value, self.cpl)?;
                self.mark_descriptor_accessed(memory, value)?;
                let state = SegmentState::from_descriptor(value, descriptor);
                self.set_segment_state(dest_segment, state);
            }
            _ => self.set_real_mode_segment(dest_segment, value),
        }
        Ok(())
    }

    pub(crate) fn validate_stack_span(&self, offset: u16, size: u32) -> Result<(), CpuFault> {
        let Some(cache) = self.ss.cache.as_ref() else {
            return Err(CpuFault::GeneralProtection(0));
        };

        let last_offset = u32::from(offset) + size - 1;
        let within_limit = if cache.is_expand_down_data() {
            offset > cache.limit && last_offset <= 0xFFFF
        } else {
            last_offset <= u32::from(cache.limit)
        };
        if !within_limit {
            return Err(CpuFault::StackSegment(0));
        }

        Ok(())
    }

    fn jump_far(&mut self, memory: &[u8], target: FarPointer) -> Result<(), CpuError> {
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

    fn call_far(&mut self, memory: &mut [u8], target: FarPointer) -> Result<(), CpuError> {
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

    fn pop_segment_reg(&mut self, memory: &mut [u8], dest: SegmentReg) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            self.validate_stack_span(self.sp, 2)?;
        }
        let value: u16 = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp)?;
        self.load_segment_reg(memory, dest, value)?;
        self.sp = self.sp.wrapping_add(2);
        Ok(())
    }

    fn return_far(&mut self, memory: &mut [u8], cleanup_bytes: u16) -> Result<(), CpuError> {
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
}
