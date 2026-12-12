use super::*;
use crate::cpu::protected_mode::SegmentDescriptor;
use crate::cpu::tests::support::{CpuSnapshot, write_descriptor};
use crate::cpu::{CpuModel, CpuStepResult};

const TSS_SELECTOR: u16 = 0x002B;
const TSS_BASE: u32 = 0x20003;

fn fixture(base: u32, limit: u16) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.msw = 0xFFF1;
    cpu.cpl = 3;
    cpu.flags = 0x3202;
    cpu.ip = 0x1234;
    cpu.sp = 0x7FFE;
    cpu.tr = SegmentState::from_descriptor(
        TSS_SELECTOR,
        SegmentDescriptor {
            base,
            limit,
            access: 0x83,
        },
    );
    // A descriptor-table lookup would use different bytes from the TR cache.
    cpu.gdtr.base = 0x30000;
    cpu.gdtr.limit = 0x003F;
    let mut memory = vec![0xCC; 0x40000];
    memory[base as usize + 2..base as usize + 14].copy_from_slice(&[
        0x34, 0x12, 0x70, 0x00, // SP0=1234h, SS0=0070h
        0x78, 0x56, 0x81, 0x00, // SP1=5678h, SS1=0081h
        0xBC, 0x9A, 0x92, 0x00, // SP2=9ABCh, SS2=0092h
    ]);
    (cpu, memory)
}

fn check_pointer(cpu: &Cpu, memory: &mut [u8], level: u8, expected: (u16, u16)) {
    let before = CpuSnapshot::new(cpu);
    let pointer = cpu.tss_candidate_stack_pointer(memory, level).unwrap();
    assert_eq!((pointer.segment, pointer.offset), expected, "level={level}");
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "lookup must preserve CPU state"
    );
}

fn check_invalid_tss(cpu: &Cpu, memory: &mut [u8], level: u8) {
    let before = CpuSnapshot::new(cpu);
    let result = cpu.tss_candidate_stack_pointer(memory, level);
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "fault must preserve CPU state"
    );
    match result {
        Err(CpuError::Fault(CpuFault::InvalidTSS(code))) => {
            assert_eq!(code, 0x0028, "error code must identify the current TSS");
        }
        Err(error) => panic!("level={level}: expected #TS(0028h), got {error}"),
        Ok(_) => panic!("level={level}: a truncated TSS stack pointer must fault"),
    }
}

#[test]
fn tss_stack_pointer_reads_each_level_through_cached_tr_without_changing_state() {
    // The second base makes SP0 cross a physical 64-KiB boundary.
    for base in [TSS_BASE, 0x1FFFD] {
        let (cpu, mut memory) = fixture(base, 0x002B);
        for (level, expected) in [
            (0, (0x0070, 0x1234)),
            (1, (0x0081, 0x5678)),
            (2, (0x0092, 0x9ABC)),
        ] {
            check_pointer(&cpu, &mut memory, level, expected);
        }
    }
}

#[test]
fn tss_stack_pointer_accepts_exact_inclusive_limit_for_each_pair() {
    for (level, limit, expected) in [
        (0, 5, (0x0070, 0x1234)),
        (1, 9, (0x0081, 0x5678)),
        (2, 13, (0x0092, 0x9ABC)),
    ] {
        let (cpu, mut memory) = fixture(TSS_BASE, limit);
        check_pointer(&cpu, &mut memory, level, expected);
    }
}

#[test]
fn tss_stack_pointer_rejects_every_limit_before_the_pairs_last_byte() {
    // Memory is fully backed, so host bounds checks cannot hide a missing
    // architectural TSS limit check.
    for (level, last_byte) in [(0, 5), (1, 9), (2, 13)] {
        for limit in (0..last_byte).rev() {
            let (cpu, mut memory) = fixture(TSS_BASE, limit);
            check_invalid_tss(&cpu, &mut memory, level);
        }
    }
}

#[test]
fn tss_stack_pointer_checks_tss_limit_before_reading_host_memory() {
    for (level, limit) in [(0, 4), (1, 8), (2, 12)] {
        let (cpu, _) = fixture(TSS_BASE, limit);
        check_invalid_tss(&cpu, &mut [], level);
    }
}

#[test]
fn tss_stack_pointer_reports_host_error_when_valid_pair_is_not_fully_backed() {
    for (level, start, last_byte) in [(0, 2, 5), (1, 6, 9), (2, 10, 13)] {
        for available in 0..4 {
            let (cpu, mut memory) = fixture(TSS_BASE, last_byte);
            memory.truncate(TSS_BASE as usize + start + available);
            let before = CpuSnapshot::new(&cpu);
            assert!(matches!(
                cpu.tss_candidate_stack_pointer(memory.as_mut_slice(), level),
                Err(CpuError::MemoryError(_))
            ));
            assert_eq!(CpuSnapshot::new(&cpu), before);
        }
    }
}

fn gate_fixture(candidate_ss: u16, candidate_sp: u16, stack_limit: u16) -> (Cpu, Vec<u8>) {
    let (mut cpu, mut memory) = fixture(TSS_BASE, 0x002B);
    cpu.ip = 0x0100;
    cpu.cs = SegmentState::from_descriptor(
        0x0033,
        SegmentDescriptor {
            base: 0x10000,
            limit: 0xFFFF,
            access: 0xFB,
        },
    );
    cpu.ss = SegmentState::from_descriptor(
        0x0013,
        SegmentDescriptor {
            base: 0x18000,
            limit: 0xFFFF,
            access: 0xF3,
        },
    );
    cpu.tr.value = 0x0038;
    cpu.gdtr.limit = 0x003F;
    write_descriptor(&mut memory, 0x30010, 0x18000, 0xFFFF, 0xF3);
    write_descriptor(&mut memory, 0x30020, 0x10000, 0xFFFF, 0x9A);
    write_descriptor(&mut memory, 0x30028, 0x2000, stack_limit, 0x92);
    write_descriptor(&mut memory, 0x30030, 0x10000, 0xFFFF, 0xFB);
    write_descriptor(&mut memory, 0x30038, TSS_BASE, 0x002B, 0x83);
    // DPL-3, zero-parameter call gate to ring-0 code at 0020:0500.
    memory[0x30018..0x30020].copy_from_slice(&[0x00, 0x05, 0x20, 0, 0, 0xE4, 0, 0]);
    memory[0x10100..0x10105].copy_from_slice(&[0x9A, 0, 0, 0x1B, 0]);
    memory[TSS_BASE as usize + 2..TSS_BASE as usize + 4]
        .copy_from_slice(&candidate_sp.to_le_bytes());
    memory[TSS_BASE as usize + 4..TSS_BASE as usize + 6]
        .copy_from_slice(&candidate_ss.to_le_bytes());
    (cpu, memory)
}

fn check_gate_fault(cpu: &mut Cpu, memory: &mut [u8], expected: (u8, u16)) {
    let before = CpuSnapshot::new(cpu);
    let original_memory = memory.to_vec();
    let result = cpu
        .step(memory)
        .expect("gate validation must report a guest fault");
    assert_eq!(
        CpuSnapshot::new(cpu),
        before,
        "a rejected call must preserve caller state"
    );
    assert_eq!(
        memory, original_memory,
        "a rejected call must not push a frame or set accessed bits"
    );
    match result {
        CpuStepResult::Fault { fault, restart_ip } => {
            assert_eq!(restart_ip, 0x0100);
            let vector = fault.vector();
            let code = match fault {
                CpuFault::InvalidTSS(code)
                | CpuFault::StackSegment(code)
                | CpuFault::GeneralProtection(code) => code,
                other => panic!("expected #TS, #SS or #GP, got {other}"),
            };
            assert_eq!((vector, code), expected);
        }
        _ => panic!("expected the call gate to reject the transfer"),
    }
}

#[test]
fn call_gate_checks_the_ss_selector_from_the_tss() {
    let (mut cpu, mut memory) = gate_fixture(0, 0x0100, 0xFFFF);
    check_gate_fault(&mut cpu, &mut memory, (10, 0));
}

#[test]
fn call_gate_rejects_candidate_stacks_without_room_for_the_whole_frame() {
    for (candidate_sp, limit, access) in [(8, 6, 0x92), (4, 0xFFFF, 0x92), (0x0100, 0x00F8, 0x96)] {
        let (mut cpu, mut memory) = gate_fixture(0x0028, candidate_sp, limit);
        // Expand-down stacks exclude the limit itself; the frame starts at F8h.
        write_descriptor(&mut memory, 0x30028, 0x2000, limit, access);
        check_gate_fault(&mut cpu, &mut memory, (12, 0));
    }
}

#[test]
fn call_gate_rejects_gate_offsets_beyond_the_destination_code_limit() {
    for (gate_offset, code_limit, access) in [
        (0x0500u16, 0x04FF, 0xFA), // Same privilege, current stack.
        (0x0500, 0x04FF, 0x9A),    // Inner privilege, new stack.
        (1, 0, 0x9A),
        (0xFFFF, 0xFFFE, 0x9A),
    ] {
        let (mut cpu, mut memory) = gate_fixture(0x0028, 0x0100, 0xFFFF);
        write_descriptor(&mut memory, 0x30020, 0x10000, code_limit, access);
        memory[0x30018..0x3001A].copy_from_slice(&gate_offset.to_le_bytes());
        // The operand offset is zero and is within the destination limit.
        // The gate's offset must be checked instead.
        check_gate_fault(&mut cpu, &mut memory, (13, 0));
    }
}

#[test]
fn same_privilege_call_gate_uses_only_the_callers_stack_and_returns_with_retf() {
    // Both destinations retain CPL 3, even the conforming DPL 0 segment.
    for access in [0xFA, 0x9E] {
        let (mut cpu, mut memory) = gate_fixture(0, 0, 0);
        write_descriptor(&mut memory, 0x30020, 0x24000, 0x0500, access);
        memory[0x3001C] = 3; // Ignore the parameter count without a stack switch.
        memory[0x10101..0x10103].copy_from_slice(&0xFFFFu16.to_le_bytes());
        memory[0x24500] = 0xCB; // RETF at the gate offset, not the operand offset.

        let mut caller = CpuSnapshot::new(&cpu);
        let mut expected_memory = memory.clone();
        // SS base 18000h, SP 7FFEh. Only return IP and CS are pushed.
        expected_memory[0x1FFFA..0x1FFFE].copy_from_slice(&[0x05, 0x01, 0x33, 0]);
        expected_memory[0x30025] |= 1; // Destination code descriptor accessed.

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!((cpu.cpl, cpu.cs.value, cpu.ip), (3, 0x0023, 0x0500));
        assert_eq!((cpu.ss.value, cpu.sp), (0x0013, 0x7FFA));
        assert_eq!(memory, expected_memory);

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        caller.ip = 0x0105;
        assert_eq!(CpuSnapshot::new(&cpu), caller);
        assert_eq!(memory, expected_memory);
    }
}

#[test]
fn call_gate_checks_candidate_ss_and_frame_space_before_destination_offset() {
    for (ss, sp, stack_limit, expected) in [
        (0, 0x0100, 0xFFFF, (10, 0)),
        (0x0028, 8, 6, (12, 0)),
        (0x0028, 4, 0xFFFF, (12, 0)),
    ] {
        let (mut cpu, mut memory) = gate_fixture(ss, sp, stack_limit);
        // The gate offset is 0500h, outside this code segment.
        write_descriptor(&mut memory, 0x30020, 0x10000, 0x04FF, 0x9A);
        check_gate_fault(&mut cpu, &mut memory, expected);
    }
}

#[test]
fn call_gate_validates_all_frame_backing_memory_before_writing() {
    for available in 0..8 {
        let (mut cpu, mut memory) = gate_fixture(0x0028, 8, 0xFFFF);
        // Place the candidate stack after code, TSS and GDT. Truncating it
        // must not prevent the earlier validation from reaching the write.
        write_descriptor(&mut memory, 0x30028, 0x40000, 0xFFFF, 0x92);
        memory.resize(0x40000 + available, 0xCC);
        let original_memory = memory.clone();
        let mut expected_cpu = CpuSnapshot::new(&cpu);
        // A host memory error is not a guest fault: decoding has advanced IP.
        expected_cpu.ip = 0x0105;
        assert!(matches!(
            cpu.step(memory.as_mut_slice()),
            Err(CpuError::MemoryError(_))
        ));
        assert_eq!(CpuSnapshot::new(&cpu), expected_cpu);
        assert_eq!(
            memory, original_memory,
            "available={available}: no partial frame writes"
        );
    }
}

struct SuccessfulGate {
    cpu: Cpu,
    memory: Vec<u8>,
    caller: CpuSnapshot,
    return_ip: u16,
}

fn check_successful_gate(
    level: u8,
    indirect: bool,
    stack: (u16, u16, u16, u8), // TSS SP, final SP, limit, descriptor access byte
    flags: u16,
) -> SuccessfulGate {
    let (initial_sp, final_sp, stack_limit, stack_access) = stack;
    let ss_selector = 0x0028 | u16::from(level);
    let (mut cpu, mut memory) = gate_fixture(ss_selector, initial_sp, stack_limit);
    cpu.flags = flags;
    [cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.bp, cpu.si, cpu.di] =
        [0xA55A, 0x1234, 0x5678, 0x9ABC, 0xDEF0, 0x2468, 0x1357];
    // Valid caller data segments must survive both the call and an outer RETF.
    for reg in [SegmentReg::Ds, SegmentReg::Es] {
        cpu.set_segment_state(
            reg,
            SegmentState::from_descriptor(
                0x0013,
                SegmentDescriptor {
                    base: 0x18000,
                    limit: 0xFFFF,
                    access: 0xF3,
                },
            ),
        );
    }
    let code_access = 0x9A | (level << 5);
    let stack_access = stack_access | (level << 5);
    write_descriptor(&mut memory, 0x30020, 0x24000, 0x0500, code_access);
    write_descriptor(&mut memory, 0x30028, 0x2000, stack_limit, stack_access);
    // The selector stored in the gate has RPL=3. Loaded CS must use new CPL.
    memory[0x3001A..0x3001C].copy_from_slice(&[0x23, 0]);
    let tss_pair = TSS_BASE as usize + 2 + 4 * usize::from(level);
    memory[tss_pair..tss_pair + 2].copy_from_slice(&initial_sp.to_le_bytes());
    memory[tss_pair + 2..tss_pair + 4].copy_from_slice(&ss_selector.to_le_bytes());
    let return_ip = if indirect {
        // CALL FAR DS:[0200h], with an ignored FFFFh operand offset.
        memory[0x10100..0x10104].copy_from_slice(&[0xFF, 0x1E, 0, 2]);
        memory[0x18200..0x18204].copy_from_slice(&[0xFF, 0xFF, 0x1B, 0]);
        0x0104u16
    } else {
        memory[0x10101..0x10103].copy_from_slice(&[0xFF, 0xFF]);
        0x0105u16
    };
    // Fetching and executing RETF also checks that CS uses its new cached base.
    memory[0x24500] = 0xCB;
    memory[0x10000 + usize::from(return_ip)] = 0x90;
    let caller = CpuSnapshot::new(&cpu);
    let mut expected_cpu = caller;
    expected_cpu.cpl = level;
    expected_cpu.ip = 0x0500;
    expected_cpu.general[4] = final_sp;
    expected_cpu.segments[0] = (
        0x0020 | u16::from(level),
        Some((0x24000, 0x0500, code_access)),
    );
    expected_cpu.segments[3] = (ss_selector, Some((0x2000, stack_limit, stack_access)));
    let mut expected_memory = memory.clone();
    let frame_address = 0x2000 + usize::from(final_sp);
    expected_memory[frame_address..frame_address + 8].copy_from_slice(&[
        if indirect { 4 } else { 5 },
        1, // Next IP, not the gate offset
        0x33,
        0, // Caller CS
        0xFE,
        0x7F, // Caller SP
        0x13,
        0, // Caller SS
    ]);
    expected_memory[0x30025] |= 1;
    expected_memory[0x3002D] |= 1;
    assert!(matches!(
        cpu.step(memory.as_mut_slice()).unwrap(),
        CpuStepResult::Continue
    ));
    let mut actual_cpu = CpuSnapshot::new(&cpu);
    // A in the cache is not used by the emulator. Check cached permissions
    // independently of that bookkeeping bit; the in-memory A bits are asserted.
    for index in [0, 3] {
        actual_cpu.segments[index].1.as_mut().unwrap().2 &= !1;
        expected_cpu.segments[index].1.as_mut().unwrap().2 &= !1;
    }
    assert_eq!(actual_cpu, expected_cpu);
    assert_eq!(
        memory, expected_memory,
        "only the new frame and segment A bits may change"
    );
    SuccessfulGate {
        cpu,
        memory,
        caller,
        return_ip,
    }
}

#[test]
fn call_gate_installs_zero_parameter_transfer_for_both_encodings_and_all_inner_levels() {
    for level in 0..=2 {
        for indirect in [false, true] {
            for flags in [0x3202, 0x0FD7] {
                check_successful_gate(level, indirect, (0x0100, 0x00F8, 0xFFFF, 0x92), flags);
            }
        }
    }
}

#[test]
fn call_gate_writes_complete_frames_at_exact_and_wrapping_stack_boundaries() {
    for stack in [
        (8, 0, 7, 0x92),
        (0, 0xFFF8, 0xFFFF, 0x92),
        (9, 1, 0xFFFF, 0x92),
        (0x0100, 0x00F8, 0x00F7, 0x96),
        (0, 0xFFF8, 0xFFF7, 0x96),
    ] {
        check_successful_gate(0, false, stack, 0x3202);
    }
}

#[test]
fn call_gate_return_frame_allows_retf_back_to_the_caller() {
    for level in 0..=2 {
        for indirect in [false, true] {
            let SuccessfulGate {
                mut cpu,
                mut memory,
                mut caller,
                return_ip,
            } = check_successful_gate(level, indirect, (0x0100, 0x00F8, 0xFFFF, 0x92), 0x3202);
            let written_memory = memory.clone();
            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));
            caller.ip = return_ip;
            assert_eq!(CpuSnapshot::new(&cpu), caller);
            assert_eq!(memory, written_memory, "RETF must not rewrite the frame");
            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!(cpu.ip, return_ip + 1, "resume fetching from caller CS");
        }
    }
}
