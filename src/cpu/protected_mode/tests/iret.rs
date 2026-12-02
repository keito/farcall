use crate::cpu::{Cpu, CpuError, CpuFault, CpuModel, CpuStepResult, SegmentState};

use super::super::SegmentDescriptor;

mod faults;
mod returns;
mod validation;

// NT=0 only: Intel 80286/80287 PRM (1987), PDF pages 259-260 (B-51/B-52).
// FLAGS permissions: PDF page 179; accessed bits: PDF page 137.
// Conforming returns use DPL <= return RPL: PDF page 188 (11-2), despite
// the inconsistent comparison in the IRET pseudocode on PDF page 260.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// Faults below are CPU fault events, not protected-mode IDT delivery tests.
// All descriptor-table and segment accesses stay below 1 MiB.

const START_IP: u16 = 0x0100;
const START_SP: u16 = 0x0200;
const RETURN_IP: u16 = 0x1234;
const RETURN_SP: u16 = 0x7FFE;
const CODE_BASE: u32 = 0x10000;
const STACK_BASE: u32 = 0x50000;
const RETURN_CODE_BASE: u32 = 0x40000;
const RETURN_STACK_BASE: u32 = 0x60000;
const GDT_BASE: u32 = 0x20003;
const LDT_BASE: u32 = 0x30005;
const DATA_SELECTOR: u16 = 0x0028;
const EXTRA_SELECTOR: u16 = 0x0030;

#[derive(Clone, Copy, Debug)]
enum Table {
    Gdt,
    Ldt,
}

struct Fixture {
    cpu: Cpu,
    memory: Vec<u8>,
    table: Table,
    old_level: u8,
    return_cs: u16,
    return_ss: u16,
    cs_entry: usize,
    ss_entry: usize,
}

fn segment(value: u16, base: u32, limit: u16, access: u8) -> SegmentState {
    SegmentState::from_descriptor(
        value,
        SegmentDescriptor {
            base,
            limit,
            access,
        },
    )
}

fn write_descriptor(memory: &mut [u8], address: usize, base: u32, limit: u16, access: u8) {
    let base = base.to_le_bytes();
    let limit = limit.to_le_bytes();
    memory[address..address + 8]
        .copy_from_slice(&[limit[0], limit[1], base[0], base[1], base[2], access, 0, 0]);
}

impl Fixture {
    fn new(old_level: u8, return_level: u8, table: Table) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        [cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.bp, cpu.si, cpu.di] =
            [0xA55A, 0x2345, 0x3456, 0x4567, 0x5678, 0x6789, 0x789A];
        cpu.msw = 0xFFF1;
        cpu.cpl = old_level;
        cpu.flags = 2; // Current NT is always zero, even when the frame restores NT=1.
        cpu.cs = segment(
            0x10 | u16::from(old_level),
            CODE_BASE,
            0xFFFF,
            0x9B | (old_level << 5),
        );
        cpu.ss = segment(
            0x18 | u16::from(old_level),
            STACK_BASE,
            0xFFFF,
            0x93 | (old_level << 5),
        );
        cpu.ds = SegmentState::from_null_segment(0);
        cpu.es = SegmentState::from_null_segment(0);
        cpu.gdtr.base = GDT_BASE;
        cpu.gdtr.limit = 0x003F;
        cpu.ldtr = segment(0x38, LDT_BASE, 0x000F, 0x82);

        let mut memory = vec![0xCC; 0x70000];
        // ES override must not redirect stack reads. Faults restart at this prefix.
        memory[CODE_BASE as usize + usize::from(START_IP)..][..2].copy_from_slice(&[0x26, 0xCF]);
        write_descriptor(
            &mut memory,
            GDT_BASE as usize + 0x10,
            CODE_BASE,
            0xFFFF,
            0x9B | (old_level << 5),
        );
        write_descriptor(
            &mut memory,
            GDT_BASE as usize + 0x18,
            STACK_BASE,
            0xFFFF,
            0x93 | (old_level << 5),
        );
        write_descriptor(
            &mut memory,
            GDT_BASE as usize + 0x38,
            LDT_BASE,
            0x000F,
            0x82,
        );
        let (cs_selector, ss_selector, cs_entry, ss_entry) = match table {
            Table::Gdt => (
                0x0008,
                0x0020,
                GDT_BASE as usize + 8,
                GDT_BASE as usize + 0x20,
            ),
            Table::Ldt => (0x0004, 0x000C, LDT_BASE as usize, LDT_BASE as usize + 8),
        };
        let mut fixture = Self {
            cpu,
            memory,
            table,
            old_level,
            return_cs: cs_selector | u16::from(return_level),
            return_ss: ss_selector | u16::from(return_level),
            cs_entry,
            ss_entry,
        };
        fixture.set_code(0x9A | (return_level << 5), 0xFFFF);
        fixture.set_stack(0x92 | (return_level << 5), 0xFFFF);
        fixture.set_frame(START_SP, 0x0CD5);
        fixture.cpu.ip = START_IP;
        fixture
    }

    fn set_code(&mut self, access: u8, limit: u16) {
        write_descriptor(
            &mut self.memory,
            self.cs_entry,
            RETURN_CODE_BASE,
            limit,
            access,
        );
    }

    fn set_stack(&mut self, access: u8, limit: u16) {
        write_descriptor(
            &mut self.memory,
            self.ss_entry,
            RETURN_STACK_BASE,
            limit,
            access,
        );
    }

    fn set_table_limit(&mut self, limit: u16) {
        match self.table {
            Table::Gdt => self.cpu.gdtr.limit = limit,
            Table::Ldt => self.cpu.ldtr.cache.as_mut().unwrap().limit = limit,
        }
    }

    fn set_frame(&mut self, sp: u16, flags: u16) {
        self.cpu.sp = sp;
        for (index, word) in [RETURN_IP, self.return_cs, flags, RETURN_SP, self.return_ss]
            .into_iter()
            .enumerate()
        {
            self.set_frame_word(index, word);
        }
    }

    fn set_frame_word(&mut self, index: usize, value: u16) {
        // Deliberately do not wrap fixture writes: invalid spans may poison the
        // adjacent RAM, but IRET must reject those offsets before reading it.
        let address = STACK_BASE as usize + usize::from(self.cpu.sp) + index * 2;
        self.memory[address..address + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn reset_instruction(&mut self, old_flags: u16) {
        self.cpu.ip = START_IP;
        self.cpu.sp = START_SP;
        self.cpu.flags = old_flags;
        self.cpu.cpl = self.old_level;
        self.cpu.cs = segment(
            0x10 | u16::from(self.old_level),
            CODE_BASE,
            0xFFFF,
            0x9B | (self.old_level << 5),
        );
        self.cpu.ss = segment(
            0x18 | u16::from(self.old_level),
            STACK_BASE,
            0xFFFF,
            0x93 | (self.old_level << 5),
        );
    }

    fn expected_accessed_memory(&self, outer: bool) -> Vec<u8> {
        let mut expected = self.memory.clone();
        expected[self.cs_entry + 5] |= 1;
        if outer {
            expected[self.ss_entry + 5] |= 1;
        }
        expected
    }

    fn run(&mut self) {
        assert!(matches!(
            self.cpu.step(&mut self.memory).unwrap(),
            CpuStepResult::Continue
        ));
    }
}

type SegmentSnapshot = (u16, Option<(u32, u16, u8)>);

fn segment_snapshot(state: &SegmentState) -> SegmentSnapshot {
    (
        state.value,
        state.cache.as_ref().map(|d| (d.base, d.limit, d.access)),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    general: [u16; 8],
    segments: [SegmentSnapshot; 6],
    ip: u16,
    flags: u16,
    msw: u16,
    cpl: u8,
    tables: [(u32, u16); 2],
    halted: bool,
}

impl Snapshot {
    fn new(cpu: &Cpu) -> Self {
        Self {
            general: [
                cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
            ],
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

fn assert_unrelated_state_unchanged(cpu: &Cpu, before: Snapshot) {
    let mut after = Snapshot::new(cpu);
    after.ip = before.ip;
    after.general[4] = before.general[4]; // SP is part of the return state.
    after.flags = before.flags;
    after.cpl = before.cpl;
    after.segments[..4].copy_from_slice(&before.segments[..4]);
    assert_eq!(after, before);
}

fn assert_loaded(state: &SegmentState, selector: u16, base: u32, limit: u16, access: u8) {
    let descriptor = state
        .cache
        .as_ref()
        .expect("returned segment must be usable");
    assert_eq!(
        (state.value, descriptor.base, descriptor.limit),
        (selector, base, limit)
    );
    // A is asserted in table memory. Its internal cached representation may
    // differ, while every permission/type bit must match the descriptor.
    assert_eq!(descriptor.access & !1, access & !1);
}

fn assert_guest_fault(fixture: &mut Fixture, vector: u8) {
    let before = Snapshot::new(&fixture.cpu);
    let memory = fixture.memory.clone();
    assert!(
        matches!(fixture.cpu.step(&mut fixture.memory).unwrap(),
        CpuStepResult::Interrupt { vector: actual, restart_ip } if actual == vector && restart_ip == before.ip),
        "expected exception {vector}, restarting at the first prefix"
    );
    assert_eq!(Snapshot::new(&fixture.cpu), before);
    assert!(
        fixture.memory == memory,
        "faults must not set A bits or change the frame"
    );
}

fn assert_host_memory_error(fixture: &mut Fixture) {
    let mut expected = Snapshot::new(&fixture.cpu);
    expected.ip = START_IP + 2; // Host errors do not rewind instruction decoding.
    let memory = fixture.memory.clone();
    assert!(matches!(
        fixture.cpu.step(&mut fixture.memory),
        Err(CpuError::MemoryError(_))
    ));
    assert_eq!(Snapshot::new(&fixture.cpu), expected);
    assert!(fixture.memory == memory);
}
