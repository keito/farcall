use anyhow::Context;
use core::fmt::Debug;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::cpu::{
    Cpu, CpuError, CpuModel, CpuStepResult, Flag, PortReadDest8, PortReadDest16, SegmentState,
};
use crate::machine::xt_cf::ImageGeometry;
use crate::memory::{
    DeviceId, Memory, MemoryBus, MemoryError, MemoryView, PhysAddr, PhysicalMemory, RealModeAddr,
    read_buffer, validate_buffer, write_buffer,
};
use crate::registers::{Reg8, Reg16, SegmentReg};
use at_keyboard_controller::AtKeyboardController;
use bios::{Bios, BiosError};
use bios_keyboard::{BiosKeyStroke, BiosKeyboard};
use cga_video::CgaVideo;
use disk::FloppyDisk;
use dma::Dma;
use dos::{Dos, DosError};
use dosbox_integration::DosBoxIntegration;
use fdc::FdcRequest;
use fdc::{Fdc, FdcDataRequest};
use pc_keyboard::PcKeyboard;
use pic::Pic;
use pit::Pit;
use ppi::Ppi;
use rtc_cmos::RtcCmos;
use xt_cf::XtCf;

#[cfg(feature = "terminal")]
pub(crate) use cga_video::text_terminal::TextScreen;
#[cfg(all(test, feature = "terminal"))]
pub(crate) use cga_video::text_terminal::{TextCell, TextCursor};

#[cfg(feature = "terminal")]
pub(crate) use cga_video::palette_color_to_rgb;
pub(crate) use config::{MachineConfig, MachineModel};
pub use disk::{DiskGeometry, DiskImageConfig, DiskType, HardDiskConfig, parse_disk_geometry};
pub(crate) use pc_keyboard::ScanCode;
pub(crate) use vga_video::VgaVideo;

mod at_keyboard_controller;
mod bios;
pub mod bios_keyboard;
mod cga_video;
mod config;
mod disk;
mod dma;
mod dos;
mod dosbox_integration;
mod fdc;
mod pc_keyboard;
mod pic;
mod pit;
mod ppi;
mod ps2_mouse;
mod rtc_cmos;
#[cfg(test)]
mod tests;
mod vga_video;
mod xt_cf;

// Owns everything
pub struct Machine {
    at_keyboard_controller: Option<AtKeyboardController>,
    bios: Option<Bios>,
    bios_keyboard: BiosKeyboard,
    cga_video: CgaVideo,
    cpu: Cpu,
    dma: Dma,
    dos: Option<Dos>,
    dosbox_integration: Option<DosBoxIntegration>,
    fdc: Fdc,
    floppy_images: [Option<FloppyDisk>; 2],
    keyboard_input_mode: KeyboardInputMode,
    load_mode: LoadMode,
    memory: PhysicalMemory,
    model: MachineModel,
    pc_keyboard: PcKeyboard,
    pic: Pic,
    pit: Pit,
    /// Fraction of a PIT tick remaining after a step
    pit_cycle_remainder: u64,
    post_code: u8,
    ppi: Ppi,
    rtc_cmos: Option<RtcCmos>,
    /// Used to directly raise INT 09h when emulating a BIOS
    synthetic_int09_pending: bool,
    xt_cf: Option<XtCf>,
    total_elapsed_cycles: u64,
    verbosity: u8,
    vga_video: Option<VgaVideo>,
}

#[derive(Error, Debug)]
pub enum MachineError {
    #[error(transparent)]
    Bios(#[from] BiosError),
    #[error("Boot Sector error: {0}")]
    BootSectorError(String),
    #[error("ROM error: {0}")]
    RomError(String),
    #[error("CPU Error: {0}")]
    CpuError(#[from] CpuError),
    #[error("Disk error: {0}")]
    DiskError(String),
    #[error(transparent)]
    Dos(#[from] DosError),
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),
    #[error("Not enough memory; offset {0} exceeds {1} bytes")]
    NotEnoughMemory(usize, usize),
    #[error("Memory Error: {0}")]
    MemoryError(#[from] MemoryError),
    #[error("PIC error: {0}")]
    PicError(String),
}

enum InterruptResult {
    ResumeExecution,
    WaitingForInput,
    Exit(u8),
}

pub enum MachineStepResult {
    Continue,
    WaitingForInput,
    Exit(u8),
}

enum BytePhase {
    Low,
    High,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum KeyboardInputMode {
    BiosKeystrokes,
    PcHardware,
}

#[derive(PartialEq, Eq)]
enum FloppyOperation {
    Read,
    Write,
}

const APPROXIMATE_CYCLES_PER_STEP: u32 = 4;
const PC_CPU_HZ: u64 = 4_772_727;
const AT_CPU_HZ: u64 = 16_000_000;

impl Machine {
    pub fn new(config: MachineConfig, boot_mode: BootMode, verbosity: u8) -> anyhow::Result<Self> {
        let cpu_model = match config.model {
            MachineModel::IbmPc => CpuModel::I8088,
            MachineModel::IbmAt => CpuModel::I80286,
        };

        // Physical memory size
        let memory_size = match config.model {
            MachineModel::IbmPc => 0x100_000,   // 1 MiB
            MachineModel::IbmAt => 0x1_000_000, // 16 MiB
        };

        let load_mode = if boot_mode.is_rom() {
            LoadMode::Rom
        } else if boot_mode.is_com() {
            LoadMode::Com
        } else {
            LoadMode::Boot
        };

        let mut machine = Machine {
            at_keyboard_controller: (config.model == MachineModel::IbmAt)
                .then(AtKeyboardController::new),
            bios: (!boot_mode.is_rom()).then(|| Bios::new(config.model)),
            bios_keyboard: BiosKeyboard::new(),
            cga_video: CgaVideo::new(),
            cpu: Cpu::new(cpu_model, verbosity),
            dma: Dma::new(),
            dos: boot_mode.is_com().then(Dos::new),
            dosbox_integration: (config.model == MachineModel::IbmAt).then(DosBoxIntegration::new),
            fdc: Fdc::new(),
            floppy_images: [None, None],
            keyboard_input_mode: if boot_mode.is_rom() {
                KeyboardInputMode::PcHardware
            } else {
                KeyboardInputMode::BiosKeystrokes
            },
            load_mode,
            memory: PhysicalMemory::new(memory_size),
            model: config.model,
            pc_keyboard: PcKeyboard::new(),
            pic: Pic::new(config.model),
            pit: Pit::new(),
            pit_cycle_remainder: 0,
            post_code: 0xFF,
            ppi: Ppi::new(),
            rtc_cmos: (config.model == MachineModel::IbmAt).then(RtcCmos::new),
            synthetic_int09_pending: false,
            total_elapsed_cycles: 0,
            verbosity,
            vga_video: (config.model == MachineModel::IbmAt).then(VgaVideo::new),
            xt_cf: None,
        };

        if let Some(rtc_cmos) = machine.rtc_cmos.as_mut() {
            // Exclude the first MiB and the 64 KiB BIOS ROM mirror
            let extended_memory_kib = memory_size / 1024 - 1024 - 64;
            rtc_cmos.initialize(extended_memory_kib as u16);
        }

        if let Some(bios) = machine.bios.as_mut() {
            // Disable A20 when AT keyboard controller is present
            if let Some(keyb_con) = machine.at_keyboard_controller.as_mut() {
                keyb_con.write(0x64, 0xD1);
                keyb_con.write(0x60, 0xCD);
            }
            bios.initialize(machine.memory.ram_mut(), &mut machine.cga_video)?;
        }

        if machine.load_mode == LoadMode::Rom && machine.vga_video.is_some() {
            machine.memory.add_device(DeviceId::Vga, 0xA0000..0xC0000);
        }

        match boot_mode {
            BootMode::Com { program } => {
                let data = fs::read(program).context("Failed to read COM file")?;
                machine.load_com(&data)?;
            }
            BootMode::Floppy { drive_a, drive_b } => {
                let data = fs::read(drive_a.path).context("Failed to read Floppy A image")?;
                machine.load_boot_sector(&data)?;
                machine.load_floppy_image(0, data, drive_a.disk_type, drive_a.write_protected);

                if let Some(drive_b) = drive_b {
                    let data = fs::read(drive_b.path).context("Failed to read Floppy B image")?;
                    machine.load_floppy_image(1, data, drive_b.disk_type, drive_b.write_protected);
                }
            }
            BootMode::Rom {
                drive_a,
                drive_b,
                hdds,
                rom,
                rom_fixed_disk,
                rom_vga,
            } => {
                // Initialize CMOS with floppy settings
                if let Some(rtc_cmos) = machine.rtc_cmos.as_mut() {
                    // Set installed floppy drive types
                    let drive_a_type_code = drive_a
                        .as_ref()
                        .map(|d| d.disk_type.cmos_drive_type_code())
                        .unwrap_or(0);
                    let drive_b_type_code = drive_b
                        .as_ref()
                        .map(|d| d.disk_type.cmos_drive_type_code())
                        .unwrap_or(0);
                    let floppy_types = (drive_a_type_code << 4) | drive_b_type_code;
                    rtc_cmos.set_register(0x10, floppy_types);
                    let floppy_equipment = match (drive_a.is_some(), drive_b.is_some()) {
                        (false, false) => 0x00,
                        (true, true) => 0x41,
                        _ => 0x01,
                    };
                    // PS/2 mouse present + floppies present
                    rtc_cmos.set_register(0x14, 0x04 | floppy_equipment);
                    // (VirtualBox BIOS) Set first boot device to floppy A or HDD
                    let boot_device = if drive_a.is_some() { 0x01 } else { 0x02 };
                    rtc_cmos.set_register(0x3D, boot_device);
                }

                if let Some(drive_a) = drive_a {
                    let data = fs::read(drive_a.path).context("Failed to read Floppy A image")?;
                    machine.load_floppy_image(0, data, drive_a.disk_type, drive_a.write_protected);
                }

                if let Some(drive_b) = drive_b {
                    let data = fs::read(drive_b.path).context("Failed to read Floppy B image")?;
                    machine.load_floppy_image(1, data, drive_b.disk_type, drive_b.write_protected);
                }

                machine
                    .load_rom(&rom, config.model)
                    .context("Failed to load ROM")?;

                if let Some(rom_fixed_disk) = rom_fixed_disk {
                    machine
                        .load_option_rom(&rom_fixed_disk, PhysAddr::from_20bit(0xC8000))
                        .context("Failed to load fixed disk option ROM")?;

                    // Load hard disk images
                    let [first, second] = hdds.map(|slot| {
                        slot.map(|config| {
                            let image = OpenOptions::new()
                                .read(true)
                                .write(true)
                                .open(&config.path)
                                .context("Failed to open hard disk image")?;
                            Ok::<ImageGeometry, anyhow::Error>(ImageGeometry {
                                image,
                                geometry: config.geometry,
                            })
                        })
                        .transpose()
                    });
                    machine.xt_cf = Some(XtCf::new([first?, second?])?);
                }

                if let Some(rom_vga) = rom_vga {
                    machine
                        .load_option_rom(&rom_vga, PhysAddr::from_20bit(0xC0000))
                        .context("Failed to load VGA option ROM")?;
                }

                // Reset CPU
                if config.model == MachineModel::IbmPc {
                    machine.cpu.cs = SegmentState::from_real_mode_value(0xFFFF);
                    machine.cpu.ip = 0x0000;
                } else {
                    machine.cpu.reset();
                }
            }
        }

        if machine.keyboard_input_mode == KeyboardInputMode::BiosKeystrokes {
            // Create a stub IRET entry in the Interrupt Vector Table for INT 09h
            // so that applications have a default handler to hook into.
            // TODO: Do this properly
            let iret_addr = RealModeAddr::new(0xF000, 0x0100).to_physical_20bit();
            let mut bus = MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut());
            bus.write_byte(iret_addr, 0xCF)?; // IRET
            // Put that memory address into IVT
            let buffer = validate_buffer(&mut bus, PhysAddr::from_20bit(9 * 4), 4)?;
            write_buffer(buffer, &[0x00, 0x01, 0x00, 0xF0])?; // Segment:Offset = F000:0100
        }

        Ok(machine)
    }

    pub(crate) fn cpu_hz(&self) -> u64 {
        match self.model {
            MachineModel::IbmPc => PC_CPU_HZ,
            MachineModel::IbmAt => AT_CPU_HZ,
        }
    }

    pub(crate) fn video_dimensions(&self) -> (usize, usize) {
        if self.load_mode == LoadMode::Rom
            && let Some(vga_video) = &self.vga_video
        {
            vga_video.dimensions()
        } else {
            self.cga_video.dimensions()
        }
    }

    pub(crate) fn render_video(&self, frame: &mut [u8]) {
        if self.load_mode == LoadMode::Rom
            && let Some(vga_video) = &self.vga_video
        {
            vga_video.render(frame);
        } else {
            self.cga_video.render(self.memory.ram(), frame);
        }
    }

    #[cfg(feature = "terminal")]
    pub(crate) fn render_text_screen(&self) -> Option<TextScreen> {
        self.cga_video.render_text_screen(self.memory.ram())
    }

    /// Used for COM and Boot modes
    pub fn enqueue_bios_keystroke(&mut self, key: BiosKeyStroke) {
        self.bios_keyboard.enqueue(key);
        self.synthetic_int09_pending = true;
    }

    /// Used for ROM mode
    pub fn enqueue_pc_keyboard_event(&mut self, scan_code: ScanCode, pressed: bool) {
        self.pc_keyboard.enqueue(scan_code, pressed);
    }

    pub fn move_mouse_by(&mut self, dx: i16, dy: i16) {
        if let Some(controller) = &mut self.at_keyboard_controller {
            controller.move_mouse_by(dx, dy);
        }
    }

    pub fn set_mouse_position(&mut self, x: u16, y: u16) {
        if let Some(device) = &mut self.dosbox_integration {
            if device.set_mouse_position(x, y)
                && let Some(controller) = &mut self.at_keyboard_controller
            {
                controller.request_mouse_report();
            }
        }
    }

    pub fn absolute_mouse_enabled(&self) -> bool {
        self.dosbox_integration
            .as_ref()
            .is_some_and(|d| d.mouse_notify_enabled())
    }

    pub fn set_mouse_buttons(&mut self, left: bool, right: bool, middle: bool) {
        if let Some(controller) = &mut self.at_keyboard_controller {
            controller.set_mouse_buttons(left, right, middle);
        }
    }

    fn handle_guest_interrupt(
        &mut self,
        interrupt: u8,
        restart_ip: u16,
    ) -> Result<InterruptResult, MachineError> {
        let a20_enabled = self.a20_enabled();
        let mut memory = MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
        self.cpu
            .enter_interrupt(&mut memory, interrupt, restart_ip, true)?;
        Ok(InterruptResult::ResumeExecution)
    }

    fn handle_interrupt(
        &mut self,
        interrupt: u8,
        restart_ip: u16,
    ) -> Result<InterruptResult, MachineError> {
        // With a BIOS loaded, send all interrupts to the guest BIOS
        if self.load_mode == LoadMode::Rom {
            return self.handle_guest_interrupt(interrupt, restart_ip);
        }
        match interrupt {
            0x10..=0x17 | 0x1A => {
                // BIOS services - in COM/Boot mode, send to our emulated BIOS
                if let Some(bios) = self.bios.as_mut() {
                    Ok(bios.handle_bios_service(
                        interrupt,
                        &mut self.cpu,
                        self.memory.ram_mut(),
                        &mut self.bios_keyboard,
                        &self.floppy_images,
                        &mut self.cga_video,
                        self.verbosity,
                    )?)
                } else {
                    unreachable!("This should be ROM mode, which is handled above");
                }
            }
            0x20 | 0x21 | 0x28 | 0x29 => {
                // DOS services - in COM mode, send to our emulated DOS
                if let Some(dos) = self.dos.as_mut() {
                    Ok(dos.handle_interrupt(
                        interrupt,
                        &mut self.cpu,
                        self.memory.ram_mut(),
                        &mut self.bios_keyboard,
                        &mut self.cga_video,
                    )?)
                } else {
                    self.handle_guest_interrupt(interrupt, restart_ip)
                }
            }
            // By default, send interrupts to the guest
            _ => self.handle_guest_interrupt(interrupt, restart_ip),
        }
    }

    fn advance_devices(&mut self, cpu_cycles: u32) {
        let cpu_hz = self.cpu_hz();
        let threshold = 4 * cpu_hz;
        self.pit_cycle_remainder += u64::from(cpu_cycles) * PC_CPU_HZ;
        let pit_ticks = self.pit_cycle_remainder / threshold;
        self.pit_cycle_remainder %= threshold;

        for _ in 0..pit_ticks {
            self.pit.advance(1);
            self.pic.set_irq_line(0, self.pit.output0());
        }

        if let Some(controller) = &mut self.at_keyboard_controller {
            controller.advance(cpu_cycles, cpu_hz);
            self.sync_keyboard_irqs();
        }

        self.total_elapsed_cycles += u64::from(cpu_cycles);
    }

    fn a20_enabled(&self) -> bool {
        self.at_keyboard_controller
            .as_ref()
            .map(|keyb| keyb.a20_enabled())
            .unwrap_or(true)
    }

    fn sync_keyboard_irqs(&mut self) {
        if let Some(at_keyb_con) = &self.at_keyboard_controller {
            self.pic.set_irq_line(1, at_keyb_con.irq_output());
            self.pic
                .set_irq_line(12, at_keyb_con.auxiliary_irq_output());
        } else {
            self.pic.set_irq_line(1, self.ppi.irq_output());
        };
    }

    pub fn step(&mut self) -> Result<MachineStepResult, MachineError> {
        match self.step_inner() {
            // Reset the CPU on triple fault / CPU shutdown
            Err(MachineError::CpuError(CpuError::Shutdown)) => {
                self.cpu.reset();
                Ok(MachineStepResult::Continue)
            }
            result => result,
        }
    }

    fn step_inner(&mut self) -> Result<MachineStepResult, MachineError> {
        if let Some(bios) = self.bios.as_mut()
            && bios.pending_keyboard_read()
        {
            return Ok(bios.handle_pending_keyboard_read(&mut self.cpu, &mut self.bios_keyboard)?);
        }

        if let Some(dos) = self.dos.as_mut()
            && dos.has_pending_input()
        {
            return Ok(dos.handle_pending_input(
                &mut self.cpu,
                self.memory.ram_mut(),
                &mut self.bios_keyboard,
                &mut self.cga_video,
            )?);
        }

        // Advance non-CPU devices
        self.advance_devices(APPROXIMATE_CYCLES_PER_STEP);

        if self.keyboard_input_mode == KeyboardInputMode::PcHardware {
            let controller_ready = match self.at_keyboard_controller.as_ref() {
                Some(controller) => controller.can_receive_scan_code(),
                None => self.ppi.can_receive_scan_code(),
            };
            let scan_code = self.pc_keyboard.peek();

            // Very roughly models transfer speed for the keyboard
            if !controller_ready {
                // Controller is not ready; reset any transfer countdown in progress
                self.pc_keyboard.reset_transfer_countdown();
            } else {
                // Controller is ready; could accept a transfer.
                // Do we already have a transfer to go?
                if let Some(scan_code) = scan_code {
                    // Advance the countdown
                    self.pc_keyboard.advance_countdown();

                    // Is the transfer ready?
                    if self.pc_keyboard.is_transfer_ready() {
                        let accepted = match self.at_keyboard_controller.as_mut() {
                            Some(controller) => controller.try_receive_scan_code(scan_code),
                            None => self.ppi.try_receive_scan_code(scan_code),
                        };
                        if accepted {
                            self.pc_keyboard.pop_front();
                            self.pc_keyboard.reset_transfer_countdown();
                        }
                        // Synchronize PIC with controller
                        self.sync_keyboard_irqs();
                    }
                } else {
                    // There is no transfer to go, so reset the transfer countdown
                    self.pc_keyboard.reset_transfer_countdown();
                }
            }
        }

        // Check PIC for pending interrupts
        if self.cpu.flag(Flag::InterruptEnable) && self.pic.interrupt_pending() {
            // Allows STI to defer interrupt delivery until after the instruction
            // following it, like a RET.
            if !self.cpu.defer_interrupt_delivery {
                let vector = self.pic.acknowledge()?;
                let a20_enabled = self.a20_enabled();
                let mut memory =
                    MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
                self.cpu
                    .enter_interrupt(&mut memory, vector, self.cpu.ip, false)?;
            }
        }

        // Deliver keyboard IRQ if emulating BIOS keystrokes
        if self.keyboard_input_mode == KeyboardInputMode::BiosKeystrokes
            && self.synthetic_int09_pending
            && self.cpu.flag(Flag::InterruptEnable)
            && !self.cpu.defer_interrupt_delivery
        {
            self.synthetic_int09_pending = false;
            let a20_enabled = self.a20_enabled();
            let mut memory =
                MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
            self.cpu
                .enter_interrupt(&mut memory, 0x09, self.cpu.ip, false)?;
        }

        let a20_enabled = self.a20_enabled();
        let mut memory = MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
        let result = self.cpu.step(&mut memory)?;
        let outcome = match result {
            CpuStepResult::Continue => Ok(MachineStepResult::Continue),
            CpuStepResult::Fault { fault, restart_ip } => {
                let a20_enabled = self.a20_enabled();
                let mut memory =
                    MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
                self.cpu.enter_fault(&mut memory, fault, restart_ip)?;
                Ok(MachineStepResult::Continue)
            }
            CpuStepResult::Interrupt { vector, restart_ip } => {
                if self.verbosity > 0 {
                    eprintln!("\x1b[1;91mInterrupt {vector:X}h\x1b[0m");
                }
                let interrupt_result = self.handle_interrupt(vector, restart_ip)?;
                match interrupt_result {
                    InterruptResult::ResumeExecution => Ok(MachineStepResult::Continue),
                    InterruptResult::WaitingForInput => Ok(MachineStepResult::WaitingForInput),
                    InterruptResult::Exit(code) => Ok(MachineStepResult::Exit(code)),
                }
            }
            CpuStepResult::PortRead8 { port, dest } => {
                let value = self.read_port8(port)?;
                match dest {
                    PortReadDest8::Al => self.cpu.set_reg(Reg8::Al, value),
                    PortReadDest8::Memory(addr) => {
                        let a20_enabled = self.a20_enabled();
                        let mut memory =
                            MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
                        memory.write_byte(addr, value)?
                    }
                }
                Ok(MachineStepResult::Continue)
            }
            CpuStepResult::PortRead16 { port, dest } => {
                let value = self.read_port16(port)?;
                match dest {
                    PortReadDest16::Ax => self.cpu.set_reg(Reg16::Ax, value),
                    PortReadDest16::Memory(addr) => {
                        let a20_enabled = self.a20_enabled();
                        let mut memory =
                            MemoryView::new(&mut self.memory, a20_enabled, self.vga_video.as_mut());
                        let buffer = validate_buffer(&mut memory, addr, 2)?;
                        write_buffer(buffer, &value.to_le_bytes())?;
                    }
                }
                Ok(MachineStepResult::Continue)
            }
            CpuStepResult::PortWrite8 { port, value } => {
                self.write_port8(port, value)?;
                Ok(MachineStepResult::Continue)
            }
            CpuStepResult::PortWrite16 { port, value } => {
                self.write_port16(port, value)?;
                Ok(MachineStepResult::Continue)
            }
        };
        self.cpu.trace();
        outcome
    }

    fn read_port8(&mut self, port: u16) -> Result<u8, MachineError> {
        match port {
            0x20 | 0x21 | 0xA0 | 0xA1 => Ok(self.pic.read(port)),
            0x28..=0x2A if let Some(device) = &mut self.dosbox_integration => {
                Ok(device.read8(port))
            }
            0x40..=0x43 => Ok(self.pit.read(port)),
            0x3B0..=0x3BB | 0x3C0..=0x3DF if let Some(vga_video) = &mut self.vga_video => {
                Ok(vga_video.read(port))
            }
            0x3DA => Ok(self.cga_video.read_status()),
            0x3F2 | 0x3F4 | 0x3F5 => {
                let result = self.fdc.read(port);
                // Synchronize the PIC
                self.pic.set_irq_line(6, self.fdc.irq_output());
                Ok(result)
            }
            0x60 | 0x64 if let Some(keyb_con) = &mut self.at_keyboard_controller => {
                let value = keyb_con.read(port);
                if port == 0x60 {
                    // Deassert IRQ after each byte is read
                    self.pic.set_irq_line(1, false);
                    self.pic.set_irq_line(12, false);
                }
                self.sync_keyboard_irqs();
                Ok(value)
            }
            0x60..=0x63 => {
                let mut value = self.ppi.read(port);
                // TODO: Emulate DRAM refresh bit more correctly
                if port == 0x61 && self.model == MachineModel::IbmAt {
                    let refresh = ((self.total_elapsed_cycles() / 72) & 1) as u8;
                    value = (value & !0x10) | (refresh << 4);
                }
                Ok(value)
            }
            0x71 if let Some(rtc_cmos) = self.rtc_cmos.as_mut() => Ok(rtc_cmos.read(port)),
            0x80 => Ok(self.post_code),
            0x300 | 0x302 | 0x30E if let Some(xt_cf) = self.xt_cf.as_mut() => Ok(xt_cf.read(port)),
            _ => Ok(0xFF),
        }
    }

    fn read_port16(&mut self, port: u16) -> Result<u16, MachineError> {
        if let Some(device) = &mut self.dosbox_integration
            && matches!(port, 0x28..=0x29)
        {
            return Ok(device.read16(port));
        };
        let low = self.read_port8(port)?;
        let high = self.read_port8(port.wrapping_add(1))?;
        Ok(u16::from_le_bytes([low, high]))
    }

    fn write_port8(&mut self, port: u16, value: u8) -> Result<(), MachineError> {
        match port {
            0x04 | 0x05 | 0x81 | 0x0A | 0x0B | 0x0C | 0x0D => {
                self.dma.write(port, value);
            }
            0x20 | 0x21 | 0xA0 | 0xA1 => {
                self.pic.write(port, value);
            }
            0x28..=0x2A if let Some(device) = &mut self.dosbox_integration => {
                device.write8(port, value)
            }
            0x40..=0x43 => {
                self.pit.write(port, value);
                // Synchronize PIC's IRQ lines with the PIT's output
                self.pic.set_irq_line(0, self.pit.output0());
            }
            0x60 | 0x64 if let Some(keyb_con) = &mut self.at_keyboard_controller => {
                keyb_con.write(port, value);
                if keyb_con.take_reset_request() {
                    self.cpu.reset();
                }
                self.sync_keyboard_irqs();
            }
            0x60..=0x63 => {
                self.ppi.write(port, value);
                self.sync_keyboard_irqs();
            }
            0x70 | 0x71 if let Some(rtc_cmos) = &mut self.rtc_cmos => {
                rtc_cmos.write(port, value);
            }
            0x80 => self.post_code = value,
            0x300 | 0x302 | 0x304 | 0x306 | 0x308 | 0x30A | 0x30C | 0x30E => {
                if let Some(xt_cf) = &mut self.xt_cf {
                    if self.verbosity > 0 {
                        eprintln!("XT-CF OUT port={port:04X} value={value:02X}");
                    }
                    xt_cf.write(port, value);
                }
            }
            0x3B0..=0x3BB | 0x3C0..=0x3DF if let Some(vga_video) = &mut self.vga_video => {
                vga_video.write(port, value)
            }
            0x3D4 | 0x3D5 | 0x3D8 | 0x3D9 => {
                self.cga_video.write(port, value);
            }
            0x3F2 | 0x3F5 => {
                self.fdc.write(port, value);
                if let Some(request) = self.fdc.take_request() {
                    match request {
                        FdcRequest::Data(data_request) => {
                            self.handle_floppy_operation(data_request)?
                        }
                        FdcRequest::ReadId {
                            command: _,
                            drive_head,
                        } => {
                            let drive = drive_head & 0x3;
                            let head = (drive_head >> 2) & 1;
                            let cylinder = self.fdc.present_cylinder(drive);
                            self.fdc.complete_transfer([
                                (head << 2) | drive,
                                0,
                                0,
                                cylinder,
                                head,
                                1,
                                2,
                            ]);
                        }
                    }
                }
                // Synchronize PIC's IRQ line with the FDC's output
                self.pic.set_irq_line(6, self.fdc.irq_output());
            }
            _ => (),
        };
        Ok(())
    }

    fn write_port16(&mut self, port: u16, value: u16) -> Result<(), MachineError> {
        if let Some(device) = &mut self.dosbox_integration
            && matches!(port, 0x28..=0x29)
        {
            return Ok(device.write16(port, value));
        };
        let [low, high] = value.to_le_bytes();
        self.write_port8(port, low)?;
        self.write_port8(port.wrapping_add(1), high)?;
        Ok(())
    }

    fn handle_floppy_operation(&mut self, request: FdcDataRequest) -> Result<(), MachineError> {
        let [
            drive_head,
            cylinder,
            head,
            sector,
            size_code,  // sector size code (bytes = 128 << size_code except 0)
            end_sector, // EOT: final sector ID on a track for this command
            _gap,
            _data_length,
        ] = request.parameters;

        let command = request.command & 0x1F;
        let operation = match command {
            0x05 => FloppyOperation::Write,
            0x06 => FloppyOperation::Read,
            _ => {
                return Err(MachineError::DiskError(format!(
                    "Invalid floppy operation: {:X}h",
                    command
                )));
            }
        };

        let drive = drive_head & 0x03; // Extract Unit Select bits
        let physical_head = (drive_head >> 2) & 1; // Extract HD bit

        // Ensure drive A or B and sectors are 512 bytes, and physical head agrees with head ID.
        if (drive != 0 && drive != 1) || size_code != 2 || physical_head != head {
            return Err(MachineError::DiskError("Unsupported disk".to_string()));
        }

        // See how many bytes DMA is configured for
        let count_bytes = self.dma.count_bytes();

        // Require DMA to be unmasked, correct mode, and byte count divisible by 512
        let dma_mode = match operation {
            FloppyOperation::Read => 0x46,
            FloppyOperation::Write => 0x4A,
        };
        if self.dma.is_masked() || self.dma.mode() != dma_mode || count_bytes % 512 != 0 {
            return Err(MachineError::DiskError(
                "Unsupported DMA parameters".to_string(),
            ));
        }

        // Handle disk image not provided with a MA (Missing Address Mark) status
        // TODO: more accurately simulate empty disk
        let Some(floppy_image) = self.floppy_images[drive as usize].as_mut() else {
            let st0 = 0x40 | (physical_head << 2) | drive;
            let results = [st0, 0x01, 0x00, cylinder, head, sector, size_code];
            self.fdc.complete_transfer(results);
            return Ok(());
        };

        // Are we writing to a write-protected disk?
        if operation == FloppyOperation::Write && floppy_image.write_protected {
            let st0 = 0x40 | (physical_head << 2) | drive;
            let results = [st0, 0x02, 0x00, cylinder, head, sector, size_code]; // ST1: not writable
            self.fdc.complete_transfer(results);
            return Ok(());
        }

        let dma_addr = self.dma.physical_address();
        let dma_offset = (dma_addr & 0xFFFF) as usize;

        if dma_offset + count_bytes > 0x10000 {
            return Err(MachineError::DiskError(
                "DMA transfer crosses 64 KiB boundary".to_string(),
            ));
        }

        let multi_track = request.command & 0x80 != 0;
        let mut current_head = head;
        let mut current_sector = sector;

        // Collect floppy offsets
        let mut offsets: Vec<usize> = vec![];
        let mut bytes_written = 0;
        for _ in 0..count_bytes / 512 {
            let Some(offset) = floppy_image
                .geometry
                .byte_offset(
                    cylinder as usize,
                    current_head as usize,
                    current_sector as usize,
                )
                .and_then(|offset| usize::try_from(offset).ok())
            else {
                let st0 = 0x40 | (current_head << 2) | drive;
                let results = [
                    st0,
                    0x04,
                    0x00,
                    cylinder,
                    current_head,
                    current_sector,
                    size_code,
                ];
                self.fdc.complete_transfer(results);
                return Ok(());
            };
            floppy_image
                .bytes
                .get(offset..offset + 512)
                .ok_or_else(|| {
                    MachineError::DiskError("Cannot get slice of floppy image bytes".to_string())
                })?;
            offsets.push(offset);

            bytes_written += 512;

            if bytes_written == count_bytes {
                break;
            }

            if current_sector != end_sector {
                // Not yet at end of track
                current_sector = current_sector.wrapping_add(1);
            } else if current_sector == end_sector && multi_track && current_head == 0 {
                // At end of track, multi-track enabled, and we're on the first head
                current_head = 1;
                current_sector = 1;
            } else if current_sector == end_sector {
                return Err(MachineError::DiskError(
                    "Cannot read past end of track without multi-track".to_string(),
                ));
            }
        }

        let mut bus = MemoryBus::new(&mut self.memory, self.vga_video.as_mut());
        match operation {
            FloppyOperation::Read => {
                let mut buffer: Vec<u8> = Vec::with_capacity(count_bytes);
                for offset in offsets {
                    let bytes = &floppy_image.bytes[offset..offset + 512];
                    buffer.extend_from_slice(bytes);
                }
                // Write buffer to DMA-requested memory address
                let validated_buffer =
                    validate_buffer(&mut bus, PhysAddr::from_20bit(dma_addr), count_bytes)?;
                write_buffer(validated_buffer, &buffer)?;
            }
            FloppyOperation::Write => {
                // Read bytes to write
                let bytes = read_buffer(&mut bus, PhysAddr::from_20bit(dma_addr), count_bytes)?;
                // Now actually perform the writes by sector
                for (offset, chunk) in offsets.into_iter().zip(bytes.chunks_exact(512)) {
                    floppy_image.bytes[offset..offset + 512].copy_from_slice(chunk);
                }
            }
        }

        self.dma.complete_transfer(count_bytes as u16);

        // Construct position after transfer
        let reached_end_of_track = current_sector == end_sector;
        let (result_cylinder, result_head, result_sector) =
            match (reached_end_of_track, multi_track, current_head) {
                // Continue within current track
                (false, _, _) => (cylinder, current_head, current_sector + 1),
                // Continue onto head 1 of this cylinder
                (true, true, 0) => (cylinder, 1, 1),
                // Finished the last head
                (true, true, _) => (cylinder + 1, 0, 1),
                // Single-track mode: go to next cylinder on current head
                (true, false, _) => (cylinder + 1, current_head, 1),
            };

        let results = [
            drive | (current_head << 2), // ST0: Normal completion,
            00,                          // ST1: no errors
            00,                          // ST2: no errors
            result_cylinder,
            result_head,
            result_sector,
            size_code,
        ];
        self.fdc.complete_transfer(results);

        Ok(())
    }

    fn load_com(&mut self, bytes: &[u8]) -> Result<(), MachineError> {
        /*
        Offset within segment
        0000
              PSP: 256 bytes
        00FF
        ...
        0100
              Contents of COM file
              ...unused space...
              ^ Stack grows this way
        FFFE Zero return address
        FFFF Zero return address
        */

        let segment = 0x1_000; // Segment where we're loading our program
        let segment_size = 0x10_000; // COM segment size (64 KiB)

        let mut bus = MemoryBus::new(&mut self.memory, self.vga_video.as_mut());

        // Set up the program segment prefix (PSP) as DOS would
        // INT 20h at 0000h - 0001h
        bus.write_byte(RealModeAddr::new(segment, 0x0000).to_physical_20bit(), 0xCD)?;
        bus.write_byte(RealModeAddr::new(segment, 0x0001).to_physical_20bit(), 0x20)?;

        // Zero word at FFFEh - FFFh
        bus.write_byte(RealModeAddr::new(segment, 0xFFFE).to_physical_20bit(), 0x00)?;
        bus.write_byte(RealModeAddr::new(segment, 0xFFFF).to_physical_20bit(), 0x00)?;
        let reserved_bytes = 2;

        // Initialize registers
        self.cpu.sp = 0xFFFE; // Make room for the 2 bytes above
        self.cpu.set_real_mode_segment(SegmentReg::Cs, segment);
        self.cpu.set_real_mode_segment(SegmentReg::Ds, segment);
        self.cpu.set_real_mode_segment(SegmentReg::Es, segment);
        self.cpu.set_real_mode_segment(SegmentReg::Ss, segment);

        // Load binary into segment at offset 0x100, by convention
        let prog_offset = 0x100;
        if prog_offset + bytes.len() + reserved_bytes > segment_size {
            return Err(MachineError::NotEnoughMemory(
                prog_offset + bytes.len() + reserved_bytes,
                segment_size,
            )
            .into());
        }
        let validated_buffer = validate_buffer(
            &mut bus,
            RealModeAddr::new(segment, prog_offset as u16).to_physical_20bit(),
            bytes.len(),
        )?;
        write_buffer(validated_buffer, bytes)?;
        self.cpu.ip = prog_offset as u16;
        Ok(())
    }

    fn load_boot_sector(&mut self, bytes: &[u8]) -> Result<(), MachineError> {
        if bytes.len() < 512 {
            return Err(MachineError::BootSectorError(
                "Boot sector must be at least 512 bytes long".to_string(),
            ));
        }
        // Copy first 512 bytes of the boot sector to 0000:7C00h
        let mut bus = MemoryBus::new(&mut self.memory, self.vga_video.as_mut());
        let validated_buffer = validate_buffer(&mut bus, PhysAddr::from_20bit(0x7C00), 512)?;
        write_buffer(validated_buffer, &bytes[0..512])?;
        self.cpu.cs = SegmentState::from_real_mode_value(0);
        self.cpu.ip = 0x7C00;
        // Pretend we loaded the boot sector from the first floppy drive
        self.cpu.set_reg(Reg8::Dl, 0);

        Ok(())
    }

    /// Loads the bytes/geometry of the given floppy image into the given slot
    fn load_floppy_image(
        &mut self,
        drive: u8,
        bytes: Vec<u8>,
        image_type: DiskType,
        write_protected: bool,
    ) {
        let geometry = match image_type {
            DiskType::Floppy180 => DiskGeometry {
                cylinders: 40,
                heads: 1,
                sectors_per_track: 9,
            },
            DiskType::Floppy360 => DiskGeometry {
                cylinders: 40,
                heads: 2,
                sectors_per_track: 9,
            },
            DiskType::Floppy720 => DiskGeometry {
                cylinders: 80,
                heads: 2,
                sectors_per_track: 9,
            },
            DiskType::Floppy1440 => DiskGeometry {
                cylinders: 80,
                heads: 2,
                sectors_per_track: 18,
            },
        };
        self.floppy_images[drive as usize] = Some(FloppyDisk {
            bytes: bytes,
            geometry: geometry,
            write_protected,
        });
    }

    fn load_rom(&mut self, path: &Path, model: MachineModel) -> Result<(), MachineError> {
        let (rom_size, load_address) = match model {
            MachineModel::IbmPc => (8192, 0xFE000),
            MachineModel::IbmAt => (65536, 0xF0000),
        };

        let bytes: Vec<u8> = fs::read(path)?;
        if bytes.len() != rom_size {
            return Err(MachineError::BootSectorError(format!(
                "BIOS ROM must be {rom_size} bytes long"
            )));
        }

        let mut base_addresses = vec![PhysAddr::from_20bit(load_address)];
        // On the AT, the ROM is also visible at 0xFF0000
        if model == MachineModel::IbmAt {
            base_addresses.push(PhysAddr::from_24bit(0xFF0000));
        }
        self.memory.install_rom(bytes, base_addresses);

        Ok(())
    }

    fn load_option_rom(&mut self, path: &Path, address: PhysAddr) -> Result<(), MachineError> {
        let bytes: Vec<u8> = fs::read(path)?;
        if bytes.len() < 512 {
            return Err(MachineError::RomError(
                "Option ROM must at least be 512 bytes long".to_string(),
            ));
        }

        // Read the header bytes to get the length indicator
        if bytes[0] != 0x55 || bytes[1] != 0xAA {
            return Err(MachineError::RomError(
                "Option ROM does not start with 0x55 0xAA".to_string(),
            ));
        }
        let length = bytes[2] as usize * 512;

        if bytes.len() != length {
            return Err(MachineError::RomError(
                "Option ROM length does not match length indicator".to_string(),
            ));
        }

        // Install the ROM at address
        self.memory.install_rom(bytes, vec![address]);

        Ok(())
    }

    pub(crate) fn keyboard_input_mode(&self) -> KeyboardInputMode {
        self.keyboard_input_mode
    }

    pub(crate) fn total_elapsed_cycles(&self) -> u64 {
        self.total_elapsed_cycles
    }

    /// Returns the bytes of the given floppy's current image, if any (0 = A:, 1 = B:)
    pub(crate) fn floppy_image(&self, drive: u8) -> Option<&[u8]> {
        self.floppy_images
            .get(drive as usize)
            .and_then(|slot| slot.as_ref())
            .map(|image| image.bytes.as_slice())
    }

    pub(crate) fn replace_floppy(&mut self, drive: u8, bytes: Vec<u8>) -> anyhow::Result<()> {
        let slot = self
            .floppy_images
            .get_mut(drive as usize)
            .and_then(Option::as_mut)
            .context("No floppy in drive")?;
        if slot.bytes.len() != bytes.len() {
            anyhow::bail!("New floppy image doesn't match length of current image");
        }
        slot.bytes = bytes;
        Ok(())
    }

    /// Generate indexed video palette based on the current video device
    pub(crate) fn video_palette(&self) -> [[u8; 3]; 256] {
        if self.load_mode == LoadMode::Rom
            && let Some(vga_video) = &self.vga_video
        {
            std::array::from_fn(|index| vga_video.palette_color_to_rgb(index as u8))
        } else {
            std::array::from_fn(|index| cga_video::palette_color_to_rgb(index as u8))
        }
    }
}

#[derive(Copy, Clone, PartialEq)]
enum LoadMode {
    Com,
    Boot,
    Rom,
}

pub(crate) enum BootMode {
    Com {
        program: PathBuf,
    },
    Floppy {
        drive_a: DiskImageConfig,
        drive_b: Option<DiskImageConfig>,
    },
    Rom {
        rom: PathBuf,
        rom_fixed_disk: Option<PathBuf>,
        rom_vga: Option<PathBuf>,
        drive_a: Option<DiskImageConfig>,
        drive_b: Option<DiskImageConfig>,
        hdds: [Option<HardDiskConfig>; 2],
    },
}

impl BootMode {
    pub fn is_com(&self) -> bool {
        matches!(self, BootMode::Com { .. })
    }

    pub fn is_rom(&self) -> bool {
        matches!(self, BootMode::Rom { .. })
    }
}
