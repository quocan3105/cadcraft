//! The tablet bar's frame: it floats over the drawing, below the view's name, and never leaves the drawing area, so it
//! covers no command line, palette or menu. Its grip moves it to any other place there and its arrow folds it. The host
//! says what is on it.

use egui::{Align2, Area, AreaState, Color32, Context, Id, Order, Pos2, Rect, Response, RichText, Sense, Ui, Vec2, pos2, vec2};

const BACKGROUND: Color32 = Color32::from_rgba_premultiplied(15, 18, 22, 225);
pub(crate) const TEXT: Color32 = Color32::from_rgb(235, 242, 248);
const IDLE: Color32 = Color32::from_rgb(34, 40, 48);
const ACTIVE: Color32 = Color32::from_rgb(16, 128, 96);

/// The room left between the bar and the drawing area's edges, in points.
const MARGIN: f32 = 8.0;
/// Large enough for a finger.
const BUTTON: Vec2 = vec2(34.0, 30.0);
/// The interface's size: at first, at least and at most.
const SCALE: (f32, f32, f32) = (0.95, 0.75, 1.5);

/// What the bar remembers from one run to the next.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bar {
    /// Its top left corner, from the drawing area's.
    at: Vec2,
    folded: bool,
    /// The interface's size.
    scale: f32,
}

impl Default for Bar {
    fn default() -> Self {
        // Below "Top | 2D Wireframe".
        Self { at: vec2(MARGIN, 34.0), folded: false, scale: SCALE.0 }
    }
}

/// `at`, moved as little as a bar of `size` needs to be inside `area`.
fn kept_inside(at: Vec2, size: Vec2, area: Rect) -> Vec2 {
    let right = (area.width() - size.x - MARGIN).max(MARGIN);
    let bottom = (area.height() - size.y - MARGIN).max(MARGIN);
    vec2(at.x.clamp(MARGIN, right), at.y.clamp(MARGIN, bottom))
}

impl Bar {
    /// For the host's storage.
    pub(crate) fn json(&self) -> String {
        serde_json::json!({ "at": [self.at.x, self.at.y], "folded": self.folded, "scale": self.scale }).to_string()
    }

    /// What [`Self::json`] wrote; what cannot be read is as at first.
    pub(crate) fn from_json(json: &str) -> Self {
        let saved = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
        let number = |value: Option<&serde_json::Value>| value.and_then(serde_json::Value::as_f64).map(|n| n as f32);
        let mut bar = Self::default();
        let at = saved.get("at");
        if let Some((x, y)) = number(at.and_then(|at| at.get(0))).zip(number(at.and_then(|at| at.get(1)))) {
            bar.at = vec2(x, y);
        }
        bar.folded = saved.get("folded").and_then(serde_json::Value::as_bool).unwrap_or(false);
        bar.scale = number(saved.get("scale")).map_or(bar.scale, |scale| scale.clamp(SCALE.1, SCALE.2));
        bar
    }

    pub(crate) fn scale(&self) -> f32 {
        self.scale
    }

    /// Makes the interface larger or smaller by `step`.
    pub(crate) fn rescale(&mut self, step: f32) {
        self.scale = (self.scale + step).clamp(SCALE.1, SCALE.2);
    }

    /// Draws the bar over `drawing` and returns its place. `buttons` draws what is on it, told whether it is folded.
    pub(crate) fn show(&mut self, ctx: &Context, drawing: Rect, buttons: impl FnOnce(&mut Ui, bool)) -> Rect {
        let id = Id::unique("cadcraft_android_bar");
        // The place asked for stays as it is while the drawing area is too small for it.
        let drawn = AreaState::load(ctx, id).and_then(|state| state.size);
        let at = drawn.map_or(self.at, |size| kept_inside(self.at, size, drawing));
        let area = Area::new(id).order(Order::Foreground).fixed_pos(drawing.left_top() + at).constrain_to(drawing);
        let bar = area.show(ctx, |ui| {
            // Rows of buttons where there is no room for one. The area alone would keep the last frame's width.
            ui.set_max_width((drawing.width() - 2.0 * MARGIN).max(80.0));
            egui::Frame::NONE.fill(BACKGROUND).corner_radius(8).inner_margin(4).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    let grip = grip(ui);
                    if grip.dragged() {
                        self.at = at + grip.drag_delta();
                        ui.ctx().request_repaint();
                    }
                    if grip.drag_stopped() {
                        self.at = at;
                    }
                    if fold_button(ui, self.folded).clicked() {
                        self.folded = !self.folded;
                    }
                    buttons(ui, self.folded);
                });
            });
        });
        bar.response.rect
    }
}

/// A button of the bar; `on`: a switch that is on.
pub(crate) fn button(ui: &mut Ui, text: &str, on: bool) -> bool {
    let text = RichText::new(text).size(12.5).color(TEXT);
    ui.add(egui::Button::new(text).fill(if on { ACTIVE } else { IDLE }).min_size(BUTTON)).clicked()
}

/// An area of `height` right below `bar`, or right above it where there is no room below.
fn beside(id: &'static str, drawing: Rect, bar: Rect, height: f32) -> Area {
    let below = bar.bottom() + MARGIN + height <= drawing.bottom();
    let (pivot, y) = if below { (Align2::LEFT_TOP, bar.bottom() + 4.0) } else { (Align2::LEFT_BOTTOM, bar.top() - 4.0) };
    Area::new(Id::unique(id)).order(Order::Foreground).pivot(pivot).fixed_pos(pos2(bar.left(), y)).constrain_to(drawing)
}

/// A panel of the bar's.
pub(crate) fn popup(ctx: &Context, drawing: Rect, bar: Rect, height: f32, add: impl FnOnce(&mut Ui)) {
    let area = beside("cadcraft_android_angle_popup", drawing, bar, height);
    area.show(ctx, |ui| egui::Frame::NONE.fill(BACKGROUND).corner_radius(8).inner_margin(8).show(ui, add));
}

/// The frame counter's line. Returns its place.
pub(crate) fn counter(ctx: &Context, drawing: Rect, bar: Rect, text: String) -> Rect {
    let area = beside("cadcraft_android_perf", drawing, bar, 28.0).interactable(false);
    let shown = area.show(ctx, |ui| {
        egui::Frame::NONE.fill(BACKGROUND).corner_radius(6).inner_margin(6).show(ui, |ui| {
            // In one line: the area alone would wrap it at the width of the last frame's text.
            ui.add(egui::Label::new(RichText::new(text).monospace().size(11.0).color(Color32::from_rgb(90, 232, 175))).extend());
        });
    });
    shown.response.rect
}

/// The dots at the bar's left end, which move it.
fn grip(ui: &mut Ui) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(22.0, BUTTON.y), Sense::drag());
    let color = if response.hovered() || response.dragged() { TEXT } else { TEXT.gamma_multiply(0.55) };
    for (column, row) in [(-1.0, -1.0), (-1.0, 0.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 0.0), (1.0, 1.0)] {
        ui.painter().circle_filled(rect.center() + vec2(column * 3.0, row * 6.0), 1.5, color);
    }
    response.on_hover_cursor(egui::CursorIcon::Grab)
}

/// The arrow is drawn: not every interface font holds one.
fn fold_button(ui: &mut Ui, folded: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(BUTTON, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Fold or unfold the bar"));
    ui.painter().rect_filled(rect, 5.0, IDLE);
    let towards = if folded { 1.0 } else { -1.0 };
    let corner = |x: f32, y: f32| -> Pos2 { rect.center() + vec2(x * towards, y) };
    ui.painter().add(egui::Shape::convex_polygon(vec![corner(4.0, 0.0), corner(-3.0, 6.0), corner(-3.0, -6.0)], TEXT, egui::Stroke::NONE));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton};

    /// Where the bar is after a frame for each of `events`. The counter's line is in one row beside it.
    fn drawn(ctx: &Context, bar: &mut Bar, drawing: Rect, events: Vec<Vec<Event>>) -> Rect {
        let (mut place, mut line) = (Rect::NOTHING, Rect::NOTHING);
        for events in events {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 750.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                place = bar.show(ui.ctx(), drawing, |ui, folded| {
                    let labels = ["Esc", "Enter", "Keys", "Open", "Lock 30 deg", "Zoom", "Frame", "UI-", "UI+", "FPS"];
                    for label in labels.iter().take(if folded { 3 } else { labels.len() }) {
                        button(ui, label, false);
                    }
                });
                line = counter(ui.ctx(), drawing, place, "120 fps, 8.3 ms, in one row".into());
                popup(ui.ctx(), drawing, place.union(line), 100.0, |ui| {
                    ui.label("angle");
                });
            });
            out.textures_delta.clear();
        }
        // In an area's first frame, which is not shown, egui only measures it: what counts is the last one.
        assert!(line.height() < 40.0 && !line.shrink(1.0).intersects(place), "{line:?} {place:?}");
        place
    }

    fn still() -> Vec<Vec<Event>> {
        vec![vec![]; 4]
    }

    fn press(pos: Pos2, pressed: bool) -> Vec<Event> {
        vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]
    }

    const WIDE: Rect = Rect { min: pos2(50.0, 60.0), max: pos2(1150.0, 700.0) };

    #[test]
    fn the_bar_stays_over_the_drawing_in_one_row_or_more() {
        let narrow = Rect::from_min_max(WIDE.min, pos2(300.0, 700.0));
        let ctx = Context::default();
        let row = drawn(&ctx, &mut Bar::default(), WIDE, still());
        assert!(WIDE.contains_rect(row) && row.height() < 50.0, "{row:?}");
        let rows = drawn(&ctx, &mut Bar::default(), narrow, still());
        assert!(narrow.contains_rect(rows) && rows.height() > row.height(), "{rows:?}");
        assert_eq!(drawn(&ctx, &mut Bar::default(), WIDE, still()).size(), row.size());
    }

    #[test]
    fn the_grip_moves_the_bar_but_not_off_the_drawing_and_the_place_is_kept() {
        let (ctx, mut bar) = (Context::default(), Bar::default());
        let before = drawn(&ctx, &mut bar, WIDE, still());
        let grip = pos2(before.left() + 14.0, before.center().y);
        let to = |x, y| vec![Event::PointerMoved(grip + vec2(x, y))];
        let moved = drawn(&ctx, &mut bar, WIDE, vec![to(0.0, 0.0), press(grip, true), to(40.0, 60.0), to(100.0, 200.0), vec![]]);
        assert!(moved.top() > before.top() + 100.0 && moved.left() > before.left() + 50.0, "{before:?} {moved:?}");
        let off = drawn(&ctx, &mut bar, WIDE, vec![to(-900.0, 900.0), press(grip + vec2(-900.0, 900.0), false), vec![], vec![]]);
        assert!(WIDE.contains_rect(off), "{off:?}");
        assert_eq!(drawn(&Context::default(), &mut Bar::from_json(&bar.json()), WIDE, still()), off);
    }

    #[test]
    fn the_arrow_folds_the_bar_and_what_cannot_be_read_is_as_at_first() {
        let (ctx, mut bar) = (Context::default(), Bar::default());
        let whole = drawn(&ctx, &mut bar, WIDE, still());
        let arrow = pos2(whole.left() + 4.0 + 22.0 + 4.0 + 17.0, whole.center().y);
        let folded = drawn(&ctx, &mut bar, WIDE, vec![vec![Event::PointerMoved(arrow)], press(arrow, true), press(arrow, false), vec![], vec![]]);
        assert!(folded.width() < whole.width() / 2.0, "{whole:?} {folded:?}");
        bar.rescale(9.0);
        assert_eq!(Bar::from_json(&bar.json()), bar);
        assert_eq!(bar.scale(), SCALE.2);
        assert_eq!(Bar::from_json("nonsense"), Bar::default());
        assert_eq!(Bar::from_json(r#"{"at":[1],"scale":"x"}"#), Bar::default());
    }
}
