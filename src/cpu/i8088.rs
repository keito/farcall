use crate::memory::Memory;

use super::{Cpu, CpuError, CpuStepResult, InstructionContext};

impl Cpu {
    pub(crate) fn execute_8088(
        &mut self,
        opcode: u8,
        memory: &mut (impl Memory + ?Sized),
        context: &InstructionContext,
    ) -> Result<CpuStepResult, CpuError> {
        // Canonicalize opcode aliases
        let canonical_opcode = match opcode {
            0x60..=0x6F => opcode + 0x10, // Conditional jumps
            0xC0 => 0xC2,                 // RET imm16
            0xC1 => 0xC3,                 // RET
            0xC8 => 0xCA,                 // RETF imm16
            0xC9 => 0xCB,                 // RETF
            _ => return Err(CpuError::UnsupportedInstruction(opcode)),
        };
        self.execute_common(canonical_opcode, memory, context)
    }
}
