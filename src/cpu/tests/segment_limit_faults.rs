use super::super::{SegmentState, protected_mode::SegmentDescriptor};
use super::support::CpuSnapshot;
use super::{Cpu, CpuFault, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// Intel 80286/80287 PRM (1987), PDF pages 107 and 219:
// real-mode operand overruns use vector 13; protected-mode SS limit violations
// use #SS(0), including ordinary memory operands and segment overrides.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=219
const START_IP: u16 = 0x0100;
const DATA_BASE: usize = 0x30000;

struct Fixture {
    cpu: Cpu,
    memory: Vec<u8>,
    instruction_len: u16,
}

impl Fixture {
    fn new(instruction: &[u8], protected: bool, limit: u16, access: u8) -> Self {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        [
            cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
        ] = [
            0xA55A, 0x2345, 0x3456, 0x0800, 0x0800, 0x0800, 0x5678, 0x6789,
        ];
        cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
        cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
        if protected {
            cpu.cs = SegmentState::from_descriptor(
                0x0008,
                SegmentDescriptor {
                    base: 0x10000,
                    limit: 0xFFFF,
                    access: 0x9B,
                },
            );
            // Different selectors describe identical memory and permissions.
            // The effective segment register, not the base or selector, chooses
            // the fault; neither selector is the error code for a limit fault.
            for (state, selector) in [(&mut cpu.ds, 0x0010), (&mut cpu.ss, 0x0018)] {
                *state = SegmentState::from_descriptor(
                    selector,
                    SegmentDescriptor {
                        base: DATA_BASE as u32,
                        limit,
                        access,
                    },
                );
            }
        } else {
            assert_eq!((limit, access), (0xFFFF, 0x93));
            cpu.set_real_mode_segment(SegmentReg::Ds, 0x3000);
            cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
        }
        cpu.msw = if protected { 0xFFF1 } else { 0xFFFE };
        cpu.ip = START_IP;
        cpu.flags = 0x0FD7;
        cpu.gdtr.base = 0x20000;
        cpu.gdtr.limit = 0x003F;
        cpu.idtr.base = 0x23456;
        cpu.idtr.limit = 0x03FF;

        let mut memory = vec![0xCC; 0x50000];
        let code = 0x10000 + usize::from(START_IP);
        // Repeat an explicit override to check restart before all prefixes.
        // Unprefixed instructions retain their natural default segment.
        let mut bytes = Vec::new();
        if matches!(instruction.first(), Some(0x26 | 0x2E | 0x36 | 0x3E)) {
            bytes.push(instruction[0]);
        }
        bytes.extend_from_slice(instruction);
        memory[code..code + bytes.len()].copy_from_slice(&bytes);
        Self {
            cpu,
            memory,
            instruction_len: bytes.len() as u16,
        }
    }

    fn assert_fault(&mut self, vector: u8) {
        let before = CpuSnapshot::new(&self.cpu);
        let memory = self.memory.clone();
        let CpuStepResult::Fault { fault, restart_ip } = self
            .cpu
            .step(self.memory.as_mut_slice())
            .expect("expected a guest fault")
        else {
            panic!(
                "expected fault vector {vector} for {:02X?}",
                &memory[0x10100..0x10100 + usize::from(self.instruction_len)]
            )
        };
        assert!(
            matches!(
                (&fault, vector),
                (CpuFault::StackSegment(0), 12) | (CpuFault::GeneralProtection(0), 13)
            ),
            "expected vector {vector} with zero error code, got {fault:?}"
        );
        assert_eq!(fault.vector(), vector);
        assert_eq!(restart_ip, START_IP, "restart at the first prefix");
        assert_eq!(
            CpuSnapshot::new(&self.cpu),
            before,
            "fault preserves CPU state"
        );
        assert!(
            self.memory == memory,
            "fault must not write data or a partial frame"
        );
    }

    fn assert_success(&mut self, expected: CpuSnapshot, memory: Vec<u8>) {
        assert!(matches!(
            self.cpu.step(self.memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!(CpuSnapshot::new(&self.cpu), expected);
        assert!(self.memory == memory);
    }
}

fn direct_operand(prefix: u8, opcode: &[u8], offset: u16) -> Vec<u8> {
    let mut instruction = vec![prefix];
    instruction.extend_from_slice(opcode);
    instruction.extend_from_slice(&offset.to_le_bytes());
    instruction
}

#[test]
fn protected_stack_limit_faults_preserve_sp_registers_and_memory() {
    for (instruction, limit) in [(&[0x50][..], 0x07FE), (&[0x58][..], 0x0800)] {
        // PUSH AX needs 07FE..07FF; POP AX needs 0800..0801.
        Fixture::new(instruction, true, limit, 0x93).assert_fault(12);
    }
}

#[test]
fn protected_memory_limit_faults_follow_the_effective_segment_register() {
    for (limit, access) in [(0x0800, 0x93), (0x0800, 0x97)] {
        // Expand-up: the second byte exceeds the limit. Expand-down: the
        // starting offset equals the excluded lower boundary.
        for (instruction, vector) in [
            (&[0x8B, 0x46, 0x00][..], 12),          // MOV AX,[BP], default SS.
            (&[0x89, 0x46, 0x00][..], 12),          // MOV [BP],AX, default SS.
            (&[0x3E, 0x8B, 0x46, 0x00][..], 13),    // DS overrides BP's default SS.
            (&[0x36, 0x8B, 0x07][..], 12),          // SS overrides BX's default DS.
            (&[0x8B, 0x07][..], 13),                // MOV AX,[BX], default DS.
            (&[0x36, 0x3E, 0x8B, 0x46, 0][..], 13), // Last override is DS.
            (&[0x3E, 0x36, 0x8B, 0x07][..], 12),    // Last override is SS.
        ] {
            Fixture::new(instruction, true, limit, access).assert_fault(vector);
        }
    }
    // The 64K crossing check must select #SS even for expand-down segments.
    let instruction = direct_operand(0x36, &[0xA1], 0xFFFF);
    Fixture::new(&instruction, true, 0x7FFF, 0x97).assert_fault(12);
}

#[test]
fn protected_far_pointer_overruns_classify_the_source_segment() {
    for opcode in [
        &[0xC5, 0x06][..],
        &[0xC4, 0x06],
        &[0xFF, 0x1E],
        &[0xFF, 0x2E],
    ] {
        // LDS, LES, CALL FF /3 and JMP FF /5 all read a four-byte pointer.
        for offset in [0xFFFD, 0xFFFE, 0xFFFF] {
            for (prefix, vector) in [(0x36, 12), (0x3E, 13)] {
                let instruction = direct_operand(prefix, opcode, offset);
                Fixture::new(&instruction, true, 0xFFFF, 0x93).assert_fault(vector);
            }
        }
    }
}

#[test]
fn protected_bound_overruns_classify_the_source_segment_before_comparing() {
    for offset in [0xFFFD, 0xFFFE, 0xFFFF] {
        for (prefix, vector) in [(0x36, 12), (0x3E, 13)] {
            let instruction = direct_operand(prefix, &[0x62, 0x06], offset);
            Fixture::new(&instruction, true, 0xFFFF, 0x93).assert_fault(vector);
        }
    }
}

#[test]
fn protected_descriptor_table_first_word_limit_faults_use_the_operand_segment() {
    for operation in [0, 1, 2, 3] {
        // SGDT, SIDT, LGDT, LIDT. Only the first word's limit is at issue;
        // these cases do not depend on the six-byte operand boundary policy.
        for (offset, limit) in [(0x0200, 0x0200), (0x0201, 0x0200), (0xFFFF, 0xFFFF)] {
            for (prefix, vector) in [(0x36, 12), (0x3E, 13)] {
                let instruction =
                    direct_operand(prefix, &[0x0F, 0x01, 0x06 | operation << 3], offset);
                Fixture::new(&instruction, true, limit, 0x93).assert_fault(vector);
            }
        }
    }
}

#[test]
fn protected_word_limit_endpoints_remain_accessible() {
    for (limit, access, offset) in [
        (0x0801, 0x93, 0x0800), // Expand-up word ends exactly at the limit.
        (0x07FF, 0x97, 0x0800), // First valid expand-down word.
        (0x07FF, 0x97, 0xFFFE), // Last valid expand-down word ends at FFFF.
    ] {
        for prefix in [0x36, 0x3E] {
            let instruction = direct_operand(prefix, &[0xA1], offset);
            let mut fixture = Fixture::new(&instruction, true, limit, access);
            let address = DATA_BASE + usize::from(offset);
            fixture.memory[address..address + 2].copy_from_slice(&[0xEF, 0xBE]);
            let mut expected = CpuSnapshot::new(&fixture.cpu);
            expected.general[0] = 0xBEEF;
            expected.ip += fixture.instruction_len;
            let memory = fixture.memory.clone();
            fixture.assert_success(expected, memory);
        }
    }
}

#[test]
fn protected_stack_words_may_end_at_ffff_and_wrap_sp() {
    for push in [false, true] {
        let mut fixture = Fixture::new(&[if push { 0x50 } else { 0x58 }], true, 0xFFFF, 0x93);
        fixture.cpu.sp = if push { 0 } else { 0xFFFE };
        fixture.memory[DATA_BASE + 0xFFFE..DATA_BASE + 0x10000].copy_from_slice(&[0xEF, 0xBE]);
        let mut expected = CpuSnapshot::new(&fixture.cpu);
        let mut memory = fixture.memory.clone();
        expected.ip += fixture.instruction_len;
        expected.general[4] = if push { 0xFFFE } else { 0 };
        if push {
            memory[DATA_BASE + 0xFFFE..DATA_BASE + 0x10000].copy_from_slice(&[0x5A, 0xA5]);
        } else {
            expected.general[0] = 0xBEEF;
        }
        fixture.assert_success(expected, memory);
    }
}

#[test]
fn real_286_segment_overruns_remain_gp_for_ss_and_ds() {
    for prefix in [0x36, 0x3E] {
        let instruction = direct_operand(prefix, &[0xA1], 0xFFFF);
        Fixture::new(&instruction, false, 0xFFFF, 0x93).assert_fault(13);
        for offset in [0xFFFD, 0xFFFE, 0xFFFF] {
            for opcode in [
                &[0xC5, 0x06][..],
                &[0xC4, 0x06],
                &[0xFF, 0x1E],
                &[0xFF, 0x2E],
                &[0x62, 0x06],
            ] {
                let instruction = direct_operand(prefix, opcode, offset);
                Fixture::new(&instruction, false, 0xFFFF, 0x93).assert_fault(13);
            }
        }
        for operation in [0, 1, 2, 3] {
            let instruction = direct_operand(prefix, &[0x0F, 0x01, 0x06 | operation << 3], 0xFFFF);
            Fixture::new(&instruction, false, 0xFFFF, 0x93).assert_fault(13);
        }
    }
    for (instruction, sp) in [(&[0x50][..], 1), (&[0x58][..], 0xFFFF)] {
        let mut fixture = Fixture::new(instruction, false, 0xFFFF, 0x93);
        fixture.cpu.sp = sp;
        fixture.assert_fault(13);
    }
}
