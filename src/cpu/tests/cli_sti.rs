use super::support::CpuSnapshot;
use super::{Cpu, CpuFault, CpuModel, CpuStepResult};
use crate::cpu::{SegmentState, protected_mode::SegmentDescriptor};

fn fixture(
    model: CpuModel,
    level: Option<u8>,
    flags: u16,
    ip: u16,
    instruction: &[u8],
) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(model, 0);
    if let Some(level) = level {
        cpu.msw |= 1;
        cpu.cpl = level;
        cpu.cs = SegmentState::from_descriptor(
            0x0008 | u16::from(level),
            SegmentDescriptor {
                base: 0,
                limit: 0xFFFF,
                access: 0x9B | (level << 5),
            },
        );
    }
    cpu.ip = ip;
    cpu.flags = flags;
    let mut memory = vec![0xCC; 0x10000];
    memory[usize::from(ip)..usize::from(ip) + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn check_allowed(mut cpu: Cpu, mut memory: Vec<u8>, opcode: u8, next_ip: u16) {
    let mut expected = CpuSnapshot::new(&cpu);
    expected.ip = next_ip;
    expected.flags = if opcode == 0xFA {
        cpu.flags & !0x0200
    } else {
        cpu.flags | 0x0200
    };
    let original_memory = memory.clone();
    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(
        CpuSnapshot::new(&cpu),
        expected,
        "only IF and IP may change"
    );
    assert_eq!(memory, original_memory);
}

#[test]
fn cli_sti_allow_all_protected_cpl_iopl_pairs_with_sufficient_privilege() {
    for (cpl, iopl) in [
        (0, 0),
        (0, 1),
        (0, 2),
        (0, 3),
        (1, 1),
        (1, 2),
        (1, 3),
        (2, 2),
        (2, 3),
        (3, 3),
    ] {
        for opcode in [0xFA, 0xFB] {
            for flags in [0x4DD7, 0x4FD7] {
                // A prefix ending at FFFFh checks normal IP wrapping too.
                for (ip, instruction, next_ip) in [
                    (0x0100, vec![opcode], 0x0101),
                    (0xFFFE, vec![0x26, opcode], 0),
                ] {
                    let (cpu, memory) = fixture(
                        CpuModel::I80286,
                        Some(cpl),
                        flags | (iopl << 12),
                        ip,
                        &instruction,
                    );
                    check_allowed(cpu, memory, opcode, next_ip);
                }
            }
        }
    }
}

#[test]
fn cli_sti_denied_by_iopl_preserve_state_and_restart_before_prefixes() {
    for (cpl, iopl) in [(1, 0), (2, 0), (2, 1), (3, 0), (3, 1), (3, 2)] {
        for opcode in [0xFA, 0xFB] {
            for flags in [0x4DD7, 0x4FD7] {
                for (ip, instruction) in [(0x0100, vec![opcode]), (0xFFFE, vec![0x26, opcode])] {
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
                        matches!(cpu.step(&mut memory).unwrap(), CpuStepResult::Fault {
                        fault: CpuFault::GeneralProtection(0), restart_ip
                    } if restart_ip == ip)
                    );
                    assert_eq!(
                        CpuSnapshot::new(&cpu),
                        before,
                        "fault must preserve IF and all other state"
                    );
                    assert_eq!(memory, original_memory);
                }
            }
        }
    }
}

#[test]
fn cli_sti_in_real_mode_allow_both_cpu_models_and_preserve_other_flags() {
    for flags in [0x0DD7, 0x0FD7] {
        for opcode in [0xFA, 0xFB] {
            for model in [CpuModel::I8088, CpuModel::I80286] {
                let (cpu, memory) = fixture(model, None, flags, 0x0100, &[opcode]);
                check_allowed(cpu, memory, opcode, 0x0101);
            }
        }
    }
}
