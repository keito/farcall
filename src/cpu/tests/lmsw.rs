use super::{Cpu, CpuError, CpuModel, CpuStepResult, MemoryError};
use crate::registers::Reg16;
use crate::registers::SegmentReg;

// LMSW r/m16: 0F 01 /6. Intel 286 PRM (1987), B-67:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=275
// FLAGS are unchanged; a word at FFFFh raises interrupt 13 in real mode.
// These tests keep both initial and source PE clear. Successful loads assert
// the four functional MSW bits, without specifying reserved bits 15..4.
// Entering protected mode and attempting to clear an already-set PE are outside
// this milestone.

fn registers(cpu: &Cpu) -> [u16; 12] {
    [
        cpu.ax,
        cpu.cx,
        cpu.dx,
        cpu.bx,
        cpu.sp,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.segment_reg(SegmentReg::Cs),
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Es),
        cpu.segment_reg(SegmentReg::Ss),
    ]
}

fn tables(cpu: &Cpu) -> (u32, u16, u32, u16) {
    (cpu.gdtr.base, cpu.gdtr.limit, cpu.idtr.base, cpu.idtr.limit)
}

fn setup(instruction: &[u8]) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x2345, 0x3456, 0x0200, 0x0800, 0x0400, 0x0010, 0x0020,
    ];
    cpu.set_segment_reg(SegmentReg::Cs, 0x1000);
    cpu.set_segment_reg(SegmentReg::Ds, 0x2000);
    cpu.set_segment_reg(SegmentReg::Es, 0x4000);
    cpu.set_segment_reg(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.msw = 0xFFFE;
    cpu.flags = 0x0FD7;
    cpu.gdtr.base = 0x654321;
    cpu.gdtr.limit = 0x4567;
    let mut memory = vec![0xCC; 0x60000];
    memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn step(cpu: &mut Cpu, memory: &mut [u8]) {
    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));
}

#[test]
fn i286_lmsw_all_register_sources_replace_msw_control_bits_and_preserve_flags() {
    for source in 0..8u8 {
        for initial in (0..=14u16).step_by(2) {
            for value in (0..=14u16).step_by(2) {
                for flags in [0x0002, 0x0FD7] {
                    let (mut cpu, mut memory) = setup(&[0x26, 0x0F, 0x01, 0xF0 | source]);
                    cpu.msw = 0xFFF0 | initial;
                    cpu.flags = flags;
                    // Alternate upper bits, including sources with bit 15 set.
                    // PE=0 is a test of bit 0, not of whether the word is zero.
                    let operand = if initial & 2 == 0 {
                        value
                    } else {
                        0xA5A0 | value
                    };
                    cpu.set_reg(Reg16::try_from(source).unwrap(), operand);
                    let saved = registers(&cpu);
                    let saved_tables = tables(&cpu);
                    let original_memory = memory.clone();

                    step(&mut cpu, &mut memory);

                    assert_eq!(
                        cpu.msw & 0x000F,
                        value,
                        "source={source}, old={initial:X}, new={value:X}"
                    );
                    assert_eq!(cpu.flags, flags, "LMSW preserves every FLAGS bit");
                    assert_eq!(cpu.ip, 0x0104);
                    assert_eq!(
                        registers(&cpu),
                        saved,
                        "source register is read, not overwritten"
                    );
                    assert_eq!(tables(&cpu), saved_tables);
                    assert!(memory == original_memory);
                }
            }
        }
    }
}

#[test]
fn i286_lmsw_memory_sources_cover_addressing_modes_and_segment_overrides() {
    // ModR/M without /6, displacement bytes, literal offset, default SS.
    // BX=0200, BP=0400, SI=0010, DI=0020 as set by setup().
    let forms: &[(u8, &[u8], u16, bool)] = &[
        (0x00, &[], 0x0210, false),
        (0x01, &[], 0x0220, false),
        (0x02, &[], 0x0410, true),
        (0x03, &[], 0x0420, true),
        (0x04, &[], 0x0010, false),
        (0x05, &[], 0x0020, false),
        (0x06, &[0x00, 0x03], 0x0300, false),
        (0x07, &[], 0x0200, false),
        (0x40, &[0xF0], 0x0200, false),
        (0x41, &[0xF0], 0x0210, false),
        (0x42, &[0xF0], 0x0400, true),
        (0x43, &[0xF0], 0x0410, true),
        (0x44, &[0xF0], 0x0000, false),
        (0x45, &[0xF0], 0x0010, false),
        (0x46, &[0xF0], 0x03F0, true),
        (0x47, &[0xF0], 0x01F0, false),
        (0x80, &[0x34, 0x12], 0x1444, false),
        (0x81, &[0x34, 0x12], 0x1454, false),
        (0x82, &[0x34, 0x12], 0x1644, true),
        (0x83, &[0x34, 0x12], 0x1654, true),
        (0x84, &[0x34, 0x12], 0x1244, false),
        (0x85, &[0x34, 0x12], 0x1254, false),
        (0x86, &[0x34, 0x12], 0x1634, true),
        (0x87, &[0x34, 0x12], 0x1434, false),
        (0x86, &[0x00, 0xFC], 0x0000, true), // Effective offset wraps; word fits.
    ];
    let prefixes: &[(&[u8], Option<usize>)] = &[
        (&[], None),
        (&[0x26], Some(0x40000)),
        (&[0x2E], Some(0x10000)),
        (&[0x36], Some(0x30000)),
        (&[0x3E], Some(0x20000)),
        (&[0x26, 0x3E], Some(0x20000)),
        (&[0x3E, 0x26], Some(0x40000)),
    ];
    for &(form, displacement, offset, default_ss) in forms {
        for &(prefix, override_base) in prefixes {
            for (initial, operand) in [(0xFFF0u16, 0xA5AEu16), (0xFFFE, 0x0002)] {
                for flags in [0x0002, 0x0FD7] {
                    let instruction: Vec<u8> = prefix
                        .iter()
                        .copied()
                        .chain([0x0F, 0x01, 0x30 | form])
                        .chain(displacement.iter().copied())
                        .collect();
                    let (mut cpu, mut memory) = setup(&instruction);
                    cpu.msw = initial;
                    cpu.flags = flags;
                    let segment_base =
                        override_base.unwrap_or(if default_ss { 0x30000 } else { 0x20000 });
                    let address = segment_base + usize::from(offset);
                    memory[address..address + 2].copy_from_slice(&operand.to_le_bytes());
                    let saved = registers(&cpu);
                    let saved_tables = tables(&cpu);
                    let original_memory = memory.clone();

                    step(&mut cpu, &mut memory);

                    assert_eq!(
                        cpu.msw & 0x000F,
                        operand & 0x000F,
                        "form={form:02X}, prefix={prefix:02X?}"
                    );
                    assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
                    assert_eq!(cpu.flags, flags);
                    assert_eq!(registers(&cpu), saved);
                    assert_eq!(tables(&cpu), saved_tables);
                    assert!(memory == original_memory, "LMSW must not write its source");
                }
            }
        }
    }
}

#[test]
fn i286_lmsw_memory_words_fit_through_fffe_including_unaligned_sources() {
    for offset in [0x0000u16, 0x0001, 0x0FFF, 0x7FFF, 0x8000, 0xFFFD, 0xFFFE] {
        let [lo, hi] = offset.to_le_bytes();
        let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0x36, lo, hi]);
        let address = 0x20000 + usize::from(offset);
        memory[address..address + 2].copy_from_slice(&[0x02, 0xA5]);
        let saved = registers(&cpu);
        let original_memory = memory.clone();

        step(&mut cpu, &mut memory);

        assert_eq!(cpu.msw & 0x000F, 2, "offset={offset:04X}");
        assert_eq!(cpu.ip, 0x0105);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(registers(&cpu), saved);
        assert!(memory == original_memory);
    }
}

#[test]
fn i286_lmsw_ffff_source_faults_before_reading_and_restarts_before_prefixes() {
    for prefixes in [
        &[][..],
        &[0x26],
        &[0x2E],
        &[0x36],
        &[0x3E],
        &[0x26, 0x2E, 0x36, 0x3E],
    ] {
        // Direct [FFFFh], or [BP+FBFFh] with BP=0400h (default SS).
        for operand in [&[0x36, 0xFF, 0xFF][..], &[0xB6, 0xFF, 0xFB]] {
            for short_ram in [false, true] {
                let instruction: Vec<u8> = prefixes
                    .iter()
                    .copied()
                    .chain([0x0F, 0x01])
                    .chain(operand.iter().copied())
                    .collect();
                let (mut cpu, mut memory) = setup(&instruction);
                if short_ram {
                    // Neither source byte exists in host RAM; #GP must still win.
                    memory.truncate(0x10100 + instruction.len());
                }
                let saved = registers(&cpu);
                let saved_tables = tables(&cpu);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(&mut memory).unwrap(),
                    CpuStepResult::Interrupt {
                        vector: 13,
                        restart_ip: 0x0100
                    }
                ));

                assert_eq!(cpu.ip, 0x0100);
                assert_eq!(cpu.msw, 0xFFFE, "fault must not load any source bits");
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(registers(&cpu), saved);
                assert_eq!(tables(&cpu), saved_tables);
                assert!(memory == original_memory);
            }
        }
    }
}

#[test]
fn i286_lmsw_boundary_fault_and_iret_preserve_msw_and_restart_ip() {
    let (mut cpu, mut memory) = setup(&[0x26, 0x3E, 0x0F, 0x01, 0x36, 0xFF, 0xFF]);
    let saved = registers(&cpu);
    memory[0x34..0x38].copy_from_slice(&[0x00, 0x04, 0x00, 0x50]); // Vector 13.
    memory[0x50400] = 0xCF; // IRET.
    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Interrupt {
            vector: 13,
            restart_ip: 0x0100
        }
    ));
    let mut expected_memory = memory.clone();
    expected_memory[0x307FA..0x30800].copy_from_slice(&[0x00, 0x01, 0x00, 0x10, 0xD7, 0x0F]);

    cpu.enter_interrupt(&mut memory, 13, 0x0100).unwrap();

    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x5000, 0x0400, 0x07FA)
    );
    assert_eq!(cpu.flags, 0x0CD7);
    assert_eq!(cpu.msw, 0xFFFE);
    assert!(
        memory == expected_memory,
        "one six-byte real-mode frame, no error code"
    );
    step(&mut cpu, &mut memory);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.ip, 0x0100);
    assert_eq!(cpu.flags, 0x0FD7);
    assert_eq!(cpu.msw, 0xFFFE);
    assert!(memory == expected_memory);
}

#[test]
fn i286_lmsw_truncated_valid_source_reports_host_memory_error_without_loading_msw() {
    for available in 0..2 {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.msw = 0xFFFE;
        cpu.flags = 0x0FD7;
        let mut memory = vec![0xCC; 0x0200 + available];
        memory[..5].copy_from_slice(&[0x0F, 0x01, 0x36, 0x00, 0x02]);
        if available == 1 {
            memory[0x0200] = 0x02;
        }
        let saved = registers(&cpu);
        let original_memory = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));

        assert_eq!(cpu.msw, 0xFFFE);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(registers(&cpu), saved);
        assert!(memory == original_memory);
        // Host RAM errors do not specify architectural IP rollback.
    }
}

#[test]
fn i286_lmsw_consumes_exact_opcode_modrm_and_displacement_bytes() {
    for instruction in [
        &[0x0F, 0x01, 0xF0][..],
        &[0x0F, 0x01, 0x36, 0x00, 0x02],
        &[0x3E, 0x0F, 0x01, 0x36, 0x00, 0x02],
    ] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.ip = 0x4000 - instruction.len() as u16;
        cpu.ax = 0x000E;
        cpu.flags = 0x0FD7;
        let mut memory = vec![0xCC; 0x4000];
        memory[usize::from(cpu.ip)..].copy_from_slice(instruction);
        memory[0x0200..0x0202].copy_from_slice(&[0x0E, 0x00]);
        let saved = registers(&cpu);
        let original_memory = memory.clone();

        step(&mut cpu, &mut memory);

        assert_eq!(cpu.ip, 0x4000);
        assert_eq!(cpu.msw & 0x000F, 0x000E);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(registers(&cpu), saved);
        assert!(memory == original_memory);
    }
}

#[test]
fn i286_lmsw_smsw_clts_round_trip_changes_only_the_requested_control_bits() {
    let (mut cpu, mut memory) = setup(&[
        0x0F, 0x01, 0xF0, // LMSW AX.
        0x0F, 0x01, 0xE3, // SMSW BX.
        0x0F, 0x06, // CLTS.
        0x0F, 0x01, 0xE1, // SMSW CX.
        0x90,
    ]);
    cpu.ax = 0x000E;
    cpu.msw = 0xFFF0;
    let original_memory = memory.clone();
    let saved = registers(&cpu);
    step(&mut cpu, &mut memory); // LMSW.
    assert_eq!(cpu.msw & 0x000F, 0x000E);
    assert_eq!(registers(&cpu), saved);
    step(&mut cpu, &mut memory); // SMSW BX.
    assert_eq!(cpu.bx & 0x000F, 0x000E);
    step(&mut cpu, &mut memory); // CLTS.
    assert_eq!(cpu.msw & 0x000F, 0x0006);
    step(&mut cpu, &mut memory); // SMSW CX.
    assert_eq!(cpu.cx & 0x000F, 0x0006);
    step(&mut cpu, &mut memory); // NOP.
    let mut expected = saved;
    expected[3] = cpu.bx; // Reserved MSW bits are outside these tests' scope.
    expected[1] = cpu.cx;
    assert_eq!(registers(&cpu), expected);
    assert_eq!(cpu.ip, 0x010C);
    assert_eq!(cpu.flags, 0x0FD7);
    assert!(memory == original_memory);
}
