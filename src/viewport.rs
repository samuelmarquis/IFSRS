use nalgebra::Vector3;
use eframe::emath;
use eframe::emath::{Pos2, pos2, Rect, Vec2, vec2};
use eframe::epaint::{Color32, TextureId};
use egui::{PointerButton, Sense, Ui};
use egui::load::SizedTexture;
use std::collections::HashMap;

/// Per-frame navigation intents gathered from the viewport widget, consumed
/// by app.rs to drive the camera. Interaction scheme ported from IFSRenderer:
///   left drag   = yaw/pitch look
///   middle drag = orbit around the focus point
///   right drag  = roll (angular) + field-of-view (radial)
///   scroll      = focus distance
///   WASD/QE     = translate
pub struct Viewport{
    /// left-drag delta in points
    pub(crate) drag_delta: Vec2,
    /// middle-drag delta in points
    pub(crate) orbit_delta: Vec2,
    /// right-drag angular component around the viewport center
    pub(crate) roll_delta: f32,
    /// right-drag radial component: multiplier on the field of view
    pub(crate) fov_scale: f32,
    /// scroll wheel movement in "lines"
    pub(crate) scroll_lines: f32,
    pub(crate) camera_target: Vector3<f32>,
    pub(crate) pos_delta: Vector3<f64>,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pos_delta_map: HashMap<egui::Key, Vector3<f64>>
}

impl Default for Viewport {
    fn default() -> Self {
        let mut pos_delta_map: HashMap<egui::Key, Vector3<f64>> = HashMap::new();
        pos_delta_map.insert(egui::Key::W, Vector3::new( 0.0,  0.0,  1.0)); // forward
        pos_delta_map.insert(egui::Key::S, Vector3::new( 0.0,  0.0, -1.0)); // back
        pos_delta_map.insert(egui::Key::A, Vector3::new(-1.0,  0.0,  0.0)); // left
        pos_delta_map.insert(egui::Key::D, Vector3::new( 1.0,  0.0,  0.0)); // right
        pos_delta_map.insert(egui::Key::Q, Vector3::new( 0.0, -1.0,  0.0)); // down
        pos_delta_map.insert(egui::Key::E, Vector3::new( 0.0,  1.0,  0.0)); // up
        Self {
            drag_delta: vec2(0.0,0.0),
            orbit_delta: vec2(0.0,0.0),
            roll_delta: 0.0,
            fov_scale: 1.0,
            scroll_lines: 0.0,
            pos_delta: Vector3::new(0.0, 0.0, 0.0), // origin
            camera_target: Vector3::new(1.0, 0.0, 0.0), //looking in the X direction (I hope)
            width: 1.0,
            height: 1.0,
            pos_delta_map
        }
    }
}



impl Viewport {
    pub fn ui_content(&mut self, ui: &mut Ui, tex: TextureId) -> egui::Response {
        let speed_scale = 0.01;
        self.drag_delta = vec2(0.0,0.0);
        self.orbit_delta = vec2(0.0,0.0);
        self.roll_delta = 0.0;
        self.fov_scale = 1.0;
        self.scroll_lines = 0.0;
        self.pos_delta = Vector3::new(0.0, 0.0, 0.0);

        let (response, painter) =
            ui.allocate_painter(Vec2::new(ui.available_width(), ui.available_height()), Sense::drag());
        let rect = response.rect;
        painter.image(tex, rect, Rect::from_min_max(pos2(0.0,0.0), pos2(1.0,1.0)), Color32::WHITE);

        self.width = rect.width();
        self.height = rect.height();

        if response.dragged_by(PointerButton::Primary) {
            self.drag_delta = response.drag_delta();
        } else if response.dragged_by(PointerButton::Middle) {
            self.orbit_delta = response.drag_delta();
        } else if response.dragged_by(PointerButton::Secondary) {
            // angular motion around the viewport center rolls the camera,
            // radial motion scales the field of view (IFSRenderer's scheme)
            if let Some(pos) = response.interact_pointer_pos() {
                let delta = response.drag_delta();
                let center = rect.center();
                let last = pos - delta;
                let last_offset = last - center;
                let cur_offset = pos - center;
                if last_offset.length() > 1.0 {
                    let last_dir = last_offset.normalized();
                    self.roll_delta = last_dir.x * delta.y - last_dir.y * delta.x;
                    if cur_offset.length() > 1.0 {
                        self.fov_scale = last_offset.length() / cur_offset.length();
                    }
                }
            }
        }

        if response.hovered() {
            // ~40 points per detent is close to one classic wheel "line"
            self.scroll_lines = ui.input(|i| i.smooth_scroll_delta.y) / 40.0;
        }

        let x = ui.input(|state| state.keys_down.clone() );

        for key in x {
            if let Some(delta) = self.pos_delta_map.get(&key) {
                self.pos_delta += *delta;
            }
        }
        if self.pos_delta != Vector3::new(0.0, 0.0, 0.0) {
            self.pos_delta.normalize_mut();
        }
        self.pos_delta *= speed_scale;
        response
    }
}
