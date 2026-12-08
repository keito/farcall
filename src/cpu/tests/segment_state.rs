use super::super::{SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

fn segment_state(cpu: &Cpu, reg: SegmentReg) -> &SegmentState {
    match reg {
        SegmentReg::Cs => &cpu.cs,
        SegmentReg::Ds => &cpu.ds,
        SegmentReg::Es => &cpu.es,
        SegmentReg::Ss => &cpu.ss,
    }
}

fn assert_real_mode_segment(cpu: &Cpu, reg: SegmentReg, value: u16, base: u32) {
    let state = segment_state(cpu, reg);
    assert_eq!(cpu.segment_reg(reg), value);
    assert_eq!(state.value, value);
    let cache = state.cache.as_ref().expect("segment must be usable");
    assert_eq!(cache.base, base);
    assert_eq!(cache.limit, 0xFFFF);
    assert!(cache.is_present());
    assert!(cache.is_writable_data());
    assert_eq!(cache.access & 0x04, 0, "segment must expand up");
}

#[test]
fn real_mode_segment_state_preserves_value_and_builds_paragraph_base() {
    for (value, base) in [
        (0x0000, 0x00000),
        (0x0001, 0x00010),
        (0x0003, 0x00030),
        (0x00FF, 0x00FF0),
        (0x0100, 0x01000),
        (0x1234, 0x12340),
        (0x7FFF, 0x7FFF0),
        (0x8000, 0x80000),
        (0xFFFE, 0xFFFE0),
        (0xFFFF, 0xFFFF0),
    ] {
        let state = SegmentState::from_real_mode_value(value);

        assert_eq!(state.value, value);
        let cache = state.cache.expect("every real-mode value is usable");
        assert_eq!(cache.base, base, "segment={value:04X}");
        assert_eq!(cache.limit, 0xFFFF, "segment={value:04X}");
    }
}

#[test]
fn real_mode_segment_state_has_valid_writable_expand_up_access_rights() {
    for value in [0x0000, 0x0003, 0x1234, 0x8000, 0xFFFF] {
        let state = SegmentState::from_real_mode_value(value);
        let cache = state.cache.expect("real-mode segments need a valid cache");

        assert!(cache.is_present(), "segment={value:04X}");
        assert!(cache.is_writable_data(), "segment={value:04X}");
        assert_eq!(cache.access & 0x04, 0, "use expand-up limit semantics");
        // Do not pin an exact byte: these tests require usable real-mode
        // access rights, without asserting an unverified Accessed bit value.
    }
}

#[test]
fn protected_mode_segment_state_preserves_selector_and_descriptor_fields() {
    // These constructors store an already-validated descriptor. In particular,
    // its base is independent of the visible selector's paragraph address.
    for selector in [0x0008, 0x0009, 0x000A, 0x000B, 0xFFF8, 0xFFFB] {
        for base in [0x000000, 0x123456, 0xFFFFFF] {
            for limit in [0x0000, 0x1234, 0xFFFF] {
                // Data, expand-down data, code, conforming code, and different
                // privilege/Accessed bits must survive without normalization.
                for access in [0x92, 0x93, 0x96, 0x9A, 0x9E, 0xF2, 0xFB, 0xFE] {
                    let state = SegmentState::from_descriptor(
                        selector,
                        SegmentDescriptor {
                            base,
                            limit,
                            access,
                        },
                    );

                    assert_eq!(state.value, selector, "retain RPL bits too");
                    let cache = state.cache.expect("retain the supplied descriptor");
                    assert_eq!(
                        (cache.base, cache.limit, cache.access),
                        (base, limit, access),
                        "selector={selector:04X}"
                    );
                }
            }
        }
    }
}

#[test]
fn null_segment_state_preserves_all_null_selector_values_without_a_cache() {
    for selector in 0x0000..=0x0003 {
        let state = SegmentState::from_null_segment(selector);

        assert_eq!(state.value, selector, "do not discard RPL bits");
        assert!(state.cache.is_none(), "null selector={selector:04X}");

        // The same visible value is usable in real mode. None represents an
        // unusable segment, rather than real mode or a zero base address.
        let real_mode = SegmentState::from_real_mode_value(selector);
        assert_eq!(real_mode.value, selector);
        assert!(real_mode.cache.is_some());
    }
}

#[test]
fn new_cpu_initializes_all_four_real_mode_segment_caches_on_both_models() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let cpu = Cpu::new(model, 0);
        for reg in [
            SegmentReg::Cs,
            SegmentReg::Ds,
            SegmentReg::Es,
            SegmentReg::Ss,
        ] {
            assert_real_mode_segment(&cpu, reg, 0, 0);
        }
    }
}

#[test]
fn real_mode_segment_setter_replaces_the_entire_cache_and_keeps_zero_usable() {
    for reg in [
        SegmentReg::Cs,
        SegmentReg::Ds,
        SegmentReg::Es,
        SegmentReg::Ss,
    ] {
        for model in [CpuModel::I8088, CpuModel::I80286] {
            let mut cpu = Cpu::new(model, 0);
            // Simulate an existing nonstandard cache so changing just the
            // visible value, or just the cached base, cannot pass this test.
            let slot = match reg {
                SegmentReg::Cs => &mut cpu.cs,
                SegmentReg::Ds => &mut cpu.ds,
                SegmentReg::Es => &mut cpu.es,
                SegmentReg::Ss => &mut cpu.ss,
            };
            *slot = SegmentState::from_descriptor(
                0x0008,
                SegmentDescriptor {
                    base: 0xABCDEF,
                    limit: 0x1234,
                    access: 0x9A,
                },
            );

            cpu.set_real_mode_segment(reg, 0xFFFF);
            assert_real_mode_segment(&cpu, reg, 0xFFFF, 0xFFFF0);
            cpu.set_real_mode_segment(reg, 0);
            assert_real_mode_segment(&cpu, reg, 0, 0);
            for other in [
                SegmentReg::Cs,
                SegmentReg::Ds,
                SegmentReg::Es,
                SegmentReg::Ss,
            ] {
                assert_real_mode_segment(&cpu, other, 0, 0);
            }
        }
    }
}

#[test]
fn real_mode_mov_pop_lds_and_les_refresh_the_destination_segment_cache() {
    let cases: &[(&[u8], SegmentReg)] = &[
        (&[0x8E, 0xC0], SegmentReg::Es),             // MOV ES, AX
        (&[0x8E, 0xD0], SegmentReg::Ss),             // MOV SS, AX
        (&[0x8E, 0xD8], SegmentReg::Ds),             // MOV DS, AX
        (&[0x8E, 0x06, 0x02, 0x02], SegmentReg::Es), // MOV ES, [0202h]
        (&[0x8E, 0x16, 0x02, 0x02], SegmentReg::Ss), // MOV SS, [0202h]
        (&[0x8E, 0x1E, 0x02, 0x02], SegmentReg::Ds), // MOV DS, [0202h]
        (&[0x07], SegmentReg::Es),                   // POP ES
        (&[0x17], SegmentReg::Ss),                   // POP SS
        (&[0x1F], SegmentReg::Ds),                   // POP DS
        (&[0xC4, 0x06, 0x00, 0x02], SegmentReg::Es), // LES AX, [0200h]
        (&[0xC5, 0x06, 0x00, 0x02], SegmentReg::Ds), // LDS AX, [0200h]
    ];
    for &(instruction, destination) in cases {
        for model in [CpuModel::I8088, CpuModel::I80286] {
            let mut cpu = Cpu::new(model, 0);
            cpu.ax = 0x1234;
            cpu.sp = 0x0800;
            let flags = cpu.flags;
            let mut memory = vec![0; 0x1000];
            memory[..instruction.len()].copy_from_slice(instruction);
            memory[0x0200..0x0204].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0800..0x0802].copy_from_slice(&[0x34, 0x12]);

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert_real_mode_segment(&cpu, destination, 0x1234, 0x12340);
            assert_eq!(cpu.ip, instruction.len() as u16);
            assert_eq!(cpu.flags, flags);
        }
    }
}

#[test]
fn real_mode_far_calls_jumps_and_returns_refresh_the_cs_cache() {
    let cases: &[&[u8]] = &[
        &[0x9A, 0x78, 0x56, 0x34, 0x12], // CALL FAR 1234h:5678h
        &[0xEA, 0x78, 0x56, 0x34, 0x12], // JMP FAR 1234h:5678h
        &[0xFF, 0x1E, 0x00, 0x02],       // CALL FAR [0200h]
        &[0xFF, 0x2E, 0x00, 0x02],       // JMP FAR [0200h]
        &[0xCA, 0x02, 0x00],             // RETF 2
        &[0xCB],                         // RETF
        &[0xCF],                         // IRET
    ];
    for &instruction in cases {
        for model in [CpuModel::I8088, CpuModel::I80286] {
            let mut cpu = Cpu::new(model, 0);
            cpu.sp = 0x0800;
            let flags = cpu.flags;
            let mut memory = vec![0; 0x1000];
            memory[..instruction.len()].copy_from_slice(instruction);
            memory[0x0200..0x0204].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0800..0x0804].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0804..0x0806].copy_from_slice(&flags.to_le_bytes());

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1234, 0x12340);
            assert_eq!(cpu.ip, 0x5678);
            assert_eq!(cpu.flags, flags);
        }
    }
}

#[test]
fn real_mode_interrupt_delivery_and_iret_refresh_cs_in_both_directions() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let mut cpu = Cpu::new(model, 0);
        cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
        cpu.ip = 0x0100;
        cpu.sp = 0x0800;
        cpu.flags = cpu.normalize_flags(0x0FD7);
        let flags = cpu.flags;
        let mut memory = vec![0; 0x20000];
        memory[0x0084..0x0088].copy_from_slice(&[0x00, 0x02, 0x34, 0x12]);
        memory[0x12540] = 0xCF; // IRET at 1234h:0200h

        cpu.enter_interrupt(memory.as_mut_slice(), 0x21, 0x0100, true)
            .unwrap();

        assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1234, 0x12340);
        assert_eq!((cpu.ip, cpu.sp), (0x0200, 0x07FA));

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));

        assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1000, 0x10000);
        assert_eq!((cpu.ip, cpu.sp, cpu.flags), (0x0100, 0x0800, flags));
    }
}
