use super::super::{SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuError, CpuModel, CpuStepResult, MemoryError};
use crate::registers::Reg16;
use crate::registers::SegmentReg;

// LMSW r/m16: 0F 01 /6. Intel 286 PRM (1987), PDF page 275, printed B-67:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=275
// FLAGS are unchanged; a word at FFFFh raises interrupt 13 in real mode.
// LMSW can set PE, but cannot clear an already-set PE. Successful loads assert
// the four functional MSW bits, without specifying reserved bits 15..4. Setting
// PE does not reload segment registers or their cached descriptors.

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
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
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

fn segments(cpu: &Cpu) -> [(u16, Option<(u32, u16, u8)>); 4] {
    [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(|state| {
        (
            state.value,
            state
                .cache
                .as_ref()
                .map(|cache| (cache.base, cache.limit, cache.access)),
        )
    })
}

fn install_protected_segments(cpu: &mut Cpu) {
    // Start at CPL 0 with PE already set, independently of LMSW mode entry.
    // Distinct cache contents catch accidental reloading from selector << 4.
    cpu.cs = SegmentState::from_protected_mode_descriptor(
        0x0008,
        SegmentDescriptor {
            base: 0x10000,
            limit: 0x2345,
            access: 0x9B,
        },
    );
    cpu.ds = SegmentState::from_protected_mode_descriptor(
        0x0010,
        SegmentDescriptor {
            base: 0x21003,
            limit: 0x3456,
            access: 0x93,
        },
    );
    cpu.es = SegmentState::from_null_segment(0);
    cpu.ss = SegmentState::from_protected_mode_descriptor(
        0x0018,
        SegmentDescriptor {
            base: 0x33007,
            limit: 0x5678,
            access: 0x93,
        },
    );
}

fn check_pe_load(cpu: &mut Cpu, memory: &mut [u8], expected_low_bits: u16, next_ip: u16) {
    let saved = registers(cpu);
    let saved_segments = segments(cpu);
    let saved_tables = tables(cpu);
    let flags = cpu.flags;
    let original_memory = memory.to_vec();

    step(cpu, memory);

    assert_eq!(cpu.msw & 0x000F, expected_low_bits);
    assert_eq!(cpu.ip, next_ip);
    assert_eq!(cpu.flags, flags, "LMSW preserves every FLAGS bit");
    assert_eq!(registers(cpu), saved);
    assert_eq!(
        segments(cpu),
        saved_segments,
        "LMSW must not reload segment caches"
    );
    assert_eq!(tables(cpu), saved_tables);
    assert!(!cpu.halted);
    assert!(memory == original_memory, "LMSW only reads its source");
}

#[test]
fn i286_lmsw_register_sources_set_pe_and_preserve_flags_and_segment_caches() {
    for source in 0..8u8 {
        for initial in [0xFFF0, 0xFFFE] {
            for control_bits in [
                0x0001, 0x0003, 0x0005, 0x0007, 0x0009, 0x000B, 0x000D, 0x000F,
            ] {
                for flags in [0x0002, 0x0FD7] {
                    let (mut cpu, mut memory) = setup(&[0x26, 0x0F, 0x01, 0xF0 | source]);
                    cpu.msw = initial;
                    cpu.flags = flags;
                    cpu.set_reg(Reg16::try_from(source).unwrap(), 0xA5A0 | control_bits);

                    check_pe_load(&mut cpu, &mut memory, control_bits, 0x0104);
                }
            }
        }
    }
}

#[test]
fn i286_lmsw_register_sources_cannot_clear_pe_but_replace_mp_em_and_ts() {
    let cases = [
        (0x0000, 0x0001),
        (0x0002, 0x0003),
        (0x0004, 0x0005),
        (0x0006, 0x0007),
        (0x0008, 0x0009),
        (0x000A, 0x000B),
        (0x000C, 0x000D),
        (0x000E, 0x000F),
    ];
    for source in 0..8u8 {
        for initial in [0xFFF1, 0xFFFF] {
            for (operand, expected) in cases {
                for flags in [0x0002, 0x0FD7] {
                    let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0xF0 | source]);
                    install_protected_segments(&mut cpu);
                    cpu.msw = initial;
                    cpu.flags = flags;
                    cpu.set_reg(Reg16::try_from(source).unwrap(), operand);

                    check_pe_load(&mut cpu, &mut memory, expected, 0x0103);
                }
            }
        }
    }
}

#[test]
fn i286_lmsw_memory_sources_set_pe_and_preserve_it_once_set() {
    // Literal MSW/operand/result triples cover setting PE and both source PE
    // values after entry, while also changing the other three control bits.
    let cases: &[(u16, u16, u16)] = &[
        (0xFFF0, 0xA5A1, 0x0001),
        (0xFFFE, 0x0001, 0x0001),
        (0xFFF1, 0xA5A0, 0x0001),
        (0xFFFF, 0xA5A2, 0x0003),
        (0xFFF3, 0xA5AE, 0x000F),
        (0xFFF5, 0xA5A9, 0x0009),
    ];
    for &(initial, operand, expected) in cases {
        for ss_override in [false, true] {
            let instruction: &[u8] = if ss_override {
                &[0x36, 0x0F, 0x01, 0x36, 0x00, 0x06] // LMSW [SS:0600h]
            } else {
                &[0x0F, 0x01, 0x36, 0x00, 0x06] // LMSW [DS:0600h]
            };
            let (mut cpu, mut memory) = setup(instruction);
            let base = if initial & 1 != 0 {
                install_protected_segments(&mut cpu);
                if ss_override { 0x33007 } else { 0x21003 }
            } else if ss_override {
                0x30000
            } else {
                0x20000
            };
            cpu.msw = initial;
            memory[base + 0x0600..base + 0x0602].copy_from_slice(&operand.to_le_bytes());

            check_pe_load(
                &mut cpu,
                &mut memory,
                expected,
                0x0100 + instruction.len() as u16,
            );
        }
    }
}

#[test]
fn i286_lmsw_set_pe_then_clear_attempt_remains_visible_through_smsw() {
    let (mut cpu, mut memory) = setup(&[
        0x0F, 0x01, 0xF0, // LMSW AX: enter protected mode.
        0xEB, 0x00, // JMP to the next instruction, flushing the instruction queue.
        0x0F, 0x01, 0xE3, // SMSW BX: observe PE.
        0x0F, 0x01, 0xF1, // LMSW CX: attempt PE=0, set MP/EM/TS.
        0x0F, 0x01, 0xE2, // SMSW DX: observe PE still set.
    ]);
    cpu.msw = 0xFFF0;
    cpu.ax = 0x0001;
    cpu.cx = 0x000E;
    let saved = registers(&cpu);
    let saved_segments = segments(&cpu);
    let flags = cpu.flags;
    let original_memory = memory.clone();

    check_pe_load(&mut cpu, &mut memory, 0x0001, 0x0103);
    step(&mut cpu, &mut memory); // Near JMP keeps the existing CS cache.
    step(&mut cpu, &mut memory);
    assert_eq!(cpu.bx & 0x000F, 0x0001);
    check_pe_load(&mut cpu, &mut memory, 0x000F, 0x010B);
    step(&mut cpu, &mut memory);
    assert_eq!(cpu.dx & 0x000F, 0x000F);

    let mut expected = saved;
    expected[3] = cpu.bx; // Ignore reserved MSW bits reported by SMSW.
    expected[2] = cpu.dx;
    assert_eq!(registers(&cpu), expected);
    assert_eq!(segments(&cpu), saved_segments);
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.ip, 0x010E);
    assert!(memory == original_memory);
}

#[test]
fn i286_lmsw_mode_entry_uses_cpl_zero_regardless_of_real_mode_cs_low_bits() {
    let instruction = [
        0x0F, 0x01, 0xF0, // LMSW AX: set PE without reloading CS.
        0xEB, 0x00, // Near JMP: flush the queue while preserving the old CS.
        0xEA, 0x20, 0x00, 0x08, 0x00, // Far JMP 0008:0020, a DPL-0 code segment.
    ];
    // Low bits in real-mode CS are address bits, not a privilege level.
    for real_cs in [0x1001u16, 0x1002, 0x1003, 0x1000] {
        for start_ip in [0x0100u16, 0xFFF6] {
            let (mut cpu, mut memory) = setup(&instruction);
            cpu.set_real_mode_segment(SegmentReg::Cs, real_cs);
            cpu.ip = start_ip;
            cpu.ax = 1;
            cpu.msw = 0xFFF0;
            cpu.gdtr.base = 0x40000; // Keep the GDT away from boundary-case code.
            cpu.gdtr.limit = 0x000F;
            let start = (usize::from(real_cs) << 4) + usize::from(start_ip);
            memory[start..start + instruction.len()].copy_from_slice(&instruction);
            // Entry 1: base=50000h, limit=FFFFh, present ring-0 code, accessed.
            memory[0x40008..0x40010].copy_from_slice(&[0xFF, 0xFF, 0x00, 0x00, 0x05, 0x9B, 0, 0]);
            memory[0x50020..0x50023].copy_from_slice(&[0xB8, 0xEF, 0xBE]);
            let saved_registers = registers(&cpu);
            let mut expected_segments = segments(&cpu);
            let original_memory = memory.clone();

            check_pe_load(&mut cpu, &mut memory, 1, start_ip + 3);
            step(&mut cpu, &mut memory); // The near jump must not reload CS.
            assert_eq!(segments(&cpu), expected_segments);
            assert_eq!(cpu.ip, start_ip + 5);
            assert!(
                matches!(cpu.step(&mut memory).unwrap(), CpuStepResult::Continue),
                "real-mode CS={real_cs:04X}: the first protected far jump must use CPL 0"
            );

            expected_segments[0] = (0x0008, Some((0x50000, 0xFFFF, 0x9B)));
            assert_eq!(segments(&cpu), expected_segments);
            assert_eq!(cpu.cpl, 0);
            assert_eq!(cpu.ip, 0x0020);
            step(&mut cpu, &mut memory);
            let mut expected_registers = saved_registers;
            expected_registers[0] = 0xBEEF;
            expected_registers[8] = 0x0008;
            assert_eq!(registers(&cpu), expected_registers);
            assert_eq!(segments(&cpu), expected_segments);
            assert_eq!(cpu.ip, 0x0023);
            assert_eq!(cpu.msw & 0xF, 1);
            assert_eq!(cpu.flags, 0x0FD7);
            assert!(memory == original_memory);
        }
    }
}

#[test]
fn i286_lmsw_at_nonzero_cpl_raises_gp_without_changing_state() {
    // Intel PRM, PDF page 275, B-67: LMSW requires CPL=0 in protected mode.
    // Use valid, backed operands so this specifically tests privilege rejection.
    for cpl in 1..=3u16 {
        for source in 0..10u8 {
            for operand in [0x0000u16, 0x000E, 0x000F] {
                let instruction = match source {
                    0..=7 => vec![0x26, 0x3E, 0x0F, 0x01, 0xF0 | source],
                    8 => vec![0x3E, 0x0F, 0x01, 0x36, 0x00, 0x06], // DS:0600h
                    _ => vec![0x36, 0x0F, 0x01, 0x36, 0x00, 0x06], // SS:0600h
                };
                let (mut cpu, mut memory) = setup(&instruction);
                install_protected_segments(&mut cpu);
                cpu.cpl = cpl as u8;
                for state in [&mut cpu.cs, &mut cpu.ds, &mut cpu.ss] {
                    state.value |= cpl;
                    state.cache.as_mut().unwrap().access |= (cpl as u8) << 5;
                }
                cpu.msw = 0xFFF9;
                if source < 8 {
                    cpu.set_reg(Reg16::try_from(source).unwrap(), operand);
                } else {
                    let base = if source == 8 { 0x21003 } else { 0x33007 };
                    memory[base + 0x600..base + 0x602].copy_from_slice(&operand.to_le_bytes());
                }
                let saved_registers = registers(&cpu);
                let saved_segments = segments(&cpu);
                let saved_tables = tables(&cpu);
                let original_memory = memory.clone();

                let result = cpu
                    .step(&mut memory)
                    .expect("LMSW privilege fault must reach the guest");
                assert!(
                    matches!(
                        result,
                        CpuStepResult::Interrupt {
                            vector: 13,
                            restart_ip: 0x0100
                        }
                    ),
                    "CPL={cpl}, source={source}, operand={operand:04X}: LMSW must raise #GP"
                );

                assert_eq!(cpu.ip, 0x0100, "restart at the first prefix");
                assert_eq!(cpu.msw, 0xFFF9);
                assert_eq!(u16::from(cpu.cpl), cpl);
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(segments(&cpu), saved_segments);
                assert_eq!(tables(&cpu), saved_tables);
                assert_eq!(cpu.flags, 0x0FD7);
                assert!(!cpu.halted);
                assert!(
                    memory == original_memory,
                    "reporting #GP must not push a frame"
                );
            }
        }
    }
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
