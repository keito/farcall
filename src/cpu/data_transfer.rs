use std::fmt::Display;

use crate::{
    cpu::{Cpu, CpuError, mod_rm::RegisterOrMemoryOperand},
    memory::Memory,
    registers::{GeneralReg, SegmentReg},
};

impl Cpu {
    pub(super) fn mov_reg_rm<R>(
        &mut self,
        memory: &mut (impl Memory + ?Sized),
        opcode: u8,
        segment_override: Option<SegmentReg>,
    ) -> Result<(), CpuError>
    where
        R: GeneralReg + Copy + Display + TryFrom<u8, Error = CpuError>,
    {
        let (reg, rm) = self.fetch_reg_rm::<R>(memory, segment_override)?;
        let reg = RegisterOrMemoryOperand::Register(reg);

        let (dest, source) = if opcode & 2 == 0 {
            (rm, reg)
        } else {
            (reg, rm)
        };

        self.print_instruction(&format_args!("mov {}, {}", dest, source));

        let value = self.read_operand(memory, &source)?;
        self.write_operand(memory, &dest, value)?;
        Ok(())
    }
}
