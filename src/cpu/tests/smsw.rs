use super::{Cpu, CpuError, CpuModel, CpuStepResult, MemoryError};
use crate::registers::SegmentReg;

// 286 SMSW (0F 01 /4) stores MSW into r/m16, without changing FLAGS or MSW.
// In real mode a memory destination at FFFFh raises interrupt 13, restarting
// at the instruction's first prefix. Intel 286 manual, B-103 and chapter 5:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf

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

fn setup(instruction: &[u8]) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x2345, 0x3456, 0x0200, 0x0800, 0x0400, 0x0010, 0x0020,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    let mut memory = vec![0xCC; 0x60000];
    memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn step(cpu: &mut Cpu, memory: &mut [u8]) {
    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));
}

#[test]
fn i286_smsw_ax_reports_reset_msw_without_changing_flags_or_memory() {
    let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0xE0]);
    assert_eq!(cpu.msw, 0xFFF0, "286 MSW reset value");
    let flags = cpu.flags;
    let mut expected = registers(&cpu);
    expected[0] = 0xFFF0;
    let original_memory = memory.clone();

    step(&mut cpu, &mut memory);

    assert_eq!(registers(&cpu), expected);
    assert_eq!(cpu.ip, 0x0103);
    assert_eq!(cpu.msw, 0xFFF0);
    assert_eq!(cpu.flags, flags);
    assert!(memory == original_memory);
}

#[test]
fn i286_smsw_register_destinations_copy_current_msw_and_preserve_every_flag() {
    for destination in 0..8 {
        // All MP/EM/TS combinations, with PE=0 for real mode and reserved
        // upper bits set as on the 286. This catches a hard-coded reset value.
        for msw in [
            0xFFF0, 0xFFF2, 0xFFF4, 0xFFF6, 0xFFF8, 0xFFFA, 0xFFFC, 0xFFFE,
        ] {
            for flags in [0x0002, 0x0FD7] {
                for prefix in [None, Some(0x26), Some(0x2E), Some(0x36), Some(0x3E)] {
                    let instruction: Vec<u8> = prefix
                        .into_iter()
                        .chain([0x0F, 0x01, 0xE0 | destination as u8])
                        .collect();
                    let (mut cpu, mut memory) = setup(&instruction);
                    cpu.msw = msw;
                    cpu.flags = flags;
                    let mut expected = registers(&cpu);
                    expected[destination] = msw;
                    let original_memory = memory.clone();

                    step(&mut cpu, &mut memory);

                    assert_eq!(
                        registers(&cpu),
                        expected,
                        "destination={destination}, MSW={msw:04X}, prefix={prefix:?}"
                    );
                    assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
                    assert_eq!(cpu.msw, msw);
                    assert_eq!(cpu.flags, flags);
                    assert!(
                        memory == original_memory,
                        "register SMSW must not read or write its destination as memory"
                    );
                }
            }
        }
    }
}

#[test]
fn i286_smsw_memory_destinations_cover_addressing_modes_and_segment_overrides() {
    // ModR/M base bits without /4, displacement, effective offset, default SS.
    // Literal offsets use BX=0200, BP=0400, SI=0010, DI=0020 from setup().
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
        (0x86, &[0x00, 0xFC], 0x0000, true), // Effective address wraps; store fits.
    ];
    for &(form, displacement, offset, default_ss) in forms {
        for prefix in [None, Some(0x26), Some(0x2E), Some(0x36), Some(0x3E)] {
            for msw in [0xFFF0u16, 0xFFFE] {
                for flags in [0x0002, 0x0FD7] {
                    let instruction: Vec<u8> = prefix
                        .into_iter()
                        .chain([0x0F, 0x01, 0x20 | form])
                        .chain(displacement.iter().copied())
                        .collect();
                    let (mut cpu, mut memory) = setup(&instruction);
                    cpu.msw = msw;
                    cpu.flags = flags;
                    let segment_base = match prefix {
                        Some(0x26) => 0x40000,
                        Some(0x2E) => 0x10000,
                        Some(0x36) => 0x30000,
                        Some(0x3E) => 0x20000,
                        None if default_ss => 0x30000,
                        None => 0x20000,
                        _ => unreachable!(),
                    };
                    let saved = registers(&cpu);
                    let mut expected_memory = memory.clone();
                    let address = segment_base + usize::from(offset);
                    expected_memory[address..address + 2].copy_from_slice(&msw.to_le_bytes());

                    step(&mut cpu, &mut memory);

                    assert_eq!(registers(&cpu), saved);
                    assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
                    assert_eq!(cpu.msw, msw);
                    assert_eq!(cpu.flags, flags);
                    assert!(
                        memory == expected_memory,
                        "write only selected word: form={form:02X}, prefix={prefix:?}, offset={offset:04X}"
                    );
                }
            }
        }
    }
}

#[test]
fn i286_smsw_memory_words_fit_through_fffe_including_unaligned_destinations() {
    for offset in [0x0000u16, 0x0001, 0x0FFD, 0x7FFF, 0x8000, 0xFFFD, 0xFFFE] {
        let [low, high] = offset.to_le_bytes();
        let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0x26, low, high]);
        cpu.msw = 0xFFFA;
        cpu.flags = 0x0FD7;
        let saved = registers(&cpu);
        let mut expected_memory = memory.clone();
        let address = 0x20000 + usize::from(offset);
        expected_memory[address..address + 2].copy_from_slice(&[0xFA, 0xFF]);

        step(&mut cpu, &mut memory);

        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0105);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFA);
        assert!(memory == expected_memory);
    }
}

#[test]
fn i286_smsw_ffff_destination_faults_before_writing_and_restarts_before_prefixes() {
    for prefixes in [
        &[][..],
        &[0x26],
        &[0x2E],
        &[0x36],
        &[0x3E],
        &[0x26, 0x2E, 0x36, 0x3E],
    ] {
        // Direct memory selects DS by default; BP+FBFFh selects SS by default.
        for operand in [&[0x26, 0xFF, 0xFF][..], &[0xA6, 0xFF, 0xFB]] {
            for short_ram in [false, true] {
                let instruction: Vec<u8> = prefixes
                    .iter()
                    .copied()
                    .chain([0x0F, 0x01])
                    .chain(operand.iter().copied())
                    .collect();
                let (mut cpu, mut memory) = setup(&instruction);
                cpu.flags = 0x0FD7;
                cpu.msw = 0xFFFE;
                if short_ram {
                    // Segment violation must beat host RAM allocation errors.
                    memory.truncate(0x10100 + instruction.len());
                }
                let saved = registers(&cpu);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(&mut memory).unwrap(),
                    CpuStepResult::Interrupt { vector: 13, .. }
                ));

                assert_eq!(
                    cpu.ip, 0x0100,
                    "restart includes every prefix and 0F escape byte"
                );
                assert_eq!(registers(&cpu), saved);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFE);
                assert!(
                    memory == original_memory,
                    "do not write a low byte or wrap a high byte to segment offset zero"
                );
            }
        }
    }
}

#[test]
fn i286_smsw_boundary_fault_entry_and_iret_preserve_the_restart_address() {
    let (mut cpu, mut memory) = setup(&[0x26, 0x3E, 0x0F, 0x01, 0x26, 0xFF, 0xFF]);
    cpu.flags = 0x0FD7;
    let saved = registers(&cpu);
    let original_memory = memory.clone();
    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Interrupt { vector: 13, .. }
    ));
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.ip, 0x0100);
    assert!(memory == original_memory);
    memory[13 * 4..13 * 4 + 4].copy_from_slice(&[0x00, 0x04, 0x00, 0x50]);
    memory[0x50400] = 0xCF; // Handler: IRET.
    let mut expected_memory = memory.clone();
    expected_memory[0x307FA..0x30800].copy_from_slice(&[
        0x00, 0x01, 0x00, 0x10, 0xD7, 0x0F, // IP, CS, FLAGS, no real-mode error code.
    ]);

    cpu.enter_interrupt(&mut memory, 13, cpu.ip).unwrap();

    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x5000, 0x0400, 0x07FA)
    );
    assert_eq!(cpu.flags, 0x0CD7);
    assert!(memory == expected_memory);
    step(&mut cpu, &mut memory);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.ip, 0x0100);
    assert_eq!(cpu.flags, 0x0FD7);
    assert_eq!(cpu.msw, 0xFFF0);
    assert!(memory == expected_memory);
}

#[test]
fn i286_smsw_consumes_exact_opcode_modrm_and_displacement_bytes() {
    for instruction in [
        &[0x0F, 0x01, 0xE0][..],             // SMSW AX, no immediate or memory read.
        &[0x0F, 0x01, 0x26, 0x00, 0x02][..], // SMSW [0200h].
        &[0x3E, 0x0F, 0x01, 0x26, 0x00, 0x02][..],
    ] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.ip = 0x4000 - instruction.len() as u16;
        let mut memory = vec![0xCC; 0x4000];
        memory[usize::from(cpu.ip)..].copy_from_slice(instruction);
        let flags = cpu.flags;
        let mut expected = registers(&cpu);
        let mut expected_memory = memory.clone();
        if instruction == [0x0F, 0x01, 0xE0] {
            expected[0] = 0xFFF0;
        } else {
            expected_memory[0x0200..0x0202].copy_from_slice(&[0xF0, 0xFF]);
        }

        step(&mut cpu, &mut memory);

        assert_eq!(registers(&cpu), expected);
        assert_eq!(cpu.ip, 0x4000);
        assert_eq!(cpu.flags, flags);
        assert_eq!(cpu.msw, 0xFFF0);
        assert!(memory == expected_memory);
    }
}

#[test]
fn i286_smsw_truncated_destination_returns_memory_error_without_partial_write() {
    for length in [0x0200, 0x0201] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.flags = 0x0FD7;
        let mut memory = vec![0xCC; length];
        memory[..5].copy_from_slice(&[0x0F, 0x01, 0x26, 0x00, 0x02]);
        let saved = registers(&cpu);
        let original_memory = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));

        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFF0);
        assert!(memory == original_memory);
        // Host allocation failures do not specify architectural IP rollback.
    }
}
