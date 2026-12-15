use std::ops::Range;

#[cfg(test)]
mod tests;

const NUM_COLUMNS: usize = 80;
const NUM_ROWS: usize = 25;
const GLYPH_WIDTH: usize = 8;
const GLYPH_HEIGHT: usize = 16;
/// The width of each text cell; cf. GLYPH_WIDTH (the width of the glyph only)
const CELL_WIDTH: usize = 9;

pub(crate) struct VgaVideo {
    attribute_controller_index: u8,
    attribute_controller_registers: [u8; 21],
    attribute_controller_state: AttributeControllerState,
    crtc_index: u8,
    crtc_registers: [u8; 25],
    dac_palette: [[u8; 3]; 256],
    dac_component_pos: u8,
    dac_mask: u8,
    dac_mode: DacMode,
    dac_pending_triplet: [u8; 3],
    dac_read_index: u8,
    dac_write_index: u8,
    graphics_index: u8,
    graphics_registers: [u8; 9],
    latches: [u8; 4],
    misc_output: u8,
    palette_address_source: bool,
    planes: Box<[[u8; 0x10000]; 4]>,
    sequencer_registers: [u8; 5],
    selected_sequence_register: u8,
    input_status_register_1: u8,
}

enum AttributeControllerState {
    ExpectIndex,
    ExpectValue,
}

enum DacMode {
    Read,
    Write,
}

impl VgaVideo {
    pub(super) fn new() -> Self {
        Self {
            attribute_controller_index: 0,
            attribute_controller_registers: [0; 21],
            attribute_controller_state: AttributeControllerState::ExpectIndex,
            crtc_index: 0,
            crtc_registers: [0; 25],
            dac_mask: 0xFF,
            dac_palette: [[0; 3]; 256],
            dac_component_pos: 0,
            dac_mode: DacMode::Write,
            dac_pending_triplet: [0; 3],
            dac_read_index: 0,
            dac_write_index: 0,
            graphics_index: 0,
            graphics_registers: [0; 9],
            latches: [0; 4],
            misc_output: 0,
            palette_address_source: false,
            planes: Box::new([[0; 0x10000]; 4]),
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
            0x3C6 => self.dac_mask,
            0x3C7 => match self.dac_mode {
                DacMode::Read => 0x03,
                DacMode::Write => 0x00,
            },
            0x3C8 => self.dac_write_index,
            0x3C9 => {
                let component =
                    self.dac_palette[self.dac_read_index as usize][self.dac_component_pos as usize];
                self.dac_component_pos += 1;
                if self.dac_component_pos == 3 {
                    self.dac_component_pos = 0;
                    self.dac_read_index = self.dac_read_index.wrapping_add(1);
                }
                component
            }
            0x3CC => self.misc_output,
            0x3CE => self.graphics_index,
            0x3CF => {
                if let Some(value) = self.graphics_registers.get(self.graphics_index as usize) {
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
            0x3C6 => self.dac_mask = value,
            0x3C7 => {
                self.dac_read_index = value;
                self.dac_component_pos = 0;
                self.dac_mode = DacMode::Read;
            }
            0x3C8 => {
                // Select the palette entry and restart at red
                self.dac_write_index = value;
                self.dac_component_pos = 0;
                self.dac_pending_triplet = [0, 0, 0];
                self.dac_mode = DacMode::Write;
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
                self.graphics_index = value & 0x0F;
            }
            0x3CF => {
                if let Some(register) = self
                    .graphics_registers
                    .get_mut(self.graphics_index as usize)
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
        let dac_index = if self.is_256_color_mode() {
            index
        } else {
            self.attribute_dac_index(index)
        };
        let dac_index = dac_index & self.dac_mask;

        let colors = self.dac_palette[dac_index as usize];
        let expand = |component| (component << 2) | (component >> 4);
        [expand(colors[0]), expand(colors[1]), expand(colors[2])]
    }

    fn attribute_dac_index(&self, index: u8) -> u8 {
        let index = usize::from(index & self.attribute_controller_registers[0x12] & 0x0F);
        let mut result = self.attribute_controller_registers[index];
        if self.attribute_controller_registers[0x10] & 0x80 != 0 {
            result = (result & !0x30) | ((self.attribute_controller_registers[0x14] & 0x03) << 4)
        }
        result = (result & !0xC0) | ((self.attribute_controller_registers[0x14] & 0xC) << 4);
        result as u8
    }

    fn write_memory_byte(&mut self, offset: u16, value: u8, map_mask: u8) {
        let write_mode = self.graphics_registers[5] & 3;
        let rotate_count = self.graphics_registers[3] & 7;
        let rotated_value = value.rotate_right(u32::from(rotate_count));
        for plane in 0..4 {
            if map_mask & (1 << plane) == 0 {
                continue;
            }
            self.planes[plane][offset as usize] = match write_mode {
                0 | 2 | 3 => {
                    let data = match write_mode {
                        0 => {
                            let set_reset = self.graphics_registers[0] & (1 << plane);
                            let enable_set_reset = self.graphics_registers[1] & (1 << plane);
                            if enable_set_reset == 0 {
                                rotated_value
                            } else {
                                expand_bit(set_reset)
                            }
                        }
                        2 => expand_bit(value & (1 << plane)),
                        // Expand set-reset
                        3 => expand_bit(self.graphics_registers[0] & (1 << plane)),
                        _ => unreachable!(),
                    };

                    // Apply logical operation
                    let op = (self.graphics_registers[3] >> 3) & 3;
                    let latch = self.latches[plane];
                    let result = match op {
                        0 => data,
                        1 => data & latch,
                        2 => data | latch,
                        _ => data ^ latch,
                    };

                    // Apply bit mask
                    let bit_mask = if write_mode == 3 {
                        rotated_value & self.graphics_registers[8]
                    } else {
                        self.graphics_registers[8]
                    };
                    (result & bit_mask) | (latch & !bit_mask)
                }
                1 => self.latches[plane],
                _ => unreachable!(),
            };
        }
    }

    fn read_memory_byte(&mut self, offset: u16, read_plane: usize) -> u8 {
        for plane in 0..4 {
            let byte = self.planes[plane][offset as usize];
            self.latches[plane] = byte;
        }

        let read_mode = self.graphics_registers[5] & (1 << 3);
        if read_mode == 0 {
            self.latches[read_plane]
        } else {
            // Read Mode 1
            let mut result = 0xFF;
            for plane in 0..4 {
                let color_dont_care = self.graphics_registers[7] & (1 << plane);
                if color_dont_care == 0 {
                    continue;
                }
                let color_compare = self.graphics_registers[2] & (1 << plane);
                if color_compare != 0 {
                    // AND the result with self.latches[plane]
                    result &= self.latches[plane];
                } else {
                    // AND the result with !self.latches[plane]
                    result &= !self.latches[plane];
                }
            }
            result
        }
    }

    fn memory_window(&self) -> Range<usize> {
        let selection = (self.graphics_registers[0x06] >> 2) & 0b11;
        match selection {
            0b00 => 0xA0000..0xC0000,
            0b01 => 0xA0000..0xB0000,
            0b10 => 0xB0000..0xB8000,
            _ => 0xB8000..0xC0000,
        }
    }

    fn memory_offset(&self, address: usize) -> Option<usize> {
        // RAM Enable check
        if self.misc_output & 0x02 == 0 {
            return None;
        }
        let window = self.memory_window();
        if address < window.start || address >= window.end {
            return None;
        }
        Some(address - window.start)
    }

    fn plane_offset(&self, offset: usize) -> u16 {
        let chain4 = self.sequencer_registers[4] & 0x08 != 0;
        if chain4 {
            (offset & 0xFFFC) as u16
        } else if self.graphics_registers[6] & 0x0E == 0x02 {
            // Odd-Even Access with 128 KiB window
            ((offset & 0xFFFE) | ((offset >> 16) & 1)) as u16
        } else if self.graphics_registers[6] & 0x02 != 0 {
            // Default text-mode page in smaller windows
            (offset & 0xFFFE) as u16
        } else {
            (offset & 0xFFFF) as u16
        }
    }

    pub(crate) fn read_memory(&mut self, address: usize) -> u8 {
        let chain4 = self.sequencer_registers[4] & 0x08 != 0;
        match self.memory_offset(address) {
            None => 0xFF,
            Some(offset) => {
                let read_plane = if chain4 {
                    offset & 3
                } else if self.graphics_registers[5] & 0x10 != 0 {
                    ((self.graphics_registers[4] & 2) as usize) | (offset & 1)
                } else {
                    (self.graphics_registers[4] & 3) as usize
                };
                let plane_offset = self.plane_offset(offset);
                self.read_memory_byte(plane_offset, read_plane)
            }
        }
    }

    pub(crate) fn write_memory(&mut self, address: usize, value: u8) {
        let chain4 = self.sequencer_registers[4] & 0x08 != 0;
        match self.memory_offset(address) {
            None => {}
            Some(offset) => {
                let mut map_mask = self.sequencer_registers[2];
                if chain4 {
                    map_mask &= 1 << (offset & 3);
                } else if self.sequencer_registers[4] & 0x04 == 0 {
                    map_mask &= if offset & 1 == 0 { 0x05 } else { 0x0A };
                }
                let plane_offset = self.plane_offset(offset);
                self.write_memory_byte(plane_offset, value, map_mask)
            }
        }
    }

    fn is_256_color_mode(&self) -> bool {
        let color_shift = self.graphics_registers[0x5] & 0x40 != 0;
        let chain4_addressing = self.sequencer_registers[0x4] & 0x8 != 0;
        color_shift && chain4_addressing
    }

    pub(super) fn render(&self, frame: &mut [u8]) {
        if self.is_256_color_mode() {
            self.render_13h(frame)
        } else if self.is_16_color_planar_mode() {
            self.render_16_color_planar(frame)
        } else {
            self.render_text(frame)
        }
    }

    fn planar_16_color_pixel(&self, x: usize, y: usize) -> u8 {
        let offset = y * self.crtc_stride() + x / 8;
        let offset = (offset as u16).wrapping_add(self.start_address()) as usize;
        let mask = 0x80 >> (x & 7);
        let mut color_index = 0;
        for plane in 0..4 {
            if self.planes[plane][offset] & mask != 0 {
                color_index |= 1 << plane;
            }
        }
        color_index
    }

    /// Renders 16 colors planar graphics
    fn render_16_color_planar(&self, frame: &mut [u8]) {
        let width = self.horizontal_display_pixels();
        let height = self.vertical_display_lines();
        for y in 0..height {
            for x in 0..width {
                frame[y * width + x] = self.planar_16_color_pixel(x, y);
            }
        }
    }

    fn is_16_color_planar_mode(&self) -> bool {
        let graphics_6_0 = self.graphics_registers[6] & 0x1;
        let graphics_5_56 = self.graphics_registers[5] & 0x60;
        let sequencer_1_0 = self.sequencer_registers[1] & 0x1;

        graphics_6_0 != 0
            && graphics_5_56 == 0
            && sequencer_1_0 != 0
            && matches!(
                (
                    self.horizontal_display_pixels(),
                    self.vertical_display_lines()
                ),
                (640, 480) | (800, 600)
            )
    }

    fn vertical_display_lines(&self) -> usize {
        let crtc_12 = self.crtc_registers[0x12] as usize;
        let crtc_7_1 = usize::from(self.crtc_registers[7] & 0x2) << 7;
        let crtc_7_6 = usize::from(self.crtc_registers[7] & 0x40) << 3;
        (crtc_12 | crtc_7_1 | crtc_7_6) + 1
    }

    fn horizontal_display_pixels(&self) -> usize {
        (self.crtc_registers[1] as usize + 1) * 8
    }

    fn start_address(&self) -> u16 {
        u16::from_le_bytes([self.crtc_registers[0x0D], self.crtc_registers[0x0C]])
    }

    fn crtc_stride(&self) -> usize {
        self.crtc_registers[0x13] as usize * 2
    }

    pub(super) fn dimensions(&self) -> (usize, usize) {
        if self.is_16_color_planar_mode() {
            (
                self.horizontal_display_pixels(),
                self.vertical_display_lines(),
            )
        } else if self.is_256_color_mode() {
            (640, 200)
        } else {
            // Text
            (NUM_COLUMNS * CELL_WIDTH, NUM_ROWS * GLYPH_HEIGHT)
        }
    }

    /// Mode 13h: 320x200, 256 colors VGA
    fn render_13h(&self, frame: &mut [u8]) {
        for y in 0..200 {
            for x in 0..640 {
                let offset = (self.start_address() as usize + y * self.crtc_stride()) * 4 + x / 2;
                let plane = offset & 3;
                let plane_offset = offset & 0xFFFC;
                frame[y * 640 + x] = self.planes[plane][plane_offset];
            }
        }
    }

    /// Translates a cell into an absolute plane offset, including wrapping
    fn text_cell(&self, cell: usize) -> (u8, u8) {
        let offset = self
            .start_address()
            .wrapping_add(cell as u16)
            .wrapping_mul(2) as usize;
        (self.planes[0][offset], self.planes[1][offset])
    }

    fn text_glyph(&self, character: u8) -> &[u8] {
        let offset = usize::from(character) * 32;
        &self.planes[2][offset..offset + 32]
    }

    fn render_text(&self, frame: &mut [u8]) {
        for row in 0..NUM_ROWS {
            for column in 0..NUM_COLUMNS {
                let cell = row * self.crtc_stride() + column;
                let (text_byte, attributes) = self.text_cell(cell);
                let glyph = self.text_glyph(text_byte);
                let duplicate_ninth = self.attribute_controller_registers[0x10] & 0x04 != 0
                    && (0xC0..=0xDF).contains(&text_byte);

                let foreground = attributes & 0x0F;
                let background = (attributes >> 4) & 0x07;

                for gy in 0..GLYPH_HEIGHT {
                    for gx in 0..CELL_WIDTH {
                        let lit = if gx < GLYPH_WIDTH {
                            glyph[gy] & (0x80u8 >> gx) != 0
                        } else if duplicate_ninth {
                            glyph[gy] & 0x1 != 0
                        } else {
                            false
                        };
                        let x = column * CELL_WIDTH + gx;
                        let y = row * GLYPH_HEIGHT + gy;
                        let offset = y * NUM_COLUMNS * CELL_WIDTH + x;
                        frame[offset] = if lit { foreground } else { background };
                    }
                }
            }
        }
    }
}

fn expand_bit(bit: u8) -> u8 {
    if bit == 0 { 0x00 } else { 0xFF }
}
