use super::machine_for_program;
use crate::cpu::Flag;
use crate::machine::{KeyboardInputMode, Machine, MachineModel, MachineStepResult, ScanCode};
use crate::registers::SegmentReg;

fn at_keyboard_machine() -> Machine {
    let mut machine = machine_for_program(MachineModel::IbmAt, &[0xEB, 0xFE]); // JMP $
    machine.keyboard_input_mode = KeyboardInputMode::PcHardware;
    // Observe the PIC directly, without the CPU dispatching the interrupt.
    machine.cpu.set_flag(Flag::InterruptEnable, false);
    machine.write_port8(0x21, 0xFD).unwrap(); // Unmask only IRQ1.
    machine.write_port8(0x64, 0x60).unwrap();
    machine.write_port8(0x60, 0x45).unwrap(); // Translation, system flag, IRQ1.
    machine
}

fn receive_keyboard_irq(machine: &mut Machine, expected: u8) {
    // Check before polling. Reading status must not be what raises IRQ1.
    assert!(
        machine.pic.interrupt_pending(),
        "missing IRQ1 for {expected:02X}h"
    );
    assert_eq!(machine.pic.acknowledge().unwrap(), 0x09);
    assert_eq!(machine.read_port8(0x64).unwrap() & 1, 1);
    assert_eq!(machine.read_port8(0x60).unwrap(), expected);
    machine.write_port8(0x20, 0x20).unwrap(); // End of interrupt.
}

fn assert_keyboard_idle(machine: &mut Machine) {
    assert!(!machine.pic.interrupt_pending());
    assert_eq!(machine.read_port8(0x64).unwrap() & 1, 0);
}

#[test]
fn at_keyboard_id_raises_irq1_for_each_reply_byte() {
    let mut machine = at_keyboard_machine();
    machine.write_port8(0x60, 0xF2).unwrap();
    for expected in [0xFA, 0xAB, 0x41] {
        receive_keyboard_irq(&mut machine, expected);
    }
    assert_keyboard_idle(&mut machine);
}

fn at_mouse_machine() -> Machine {
    let mut machine = at_keyboard_machine();
    machine.write_port8(0x21, 0xF9).unwrap(); // IRQ1 and cascade.
    machine.write_port8(0xA0, 0x11).unwrap();
    for value in [0x70, 0x02, 0x01, 0xEF] {
        machine.write_port8(0xA1, value).unwrap(); // IRQ12 at vector 74h.
    }
    machine.write_port8(0x64, 0x60).unwrap();
    machine.write_port8(0x60, 0x47).unwrap(); // Enable both interrupt outputs.
    machine
}

fn receive_mouse_bytes(machine: &mut Machine, bytes: &[u8]) {
    for &expected in bytes {
        assert!(machine.pic.interrupt_pending());
        assert_eq!(machine.pic.acknowledge().unwrap(), 0x74);
        assert_eq!(machine.read_port8(0x64).unwrap() & 0x21, 0x21);
        assert_eq!(machine.read_port8(0x60).unwrap(), expected);
        machine.write_port8(0xA0, 0x20).unwrap();
        machine.write_port8(0x20, 0x20).unwrap();
    }
    assert_keyboard_idle(machine);
}

#[test]
fn at_mouse_reset_raises_irq12_for_each_reply_byte_then_returns_to_keyboard() {
    let mut machine = at_mouse_machine();
    machine.write_port8(0x64, 0xD4).unwrap();
    machine.write_port8(0x60, 0xFF).unwrap();
    receive_mouse_bytes(&mut machine, &[0xFA, 0xAA, 0x00]);
    machine.write_port8(0x60, 0xEE).unwrap(); // Keyboard echo without D4h.
    receive_keyboard_irq(&mut machine, 0xEE);
    assert_keyboard_idle(&mut machine);
}

#[test]
fn at_mouse_sample_raises_irq12_without_polling() {
    let mut machine = at_mouse_machine();
    machine.write_port8(0x64, 0xD4).unwrap();
    machine.write_port8(0x60, 0xF4).unwrap();
    receive_mouse_bytes(&mut machine, &[0xFA]);

    machine.move_mouse_by(5, -10);
    machine.set_mouse_buttons(true, false, false);
    let first_sample = crate::machine::CPU_HZ.div_ceil(100) as u32;
    machine.advance_devices(first_sample - 1);
    assert!(!machine.pic.interrupt_pending());
    machine.advance_devices(1);
    receive_mouse_bytes(&mut machine, &[0x29, 5, 0xF6]);
}

#[test]
fn at_keyboard_preserves_queued_press_and_release_while_interface_is_disabled() {
    let mut machine = at_keyboard_machine();
    machine.write_port8(0x64, 0xAD).unwrap();
    // Numpad 8 and dedicated Up share the same base scan code.
    for key in [ScanCode::Standard(0x48), ScanCode::Extended(0x48)] {
        machine.enqueue_pc_keyboard_event(key, true);
        machine.enqueue_pc_keyboard_event(key, false);
    }

    // Allow time for multiple transfers. Only one byte may be visible at a time.
    let advance = |machine: &mut Machine| {
        for _ in 0..3000 {
            machine.step().unwrap();
        }
    };
    advance(&mut machine);
    assert!(!machine.pic.interrupt_pending());
    assert_eq!(machine.read_port8(0x64).unwrap() & 1, 0);

    machine.write_port8(0x64, 0xAE).unwrap();
    for expected in [0x48, 0xC8, 0xE0, 0x48, 0xE0, 0xC8] {
        advance(&mut machine);
        receive_keyboard_irq(&mut machine, expected);
        assert_keyboard_idle(&mut machine);
    }
}

#[test]
fn at_led_command_and_data_each_raise_irq1_without_polling() {
    let mut machine = at_keyboard_machine();
    for byte in [0xED, 0x04] {
        machine.write_port8(0x60, byte).unwrap();
        receive_keyboard_irq(&mut machine, 0xFA);
        assert_keyboard_idle(&mut machine);
    }
}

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
    machine.memory.ram_mut()[..2].copy_from_slice(&[0x11, 0x22]);
    machine.memory.ram_mut()[0x100000..0x100002].copy_from_slice(&[0x33, 0x44]);

    for _ in 0..20 {
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
    }

    assert_eq!(machine.cpu.bx, 0x2211, "A20 starts disabled");
    assert_eq!(machine.cpu.cx, 0x4433, "enabling A20 exposes extended RAM");
    assert_eq!(machine.cpu.dx, 0x2211, "disabling A20 restores the alias");
    assert_eq!(&machine.memory.ram()[..2], &[0x88, 0x77]);
    assert_eq!(&machine.memory.ram()[0x100000..0x100002], &[0x66, 0x55]);
}

#[test]
fn guest_reset_pulse_resets_cpu_once_and_preserves_ram_and_devices() {
    for (output_port, reset_address) in [(0x01, 0xEFFFF0), (0x03, 0xFFFFF0)] {
        // MOV AL,FEh; OUT 64h,AL. The OUT must reset the CPU after it executes.
        let mut machine = machine_for_program(MachineModel::IbmAt, &[0xB0, 0xFE, 0xE6, 0x64]);
        machine.cpu.flags = 0x0047; // IF clear, distinguish pre-reset FLAGS.
        machine.cpu.msw = 0xFFF1; // Reset must return from protected mode.
        machine.write_port8(0x64, 0xD1).unwrap();
        machine.write_port8(0x60, output_port).unwrap();
        machine.pic.write(0x21, 0xA5);
        // The AT BIOS reads back its block transfer status after CPU reset.
        assert_eq!(machine.read_port8(0x80).unwrap(), 0xFF);
        machine.write_port8(0x80, 0x37).unwrap();

        // Supply the next instruction directly in RAM until ROM mapping is
        // implemented. Disabled A20 maps CPU address FFFFF0h to EFFFF0h.
        machine.memory.ram_mut()[reset_address..reset_address + 3]
            .copy_from_slice(&[0xBB, 0x34, 0x12]);
        let expected_memory = machine.memory.ram().to_vec();
        for _ in 0..2 {
            assert!(matches!(
                machine.step().unwrap(),
                MachineStepResult::Continue
            ));
        }

        assert_eq!(machine.cpu.segment_reg(SegmentReg::Cs), 0xF000);
        assert_eq!(machine.cpu.ip, 0xFFF0);
        assert_eq!(machine.cpu.msw, 0xFFF0);
        assert_eq!(machine.cpu.flags, 0x0002);
        assert_eq!(machine.a20_enabled(), output_port & 2 != 0);
        assert!(machine.memory.ram() == expected_memory);
        assert_eq!(machine.read_port8(0x21).unwrap(), 0xA5);
        assert_eq!(machine.read_port8(0x80).unwrap(), 0x37);

        // Execute MOV BX,1234h from the reset address. A later controller
        // command must not consume the same reset request a second time.
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert_eq!(machine.cpu.bx, 0x1234);
        assert_eq!(machine.cpu.ip, 0xFFF3);
        machine.write_port8(0x64, 0xD0).unwrap();
        assert_eq!(machine.cpu.ip, 0xFFF3);
        assert_eq!(machine.read_port8(0x60).unwrap(), output_port);
        assert_eq!(machine.read_port8(0x21).unwrap(), 0xA5);
        assert!(machine.memory.ram() == expected_memory);
    }
}
