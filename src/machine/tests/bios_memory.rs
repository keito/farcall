use super::machine_for_program;
use crate::cpu::tests::support::registers;
use crate::machine::tests::resize_memory;
use crate::machine::{Machine, MachineModel, MachineStepResult};

fn check_query(machine: &mut Machine, expected_ax: u16, expected_flags: u16) {
    machine.cpu.ax = 0x885A;
    // Start CF opposite to the expected result; preserve all other flags.
    machine.cpu.flags = expected_flags ^ 1;
    let mut expected_registers = registers(&machine.cpu);
    expected_registers.ax = expected_ax;
    let next_ip = machine.cpu.ip.wrapping_add(2);

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert_eq!(registers(&machine.cpu), expected_registers);
    assert_eq!(machine.cpu.flags, expected_flags);
    assert_eq!(machine.cpu.ip, next_ip);
}

#[test]
fn int15_88_at_reports_actual_extended_ram_in_kib_and_clears_carry() {
    for (size_override, expected_ax) in [
        (None, 0x3C00),           // Default AT: 16 MiB total, 15 MiB extended.
        (Some(0x400000), 0x0C00), // 4 MiB total, 3 MiB extended.
        (Some(0x100000), 0x0000), // Supported service, no extended RAM.
    ] {
        let mut machine = machine_for_program(MachineModel::IbmAt, &[0xCD, 0x15]);
        if let Some(size) = size_override {
            resize_memory(&mut machine.memory, size, 0);
        }
        check_query(&mut machine, expected_ax, 0x04D6);
    }
}

#[test]
fn int15_88_pc_retains_unsupported_response_and_preserves_al() {
    let mut machine = machine_for_program(MachineModel::IbmPc, &[0xCD, 0x15]);
    check_query(&mut machine, 0x805A, 0x04D7);
}
