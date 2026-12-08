use super::super::{Cpu, SegmentDescriptor};
use crate::cpu::tests::support::segment_caches as segments;
use crate::cpu::{CpuError, CpuFault, CpuModel, CpuStepResult, SegmentState};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

// Direct far JMP to a code descriptor: Intel 80286/80287 PRM (1987),
// PDF page 265, printed B-57. Validate privilege before presence; fault
// error codes identify a descriptor with RPL cleared, or zero for null/IP.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=265
// Descriptor fetches stay below 1 MiB. No gates, task switches, or LDTs.

fn setup(access: u8) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.sp = 0x0800;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFF; // PE already set: mode entry is tested separately.
    cpu.gdtr.base = 0x20000;
    cpu.gdtr.limit = 0x000F;
    let mut memory = vec![0xCC; 0x40000];
    memory[0x20008..0x20010].copy_from_slice(&[0x34, 0x12, 0x03, 0x00, 0x03, access, 0, 0]);
    (cpu, memory)
}

fn assert_candidate(result: Result<SegmentDescriptor, CpuError>, access: u8) {
    let descriptor = result.unwrap_or_else(|error| panic!("access={access:02X}: {error}"));
    assert_eq!(
        (descriptor.base, descriptor.limit, descriptor.access),
        (0x30003, 0x1234, access)
    );
}

fn assert_gp(result: Result<SegmentDescriptor, CpuError>, error_code: u16) {
    assert!(
        matches!(&result, Err(CpuError::Fault(CpuFault::GeneralProtection(actual))) if *actual == error_code),
        "expected #GP({error_code:04X}), got {:?}",
        result.as_ref().err()
    );
}

fn registers(cpu: &Cpu) -> [u16; 8] {
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ]
}

#[derive(Clone, Copy, Debug)]
enum FarJumpEncoding {
    Immediate,
    Indirect,
}

impl FarJumpEncoding {
    fn instruction_len(self) -> usize {
        match self {
            Self::Immediate => 5,
            Self::Indirect => 4,
        }
    }

    fn install(self, cpu: &Cpu, memory: &mut [u8], selector: u16, offset: u16, prefixes: &[u8]) {
        let mut instruction = prefixes.to_vec();
        match self {
            Self::Immediate => {
                instruction.push(0xEA);
                instruction.extend_from_slice(&offset.to_le_bytes());
                instruction.extend_from_slice(&selector.to_le_bytes());
            }
            Self::Indirect => {
                // FF /5, mod=00, r/m=110: JMP FAR [DS:0200]. The pointer
                // lives in the source segment, separate from the destination.
                instruction.extend_from_slice(&[0xFF, 0x2E, 0x00, 0x02]);
                let pointer = cpu.ds.cache.as_ref().unwrap().base as usize + 0x0200;
                memory[pointer..pointer + 2].copy_from_slice(&offset.to_le_bytes());
                memory[pointer + 2..pointer + 4].copy_from_slice(&selector.to_le_bytes());
            }
        }
        let start = cpu.cs.cache.as_ref().unwrap().base as usize + usize::from(cpu.ip);
        memory[start..start + instruction.len()].copy_from_slice(&instruction);
    }
}

#[test]
fn cs_nonconforming_code_requires_equal_dpl_cpl_and_rpl_no_greater_than_cpl() {
    for kind in [0x18, 0x19, 0x1A, 0x1B] {
        for dpl in 0..=3u8 {
            let access = 0x80 | (dpl << 5) | kind;
            let (mut cpu, memory) = setup(access);
            for cpl in 0..=3 {
                cpu.cpl = cpl;
                for rpl in 0..=3u16 {
                    let result = cpu.validate_far_jump_target(memory.as_slice(), 0x0008 | rpl, 0);
                    if dpl == cpl && rpl <= u16::from(cpl) {
                        assert_candidate(result, access);
                    } else {
                        assert_gp(result, 0x0008);
                    }
                }
            }
        }
    }
}

#[test]
fn cs_conforming_code_requires_dpl_no_greater_than_cpl_and_ignores_rpl() {
    for kind in [0x1C, 0x1D, 0x1E, 0x1F] {
        for dpl in 0..=3u8 {
            let access = 0x80 | (dpl << 5) | kind;
            let (mut cpu, memory) = setup(access);
            for cpl in 0..=3 {
                cpu.cpl = cpl;
                for rpl in 0..=3u16 {
                    let result = cpu.validate_far_jump_target(memory.as_slice(), 0x0008 | rpl, 0);
                    if dpl <= cpl {
                        assert_candidate(result, access);
                    } else {
                        assert_gp(result, 0x0008);
                    }
                }
            }
        }
    }
}

#[test]
fn cs_null_selectors_raise_gp_zero_without_descriptor_memory_access() {
    let (mut cpu, _) = setup(0x9A);
    cpu.gdtr.base = 0xFFFFFF;
    for selector in 0..=3 {
        assert_gp(cpu.validate_far_jump_target(&[][..], selector, 0), 0);
    }
}

#[test]
fn cs_data_descriptors_raise_gp_with_rpl_cleared_before_presence_check() {
    for present in [0, 0x80] {
        for kind in 0x10..=0x17 {
            let (mut cpu, memory) = setup(present | 0x60 | kind);
            cpu.cpl = 3;
            for rpl in 0..=3 {
                assert_gp(
                    cpu.validate_far_jump_target(memory.as_slice(), 0x0008 | rpl, 0),
                    0x0008,
                );
            }
        }
    }
}

#[test]
fn cs_not_present_code_raises_np_with_rpl_cleared_after_privilege_checks() {
    // CPL=DPL=3, and all selector RPLs permitted for nonconforming code.
    let (mut cpu, memory) = setup(0x7A);
    cpu.cpl = 3;
    for rpl in 0..=3 {
        assert!(matches!(
            cpu.validate_far_jump_target(memory.as_slice(), 0x0008 | rpl, 0),
            Err(CpuError::Fault(CpuFault::SegmentNotPresent(0x0008)))
        ));
    }
    let (mut cpu, memory) = setup(0x1A); // DPL=0 and P=0; CPL=3 must fail privilege first.
    cpu.cpl = 3;
    assert_gp(
        cpu.validate_far_jump_target(memory.as_slice(), 0x000B, 0),
        0x0008,
    );
}

#[test]
fn cs_table_limit_failure_becomes_gp_with_rpl_cleared_before_memory_access() {
    let (mut cpu, _) = setup(0x9A);
    cpu.gdtr.base = 0xFFFFFF;
    cpu.gdtr.limit = 0x000E; // Entry 1 requires bytes 8 through 15 inclusive.
    for selector in 0x0008..=0x000B {
        assert_gp(cpu.validate_far_jump_target(&[][..], selector, 0), 0x0008);
    }
}

#[test]
fn cs_truncated_descriptor_remains_a_host_memory_error() {
    for available in 0..8 {
        let (cpu, mut memory) = setup(0x9A);
        memory.truncate(0x20008 + available);
        assert!(matches!(
            cpu.validate_far_jump_target(memory.as_slice(), 0x0008, 0),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));
    }
}

#[test]
fn cs_destination_offset_accepts_the_inclusive_limit_and_rejects_the_next_byte() {
    for limit in [0u16, 0x1234, 0xFFFF] {
        let (cpu, mut memory) = setup(0x9A);
        memory[0x20008..0x2000A].copy_from_slice(&limit.to_le_bytes());
        for offset in [0, limit] {
            let descriptor = cpu
                .validate_far_jump_target(memory.as_slice(), 0x0008, offset)
                .unwrap_or_else(|error| panic!("limit={limit:04X}, offset={offset:04X}: {error}"));
            assert_eq!(
                (descriptor.base, descriptor.limit, descriptor.access),
                (0x30003, limit, 0x9A)
            );
        }
        if let Some(offset) = limit.checked_add(1) {
            assert_gp(
                cpu.validate_far_jump_target(memory.as_slice(), 0x0008, offset),
                0,
            );
        }
    }
}

#[test]
fn protected_far_jump_installs_the_destination_cs_descriptor_and_fetches_from_it() {
    for encoding in [FarJumpEncoding::Immediate, FarJumpEncoding::Indirect] {
        let (mut cpu, mut memory) = setup(0x9B); // Accessed already set: isolate loading CS.
        encoding.install(&cpu, &mut memory, 0x0008, 0x0020, &[]);
        memory[0x30023..0x30026].copy_from_slice(&[0xB8, 0xEF, 0xBE]); // MOV AX,BEEF at new CS:0020.
        let original_memory = memory.clone();

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));

        assert_eq!((cpu.segment_reg(SegmentReg::Cs), cpu.ip), (0x0008, 0x0020));
        let cache = cpu.cs.cache.as_ref().unwrap();
        assert_eq!(
            (cache.base, cache.limit, cache.access),
            (0x30003, 0x1234, 0x9B)
        );
        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!(cpu.ax, 0xBEEF);
        assert_eq!(cpu.ip, 0x0023);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.sp, 0x0800);
        assert!(memory == original_memory);
    }
}

#[test]
fn protected_far_jump_beyond_the_destination_limit_faults_before_loading_cs() {
    for encoding in [FarJumpEncoding::Immediate, FarJumpEncoding::Indirect] {
        let (mut cpu, mut memory) = setup(0x9B);
        encoding.install(&cpu, &mut memory, 0x0008, 0x1235, &[]);
        let original_memory = memory.clone();

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Fault {
                fault: CpuFault::GeneralProtection(0),
                restart_ip: 0x0100
            }
        ));

        assert_eq!((cpu.segment_reg(SegmentReg::Cs), cpu.ip), (0x1000, 0x0100));
        let cache = cpu.cs.cache.as_ref().unwrap();
        assert_eq!(
            (cache.base, cache.limit, cache.access),
            (0x10000, 0xFFFF, 0x93)
        );
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.sp, 0x0800);
        assert!(memory == original_memory);
    }
}

#[test]
fn protected_far_jump_preserves_cpl_when_destination_rpl_differs() {
    for encoding in [FarJumpEncoding::Immediate, FarJumpEncoding::Indirect] {
        // Direct jumps to code segments preserve CPL, including conforming code
        // whose DPL or selector RPL differs from CPL. Intel PRM, PDF page 145:
        // https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=145
        // Accessed bits are already set so this isolates the CS load.
        for (cpl, access) in [(3u16, 0xFBu8), (3, 0x9F), (0, 0x9F)] {
            for rpl in 0..=3u16 {
                let (mut cpu, mut memory) = setup(access);
                cpu.cpl = cpl as u8;
                cpu.cs = SegmentState::from_descriptor(
                    0x0018 | cpl,
                    SegmentDescriptor {
                        base: 0x10000,
                        limit: 0xFFFF,
                        access: 0x9B | ((cpl as u8) << 5),
                    },
                );
                let selector = 0x0008 | rpl;
                encoding.install(&cpu, &mut memory, selector, 0x0020, &[]);
                memory[0x30023..0x30026].copy_from_slice(&[0xB8, 0xEF, 0xBE]);
                let saved_registers = registers(&cpu);
                let mut expected_segments = segments(&cpu);
                expected_segments[0] = (0x0008 | cpl, Some((0x30003, 0x1234, access)));
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Continue
                ));

                assert_eq!(
                    cpu.segment_reg(SegmentReg::Cs),
                    0x0008 | cpl,
                    "{encoding:?}, CPL={cpl}, RPL={rpl}, access={access:02X}: stamp CS with the unchanged CPL"
                );
                assert_eq!(u16::from(cpu.cpl), cpl);
                assert_eq!(cpu.ip, 0x0020);
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(segments(&cpu), expected_segments);

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Continue
                ));
                let mut expected_registers = saved_registers;
                expected_registers[0] = 0xBEEF;
                assert_eq!(registers(&cpu), expected_registers);
                assert_eq!(segments(&cpu), expected_segments);
                assert_eq!(cpu.ip, 0x0023);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFF);
                assert!(memory == original_memory);
            }
        }
    }
}

#[test]
fn protected_far_jump_not_present_reports_guest_exception_11_and_preserves_state() {
    for encoding in [FarJumpEncoding::Immediate, FarJumpEncoding::Indirect] {
        // Test the step-level event contract. Protected-mode IDT gate delivery
        // and pushing the selector error code are separate from this regression.
        for rpl in 0..=3u8 {
            let prefixes = [0x26, 0x3E];
            // Both encodings finish at offset FFFF, despite their different lengths.
            let boundary_ip = (0x10000 - prefixes.len() - encoding.instruction_len()) as u16;
            for start_ip in [0x0100, boundary_ip] {
                let (mut cpu, mut memory) = setup(0x7B); // DPL=3 code, P=0.
                cpu.cpl = 3;
                cpu.cs = SegmentState::from_descriptor(
                    0x001B,
                    SegmentDescriptor {
                        base: 0x10000,
                        limit: 0xFFFF,
                        access: 0xFB,
                    },
                );
                cpu.ip = start_ip;
                encoding.install(
                    &cpu,
                    &mut memory,
                    0x0008 | u16::from(rpl),
                    0x0020,
                    &prefixes,
                );
                let saved_registers = registers(&cpu);
                let saved_segments = segments(&cpu);
                let original_memory = memory.clone();

                let result = cpu.step(memory.as_mut_slice()).expect(
                    "a not-present destination must report a guest exception, not a host error",
                );
                assert!(
                    matches!(result, CpuStepResult::Fault { fault: CpuFault::SegmentNotPresent(0x0008), restart_ip } if restart_ip == start_ip),
                    "{encoding:?}, RPL={rpl}, start={start_ip:04X}: expected exception 11 at the first prefix"
                );

                assert_eq!(cpu.ip, start_ip);
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(segments(&cpu), saved_segments);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFF);
                assert_eq!(cpu.cpl, 3);
                assert!(!cpu.halted);
                assert!(
                    memory == original_memory,
                    "reporting the event must not push a frame"
                );
            }
        }
    }
}
