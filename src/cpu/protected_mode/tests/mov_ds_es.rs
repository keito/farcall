use super::super::Cpu;
use crate::cpu::tests::support::segment_caches as segments;
use crate::cpu::{CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// A successful segment-register load sets the accessed bit in the descriptor
// table, not just in the cached copy. Intel 80286/80287 PRM (1987), PDF page
// 137, printed 7-11:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=137
// Exercise MOV itself; candidate validation remains read-only.

fn registers(cpu: &Cpu) -> [u16; 11] {
    [
        cpu.ax,
        cpu.cx,
        cpu.dx,
        cpu.bx,
        cpu.sp,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.flags,
        cpu.msw,
        u16::from(cpu.cpl),
    ]
}

fn destination_index(destination: SegmentReg) -> usize {
    match destination {
        SegmentReg::Ds => 1,
        SegmentReg::Es => 2,
        _ => unreachable!("these tests load DS or ES"),
    }
}

fn setup(
    destination: SegmentReg,
    memory_source: bool,
    selector: u16,
    access: u8,
    gdt_base: u32,
) -> (Cpu, Vec<u8>, u16) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        selector, 0x2345, 0x3456, 0x4567, 0x0800, 0x5678, 0x6789, 0x789A,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x3000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x2000);
    cpu.ip = 0x0100;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFF1;
    cpu.gdtr.base = gdt_base;
    cpu.gdtr.limit = 0x0077;
    let mut memory = vec![0xCC; (gdt_base as usize + 0x78).max(0x60000)];
    // Entry 13: base=50000h, limit=1234h. Neighbouring bytes remain sentinels
    // so modifying an RPL-shifted address or an entire word is detected.
    let entry = gdt_base as usize + 0x68;
    memory[entry..entry + 8].copy_from_slice(&[0x34, 0x12, 0, 0, 5, access, 0, 0]);
    let next_ip = if memory_source {
        // MOV DS/ES,[DS:0601h]. Loading DS must finish reading through old DS.
        let modrm = if matches!(destination, SegmentReg::Ds) {
            0x1E
        } else {
            0x06
        };
        memory[0x10100..0x10105].copy_from_slice(&[0x3E, 0x8E, modrm, 0x01, 0x06]);
        memory[0x30601..0x30603].copy_from_slice(&selector.to_le_bytes());
        cpu.ax = 0xA55A; // A register-only implementation must not pass this case.
        0x0105
    } else {
        let modrm = if matches!(destination, SegmentReg::Ds) {
            0xD8
        } else {
            0xC0
        };
        memory[0x10100..0x10102].copy_from_slice(&[0x8E, modrm]);
        0x0102
    };
    (cpu, memory, next_ip)
}

fn assert_segments_after_load(
    cpu: &Cpu,
    destination: SegmentReg,
    mut expected: [(u16, Option<(u32, u16, u8)>); 4],
) {
    let mut actual = segments(cpu);
    let index = destination_index(destination);
    // The architectural A-bit assertion checks GDT memory below. Allow either
    // representation of A in the newly loaded internal cache, while checking
    // every permission bit and preserving all other segment caches exactly.
    for state in [&mut actual[index], &mut expected[index]] {
        if let Some((_, _, access)) = &mut state.1 {
            *access &= !0x01;
        }
    }
    assert_eq!(actual, expected);
}

fn check_successful_load(destination: SegmentReg, memory_source: bool) {
    // Cover read-only/writable data, expand-down data, and both kinds of
    // readable code. The initial DPL-0 example uses RPL=0; the DPL-3 cases
    // permit every RPL while the caller stays at CPL 0.
    for (access, max_rpl) in [
        (0x92u8, 0u16),
        (0xF0, 3),
        (0xF2, 3),
        (0xF4, 3),
        (0xF6, 3),
        (0xFA, 3),
        (0xFE, 3),
    ] {
        for rpl in 0..=max_rpl {
            // The second entry straddles a physical 64 KiB boundary.
            for gdt_base in [0x20003, 0x1FF95] {
                let selector = 0x0068 | rpl;
                let (mut cpu, mut memory, next_ip) =
                    setup(destination, memory_source, selector, access, gdt_base);
                let saved_registers = registers(&cpu);
                let mut expected_segments = segments(&cpu);
                expected_segments[destination_index(destination)] =
                    (selector, Some((0x50000, 0x1234, access | 1)));
                let mut expected_memory = memory.clone();
                let access_address = gdt_base as usize + 0x68 + 5;
                expected_memory[access_address] = access | 1;

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Continue
                ));

                assert_eq!(
                    memory[access_address],
                    access | 1,
                    "MOV {destination}, source: update the GDT byte; selector={selector:04X}, access={access:02X}, memory_source={memory_source}"
                );
                assert!(
                    memory == expected_memory,
                    "only the selected descriptor's accessed bit may change"
                );
                assert_segments_after_load(&cpu, destination, expected_segments);
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(cpu.ip, next_ip);
                assert!(!cpu.halted);

                // Software can clear A while the selector remains loaded.
                // Reload through AX so the new DS permissions/base do not
                // affect where the second instruction reads its source.
                if !memory_source {
                    memory[access_address] = access;
                    cpu.ip = 0x0100;
                    assert!(matches!(
                        cpu.step(memory.as_mut_slice()).unwrap(),
                        CpuStepResult::Continue
                    ));
                    assert!(
                        memory == expected_memory,
                        "reloading the same selector must set A again"
                    );
                    assert_segments_after_load(&cpu, destination, expected_segments);
                    assert_eq!(registers(&cpu), saved_registers);
                    assert_eq!(cpu.ip, next_ip);
                }
            }
        }
    }
}

#[test]
fn protected_mov_ds_ax_sets_the_accessed_bit_in_the_gdt() {
    check_successful_load(SegmentReg::Ds, false);
}

#[test]
fn protected_mov_ds_ax_updates_the_descriptor_above_one_mib_without_aliasing() {
    let (mut cpu, mut memory, next_ip) = setup(SegmentReg::Ds, false, 0x0068, 0x92, 0x100000);
    let saved_registers = registers(&cpu);
    let mut expected_memory = memory.clone();
    expected_memory[0x10006D] = 0x93;

    assert!(matches!(
        cpu.step(memory.as_mut_slice()).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(
        (memory[0x10006D], memory[0x00006D]),
        (0x93, 0xCC),
        "set the high descriptor's accessed bit, preserving the low alias"
    );
    assert!(
        memory == expected_memory,
        "only the descriptor access byte may change"
    );
    assert_eq!(cpu.segment_reg(SegmentReg::Ds), 0x0068);
    assert_eq!(registers(&cpu), saved_registers);
    assert_eq!(cpu.ip, next_ip);
}

#[test]
fn protected_mov_es_ax_sets_the_accessed_bit_in_the_gdt() {
    check_successful_load(SegmentReg::Es, false);
}

#[test]
fn protected_mov_ds_from_memory_sets_the_accessed_bit_in_the_gdt() {
    check_successful_load(SegmentReg::Ds, true);
}

#[test]
fn protected_mov_es_from_memory_sets_the_accessed_bit_in_the_gdt() {
    check_successful_load(SegmentReg::Es, true);
}

#[test]
fn protected_mov_ds_es_with_accessed_already_set_preserves_descriptor_memory() {
    for destination in [SegmentReg::Ds, SegmentReg::Es] {
        for memory_source in [false, true] {
            let (mut cpu, mut memory, next_ip) =
                setup(destination, memory_source, 0x006B, 0xF3, 0x20003);
            let original_memory = memory.clone();
            let saved_registers = registers(&cpu);
            let mut expected_segments = segments(&cpu);
            expected_segments[destination_index(destination)] =
                (0x006B, Some((0x50000, 0x1234, 0xF3)));

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert!(memory == original_memory);
            assert_eq!(registers(&cpu), saved_registers);
            assert_eq!(segments(&cpu), expected_segments);
            assert_eq!(cpu.ip, next_ip);
        }
    }
}

#[test]
fn protected_mov_ds_es_null_selectors_do_not_write_descriptor_memory() {
    for destination in [SegmentReg::Ds, SegmentReg::Es] {
        for memory_source in [false, true] {
            for selector in 0..=3 {
                let (mut cpu, mut memory, next_ip) =
                    setup(destination, memory_source, selector, 0xF2, 0x20003);
                let original_memory = memory.clone();
                let saved_registers = registers(&cpu);
                let mut expected_segments = segments(&cpu);
                expected_segments[destination_index(destination)] = (selector, None);

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Continue
                ));

                assert!(
                    memory == original_memory,
                    "null selectors must not set an accessed bit"
                );
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(segments(&cpu), expected_segments);
                assert_eq!(cpu.ip, next_ip);
            }
        }
    }
}

#[test]
fn protected_mov_ds_es_rejected_loads_do_not_set_accessed_or_replace_the_cache() {
    for destination in [SegmentReg::Ds, SegmentReg::Es] {
        for memory_source in [false, true] {
            // Missing, wrong type, insufficient privilege, outside GDT limit.
            for (access, limit, vector) in [
                (0x72, 0x77, 11),
                (0x82, 0x77, 13),
                (0x92, 0x77, 13),
                (0xF2, 0x67, 13),
            ] {
                let (mut cpu, mut memory, _) =
                    setup(destination, memory_source, 0x006B, access, 0x20003);
                cpu.gdtr.limit = limit;
                let original_memory = memory.clone();
                let saved_registers = registers(&cpu);
                let saved_segments = segments(&cpu);

                assert!(matches!(cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Fault { fault, restart_ip: 0x0100 } if fault.vector() == vector));

                assert_eq!(cpu.ip, 0x0100, "restart at the prefix for memory sources");
                assert!(
                    memory == original_memory,
                    "rejected loads must not set A or push a frame"
                );
                assert_eq!(registers(&cpu), saved_registers);
                assert_eq!(segments(&cpu), saved_segments);
                assert!(!cpu.halted);
            }
        }
    }
}
