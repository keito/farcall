use std::collections::VecDeque;

#[cfg(test)]
mod tests;

/// Emulates a Floppy Disk Controller
pub(super) struct Fdc {
    /// Digital Output Register
    dor: u8,
    interrupt_request: Option<PendingInterrupt>,
    irq_pending: bool,
    result_bytes: VecDeque<u8>,
    command_state: CommandState,
    step_rate: u8,
    head_unload_time: u8,
    head_load_time: u8,
    non_dma: bool,
    /// For each drive, the current cylinder
    present_cylinders: [u8; 4],
}

enum PendingInterrupt {
    Reset,
    Recalibrated { drive: u8 },
    SeekCompleted { drive_head: u8, cylinder: u8 },
}

enum CommandState {
    Idle,
    SpecifyFirst,
    SpecifySecond,
    RecalibrateDrive,
    DataParameters(FdcDataRequest),
    PendingRequest(FdcRequest),
    ReadIdDrive { command: u8 },
    ExecutingRequest,
    SeekDrive,
    SeekCylinder { drive_head: u8 },
}

#[derive(Clone)]
#[allow(dead_code)]
pub(super) enum FdcRequest {
    Data(FdcDataRequest),
    ReadId { command: u8, drive_head: u8 },
}

#[derive(Clone)]
pub(super) struct FdcDataRequest {
    pub(super) command: u8,
    pub(super) parameters: [u8; 8],
    next: usize,
}

impl Fdc {
    pub(super) fn new() -> Self {
        Self {
            dor: 0,
            interrupt_request: None,
            irq_pending: false,
            result_bytes: VecDeque::new(),
            command_state: CommandState::Idle,
            step_rate: 0,
            head_unload_time: 0,
            head_load_time: 0,
            non_dma: false,
            present_cylinders: [0; 4],
        }
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        match port {
            0x3F2 => self.dor,
            // Idle vs result bytes available status
            0x3F4 => {
                if !matches!(self.command_state, CommandState::Idle) {
                    match self.command_state {
                        CommandState::PendingRequest(_) | CommandState::ExecutingRequest => 0x10, // busy
                        // Command busy bit set
                        _ => 0x90,
                    }
                } else if self.result_bytes.is_empty() {
                    0x80
                } else {
                    0xD0
                }
            }
            // Result bytes from commands
            0x3F5 => {
                self.irq_pending = false;
                self.result_bytes.pop_front().unwrap_or(0)
            }
            _ => unreachable!(),
        }
    }

    fn sense_interrupt_status(&mut self) {
        // TODO: Fix the check here
        if let Some(interrupt_request) = self.interrupt_request.take() {
            match interrupt_request {
                // Ready-change status for drive A (ST0)
                PendingInterrupt::Reset => {
                    self.result_bytes.push_back(0xC0);
                    // Cylinder 0
                    self.result_bytes.push_back(0x00);
                }
                // Seek completed
                PendingInterrupt::Recalibrated { drive } => {
                    self.result_bytes.push_back(0x20 | drive);
                    self.result_bytes.push_back(0x00);
                }
                PendingInterrupt::SeekCompleted {
                    drive_head,
                    cylinder,
                } => {
                    self.result_bytes.push_back(0x20 | drive_head);
                    self.result_bytes.push_back(cylinder);
                }
            }
        } else {
            // Invalid command
            self.result_bytes.push_back(0x80);
        }
        self.irq_pending = false;
    }

    pub(super) fn take_request(&mut self) -> Option<FdcRequest> {
        match self.command_state {
            CommandState::PendingRequest(ref request) => {
                let request = request.clone();
                self.command_state = CommandState::ExecutingRequest;
                Some(request)
            }
            _ => None,
        }
    }

    pub(super) fn present_cylinder(&self, drive: u8) -> u8 {
        self.present_cylinders[usize::from(drive)]
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x3F2 => {
                if (self.dor & 0x4 == 0) && (value & 0x4 != 0) {
                    // Leaving Reset
                    self.interrupt_request = Some(PendingInterrupt::Reset);
                    self.irq_pending = true;
                } else if (self.dor & 0x4 != 0) && (value & 0x4 == 0) {
                    // Entering Reset
                    self.result_bytes.clear();
                    self.command_state = CommandState::Idle;
                    self.interrupt_request = None;
                    self.irq_pending = false;
                }
                self.dor = value;
            }
            0x3F5 => {
                // Command bytes
                // Disallow new commands while there are results to be read
                if !self.result_bytes.is_empty() {
                    return;
                }
                match self.command_state {
                    CommandState::Idle => {
                        match value {
                            0x03 => self.command_state = CommandState::SpecifyFirst,
                            0x07 => self.command_state = CommandState::RecalibrateDrive,
                            0x08 => self.sense_interrupt_status(),
                            _ if matches!(value & 0x1F, 0x05 | 0x06) => {
                                self.command_state = CommandState::DataParameters(FdcDataRequest {
                                    command: value,
                                    parameters: [0; 8],
                                    next: 0,
                                });
                            }
                            0x0A | 0x4A => {
                                self.command_state = CommandState::ReadIdDrive { command: value }
                            }
                            0x0F => self.command_state = CommandState::SeekDrive,
                            _ => {
                                // Unknown command
                                self.result_bytes.push_back(0x80);
                            }
                        };
                    }
                    CommandState::SpecifyFirst => {
                        self.step_rate = value >> 4;
                        self.head_unload_time = value & 0x0F;
                        self.command_state = CommandState::SpecifySecond;
                    }
                    CommandState::SpecifySecond => {
                        self.head_load_time = value >> 1;
                        self.non_dma = value & 1 != 0;
                        self.command_state = CommandState::Idle;
                    }
                    CommandState::ReadIdDrive { command } => {
                        self.command_state = CommandState::PendingRequest(FdcRequest::ReadId {
                            command,
                            drive_head: value,
                        })
                    }
                    CommandState::RecalibrateDrive => {
                        // value is the drive to recalibrate
                        self.interrupt_request = Some(PendingInterrupt::Recalibrated {
                            drive: value & 0x03,
                        });
                        self.present_cylinders[usize::from(value & 0x03)] = 0;
                        self.irq_pending = true;
                        self.command_state = CommandState::Idle;
                    }
                    CommandState::DataParameters(ref request) => {
                        let mut request = request.clone();
                        request.parameters[request.next] = value;
                        if request.next == 7 {
                            self.command_state =
                                CommandState::PendingRequest(FdcRequest::Data(request));
                            return;
                        } else {
                            request.next += 1;
                        }
                        self.command_state = CommandState::DataParameters(request);
                    }
                    CommandState::PendingRequest(ref _request) => {
                        // TODO
                    }
                    CommandState::ExecutingRequest => {
                        // TODO
                    }
                    CommandState::SeekDrive => {
                        self.command_state = CommandState::SeekCylinder {
                            drive_head: value & 0b111,
                        }
                    }
                    CommandState::SeekCylinder { drive_head } => {
                        self.interrupt_request = Some(PendingInterrupt::SeekCompleted {
                            drive_head,
                            cylinder: value,
                        });
                        self.present_cylinders[usize::from(drive_head & 0x03)] = value;
                        self.irq_pending = true;
                        self.command_state = CommandState::Idle;
                    }
                };
            }
            _ => unreachable!(),
        }
    }

    pub(super) fn complete_transfer(&mut self, results: [u8; 7]) {
        // queue the supplied bytes
        self.result_bytes.extend(results.iter().cloned());
        self.irq_pending = true;
        self.command_state = CommandState::Idle;
    }

    /// The FDC's interrupt output pin
    pub(super) fn irq_output(&self) -> bool {
        // If an IRQ Is pending and the DOR bit 3 (interrupt/DMA interface) is set
        self.irq_pending && (self.dor & 0x08 != 0)
    }
}
