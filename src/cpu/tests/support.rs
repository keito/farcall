//! Shared test setup and observations; expected results stay in the tests.

use super::super::{Cpu, CpuModel, CpuStepResult, SegmentState, protected_mode::SegmentDescriptor};
use crate::registers::SegmentReg;
use std::ops::{Index, IndexMut};

pub(crate) fn instruction_privilege_fixture(
    model: CpuModel,
    level: Option<u8>,
    flags: u16,
    ip: u16,
    instruction: &[u8],
) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(model, 0);
    if let Some(level) = level {
        cpu.msw |= 1;
        cpu.cpl = level;
        cpu.cs = SegmentState::from_descriptor(
            0x0008 | u16::from(level),
            SegmentDescriptor {
                base: 0,
                limit: 0xFFFF,
                access: 0x9B | (level << 5),
            },
        );
    }
    cpu.ip = ip;
    cpu.flags = flags;
    let mut memory = vec![0xCC; 0x10000];
    memory[usize::from(ip)..usize::from(ip) + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Registers {
    pub ax: u16,
    pub cx: u16,
    pub dx: u16,
    pub bx: u16,
    pub sp: u16,
    pub bp: u16,
    pub si: u16,
    pub di: u16,
    pub es: u16,
    pub cs: u16,
    pub ss: u16,
    pub ds: u16,
}

impl Registers {
    pub fn general(self) -> [u16; 8] {
        [
            self.ax, self.cx, self.dx, self.bx, self.sp, self.bp, self.si, self.di,
        ]
    }
}

// Dynamic indexes represent the eight general-register codes in ModR/M.
// Segment registers use named fields, so their order cannot vary between suites.
impl Index<usize> for Registers {
    type Output = u16;

    fn index(&self, code: usize) -> &u16 {
        match code {
            0 => &self.ax,
            1 => &self.cx,
            2 => &self.dx,
            3 => &self.bx,
            4 => &self.sp,
            5 => &self.bp,
            6 => &self.si,
            7 => &self.di,
            _ => panic!("invalid general-register code {code}"),
        }
    }
}

impl IndexMut<usize> for Registers {
    fn index_mut(&mut self, code: usize) -> &mut u16 {
        match code {
            0 => &mut self.ax,
            1 => &mut self.cx,
            2 => &mut self.dx,
            3 => &mut self.bx,
            4 => &mut self.sp,
            5 => &mut self.bp,
            6 => &mut self.si,
            7 => &mut self.di,
            _ => panic!("invalid general-register code {code}"),
        }
    }
}

pub(crate) fn registers(cpu: &Cpu) -> Registers {
    Registers {
        ax: cpu.ax,
        cx: cpu.cx,
        dx: cpu.dx,
        bx: cpu.bx,
        sp: cpu.sp,
        bp: cpu.bp,
        si: cpu.si,
        di: cpu.di,
        es: cpu.segment_reg(SegmentReg::Es),
        cs: cpu.segment_reg(SegmentReg::Cs),
        ss: cpu.segment_reg(SegmentReg::Ss),
        ds: cpu.segment_reg(SegmentReg::Ds),
    }
}

#[track_caller]
pub(crate) fn step(cpu: &mut Cpu, memory: &mut [u8]) {
    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));
}

pub(crate) type SegmentSnapshot = (u16, Option<(u32, u16, u8)>);

pub(crate) fn segment_snapshot(state: &SegmentState) -> SegmentSnapshot {
    (
        state.value,
        state.cache.as_ref().map(|d| (d.base, d.limit, d.access)),
    )
}

pub(crate) fn segment_caches(cpu: &Cpu) -> [SegmentSnapshot; 4] {
    [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(segment_snapshot)
}

// Architectural state for fault atomicity; decoder bookkeeping is intentionally
// excluded because instruction decoding changes it even when the guest faults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuSnapshot {
    pub general: [u16; 8],
    pub segments: [SegmentSnapshot; 6],
    pub ip: u16,
    pub flags: u16,
    pub msw: u16,
    pub cpl: u8,
    pub tables: [(u32, u16); 2],
    pub halted: bool,
}

impl CpuSnapshot {
    pub fn new(cpu: &Cpu) -> Self {
        Self {
            general: registers(cpu).general(),
            segments: [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss, &cpu.ldtr, &cpu.tr]
                .map(segment_snapshot),
            ip: cpu.ip,
            flags: cpu.flags,
            msw: cpu.msw,
            cpl: cpu.cpl,
            tables: [
                (cpu.gdtr.base, cpu.gdtr.limit),
                (cpu.idtr.base, cpu.idtr.limit),
            ],
            halted: cpu.halted,
        }
    }
}

// Build cached segment state without coupling fixtures to descriptor decoding.
pub(crate) fn segment(value: u16, base: u32, limit: u16, access: u8) -> SegmentState {
    SegmentState::from_descriptor(
        value,
        SegmentDescriptor {
            base,
            limit,
            access,
        },
    )
}

// Address is the physical location of the entry, not a selector or table offset.
pub(crate) fn write_descriptor(
    memory: &mut [u8],
    address: usize,
    base: u32,
    limit: u16,
    access: u8,
) {
    let base = base.to_le_bytes();
    let limit = limit.to_le_bytes();
    memory[address..address + 8]
        .copy_from_slice(&[limit[0], limit[1], base[0], base[1], base[2], access, 0, 0]);
}
