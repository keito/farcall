use crate::memory::{
    MemoryError, PhysAddr, read_buffer, read_byte, validate_buffer, write_buffer, write_byte,
};
use crate::registers::{GeneralReg, Reg8, Reg16, SegmentReg};
use core::fmt::{self, Debug};
use mod_rm::{RegisterOrMemoryOperand, parse_mod_rm};
use protected_mode::SegmentDescriptor;
use std::fmt::Display;
use std::iter::zip;
use thiserror::Error;
pub(crate) use value::CpuValue;

mod common;
mod control_transfer;
mod data_transfer;
mod i80286;
mod i8088;
mod mod_rm;
mod protected_mode;
mod value;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) struct Cpu {
    pub(crate) ax: u16,
    pub(crate) bx: u16,
    pub(crate) cx: u16,
    pub(crate) dx: u16,
    pub(crate) si: u16,
    pub(crate) di: u16,
    pub(crate) sp: u16,
    pub(crate) bp: u16,
    pub(crate) ip: u16,
    pub(crate) cs: SegmentState,
    pub(crate) ds: SegmentState,
    pub(crate) es: SegmentState,
    pub(crate) ss: SegmentState,
    pub(crate) msw: u16,
    pub(crate) cpl: u8,
    pub(crate) gdtr: DescriptorTableRegister,
    pub(crate) ldtr: SegmentState,
    pub(crate) idtr: DescriptorTableRegister,
    pub(crate) tr: SegmentState,
    pub(crate) flags: u16,
    pub(crate) halted: bool,
    pub(crate) model: CpuModel,
    pub(crate) instruction_bytes: Vec<u8>,
    pub(crate) instruction_fetch_wrapped: bool,
    pub(crate) verbosity: u8,
}

#[derive(Error, Debug)]
pub(crate) enum CpuError {
    #[error("Unsupported instruction: {0:02X}h")]
    UnsupportedInstruction(u8),
    #[error("Unsupported opcode escape: 0Fh {0:02X}h")]
    UnsupportedOpcodeEscape(u8),
    #[error("Unsupported mod field: {0}")]
    UnsupportedModField(u8),
    #[error("Invalid register value: {0}")]
    InvalidRegisterValue(u8),
    #[error("Unsupported r/m field: {0}")]
    UnsupportedRmField(u8),
    #[error("Unsupported ModRm register field in {0:02X}h: {1} ({1:b})")]
    UnsupportedRegisterField(u8, u8),
    #[error("Memory Error: {0}")]
    MemoryError(#[from] MemoryError),
    #[error("Unsupported ALU operation: {0}")]
    UnsupportedAluOp(u8),
    #[error("Unsupported shift operation: {0}")]
    UnsupportedShiftOp(u8),
    #[error(transparent)]
    Fault(#[from] CpuFault),
}

#[derive(Error, Debug)]
pub(crate) enum CpuFault {
    #[error("BOUND Range Exceeded")]
    BoundRangeExceeded,
    #[error("Divide Error")]
    DivideError,
    #[error("Invalid Task State Segment (error code: {0:#06X})")]
    InvalidTSS(u16),
    #[error("Segmented access fault (error code: {0:#06X})")]
    GeneralProtection(u16),
    #[error("Segment not present (error code: {0:#06X})")]
    SegmentNotPresent(u16),
    #[error("Stack Segment Fault (error code: {0:#06X})")]
    StackSegment(u16),
    #[error("Undefined Opcode")]
    UndefinedOpcode,
}

impl CpuFault {
    pub(crate) fn vector(&self) -> u8 {
        match self {
            Self::DivideError => 0,
            Self::BoundRangeExceeded => 5,
            Self::UndefinedOpcode => 6,
            Self::InvalidTSS(_) => 10,
            Self::SegmentNotPresent(_) => 11,
            Self::StackSegment(_) => 12,
            Self::GeneralProtection(_) => 13,
        }
    }

    pub(crate) fn error_code(&self) -> Option<u16> {
        match self {
            Self::GeneralProtection(error_code) => Some(*error_code),
            Self::StackSegment(error_code) => Some(*error_code),
            Self::SegmentNotPresent(error_code) => Some(*error_code),
            Self::InvalidTSS(error_code) => Some(*error_code),
            _ => None,
        }
    }
}

pub(crate) enum PortReadDest8 {
    Al,
    Memory(PhysAddr),
}

pub(crate) enum PortReadDest16 {
    Ax,
    Memory(PhysAddr),
}

#[allow(dead_code)]
pub(crate) enum CpuStepResult {
    Continue,
    Fault { fault: CpuFault, restart_ip: u16 },
    Interrupt { vector: u8, restart_ip: u16 },
    PortRead8 { port: u16, dest: PortReadDest8 },
    PortWrite8 { port: u16, value: u8 },
    PortRead16 { port: u16, dest: PortReadDest16 },
    PortWrite16 { port: u16, value: u16 },
}

#[derive(Clone, Copy)]
pub(crate) enum Flag {
    Carry = 0,           // CF
    Parity = 2,          // PF
    AuxiliaryCarry = 4,  // AF
    Zero = 6,            // ZF
    Sign = 7,            // SF
    Overflow = 11,       // OF
    InterruptEnable = 9, // IF
    Direction = 10,      // DF
    Trap = 8,            // TF
    NestedTask = 14,     // NT
}

#[derive(PartialEq, Eq)]
pub(crate) enum CpuModel {
    I8088,
    I80286,
}

pub(crate) struct InstructionContext {
    start_ip: u16,
    segment_override: Option<SegmentReg>,
    rep_prefix: Option<u8>,
}

pub(crate) struct DescriptorTableRegister {
    base: u32, // 24-bit physical address
    limit: u16,
}

pub(crate) struct SegmentState {
    value: u16,
    cache: Option<SegmentDescriptor>,
}

impl SegmentState {
    pub(crate) fn from_real_mode_value(value: u16) -> SegmentState {
        SegmentState {
            value,
            cache: Some(SegmentDescriptor {
                base: u32::from(value) << 4,
                limit: 0xFFFF,
                access: 0x93, // Present, writable data
            }),
        }
    }

    pub(crate) fn from_descriptor(value: u16, descriptor: SegmentDescriptor) -> SegmentState {
        SegmentState {
            value,
            cache: Some(descriptor),
        }
    }

    pub(crate) fn from_null_segment(value: u16) -> SegmentState {
        SegmentState { value, cache: None }
    }
}

enum MemoryAccess {
    Read,
    Write,
    Fetch,
}

pub(crate) struct FarPointer {
    pub(crate) segment: u16,
    pub(crate) offset: u16,
}

impl Cpu {
    pub(crate) fn new(model: CpuModel, verbosity: u8) -> Self {
        let mut cpu = Cpu {
            ax: 0x0,
            bx: 0x0,
            cx: 0x0,
            dx: 0x0,
            si: 0x0,
            di: 0x0,
            sp: 0x0,
            bp: 0x0,
            ip: 0x0,
            cs: SegmentState::from_real_mode_value(0),
            ds: SegmentState::from_real_mode_value(0),
            es: SegmentState::from_real_mode_value(0),
            ss: SegmentState::from_real_mode_value(0),
            msw: 0xFFF0,
            cpl: 0,
            gdtr: DescriptorTableRegister { base: 0, limit: 0 },
            ldtr: SegmentState::from_null_segment(0),
            idtr: DescriptorTableRegister {
                base: 0,
                limit: 0x03FF,
            },
            tr: SegmentState::from_null_segment(0),
            flags: 0,
            halted: false,
            instruction_bytes: vec![],
            instruction_fetch_wrapped: false,
            model,
            verbosity,
        };
        cpu.flags = cpu.normalize_flags(0);
        cpu
    }

    pub(crate) fn set_flag(&mut self, flag: Flag, value: bool) {
        let mask = 1 << (flag as u8);
        self.flags = (self.flags & !mask) | ((value as u16) << (flag as u8));
    }

    pub(crate) fn flag(&self, flag: Flag) -> bool {
        let mask = 1 << (flag as u8);
        self.flags & mask != 0
    }

    pub(crate) fn iopl(&self) -> u8 {
        ((self.flags & 0x3000) >> 12) as u8
    }

    pub(crate) fn set_reg8(&mut self, reg: Reg8, value: u8) {
        match reg {
            Reg8::Al => self.ax = (self.ax & 0xFF00) | value as u16,
            Reg8::Bl => self.bx = (self.bx & 0xFF00) | value as u16,
            Reg8::Cl => self.cx = (self.cx & 0xFF00) | value as u16,
            Reg8::Dl => self.dx = (self.dx & 0xFF00) | value as u16,
            Reg8::Ah => self.ax = (self.ax & 0x00FF) | ((value as u16) << 8),
            Reg8::Bh => self.bx = (self.bx & 0x00FF) | ((value as u16) << 8),
            Reg8::Ch => self.cx = (self.cx & 0x00FF) | ((value as u16) << 8),
            Reg8::Dh => self.dx = (self.dx & 0x00FF) | ((value as u16) << 8),
        }
    }

    pub(crate) fn reg8(&self, reg: Reg8) -> u8 {
        (match reg {
            Reg8::Al => self.ax,
            Reg8::Bl => self.bx,
            Reg8::Cl => self.cx,
            Reg8::Dl => self.dx,
            Reg8::Ah => self.ax >> 8,
            Reg8::Bh => self.bx >> 8,
            Reg8::Ch => self.cx >> 8,
            Reg8::Dh => self.dx >> 8,
        }) as u8
    }

    pub(crate) fn set_real_mode_segment(&mut self, reg: SegmentReg, value: u16) {
        match reg {
            SegmentReg::Es => self.es = SegmentState::from_real_mode_value(value),
            SegmentReg::Cs => self.cs = SegmentState::from_real_mode_value(value),
            SegmentReg::Ss => self.ss = SegmentState::from_real_mode_value(value),
            SegmentReg::Ds => self.ds = SegmentState::from_real_mode_value(value),
        }
    }

    pub(crate) fn set_segment_state(&mut self, reg: SegmentReg, value: SegmentState) {
        match reg {
            SegmentReg::Es => self.es = value,
            SegmentReg::Cs => self.cs = value,
            SegmentReg::Ss => self.ss = value,
            SegmentReg::Ds => self.ds = value,
        }
    }

    pub(crate) fn segment_reg(&self, reg: SegmentReg) -> u16 {
        match reg {
            SegmentReg::Es => self.es.value,
            SegmentReg::Cs => self.cs.value,
            SegmentReg::Ss => self.ss.value,
            SegmentReg::Ds => self.ds.value,
        }
    }

    pub(crate) fn set_reg16(&mut self, reg: Reg16, value: u16) {
        match reg {
            Reg16::Ax => self.ax = value,
            Reg16::Cx => self.cx = value,
            Reg16::Dx => self.dx = value,
            Reg16::Bx => self.bx = value,
            Reg16::Sp => self.sp = value,
            Reg16::Bp => self.bp = value,
            Reg16::Si => self.si = value,
            Reg16::Di => self.di = value,
        }
    }

    pub(crate) fn reg16(&self, reg: Reg16) -> u16 {
        match reg {
            Reg16::Ax => self.ax,
            Reg16::Cx => self.cx,
            Reg16::Dx => self.dx,
            Reg16::Bx => self.bx,
            Reg16::Sp => self.sp,
            Reg16::Bp => self.bp,
            Reg16::Si => self.si,
            Reg16::Di => self.di,
        }
    }

    pub(crate) fn reg<R: GeneralReg>(&self, reg: R) -> R::Value {
        reg.get(self)
    }

    pub(crate) fn set_reg<R: GeneralReg>(&mut self, reg: R, value: R::Value) {
        reg.set(self, value)
    }

    fn read_operand<R: GeneralReg + Copy>(
        &self,
        memory: &[u8],
        operand: &RegisterOrMemoryOperand<R>,
    ) -> Result<R::Value, CpuError> {
        let value = match operand {
            RegisterOrMemoryOperand::Memory(seg_reg, addr) => {
                self.read_memory(memory, MemoryAccess::Read, *seg_reg, *addr)?
            }
            RegisterOrMemoryOperand::Register(reg) => self.reg(*reg),
        };
        Ok(value)
    }

    fn write_operand<R: GeneralReg + Copy>(
        &mut self,
        memory: &mut [u8],
        operand: &RegisterOrMemoryOperand<R>,
        value: R::Value,
    ) -> Result<(), CpuError> {
        match operand {
            RegisterOrMemoryOperand::Memory(seg_reg, addr) => {
                self.write_memory(memory, *seg_reg, *addr, value)?;
            }
            RegisterOrMemoryOperand::Register(reg) => self.set_reg(*reg, value),
        };
        Ok(())
    }

    fn update_logic_flags<V: CpuValue>(&mut self, result: V) {
        self.set_flag(Flag::Carry, false);
        self.set_flag(Flag::Overflow, false);
        self.set_result_flags(result);
    }

    /// Fetch, decode, and execute one instruction
    pub(crate) fn step(&mut self, memory: &mut [u8]) -> Result<CpuStepResult, CpuError> {
        if self.halted {
            return Ok(CpuStepResult::Continue);
        }

        self.instruction_bytes.clear();
        self.instruction_fetch_wrapped = false;
        let instruction_ip = self.ip;

        let result = || -> Result<CpuStepResult, CpuError> {
            let mut byte;
            let mut segment_override = None;
            let mut rep_prefix = None;

            loop {
                byte = self.fetch_next_byte_and_advance_ip(memory)?;

                // Check for segment override prefix
                let prefix_segment = match byte {
                    0x2E => Some(SegmentReg::Cs),
                    0x26 => Some(SegmentReg::Es),
                    0x36 => Some(SegmentReg::Ss),
                    0x3E => Some(SegmentReg::Ds),
                    _ => None,
                };
                if let Some(seg) = prefix_segment {
                    segment_override = Some(seg);
                    continue;
                }

                // Check for REPE/REPNE prefix
                if byte == 0xF2 || byte == 0xF3 {
                    rep_prefix = Some(byte);
                    continue;
                }

                break;
            }

            let context = InstructionContext {
                start_ip: instruction_ip,
                segment_override,
                rep_prefix,
            };

            match byte {
                0x0F | 0x60..=0x6F | 0xC0 | 0xC1 | 0xC8 | 0xC9 => match self.model {
                    CpuModel::I8088 => self.execute_8088(byte, memory, &context),
                    CpuModel::I80286 => self.execute_80286(byte, memory, &context),
                },
                _ => self.execute_common(byte, memory, &context),
            }
        }();

        if let Err(CpuError::Fault(fault)) = result {
            if self.model == CpuModel::I80286 {
                self.ip = instruction_ip;
            }
            return Ok(CpuStepResult::Fault {
                fault,
                restart_ip: instruction_ip,
            });
        }

        result
    }

    pub(crate) fn enter_fault(
        &mut self,
        memory: &mut [u8],
        fault: CpuFault,
        restart_ip: u16,
    ) -> Result<(), CpuError> {
        if self.is_protected_mode() {
            self.enter_protected_mode_interrupt(
                memory,
                fault.vector(),
                restart_ip,
                false,
                fault.error_code(),
            )?;
        } else {
            self.enter_interrupt(memory, fault.vector(), restart_ip, false)?;
        }
        Ok(())
    }

    /// On 286, `restart_ip` defines the IP to return to when the provided
    /// vector exceeds the IDTR limit. On 8088, the return address is always
    /// the current IP.
    pub(crate) fn enter_interrupt(
        &mut self,
        memory: &mut [u8],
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
        memory: &mut [u8],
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
        let address = PhysAddr::from_u32(base + u32::from(interrupt) * 4);
        let bytes = read_buffer(memory, address, 4)?;
        self.ip = u16::from_le_bytes([bytes[0], bytes[1]]);
        self.set_real_mode_segment(SegmentReg::Cs, u16::from_le_bytes([bytes[2], bytes[3]]));

        if self.ip == 0 && self.segment_reg(SegmentReg::Cs) == 0 && self.verbosity > 0 {
            eprintln!("Warning: INT {interrupt:02X}h vector points to 0000:0000");
        }

        self.halted = false;

        Ok(())
    }

    pub(crate) fn enter_protected_mode_interrupt(
        &mut self,
        memory: &mut [u8],
        vector: u8,
        return_ip: u16,
        is_software_interrupt: bool,
        error_code: Option<u16>,
    ) -> Result<(), CpuError> {
        let gate = self.validate_interrupt_gate(memory, vector, is_software_interrupt)?;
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
            let address = PhysAddr::from_u32(cached_ss.base + u32::from(candidate_sp));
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

            let address = PhysAddr::from_u32(stack_descriptor.base + u32::from(candidate_sp));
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

    fn set_result_flags<T: CpuValue>(&mut self, result: T) {
        self.set_flag(Flag::Zero, result.is_zero());
        self.set_flag(Flag::Sign, result.is_negative());
        self.set_flag(Flag::Parity, result.low_byte().count_ones() % 2 == 0);
    }

    fn push_onto_stack(&mut self, memory: &mut [u8], word: u16) -> Result<(), CpuError> {
        let new_sp = self.sp.wrapping_sub(2);
        self.write_memory(memory, SegmentReg::Ss, new_sp, word)?;
        self.sp = new_sp;
        Ok(())
    }

    fn pop_from_stack(&mut self, memory: &[u8]) -> Result<u16, CpuError> {
        let value = self.read_memory(memory, MemoryAccess::Read, SegmentReg::Ss, self.sp)?;
        self.sp = self.sp.wrapping_add(2);
        Ok(value)
    }

    fn segment_limit_fault(&self, segment: SegmentReg) -> CpuFault {
        if self.is_protected_mode() && matches!(segment, SegmentReg::Ss) {
            CpuFault::StackSegment(0)
        } else {
            CpuFault::GeneralProtection(0)
        }
    }

    fn resolve_segment_descriptor(
        &self,
        access: MemoryAccess,
        segment: SegmentReg,
        offset: u16,
        size: usize,
    ) -> Result<&SegmentDescriptor, CpuError> {
        let state = match segment {
            SegmentReg::Cs => &self.cs,
            SegmentReg::Ds => &self.ds,
            SegmentReg::Ss => &self.ss,
            SegmentReg::Es => &self.es,
        };

        let Some(cache) = state.cache.as_ref() else {
            return Err(CpuFault::GeneralProtection(0).into());
        };

        if self.model == CpuModel::I80286 {
            // Reject words that cross the boundary at 0xFFFF
            let last_offset = u32::from(offset) + size as u32 - 1;
            if last_offset > 0xFFFF {
                return Err(self.segment_limit_fault(segment).into());
            }

            // Limit and permission checks
            let within_limit = if cache.is_expand_down_data() {
                offset > cache.limit
            } else {
                last_offset <= u32::from(cache.limit)
            };
            if !within_limit {
                return Err(self.segment_limit_fault(segment).into());
            }

            if !cache.can_access(access) {
                return Err(CpuFault::GeneralProtection(0).into());
            }
        }

        Ok(cache)
    }

    fn read_memory<T: CpuValue>(
        &self,
        memory: &[u8],
        access: MemoryAccess,
        segment: SegmentReg,
        offset: u16,
    ) -> Result<T, CpuError> {
        let cache = self.resolve_segment_descriptor(access, segment, offset, T::BYTE_LEN)?;

        let mut bytes = [0u8; 2];
        for (i, byte) in bytes[..T::BYTE_LEN].iter_mut().enumerate() {
            let byte_offset = offset.wrapping_add(i as u16);
            let address = PhysAddr::from_u32(cache.base + u32::from(byte_offset));
            *byte = read_byte(memory, address)?;
        }
        Ok(T::from_le_bytes(&bytes[..T::BYTE_LEN]))
    }

    fn write_memory<T: CpuValue>(
        &self,
        memory: &mut [u8],
        segment: SegmentReg,
        offset: u16,
        value: T,
    ) -> Result<(), CpuError> {
        let cache =
            self.resolve_segment_descriptor(MemoryAccess::Write, segment, offset, T::BYTE_LEN)?;

        let bytes = value.to_le_bytes();

        for i in 0..T::BYTE_LEN {
            let byte_offset = offset.wrapping_add(i as u16);
            let address = PhysAddr::from_u32(cache.base + u32::from(byte_offset));
            let Some(_) = memory.get(address.as_usize()) else {
                return Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(
                    format!("Out of bound memory write: {address:#X}"),
                )));
            };
        }

        for (i, &byte) in bytes.as_ref().iter().enumerate() {
            let byte_offset = offset.wrapping_add(i as u16);
            let address = PhysAddr::from_u32(cache.base + u32::from(byte_offset));
            write_byte(memory, address, byte)?;
        }
        Ok(())
    }

    fn fetch_next_byte_and_advance_ip(&mut self, memory: &[u8]) -> Result<u8, CpuError> {
        // If the instruction fetch previously wrapped, we generate a fault on the 286
        if self.model == CpuModel::I80286 && self.instruction_fetch_wrapped {
            return Err(CpuFault::GeneralProtection(0).into());
        }

        let byte = self.read_memory(memory, MemoryAccess::Fetch, SegmentReg::Cs, self.ip)?;

        if self.verbosity > 1 {
            self.instruction_bytes.push(byte);
        }

        self.ip = self.ip.wrapping_add(1);
        if self.model == CpuModel::I80286 && self.ip == 0 {
            self.instruction_fetch_wrapped = true;
        }
        Ok(byte)
    }

    fn fetch_next_word_and_advance_ip(&mut self, memory: &[u8]) -> Result<u16, CpuError> {
        // The next byte is the low-order byte (little endian)
        let lob = self.fetch_next_byte_and_advance_ip(memory)?;
        // The next byte is the high-order byte
        let hob = self.fetch_next_byte_and_advance_ip(memory)?;

        Ok(u16::from_le_bytes([lob, hob]))
    }

    /// Implements shared functionality for subtracting an 8-bit rhs
    /// from an 8-bit lhs and setting the correct flags.
    fn subtract8(&mut self, lhs: u8, rhs: u8, borrow_in: bool) -> u8 {
        let new_rhs = rhs as u16 + borrow_in as u16;
        let wide_lhs = lhs as u16;
        let result = wide_lhs.wrapping_sub(new_rhs) as u8;

        // Carry flag: did subtraction require a borrow?
        self.set_flag(Flag::Carry, wide_lhs < new_rhs);
        // Overflow: (1) old_reg and operand have different signs, AND
        // (2) the result's sign differs from old_reg's sign
        self.set_flag(
            Flag::Overflow,
            ((lhs & 0x80) != (rhs & 0x80)) && ((result & 0x80) != (lhs & 0x80)),
        );
        self.set_flag(
            Flag::AuxiliaryCarry,
            (wide_lhs & 0x0F) < ((rhs & 0x0F) + borrow_in as u8) as u16,
        );
        self.set_result_flags(result);

        result
    }

    fn subtract16(&mut self, lhs: u16, rhs: u16, borrow_in: bool) -> u16 {
        let new_rhs = rhs as u32 + borrow_in as u32;
        let wide_lhs = lhs as u32;
        let result = wide_lhs.wrapping_sub(new_rhs) as u16;

        // Carry flag: did subtraction require a borrow?
        self.set_flag(Flag::Carry, wide_lhs < new_rhs);
        // Overflow: (1) old_reg and operand have different signs, AND
        // (2) the result's sign differs from old_reg's sign
        self.set_flag(
            Flag::Overflow,
            ((lhs & 0x8000) != (rhs & 0x8000)) && ((result & 0x8000) != (lhs & 0x8000)),
        );
        self.set_flag(
            Flag::AuxiliaryCarry,
            (wide_lhs & 0x0F) < ((rhs & 0x0F) + borrow_in as u16) as u32,
        );
        self.set_result_flags(result);

        result
    }

    fn add8(&mut self, lhs: u8, rhs: u8, carry_in: bool) -> u8 {
        let big_result = lhs as u16 + rhs as u16 + carry_in as u16;
        let result = big_result as u8;

        self.set_flag(Flag::Carry, big_result > 0xFF);
        // Overflow: operands have the same signs AND the result's sign differs
        self.set_flag(
            Flag::Overflow,
            ((lhs & 0x80) == (rhs & 0x80)) && ((result & 0x80) != (lhs & 0x80)),
        );
        self.set_flag(
            Flag::AuxiliaryCarry,
            (lhs & 0x0F) + (rhs & 0x0F) + carry_in as u8 > 0x0F,
        );
        self.set_result_flags(result);

        result
    }

    fn add16(&mut self, lhs: u16, rhs: u16, carry_in: bool) -> u16 {
        let big_result = lhs as u32 + rhs as u32 + carry_in as u32;
        let result = big_result as u16;

        self.set_flag(Flag::Carry, big_result > 0xFFFF);
        // Overflow: operands have the same signs AND the result's sign differs
        self.set_flag(
            Flag::Overflow,
            ((lhs & 0x8000) == (rhs & 0x8000)) && ((result & 0x8000) != (lhs & 0x8000)),
        );
        self.set_flag(
            Flag::AuxiliaryCarry,
            (lhs & 0x0F) + (rhs & 0x0F) + carry_in as u16 > 0x0F,
        );
        self.set_result_flags(result);

        result
    }

    fn inc16(&mut self, reg: Reg16) {
        self.print_instruction(&format_args!("inc {}", reg));
        let old_value = self.reg(reg);
        let new_value = old_value.wrapping_add(1);
        self.set_reg(reg, new_value);
        // Signed overflow: 0x7FFF became 0x8000, meaning +32767 became -32768
        self.set_flag(Flag::Overflow, old_value == 0x7FFF);
        // Was original low nibble 0b1111
        self.set_flag(Flag::AuxiliaryCarry, old_value & 0xF == 0xF);
        self.set_result_flags(new_value);
    }

    fn dec16(&mut self, reg: Reg16) {
        self.print_instruction(&format_args!("dec {}", reg));
        let old_value = self.reg(reg);
        let new_value = old_value.wrapping_sub(1);
        self.set_reg(reg, new_value);
        // Overflow: 0x8000 became 0x7FFF, meaning -32768 became +32767
        self.set_flag(Flag::Overflow, old_value == 0x8000);
        // Did decrementing borrowing into lower nibble (was it 0)
        self.set_flag(Flag::AuxiliaryCarry, old_value & 0x0F == 0);
        self.set_result_flags(new_value);
    }

    fn alu8(&mut self, op: AluOp, lhs: u8, rhs: u8) -> u8 {
        match op {
            AluOp::Add => self.add8(lhs, rhs, false),
            AluOp::Or => {
                let result = lhs | rhs;
                self.update_logic_flags(result);
                result
            }
            AluOp::Adc => self.add8(lhs, rhs, self.flag(Flag::Carry)),
            AluOp::Sbb => self.subtract8(lhs, rhs, self.flag(Flag::Carry)),
            AluOp::And => {
                let result = lhs & rhs;
                self.update_logic_flags(result);
                result
            }
            AluOp::Sub | AluOp::Cmp => self.subtract8(lhs, rhs, false),
            AluOp::Xor => {
                let result = lhs ^ rhs;
                self.update_logic_flags(result);
                result
            }
        }
    }

    fn alu16(&mut self, op: AluOp, lhs: u16, rhs: u16) -> u16 {
        match op {
            AluOp::Add => self.add16(lhs, rhs, false),
            AluOp::Or => {
                let result = lhs | rhs;
                self.update_logic_flags(result);
                result
            }
            AluOp::Adc => self.add16(lhs, rhs, self.flag(Flag::Carry)),
            AluOp::Sbb => self.subtract16(lhs, rhs, self.flag(Flag::Carry)),
            AluOp::And => {
                let result = lhs & rhs;
                self.update_logic_flags(result);
                result
            }
            AluOp::Sub | AluOp::Cmp => self.subtract16(lhs, rhs, false),
            AluOp::Xor => {
                let result = lhs ^ rhs;
                self.update_logic_flags(result);
                result
            }
        }
    }

    fn effective_shift_count(&self, count: u8) -> u8 {
        if self.model == CpuModel::I8088 {
            count
        } else {
            // Mask to the lowest 5 bits
            count & 0x1F
        }
    }

    fn shift_op8(&mut self, op: ShiftOp, value: u8, count: u8) -> u8 {
        match op {
            ShiftOp::Rol => {
                let result = value.rotate_left(count as u32);
                let cf = (result & 1) != 0;
                self.set_flag(Flag::Carry, cf);
                self.set_flag(Flag::Overflow, ((result & 0x80) != 0) ^ cf);
                result
            }
            ShiftOp::Ror => {
                let result = value.rotate_right(count as u32);
                // Last bit rotated out (i.e., the final result's bit 7)
                self.set_flag(Flag::Carry, result & 0x80 != 0);
                // XOR of result's bits 7 and 6
                self.set_flag(Flag::Overflow, (result & 0x80 != 0) ^ (result & 0x40 != 0));
                result
            }
            ShiftOp::Rcl => {
                // Rotate 9 bits (CF,r/m byte) left count times
                let mut result = value;
                let mut carry = self.flag(Flag::Carry);
                for _ in 0..count {
                    let next_carry = result & 0x80 != 0;
                    result = (result << 1) | carry as u8;
                    carry = next_carry;
                }
                self.set_flag(Flag::Carry, carry);
                self.set_flag(Flag::Overflow, ((result & 0x80) != 0) ^ carry);
                result
            }
            ShiftOp::Rcr => {
                // Rotate 9 bits (CF,r/m byte) right count times
                let mut result = value;
                let mut carry = self.flag(Flag::Carry);
                for _ in 0..count {
                    let next_carry = result & 1 != 0;
                    result = (result >> 1) | ((carry as u8) << 7);
                    carry = next_carry;
                }
                self.set_flag(Flag::Carry, carry);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x80) != 0) ^ ((result & 0x40) != 0),
                );
                result
            }
            ShiftOp::Shl => {
                // Shift operand left by count
                let mut result = value;
                let mut last_bit_7 = false;
                for _ in 0..count {
                    last_bit_7 = (result & 0x80) != 0;
                    result = result << 1;
                }
                self.set_result_flags(result);
                // Last bit shifted out of bit 7
                self.set_flag(Flag::Carry, last_bit_7);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x80) != 0) ^ self.flag(Flag::Carry),
                );
                result
            }
            ShiftOp::Shr => {
                // Shift operand right by count
                let mut result = value;
                let mut last_bit_0 = false;
                for _ in 0..count {
                    last_bit_0 = (result & 1) != 0;
                    result >>= 1;
                }
                self.set_result_flags(result);
                // Last bit shifted out of bit 0
                self.set_flag(Flag::Carry, last_bit_0);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x80) != 0) ^ ((result & 0x40) != 0),
                );
                result
            }
            ShiftOp::Sar => {
                // Shift right by count, preserving sign bit
                let mut result = value;
                let mut carry = false;
                for _ in 0..count {
                    carry = result & 1 != 0;
                    result = ((result as i8) >> 1) as u8;
                }
                self.set_result_flags(result);
                self.set_flag(Flag::Carry, carry);
                self.set_flag(Flag::Overflow, false);
                result
            }
        }
    }

    fn shift_op16(&mut self, op: ShiftOp, value: u16, count: u8) -> u16 {
        match op {
            ShiftOp::Rol => {
                let result = value.rotate_left(count as u32);
                let cf = (result & 1) != 0;
                self.set_flag(Flag::Carry, cf);
                self.set_flag(Flag::Overflow, ((result & 0x8000) != 0) ^ cf);
                result
            }
            ShiftOp::Ror => {
                let result = value.rotate_right(count as u32);
                self.set_flag(Flag::Carry, result & 0x8000 != 0);
                self.set_flag(
                    Flag::Overflow,
                    (result & 0x8000 != 0) ^ (result & 0x4000 != 0),
                );
                result
            }
            ShiftOp::Rcl => {
                let mut result = value;
                let mut carry = self.flag(Flag::Carry);
                for _ in 0..count {
                    let next_carry = result & 0x8000 != 0;
                    result = (result << 1) | carry as u16;
                    carry = next_carry;
                }
                self.set_flag(Flag::Carry, carry);
                self.set_flag(Flag::Overflow, ((result & 0x8000) != 0) ^ carry);
                result
            }
            ShiftOp::Rcr => {
                let mut result = value;
                let mut carry = self.flag(Flag::Carry);
                for _ in 0..count {
                    let next_carry = result & 1 != 0;
                    result = (result >> 1) | ((carry as u16) << 15);
                    carry = next_carry;
                }
                self.set_flag(Flag::Carry, carry);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x8000) != 0) ^ ((result & 0x4000) != 0),
                );
                result
            }
            ShiftOp::Shl => {
                // Shift value left by count
                let mut result = value;
                let mut last_bit_15 = false;
                for _ in 0..count {
                    last_bit_15 = (result & 0x8000) != 0;
                    result = result << 1;
                }
                self.set_result_flags(result);
                // Last bit shifted out of bit 15
                self.set_flag(Flag::Carry, last_bit_15);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x8000) != 0) ^ self.flag(Flag::Carry),
                );
                result
            }
            ShiftOp::Shr => {
                // Shift value right by count
                let mut result = value;
                let mut last_bit_0 = false;
                for _ in 0..count {
                    last_bit_0 = (result & 1) != 0;
                    result >>= 1;
                }
                self.set_result_flags(result);
                // Last bit shifted out of bit 0
                self.set_flag(Flag::Carry, last_bit_0);
                self.set_flag(
                    Flag::Overflow,
                    ((result & 0x8000) != 0) ^ ((result & 0x4000) != 0),
                );
                result
            }
            ShiftOp::Sar => {
                // Shift right by count, preserving sign bit
                let mut result = value;
                let mut carry = false;
                for _ in 0..count {
                    carry = result & 1 != 0;
                    result = ((result as i16) >> 1) as u16;
                }
                self.set_result_flags(result);
                self.set_flag(Flag::Carry, carry);
                self.set_flag(Flag::Overflow, false);
                result
            }
        }
    }

    pub(crate) fn trace(&self) {
        if self.verbosity > 2 {
            eprintln!("\x1b[37m{:?}\x1b[0m", self);
        }
    }

    fn print_instruction(&self, instruction: &dyn fmt::Debug) {
        if self.verbosity > 1 {
            let bytes = self
                .instruction_bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("\x1b[1m{bytes:<24}\x1b[0m \x1b[94m{instruction:?}\x1b[0m",);
        }
    }

    /// Normalize bits in flags to avoid writing reserved bits
    fn normalize_flags(&self, flags: u16) -> u16 {
        let high_bit_mask = match self.model {
            CpuModel::I8088 => 0xF002,
            CpuModel::I80286 => 0x0002,
        };
        // NT (bit 14) and IOPL (bits 12-13) are valid in protected mode
        let reserved_bit_mask = if self.is_protected_mode() {
            0x7FD5
        } else {
            0x0FD5
        };
        (flags & reserved_bit_mask) | high_bit_mask
    }
}

impl Debug for Cpu {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_struct("Cpu")
            .field("ax", &format_args!("{:#06X}", self.ax))
            .field("bx", &format_args!("{:#06X}", self.bx))
            .field("cx", &format_args!("{:#06X}", self.cx))
            .field("dx", &format_args!("{:#06X}", self.dx))
            .field("si", &format_args!("{:#06X}", self.si))
            .field("di", &format_args!("{:#06X}", self.di))
            .field("sp", &format_args!("{:#06X}", self.sp))
            .field("bp", &format_args!("{:#06X}", self.bp))
            .field("ip", &format_args!("{:#06X}", self.ip))
            .field("cs", &format_args!("{:#06X}", self.cs.value))
            .field("ds", &format_args!("{:#06X}", self.ds.value))
            .field("es", &format_args!("{:#06X}", self.es.value))
            .field("ss", &format_args!("{:#06X}", self.ss.value))
            .field("flags", &format_args!("{:09b}", self.flags))
            .finish()
    }
}

#[derive(Copy, Clone, PartialEq)]
enum AluOp {
    Add = 0,
    Or = 1,
    Adc = 2,
    Sbb = 3,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

impl Display for AluOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AluOp::Add => write!(f, "add"),
            AluOp::Or => write!(f, "or"),
            AluOp::Adc => write!(f, "adc"),
            AluOp::Sbb => write!(f, "sbb"),
            AluOp::And => write!(f, "and"),
            AluOp::Sub => write!(f, "sub"),
            AluOp::Xor => write!(f, "xor"),
            AluOp::Cmp => write!(f, "cmp"),
        }
    }
}

impl TryFrom<u8> for AluOp {
    type Error = CpuError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(AluOp::Add),
            1 => Ok(AluOp::Or),
            2 => Ok(AluOp::Adc),
            3 => Ok(AluOp::Sbb),
            4 => Ok(AluOp::And),
            5 => Ok(AluOp::Sub),
            6 => Ok(AluOp::Xor),
            7 => Ok(AluOp::Cmp),
            _ => return Err(CpuError::UnsupportedAluOp(value)),
        }
    }
}

#[derive(Copy, Clone, PartialEq)]
enum ShiftOp {
    Rol = 0,
    Ror = 1,
    Rcl = 2,
    Rcr = 3,
    Shl = 4,
    Shr = 5,
    Sar = 7,
}

impl Display for ShiftOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShiftOp::Rol => write!(f, "rol"),
            ShiftOp::Ror => write!(f, "ror"),
            ShiftOp::Rcl => write!(f, "rcl"),
            ShiftOp::Rcr => write!(f, "rcr"),
            ShiftOp::Shl => write!(f, "shl"),
            ShiftOp::Shr => write!(f, "shr"),
            ShiftOp::Sar => write!(f, "sar"),
        }
    }
}

impl TryFrom<u8> for ShiftOp {
    type Error = CpuError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(ShiftOp::Rol),
            1 => Ok(ShiftOp::Ror),
            2 => Ok(ShiftOp::Rcl),
            3 => Ok(ShiftOp::Rcr),
            4 => Ok(ShiftOp::Shl),
            5 => Ok(ShiftOp::Shr),
            7 => Ok(ShiftOp::Sar),
            _ => Err(CpuError::UnsupportedShiftOp(value)),
        }
    }
}
