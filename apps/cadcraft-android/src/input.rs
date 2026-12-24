//! Input winit 0.30 does not forward on Android: the mouse and touchpad, the S Pen in the air with its side
//! button, and text from an input method. `MainActivity` writes each event as a line into a named pipe, before it passes
//! the touch events themselves on through GameActivity, so what a frame reads here is never behind its touches.
//!
//! Modifier keys do arrive through winit, but only as keys: [`Input`] keeps the held ones and gives them to the events.

use egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, RawInput, TouchPhase, pos2, vec2};

use crate::touch::Touches;

/// One line of the pipe. Positions and distances are in the window's pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    /// `m x y buttons`: the mouse moved, or its buttons (Android's bits) changed.
    Mouse { at: [f32; 2], buttons: u32 },
    /// `w x y right up`: wheel steps.
    Wheel { at: [f32; 2], by: [f32; 2] },
    /// `s x y dx dy`: two fingers moved on a touchpad.
    Swipe { by: [f32; 2] },
    /// `z factor`: a pinch on a touchpad.
    Pinch(f32),
    /// `h x y`: the pen moved above the screen.
    Hover { at: [f32; 2] },
    /// `x`: the mouse or the hovering pen left.
    Gone,
    /// `b 1` or `b 0`: the pen's side button.
    Barrel(bool),
    /// `p`: the pen touched the screen.
    Pen,
    /// `u`: the pen lifted.
    PenUp,
    /// `t hex`: text from an input method, UTF-8.
    Text(String),
    /// `d count`: characters an input method took back.
    Delete(usize),
    /// `k 1` or `k 0`: the on-screen keyboard came or went.
    Keyboard(bool),
}

impl Message {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_ascii_whitespace();
        let kind = fields.next()?;
        let mut number = || fields.next()?.parse::<f32>().ok().filter(|n| n.is_finite());
        Some(match kind {
            "m" => Self::Mouse { at: [number()?, number()?], buttons: number()? as u32 },
            "w" => Self::Wheel { at: [number()?, number()?], by: [number()?, number()?] },
            "s" => {
                let _at = [number()?, number()?];
                Self::Swipe { by: [number()?, number()?] }
            }
            "z" => Self::Pinch(number().filter(|factor| *factor > 0.0)?),
            "h" => Self::Hover { at: [number()?, number()?] },
            "x" => Self::Gone,
            "b" => Self::Barrel(number()? != 0.0),
            "p" => Self::Pen,
            "u" => Self::PenUp,
            "t" => Self::Text(from_hex(fields.next()?)?),
            "d" => Self::Delete(fields.next()?.parse().ok()?),
            "k" => Self::Keyboard(number()? != 0.0),
            _ => return None,
        })
    }
}

fn from_hex(hex: &str) -> Option<String> {
    let bytes = hex.as_bytes().chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok());
    String::from_utf8(bytes.collect::<Option<Vec<u8>>>()?).ok()
}

/// The whole lines at the start of `bytes`, which keeps the rest.
fn take_messages(bytes: &mut Vec<u8>) -> Vec<Message> {
    let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else { return Vec::new() };
    let lines: Vec<u8> = bytes.drain(..=end).collect();
    String::from_utf8_lossy(&lines).lines().filter_map(Message::parse).collect()
}

/// The reading end of the pipe.
#[cfg(target_os = "android")]
pub(crate) struct Pipe {
    file: std::fs::File,
    partial: Vec<u8>,
    /// Tells the waiting thread that a frame has read the pipe.
    drained: std::sync::mpsc::SyncSender<()>,
}

#[cfg(target_os = "android")]
impl Pipe {
    /// Opens the pipe at `path`. `wake` runs on a thread of its own whenever something is in it.
    pub(crate) fn open(path: &std::path::Path, wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        use rustix::event::{PollFd, PollFlags, poll};
        use rustix::fs::{Mode, OFlags};
        use std::sync::mpsc::RecvTimeoutError;

        let file = std::fs::File::from(rustix::fs::open(path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?);
        let watched = file.try_clone()?;
        let (drained, read) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("tablet-input".into()).spawn(move || {
            loop {
                match poll(&mut [PollFd::new(&watched, PollFlags::IN)], None) {
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => {
                        log::error!("tablet input stopped: {error}");
                        return;
                    }
                }
                wake();
                // The pipe stays readable until the frame has run: wait for that instead of spinning. No frame runs
                // while the app is in the background.
                if read.recv_timeout(std::time::Duration::from_millis(100)) == Err(RecvTimeoutError::Disconnected) {
                    return;
                }
            }
        })?;
        Ok(Self { file, partial: Vec::new(), drained })
    }

    /// Everything written since the last call.
    pub(crate) fn read(&mut self) -> Vec<Message> {
        use std::io::Read as _;
        let mut buffer = [0; 16 * 1024];
        loop {
            match self.file.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => self.partial.extend_from_slice(buffer.get(..count).unwrap_or_default()),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                // Empty (`WouldBlock`), or broken: the touches still come through winit.
                Err(_) => break,
            }
        }
        let _ = self.drained.try_send(());
        take_messages(&mut self.partial)
    }
}

/// What a frame's input asks of the shell.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Asked {
    /// The paste chord went down: the window's clipboard text is wanted as a paste.
    pub(crate) paste: bool,
    /// Whether the on-screen keyboard is there now, if that changed.
    pub(crate) keyboard: Option<bool>,
    /// The next frame must come within this many seconds.
    pub(crate) due: Option<f64>,
}

/// How long a touch may come after the pen's first reading of the contact and still be the pen's, in seconds.
const TOUCH_AFTER_PEN: f64 = 1.0;

/// How much longer than the menu needs a right click is held for it, in seconds.
const HELD_LONGER: f64 = 0.05;

/// The input state held from frame to frame.
#[derive(Debug, Default)]
pub(crate) struct Input {
    /// Modifier keys held, left and right apart.
    held: Vec<Key>,
    /// Mouse buttons held, as Android's bits.
    buttons: u32,
    /// The pen's contacts whose touch has not come from winit yet, and when the last of them began.
    pen_touches: usize,
    pen_touched_at: f64,
    /// Where the pen hovers.
    hover: Option<Pos2>,
    /// The pen's side button is held; since when, if nothing was touched with it yet.
    barrel: bool,
    barrel_unused: Option<f64>,
    touches: Touches,
}

/// Android's `MotionEvent.BUTTON_*` bits.
const BUTTONS: [(u32, PointerButton); 5] =
    [(1, PointerButton::Primary), (2, PointerButton::Secondary), (4, PointerButton::Middle), (8, PointerButton::Extra1), (16, PointerButton::Extra2)];

impl Input {
    fn modifiers(&self) -> Modifiers {
        let held = |left, right| self.held.contains(&left) || self.held.contains(&right);
        let ctrl = held(Key::ControlLeft, Key::ControlRight);
        Modifiers { alt: held(Key::AltLeft, Key::AltRight), ctrl, shift: held(Key::ShiftLeft, Key::ShiftRight), mac_cmd: false, command: ctrl }
    }

    /// Completes the frame's input: gives winit's events the modifiers held, makes clicks and drags of its touches
    /// (`touch`), and adds `messages`. `pixels` is the window's pixels per point, `menu` how long the right button must be
    /// held for a menu, in seconds.
    pub(crate) fn apply(&mut self, raw: &mut RawInput, messages: Vec<Message>, pixels: f32, menu: f64) -> Asked {
        let mut asked = Asked::default();
        self.add_modifiers(raw, &mut asked);
        let now = raw.time.unwrap_or(0.0);
        // A side button let go in the same frame was still held for the touch before it.
        let mut barrel = self.barrel;
        for message in &messages {
            match message {
                Message::Pen => {
                    self.pen_touches += 1;
                    self.pen_touched_at = now;
                }
                Message::Barrel(down) => barrel |= *down,
                _ => {}
            }
        }
        let pens = self.pens(raw, now);
        let modifiers = self.modifiers();
        self.touches.apply(&mut raw.events, &pens, barrel, menu + HELD_LONGER, modifiers, now);
        for message in messages {
            if let Message::Keyboard(shown) = message {
                asked.keyboard = Some(shown);
            }
            self.add(message, raw, pixels.max(0.1), menu, now);
        }
        self.touches.send(&mut raw.events, now);
        asked.due = self.touches.due(now);
        asked
    }

    /// Of each touch that begins, whether it is the pen's. The pen's message is there before its touch, though maybe by
    /// a frame.
    fn pens(&mut self, raw: &RawInput, now: f64) -> Vec<bool> {
        if now - self.pen_touched_at > TOUCH_AFTER_PEN {
            self.pen_touches = 0;
        }
        let begun = raw.events.iter().filter(|event| matches!(event, Event::Touch { phase: TouchPhase::Start, .. }));
        begun
            .map(|_| {
                let pen = self.pen_touches > 0;
                self.pen_touches = self.pen_touches.saturating_sub(1);
                pen
            })
            .collect()
    }

    fn add_modifiers(&mut self, raw: &mut RawInput, asked: &mut Asked) {
        let events = std::mem::take(&mut raw.events);
        for mut event in events {
            let mut changed = false;
            let mut keep = true;
            match &mut event {
                Event::Key { key, pressed, modifiers, .. } => {
                    // The Back gesture, and the keyboard cover's Back key.
                    if *key == Key::BrowserBack {
                        *key = Key::Escape;
                    }
                    let key = *key;
                    if is_modifier(key) {
                        self.held.retain(|held| *held != key);
                        if *pressed {
                            self.held.push(key);
                        }
                        changed = true;
                    }
                    *modifiers = self.modifiers();
                    if *pressed {
                        match clipboard(key, *modifiers) {
                            Some(Clipboard::Copy) => event = Event::Copy,
                            Some(Clipboard::Cut) => event = Event::Cut,
                            Some(Clipboard::Paste) => {
                                asked.paste = true;
                                keep = false;
                            }
                            None => {}
                        }
                    }
                }
                Event::PointerButton { modifiers, .. } | Event::MouseWheel { modifiers, .. } => *modifiers = self.modifiers(),
                // A shortcut types nothing. Ctrl with Alt is AltGr, which types.
                Event::Text(_) => keep = !self.modifiers().ctrl || self.modifiers().alt,
                Event::WindowFocused(false) => {
                    self.held.clear();
                    changed = true;
                }
                _ => {}
            }
            if keep {
                raw.events.push(event);
            }
            if changed {
                raw.events.push(Event::ModifiersChanged(self.modifiers()));
            }
        }
    }

    fn add(&mut self, message: Message, raw: &mut RawInput, pixels: f32, menu: f64, now: f64) {
        let point = |[x, y]: [f32; 2]| pos2(x / pixels, y / pixels);
        let modifiers = self.modifiers();
        match message {
            Message::Mouse { at, buttons } => {
                let pos = point(at);
                let changed = self.buttons ^ buttons;
                move_pointer(raw, pos, changed == 0 && buttons == 0);
                self.buttons = buttons;
                for (bit, button) in BUTTONS {
                    if changed & bit != 0 {
                        raw.events.push(Event::PointerButton { pos, button, pressed: buttons & bit != 0, modifiers });
                    }
                }
            }
            // Android counts right as positive; egui moves the content, which goes left.
            Message::Wheel { at, by: [right, up] } => {
                // The wheel can turn before the mouse has moved at all, and works where it is.
                move_pointer(raw, point(at), true);
                raw.events.push(Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec2(-right, up),
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Wheel,
                    modifiers,
                });
            }
            Message::Swipe { by: [dx, dy] } => raw.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(dx / pixels, dy / pixels),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Trackpad,
                modifiers,
            }),
            Message::Pinch(factor) => raw.events.push(Event::Zoom(factor)),
            Message::Hover { at } => {
                self.hover = Some(point(at));
                // A click still under way stays where it is.
                if !self.touches.busy() {
                    move_pointer(raw, point(at), true);
                }
            }
            Message::Gone => {
                self.hover = None;
                if self.touches.busy() {
                    self.touches.leave();
                } else if self.buttons == 0 {
                    raw.events.push(Event::PointerGone);
                }
            }
            // Pressed and let go in the air, the side button is a right click where the pen points, as long as it was held.
            Message::Barrel(down) => {
                self.barrel = down;
                if down {
                    self.barrel_unused = Some(now);
                } else if let Some(since) = self.barrel_unused.take()
                    && let Some(pos) = self.hover
                {
                    let held = now >= since + menu;
                    self.touches.right_click(pos, held.then_some(menu + HELD_LONGER), modifiers, now);
                }
            }
            Message::Pen => self.barrel_unused = None,
            Message::PenUp | Message::Keyboard(_) => {}
            Message::Text(text) => {
                for (nr, line) in text.split('\n').enumerate() {
                    if nr > 0 {
                        tap(raw, Key::Enter);
                    }
                    if !line.is_empty() {
                        raw.events.push(Event::Text(line.to_owned()));
                    }
                }
            }
            Message::Delete(count) => {
                for _ in 0..count.min(1024) {
                    tap(raw, Key::Backspace);
                }
            }
        }
    }
}

enum Clipboard {
    Copy,
    Cut,
    Paste,
}

/// The clipboard chord `key` is. winit's glue makes clipboard events of them, but only with the modifiers it was told of.
fn clipboard(key: Key, modifiers: Modifiers) -> Option<Clipboard> {
    match key {
        Key::Copy => Some(Clipboard::Copy),
        Key::Cut => Some(Clipboard::Cut),
        Key::Paste => Some(Clipboard::Paste),
        Key::C if modifiers.command_only() => Some(Clipboard::Copy),
        Key::X if modifiers.command_only() => Some(Clipboard::Cut),
        Key::V if modifiers.command_only() => Some(Clipboard::Paste),
        _ => None,
    }
}

fn is_modifier(key: Key) -> bool {
    matches!(key, Key::ShiftLeft | Key::ShiftRight | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight)
}

/// Moves the pointer; `hover`: only where it ends up matters, not the way there.
fn move_pointer(raw: &mut RawInput, to: Pos2, hover: bool) {
    match raw.events.last_mut() {
        Some(Event::PointerMoved(last)) if hover => *last = to,
        _ => raw.events.push(Event::PointerMoved(to)),
    }
}

fn tap(raw: &mut RawInput, key: Key) {
    for pressed in [true, false] {
        raw.events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn run(input: &mut Input, events: Vec<Event>, lines: &str) -> (Vec<Event>, Asked) {
        run_at(input, events, lines, 0.0)
    }

    fn run_at(input: &mut Input, events: Vec<Event>, lines: &str, now: f64) -> (Vec<Event>, Asked) {
        let mut raw = RawInput { events, time: Some(now), ..Default::default() };
        let asked = input.apply(&mut raw, take_messages(&mut lines.as_bytes().to_vec()), 2.0, 0.25);
        (raw.events, asked)
    }

    #[test]
    fn a_line_cut_in_two_is_read_whole() {
        let mut bytes = b"x\nm 10 2".to_vec();
        assert_eq!(take_messages(&mut bytes), [Message::Gone]);
        bytes.extend_from_slice(b"0 1\nnonsense\nm 1\n");
        assert_eq!(take_messages(&mut bytes), [Message::Mouse { at: [10.0, 20.0], buttons: 1 }]);
        assert!(bytes.is_empty());
    }

    #[test]
    fn mouse_buttons_press_and_release_where_the_pointer_is() {
        let mut input = Input::default();
        let (events, _) = run(&mut input, vec![], "m 8 8 0\nm 20 40 0\nm 20 40 2\nm 30 40 2\nm 30 40 0\n");
        let button = |x, pressed| Event::PointerButton { pos: pos2(x, 20.0), button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        let moved = |x| Event::PointerMoved(pos2(x, 20.0));
        assert_eq!(events, [moved(10.0), moved(10.0), button(10.0, true), moved(15.0), moved(15.0), button(15.0, false)]);
    }

    #[test]
    fn held_modifiers_reach_the_events_until_the_window_loses_focus() {
        let mut input = Input::default();
        let (events, _) = run(&mut input, vec![key(Key::ControlLeft, true), key(Key::Z, true), Event::Text("z".into())], "m 0 0 1\n");
        let ctrl = |event: &Event| match event {
            Event::Key { key: Key::Z, modifiers, .. } | Event::PointerButton { modifiers, .. } => Some(modifiers.command && modifiers.ctrl),
            _ => None,
        };
        assert_eq!(events.iter().filter_map(ctrl).collect::<Vec<_>>(), [true, true]);
        assert!(!events.iter().any(|event| matches!(event, Event::Text(_))), "a shortcut types nothing");

        // The key goes up in another app.
        let (events, _) = run(&mut input, vec![Event::WindowFocused(false), key(Key::Z, true), Event::Text("z".into())], "");
        assert_eq!(events.iter().filter_map(ctrl).collect::<Vec<_>>(), [false]);
        assert!(events.contains(&Event::Text("z".into())));
    }

    #[test]
    fn an_input_method_can_take_characters_back() {
        // Telex: "a" and "a" again make "â"; then Enter.
        let (events, _) = run(&mut Input::default(), vec![], "d 1\nt c3a20a\n");
        assert_eq!(
            events,
            [key(Key::Backspace, true), key(Key::Backspace, false), Event::Text("â".into()), key(Key::Enter, true), key(Key::Enter, false)]
        );
        assert_eq!(Message::parse("t c3"), None);
    }

    fn touch(phase: TouchPhase) -> Event {
        Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(0), phase, pos: pos2(1.0, 1.0), force: None }
    }

    fn pressed(events: &[Event]) -> Vec<PointerButton> {
        let button = |event: &Event| match event {
            Event::PointerButton { button, pressed: true, .. } => Some(*button),
            _ => None,
        };
        events.iter().filter_map(button).collect()
    }

    #[test]
    fn a_touch_is_the_pens_when_its_message_came_first() {
        let mut input = Input::default();
        // The pen presses at once, a finger only once it lifts, moves or has held still.
        assert_eq!(pressed(&run(&mut input, vec![touch(TouchPhase::Start)], "b 1\np\n").0), [PointerButton::Secondary]);
        run(&mut input, vec![touch(TouchPhase::End)], "b 0\nu\n");
        run(&mut input, vec![], "");
        assert!(pressed(&run(&mut input, vec![touch(TouchPhase::Start)], "").0).is_empty());
        run(&mut input, vec![touch(TouchPhase::Cancel)], "");
        // A quick tap whose touch comes a frame after its messages.
        run(&mut input, vec![], "p\nu\n");
        assert_eq!(pressed(&run(&mut input, vec![touch(TouchPhase::Start)], "").0), [PointerButton::Primary]);
    }

    #[test]
    fn the_side_button_in_the_air_is_a_right_click_where_the_pen_points() {
        let button = |pressed| Event::PointerButton { pos: pos2(2.0, 2.0), button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        let click = [Event::PointerMoved(pos2(2.0, 2.0)), button(true)];
        let mut input = Input::default();
        assert!(pressed(&run_at(&mut input, vec![], "h 4 4\nb 1\n", 1.0).0).is_empty());
        // A quick click: Enter.
        assert_eq!(run_at(&mut input, vec![], "b 0\n", 1.125).0, click);
        assert_eq!(run_at(&mut input, vec![], "", 1.13), (vec![button(false)], Asked::default()));
        // A long one, for the menu. The pen trembles and leaves meanwhile, which must not make a drag of it.
        run_at(&mut input, vec![], "b 1\n", 2.0);
        assert_eq!(run_at(&mut input, vec![], "b 0\n", 2.5).0, click);
        let (events, asked) = run_at(&mut input, vec![], "h 40 40\nx\n", 2.625);
        assert!(events.is_empty() && asked.due.is_some_and(|due| due > 0.0), "{events:?} {asked:?}");
        assert_eq!(run_at(&mut input, vec![], "", 2.875).0, [button(false)]);
        assert_eq!(run_at(&mut input, vec![], "", 2.88), (vec![Event::PointerGone], Asked::default()));
        // Touching with it held is the click already.
        assert!(pressed(&run_at(&mut input, vec![], "h 4 4\nb 1\np\nu\nb 0\n", 3.0).0).is_empty());
    }

    #[test]
    fn the_wheel_works_where_the_mouse_is_before_it_has_moved() {
        let (events, _) = run(&mut Input::default(), vec![], "w 20 40 0 1\n");
        assert_eq!(events.first(), Some(&Event::PointerMoved(pos2(10.0, 20.0))));
        assert!(matches!(events.get(1), Some(Event::MouseWheel { delta, .. }) if *delta == vec2(0.0, 1.0)), "{events:?}");
    }

    #[test]
    fn the_clipboard_chords_become_clipboard_events() {
        let mut input = Input::default();
        let (events, asked) = run(&mut input, vec![key(Key::ControlLeft, true), key(Key::C, true), key(Key::X, true), key(Key::V, true)], "");
        assert!(events.contains(&Event::Copy) && events.contains(&Event::Cut) && asked.paste);
        assert!(!events.iter().any(|event| matches!(event, Event::Key { key: Key::C | Key::X | Key::V, .. })));

        // Paste in Place is a chord of the app's own.
        let (events, asked) = run(&mut input, vec![key(Key::ShiftLeft, true), key(Key::V, true)], "");
        assert!(events.iter().any(|event| matches!(event, Event::Key { key: Key::V, .. })) && !asked.paste);
    }
}
