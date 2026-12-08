use std::time::Instant;

mod disk;

use crate::{
    cpu::{Cpu, Flag},
    machine::{
        BiosKeyboard, CgaVideo, FloppyDisk, InterruptResult, MachineModel, MachineStepResult,
    },
    memory::MemoryError,
    registers::{Reg8, Reg16},
};

pub(super) struct Bios {
    boot_time: Instant,
    graphics_mode: u8,
    model: MachineModel,
    pending_keyboard_read: bool,
}

impl Bios {
    pub(super) fn new(model: MachineModel) -> Self {
        Self {
            boot_time: Instant::now(),
            graphics_mode: 0x3,
            model,
            pending_keyboard_read: false,
        }
    }

    pub(super) fn initialize(
        &mut self,
        memory: &mut [u8],
        video: &mut CgaVideo,
    ) -> Result<(), BiosError> {
        self.set_video_mode(memory, video, 0x03)?;
        Ok(())
    }

    fn set_video_mode(
        &mut self,
        memory: &mut [u8],
        video: &mut CgaVideo,
        mode: u8,
    ) -> Result<(), BiosError> {
        self.graphics_mode = mode;
        match mode {
            0x03 => {
                // 80-column color text
                video.write(0x3D8, 0x29); // Mode
                video.write(0x3D9, 0x0); // Color Control
                video.clear_text(memory)?;
                video.set_cursor_shape(6, 7);
            }
            0x04 => {
                // 320x200 graphics
                video.write(0x3D8, 0x2A); // Mode
                video.write(0x3D9, 0x30); // Color Control
                video.clear_graphics(memory)?;
            }
            0x05 => {
                // 320x200 graphics, alternate palette
                video.write(0x3D8, 0x2E); // Mode
                video.write(0x3D9, 0x30); // Color Control
                video.clear_graphics(memory)?;
            }
            0x06 => {
                // 640x200 graphics
                video.write(0x3D8, 0x3A); // Mode
                video.write(0x3D9, 0x0F); // Color Control
                video.clear_graphics(memory)?;
            }
            _ => {
                return Err(BiosError::VideoServiceError(format!(
                    "Mode {:#02}h not supported",
                    self.graphics_mode
                )));
            }
        }
        Ok(())
    }

    /// Emulates the Video Service (INT 10h)
    pub(super) fn video_service(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut [u8],
        video: &mut CgaVideo,
    ) -> Result<InterruptResult, BiosError> {
        let op = cpu.reg(Reg8::Ah);
        match op {
            // Set video mode
            0x00 => {
                self.set_video_mode(memory, video, cpu.reg(Reg8::Al))?;
                Ok(InterruptResult::ResumeExecution)
            }
            // Set text cursor shape
            0x01 => {
                video.set_cursor_shape(cpu.reg(Reg8::Ch), cpu.reg(Reg8::Cl));
                Ok(InterruptResult::ResumeExecution)
            }
            // Read Cursor Position, Size, and Shape
            0x03 => {
                let display_page = cpu.reg(Reg8::Bh);
                if display_page != 0 {
                    return Err(BiosError::VideoServiceError(format!(
                        "Unsupported display page: {:#X}h",
                        display_page
                    )));
                }

                let scan_lines = video.get_cursor_shape();
                cpu.set_reg(Reg8::Ch, scan_lines.0);
                cpu.set_reg(Reg8::Cl, scan_lines.1);

                let (column, row) = video.get_bios_cursor();
                cpu.set_reg(Reg8::Dh, row as u8);
                cpu.set_reg(Reg8::Dl, column as u8);

                Ok(InterruptResult::ResumeExecution)
            }
            // Select active display page
            0x05 => {
                let display_page = cpu.reg(Reg8::Al);
                if display_page != 0 {
                    return Err(BiosError::VideoServiceError(format!(
                        "Unsupported display page: {:#X}h",
                        display_page
                    )));
                }
                Ok(InterruptResult::ResumeExecution)
            }
            // BIOS character output
            0x0E => {
                let c = cpu.reg(Reg8::Al);
                video.write_char(memory, c)?;
                Ok(InterruptResult::ResumeExecution)
            }
            // Get current video mode
            0x0F => {
                cpu.set_reg(Reg8::Al, self.graphics_mode);
                // Number of columns in characters
                cpu.set_reg(
                    Reg8::Ah,
                    match self.graphics_mode {
                        0x03 | 0x06 => 80,
                        0x04 | 0x05 => 40, // 320 / 8 (because 8 pixel wide chars
                        _ => unreachable!("Mode not supported"),
                    },
                );
                cpu.set_reg(Reg8::Bh, 0); // active display page
                Ok(InterruptResult::ResumeExecution)
            }
            0x10..=0xFF => {
                // Original PC BIOS ignores video functions beyond 0Fh
                Ok(InterruptResult::ResumeExecution)
            }
            _ => Err(BiosError::VideoServiceError(format!(
                "Unsupported command: {:#X}h",
                op
            ))),
        }
    }

    /// INT 11h: Emulates the Equipment List Service
    pub(super) fn equipment_list_service(
        &self,
        cpu: &mut Cpu,
    ) -> Result<InterruptResult, BiosError> {
        // 2 floppy drives, 64 KiB motherboard RAM, 80x25 color, and nothing else
        cpu.ax = 0b0000_0000_0110_1101;
        Ok(InterruptResult::ResumeExecution)
    }

    /// INT 12h: Emulates the Amount Conventional Ram Service
    pub(super) fn amount_conventional_ram_service(
        &self,
        cpu: &mut Cpu,
    ) -> Result<InterruptResult, BiosError> {
        cpu.ax = 640; // decimal
        Ok(InterruptResult::ResumeExecution)
    }

    /// INT 14h: Emulates the Serial Port Service
    pub(super) fn serial_port_service(&self, cpu: &mut Cpu) -> Result<InterruptResult, BiosError> {
        // Serial port unavailable
        cpu.ax = 0x8000;
        Ok(InterruptResult::ResumeExecution)
    }

    /// INT 15h: BIOS system services
    pub(super) fn bios_system_services(
        &self,
        cpu: &mut Cpu,
        memory: &[u8],
    ) -> Result<InterruptResult, BiosError> {
        let op = cpu.reg(Reg8::Ah);
        match op {
            0x41 => {
                // Wait for External Event (IBM PC Convertible)
                // TODO: We don't support it.
                cpu.set_reg(Reg8::Ah, 0x80);
                cpu.set_flag(Flag::Carry, true);
            }
            0x88 => {
                // Extended Memory Size Determine (RAM above 1 MiB)
                if self.model == MachineModel::IbmAt {
                    let extended_kib = memory.len().saturating_sub(0x100_000) / 1024;
                    cpu.set_reg(Reg16::Ax, extended_kib as u16);
                    cpu.set_flag(Flag::Carry, false);
                } else {
                    cpu.set_reg(Reg8::Ah, 0x80);
                    cpu.set_flag(Flag::Carry, true);
                }
            }
            0xC0 => {
                // Return System Configuration Parameters (not supported on PC/PCjr)
                cpu.set_reg(Reg8::Ah, 0x80);
                cpu.set_flag(Flag::Carry, true);
            }
            _ => {
                return Err(BiosError::SystemServiceError(format!(
                    "Unsupported operation: {:#X}",
                    op
                )));
            }
        }
        Ok(InterruptResult::ResumeExecution)
    }

    /// INT 16h: Keyboard Service
    pub(super) fn keyboard_service(
        &mut self,
        cpu: &mut Cpu,
        bios_keyboard: &mut BiosKeyboard,
        verbosity: u8,
    ) -> Result<InterruptResult, BiosError> {
        let operation = cpu.reg(Reg8::Ah);
        if verbosity > 0 {
            eprintln!("\x1b[1;93mKeyboard Service op {:X}h\x1b[0m", operation);
        }
        match operation {
            0x00 => {
                // Read key
                if let Some(first_key) = bios_keyboard.pop() {
                    cpu.set_reg(Reg8::Al, first_key.ascii.unwrap_or(0x0));
                    cpu.set_reg(Reg8::Ah, first_key.scan_code);
                    Ok(InterruptResult::ResumeExecution)
                } else {
                    self.pending_keyboard_read = true;
                    Ok(InterruptResult::WaitingForInput)
                }
            }
            0x01 => {
                // Check key
                if let Some(first_key) = bios_keyboard.peek() {
                    cpu.set_reg(Reg8::Al, first_key.ascii.unwrap_or(0x0));
                    cpu.set_reg(Reg8::Ah, first_key.scan_code);
                    cpu.set_flag(Flag::Zero, false);
                } else {
                    cpu.set_flag(Flag::Zero, true);
                }
                Ok(InterruptResult::ResumeExecution)
            }
            // 0x02 => {
            //     // Read shift status
            //     Ok(InterruptResult::ResumeExecution)
            // }
            _ => Err(BiosError::KeyboardServiceError(
                "Unsupported operation".to_string(),
            )),
        }
    }

    pub(super) fn pending_keyboard_read(&self) -> bool {
        self.pending_keyboard_read
    }

    pub(super) fn handle_pending_keyboard_read(
        &mut self,
        cpu: &mut Cpu,
        bios_keyboard: &mut BiosKeyboard,
    ) -> Result<MachineStepResult, BiosError> {
        if let Some(key) = bios_keyboard.pop() {
            cpu.set_reg(Reg8::Al, key.ascii.unwrap_or(0x0));
            cpu.set_reg(Reg8::Ah, key.scan_code);
            self.pending_keyboard_read = false;
            return Ok(MachineStepResult::Continue);
        }
        Ok(MachineStepResult::WaitingForInput)
    }

    /// INT 17h: Emulates the Printer Service
    pub(super) fn printer_service(&self, cpu: &mut Cpu) -> Result<InterruptResult, BiosError> {
        // Unavailable or timed-out hardware
        cpu.set_reg(Reg8::Ah, 0x01);
        Ok(InterruptResult::ResumeExecution)
    }

    /// INT 1Ah: Time of Day Service
    pub(super) fn time_of_day_service(&self, cpu: &mut Cpu) -> Result<InterruptResult, BiosError> {
        let operation = cpu.reg(Reg8::Ah);
        match operation {
            0x00 => {
                // Read the clock (divide by 55 for approximate tick rate)
                let ticks = self.boot_time.elapsed().as_millis() as u32 / 55;
                cpu.cx = (ticks >> 16) as u16;
                cpu.dx = ticks as u16;
                // TODO: Support day rollover
                cpu.set_reg(Reg8::Al, 0);
                Ok(InterruptResult::ResumeExecution)
            }
            0x02 => {
                // Read the real-time clock (not supported by the 8088)
                Ok(InterruptResult::ResumeExecution)
            }
            _ => Err(BiosError::TimeOfDayServiceError(format!(
                "Unsupported operation: {operation:X}h"
            ))),
        }
    }

    pub(super) fn handle_bios_service(
        &mut self,
        interrupt: u8,
        cpu: &mut Cpu,
        memory: &mut [u8],
        bios_keyboard: &mut BiosKeyboard,
        floppy_images: &[Option<FloppyDisk>; 2],
        video: &mut CgaVideo,
        verbosity: u8,
    ) -> Result<InterruptResult, BiosError> {
        match interrupt {
            0x10 => self.video_service(cpu, memory, video),
            0x11 => self.equipment_list_service(cpu),
            0x12 => self.amount_conventional_ram_service(cpu),
            0x13 => self.disk_service(cpu, memory, floppy_images),
            0x14 => self.serial_port_service(cpu),
            0x15 => self.bios_system_services(cpu, memory),
            0x16 => self.keyboard_service(cpu, bios_keyboard, verbosity),
            0x17 => self.printer_service(cpu),
            0x1A => self.time_of_day_service(cpu),
            _ => unreachable!("Interrupts should be filtered earlier"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BiosError {
    #[error("BIOS Keyboard Service error: {0}")]
    KeyboardServiceError(String),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("BIOS System Service error: {0}")]
    SystemServiceError(String),
    #[error("BIOS Time of Day Service error: {0}")]
    TimeOfDayServiceError(String),
    #[error("BIOS Video Service error: {0}")]
    VideoServiceError(String),
}
