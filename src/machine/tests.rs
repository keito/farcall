use crate::cpu::CpuModel;
use crate::machine::bios::Bios;
use crate::machine::bios_keyboard::{BiosKeyStroke, BiosKeyboard};
use crate::machine::dos::Dos;
use crate::machine::{Dma, Fdc, KeyboardInputMode, PcKeyboard, Pic, Pit, Ppi};
use crate::memory::PhysicalMemory;
use crate::registers::SegmentReg;

use super::{CgaVideo, Cpu, InterruptResult, LoadMode, Machine, MachineModel, MachineStepResult};

mod bios_memory;
mod bios_video;
mod disk;
mod general_protection;
mod insb;
mod insw;
mod keyboard_controller;
mod rom;
mod stack_interrupt;
mod string_input;
mod xt_cf;

fn memory_with_fill(ram_size: usize, value: u8) -> PhysicalMemory {
    let mut memory = PhysicalMemory::new(ram_size);
    memory.ram_mut().fill(value);
    memory
}

fn resize_memory(memory: &mut PhysicalMemory, ram_size: usize, value: u8) {
    let mut resized = memory_with_fill(ram_size, value);
    let retained = memory.ram().len().min(ram_size);
    resized.ram_mut()[..retained].copy_from_slice(&memory.ram()[..retained]);
    *memory = resized;
}

fn machine_for_program(model: super::MachineModel, program: &[u8]) -> Machine {
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "farcall-bios-test-{}-{}.com",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(program).unwrap();
    drop(file);
    let machine = Machine::new(
        super::MachineConfig { model },
        super::BootMode::Com {
            program: path.clone(),
        },
        0,
    );
    fs::remove_file(path).unwrap();
    machine.unwrap()
}

#[test]
fn dosbox_reset_and_identification_probe_succeeds_only_on_at() {
    let program = [
        0xB8, 0x56, 0x4D, // MOV AX,4D56h
        0xE7, 0x28, // OUT 28h,AX advances only the index by two bytes.
        0xE4, 0x2A, // IN AL,2Ah reads the byte positions.
        0xB0, 0xFF, // MOV AL,FFh
        0xE6, 0x2A, // Reset interface.
        0xB0, 0x00, 0xE6, 0x2A, // Reset latches.
        0xE5, 0x29, 0x89, 0xC3, // IN AX,29h / MOV BX,AX
        0xE5, 0x29, 0x89, 0xC1, // IN AX,29h / MOV CX,AX
        0xB0, 0x00, 0xE6, 0x2A, // Reset latches.
        0xE5, 0x28, 0x89, 0xC2, // IN AX,28h / MOV DX,AX
        0xE5, 0x28, // IN AX,28h
        0xB8, 0x00, 0x00, // MOV AX,0
        0xE6, 0x2A, // Reset latches.
        0xE7, 0x28, 0xE7, 0x28, // OUT 28h,AX twice selects register 0.
        0xE6, 0x2A, // Reset latches.
        0xE5, 0x29, 0x89, 0xC3, // IN AX,29h / MOV BX,AX
        0xE5, 0x29, // IN AX,29h
    ];
    for (model, status, words) in [
        (MachineModel::IbmAt, 0x80, [0xB0C5, 0x0D05, 0xBB66, 0xAA55]),
        (MachineModel::IbmPc, 0xFF, [0xFFFF; 4]),
    ] {
        let mut machine = machine_for_program(model, &program);
        for step in 1..=16 {
            assert!(matches!(
                machine.step().unwrap(),
                MachineStepResult::Continue
            ));
            if step == 3 {
                assert_eq!(machine.cpu.ax as u8, status);
            }
        }
        let cpu = &machine.cpu;
        assert_eq!([cpu.bx, cpu.cx, cpu.dx, cpu.ax], words);
        for _ in 0..8 {
            assert!(matches!(
                machine.step().unwrap(),
                MachineStepResult::Continue
            ));
        }
        let id = (u32::from(machine.cpu.ax) << 16) | u32::from(machine.cpu.bx);
        assert_eq!(
            id,
            match model {
                MachineModel::IbmAt => 0xD05B_0740,
                MachineModel::IbmPc => 0xFFFF_FFFF,
            }
        );
    }
}

#[test]
fn dosbox_mouse_position_stays_consistent_across_two_word_reads() {
    let program = [
        0xB8, 0x56, 0x4D, 0xE7, 0x28, // Select normalized mouse position, low word.
        0xB8, 0x43, 0x00, 0xE7, 0x28, // High word.
        0xE5, 0x29, 0xE5, 0x29, // Read X, then Y.
        0xE5, 0x29, 0xE5, 0x29, // Read the next pair.
    ];
    let mut machine = machine_for_program(MachineModel::IbmAt, &program);
    machine.set_mouse_position(0x1234, 0x5678);
    for _ in 0..4 {
        machine.step().unwrap();
    }
    machine.step().unwrap();
    assert_eq!(machine.cpu.ax, 0x1234);
    machine.set_mouse_position(0x9ABC, 0xDEF0);
    for expected in [0x5678, 0x9ABC, 0xDEF0] {
        machine.step().unwrap();
        assert_eq!(machine.cpu.ax, expected);
    }
}

#[test]
fn divide_errors_enter_vector_zero_and_iret_resumes_after_div_on_8086() {
    // The 8086 saves the address after DIV, unlike later processors' restartable
    // divide faults. Test register and memory forms, including IP wrapping.
    // 8086 Family Users Manual, Interrupt Procedures (2-26), Division (2-37).
    for (dx, ax, divisor) in [(0, 10, 0), (1, 0, 1)] {
        for flags in [0xFDD7u16, 0xFFD7] {
            // IF clear/set; TF set in both.
            for (instruction, ip, return_ip) in [
                (&[0xF7, 0xF3][..], 0x0100, 0x0102u16),          // DIV BX.
                (&[0xF7, 0x36, 0x34, 0x12][..], 0x0100, 0x0104), // DIV word [DS:1234].
                (&[0xF7, 0xF3][..], 0xFFFF, 0x0001),
                (&[0xF7, 0x36, 0x34, 0x12][..], 0xFFFE, 0x0002),
            ] {
                let mut machine = Machine {
                    model: MachineModel::IbmPc,
                    at_keyboard_controller: None,
                    vga_video: None,
                    rtc_cmos: None,
                    bios: Some(Bios::new(MachineModel::IbmPc)),
                    cpu: Cpu::new(CpuModel::I8088, 0),
                    memory: memory_with_fill(0x50000, 0xCC),
                    dma: Dma::new(),
                    dos: Some(Dos::new()),
                    dosbox_integration: None,
                    fdc: Fdc::new(),
                    floppy_images: [None, None],
                    pit_cycle_remainder: 0,
                    post_code: 0xFF,
                    total_elapsed_cycles: 0,
                    verbosity: 0,
                    load_mode: LoadMode::Com,
                    keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
                    pc_keyboard: PcKeyboard::new(),
                    bios_keyboard: BiosKeyboard::new(),
                    synthetic_int09_pending: false,
                    xt_cf: None,
                    pic: Pic::new(MachineModel::IbmPc),
                    pit: Pit::new(),
                    ppi: Ppi::new(),
                    cga_video: CgaVideo::new(),
                };
                machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
                machine.cpu.ip = ip;
                machine.cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
                machine.cpu.sp = 0x0800;
                machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000);
                machine.cpu.ax = ax;
                machine.cpu.dx = dx;
                machine.cpu.bx = divisor;
                machine.cpu.flags = flags;
                // Type 0 vector: offset 0200h, segment 2000h, at physical zero.
                machine.memory.ram_mut()[..4].copy_from_slice(&[0x00, 0x02, 0x00, 0x20]);
                machine.memory.ram_mut()[0x41234..0x41236].copy_from_slice(&divisor.to_le_bytes());
                let before_wrap = instruction.len().min(0x10000 - usize::from(ip));
                let start = 0x10000 + usize::from(ip);
                machine.memory.ram_mut()[start..start + before_wrap]
                    .copy_from_slice(&instruction[..before_wrap]);
                machine.memory.ram_mut()[0x10000..0x10000 + instruction.len() - before_wrap]
                    .copy_from_slice(&instruction[before_wrap..]);
                let continuation = 0x10000 + usize::from(return_ip);
                // Following DIV: MOV BX,BEEFh; INT 20h.
                machine.memory.ram_mut()[continuation..continuation + 5]
                    .copy_from_slice(&[0xBB, 0xEF, 0xBE, 0xCD, 0x20]);
                // Handler changes SI and arithmetic flags, then returns.
                machine.memory.ram_mut()[0x20200..0x20202].copy_from_slice(&[0x46, 0xCF]); // INC SI; IRET.
                let original_memory = machine.memory.ram().to_vec();

                assert!(matches!(
                    machine.step().unwrap(),
                    MachineStepResult::Continue
                ));

                assert_eq!(
                    (
                        machine.cpu.segment_reg(SegmentReg::Cs),
                        machine.cpu.ip,
                        machine.cpu.sp
                    ),
                    (0x2000, 0x0200, 0x07FA)
                );
                let saved_flags = u16::from_le_bytes([
                    machine.memory.ram()[0x307FE],
                    machine.memory.ram()[0x307FF],
                ]);
                // DIV's arithmetic flags and error AX/DX results are undefined.
                // The saved control flags, however, must be the caller's.
                assert_eq!(saved_flags & !0x08D5, flags & !0x08D5);
                assert_eq!(
                    machine.cpu.flags,
                    saved_flags & !0x0300,
                    "interrupt entry clears IF/TF"
                );
                let [ip_low, ip_high] = return_ip.to_le_bytes();
                assert_eq!(
                    &machine.memory.ram()[0x307FA..0x307FE],
                    &[ip_low, ip_high, 0x00, 0x10]
                );
                let mut expected_memory = original_memory;
                expected_memory[0x307FA..0x30800].copy_from_slice(&[
                    ip_low,
                    ip_high,
                    0x00,
                    0x10,
                    saved_flags as u8,
                    (saved_flags >> 8) as u8,
                ]);
                assert!(
                    machine.memory.ram() == expected_memory,
                    "push exactly one interrupt frame through SS"
                );
                assert_eq!((machine.cpu.bx, machine.cpu.si), (divisor, 0));
                assert_eq!(
                    (
                        machine.cpu.segment_reg(SegmentReg::Ss),
                        machine.cpu.segment_reg(SegmentReg::Ds)
                    ),
                    (0x3000, 0x4000)
                );

                assert!(matches!(
                    machine.step().unwrap(),
                    MachineStepResult::Continue
                )); // INC SI.
                assert_eq!(machine.cpu.si, 1);
                assert!(matches!(
                    machine.step().unwrap(),
                    MachineStepResult::Continue
                )); // IRET.
                assert_eq!(
                    (
                        machine.cpu.segment_reg(SegmentReg::Cs),
                        machine.cpu.ip,
                        machine.cpu.sp
                    ),
                    (0x1000, return_ip, 0x0800)
                );
                assert_eq!(machine.cpu.flags, saved_flags);
                assert!(
                    machine.memory.ram() == expected_memory,
                    "IRET does not erase the stack frame"
                );

                assert!(matches!(
                    machine.step().unwrap(),
                    MachineStepResult::Continue
                )); // Caller MOV.
                assert_eq!(machine.cpu.bx, 0xBEEF);
                assert_eq!(machine.cpu.si, 1, "the divide handler ran exactly once");
                assert!(matches!(
                    machine.step().unwrap(),
                    MachineStepResult::Exit(0)
                ));
            }
        }
    }
}

#[test]
fn int60_runs_a_guest_handler_and_iret_resumes_the_caller_in_its_original_segment() {
    let mut machine = Machine {
        model: MachineModel::IbmPc,
        at_keyboard_controller: None,
        vga_video: None,
        rtc_cmos: None,
        bios: Some(Bios::new(MachineModel::IbmPc)),
        cpu: Cpu::new(CpuModel::I8088, 0),
        memory: memory_with_fill(0x40000, 0xCC),
        dma: Dma::new(),
        dos: Some(Dos::new()),
        dosbox_integration: None,
        fdc: Fdc::new(),
        floppy_images: [None, None],
        pit_cycle_remainder: 0,
        post_code: 0xFF,
        total_elapsed_cycles: 0,
        verbosity: 0,
        load_mode: LoadMode::Com,
        keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
        pc_keyboard: PcKeyboard::new(),
        bios_keyboard: BiosKeyboard::new(),
        synthetic_int09_pending: false,
        xt_cf: None,
        pic: Pic::new(MachineModel::IbmPc),
        pit: Pit::new(),
        ppi: Ppi::new(),
        cga_video: CgaVideo::new(),
    };
    machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    machine.cpu.ip = 0x0100;
    machine.cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    machine.cpu.sp = 0x0800;
    machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000); // The vector table must not depend on DS.
    machine.cpu.flags = 0xF6D7;
    machine.memory.ram_mut()[0x180..0x184].copy_from_slice(&[0x00, 0x02, 0x00, 0x20]);
    // INT 60h; MOV BX,BEEFh; INT 20h (existing hosted DOS exit).
    machine.memory.ram_mut()[0x10100..0x10107]
        .copy_from_slice(&[0xCD, 0x60, 0xBB, 0xEF, 0xBE, 0xCD, 0x20]);
    // Handler at 2000:0200: MOV AX,1234h; CMP AL,34h; IRET.
    machine.memory.ram_mut()[0x20200..0x20206]
        .copy_from_slice(&[0xB8, 0x34, 0x12, 0x3C, 0x34, 0xCF]);

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert_eq!(
        (
            machine.cpu.segment_reg(SegmentReg::Cs),
            machine.cpu.ip,
            machine.cpu.sp
        ),
        (0x2000, 0x0200, 0x07FA)
    );
    assert_eq!(machine.cpu.flags, 0xF4D7);
    assert_eq!(
        &machine.memory.ram()[0x307FA..0x30800],
        &[0x02, 0x01, 0x00, 0x10, 0xD7, 0xF6]
    );

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    )); // MOV
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    )); // CMP
    assert_eq!(machine.cpu.ax, 0x1234);
    assert_eq!(
        machine.cpu.flags, 0xF446,
        "handler changes flags before IRET"
    );
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    )); // IRET
    assert_eq!(
        (
            machine.cpu.segment_reg(SegmentReg::Cs),
            machine.cpu.ip,
            machine.cpu.sp
        ),
        (0x1000, 0x0102, 0x0800)
    );
    assert_eq!(machine.cpu.flags, 0xF6D7);
    assert_eq!(
        machine.cpu.ax, 0x1234,
        "IRET does not restore general registers"
    );
    assert_eq!(
        (
            machine.cpu.segment_reg(SegmentReg::Ss),
            machine.cpu.segment_reg(SegmentReg::Ds)
        ),
        (0x3000, 0x4000)
    );

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    )); // Caller MOV
    assert_eq!(machine.cpu.bx, 0xBEEF);
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Exit(0)
    ));
}

#[test]
fn write_service_clears_only_carry() {
    let mut machine = Machine {
        model: MachineModel::IbmPc,
        at_keyboard_controller: None,
        vga_video: None,
        rtc_cmos: None,
        bios: Some(Bios::new(MachineModel::IbmPc)),
        cpu: Cpu::new(CpuModel::I8088, 0),
        dma: Dma::new(),
        memory: memory_with_fill(16, 0),
        dos: Some(Dos::new()),
        dosbox_integration: None,
        fdc: Fdc::new(),
        floppy_images: [None, None],
        pit_cycle_remainder: 0,
        post_code: 0xFF,
        total_elapsed_cycles: 0,
        verbosity: 0,
        load_mode: LoadMode::Com,
        keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
        pc_keyboard: PcKeyboard::new(),
        bios_keyboard: BiosKeyboard::new(),
        synthetic_int09_pending: false,
        xt_cf: None,
        pic: Pic::new(MachineModel::IbmPc),
        pit: Pit::new(),
        ppi: Ppi::new(),
        cga_video: CgaVideo::new(),
    };
    machine.cpu.ax = 0x4000;
    machine.cpu.bx = 1;
    machine.cpu.cx = 0;
    machine.cpu.dx = 8;
    machine.cpu.flags = 0x0243; // Carry, zero, interrupt-enable, and reserved bit 1.

    let result = machine
        .dos
        .as_ref()
        .unwrap()
        .write_service(
            &mut machine.cpu,
            machine.memory.ram_mut(),
            &mut machine.cga_video,
        )
        .expect("stdout write should succeed");

    assert!(matches!(result, InterruptResult::ResumeExecution));
    assert_eq!(machine.cpu.ax, 0);
    assert_eq!(machine.cpu.flags, 0x0242, "only carry should be cleared");
}

#[test]
fn dos_termination_returns_al_as_exit_code() {
    for (ax, expected_code) in [(0x4C00, 0), (0x4C01, 1), (0x4CFF, 255)] {
        let mut machine = Machine {
            model: MachineModel::IbmPc,
            at_keyboard_controller: None,
            vga_video: None,
            rtc_cmos: None,
            bios: Some(Bios::new(MachineModel::IbmPc)),
            bios_keyboard: BiosKeyboard::new(),
            cpu: Cpu::new(CpuModel::I8088, 0),
            dma: Dma::new(),
            memory: memory_with_fill(0, 0),
            dos: Some(Dos::new()),
            dosbox_integration: None,
            fdc: Fdc::new(),
            floppy_images: [None, None],
            pit_cycle_remainder: 0,
            post_code: 0xFF,
            total_elapsed_cycles: 0,
            verbosity: 0,
            load_mode: LoadMode::Com,
            keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
            pc_keyboard: PcKeyboard::new(),
            synthetic_int09_pending: false,
            xt_cf: None,
            pic: Pic::new(MachineModel::IbmPc),
            pit: Pit::new(),
            ppi: Ppi::new(),
            cga_video: CgaVideo::new(),
        };
        machine.cpu.ax = ax;

        let result = machine
            .handle_interrupt(0x21, machine.cpu.ip)
            .expect("DOS termination should succeed");

        match result {
            InterruptResult::Exit(code) => assert_eq!(code, expected_code),
            InterruptResult::ResumeExecution => panic!("termination must not resume execution"),
            InterruptResult::WaitingForInput => panic!("termination must not wait for input"),
        }
    }
}

fn machine_for_pending_read(max_bytes: u16) -> Machine {
    let mut machine = Machine {
        model: MachineModel::IbmPc,
        at_keyboard_controller: None,
        vga_video: None,
        rtc_cmos: None,
        bios: Some(Bios::new(MachineModel::IbmPc)),
        bios_keyboard: BiosKeyboard::new(),
        cpu: Cpu::new(CpuModel::I8088, 0),
        dma: Dma::new(),
        memory: memory_with_fill(0x100000, 0xCC),
        dos: Some(Dos::new()),
        dosbox_integration: None,
        fdc: Fdc::new(),
        floppy_images: [None, None],
        pit_cycle_remainder: 0,
        post_code: 0xFF,
        total_elapsed_cycles: 0,
        verbosity: 0,
        load_mode: LoadMode::Com,
        keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
        pc_keyboard: PcKeyboard::new(),
        synthetic_int09_pending: false,
        xt_cf: None,
        pic: Pic::new(MachineModel::IbmPc),
        pit: Pit::new(),
        ppi: Ppi::new(),
        cga_video: CgaVideo::new(),
    };
    machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    machine.cpu.ip = 0x0100;
    machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    machine.cpu.dx = 0x1234;
    machine.cpu.cx = max_bytes;
    machine.cpu.bx = 0;
    machine.cpu.ax = 0x3F00;
    machine.cpu.flags = 0x0243;
    // INT 21h; MOV BX,BEEFh. The MOV must wait until the read finishes.
    machine.memory.ram_mut()[0x10100..0x10105].copy_from_slice(&[0xCD, 0x21, 0xBB, 0xEF, 0xBE]);
    machine
        .cga_video
        .clear_text(machine.memory.ram_mut())
        .unwrap();
    machine
}

fn ascii_key(byte: u8) -> BiosKeyStroke {
    BiosKeyStroke {
        ascii: Some(byte),
        scan_code: 0, // These tests exercise DOS character input, not BIOS scan codes.
    }
}

#[test]
fn dos_handle_read_normalizes_the_buffer_before_crossing_the_original_offset_boundary() {
    // DOS 2.0 $Read calls PushDMA/ptr_normalize before transferring data.
    // https://github.com/microsoft/MS-DOS/blob/main/v2.0/source/XENIX2.ASM#L206-L312
    // Both pointers normalize to 2000:000F, so three bytes fit without wrapping.
    for (ds, dx) in [(0x2000, 0x000F), (0x1001, 0xFFFF)] {
        let mut machine = machine_for_pending_read(3);
        machine.cpu.set_real_mode_segment(SegmentReg::Ds, ds);
        machine.cpu.dx = dx;
        machine
            .dos
            .as_mut()
            .unwrap()
            .console_read_buffer
            .extend(b"A\r\n");
        let mut expected = machine.memory.ram().to_vec();
        expected[0x2000F..0x20012].copy_from_slice(b"A\r\n");

        assert!(matches!(
            machine
                .dos
                .as_mut()
                .unwrap()
                .read_service(&mut machine.cpu, machine.memory.ram_mut())
                .unwrap(),
            InterruptResult::WaitingForInput
        ));
        assert!(matches!(
            machine
                .dos
                .as_mut()
                .unwrap()
                .handle_pending_input(
                    &mut machine.cpu,
                    machine.memory.ram_mut(),
                    &mut machine.bios_keyboard,
                    &mut machine.cga_video
                )
                .unwrap(),
            MachineStepResult::Continue
        ));

        assert_eq!(machine.cpu.ax, 3);
        assert_eq!(machine.cpu.flags, 0x0242);
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Ds), machine.cpu.dx),
            (ds, dx)
        );
        assert!(!machine.dos.as_ref().unwrap().has_pending_input());
        assert!(machine.dos.as_ref().unwrap().console_read_buffer.is_empty());
        assert!(
            machine.memory.ram() == expected,
            "DS:DX={ds:04X}:{dx:04X}: input belongs at 2000Fh–20011h, not at the original segment base"
        );
    }
}

#[test]
fn dos_handle_write_normalizes_the_buffer_before_crossing_the_original_offset_boundary() {
    // $Write uses the same normalized pointer as $Read, unlike AH=09h.
    // https://github.com/microsoft/MS-DOS/blob/main/v2.0/source/XENIX2.ASM#L206-L339
    for (ds, dx) in [(0x2000, 0x000F), (0x1001, 0xFFFF)] {
        let mut machine = machine_for_pending_read(2);
        machine.cpu.ax = 0x4000;
        machine.cpu.bx = 1;
        machine.cpu.set_real_mode_segment(SegmentReg::Ds, ds);
        machine.cpu.dx = dx;
        machine.memory.ram_mut()[0x2000F..0x20011].copy_from_slice(b"AB");
        machine.memory.ram_mut()[0x10010] = b'Z'; // Wrong byte if the original DX wraps.
        let mut expected = machine.memory.ram().to_vec();
        expected[0xB8000] = b'A';
        expected[0xB8002] = b'B';

        assert!(matches!(
            machine
                .dos
                .as_ref()
                .unwrap()
                .write_service(
                    &mut machine.cpu,
                    machine.memory.ram_mut(),
                    &mut machine.cga_video,
                )
                .unwrap(),
            InterruptResult::ResumeExecution
        ));

        assert_eq!(machine.cpu.ax, 2);
        assert_eq!(machine.cpu.flags, 0x0242);
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Ds), machine.cpu.dx),
            (ds, dx)
        );
        assert!(
            machine.memory.ram() == expected,
            "DS:DX={ds:04X}:{dx:04X}: stdout must receive AB, not AZ"
        );
    }
}

#[test]
fn dos_dollar_string_keeps_the_original_segment_when_its_offset_wraps() {
    // AH=09h is different: MOV SI,DX followed by LODSB, with no normalization.
    // https://github.com/microsoft/MS-DOS/blob/main/v4.0/src/DOS/CPMIO.ASM#L209-L229
    let mut machine = machine_for_pending_read(0);
    machine.cpu.ax = 0x0900;
    machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x1001);
    machine.cpu.dx = 0xFFFF;
    machine.memory.ram_mut()[0x2000F] = b'A';
    machine.memory.ram_mut()[0x10010..0x10012].copy_from_slice(b"Z$");
    machine.memory.ram_mut()[0x20010..0x20012].copy_from_slice(b"B$");
    let mut expected = machine.memory.ram().to_vec();
    expected[0xB8000] = b'A';
    expected[0xB8002] = b'Z';

    assert!(matches!(
        machine
            .dos
            .as_ref()
            .unwrap()
            .print_string_service(
                &mut machine.cpu,
                machine.memory.ram_mut(),
                &mut machine.cga_video,
            )
            .unwrap(),
        InterruptResult::ResumeExecution
    ));

    assert_eq!(machine.cpu.ax, 0x0924);
    assert_eq!(machine.cpu.flags, 0x0243);
    assert_eq!(
        (machine.cpu.segment_reg(SegmentReg::Ds), machine.cpu.dx),
        (0x1001, 0xFFFF)
    );
    assert!(
        machine.memory.ram() == expected,
        "AH=09h should print AZ from the original segment"
    );
}

#[test]
fn dos_handle_read_length_limit_includes_the_last_byte_of_the_normalized_segment() {
    // Original DS=1001h; these normalize to 2000:0000, 2000:0001, 2000:000F.
    // Literal counts cover offset zero, just short of the end, exact end, and excess.
    for (dx, requested, expected_count, start) in [
        (0xFFF0, 0xFFFF, 0xFFFF, 0x20000),
        (0xFFF1, 0xFFFF, 0xFFFF, 0x20001),
        (0xFFFF, 0xFFF0, 0xFFF0, 0x2000F),
        (0xFFFF, 0xFFF1, 0xFFF1, 0x2000F),
        (0xFFFF, 0xFFF2, 0xFFF1, 0x2000F),
        (0xFFFF, 0xFFFF, 0xFFF1, 0x2000F),
    ] {
        let mut machine = machine_for_pending_read(requested);
        machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x1001);
        machine.cpu.dx = dx;
        // Preloaded input avoids keyboard echo and guest loops.
        machine
            .dos
            .as_mut()
            .unwrap()
            .console_read_buffer
            .extend(vec![b'R'; requested as usize]);
        let mut expected_memory = machine.memory.ram().to_vec();
        expected_memory[start..start + expected_count as usize].fill(b'R');

        assert!(matches!(
            machine
                .dos
                .as_mut()
                .unwrap()
                .read_service(&mut machine.cpu, machine.memory.ram_mut())
                .unwrap(),
            InterruptResult::WaitingForInput
        ));
        assert!(matches!(
            machine
                .dos
                .as_mut()
                .unwrap()
                .handle_pending_input(
                    &mut machine.cpu,
                    machine.memory.ram_mut(),
                    &mut machine.bios_keyboard,
                    &mut machine.cga_video
                )
                .unwrap(),
            MachineStepResult::Continue
        ));

        assert_eq!(
            machine.cpu.ax, expected_count,
            "DX={dx:04X}, CX={requested:04X}"
        );
        assert_eq!(machine.cpu.cx, requested);
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Ds), machine.cpu.dx),
            (0x1001, dx)
        );
        assert_eq!(machine.cpu.flags, 0x0242);
        assert_eq!(
            machine.dos.as_ref().unwrap().console_read_buffer.len(),
            (requested - expected_count) as usize
        );
        assert!(!machine.dos.as_ref().unwrap().has_pending_input());
        assert!(
            machine.memory.ram() == expected_memory,
            "write the final allowed byte without wrapping"
        );
    }
}

#[test]
fn dos_handle_write_length_limit_includes_the_last_byte_of_the_normalized_segment() {
    for (dx, requested, expected_count, start, prints_last_byte) in [
        (0xFFF0, 0xFFFF, 0xFFFF, 0x20000, false),
        (0xFFF1, 0xFFFF, 0xFFFF, 0x20001, true),
        (0xFFFF, 0xFFF0, 0xFFF0, 0x2000F, false),
        (0xFFFF, 0xFFF1, 0xFFF1, 0x2000F, true),
        (0xFFFF, 0xFFF2, 0xFFF1, 0x2000F, true),
        (0xFFFF, 0xFFFF, 0xFFF1, 0x2000F, true),
    ] {
        let mut machine = machine_for_pending_read(requested);
        machine.cpu.ax = 0x4000;
        machine.cpu.bx = 1;
        machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x1001);
        machine.cpu.dx = dx;
        // NUL has no display effect; L identifies the segment's final byte.
        machine.memory.ram_mut()[start..0x30000].fill(0);
        machine.memory.ram_mut()[0x2FFFF] = b'L';
        machine.memory.ram_mut()[0x20000] = b'X'; // Detect wrapping for pointers starting later.
        if start == 0x20000 {
            machine.memory.ram_mut()[start] = 0;
        }
        let mut expected_memory = machine.memory.ram().to_vec();
        if prints_last_byte {
            expected_memory[0xB8000] = b'L';
        }

        assert!(matches!(
            machine
                .dos
                .as_ref()
                .unwrap()
                .write_service(
                    &mut machine.cpu,
                    machine.memory.ram_mut(),
                    &mut machine.cga_video,
                )
                .unwrap(),
            InterruptResult::ResumeExecution
        ));

        assert_eq!(
            machine.cpu.ax, expected_count,
            "DX={dx:04X}, CX={requested:04X}"
        );
        assert_eq!(machine.cpu.cx, requested);
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Ds), machine.cpu.dx),
            (0x1001, dx)
        );
        assert_eq!(machine.cpu.flags, 0x0242);
        assert!(
            machine.memory.ram() == expected_memory,
            "consume the final allowed byte, but never wrap"
        );
    }
}

#[test]
fn dos_read_waits_without_advancing_the_cpu_or_modifying_memory() {
    let mut machine = machine_for_pending_read(64);
    let original_memory = machine.memory.ram().to_vec();

    // Repeated calls must leave IP just after the INT, without executing MOV.
    for _ in 0..3 {
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::WaitingForInput
        ));
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0x1000, 0x0102)
        );
        assert_eq!(machine.cpu.bx, 0);
        assert_eq!(machine.cpu.ax, 0x3F00, "no result until the read completes");
        assert_eq!(machine.cpu.flags, 0x0243);
        assert!(machine.memory.ram() == original_memory);
        assert!(machine.dos.as_ref().unwrap().has_pending_input());
        assert!(!machine.bios.as_ref().unwrap().pending_keyboard_read());
    }
}

#[test]
fn bios_read_key_waits_without_dos_and_completes_before_the_next_instruction() {
    let mut machine = machine_for_pending_read(0);
    machine.load_mode = LoadMode::Boot;
    machine.dos = None;
    machine.memory.ram_mut()[0x10101] = 0x16; // INT 16h; MOV BX,BEEFh.
    machine.cpu.ax = 0; // AH=00h: read a key.
    machine.cpu.bx = 0x1234;
    // Keep synthetic INT 09h out of this service-completion test.
    machine.cpu.flags = 0x0043;
    let original_memory = machine.memory.ram().to_vec();

    for _ in 0..3 {
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::WaitingForInput
        ));
        assert!(machine.bios.as_ref().unwrap().pending_keyboard_read());
        assert!(machine.dos.is_none());
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0x1000, 0x0102)
        );
        assert_eq!((machine.cpu.ax, machine.cpu.bx), (0, 0x1234));
        assert_eq!(machine.cpu.flags, 0x0043);
        assert!(machine.memory.ram() == original_memory);
    }

    // A key without ASCII must still complete a BIOS read and return its scan code.
    machine.enqueue_bios_keystroke(BiosKeyStroke {
        ascii: None,
        scan_code: 0x3B,
    });
    machine.enqueue_bios_keystroke(ascii_key(b'q'));
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert!(!machine.bios.as_ref().unwrap().pending_keyboard_read());
    assert!(machine.dos.is_none());
    assert_eq!(machine.cpu.ax, 0x3B00);
    assert_eq!(machine.cpu.flags, 0x0043);
    assert_eq!(
        (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
        (0x1000, 0x0102)
    );
    assert_eq!(machine.cpu.bx, 0x1234, "the following MOV must wait");
    assert!(
        machine.memory.ram() == original_memory,
        "BIOS reads do not echo"
    );
    assert_eq!(machine.bios_keyboard.pop().unwrap().ascii, Some(b'q'));
    assert!(machine.bios_keyboard.peek().is_none());

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert_eq!((machine.cpu.ip, machine.cpu.bx), (0x0105, 0xBEEF));
}

#[test]
fn dos_read_char_with_echo_completes_before_the_next_instruction() {
    let mut machine = machine_for_pending_read(0);
    machine.cpu.ax = 0x0100; // INT 21h, AH=01h: read one character with echo.
    machine.cpu.bx = 0x1234;
    // Keep synthetic INT 09h out of this service-completion test.
    machine.cpu.flags = 0x0043;
    let mut expected_memory = machine.memory.ram().to_vec();

    for _ in 0..3 {
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::WaitingForInput
        ));
        assert!(machine.dos.as_ref().unwrap().has_pending_input());
        assert!(!machine.bios.as_ref().unwrap().pending_keyboard_read());
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0x1000, 0x0102)
        );
        assert_eq!((machine.cpu.ax, machine.cpu.bx), (0x0100, 0x1234));
        assert_eq!(machine.cpu.flags, 0x0043);
        assert!(machine.memory.ram() == expected_memory);
    }

    machine.enqueue_bios_keystroke(ascii_key(b'k'));
    machine.enqueue_bios_keystroke(ascii_key(b'z'));
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert!(!machine.dos.as_ref().unwrap().has_pending_input());
    assert!(!machine.bios.as_ref().unwrap().pending_keyboard_read());
    assert_eq!(machine.cpu.ax as u8, b'k');
    assert_eq!(machine.cpu.flags, 0x0043);
    assert_eq!(
        (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
        (0x1000, 0x0102)
    );
    assert_eq!(machine.cpu.bx, 0x1234, "the following MOV must wait");
    expected_memory[0xB8000] = b'k';
    assert!(
        machine.memory.ram() == expected_memory,
        "echo exactly one character"
    );
    assert_eq!(machine.bios_keyboard.pop().unwrap().ascii, Some(b'z'));
    assert!(machine.bios_keyboard.peek().is_none());

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert_eq!((machine.cpu.ip, machine.cpu.bx), (0x0105, 0xBEEF));
    assert!(machine.memory.ram() == expected_memory, "do not echo again");
}

#[test]
fn zero_length_dos_read_completes_without_waiting() {
    let mut machine = machine_for_pending_read(0);
    let original_memory = machine.memory.ram().to_vec();

    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert!(!machine.dos.as_ref().unwrap().has_pending_input());
    assert_eq!(machine.cpu.ax, 0);
    assert_eq!(machine.cpu.flags, 0x0242, "only carry should be cleared");
    assert!(machine.memory.ram() == original_memory);
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
    assert_eq!(machine.cpu.bx, 0xBEEF, "execution resumes after the INT");
    assert_eq!(machine.cpu.ip, 0x0105);
}

#[test]
fn dos_read_submits_one_line_and_preserves_following_keystrokes() {
    for suffix in [b"".as_slice(), b"x", b"x\r"] {
        let mut machine = machine_for_pending_read(64);
        let original_memory = machine.memory.ram().to_vec();
        machine.step().unwrap(); // INT 21h starts the read.

        // Echo across frames, but do not write the guest read buffer before Enter.
        machine.enqueue_bios_keystroke(ascii_key(b'h'));
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::WaitingForInput
        ));
        let mut expected_memory = original_memory;
        expected_memory[0xB8000] = b'h';
        assert!(machine.memory.ram() == expected_memory);
        assert_eq!(machine.cpu.ax, 0x3F00);
        assert_eq!(machine.cpu.flags, 0x0243);

        for byte in b"i\r".iter().chain(suffix.iter()) {
            machine.enqueue_bios_keystroke(ascii_key(*byte));
        }
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert!(!machine.dos.as_ref().unwrap().has_pending_input());
        assert_eq!(machine.cpu.ax, 4);
        assert_eq!(machine.cpu.flags, 0x0242, "clear only carry on success");
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0x1000, 0x0102)
        );
        assert_eq!(machine.cpu.bx, 0, "do not execute the following MOV yet");

        expected_memory[0xB8002] = b'i';
        expected_memory[0x21234..0x21238].copy_from_slice(b"hi\r\n");
        assert!(
            machine.memory.ram() == expected_memory,
            "only echo cells and the returned bytes at DS:DX should change"
        );
        assert_eq!(
            std::iter::from_fn(|| machine.bios_keyboard.pop())
                .map(|key| key.ascii.unwrap())
                .collect::<Vec<_>>(),
            suffix,
            "stop consuming keystrokes at the first Enter"
        );
        assert!(machine.dos.as_ref().unwrap().console_read_buffer.is_empty());
    }
}

#[test]
fn dos_small_reads_preserve_the_submitted_line_until_fully_consumed() {
    // Exercise splits before CR, between CR/LF, and no split at all.
    for max_bytes in [1, 2, 3, 4, 5, 64] {
        let mut machine = machine_for_pending_read(max_bytes);
        for byte in b"abc\rnext\r" {
            machine.enqueue_bios_keystroke(ascii_key(*byte));
        }
        let line = b"abc\r\n";
        let mut consumed = 0;
        while consumed < line.len() {
            // Issue another hosted DOS read without adding any new keystrokes.
            machine.cpu.ax = 0x3F00;
            machine.cpu.flags = 0x0243;
            machine.cpu.dx = 0x1234 + consumed as u16;
            machine
                .dos
                .as_mut()
                .unwrap()
                .read_service(&mut machine.cpu, machine.memory.ram_mut())
                .unwrap();
            assert!(matches!(
                machine.step().unwrap(),
                MachineStepResult::Continue
            ));
            let count = usize::from(max_bytes).min(line.len() - consumed);
            assert_eq!(usize::from(machine.cpu.ax), count);
            assert_eq!(machine.cpu.flags, 0x0242);
            assert!(!machine.dos.as_ref().unwrap().has_pending_input());
            consumed += count;
            assert_eq!(
                &machine.memory.ram()[0x21234..0x21234 + consumed],
                &line[..consumed]
            );
            assert_eq!(
                machine.memory.ram()[0x21234 + consumed],
                0xCC,
                "do not overwrite past this read"
            );
            assert_eq!(
                machine
                    .dos
                    .as_ref()
                    .unwrap()
                    .console_read_buffer
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
                &line[consumed..]
            );
            assert_eq!(
                machine.bios_keyboard.peek().and_then(|key| key.ascii),
                Some(b'n'),
                "leave the next line queued while consuming submitted leftovers"
            );
        }

        // Reading the entire next line below verifies that every queued byte,
        // not just the first key observed by peek(), survived the small reads.
        machine.cpu.cx = 64;
        machine.cpu.dx = 0x1240;
        machine
            .dos
            .as_mut()
            .unwrap()
            .read_service(&mut machine.cpu, machine.memory.ram_mut())
            .unwrap();
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert_eq!(machine.cpu.ax, 6);
        assert_eq!(&machine.memory.ram()[0x21240..0x21246], b"next\r\n");
        assert!(machine.bios_keyboard.peek().is_none());
        assert!(machine.dos.as_ref().unwrap().console_read_buffer.is_empty());
    }
}

#[test]
fn dos_backspace_on_empty_input_preserves_the_prompt() {
    let mut machine = machine_for_pending_read(64);
    for byte in b"> " {
        machine
            .cga_video
            .write_char(machine.memory.ram_mut(), *byte)
            .unwrap();
    }
    let original_memory = machine.memory.ram().to_vec();
    machine.step().unwrap();
    for _ in 0..3 {
        machine.enqueue_bios_keystroke(ascii_key(0x08));
    }
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::WaitingForInput
    ));
    assert!(
        machine.memory.ram() == original_memory,
        "do not erase the prompt"
    );

    // Also verify that empty Backspace did not move the cursor.
    machine.enqueue_bios_keystroke(ascii_key(b'x'));
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::WaitingForInput
    ));
    assert_eq!(
        &machine.memory.ram()[0xB8000..0xB8006],
        &[b'>', 7, b' ', 7, b'x', 7]
    );
}

#[test]
fn dos_backspace_edits_input_and_enter_echoes_a_newline() {
    // Column 76 makes "helo" wrap, so Backspace must return to the previous row.
    for start_column in [0, 76] {
        let mut machine = machine_for_pending_read(64);
        for _ in 0..start_column {
            machine
                .cga_video
                .write_char(machine.memory.ram_mut(), b'>')
                .unwrap();
        }
        machine.step().unwrap();
        for byte in b"helo\x08" {
            machine.enqueue_bios_keystroke(ascii_key(*byte));
        }
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::WaitingForInput
        ));
        assert_eq!(
            machine.memory.ram()[0xB8000 + 2 * (start_column + 3)],
            b' ',
            "erase the deleted character"
        );
        assert_eq!(
            machine.memory.ram()[0x21234],
            0xCC,
            "do not submit before Enter"
        );

        for byte in b"lo\r" {
            machine.enqueue_bios_keystroke(ascii_key(*byte));
        }
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert_eq!(machine.cpu.ax, 7);
        assert_eq!(machine.cpu.flags, 0x0242);
        assert_eq!(&machine.memory.ram()[0x21234..0x2123B], b"hello\r\n");
        assert_eq!(machine.memory.ram()[0x2123B], 0xCC);
        assert!(!machine.dos.as_ref().unwrap().has_pending_input());
        for (index, byte) in b"hello".iter().enumerate() {
            let address = 0xB8000 + 2 * (start_column + index);
            assert_eq!(&machine.memory.ram()[address..address + 2], &[*byte, 7]);
        }

        // Output after Enter must begin at column zero on the next row.
        machine
            .cga_video
            .write_char(machine.memory.ram_mut(), b'X')
            .unwrap();
        let next_row = (start_column + 5) / 80 + 1;
        assert_eq!(machine.memory.ram()[0xB8000 + 160 * next_row], b'X');
    }
}
