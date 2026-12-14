pub(super) struct Ps2Mouse {
    reporting_enabled: bool,
    resolution: u8,
    response: [u8; 4],
    sample_accumulator: u64,
    sample_rate: u8,
    scaling_2_to_1: bool,
    state: Ps2MouseState,
    // Buttons
    report_requested: bool,
    left_pressed: bool,
    right_pressed: bool,
    middle_pressed: bool,
    // Movement accumulation
    movement_x: i16,
    movement_y: i16,
}

#[derive(PartialEq, Eq)]
enum Ps2MouseState {
    Idle,
    ResolutionExpected,
    SampleRateExpected,
}

impl Ps2Mouse {
    pub(super) fn new() -> Self {
        Self {
            reporting_enabled: false,
            resolution: 2,
            response: [0; 4],
            sample_accumulator: 0,
            sample_rate: 100,
            scaling_2_to_1: false,
            state: Ps2MouseState::Idle,
            report_requested: false,
            left_pressed: false,
            right_pressed: false,
            middle_pressed: false,
            movement_x: 0,
            movement_y: 0,
        }
    }

    pub(super) fn write(&mut self, value: u8) -> &[u8] {
        match value {
            _ if self.state == Ps2MouseState::SampleRateExpected => {
                self.sample_rate = value;
                self.state = Ps2MouseState::Idle;
                return &[0xFA];
            }
            _ if self.state == Ps2MouseState::ResolutionExpected => {
                self.resolution = value;
                self.state = Ps2MouseState::Idle;
                return &[0xFA];
            }
            0xE6 | 0xE7 => {
                // Set scaling (E6 = 1:1; E7 = 2:1)
                self.scaling_2_to_1 = value & 0x1 != 0;
                return &[0xFA];
            }
            0xE8 => {
                // Set resolution
                self.state = Ps2MouseState::ResolutionExpected;
                return &[0xFA];
            }
            0xE9 => {
                // Status request
                let mut status = 0;
                status |= if self.right_pressed { 0x01 } else { 0x00 };
                status |= if self.middle_pressed { 0x02 } else { 0x00 };
                status |= if self.left_pressed { 0x04 } else { 0x00 };
                status |= if self.scaling_2_to_1 { 0x10 } else { 0x00 }; // Bit 4
                status |= if self.reporting_enabled { 0x20 } else { 0x00 }; // Bit 5
                self.response = [0xFA, status, self.resolution, self.sample_rate];
                return &self.response;
            }
            0xEB => {
                // Read Data
                let [flags, x, y] = self.movement_packet(self.movement_x, self.movement_y);
                self.response = [0xFA, flags, x, y];
                self.clear_movement();
                return &self.response;
            }
            0xF2 => {
                // Get Device ID
                return &[0xFA, 0x00];
            }
            0xF6 => {
                // Set Defaults
                self.set_defaults();
                return &[0xFA];
            }
            0xFF => {
                // Reset
                self.set_defaults();
                // Command acknowledged; self-test passed; device ID
                return &[0xFA, 0xAA, 0x00];
            }
            0xF3 => {
                // Set sample rate
                self.state = Ps2MouseState::SampleRateExpected;
                return &[0xFA];
            }
            0xF4 | 0xF5 => {
                // Enable (F4)/disable (F5) reporting
                self.reporting_enabled = value & 0x1 == 0;
                return &[0xFA];
            }
            _ => {
                // Request resend
                return &[0xFE];
            }
        }
    }

    pub(super) fn move_by(&mut self, dx: i16, dy: i16) {
        self.movement_x = self.movement_x.saturating_add(dx);
        self.movement_y = self.movement_y.saturating_add(dy);
    }

    pub(super) fn set_buttons(&mut self, left: bool, right: bool, middle: bool) {
        if left != self.left_pressed || right != self.right_pressed || middle != self.middle_pressed
        {
            self.report_requested = true;
            self.left_pressed = left;
            self.right_pressed = right;
            self.middle_pressed = middle;
        }
    }

    pub(super) fn request_report(&mut self) {
        self.report_requested = true;
    }

    // Unsolicited report from mouse
    pub(super) fn take_report(&mut self) -> Option<[u8; 3]> {
        if !self.reporting_enabled
            || self.state != Ps2MouseState::Idle
            || (self.movement_x == 0 && self.movement_y == 0 && !self.report_requested)
        {
            return None;
        }
        let mut movement_x = self.movement_x;
        let mut movement_y = self.movement_y;
        if self.scaling_2_to_1 {
            movement_x = Self::scale_2_to_1(movement_x);
            movement_y = Self::scale_2_to_1(movement_y);
        }
        let packet = self.movement_packet(movement_x, movement_y);
        self.clear_movement();
        Some(packet)
    }

    pub(super) fn advance(&mut self, cpu_cycles: u32, cpu_hz: u64) -> bool {
        self.sample_accumulator += u64::from(cpu_cycles) * u64::from(self.sample_rate);
        if self.sample_accumulator < cpu_hz {
            return false;
        }
        self.sample_accumulator %= cpu_hz;
        true
    }

    fn set_defaults(&mut self) {
        self.reporting_enabled = false;
        self.resolution = 2;
        self.sample_accumulator = 0;
        self.sample_rate = 100;
        self.scaling_2_to_1 = false;
        self.state = Ps2MouseState::Idle;
        self.clear_movement();
    }

    fn clear_movement(&mut self) {
        self.movement_x = 0;
        self.movement_y = 0;
        self.report_requested = false;
    }

    fn movement_packet(&self, dx: i16, dy: i16) -> [u8; 3] {
        let x = dx.clamp(-255, 255);
        let y = dy.clamp(-255, 255);
        let flags = 0x08
            | if self.left_pressed { 0x01 } else { 0x00 }
            | if self.right_pressed { 0x02 } else { 0x00 }
            | if self.middle_pressed { 0x04 } else { 0x00 }
            | if dx.is_negative() { 0x10 } else { 0x00 }
            | if dy.is_negative() { 0x20 } else { 0x00 }
            | if dx != x { 0x40 } else { 0x00 }
            | if dy != y { 0x80 } else { 0x00 };
        [flags, x as u8, y as u8]
    }

    fn scale_2_to_1(delta: i16) -> i16 {
        let output_magnitude = match delta.saturating_abs() {
            0 => 0,
            1 => 1,
            2 => 1,
            3 => 3,
            4 => 6,
            5 => 9,
            magnitude => magnitude.saturating_mul(2),
        };
        output_magnitude * delta.signum()
    }
}
