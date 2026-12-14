use super::{
    BiosKeyboard, CgaVideo, Cpu, CpuModel, Dma, Fdc, KeyboardInputMode, LoadMode, Machine,
    MachineStepResult, PcKeyboard, Pic, Pit, Ppi,
};
use crate::machine::tests::memory_with_fill;
use crate::registers::SegmentReg;

// Real-mode integration tests: Cpu::step reports #GP and Machine routes it to
// the guest's vector 13. The frame is FLAGS, CS, IP with no error-code word.
// Intel 80286/80287 PRM (1987), PDF page 107 (printed 5-7), section 5.2:
// exception 13 saves the first instruction byte's CS:IP, with no error code.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=107
// All addresses stay below 1 MiB. Execution is bounded to explicit steps.

const PREFIXED_CASES: &[(&[u8], u16)] = &[
    (&[0x26, 0x3E, 0xB0, 0x42], 0xFFFE), // Fault in the prefix loop.
    (&[0x26, 0x3E, 0xB0, 0x42], 0xFFFD), // Fault fetching the immediate.
    (&[0x26, 0x3E, 0xB8, 0x34, 0x12], 0xFFFC), // Fault fetching the high byte.
];

fn setup(start_ip: u16, instruction: &[u8], flags: u16) -> Machine {
    let mut machine = Machine {
        model: super::MachineModel::IbmAt,
        at_keyboard_controller: None,
        vga_video: None,
        rtc_cmos: None,
        bios: None,
        bios_keyboard: BiosKeyboard::new(),
        cga_video: CgaVideo::new(),
        cpu: Cpu::new(CpuModel::I80286, 0),
        dma: Dma::new(),
        dos: None,
        dosbox_integration: None,
        fdc: Fdc::new(),
        floppy_images: [None, None],
        keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
        load_mode: LoadMode::Rom,
        memory: memory_with_fill(0x50000, 0xCC),
        pc_keyboard: PcKeyboard::new(),
        pic: Pic::new(super::MachineModel::IbmAt),
        pit: Pit::new(),
        pit_cycle_remainder: 0,
        post_code: 0xFF,
        ppi: Ppi::new(),
        synthetic_int09_pending: false,
        xt_cf: None,
        total_elapsed_cycles: 0,
        verbosity: 0,
    };
    let cpu = &mut machine.cpu;
    [cpu.ax, cpu.bx, cpu.cx, cpu.dx, cpu.bp, cpu.si, cpu.di] =
        [0xBE99, 0x2222, 0x1234, 0x4444, 0x5555, 0x6666, 0x7777];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x1000); // Handler can repair the original code.
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = start_ip;
    cpu.sp = 0x0800;
    cpu.flags = flags;

    for (index, &byte) in instruction.iter().enumerate() {
        let offset = start_ip.wrapping_add(index as u16);
        machine.memory.ram_mut()[0x10000 + usize::from(offset)] = byte;
    }
    // Vector 13: 2000h:0200h. Other vectors retain different contents.
    machine.memory.ram_mut()[0x0034..0x0038].copy_from_slice(&[0x00, 0x02, 0x00, 0x20]);
    machine.memory.ram_mut()[0x20200] = 0xCF; // IRET
    machine
}

fn other_registers(machine: &Machine) -> [u16; 11] {
    let cpu = &machine.cpu;
    [
        cpu.ax,
        cpu.bx,
        cpu.cx,
        cpu.dx,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Es),
        cpu.segment_reg(SegmentReg::Ss),
        cpu.msw,
    ]
}

fn step(machine: &mut Machine) {
    assert!(matches!(
        machine
            .step()
            .expect("the fault must be handled inside the guest"),
        MachineStepResult::Continue
    ));
}

#[test]
fn i286_fetch_exception_13_saves_the_first_prefix_ip_in_a_six_byte_frame() {
    for &(instruction, start) in PREFIXED_CASES {
        for flags in [0x0002u16, 0x0203, 0x0102, 0x0FD7] {
            let mut machine = setup(start, instruction, flags);
            let saved = other_registers(&machine);
            let mut expected_memory = machine.memory.ram().to_vec();
            let [ip_low, ip_high] = start.to_le_bytes();
            let [flags_low, flags_high] = flags.to_le_bytes();
            expected_memory[0x307FA..0x30800]
                .copy_from_slice(&[ip_low, ip_high, 0x00, 0x10, flags_low, flags_high]);

            step(&mut machine);

            assert_eq!(
                (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
                (0x2000, 0x0200),
                "enter vector 13, instruction={instruction:02X?}, start={start:04X}"
            );
            assert_eq!(machine.cpu.sp, 0x07FA, "no real-mode error-code word");
            assert_eq!(machine.cpu.flags, flags & !0x0300, "clear only IF and TF");
            assert_eq!(other_registers(&machine), saved);
            assert!(
                machine.memory.ram() == expected_memory,
                "only the frame is written"
            );
        }
    }
}

#[test]
fn i286_exception_13_handler_repairs_code_and_iret_retries_the_first_prefix() {
    for &(instruction, start) in PREFIXED_CASES {
        // TF stays clear so the resumed NOP does not request single stepping.
        for flags in [0x0002u16, 0x0203, 0x0ED7] {
            let mut machine = setup(start, instruction, flags);
            let [low, high] = start.to_le_bytes();
            // MOV byte [ES:start], 90h; IRET. Replacing the first prefix with
            // NOP repairs this instruction without changing the saved frame.
            machine.memory.ram_mut()[0x20200..0x20207]
                .copy_from_slice(&[0x26, 0xC6, 0x06, low, high, 0x90, 0xCF]);
            let saved = other_registers(&machine);
            let mut expected_memory = machine.memory.ram().to_vec();
            let [flags_low, flags_high] = flags.to_le_bytes();
            expected_memory[0x307FA..0x30800]
                .copy_from_slice(&[low, high, 0x00, 0x10, flags_low, flags_high]);

            step(&mut machine); // Fault and automatic delivery by Machine.
            assert_eq!(
                (
                    machine.cpu.segment_reg(SegmentReg::Cs),
                    machine.cpu.ip,
                    machine.cpu.sp
                ),
                (0x2000, 0x0200, 0x07FA)
            );
            assert!(machine.memory.ram() == expected_memory);

            step(&mut machine); // Handler repairs the original code.
            expected_memory[0x10000 + usize::from(start)] = 0x90;
            assert_eq!(machine.cpu.ip, 0x0206);
            assert_eq!(machine.cpu.sp, 0x07FA);
            assert_eq!(machine.cpu.flags, flags & !0x0300);
            assert_eq!(other_registers(&machine), saved);
            assert!(machine.memory.ram() == expected_memory);

            step(&mut machine); // IRET restores the first prefix's CS:IP.
            assert_eq!(
                (
                    machine.cpu.segment_reg(SegmentReg::Cs),
                    machine.cpu.ip,
                    machine.cpu.sp
                ),
                (0x1000, start, 0x0800)
            );
            assert_eq!(machine.cpu.flags, flags);
            assert_eq!(other_registers(&machine), saved);
            assert!(
                machine.memory.ram() == expected_memory,
                "IRET only reads the frame"
            );

            step(&mut machine); // Retry the repaired instruction, now NOP.
            assert_eq!(machine.cpu.ip, start + 1);
            assert_eq!(machine.cpu.sp, 0x0800);
            assert_eq!(machine.cpu.flags, flags);
            assert_eq!(other_registers(&machine), saved);
            assert!(machine.memory.ram() == expected_memory);
        }
    }
}
