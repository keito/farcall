use super::{Cpu, CpuError, CpuFault, CpuModel, CpuStepResult};
use crate::{memory::MemoryError, registers::SegmentReg};

// A 286 instruction must not wrap around the end of its code segment.
// AMD 80286 datasheet, PDF page 14:
// https://ftpmirror.your.org/pub/misc/bitsavers/components/amd/_dataSheets/1985_80286.pdf#page=14
// Helper-level rejection tests exercise the internal error contract; step-level
// tests verify that these errors become guest exception-13 events.

fn setup(model: CpuModel, start_ip: u16, instruction: &[u8]) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(model, 2);
    cpu.ip = start_ip;
    cpu.ax = 0xBE99;
    cpu.cx = 0x1234;
    cpu.sp = 0x0800;
    cpu.flags = 0x0FD7;
    let mut memory = vec![0xCC; 0x10000];
    for (index, &byte) in instruction.iter().enumerate() {
        memory[usize::from(start_ip.wrapping_add(index as u16))] = byte;
    }
    memory[0x0200..0x0202].copy_from_slice(&[0x34, 0x12]);
    memory[0x0800..0x0802].copy_from_slice(&[0x00, 0x01]);
    (cpu, memory)
}

fn registers(cpu: &Cpu) -> [u16; 12] {
    [
        cpu.ax,
        cpu.bx,
        cpu.cx,
        cpu.dx,
        cpu.si,
        cpu.di,
        cpu.bp,
        cpu.sp,
        cpu.segment_reg(SegmentReg::Cs),
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Es),
        cpu.segment_reg(SegmentReg::Ss),
    ]
}

#[test]
fn i286_byte_fetch_accepts_ffff_then_rejects_another_fetch_before_reading_memory() {
    let (mut cpu, memory) = setup(CpuModel::I80286, 0xFFFF, &[0xB0]);
    let before = (cpu.ax, cpu.cx, cpu.sp, cpu.flags);

    assert_eq!(cpu.fetch_next_byte_and_advance_ip(&memory).unwrap(), 0xB0);
    assert_eq!(cpu.ip, 0);
    assert_eq!(cpu.instruction_bytes, [0xB0]);

    // No backing memory is provided: boundary detection must happen first.
    assert!(matches!(
        cpu.fetch_next_byte_and_advance_ip(&[]),
        Err(CpuError::Fault(CpuFault::GeneralProtection(0)))
    ));
    assert_eq!(cpu.ip, 0, "a failed fetch must not advance IP");
    assert_eq!(
        cpu.instruction_bytes,
        [0xB0],
        "do not trace an unfetched byte"
    );
    assert_eq!((cpu.ax, cpu.cx, cpu.sp, cpu.flags), before);
}

#[test]
fn i286_word_fetch_propagates_the_fault_when_its_second_byte_would_wrap() {
    let (mut cpu, mut memory) = setup(CpuModel::I80286, 0xFFFF, &[0x34]);
    memory[0] = 0x12; // Backed, but must not be consumed as the high byte.
    let before = (cpu.ax, cpu.cx, cpu.sp, cpu.flags);

    assert!(matches!(
        cpu.fetch_next_word_and_advance_ip(&memory),
        Err(CpuError::Fault(CpuFault::GeneralProtection(0)))
    ));

    assert_eq!(cpu.ip, 0);
    assert_eq!(cpu.instruction_bytes, [0x34]);
    assert_eq!((cpu.ax, cpu.cx, cpu.sp, cpu.flags), before);
}

#[test]
fn i8088_fetch_wraps_for_prefixes_modrm_displacements_and_immediates() {
    let cases: &[(&[u8], u16, u16, u16)] = &[
        (&[0xB0, 0x42], 0xFFFF, 0xBE42, 0x0001),       // MOV AL, 42h
        (&[0xB8, 0x34, 0x12], 0xFFFE, 0x1234, 0x0001), // MOV AX, 1234h
        (&[0x26, 0x3E, 0xB0, 0x42], 0xFFFE, 0xBE42, 0x0002),
        (&[0x26, 0x3E, 0x90], 0xFFFF, 0xBE99, 0x0002), // Prefixes and NOP
        (&[0x8B, 0xC1], 0xFFFF, 0x1234, 0x0001),       // MOV AX, CX
        (&[0x8B, 0x86, 0x00, 0x02], 0xFFFD, 0x1234, 0x0001), // MOV AX, [BP+0200h]
    ];
    for &(instruction, start, expected_ax, expected_ip) in cases {
        let (mut cpu, mut memory) = setup(CpuModel::I8088, start, instruction);
        let before = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));

        assert_eq!(cpu.ax, expected_ax, "instruction={instruction:02X?}");
        assert_eq!(cpu.ip, expected_ip);
        assert_eq!((cpu.cx, cpu.sp, cpu.flags), (0x1234, 0x0800, 0x0FD7));
        assert_eq!(cpu.instruction_bytes, instruction);
        assert!(memory == before);
    }
}

#[test]
fn i286_instructions_can_consume_the_last_byte_of_the_segment() {
    let cases: &[(&[u8], u16, u16)] = &[
        (&[0xB0, 0x42], 0xFFFE, 0xBE42),
        (&[0xB8, 0x34, 0x12], 0xFFFD, 0x1234),
        (&[0x26, 0x3E, 0xB0, 0x42], 0xFFFC, 0xBE42),
        (&[0x8B, 0xC1], 0xFFFE, 0x1234),
        (&[0x8B, 0x86, 0x00, 0x02], 0xFFFC, 0x1234),
    ];
    for &(instruction, start, expected_ax) in cases {
        let (mut cpu, mut memory) = setup(CpuModel::I80286, start, instruction);
        let before = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));

        assert_eq!(cpu.ax, expected_ax, "instruction={instruction:02X?}");
        assert_eq!(cpu.ip, 0);
        assert_eq!((cpu.cx, cpu.sp, cpu.flags), (0x1234, 0x0800, 0x0FD7));
        assert_eq!(cpu.instruction_bytes, instruction);
        assert!(memory == before);
    }
}

#[test]
fn fetch_wrap_state_is_reset_after_a_jump_ending_at_ffff() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let (mut cpu, mut memory) = setup(model, 0xFFFE, &[0xEB, 0xFE]); // JMP FFFEh
        let before = memory.clone();

        // Each instruction ends at FFFFh and jumps back. A stale flag would
        // reject the next instruction's first byte on the second step.
        for _ in 0..2 {
            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!(cpu.ip, 0xFFFE);
            assert_eq!(cpu.instruction_bytes, [0xEB, 0xFE]);
        }

        assert_eq!(
            (cpu.ax, cpu.cx, cpu.sp, cpu.flags),
            (0xBE99, 0x1234, 0x0800, 0x0FD7)
        );
        assert!(memory == before);
    }
}

#[test]
fn fetch_wrap_state_is_reset_after_ret_at_ffff() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let (mut cpu, mut memory) = setup(model, 0xFFFF, &[0xC3]); // RET to 0100h
        memory[0x0100] = 0x90; // NOP at the return destination.
        let before = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!((cpu.ip, cpu.sp), (0x0100, 0x0802));
        assert_eq!(cpu.instruction_bytes, [0xC3]);

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!((cpu.ip, cpu.sp), (0x0101, 0x0802));
        assert_eq!(cpu.instruction_bytes, [0x90]);
        assert_eq!((cpu.ax, cpu.cx, cpu.flags), (0xBE99, 0x1234, 0x0FD7));
        assert!(memory == before);
    }
}

#[test]
fn i286_fetch_fault_events_restart_at_the_first_prefix_without_pushing_a_frame() {
    // Cover failures both inside the prefix loop (before InstructionContext
    // exists) and after dispatch, while fetching each kind of instruction byte.
    let cases: &[(&[u8], u16, usize)] = &[
        (&[0xB0, 0x42], 0xFFFF, 1),                         // Immediate byte
        (&[0x26, 0x3E, 0x90], 0xFFFE, 2),                   // Opcode after prefixes
        (&[0x26, 0x3E, 0xB0, 0x42], 0xFFFD, 3),             // Immediate after prefixed opcode
        (&[0x26, 0x3E, 0xB8, 0x34, 0x12], 0xFFFC, 4),       // High immediate byte
        (&[0x26, 0x3E, 0x8B, 0xC1], 0xFFFD, 3),             // ModR/M
        (&[0x26, 0x3E, 0x8B, 0x86, 0x00, 0x02], 0xFFFB, 5), // High displacement byte
        (&[0xF3, 0xA4], 0xFFFF, 1),                         // Opcode after REP
    ];
    for &(instruction, start, fetched) in cases {
        let (mut cpu, mut memory) = setup(CpuModel::I80286, start, instruction);
        let saved_registers = registers(&cpu);
        let flags = cpu.flags;
        let original_memory = memory.clone();

        let result = cpu
            .step(&mut memory)
            .expect("fetch faults must reach the guest");

        assert!(
            matches!(result, CpuStepResult::Interrupt { vector: 13, restart_ip } if restart_ip == start),
            "instruction={instruction:02X?}, start={start:04X}"
        );
        assert_eq!(cpu.ip, start, "rewind IP before Machine delivers the event");
        assert_eq!(registers(&cpu), saved_registers);
        assert_eq!(cpu.flags, flags);
        assert_eq!(cpu.instruction_bytes, instruction[..fetched]);
        assert!(
            memory == original_memory,
            "event creation must not push a frame"
        );
    }
}

#[test]
fn instruction_fetch_backing_memory_errors_are_not_converted_to_exception_13() {
    // An absent opcode, an incomplete prefix sequence, and incomplete
    // immediates are host backing-memory errors, not segment-limit faults.
    for input in [&[][..], &[0x26][..], &[0xB0][..], &[0x26, 0xB8, 0x34][..]] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.ax = 0xBE99;
        let saved_registers = registers(&cpu);
        let flags = cpu.flags;
        let mut memory = input.to_vec();

        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));

        assert_eq!(registers(&cpu), saved_registers);
        assert_eq!(cpu.flags, flags);
        assert_eq!(memory, input);
    }
}
