//! Viewport lock controls for tablet styluses (Galaxy Tab S8 S Pen & iPad Apple Pencil):
//! - Lock view twist angle to 0° or any custom degree (`-180°..=180°`, with quick presets).
//! - Lock zoom (`View::height`) to prevent accidental pinch/wheel zoom while still allowing pan.
//! - Lock full frame (`twist + height + center`) like clamping a drafting sheet.

use cadcraft_engine::View;

#[derive(Clone, Debug, Default)]
pub struct ViewportLock {
    pub lock_angle: bool,
    pub angle_deg: f32,
    pub lock_zoom: bool,
    pub locked_height: Option<f64>,
    pub lock_view: bool,
    pub locked_center: Option<(f64, f64)>,
    pub angle_popup: bool,
}

/// Wraps any finite degree value into `(-180.0, 180.0]`.
pub fn wrap_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut d = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if d <= -180.0 {
        d = 180.0;
    }
    if d == 0.0 { 0.0 } else { d }
}

impl ViewportLock {
    /// Parses initial lock flags from URL query (`?lock-angle=0`, `?lock-angle=30`, `?lock-zoom`, `?lock-view`).
    pub fn from_query(query: &str) -> Self {
        let mut lock = Self::default();
        for kv in query.trim_start_matches('?').split('&') {
            if kv == "lock-zoom" || kv == "lock-zoom=1" {
                lock.lock_zoom = true;
            } else if kv == "lock-view" || kv == "lock-view=1" {
                lock.lock_view = true;
            } else if kv == "lock-angle" {
                lock.lock_angle = true;
                lock.angle_deg = 0.0;
            } else if let Some(val) = kv.strip_prefix("lock-angle=")
                && let Ok(deg) = val.parse::<f32>()
                && deg.is_finite()
            {
                lock.lock_angle = true;
                lock.angle_deg = wrap_deg(deg);
            }
        }
        lock
    }

    pub fn blocks_zoom(&self) -> bool {
        self.lock_zoom || self.lock_view
    }

    /// Enforces active locks onto `view`, returning `true` if `view` was modified.
    pub fn enforce(&mut self, view: &mut View) -> bool {
        let before = *view;
        if self.lock_view {
            if !self.lock_angle {
                self.angle_deg = wrap_deg(view.twist.to_degrees() as f32);
                self.lock_angle = true;
            }
            let h = *self.locked_height.get_or_insert(view.height);
            let (cx, cy) = *self.locked_center.get_or_insert((view.center.x, view.center.y));
            view.twist = f64::from(wrap_deg(self.angle_deg)).to_radians();
            view.height = h;
            view.center.x = cx;
            view.center.y = cy;
            return *view != before;
        }
        self.locked_center = None;
        if self.lock_angle {
            view.twist = f64::from(wrap_deg(self.angle_deg)).to_radians();
        }
        if self.lock_zoom {
            let h = *self.locked_height.get_or_insert(view.height);
            view.height = h;
        } else {
            self.locked_height = None;
        }
        *view != before
    }

    #[cfg(target_arch = "wasm32")]
    pub fn draw_bar(&mut self, ctx: &egui::Context, current: Option<View>) {
        let active_fill = egui::Color32::from_rgb(16, 128, 96);
        let idle_fill = egui::Color32::from_rgba_unmultiplied(28, 33, 40, 225);
        let text_col = egui::Color32::from_rgb(235, 242, 248);

        egui::Area::new(egui::Id::unique("cadcraft_viewport_lock_bar"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgba_unmultiplied(16, 20, 25, 215))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let angle_label = if self.lock_angle {
                                format!("● {:.0}° ▾", wrap_deg(self.angle_deg))
                            } else {
                                let cur = current.map_or(0.0, |v| wrap_deg(v.twist.to_degrees() as f32));
                                format!("Góc {:.0}° ▾", cur)
                            };
                            let angle_btn = egui::Button::new(egui::RichText::new(angle_label).size(11.5).color(text_col))
                                .fill(if self.lock_angle { active_fill } else { idle_fill });
                            if ui.add(angle_btn).clicked() {
                                self.angle_popup = !self.angle_popup;
                            }

                            let zoom_label = if self.blocks_zoom() { "● Zoom" } else { "Zoom" };
                            let zoom_btn = egui::Button::new(egui::RichText::new(zoom_label).size(11.5).color(text_col))
                                .fill(if self.blocks_zoom() { active_fill } else { idle_fill });
                            if ui.add(zoom_btn).clicked() {
                                if self.lock_view {
                                    self.lock_view = false;
                                    self.locked_center = None;
                                }
                                self.lock_zoom = !self.lock_zoom;
                                self.locked_height = if self.lock_zoom { current.map(|v| v.height) } else { None };
                            }

                            let view_label = if self.lock_view { "● Khung" } else { "Khung" };
                            let view_btn = egui::Button::new(egui::RichText::new(view_label).size(11.5).color(text_col))
                                .fill(if self.lock_view { active_fill } else { idle_fill });
                            if ui.add(view_btn).clicked() {
                                self.lock_view = !self.lock_view;
                                if self.lock_view {
                                    if let Some(v) = current {
                                        self.lock_angle = true;
                                        self.angle_deg = wrap_deg(v.twist.to_degrees() as f32);
                                        self.lock_zoom = true;
                                        self.locked_height = Some(v.height);
                                        self.locked_center = Some((v.center.x, v.center.y));
                                    }
                                } else {
                                    self.locked_center = None;
                                }
                            }
                        });
                    });
            });

        if self.angle_popup {
            self.draw_angle_popup(ctx, current, text_col);
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn draw_angle_popup(&mut self, ctx: &egui::Context, current: Option<View>, text_col: egui::Color32) {
        egui::Area::new(egui::Id::unique("cadcraft_viewport_lock_angle_popup"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -70.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgba_unmultiplied(22, 26, 32, 245))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_width(210.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.lock_angle, egui::RichText::new("Khóa góc xoay").color(text_col));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("✕").clicked() {
                                    self.angle_popup = false;
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Góc:").color(text_col));
                            let resp = ui.add(egui::DragValue::new(&mut self.angle_deg).range(-180.0..=180.0).speed(1.0).suffix("°"));
                            if resp.changed() {
                                self.angle_deg = wrap_deg(self.angle_deg);
                                self.lock_angle = true;
                            }
                            if let Some(v) = current
                                && ui.small_button("Góc hiện tại").clicked()
                            {
                                self.angle_deg = wrap_deg(v.twist.to_degrees() as f32);
                                self.lock_angle = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for preset in [0.0_f32, -45.0, -30.0, -15.0, 15.0, 30.0, 45.0, 90.0] {
                                if ui.small_button(format!("{preset:.0}°")).clicked() {
                                    self.angle_deg = preset;
                                    self.lock_angle = true;
                                }
                            }
                        });
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::{ViewportLock, wrap_deg};
    use cadcraft_engine::View;

    #[test]
    fn parses_lock_query_flags() {
        let l = ViewportLock::from_query("?scale=0.95&lock-angle=30&lock-zoom");
        assert!(l.lock_angle);
        assert!((l.angle_deg - 30.0).abs() < 1e-5);
        assert!(l.lock_zoom);
        assert!(!l.lock_view);

        let v = ViewportLock::from_query("?lock-view");
        assert!(v.lock_view);
        assert!(v.blocks_zoom());
    }

    #[test]
    fn enforces_angle_zoom_and_full_view_locks() {
        let mut view = View::default();
        view.height = 100.0;
        view.center.x = 10.0;
        view.center.y = 20.0;
        view.twist = 0.2;

        let mut lock = ViewportLock::from_query("?lock-angle=45&lock-zoom");
        assert!(lock.enforce(&mut view));
        assert!((wrap_deg(view.twist.to_degrees() as f32) - 45.0).abs() < 1e-3);
        assert!((view.height - 100.0).abs() < 1e-6);

        // Simulated accidental pinch zoom & rotation revert; pan stays free.
        view.height = 250.0;
        view.twist = 1.1;
        view.center.x = 50.0;
        assert!(lock.enforce(&mut view));
        assert!((view.height - 100.0).abs() < 1e-6);
        assert!((view.center.x - 50.0).abs() < 1e-6);

        // Full frame lock freezes center too.
        lock.lock_view = true;
        lock.enforce(&mut view);
        view.center.x = 999.0;
        view.center.y = 888.0;
        assert!(lock.enforce(&mut view));
        assert!((view.center.x - 50.0).abs() < 1e-6);
        assert!((view.center.y - 20.0).abs() < 1e-6);
    }
}
