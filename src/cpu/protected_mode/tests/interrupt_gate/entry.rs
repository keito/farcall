use super::*;
use crate::cpu::protected_mode::SegmentDescriptor;
use crate::cpu::{CpuStepResult, SegmentState};
use crate::registers::SegmentReg;

// Intel 80286/80287 PRM (1987), PDF p. 257 (printed B-49): same-level
// frames, CS RPL, and clearing TF/NT while only interrupt gates clear IF.
const RETURN_IP: u16 = 0x4567;
const HANDLER_IP: u16 = 0x3456;
const HANDLER_ADDRESS: usize = 0x13456;
const STACK_BASE: usize = 0x20000;

fn setup(gate_access: u8, code_access: u8, flags: u16, sp: u16, limit: u16) -> (Cpu, Vec<u8>) {
    let (mut cpu, mut memory) = fixture(VECTOR, gate_access);
    memory.resize(0x30000, 0xCC);
    set_handler_code(&mut memory, code_access, HANDLER_IP, 0xFFFF);
    [cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.bp, cpu.si, cpu.di] =
        [0xA55A, 0x1234, 0x5678, 0x9ABC, 0xDEF0, 0x2468, 0x1357];
    cpu.cs = SegmentState::from_descriptor(
        0x0033,
        SegmentDescriptor {
            base: 0x4000,
            limit: 0xFFFF,
            access: 0xFB,
        },
    );
    cpu.ss = SegmentState::from_descriptor(
        0x0023,
        SegmentDescriptor {
            base: STACK_BASE as u32,
            limit,
            access: 0xF3,
        },
    );
    for (reg, selector, base) in [
        (SegmentReg::Ds, 0x002B, 0x6000),
        (SegmentReg::Es, 0x003B, 0x8000),
    ] {
        cpu.set_segment_state(
            reg,
            SegmentState::from_descriptor(
                selector,
                SegmentDescriptor {
                    base,
                    limit: 0xFFFF,
                    access: 0xF3,
                },
            ),
        );
    }
    cpu.flags = flags;
    cpu.sp = sp;
    cpu.halted = true;
    // The return CS descriptor already has its accessed bit set.
    memory[0x2030..0x2038].copy_from_slice(&[0xFF, 0xFF, 0, 0x40, 0, 0xFB, 0, 0]);
    let [low, high] = limit.to_le_bytes();
    memory[0x2020..0x2028].copy_from_slice(&[low, high, 0, 0, 2, 0xF3, 0, 0]);
    memory[HANDLER_ADDRESS] = 0x90; // NOP verifies the installed CS base.
    (cpu, memory)
}

fn check_entry(
    gate_access: u8,
    code_access: u8,
    error_code: Option<u16>,
    flags: u16,
    expected_flags: u16,
    stack: (u16, u16, u16), // Initial SP, expected frame SP, inclusive limit.
) -> (Cpu, Vec<u8>, CpuSnapshot) {
    let (sp, frame_sp, limit) = stack;
    let (mut cpu, mut memory) = setup(gate_access, code_access, flags, sp, limit);
    let before = CpuSnapshot::new(&cpu);
    let mut expected_cpu = before;
    expected_cpu.general[4] = frame_sp;
    expected_cpu.segments[0] = (0x001B, Some((0x10000, 0xFFFF, code_access)));
    expected_cpu.ip = HANDLER_IP;
    expected_cpu.flags = expected_flags;
    expected_cpu.halted = false;
    let mut expected_memory = memory.clone();
    let [flags_low, flags_high] = flags.to_le_bytes();
    let mut frame = Vec::new();
    if let Some(code) = error_code {
        frame.extend_from_slice(&code.to_le_bytes());
    }
    frame.extend_from_slice(&[0x67, 0x45, 0x33, 0, flags_low, flags_high]);
    let address = STACK_BASE + usize::from(frame_sp);
    expected_memory[address..address + frame.len()].copy_from_slice(&frame);
    expected_memory[0x201D] |= 1; // Destination code descriptor's accessed bit.

    cpu.enter_protected_mode_interrupt(
        &mut memory,
        VECTOR,
        RETURN_IP,
        error_code.is_none(),
        error_code,
    )
    .expect("same-CPL interrupt entry must complete without a host panic");
    let mut actual_cpu = CpuSnapshot::new(&cpu);
    // Existing code does not depend on the cached A bit. Check its architectural
    // effect in descriptor memory, independently of cache bookkeeping.
    actual_cpu.segments[0].1.as_mut().unwrap().2 &= !1;
    expected_cpu.segments[0].1.as_mut().unwrap().2 &= !1;
    assert_eq!(actual_cpu, expected_cpu);
    assert_eq!(
        memory, expected_memory,
        "only the frame and code accessed bit may change"
    );
    (cpu, memory, before)
}

#[test]
fn same_level_entry_installs_the_complete_frame_state_and_gate_specific_flags() {
    for (gate_access, flags, expected_flags) in [
        (0xE6, 0x7FD7, 0x3CD7),
        (0xE7, 0x7FD7, 0x3ED7),
        (0xE6, 0x7DD7, 0x3CD7),
        (0xE7, 0x7DD7, 0x3CD7),
        (0xE6, 0x3ED7, 0x3CD7),
        (0xE7, 0x3ED7, 0x3ED7),
    ] {
        for code_access in [0xFA, 0x9E] {
            for (error_code, frame_sp) in
                [(None, 0x00FA), (Some(0), 0x00F8), (Some(0xABCD), 0x00F8)]
            {
                let (mut cpu, mut memory, _) = check_entry(
                    gate_access,
                    code_access,
                    error_code,
                    flags,
                    expected_flags,
                    (0x0100, frame_sp, 0xFFFF),
                );
                assert!(matches!(
                    cpu.step(&mut memory).unwrap(),
                    CpuStepResult::Continue
                ));
                assert_eq!(
                    cpu.ip, 0x3457,
                    "fetch the NOP through the installed CS cache"
                );
            }
        }
    }
}

#[test]
fn same_level_entry_accepts_exact_fit_and_wrapped_stack_pointers() {
    for (error_code, sp, frame_sp, limit) in [
        (None, 0, 0xFFFA, 0xFFFF),
        (Some(0), 0, 0xFFF8, 0xFFFF),
        (Some(0xABCD), 0, 0xFFF8, 0xFFFF),
        (None, 6, 0, 5),
        (Some(0), 8, 0, 7),
        (None, 9, 3, 0xFFFF),
        (Some(0), 9, 1, 0xFFFF),
    ] {
        check_entry(
            0xE6,
            0xFA,
            error_code,
            0x7FD7,
            0x3CD7,
            (sp, frame_sp, limit),
        );
    }
}

#[test]
fn same_level_interrupt_frames_allow_iret_after_discarding_any_error_word() {
    for (gate_access, expected_flags) in [(0xE6, 0x3CD7), (0xE7, 0x3ED7)] {
        for code_access in [0xFA, 0x9E] {
            for (error_code, frame_sp) in
                [(None, 0x00FA), (Some(0), 0x00F8), (Some(0xABCD), 0x00F8)]
            {
                let (mut cpu, mut memory, mut caller) = check_entry(
                    gate_access,
                    code_access,
                    error_code,
                    0x7FD7,
                    expected_flags,
                    (0x0100, frame_sp, 0xFFFF),
                );
                let steps = if error_code.is_some() {
                    // The guest handler removes the error word, then executes IRET.
                    memory[HANDLER_ADDRESS..HANDLER_ADDRESS + 4]
                        .copy_from_slice(&[0x83, 0xC4, 2, 0xCF]);
                    2
                } else {
                    memory[HANDLER_ADDRESS] = 0xCF;
                    1
                };
                let original_memory = memory.clone();
                for _ in 0..steps {
                    assert!(matches!(
                        cpu.step(&mut memory).unwrap(),
                        CpuStepResult::Continue
                    ));
                }
                caller.ip = RETURN_IP;
                caller.halted = false;
                assert_eq!(CpuSnapshot::new(&cpu), caller);
                assert_eq!(
                    memory, original_memory,
                    "the handler must leave the frame intact"
                );
            }
        }
    }
}
