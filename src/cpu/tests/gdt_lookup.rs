use super::super::protected_mode::DescriptorLookupError;
use super::{Cpu, CpuModel, CpuStepResult, MemoryError};
use crate::registers::SegmentReg;

// Intel 80286/80287 PRM (1987), PDF page 131 (printed 7-5): the GDT limit
// identifies its last valid byte. PDF page 269 (printed B-61): selectors
// 0000h..0003h are null. Lookup reports these separately from segment loading.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// Successful descriptor fetches stay below 1 MiB. The temporary panic for
// unsupported physical addresses is deliberately outside this test scope.

const DESCRIPTOR: [u8; 8] = [0x34, 0x12, 0xEF, 0xCD, 0xAB, 0x92, 0, 0];

fn setup(base: u32, limit: u16) -> Cpu {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0x1111, 0x2222, 0x3333, 0x4444, 0x0800, 0x5555, 0x6666, 0x7777,
    ];
    cpu.set_segment_reg(SegmentReg::Cs, 0x1000);
    cpu.set_segment_reg(SegmentReg::Ds, 0x4000);
    cpu.set_segment_reg(SegmentReg::Es, 0x5000);
    cpu.set_segment_reg(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFE; // The helper can be tested before protected execution exists.
    cpu.gdtr.base = base;
    cpu.gdtr.limit = limit;
    cpu.idtr.base = 0x654321; // A different table, not used by this lookup.
    cpu.idtr.limit = 0x007F;
    cpu
}

fn check_lookup(cpu: &Cpu, memory: &[u8], selector: u16, expected: (u32, u16, u8)) {
    let descriptor = cpu
        .lookup_gdt_descriptor(memory, selector)
        .unwrap_or_else(|error| panic!("selector={selector:04X}: {error}"))
        .unwrap_or_else(|| panic!("selector={selector:04X}: unexpectedly null"));
    assert_eq!(
        (descriptor.base, descriptor.limit, descriptor.access),
        expected,
        "selector={selector:04X}, GDT base={:06X}, limit={:04X}",
        cpu.gdtr.base,
        cpu.gdtr.limit
    );
}

#[test]
fn gdt_lookup_all_null_selectors_return_none_without_table_or_memory_access() {
    for selector in 0..=3 {
        for limit in [0, 0xFFFF] {
            // Reading this base would hit the temporary addressing guard.
            let cpu = setup(0xFFFFFF, limit);
            assert!(matches!(cpu.lookup_gdt_descriptor(&[], selector), Ok(None)));
        }
    }
}

#[test]
fn gdt_lookup_ldt_selectors_report_unsupported_before_bounds_or_memory_checks() {
    for index_bits in [0x0000, 0x0008, 0x1230, 0xFFF8] {
        for rpl in 0..=3 {
            let selector = index_bits | 0x0004 | rpl;
            for limit in [0, 0xFFFF] {
                let cpu = setup(0xFFFFFF, limit);
                match cpu.lookup_gdt_descriptor(&[], selector) {
                    Err(DescriptorLookupError::LdtNotImplemented(actual)) => {
                        assert_eq!(actual, selector)
                    }
                    _ => panic!(
                        "selector={selector:04X}: expected LDT unsupported, including for 0004h..0007h"
                    ),
                }
            }
        }
    }
}

#[test]
fn gdt_lookup_uses_relocated_physical_base_including_unaligned_and_high_addresses() {
    // Each selected entry occupies base+8..base+15. The last case ends at
    // FFFFFh exactly; an entry may also cross a physical 64 KiB boundary.
    for base in [0x00000, 0x00001, 0x0FFF5, 0x23457, 0x80001, 0xFFFF0] {
        let cpu = setup(base, 0x000F);
        let mut memory = vec![0xCC; 0x100000];
        memory[8..16].copy_from_slice(&[0x11, 0x11, 0x22, 0x22, 0x22, 0x9A, 0, 0]);
        let address = base as usize + 8;
        memory[address..address + 8].copy_from_slice(&DESCRIPTOR);

        check_lookup(&cpu, &memory, 0x0008, (0xABCDEF, 0x1234, 0x92));
    }
}

#[test]
fn gdt_lookup_rpl_does_not_change_the_selected_entry_including_highest_index() {
    let mut memory = vec![0xCC; 0x40000];
    for (offset, limit) in [
        (0x0008, 0x000F),
        (0x0010, 0x0017),
        (0x03F8, 0x03FF),
        (0xFFF8, 0xFFFF),
    ] {
        let cpu = setup(0x20000, limit);
        let address = 0x20000 + usize::from(offset);
        memory[address..address + 8].copy_from_slice(&DESCRIPTOR);
        for rpl in 0..=3 {
            check_lookup(&cpu, &memory, offset | rpl, (0xABCDEF, 0x1234, 0x92));
        }
    }
}

#[test]
fn gdt_lookup_inclusive_limit_requires_all_eight_descriptor_bytes() {
    for offset in [0x0008u16, 0x0010, 0x03F8, 0xFFF8] {
        let last_byte = offset + 7;
        let mut memory = vec![0xCC; 0x40000];
        let address = 0x20000 + usize::from(offset);
        memory[address..address + 8].copy_from_slice(&DESCRIPTOR);
        for rpl in 0..=3 {
            let selector = offset | rpl;
            let cpu = setup(0x20000, last_byte);
            check_lookup(&cpu, &memory, selector, (0xABCDEF, 0x1234, 0x92));
            for missing in 1..=8 {
                let cpu = setup(0x20000, last_byte - missing);
                match cpu.lookup_gdt_descriptor(&memory, selector) {
                    Err(DescriptorLookupError::OutsideGdtLimit(actual)) => {
                        assert_eq!(actual, selector)
                    }
                    _ => panic!(
                        "selector={selector:04X}, missing={missing}: incomplete descriptor must fail the table limit check"
                    ),
                }
            }
        }
    }
}

#[test]
fn gdt_lookup_table_limit_error_precedes_physical_address_and_host_memory_checks() {
    for (selector, limit) in [
        (0x0008, 0),
        (0x000B, 0x000E),
        (0x0013, 0x000F),
        (0xFFFB, 0xFFFE),
    ] {
        let cpu = setup(0xFFFFFF, limit);
        match cpu.lookup_gdt_descriptor(&[], selector) {
            Err(DescriptorLookupError::OutsideGdtLimit(actual)) => assert_eq!(actual, selector),
            _ => panic!(
                "selector={selector:04X}: table limit must be checked before physical addressing"
            ),
        }
    }
}

#[test]
fn gdt_lookup_truncated_valid_entry_returns_host_memory_error() {
    for available in 0..8 {
        let cpu = setup(0x20000, 0x000F);
        let mut memory = vec![0xCC; 0x20008 + available];
        // A complete decoy at physical zero must not be used as a fallback.
        memory[8..16].copy_from_slice(&DESCRIPTOR);
        memory[0x20008..].copy_from_slice(&DESCRIPTOR[..available]);
        assert!(
            matches!(
                cpu.lookup_gdt_descriptor(&memory, 0x000B),
                Err(DescriptorLookupError::Memory(
                    MemoryError::OutOfBoundsAccess(_)
                ))
            ),
            "available={available}: require a complete eight-byte source"
        );
    }
}

#[test]
fn gdt_lookup_exactly_eight_backed_bytes_suffice_without_reading_the_target_segment() {
    let cpu = setup(0x20001, 0x000F);
    let mut memory = vec![0xCC; 0x20011];
    memory[0x20009..0x20011].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x9A, 0, 0]);
    // The descriptor is backed; its described segment at FFFFFFh is not.
    check_lookup(&cpu, &memory, 0x0008, (0xFFFFFF, 0xFFFF, 0x9A));
}

#[test]
fn gdt_lookup_preserves_code_data_access_bytes_without_segment_load_validation() {
    let cpu = setup(0x20000, 0x000F);
    let mut memory = vec![0xCC; 0x20010];
    for present in [0x00, 0x80] {
        for dpl in [0x00, 0x20, 0x40, 0x60] {
            for kind in 0x10..=0x1F {
                // S=1, all code/data types and accessed bits.
                let access = present | dpl | kind;
                memory[0x20008..0x20010]
                    .copy_from_slice(&[0x00, 0x00, 0xEF, 0xCD, 0xAB, access, 0, 0]);
                // P=0 and DPL/RPL mismatches are interpreted by a later caller.
                check_lookup(&cpu, &memory, 0x000B, (0xABCDEF, 0x0000, access));
            }
        }
    }
}

#[test]
fn gdt_lookup_after_lgdt_uses_the_new_base_and_limit() {
    let mut cpu = setup(0, 0);
    let mut memory = vec![0xCC; 0x50000];
    memory[0x10100..0x10105].copy_from_slice(&[0x0F, 0x01, 0x16, 0x00, 0x02]); // LGDT DS:[0200h].
    memory[0x40200..0x40206].copy_from_slice(&[0x0F, 0x00, 0x57, 0x34, 0x02, 0]);
    memory[0x2345F..0x23467].copy_from_slice(&DESCRIPTOR); // New GDT base + 8.
    let old_msw = cpu.msw;
    let old_flags = cpu.flags;

    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(
        (cpu.gdtr.base, cpu.gdtr.limit, cpu.ip),
        (0x23457, 0x000F, 0x0105)
    );
    check_lookup(&cpu, &memory, 0x000B, (0xABCDEF, 0x1234, 0x92));
    assert_eq!((cpu.msw, cpu.flags), (old_msw, old_flags));
    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x1000, 0x0105, 0x0800)
    );
    assert!(matches!(
        cpu.lookup_gdt_descriptor(&memory, 0x0010),
        Err(DescriptorLookupError::OutsideGdtLimit(0x0010))
    ));
}
