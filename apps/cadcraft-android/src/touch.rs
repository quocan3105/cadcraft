//! What a finger and the S Pen do on the drawing. winit reports both as touches, and its glue turns the first one into
//! a left mouse button that goes down at once. CADCraft acts when the button goes down, so the first finger of a pinch
//! would pick a point. Here a finger's press waits until it is clear what the finger does:
//!
//! - lifting is a click, moving is a drag from where it landed, and holding still is a held right click;
//! - a second finger makes it a gesture, which moves and zooms the drawing and presses nothing.
//!
//! The pen presses at once, with the right button while its side button is held.
//!
//! A press, its release and the pointer's leaving also go to separate frames: a quick tap can come whole in one, where
//! the pointer has left by the time the drawing looks for it. A right click has a length besides: CADCraft takes a quick
//! one for Enter and opens its menu on a held one.

use std::collections::VecDeque;

use egui::{Event, Modifiers, PointerButton, Pos2, TouchId, TouchPhase};

/// How far a finger may stray, in points, and still hold still.
const SLOP: f32 = 8.0;
/// How long a finger holds still for a right click, in seconds.
const HOLD: f64 = 0.45;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Stage {
    #[default]
    Up,
    /// A finger landed `at`; nothing is pressed yet.
    Held { at: Pos2, since: f64 },
    /// The button is down.
    Pressed(PointerButton),
    /// A gesture, or a right click already made: nothing more until every finger is up.
    Over,
}

/// What the queue holds for the frames to come.
#[derive(Debug, PartialEq)]
enum Step {
    Event(Event),
    /// What follows comes no sooner than this time.
    Until(f64),
}

#[derive(Debug, Default)]
pub(crate) struct Touches {
    down: Vec<TouchId>,
    /// The touch the pointer follows, and where it is.
    first: Option<TouchId>,
    at: Pos2,
    stage: Stage,
    queue: VecDeque<Step>,
}

impl Touches {
    /// Takes the pointer events winit's glue made of the touches out of `events`, and queues what the touches mean instead
    /// ([`Self::send`]). `pens` says of each touch that begins whether it is the pen's; `barrel`: the pen's side button is
    /// held; `held`: how long a right click lasts that opens the menu, in seconds.
    pub(crate) fn apply(&mut self, events: &mut Vec<Event>, pens: &[bool], barrel: bool, held: f64, modifiers: Modifiers, now: f64) {
        let mut pens = pens.iter().copied();
        for event in std::mem::take(events) {
            match event {
                // On Android these come from touches only: the mouse and the hovering pen have a way of their own.
                Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone => {}
                Event::Touch { id, phase, pos, .. } => {
                    match phase {
                        TouchPhase::Start => self.start(id, pos, pens.next().unwrap_or(false), barrel, modifiers, now),
                        TouchPhase::Move => self.moved(id, pos, modifiers),
                        TouchPhase::End => self.end(id, true, modifiers),
                        TouchPhase::Cancel => self.end(id, false, modifiers),
                    }
                    events.push(event);
                }
                other => events.push(other),
            }
        }
        if let Stage::Held { at, since } = self.stage
            && now >= since + HOLD
        {
            self.right_click(at, Some(held), modifiers, now);
            self.stage = Stage::Over;
        }
    }

    /// Queues a right click at `at`; `held` is how long it lasts, in seconds, if it is not a quick one.
    pub(crate) fn right_click(&mut self, at: Pos2, held: Option<f64>, modifiers: Modifiers, now: f64) {
        self.at = at;
        self.press(at, PointerButton::Secondary, modifiers);
        if let Some(held) = held {
            self.queue.push_back(Step::Until(now + held));
        }
        self.release(PointerButton::Secondary, modifiers);
    }

    /// Whether something is still to come. A pointer that moved meanwhile would make a drag of a click.
    pub(crate) fn busy(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Queues the pointer's leaving behind what is still to come.
    pub(crate) fn leave(&mut self) {
        self.push(Event::PointerGone);
    }

    /// Adds this frame's part of the queue to `events`.
    pub(crate) fn send(&mut self, events: &mut Vec<Event>, now: f64) {
        let mut sent = false;
        while let Some(step) = self.queue.pop_front() {
            let event = match step {
                Step::Event(event) if !(sent && event == Event::PointerGone) => event,
                Step::Until(time) if now >= time => continue,
                later => {
                    self.queue.push_front(later);
                    break;
                }
            };
            let button = matches!(event, Event::PointerButton { .. });
            events.push(event);
            sent = true;
            if button {
                break;
            }
        }
    }

    /// When the next frame must come even if nothing happens, in seconds from `now`.
    pub(crate) fn due(&self, now: f64) -> Option<f64> {
        match self.queue.front() {
            Some(Step::Event(_)) => return Some(0.0),
            Some(Step::Until(time)) => return Some((time - now).max(0.0)),
            None => {}
        }
        match self.stage {
            Stage::Held { since, .. } => Some((since + HOLD - now).max(0.0)),
            _ => None,
        }
    }

    fn start(&mut self, id: TouchId, pos: Pos2, pen: bool, barrel: bool, modifiers: Modifiers, now: f64) {
        self.down.retain(|down| *down != id);
        self.down.push(id);
        if self.down.len() == 1 {
            self.first = Some(id);
            self.at = pos;
            self.stage = Stage::Held { at: pos, since: now };
            if pen {
                let button = if barrel { PointerButton::Secondary } else { PointerButton::Primary };
                self.press(pos, button, modifiers);
                self.stage = Stage::Pressed(button);
            }
            return;
        }
        if let Stage::Pressed(button) = self.stage {
            self.release(button, modifiers);
        }
        self.stage = Stage::Over;
        if self.down.len() == 2 {
            // egui begins a gesture only where the frame before had a pointer, and keeps it without one.
            self.push(Event::PointerMoved(pos));
            self.push(Event::PointerGone);
        }
    }

    fn moved(&mut self, id: TouchId, pos: Pos2, modifiers: Modifiers) {
        if self.first != Some(id) {
            return;
        }
        self.at = pos;
        match self.stage {
            Stage::Held { at, .. } if at.distance(pos) > SLOP => {
                self.press(at, PointerButton::Primary, modifiers);
                self.push(Event::PointerMoved(pos));
                self.stage = Stage::Pressed(PointerButton::Primary);
            }
            Stage::Pressed(_) => self.push(Event::PointerMoved(pos)),
            _ => {}
        }
    }

    fn end(&mut self, id: TouchId, lifted: bool, modifiers: Modifiers) {
        self.down.retain(|down| *down != id);
        // Android takes every finger back at once.
        if !lifted {
            self.down.clear();
        }
        if !self.down.is_empty() {
            return;
        }
        match self.stage {
            Stage::Held { at, .. } if lifted => {
                self.at = at;
                self.press(at, PointerButton::Primary, modifiers);
                self.release(PointerButton::Primary, modifiers);
            }
            Stage::Pressed(button) => self.release(button, modifiers),
            _ => {}
        }
        self.push(Event::PointerGone);
        self.first = None;
        self.stage = Stage::Up;
    }

    fn push(&mut self, event: Event) {
        self.queue.push_back(Step::Event(event));
    }

    fn press(&mut self, at: Pos2, button: PointerButton, modifiers: Modifiers) {
        self.push(Event::PointerMoved(at));
        self.push(Event::PointerButton { pos: at, button, pressed: true, modifiers });
    }

    fn release(&mut self, button: PointerButton, modifiers: Modifiers) {
        self.push(Event::PointerButton { pos: self.at, button, pressed: false, modifiers });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{TouchDeviceId, pos2};

    fn touch(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch { device_id: TouchDeviceId(0), id: TouchId(id), phase, pos: pos2(x, 50.0), force: None }
    }

    const HELD: f64 = 0.3;

    /// The pointer events of one frame.
    fn frame(touches: &mut Touches, mut events: Vec<Event>, pen: bool, barrel: bool, now: f64) -> Vec<Event> {
        touches.apply(&mut events, &[pen, pen], barrel, HELD, Modifiers::NONE, now);
        touches.send(&mut events, now);
        events.retain(|event| !matches!(event, Event::Touch { .. }));
        events
    }

    fn button(x: f32, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton { pos: pos2(x, 50.0), button, pressed, modifiers: Modifiers::NONE }
    }

    fn moved(x: f32) -> Event {
        Event::PointerMoved(pos2(x, 50.0))
    }

    #[test]
    fn a_tap_that_comes_in_one_frame_is_a_click_over_three() {
        let mut touches = Touches::default();
        let first = frame(&mut touches, vec![touch(1, TouchPhase::Start, 10.0), touch(1, TouchPhase::End, 10.0)], false, false, 0.0);
        assert_eq!(first, [moved(10.0), button(10.0, PointerButton::Primary, true)]);
        assert_eq!(touches.due(0.0), Some(0.0));
        assert_eq!(frame(&mut touches, vec![], false, false, 0.01), [button(10.0, PointerButton::Primary, false)]);
        assert_eq!(frame(&mut touches, vec![], false, false, 0.02), [Event::PointerGone]);
        assert_eq!(touches.due(0.02), None);
    }

    /// One frame through egui: how the gesture it sees moved, and whether a button went down.
    fn seen(touches: &mut Touches, ctx: &egui::Context, events: Vec<Event>, now: f64) -> (Option<egui::Vec2>, bool) {
        let mut raw = egui::RawInput { events, time: Some(now), ..Default::default() };
        touches.apply(&mut raw.events, &[], false, HELD, Modifiers::NONE, now);
        touches.send(&mut raw.events, now);
        let mut seen = (None, false);
        let look = |i: &egui::InputState| (i.multi_touch().map(|touch| touch.translation_delta), i.pointer.any_down());
        let mut out = ctx.run_ui(raw, |ui| seen = ui.input(look));
        out.textures_delta.clear();
        seen
    }

    #[test]
    fn two_fingers_are_a_gesture_that_presses_nothing() {
        let (mut touches, ctx) = (Touches::default(), egui::Context::default());
        let mut frames = vec![
            seen(&mut touches, &ctx, vec![touch(1, TouchPhase::Start, 10.0)], 0.0),
            seen(&mut touches, &ctx, vec![touch(2, TouchPhase::Start, 90.0)], 0.05),
            seen(&mut touches, &ctx, vec![], 0.06),
        ];
        assert_eq!(touches.due(0.06), None, "the pointer has left again");
        let moved = seen(&mut touches, &ctx, vec![touch(1, TouchPhase::Move, 40.0), touch(2, TouchPhase::Move, 120.0)], 0.1);
        assert_eq!(moved.0, Some(egui::vec2(30.0, 0.0)));
        // One finger lifts and lands again: the gesture goes on, and the finger left behind does nothing alone.
        frames.push(seen(&mut touches, &ctx, vec![touch(1, TouchPhase::End, 40.0)], 0.9));
        frames.push(seen(&mut touches, &ctx, vec![touch(2, TouchPhase::Move, 200.0)], 1.0));
        frames.push(seen(&mut touches, &ctx, vec![touch(1, TouchPhase::Start, 100.0)], 1.1));
        frames.push(seen(&mut touches, &ctx, vec![], 1.2));
        let again = seen(&mut touches, &ctx, vec![touch(1, TouchPhase::Move, 80.0), touch(2, TouchPhase::Move, 180.0)], 1.3);
        assert_eq!(again.0, Some(egui::vec2(-20.0, 0.0)));
        frames.push(seen(&mut touches, &ctx, vec![touch(1, TouchPhase::End, 80.0), touch(2, TouchPhase::End, 180.0)], 1.4));
        frames.push(seen(&mut touches, &ctx, vec![], 1.5));
        assert!(!moved.1 && !again.1 && frames.iter().all(|(_, pressed)| !pressed), "{frames:?}");
        assert_eq!(touches.due(1.5), None);
    }

    #[test]
    fn a_drag_starts_where_the_finger_landed() {
        let mut touches = Touches::default();
        frame(&mut touches, vec![touch(1, TouchPhase::Start, 10.0)], false, false, 0.0);
        assert!(frame(&mut touches, vec![touch(1, TouchPhase::Move, 12.0)], false, false, 0.05).is_empty());
        let started = frame(&mut touches, vec![touch(1, TouchPhase::Move, 40.0)], false, false, 0.1);
        assert_eq!(started, [moved(10.0), button(10.0, PointerButton::Primary, true)]);
        assert_eq!(frame(&mut touches, vec![], false, false, 0.11), [moved(40.0)]);
        let ended = frame(&mut touches, vec![touch(1, TouchPhase::Move, 70.0), touch(1, TouchPhase::End, 70.0)], false, false, 3.0);
        assert_eq!(ended, [moved(70.0), button(70.0, PointerButton::Primary, false)]);
    }

    #[test]
    fn a_finger_held_still_is_one_right_click_held_for_the_menu() {
        let mut touches = Touches::default();
        frame(&mut touches, vec![touch(1, TouchPhase::Start, 10.0)], false, false, 1.0);
        assert!(touches.due(1.1).is_some_and(|due| due > 0.0));
        let pressed = 1.0 + HOLD;
        assert_eq!(frame(&mut touches, vec![], false, false, pressed), [moved(10.0), button(10.0, PointerButton::Secondary, true)]);
        // The finger leaves early or moves off: the click lasts as long all the same, and stays where it is.
        assert!(frame(&mut touches, vec![touch(1, TouchPhase::Move, 80.0)], false, false, pressed + 0.1).is_empty());
        assert!(frame(&mut touches, vec![touch(1, TouchPhase::End, 80.0)], false, false, pressed + 0.2).is_empty());
        assert!(touches.busy() && touches.due(pressed + 0.2).is_some_and(|due| due > 0.05));
        assert_eq!(frame(&mut touches, vec![], false, false, pressed + HELD), [button(10.0, PointerButton::Secondary, false)]);
        assert_eq!(frame(&mut touches, vec![], false, false, pressed + HELD), [Event::PointerGone]);
        assert!(!touches.busy() && touches.due(2.0).is_none());
    }

    #[test]
    fn the_pen_presses_at_once_and_its_side_button_is_the_right_button() {
        for (barrel, expected) in [(false, PointerButton::Primary), (true, PointerButton::Secondary)] {
            let mut touches = Touches::default();
            let pressed = frame(&mut touches, vec![touch(1, TouchPhase::Start, 10.0)], true, barrel, 0.0);
            assert_eq!(pressed, [moved(10.0), button(10.0, expected, true)]);
            // Letting the side button go first does not change which button comes up.
            assert_eq!(frame(&mut touches, vec![touch(1, TouchPhase::End, 10.0)], true, false, 0.2), [button(10.0, expected, false)]);
        }
    }

    #[test]
    fn a_palm_taken_back_presses_nothing() {
        let mut touches = Touches::default();
        frame(&mut touches, vec![touch(1, TouchPhase::Start, 10.0)], false, false, 0.0);
        assert_eq!(frame(&mut touches, vec![touch(1, TouchPhase::Cancel, 10.0)], false, false, 0.1), [Event::PointerGone]);
    }
}
