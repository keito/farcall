const NUM_COLUMNS: usize = 80;
const NUM_ROWS: usize = 25;
const VIDEO_ADDR_BASE: usize = 0xB8000;
const GLYPH_WIDTH: usize = 8;
const GLYPH_HEIGHT: usize = 8;

const GLYPH_BYTES: &[u8; 2048] = include_bytes!("cga_8x8.dat");

pub(super) struct VgaVideo {
    attribute_controller_index: u8,
    attribute_controller_registers: [u8; 21],
    attribute_controller_state: AttributeControllerState,
    crtc_index: u8,
    crtc_registers: [u8; 25],
    dac_palette: [[u8; 3]; 256],
    dac_component_pos: u8,
    dac_pending_triplet: [u8; 3],
    dac_write_index: u8,
    graphics_controller_index: u8,
    graphics_controller_registers: [u8; 9],
    misc_output: u8,
    palette_address_source: bool,
    sequencer_registers: [u8; 5],
    selected_sequence_register: u8,
    input_status_register_1: u8,
}

enum AttributeControllerState {
    ExpectIndex,
    ExpectValue,
}

impl VgaVideo {
    pub(super) fn new() -> Self {
        Self {
            attribute_controller_index: 0,
            attribute_controller_registers: [0; 21],
            attribute_controller_state: AttributeControllerState::ExpectIndex,
            crtc_index: 0,
            crtc_registers: [0; 25],
            dac_palette: [[0; 3]; 256],
            dac_component_pos: 0,
            dac_pending_triplet: [0; 3],
            dac_write_index: 0,
            graphics_controller_index: 0,
            graphics_controller_registers: [0; 9],
            misc_output: 0,
            palette_address_source: false,
            sequencer_registers: [0; 5],
            selected_sequence_register: 0,
            input_status_register_1: 0,
        }
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        let color_compat = self.misc_output & 1 != 0;
        match port {
            0x3BA | 0x3DA => {
                if port == 0x3BA && color_compat || port == 0x3DA && !color_compat {
                    return 0xFF;
                }
                self.attribute_controller_state = AttributeControllerState::ExpectIndex;
                self.input_status_register_1 ^= 0x09;
                self.input_status_register_1
            }
            0x3C0 => {
                self.attribute_controller_index
                    | (if self.palette_address_source { 0x20 } else { 0 })
            }
            0x3C1 => self
                .attribute_controller_registers
                .get(self.attribute_controller_index as usize)
                .copied()
                .unwrap_or(0xFF),
            0x3C4 => self.selected_sequence_register,
            0x3C5 => self
                .sequencer_registers
                .get(self.selected_sequence_register as usize)
                .copied()
                .unwrap_or(0xFF),
            0x3CC => self.misc_output,
            0x3CE => self.graphics_controller_index,
            0x3CF => {
                if let Some(value) = self
                    .graphics_controller_registers
                    .get(self.graphics_controller_index as usize)
                {
                    *value
                } else {
                    0xFF
                }
            }
            0x3B4 | 0x3D4 => {
                if port == 0x3B4 && color_compat || port == 0x3D4 && !color_compat {
                    return 0xFF;
                }
                self.crtc_index
            }
            0x3B5 | 0x3D5 => {
                if port == 0x3B5 && color_compat || port == 0x3D5 && !color_compat {
                    return 0xFF;
                }
                if let Some(register) = self.crtc_registers.get(self.crtc_index as usize) {
                    *register
                } else {
                    0xFF
                }
            }
            _ => 0xFF,
        }
    }

    fn is_crtc_write_protected(&self) -> bool {
        self.crtc_registers[0x11] & 0x80 != 0
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        let color_compat = self.misc_output & 1 != 0;
        match port {
            0x3C0 => match self.attribute_controller_state {
                AttributeControllerState::ExpectIndex => {
                    self.attribute_controller_index = value & 0x1F;
                    self.palette_address_source = value & 0x20 != 0;
                    self.attribute_controller_state = AttributeControllerState::ExpectValue;
                }
                AttributeControllerState::ExpectValue => {
                    if let Some(register) = self
                        .attribute_controller_registers
                        .get_mut(self.attribute_controller_index as usize)
                    {
                        *register = value;
                    }
                    self.attribute_controller_state = AttributeControllerState::ExpectIndex;
                }
            },
            0x3C2 => {
                self.misc_output = value;
            }
            0x3C4 => {
                self.selected_sequence_register = value & 0x07;
            }
            0x3C5 => {
                if let Some(register) = self
                    .sequencer_registers
                    .get_mut(self.selected_sequence_register as usize)
                {
                    *register = value;
                }
            }
            0x3C8 => {
                // Select the palette entry and restart at red
                self.dac_write_index = value;
                self.dac_component_pos = 0;
                self.dac_pending_triplet = [0, 0, 0];
            }
            0x3C9 => {
                // Collect red, green, then blue, masking each value with 0x3F
                // After blue, store the completd entry, increment the index with wrapping,
                // and restart at red
                self.dac_pending_triplet[self.dac_component_pos as usize] = value & 0x3F;
                self.dac_component_pos += 1;
                if self.dac_component_pos == 3 {
                    self.dac_component_pos = 0;
                    self.dac_palette[self.dac_write_index as usize] = self.dac_pending_triplet;
                    self.dac_write_index = self.dac_write_index.wrapping_add(1);
                }
            }
            0x3CE => {
                self.graphics_controller_index = value & 0x0F;
            }
            0x3CF => {
                if let Some(register) = self
                    .graphics_controller_registers
                    .get_mut(self.graphics_controller_index as usize)
                {
                    *register = value;
                }
            }
            0x3B4 | 0x3D4 => {
                if port == 0x3B4 && color_compat || port == 0x3D4 && !color_compat {
                    return;
                }
                self.crtc_index = value & 0x1F;
            }
            0x3B5 | 0x3D5 => {
                if port == 0x3B5 && color_compat || port == 0x3D5 && !color_compat {
                    return;
                }
                // Write protection
                if self.is_crtc_write_protected() {
                    if matches!(self.crtc_index, 0x00..=0x06) {
                        return;
                    } else if self.crtc_index == 0x07 {
                        // Only allow bit 4 to change
                        self.crtc_registers[0x07] =
                            (self.crtc_registers[0x07] & !0x10) | (value & 0x10);
                        return;
                    }
                }
                if let Some(register) = self.crtc_registers.get_mut(self.crtc_index as usize) {
                    *register = value;
                }
            }
            _ => {}
        }
    }

    pub(super) fn palette_color_to_rgb(&self, index: u8) -> [u8; 3] {
        if self.is_256_color_mode() {
            let colors = self.dac_palette[index as usize];
            let expand = |component| (component << 2) | (component >> 4);
            [expand(colors[0]), expand(colors[1]), expand(colors[2])]
        } else {
            // TODO: Use VGA colors instead
            super::cga_video::palette_color_to_rgb(index)
        }
    }

    fn is_256_color_mode(&self) -> bool {
        let color_shift = self.graphics_controller_registers[0x5] & 0x40 != 0;
        let chain4_addressing = self.sequencer_registers[0x4] & 0x8 != 0;
        color_shift && chain4_addressing
    }

    pub(super) fn render(&self, memory: &[u8], frame: &mut [u8]) {
        if self.is_256_color_mode() {
            self.render_pixels(memory, frame)
        } else {
            self.render_text(memory, frame)
        }
    }

    fn render_pixels(&self, memory: &[u8], frame: &mut [u8]) {
        for y in 0..200 {
            for x in 0..640 {
                frame[y * 640 + x] = memory[0xA0000 + y * 320 + x / 2];
            }
        }
    }

    fn render_text(&self, memory: &[u8], frame: &mut [u8]) {
        for row in 0..NUM_ROWS {
            for column in 0..NUM_COLUMNS {
                let text_byte = memory[VIDEO_ADDR_BASE + 2 * (row * NUM_COLUMNS + column)];
                let attributes = memory[VIDEO_ADDR_BASE + 2 * (row * NUM_COLUMNS + column) + 1];
                let offset = usize::from(text_byte) * 8;
                let glyph = GLYPH_BYTES.get(offset..offset + 8).unwrap_or(&[0; 8]);

                let foreground = attributes & 0x0F;
                let background = (attributes >> 4) & 0x07;

                for gy in 0..GLYPH_HEIGHT {
                    for gx in 0..GLYPH_WIDTH {
                        let glyph_pixel = glyph[gy] & (0x80u8 >> gx) != 0;
                        let lit = glyph_pixel;
                        let x = column * GLYPH_WIDTH + gx;
                        let y = row * GLYPH_HEIGHT + gy;
                        let offset = y * NUM_COLUMNS * GLYPH_WIDTH + x;
                        frame[offset] = if lit { foreground } else { background };
                    }
                }
            }
        }
    }
}
