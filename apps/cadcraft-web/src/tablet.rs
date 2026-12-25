//! Tablet optimizations for CADCraft on Galaxy Tab S8 (S Pen + DeX + Book Cover Keyboard)
//! and iPad Pro 2020 (Apple Pencil 2 + Magic Keyboard):
//! - `?scale=<0.75..1.75>` UI scaling while preserving desktop CAD layout.
//! - `?perf` live FPS / GPU draw-time HUD helper.
//! - Browser `contextmenu` suppression (S Pen side button / long-press reaches CAD right-click menu).
//! - Stylus palm rejection, Android edge-back guard, Fullscreen Keyboard Lock, and Cmd/Ctrl chord guard.

/// Parse optional `?scale=` parameter clamped to `[0.75, 1.75]`.
pub fn parse_scale(query: &str) -> Option<f32> {
    query
        .trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("scale="))
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.75, 1.75))
}

/// True when `?perf` or `?perf=1` is present in the URL query.
pub fn wants_perf(query: &str) -> bool {
    query.trim_start_matches('?').split('&').any(|p| p == "perf" || p == "perf=1")
}

/// Returns `true` for Cmd/Ctrl chords on the CAD canvas that browsers would otherwise intercept
/// (`Cmd/Ctrl+Z`, `Y`, `S`, `O`, `P`, `A`, `G`, `L`, `0`, `1`, `2`, `8`, `9`, `=`, `-`).
/// Preserves clipboard (`C`/`V`/`X`), reload (`R`), browser Find (`F`), IME composition, and AltGr.
pub fn should_prevent_browser_chord(key: &str, code: &str, ctrl_or_meta: bool, alt_graph: bool, composing: bool) -> bool {
    if composing || alt_graph || !ctrl_or_meta {
        return false;
    }
    let key_lower = key.to_ascii_lowercase();
    if matches!(key_lower.as_str(), "c" | "v" | "x" | "r" | "f") || matches!(code, "KeyC" | "KeyV" | "KeyX" | "KeyR" | "KeyF") {
        return false;
    }
    matches!(
        key_lower.as_str(),
        "z" | "y" | "s" | "o" | "p" | "g" | "l" | "0" | "1" | "2" | "8" | "9" | "=" | "+" | "-" | "_"
    ) || matches!(
        code,
        "KeyZ"
            | "KeyY"
            | "KeyS"
            | "KeyO"
            | "KeyP"
            | "KeyG"
            | "KeyL"
            | "Digit0"
            | "Digit1"
            | "Digit2"
            | "Digit8"
            | "Digit9"
            | "Equal"
            | "Minus"
    )
}

/// Additional chords (`Ctrl+T`, `Ctrl+W`, `Ctrl+N`, `Ctrl+R`) intercepted only while fullscreen.
pub fn should_prevent_fullscreen_chord(key: &str, code: &str, ctrl_or_meta: bool, alt_graph: bool, composing: bool) -> bool {
    if composing || alt_graph || !ctrl_or_meta {
        return false;
    }
    let key_lower = key.to_ascii_lowercase();
    matches!(key_lower.as_str(), "t" | "w" | "n" | "r") || matches!(code, "KeyT" | "KeyW" | "KeyN" | "KeyR")
}

#[cfg(target_arch = "wasm32")]
fn is_tablet_browser() -> bool {
    let Some(w) = web_sys::window() else { return false };
    let nav = w.navigator();
    let ua = nav.user_agent().unwrap_or_default();
    ua.contains("Android") || ua.contains("iPad") || ua.contains("iPhone") || (ua.contains("Macintosh") && nav.max_touch_points() > 1)
}

#[cfg(target_arch = "wasm32")]
pub fn install_tablet_guards(canvas: &web_sys::HtmlCanvasElement) {
    install_contextmenu_guard(canvas);
    install_palm_rejection(canvas);
    install_keyboard_guard();
    if is_tablet_browser() {
        install_back_gesture_guard();
    }
    install_fullscreen_keyboard_lock();
}

#[cfg(target_arch = "wasm32")]
fn install_contextmenu_guard(canvas: &web_sys::HtmlCanvasElement) {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    let cb = Closure::<dyn FnMut(web_sys::Event)>::new(|e: web_sys::Event| {
        e.prevent_default();
    });
    let _ = canvas.add_event_listener_with_callback("contextmenu", cb.as_ref().unchecked_ref());
    cb.forget();
}

#[cfg(target_arch = "wasm32")]
fn install_palm_rejection(canvas: &web_sys::HtmlCanvasElement) {
    use std::cell::Cell;
    use std::rc::Rc;
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    let pen_active = Rc::new(Cell::new(false));
    let pen_last_ms = Rc::new(Cell::new(0.0_f64));
    let now_ms = || web_sys::window().and_then(|w| w.performance()).map_or(0.0, |p| p.now());

    let passive = web_sys::AddEventListenerOptions::new();
    passive.set_passive(true);

    let on_pen_move = Closure::<dyn FnMut(web_sys::PointerEvent)>::new({
        let pen_last_ms = Rc::clone(&pen_last_ms);
        move |e: web_sys::PointerEvent| {
            if e.pointer_type() == "pen" {
                pen_last_ms.set(now_ms());
            }
        }
    });
    let _ = canvas.add_event_listener_with_callback_and_add_event_listener_options("pointermove", on_pen_move.as_ref().unchecked_ref(), &passive);
    on_pen_move.forget();

    let on_pen_down = Closure::<dyn FnMut(web_sys::PointerEvent)>::new({
        let pen_active = Rc::clone(&pen_active);
        let pen_last_ms = Rc::clone(&pen_last_ms);
        move |e: web_sys::PointerEvent| {
            if e.pointer_type() == "pen" {
                pen_active.set(true);
                pen_last_ms.set(now_ms());
            }
        }
    });
    let _ = canvas.add_event_listener_with_callback_and_add_event_listener_options("pointerdown", on_pen_down.as_ref().unchecked_ref(), &passive);
    on_pen_down.forget();

    for ev_name in ["pointerup", "pointercancel"] {
        let on_pen_up = Closure::<dyn FnMut(web_sys::PointerEvent)>::new({
            let pen_active = Rc::clone(&pen_active);
            let pen_last_ms = Rc::clone(&pen_last_ms);
            move |e: web_sys::PointerEvent| {
                if e.pointer_type() == "pen" {
                    pen_active.set(false);
                    pen_last_ms.set(now_ms());
                }
            }
        });
        let _ = canvas.add_event_listener_with_callback_and_add_event_listener_options(ev_name, on_pen_up.as_ref().unchecked_ref(), &passive);
        on_pen_up.forget();
    }

    let non_passive = web_sys::AddEventListenerOptions::new();
    non_passive.set_passive(false);
    non_passive.set_capture(true);
    for ev_name in ["touchstart", "touchmove"] {
        let on_touch = Closure::<dyn FnMut(web_sys::TouchEvent)>::new({
            let pen_active = Rc::clone(&pen_active);
            let pen_last_ms = Rc::clone(&pen_last_ms);
            move |e: web_sys::TouchEvent| {
                // Never block Apple Pencil's own touch events (`Touch.touchType === "stylus"`).
                if touch_event_has_stylus(&e) {
                    return;
                }
                let recent_pen = pen_active.get() || (now_ms() - pen_last_ms.get() < 350.0);
                if recent_pen && e.cancelable() {
                    e.stop_immediate_propagation();
                    e.prevent_default();
                }
            }
        });
        let _ = canvas.add_event_listener_with_callback_and_add_event_listener_options(ev_name, on_touch.as_ref().unchecked_ref(), &non_passive);
        on_touch.forget();
    }
}

#[cfg(target_arch = "wasm32")]
fn touch_event_has_stylus(e: &web_sys::TouchEvent) -> bool {
    let Ok(list) = js_sys::Reflect::get(e, &"changedTouches".into()) else { return false };
    let len = js_sys::Reflect::get(&list, &"length".into()).ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
    for i in 0..len {
        if let Ok(touch) = js_sys::Reflect::get_u32(&list, i)
            && js_sys::Reflect::get(&touch, &"touchType".into()).ok().and_then(|v| v.as_string()).as_deref() == Some("stylus")
        {
            return true;
        }
    }
    false
}

#[cfg(target_arch = "wasm32")]
fn is_external_text_input_focused() -> bool {
    let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()) else {
        return false;
    };
    let tag = el.tag_name();
    if tag.eq_ignore_ascii_case("TEXTAREA") {
        return true;
    }
    if tag.eq_ignore_ascii_case("INPUT") {
        // egui's hidden IME input sits right after the canvas element; let chords reach CADCraft there.
        let is_egui_hidden = el.previous_element_sibling().is_some_and(|s| s.tag_name().eq_ignore_ascii_case("CANVAS"));
        return !is_egui_hidden;
    }
    false
}

#[cfg(target_arch = "wasm32")]
fn install_keyboard_guard() {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    let Some(w) = web_sys::window() else { return };
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(|e: web_sys::KeyboardEvent| {
        if is_external_text_input_focused() {
            return;
        }
        let ctrl_or_meta = e.ctrl_key() || e.meta_key();
        let alt_graph = e.get_modifier_state("AltGraph");
        let composing = e.is_composing();
        let key = e.key();
        let code = e.code();
        let in_fullscreen = web_sys::window().and_then(|w| w.document()).and_then(|d| d.fullscreen_element()).is_some();
        if should_prevent_browser_chord(&key, &code, ctrl_or_meta, alt_graph, composing)
            || (in_fullscreen && should_prevent_fullscreen_chord(&key, &code, ctrl_or_meta, alt_graph, composing))
        {
            e.prevent_default();
        }
    });
    let _ = w.add_event_listener_with_callback_and_bool("keydown", on_key.as_ref().unchecked_ref(), true);
    on_key.forget();
}

#[cfg(target_arch = "wasm32")]
fn install_back_gesture_guard() {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    let Some(w) = web_sys::window() else { return };
    if let Ok(h) = w.history() {
        let _ = h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", None);
    }
    let on_pop = Closure::<dyn FnMut(web_sys::Event)>::new(|_e: web_sys::Event| {
        if let Some(h) = web_sys::window().and_then(|w| w.history().ok()) {
            let _ = h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", None);
        }
    });
    let _ = w.add_event_listener_with_callback("popstate", on_pop.as_ref().unchecked_ref());
    on_pop.forget();
}

#[cfg(target_arch = "wasm32")]
fn install_fullscreen_keyboard_lock() {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_fs = Closure::<dyn FnMut(web_sys::Event)>::new(|_e: web_sys::Event| {
        let Some(w) = web_sys::window() else { return };
        let Some(doc) = w.document() else { return };
        let Ok(kb) = js_sys::Reflect::get(&w.navigator(), &"keyboard".into()) else { return };
        if kb.is_null() || kb.is_undefined() {
            return;
        }
        if doc.fullscreen_element().is_some() {
            if let Ok(lock_fn) = js_sys::Reflect::get(&kb, &"lock".into())
                && let Some(lock_fn) = lock_fn.dyn_ref::<js_sys::Function>()
            {
                let keys = js_sys::Array::new();
                for k in ["KeyW", "KeyT", "KeyN", "KeyR", "Escape"] {
                    keys.push(&k.into());
                }
                let _ = lock_fn.call1(&kb, &keys);
            }
        } else if let Ok(unlock_fn) = js_sys::Reflect::get(&kb, &"unlock".into())
            && let Some(unlock_fn) = unlock_fn.dyn_ref::<js_sys::Function>()
        {
            let _ = unlock_fn.call0(&kb);
        }
    });
    let _ = doc.add_event_listener_with_callback("fullscreenchange", on_fs.as_ref().unchecked_ref());
    on_fs.forget();
}

#[cfg(test)]
mod tests {
    use super::{parse_scale, should_prevent_browser_chord, should_prevent_fullscreen_chord, wants_perf};

    #[test]
    fn parses_scale_and_perf() {
        assert_eq!(parse_scale("?scale=0.95&perf"), Some(0.95));
        assert_eq!(parse_scale("?scale=0.2"), Some(0.75));
        assert_eq!(parse_scale("?scale=3.0"), Some(1.75));
        assert_eq!(parse_scale("?sample"), None);
        assert!(wants_perf("?perf"));
        assert!(wants_perf("?scale=0.95&perf=1"));
        assert!(!wants_perf("?sample"));
    }

    #[test]
    fn browser_chord_guard_preserves_clipboard_and_ime() {
        assert!(should_prevent_browser_chord("s", "KeyS", true, false, false));
        assert!(should_prevent_browser_chord("z", "KeyZ", true, false, false));
        assert!(should_prevent_browser_chord("y", "KeyY", true, false, false));
        assert!(!should_prevent_browser_chord("c", "KeyC", true, false, false));
        assert!(!should_prevent_browser_chord("v", "KeyV", true, false, false));
        assert!(!should_prevent_browser_chord("r", "KeyR", true, false, false));
        assert!(!should_prevent_browser_chord("s", "KeyS", false, false, false));
        assert!(!should_prevent_browser_chord("s", "KeyS", true, true, false));
        assert!(!should_prevent_browser_chord("s", "KeyS", true, false, true));
        assert!(should_prevent_fullscreen_chord("w", "KeyW", true, false, false));
    }
}
