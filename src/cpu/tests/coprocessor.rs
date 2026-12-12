use super::support::{CpuSnapshot, instruction_privilege_fixture as fixture};
use super::{CpuModel, CpuStepResult};

const IP: u16 = 0x0100;
const MP: u16 = 2;
const EM: u16 = 4;
const TS: u16 = 8;

fn check_step(model: CpuModel, bits: u16, instruction: &[u8], expect_fault: bool) {
    let (mut cpu, mut memory) = fixture(model, None, 0x0847, IP, instruction);
    cpu.msw |= bits;
    let mut expected = CpuSnapshot::new(&cpu);
    let result = cpu.step(&mut memory[..]).unwrap();
    let case = format!("bytes {instruction:02X?}, MSW {bits:04X}");
    if expect_fault {
        let CpuStepResult::Fault { fault, restart_ip } = result else {
            panic!("expected exception 7 for {case}");
        };
        assert_eq!(fault.vector(), 7, "{case}");
        assert_eq!(fault.error_code(), None, "{case}");
        assert_eq!(restart_ip, IP, "{case}");
    } else {
        assert!(matches!(result, CpuStepResult::Continue), "{case}");
        expected.ip += instruction.len() as u16;
    }
    assert_eq!(CpuSnapshot::new(&cpu), expected, "{case}");
}

#[test]
fn i80286_wait_requires_both_mp_and_ts_but_esc_traps_on_em_or_ts() {
    for (bits, wait_fault, esc_fault) in [
        (0, false, false),
        (MP, false, false),
        (EM, false, true),
        (MP | EM, false, true),
        (TS, false, true),
        (MP | TS, true, true),
        (EM | TS, false, true),
        (MP | EM | TS, true, true),
    ] {
        check_step(CpuModel::I80286, bits, &[0x9B], wait_fault);
        check_step(CpuModel::I80286, bits, &[0xDB, 0xE3], esc_fault);
    }
}

#[test]
fn i80286_esc_fault_precedes_operand_access_and_restarts_at_prefix() {
    // ES:[FFFFh] would fault on a word read across the segment boundary.
    check_step(CpuModel::I80286, EM, &[0x26, 0xD8, 0x06, 0xFF, 0xFF], true);
}

#[test]
fn i8088_wait_and_esc_ignore_286_machine_status_bits() {
    check_step(CpuModel::I8088, MP | EM | TS, &[0x9B], false);
    check_step(
        CpuModel::I8088,
        MP | EM | TS,
        &[0xDF, 0x06, 0x00, 0x02],
        false,
    );
}
