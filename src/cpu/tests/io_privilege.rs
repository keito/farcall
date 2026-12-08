use super::support::{CpuSnapshot, instruction_privilege_fixture as fixture};
use super::{Cpu, CpuFault, CpuModel, CpuStepResult};
use crate::cpu::{PortReadDest8, PortReadDest16};

// Intel 80286/80287 PRM (1987), PDF p. 85 (printed 3-29): protected-mode
// IN/OUT require CPL <= IOPL. Rejected instructions must not emit I/O events.
#[derive(Clone, Copy, Debug)]
enum Event {
    Read8,
    Read16,
    Write8,
    Write16,
}

const CASES: [(&[u8], u16, Event); 8] = [
    (&[0xE4, 0x64], 0x0064, Event::Read8),
    (&[0xE5, 0x64], 0x0064, Event::Read16),
    (&[0xE6, 0x64], 0x0064, Event::Write8),
    (&[0xE7, 0x64], 0x0064, Event::Write16),
    (&[0xEC], 0x1234, Event::Read8),
    (&[0xED], 0x1234, Event::Read16),
    (&[0xEE], 0x1234, Event::Write8),
    (&[0xEF], 0x1234, Event::Write16),
];

fn forms(instruction: &[u8]) -> [(u16, Vec<u8>, u16); 2] {
    let mut prefixed = vec![0x26];
    prefixed.extend_from_slice(instruction);
    let start = 0u16.wrapping_sub(prefixed.len() as u16);
    [
        (
            0x0100,
            instruction.to_vec(),
            0x0100 + instruction.len() as u16,
        ),
        (start, prefixed, 0),
    ]
}

fn check_allowed(
    mut cpu: Cpu,
    mut memory: Vec<u8>,
    next_ip: u16,
    expected_port: u16,
    expected_event: Event,
) {
    cpu.ax = 0xA55A;
    cpu.dx = 0x1234;
    let mut expected = CpuSnapshot::new(&cpu);
    expected.ip = next_ip;
    let original_memory = memory.clone();
    let result = cpu
        .step(memory.as_mut_slice())
        .expect("permitted I/O must report its event");
    let correct_event = match expected_event {
        Event::Read8 => {
            matches!(result, CpuStepResult::PortRead8 { port, dest: PortReadDest8::Al } if port == expected_port)
        }
        Event::Read16 => {
            matches!(result, CpuStepResult::PortRead16 { port, dest: PortReadDest16::Ax } if port == expected_port)
        }
        Event::Write8 => {
            matches!(result, CpuStepResult::PortWrite8 { port, value: 0x5A } if port == expected_port)
        }
        Event::Write16 => {
            matches!(result, CpuStepResult::PortWrite16 { port, value: 0xA55A } if port == expected_port)
        }
    };
    assert!(
        correct_event,
        "expected {expected_event:?} at port {expected_port:04X}"
    );
    assert_eq!(
        CpuSnapshot::new(&cpu),
        expected,
        "I/O event decoding changes only IP"
    );
    assert_eq!(memory, original_memory);
}

#[test]
fn scalar_io_denied_by_iopl_raises_gp_zero_without_emitting_an_event() {
    for (cpl, iopl) in [(1, 0), (2, 0), (2, 1), (3, 0), (3, 1), (3, 2)] {
        for (instruction, _, _) in CASES {
            for flags in [0x4CD7, 0x4ED7] {
                for (ip, bytes, _) in forms(instruction) {
                    let (mut cpu, mut memory) = fixture(
                        CpuModel::I80286,
                        Some(cpl),
                        flags | (iopl << 12),
                        ip,
                        &bytes,
                    );
                    cpu.ax = 0xA55A;
                    cpu.dx = 0x1234;
                    let before = CpuSnapshot::new(&cpu);
                    let original_memory = memory.clone();
                    assert!(
                        matches!(cpu.step(memory.as_mut_slice()).unwrap(), CpuStepResult::Fault {
                        fault: CpuFault::GeneralProtection(0), restart_ip
                    } if restart_ip == ip),
                        "CPL={cpl}, IOPL={iopl}, instruction={instruction:02X?}: expected #GP(0)"
                    );
                    assert_eq!(CpuSnapshot::new(&cpu), before);
                    assert_eq!(memory, original_memory);
                }
            }
        }
    }
}

#[test]
fn scalar_io_allowed_by_iopl_reports_the_correct_event_and_preserves_flags() {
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
        for (instruction, port, event) in CASES {
            for (ip, bytes, next_ip) in forms(instruction) {
                let (cpu, memory) = fixture(
                    CpuModel::I80286,
                    Some(cpl),
                    0x4ED7 | (iopl << 12),
                    ip,
                    &bytes,
                );
                check_allowed(cpu, memory, next_ip, port, event);
            }
        }
    }
}

#[test]
fn scalar_io_real_mode_reports_events_on_both_cpu_models_and_wraps_ip() {
    for (instruction, port, event) in CASES {
        for (ip, bytes, next_ip) in forms(instruction) {
            for model in [CpuModel::I8088, CpuModel::I80286] {
                let flags = if model == CpuModel::I8088 {
                    0xFED7
                } else {
                    0x0ED7
                };
                let (cpu, memory) = fixture(model, None, flags, ip, &bytes);
                check_allowed(cpu, memory, next_ip, port, event);
            }
        }
    }
}
