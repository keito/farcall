use super::machine_for_program;
use crate::cpu::Flag;
use crate::machine::{MachineModel, MachineStepResult};

#[test]
fn guest_keyboard_port_io_uses_the_at_controller_only_on_at_machines() {
    let program = [
        0xB0, 0xD1, // MOV AL,D1h: write output-port command.
        0xE6, 0x64, // OUT 64h,AL.
        0xB0, 0xA3, // MOV AL,A3h: preserve the full output-port byte.
        0xE6, 0x60, // OUT 60h,AL.
        0xB0, 0xD0, // MOV AL,D0h: read output-port command.
        0xE6, 0x64, // OUT 64h,AL.
        0xE4, 0x64, // IN AL,64h: status before reading the reply.
        0x88, 0xC3, // MOV BL,AL.
        0xE4, 0x60, // IN AL,60h: collect the reply.
        0x88, 0xC7, // MOV BH,AL.
        0xE4, 0x64, // IN AL,64h: status after reading the reply.
        0x88, 0xC1, // MOV CL,AL.
    ];
    for (model, expected_bx, expected_status) in [
        (MachineModel::IbmAt, 0xA301, 0x00),
        // The PC reads its PPI scan code at 60h; 64h is unmapped.
        (MachineModel::IbmPc, 0x5AFF, 0xFF),
    ] {
        let mut machine = machine_for_program(model, &program);
        machine.cpu.set_flag(Flag::InterruptEnable, false);
        machine.ppi.write(0x61, 0x40); // Enable receipt of the PPI scan code.
        assert!(machine.ppi.try_receive_scan_code(0x5A));

        for _ in 0..12 {
            assert!(matches!(
                machine.step().unwrap(),
                MachineStepResult::Continue
            ));
        }

        assert_eq!(machine.cpu.bx, expected_bx);
        assert_eq!(machine.cpu.cx as u8, expected_status);
    }
}

#[test]
fn guest_a20_writes_affect_subsequent_cpu_reads_and_writes() {
    let program = [
        0xB8, 0xFF, 0xFF, // MOV AX,FFFFh.
        0x8E, 0xD8, // MOV DS,AX: DS:0010h addresses physical 100000h.
        0xA1, 0x10, 0x00, // MOV AX,[0010h]: A20 starts disabled.
        0x89, 0xC3, // MOV BX,AX.
        0xB0, 0xD1, // MOV AL,D1h.
        0xE6, 0x64, // OUT 64h,AL.
        0xB0, 0x03, // MOV AL,03h: enable A20, keep reset inactive.
        0xE6, 0x60, // OUT 60h,AL.
        0xA1, 0x10, 0x00, // MOV AX,[0010h]: read extended memory now.
        0x89, 0xC1, // MOV CX,AX.
        0xB8, 0x66, 0x55, // MOV AX,5566h.
        0xA3, 0x10, 0x00, // MOV [0010h],AX: write extended memory.
        0xB0, 0xD1, // MOV AL,D1h.
        0xE6, 0x64, // OUT 64h,AL.
        0xB0, 0x01, // MOV AL,01h: disable A20, keep reset inactive.
        0xE6, 0x60, // OUT 60h,AL.
        0xA1, 0x10, 0x00, // MOV AX,[0010h]: read the low-memory alias again.
        0x89, 0xC2, // MOV DX,AX.
        0xB8, 0x88, 0x77, // MOV AX,7788h.
        0xA3, 0x10, 0x00, // MOV [0010h],AX: write the low-memory alias.
    ];
    let mut machine = machine_for_program(MachineModel::IbmAt, &program);
    machine.cpu.set_flag(Flag::InterruptEnable, false);
    machine.memory[..2].copy_from_slice(&[0x11, 0x22]);
    machine.memory[0x100000..0x100002].copy_from_slice(&[0x33, 0x44]);

    for _ in 0..20 {
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
    }

    assert_eq!(machine.cpu.bx, 0x2211, "A20 starts disabled");
    assert_eq!(machine.cpu.cx, 0x4433, "enabling A20 exposes extended RAM");
    assert_eq!(machine.cpu.dx, 0x2211, "disabling A20 restores the alias");
    assert_eq!(&machine.memory[..2], &[0x88, 0x77]);
    assert_eq!(&machine.memory[0x100000..0x100002], &[0x66, 0x55]);
}
