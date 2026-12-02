use super::super::{PortReadDest8, SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// Install caches directly to test INSB's destination resolution independently
// of protected-mode segment loading. Existing Machine tests cover supplying
// the input byte and writing the destination after the returned port event.
// All cached physical addresses stay below 1 MiB.
const INVALID_ES: [Option<(u32, u16, u8)>; 5] = [
    None,                          // Unusable cache.
    Some((0x30000, 0x001F, 0x93)), // DI=0020h exceeds the expand-up limit.
    Some((0x30000, 0xFFFF, 0x91)), // Read-only data.
    Some((0x30000, 0xFFFF, 0x9B)), // Readable code is not writable.
    Some((0x30000, 0x0020, 0x97)), // DI=0020h equals the expand-down limit.
];

fn install_es(cpu: &mut Cpu, fields: Option<(u32, u16, u8)>) {
    cpu.es = match fields {
        Some((base, limit, access)) => SegmentState::from_protected_mode_descriptor(
            0x0028,
            SegmentDescriptor {
                base,
                limit,
                access,
            },
        ),
        None => SegmentState::from_null_segment(0),
    };
}

fn setup(instruction: &[u8]) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0x5A3C, 0x2345, 0x03F5, 0x3456, 0x0800, 0x4567, 0x6789, 0x0020,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x4000);
    install_es(&mut cpu, Some((0x30000, 0xFFFF, 0x93)));
    cpu.ip = 0x0100;
    cpu.flags = 0x0BD7;
    let mut memory = vec![0xCC; 0x50000];
    memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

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

fn check_input_event(cpu: &mut Cpu, memory: &mut [u8], address: usize, di: u16, cx: u16, ip: u16) {
    let mut expected = registers(cpu);
    expected[1] = cx;
    expected[7] = di;
    let flags = cpu.flags;
    let original_memory = memory.to_vec();

    assert!(matches!(
        cpu.step(memory).unwrap(),
        CpuStepResult::PortRead8 { port: 0x03F5, dest: PortReadDest8::Memory(dest) }
            if dest.as_usize() == address
    ));

    assert_eq!(registers(cpu), expected);
    assert_eq!(cpu.ip, ip);
    assert_eq!(cpu.flags, flags);
    assert!(
        memory == original_memory,
        "CPU reports the destination; Machine supplies the byte"
    );
}

#[test]
fn insb_uses_cached_es_base_and_original_di_despite_segment_overrides() {
    for (base, di, address, forward, backward) in [
        (0x30000, 0x0020, 0x30020, 0x0021, 0x001F),
        (0x23457, 0x0020, 0x23477, 0x0021, 0x001F), // Unaligned cached base.
        (0x30000, 0xFFFF, 0x3FFFF, 0x0000, 0xFFFE),
        (0x30000, 0x0000, 0x30000, 0x0001, 0xFFFF),
    ] {
        for (flags, next_di) in [(0x0BD7, forward), (0x0FD7, backward)] {
            for cx in [0, 7] {
                // Without REP, CX=0 still performs one input.
                for prefixes in [&[][..], &[0x3E], &[0x26, 0x2E, 0x36, 0x3E]] {
                    let instruction: Vec<_> = prefixes.iter().copied().chain([0x6C]).collect();
                    let (mut cpu, mut memory) = setup(&instruction);
                    install_es(&mut cpu, Some((base, 0xFFFF, 0x93)));
                    cpu.di = di;
                    cpu.cx = cx;
                    cpu.flags = flags;

                    check_input_event(
                        &mut cpu,
                        &mut memory,
                        address,
                        next_di,
                        cx,
                        0x0100 + instruction.len() as u16,
                    );
                }
            }
        }
    }
}

#[test]
fn rep_insb_resolves_cached_es_for_each_iteration_in_both_directions_and_across_di_wrap() {
    for (flags, offsets, addresses) in [
        (
            0x0BD7,
            [0x0020, 0x0021, 0x0022, 0x0023],
            [0x30020, 0x30021, 0x30022],
        ),
        (
            0x0FD7,
            [0x0020, 0x001F, 0x001E, 0x001D],
            [0x30020, 0x3001F, 0x3001E],
        ),
        (
            0x0BD7,
            [0xFFFF, 0x0000, 0x0001, 0x0002],
            [0x3FFFF, 0x30000, 0x30001],
        ),
        (
            0x0FD7,
            [0x0000, 0xFFFF, 0xFFFE, 0xFFFD],
            [0x30000, 0x3FFFF, 0x3FFFE],
        ),
    ] {
        for instruction in [&[0xF3, 0x6C][..], &[0x3E, 0xF3, 0x6C], &[0xF3, 0x3E, 0x6C]] {
            let (mut cpu, mut memory) = setup(instruction);
            cpu.flags = flags;
            cpu.cx = 3;
            cpu.di = offsets[0];
            let next_ip = 0x0100 + instruction.len() as u16;
            memory[0x10000 + usize::from(next_ip)] = 0x90; // NOP after REP.

            for index in 0..3 {
                let remaining = 2 - index as u16;
                check_input_event(
                    &mut cpu,
                    &mut memory,
                    addresses[index],
                    offsets[index + 1],
                    remaining,
                    if remaining == 0 { next_ip } else { 0x0100 },
                );
            }

            let saved = registers(&cpu);
            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.ip, next_ip + 1, "finish without an extra input event");
        }
    }
}

#[test]
fn insb_rejects_invalid_es_before_returning_a_port_event_or_changing_di_and_cx() {
    for fields in INVALID_ES {
        for (instruction, cx) in [
            (&[0x6C][..], 0),
            (&[0x6C][..], 7),
            (&[0xF3, 0x6C][..], 2),
            (&[0x26, 0x3E, 0xF3, 0x6C][..], 2),
        ] {
            for flags in [0x0BD7, 0x0FD7] {
                let (mut cpu, mut memory) = setup(instruction);
                install_es(&mut cpu, fields);
                cpu.cx = cx;
                cpu.flags = flags;
                let saved = registers(&cpu);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(&mut memory).unwrap(),
                    CpuStepResult::Interrupt {
                        vector: 13,
                        restart_ip: 0x0100
                    }
                ));

                assert_eq!(registers(&cpu), saved, "invalid ES={fields:?}");
                assert_eq!(cpu.flags, flags);
                assert_eq!(cpu.ip, 0x0100, "restart at the first prefix");
                assert!(memory == original_memory);
            }
        }
    }
}

#[test]
fn rep_insb_zero_count_skips_invalid_es_without_returning_a_port_event() {
    for fields in INVALID_ES {
        for instruction in [&[0xF3, 0x6C][..], &[0x3E, 0xF3, 0x6C], &[0xF3, 0x3E, 0x6C]] {
            let (mut cpu, mut memory) = setup(instruction);
            install_es(&mut cpu, fields);
            cpu.cx = 0;
            // Only code is backed. The unused destination must not be touched.
            memory.truncate(0x10100 + instruction.len());
            let saved = registers(&cpu);
            let flags = cpu.flags;
            let original_memory = memory.clone();

            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Continue
            ));

            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
            assert!(memory == original_memory);
        }
    }
}

#[test]
fn rep_insb_later_destination_fault_preserves_completed_progress_and_retries_remaining_input() {
    let (mut cpu, mut memory) = setup(&[0x3E, 0xF3, 0x6C]);
    install_es(&mut cpu, Some((0x30000, 0x0020, 0x93)));
    cpu.cx = 2;

    check_input_event(&mut cpu, &mut memory, 0x30020, 0x0021, 1, 0x0100);
    let saved = registers(&cpu);
    let flags = cpu.flags;
    let original_memory = memory.clone();

    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Interrupt {
            vector: 13,
            restart_ip: 0x0100
        }
    ));
    assert_eq!(
        registers(&cpu),
        saved,
        "do not discard completed REP progress"
    );
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.ip, 0x0100);
    assert!(memory == original_memory);

    // Simulate the handler reloading ES with a descriptor allowing the next byte.
    install_es(&mut cpu, Some((0x30000, 0x0021, 0x93)));
    check_input_event(&mut cpu, &mut memory, 0x30021, 0x0022, 0, 0x0103);
}
