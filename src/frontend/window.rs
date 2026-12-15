use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use pixels::{Pixels, SurfaceTexture};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{CursorGrabMode, Window, WindowId},
};

use crate::machine::{KeyboardInputMode, Machine, MachineStepResult};
use cga_renderer::CgaRenderer;
use keyboard::{ModifierState, winit_to_bios_key_stroke, winit_to_pc_scan_code};

mod cga_renderer;
mod keyboard;

pub struct App<'a> {
    cga_renderer: Option<CgaRenderer>,
    cursor_over_display: bool,
    error: Option<anyhow::Error>,
    exit_code: Option<u8>,
    machine: &'a mut Machine,
    modifier_state: ModifierState,
    mouse_buttons: MouseButtons,
    mouse_captured: bool,
    mouse_remainder_x: f64,
    mouse_remainder_y: f64,
    next_frame: Instant,
    pixels: Option<Pixels<'static>>,
    indexed_frame: Vec<u8>,
    window: Option<Arc<Window>>,
    pacing_start: Instant,
    starting_cycles: u64,
}

const WIDTH: u32 = 640;
const CORRECTED_HEIGHT: u32 = 480;
const WINDOW_TITLE: &str = "Farcall";

const FRAME_INTERVAL: Duration = Duration::from_micros(16_700); // 60 Hz
const EXECUTION_BUDGET: Duration = Duration::from_millis(10);

const MOUSE_SENSITIVITY: f64 = 0.75;

#[derive(Default)]
struct MouseButtons {
    left: bool,
    right: bool,
    middle: bool,
}

impl App<'_> {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn capture_mouse(&mut self, window: &Window) {
        if window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
            return;
        }
        self.mouse_captured = true;
    }

    fn release_mouse(&mut self, window: &Window) {
        if self.mouse_captured {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            self.mouse_captured = false;
        }

        // Release all mouse buttons
        self.mouse_buttons = MouseButtons::default();
        self.machine.set_mouse_buttons(false, false, false);

        // Clear remainders
        self.mouse_remainder_x = 0.0;
        self.mouse_remainder_y = 0.0;
    }

    fn update_cursor_visibility(&self, window: &Window) {
        let hidden = self.mouse_captured
            || (self.machine.absolute_mouse_enabled()
                && self.cursor_over_display
                && window.has_focus());
        window.set_cursor_visible(!hidden);
    }
}

impl ApplicationHandler for App<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let result = (|| -> anyhow::Result<_> {
            let window = Arc::new(
                event_loop.create_window(
                    Window::default_attributes()
                        .with_title(WINDOW_TITLE)
                        .with_inner_size(LogicalSize::new(WIDTH, CORRECTED_HEIGHT))
                        .with_min_inner_size(LogicalSize::new(WIDTH, CORRECTED_HEIGHT)),
                )?,
            );
            let size = window.inner_size();
            let surface = SurfaceTexture::new(size.width, size.height, window.clone());
            let dimensions = self.machine.video_dimensions();
            let pixels = Pixels::new(dimensions.0 as u32, dimensions.1 as u32, surface)?;
            self.cga_renderer = Some(CgaRenderer::new(&pixels));
            Ok((window, pixels))
        })();
        match result {
            Ok((window, pixels)) => {
                self.window = Some(window.clone());
                window.set_title(WINDOW_TITLE);
                self.pixels = Some(pixels);
                self.pacing_start = Instant::now();
                self.starting_cycles = self.machine.total_elapsed_cycles();
            }
            Err(error) => {
                self.fail(event_loop, error);
                return;
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.clone() else {
            return;
        };
        if window.id() != id {
            return;
        }
        match event {
            WindowEvent::Resized(size) => {
                let pixels = self.pixels.as_mut().unwrap();
                // Minimized windows can report zero
                if size.width != 0
                    && size.height != 0
                    && let Err(error) = pixels.resize_surface(size.width, size.height)
                {
                    self.fail(event_loop, error.into());
                }
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let size = window.inner_size();
                if size.width == 0 || size.height == 0 {
                    return;
                }
                let deadline = Instant::now() + EXECUTION_BUDGET;

                let target_cycles = self.pacing_start.elapsed().as_nanos()
                    * u128::from(self.machine.cpu_hz())
                    / 1_000_000_000;

                // Step until exit, guest has caught up with real time, or execution deadline is reached
                while self.exit_code.is_none()
                    && u128::from(self.machine.total_elapsed_cycles() - self.starting_cycles)
                        < target_cycles
                    && Instant::now() < deadline
                {
                    match self.machine.step() {
                        Ok(MachineStepResult::Continue) => {}
                        Ok(MachineStepResult::WaitingForInput) => {
                            self.pacing_start = Instant::now();
                            self.starting_cycles = self.machine.total_elapsed_cycles();
                            break;
                        }
                        Ok(MachineStepResult::Exit(exit_code)) => {
                            self.exit_code = Some(exit_code);
                            break;
                        }
                        Err(error) => {
                            self.fail(event_loop, error.into());
                            return;
                        }
                    }
                }

                // If absolute mouse support has been enabled, release the mouse
                if self.mouse_captured && self.machine.absolute_mouse_enabled() {
                    self.release_mouse(&window);
                }

                self.update_cursor_visibility(&window);
                window.pre_present_notify();
                let pixels = self.pixels.as_mut().unwrap();

                // Check and resize dimensions, if they have changed
                let dimensions = self.machine.video_dimensions();
                let width = dimensions.0 as u32;
                let height = dimensions.1 as u32;
                self.indexed_frame.resize((width * height) as usize, 0);
                let texture_size = pixels.texture().size();
                if (texture_size.width, texture_size.height) != (width, height) {
                    if let Err(e) = pixels.resize_buffer(width, height) {
                        self.fail(event_loop, e.into());
                        return;
                    }
                    self.cga_renderer = Some(CgaRenderer::new(pixels));
                }

                // Render temporarily into memory and convert indexed colors to RGBA
                self.machine.render_video(&mut self.indexed_frame);
                let palette = self.machine.video_palette();
                for (color, rgba) in self
                    .indexed_frame
                    .iter()
                    .zip(pixels.frame_mut().chunks_exact_mut(4))
                {
                    rgba[..3].copy_from_slice(&palette[*color as usize]);
                    rgba[3] = 255;
                }

                if let Err(error) = pixels.render_with(|encoder, render_target, _context| {
                    let margin = (12.0 * window.scale_factor()) as f32;
                    self.cga_renderer.as_ref().unwrap().render(
                        encoder,
                        render_target,
                        size.width,
                        size.height,
                        margin,
                    )
                }) {
                    self.fail(event_loop, error.into());
                }
            }
            WindowEvent::KeyboardInput {
                device_id: _,
                event,
                is_synthetic,
            } => {
                // Check for mouse release shortcut
                if event.physical_key == PhysicalKey::Code(KeyCode::SuperRight)
                    && event.state == ElementState::Pressed
                    && self.mouse_captured
                {
                    self.release_mouse(&window);
                    return;
                }

                if self.machine.keyboard_input_mode() == KeyboardInputMode::PcHardware {
                    if let PhysicalKey::Code(code) = event.physical_key {
                        if let Some(scan_code) = winit_to_pc_scan_code(code) {
                            // Directly send the raw key to the machine
                            self.machine.enqueue_pc_keyboard_event(
                                scan_code,
                                event.state == ElementState::Pressed,
                            );
                        }
                    }
                    return;
                }

                if is_synthetic || event.state != ElementState::Pressed {
                    return;
                }
                if let PhysicalKey::Code(code) = event.physical_key {
                    let key = winit_to_bios_key_stroke(code, event.text, &self.modifier_state);
                    if let Some(key) = key {
                        self.machine.enqueue_bios_keystroke(key);
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let size = window.inner_size();
                let margin = (12.0 * window.scale_factor()) as f32;
                let (x, y, width, height) = cga_renderer::viewport(size.width, size.height, margin);
                self.cursor_over_display = (x as f64..(x + width) as f64).contains(&position.x)
                    && (y as f64..(y + height) as f64).contains(&position.y);
                let normalized_x = ((position.x - x as f64) / width as f64).clamp(0.0, 1.0);
                let normalized_y = ((position.y - y as f64) / height as f64).clamp(0.0, 1.0);
                self.machine.set_mouse_position(
                    (normalized_x * u16::MAX as f64).round() as u16,
                    (normalized_y * u16::MAX as f64).round() as u16,
                );
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_over_display = false;
                if self.mouse_captured {
                    self.release_mouse(&window);
                }
                self.update_cursor_visibility(&window);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;

                // Capture mouse on left button click
                if !self.mouse_captured && !self.machine.absolute_mouse_enabled() {
                    if pressed && button == MouseButton::Left {
                        self.capture_mouse(&window);
                    }
                    return;
                }

                match button {
                    MouseButton::Left => self.mouse_buttons.left = pressed,
                    MouseButton::Right => self.mouse_buttons.right = pressed,
                    MouseButton::Middle => self.mouse_buttons.middle = pressed,
                    _ => return,
                }
                self.machine.set_mouse_buttons(
                    self.mouse_buttons.left,
                    self.mouse_buttons.right,
                    self.mouse_buttons.middle,
                );
            }
            WindowEvent::Focused(false) => {
                self.release_mouse(&window);
                self.update_cursor_visibility(&window);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                self.modifier_state.shift = state.shift_key();
                self.modifier_state.ctrl = state.control_key();
                self.modifier_state.alt = state.alt_key();
            }
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::DroppedFile(path) => {
                // Insert the dropped disk image into drive A
                let Ok(bytes) = std::fs::read(&path) else {
                    eprintln!("Unable to read disk image at path {}", path.display());
                    return;
                };
                if let Err(err) = self.machine.replace_floppy(0, bytes) {
                    eprintln!("Failed to insert disk image: {err}");
                    return;
                }
                eprintln!("Inserted {} into drive A", path.display());
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if !self.mouse_captured {
            return;
        }
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            self.mouse_remainder_x += dx * MOUSE_SENSITIVITY;
            self.mouse_remainder_y += dy * MOUSE_SENSITIVITY;
            self.machine.move_mouse_by(
                self.mouse_remainder_x.trunc() as i16,
                (-self.mouse_remainder_y).trunc() as i16,
            );
            self.mouse_remainder_x = self.mouse_remainder_x.fract();
            self.mouse_remainder_y = self.mouse_remainder_y.fract();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if Instant::now() >= self.next_frame {
            if let Some(window) = &self.window {
                window.request_redraw();
            }
            self.next_frame = Instant::now() + FRAME_INTERVAL;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

pub(crate) fn run(machine: &mut Machine) -> anyhow::Result<u8> {
    let event_loop = EventLoop::new()?;
    let mut app = App {
        machine,
        pixels: None,
        window: None,
        error: None,
        next_frame: Instant::now(),
        exit_code: None,
        modifier_state: ModifierState {
            shift: false,
            ctrl: false,
            alt: false,
        },
        cursor_over_display: false,
        mouse_buttons: MouseButtons::default(),
        mouse_captured: false,
        mouse_remainder_x: 0.0,
        mouse_remainder_y: 0.0,
        cga_renderer: None,
        indexed_frame: Vec::new(),
        pacing_start: Instant::now(),
        starting_cycles: 0,
    };
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(error) => Err(error),
        None => Ok(app.exit_code.unwrap_or(0)),
    }
}
