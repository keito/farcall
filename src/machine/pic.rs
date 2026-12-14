use crate::machine::{MachineError, MachineModel};

#[cfg(test)]
mod tests;

/// Wrapper representing a primary PIC and a secondary cascaded PIC for the AT
pub(super) struct Pic {
    primary: Pic8259,
    secondary: Option<Pic8259>,
}

impl Pic {
    pub(super) fn new(model: MachineModel) -> Self {
        Self {
            primary: Pic8259::new(),
            secondary: (model == MachineModel::IbmAt).then(Pic8259::new),
        }
    }

    pub(super) fn interrupt_pending(&self) -> bool {
        self.primary.interrupt_pending()
    }

    pub(super) fn read(&self, port: u16) -> u8 {
        match port {
            0x20 => self.primary.read(PicPort::Command),
            0x21 => self.primary.read(PicPort::Data),
            0xA0 => self
                .secondary
                .as_ref()
                .map(|s| s.read(PicPort::Command))
                .unwrap_or(0xFF),
            0xA1 => self
                .secondary
                .as_ref()
                .map(|s| s.read(PicPort::Data))
                .unwrap_or(0xFF),
            _ => unreachable!(),
        }
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x20 => self.primary.write(PicPort::Command, value),
            0x21 => self.primary.write(PicPort::Data, value),
            0xA0 => {
                if let Some(secondary) = &mut self.secondary {
                    secondary.write(PicPort::Command, value)
                }
            }
            0xA1 => {
                if let Some(secondary) = &mut self.secondary {
                    secondary.write(PicPort::Data, value)
                }
            }
            _ => unreachable!(),
        }
        self.sync_cascade();
    }

    pub(super) fn set_irq_line(&mut self, line: u8, state: bool) {
        match line {
            0..=7 => self.primary.set_irq_line(line, state),
            8..=15 => {
                if let Some(secondary) = &mut self.secondary {
                    secondary.set_irq_line(line - 8, state)
                }
            }
            _ => unreachable!(),
        }
        self.sync_cascade();
    }

    pub(super) fn acknowledge(&mut self) -> Result<u8, MachineError> {
        let vector = self.primary.acknowledge()?;
        let irq = vector & 0x07;
        if irq == 2
            && let Some(secondary) = &mut self.secondary
        {
            let vector = if secondary.interrupt_pending() {
                secondary.acknowledge()?
            } else {
                secondary.vector_for_irq(7)
            };
            self.sync_cascade();
            return Ok(vector);
        }
        Ok(vector)
    }

    /// Sync the primary PIC's IRQ 2 with the secondary's INT line
    fn sync_cascade(&mut self) {
        if let Some(secondary) = &self.secondary {
            self.primary.set_irq_line(2, secondary.interrupt_pending());
        }
    }
}

enum PicPort {
    Command,
    Data,
}

/// Emulates the Programmable Interrupt Controller (PIC) 8259A
pub(super) struct Pic8259 {
    irq_lines: u8,    // physical input levels
    irr: u8,          // pending requests
    isr: u8,          // requests being serviced
    imr: u8,          // masked interrupts
    vector_base: u8,  // base address of vectors
    single: bool,     // SNGL bit from ICW1
    ic4_needed: bool, // IC4 bit from ICW1
    state: PicState,
    read_selector: ReadSelector,
}

enum PicState {
    ExpectIcw2,
    ExpectIcw3,
    ExpectIcw4,
    Normal,
}

enum ReadSelector {
    Irr,
    Isr,
}

impl Pic8259 {
    fn new() -> Self {
        Self {
            irq_lines: 0,
            irr: 0,
            isr: 0,
            imr: 0,
            single: false,
            ic4_needed: false,
            vector_base: 0x08,
            state: PicState::Normal,
            read_selector: ReadSelector::Irr,
        }
    }

    fn read(&self, port: PicPort) -> u8 {
        match port {
            PicPort::Command => match self.read_selector {
                ReadSelector::Irr => self.irr,
                ReadSelector::Isr => self.isr,
            },
            PicPort::Data => self.imr,
        }
    }

    fn write(&mut self, port: PicPort, value: u8) {
        match port {
            PicPort::Command => {
                if value & 0x10 != 0 {
                    // Initialization (ICW1)
                    self.state = PicState::ExpectIcw2;
                    self.imr = 0;
                    self.read_selector = ReadSelector::Irr;
                    self.single = value & 0x02 != 0;
                    self.ic4_needed = value & 0x01 != 0;
                    return;
                }

                if value & 0x08 != 0 {
                    // OCW3: read selection, polling, special mask mode
                    match value {
                        0xA => self.read_selector = ReadSelector::Irr,
                        0xB => self.read_selector = ReadSelector::Isr,
                        _ => (),
                    };
                } else {
                    // OCW2: EOI and priority control
                    match value >> 5 {
                        0b001 => self.end_interrupt(None),
                        // value is 60h | irq
                        0b011 => self.end_interrupt(Some(value & 0x07)),
                        _ => (),
                    };
                }
            }
            PicPort::Data => match self.state {
                PicState::Normal => self.imr = value,
                PicState::ExpectIcw2 => {
                    self.vector_base = value;
                    if self.single {
                        if self.ic4_needed {
                            self.state = PicState::ExpectIcw4;
                        } else {
                            self.state = PicState::Normal;
                        }
                    } else {
                        self.state = PicState::ExpectIcw3;
                    }
                }
                PicState::ExpectIcw3 => {
                    if self.ic4_needed {
                        self.state = PicState::ExpectIcw4;
                    } else {
                        self.state = PicState::Normal;
                    }
                }
                PicState::ExpectIcw4 => {
                    // TODO: value is operating mode
                    self.state = PicState::Normal;
                }
            },
        }
    }

    /// Called by devices to set their interrupt request line low or high
    pub(super) fn set_irq_line(&mut self, line: u8, state: bool) {
        let mask = 1 << line;
        let old_state = self.irq_lines & mask != 0;

        if state {
            self.irq_lines |= mask;
        } else {
            self.irq_lines &= !mask;
        }

        // Trigger on rising edge
        if state && !old_state {
            self.irr |= mask;
        }
    }

    /// Called by Machine to see if there is a pending interrupt
    pub(super) fn interrupt_pending(&self) -> bool {
        self.next_pending_irq().is_some()
    }

    /// Returns the highest-priority pending IRQ
    fn next_pending_irq(&self) -> Option<u8> {
        // No unmasked requests
        if self.irr & !self.imr == 0 {
            return None;
        }

        for i in 0..8 {
            let mask = 1 << i;
            // If an interrupt is being serviced, block this and lower-priority
            if self.isr & mask != 0 {
                return None;
            }
            // If this interrupt is requested, return it unless it is masked
            if self.irr & mask != 0 && (self.imr & mask) == 0 {
                return Some(i);
            }
        }
        None
    }

    /// Called by the CPU to acknowledge an interrupt and receive the interrupt vector address.
    pub(super) fn acknowledge(&mut self) -> Result<u8, MachineError> {
        let irq = self.next_pending_irq().ok_or_else(|| {
            MachineError::PicError("Acknowledge called when no pending IRQ".to_string())
        })?;

        self.irr &= !(1 << irq);
        self.isr |= 1 << irq;

        Ok(self.vector_for_irq(irq))
    }

    /// Called on End Of Interrupt, optionally with an IRQ
    fn end_interrupt(&mut self, irq: Option<u8>) {
        if let Some(irq) = irq {
            self.isr &= !(1 << irq);
        } else {
            // Non-specific EOI: clear the highest-priority in-service bit
            self.isr &= self.isr.wrapping_sub(1);
        }
    }

    fn vector_for_irq(&self, irq: u8) -> u8 {
        (self.vector_base & 0xF8) | irq
    }
}
