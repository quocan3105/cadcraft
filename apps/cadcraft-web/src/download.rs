//! Browser downloads: hand bytes to the user as a file, through web-sys only (a `Blob`, an object
//! URL and a temporary `<a download>` link). This is the web's file route for everything that
//! produces a file: drawing saves today (installed as the engine's
//! [`cadcraft_engine::cmd::file::set_deliver`] hook), plots next.

use wasm_bindgen::JsCast as _;
use web_sys::js_sys;

/// How long the object URL stays valid after the click; browsers read it asynchronously.
const REVOKE_AFTER_MS: i32 = 60_000;

fn is_ipad_like() -> bool {
    let Some(nav) = web_sys::window().map(|w| w.navigator()) else { return false };
    let ua = nav.user_agent().unwrap_or_default();
    if ua.contains("iPad") || ua.contains("iPhone") {
        return true;
    }
    ua.contains("Macintosh") && nav.max_touch_points() > 1
}

fn anchor_download(name: &str, mime: &str, bytes: &[u8]) -> Result<(), String> {
    let window = web_sys::window().ok_or("no browser window")?;
    let document = window.document().ok_or("no browser document")?;
    let body = document.body().ok_or("the page has no body")?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(mime);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).map_err(js_error)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(js_error)?;
    if let Err(e) = click_link(&document, &body, &url, name) {
        let _ = web_sys::Url::revoke_object_url(&url);
        return Err(e);
    }
    let later = url.clone();
    let revoke = wasm_bindgen::closure::Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&later);
    });
    if window.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), REVOKE_AFTER_MS).is_err() {
        let _ = web_sys::Url::revoke_object_url(&url);
    }
    Ok(())
}

/// On iPadOS Safari, try `navigator.share({ files })` so exported DWG/DXF/PDF drawings can save
/// directly to Files or AirDrop; falls back to `<a download>` on non-cancel failure.
fn try_ipad_share(name: &str, mime: &str, bytes: &[u8]) -> bool {
    if !is_ipad_like() {
        return false;
    }
    let Some(w) = web_sys::window() else { return false };
    let nav = w.navigator();
    let Ok(share_fn) = js_sys::Reflect::get(&nav, &"share".into()).and_then(|v| v.dyn_into::<js_sys::Function>()) else {
        return false;
    };
    let Ok(can_share_fn) = js_sys::Reflect::get(&nav, &"canShare".into()).and_then(|v| v.dyn_into::<js_sys::Function>()) else {
        return false;
    };
    let Ok(file_ctor) = js_sys::Reflect::get(&w, &"File".into()).and_then(|v| v.dyn_into::<js_sys::Function>()) else {
        return false;
    };
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes));
    let bag = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&bag, &"type".into(), &mime.into());
    let ctor_args = js_sys::Array::of3(&parts, &name.into(), &bag);
    let Ok(file) = js_sys::Reflect::construct(&file_ctor, &ctor_args) else {
        return false;
    };
    let files = js_sys::Array::of1(&file);
    let payload = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&payload, &"files".into(), &files);
    let _ = js_sys::Reflect::set(&payload, &"title".into(), &name.into());
    if !can_share_fn.call1(&nav, &payload).ok().and_then(|v| v.as_bool()).unwrap_or(false) {
        return false;
    }
    let Ok(promise) = share_fn.call1(&nav, &payload).and_then(|v| v.dyn_into::<js_sys::Promise>()) else {
        return false;
    };
    let fallback_name = name.to_string();
    let fallback_mime = mime.to_string();
    let fallback_bytes = bytes.to_vec();
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(err) = wasm_bindgen_futures::JsFuture::from(promise).await {
            let err_name = js_sys::Reflect::get(&err, &"name".into()).ok().and_then(|v| v.as_string()).unwrap_or_default();
            if err_name != "AbortError" {
                let _ = anchor_download(&fallback_name, &fallback_mime, &fallback_bytes);
            }
        }
    });
    true
}

/// Start a browser download (or native iPadOS Share Sheet) of `bytes` as `name` with MIME `mime`.
pub fn download(name: &str, mime: &str, bytes: &[u8]) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("a file name is required".into());
    }
    if !try_ipad_share(name, mime, bytes) {
        anchor_download(name, mime, bytes)?;
    }
    Ok(())
}

fn click_link(document: &web_sys::Document, body: &web_sys::HtmlElement, url: &str, name: &str) -> Result<(), String> {
    let link = document
        .create_element("a")
        .map_err(js_error)?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "could not create a download link".to_string())?;
    link.set_href(url);
    link.set_download(name);
    link.set_attribute("style", "display:none").map_err(js_error)?;
    body.append_child(&link).map_err(js_error)?;
    link.click();
    link.remove();
    Ok(())
}

fn js_error(e: wasm_bindgen::JsValue) -> String {
    e.as_string().unwrap_or_else(|| format!("{e:?}"))
}
