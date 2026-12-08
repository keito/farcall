use super::support::{CpuSnapshot, instruction_privilege_fixture as fixture};
use super::{Cpu, CpuFault, CpuModel, CpuStepResult};

// Intel 80286/80287 PRM (1987), PDF p. 85 (printed 3-29): HLT requires
// CPL=0 in protected mode. IOPL does not grant access at other levels.

fn check_halt(mut cpu: Cpu, mut memory: Vec<u8>, next_ip: u16) {
    let mut expected = CpuSnapshot::new(&cpu);
    expected.ip = next_ip;
    expected.halted = true;
    let original_memory = memory.clone();
    assert!(matches!(
        cpu.step(memory.as_mut_slice()).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(
        CpuSnapshot::new(&cpu),
        expected,
        "HLT changes only IP and the halted state"
    );
    assert_eq!(memory, original_memory);
    assert!(matches!(
        cpu.step(memory.as_mut_slice()).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(
        CpuSnapshot::new(&cpu),
        expected,
        "a halted CPU must wait without executing another instruction"
    );
}

#[test]
fn hlt_outside_ring_zero_raises_gp_zero_for_every_iopl_and_restarts_before_prefixes() {
    for cpl in 1..=3 {
        for iopl in 0..=3 {
            for flags in [0x4CD7, 0x4ED7] {
                for (ip, instruction) in [(0x0100, vec![0xF4]), (0xFFFE, vec![0x26, 0xF4])] {
                    let (mut cpu, mut memory) = fixture(
                        CpuModel::I80286,
                        Some(cpl),
                        flags | (iopl << 12),
                        ip,
                        &instruction,
                    );
                    let before = CpuSnapshot::new(&cpu);
                    let original_memory = memory.clone();
                    assert!(
                        matches!(cpu.step(memory.as_mut_slice()).unwrap(), CpuStepResult::Fault {
                        fault: CpuFault::GeneralProtection(0), restart_ip
                    } if restart_ip == ip),
                        "CPL={cpl}, IOPL={iopl}: HLT must fault without halting"
                    );
                    assert_eq!(CpuSnapshot::new(&cpu), before);
                    assert_eq!(memory, original_memory);
                }
            }
        }
    }
}

#[test]
fn hlt_in_ring_zero_or_real_mode_preserves_flags_and_wraps_ip_at_the_boundary() {
    for (ip, instruction, next_ip) in [(0x0100, vec![0xF4], 0x0101), (0xFFFE, vec![0x26, 0xF4], 0)]
    {
        for iopl in 0..=3 {
            for flags in [0x4CD7, 0x4ED7] {
                let (cpu, memory) = fixture(
                    CpuModel::I80286,
                    Some(0),
                    flags | (iopl << 12),
                    ip,
                    &instruction,
                );
                check_halt(cpu, memory, next_ip);
            }
        }
        for flags in [0x0CD7, 0x0ED7] {
            for model in [CpuModel::I8088, CpuModel::I80286] {
                let flags = if model == CpuModel::I8088 {
                    flags | 0xF000
                } else {
                    flags
                };
                let (cpu, memory) = fixture(model, None, flags, ip, &instruction);
                check_halt(cpu, memory, next_ip);
            }
        }
    }
}
