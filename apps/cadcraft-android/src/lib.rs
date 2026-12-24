//! Native ARM64 Android host for CADCraft (Galaxy Tab S8: Snapdragon 8 Gen 1, Adreno 730 Vulkan,
//! 120 Hz, S Pen, Book Cover Keyboard & Samsung DeX).
//!
//! Deeply optimized for low-RAM Android tablets & large 20k+ entity CAD drawings:
//! - Fast internal UFS 3.1 storage (`internal_data_path`) for `Config/`, `Documents/`, `Inbox/`,
//!   and `eframe.ron` persistence (eliminates `Saving disabled` and slow FUSE I/O).
//! - Background `cc-bg-watch` thread for incoming SAF/Intent files (0-copy atomic UFS rename +
//!   instant `ctx.request_repaint()` wakeup) and Android `onTrimMemory` Scudo heap purge.
//! - Vulkan `MemoryHints::MemoryUsage`, `adapter.limits()`, `PresentMode::AutoVsync`,
//!   hardware 8-bit stencil buffer (`stencil_buffer = 8`), `system_font_fallback: false`, and
//!   desktop `guarded_logic`/`guarded_ui` + clean `on_exit` shutdown.
//! - Mouse, S Pen (hover, side button) and input-method text winit does not forward (`input`), clicks, drags, right
//!   clicks and two-finger navigation made of touches (`touch`), and the fast cores for the interface (`cores`).

#[cfg(any(target_os = "android", test))]
mod cores;
#[cfg(any(target_os = "android", test))]
mod input;
#[cfg(any(target_os = "android", test))]
mod touch;

/// Building a frame's interface allocates a great deal, and Android's hardened allocator is slow at it.
#[cfg(target_os = "android")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(target_os = "android")]
mod android_app {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use android_activity::AndroidApp;
    use cadcraft_engine::{Session, View};
    use cadcraft_ui_egui::{CadApp, Services};

    use crate::cores::Cores;
    use crate::input::{Input, Pipe};

    // Android Bionic Scudo allocator mallopt constants (<malloc.h>).
    const M_PURGE: i32 = -101;
    const M_PURGE_ALL: i32 = -104;
    const STENCIL_BITS: u8 = 8;

    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }

    #[allow(unsafe_code)]
    fn android_purge_allocator() {
        // SAFETY: Documented thread-safe Android Bionic calls releasing already-freed heap pages.
        unsafe {
            if mallopt(M_PURGE_ALL, 0) == 0 {
                let _ = mallopt(M_PURGE, 0);
            }
        }
    }

    fn current_rss_mib() -> u64 {
        let Ok(text) = std::fs::read_to_string("/proc/self/statm") else { return 0 };
        let pages = text.split_whitespace().nth(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        (pages * 4) / 1024
    }

    struct StderrLogger;
    impl log::Log for StderrLogger {
        fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
            meta.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                eprintln!("[cadcraft][{}] {}", record.level(), record.args());
            }
        }
        fn flush(&self) {}
    }

    static LOGGER: StderrLogger = StderrLogger;

    fn wrap_deg(deg: f32) -> f32 {
        if !deg.is_finite() {
            return 0.0;
        }
        let mut d = (deg + 180.0).rem_euclid(360.0) - 180.0;
        if d <= -180.0 {
            d = 180.0;
        }
        if d == 0.0 { 0.0 } else { d }
    }

    #[derive(Clone, Debug, Default)]
    struct ViewportLock {
        lock_angle: bool,
        angle_deg: f32,
        lock_zoom: bool,
        locked_height: Option<f64>,
        lock_view: bool,
        locked_center: Option<(f64, f64)>,
        angle_popup: bool,
    }

    impl ViewportLock {
        fn blocks_zoom(&self) -> bool {
            self.lock_zoom || self.lock_view
        }

        fn enforce(&mut self, view: &mut View) -> bool {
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
    }

    enum BgEvent {
        OpenPath(PathBuf),
        TrimMemory,
    }

    fn spawn_bg_watcher(
        watch_dirs: Vec<PathBuf>,
        docs_dir: PathBuf,
        trim_flag: PathBuf,
        ctx: egui::Context,
        stop: Arc<AtomicBool>,
    ) -> mpsc::Receiver<BgEvent> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("cc-bg-watch".into()).spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut wake = false;
                if trim_flag.exists() && std::fs::remove_file(&trim_flag).is_ok() {
                    android_purge_allocator();
                    let _ = tx.send(BgEvent::TrimMemory);
                    wake = true;
                }
                for dir in &watch_dirs {
                    let Ok(entries) = std::fs::read_dir(dir) else { continue };
                    for entry in entries.flatten() {
                        let src = entry.path();
                        if !src.is_file() {
                            continue;
                        }
                        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
                        if name.starts_with('.') || name.ends_with(".tmp") {
                            continue;
                        }
                        let dest = unique_dest(&docs_dir, &name);
                        let moved = std::fs::rename(&src, &dest).or_else(|_| {
                            let tmp = dest.with_extension("cc_copying");
                            std::fs::copy(&src, &tmp)?;
                            std::fs::rename(&tmp, &dest)?;
                            let _ = std::fs::remove_file(&src);
                            Ok::<(), std::io::Error>(())
                        });
                        if moved.is_ok() {
                            let _ = tx.send(BgEvent::OpenPath(dest));
                            wake = true;
                        }
                    }
                }
                if wake {
                    ctx.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(160));
            }
        });
        rx
    }

    struct AndroidShell {
        cad: CadApp,
        trigger_open: PathBuf,
        bg_rx: mpsc::Receiver<BgEvent>,
        watcher_stop: Arc<AtomicBool>,
        viewport_lock: ViewportLock,
        ui_scale: f32,
        show_perf: bool,
        last_frame: Instant,
        ema_dt_ms: f64,
        /// `None` when it could not be opened: touch and the keyboard still come through winit.
        pipe: Option<Pipe>,
        input: Input,
        /// Keys pressed on the bar, for the next frame.
        taps: Vec<egui::Key>,
        android: AndroidApp,
        keyboard: bool,
        cores: Option<Cores>,
    }

    impl AndroidShell {
        fn new(cc: &eframe::CreationContext<'_>, android: AndroidApp, internal_root: PathBuf, external_root: PathBuf) -> Self {
            let docs_dir = internal_root.join("Documents");
            let fast_inbox = internal_root.join("Inbox");
            let ext_inbox = external_root.join("Inbox");
            let exports_dir = external_root.join("Exports");
            for d in [&docs_dir, &fast_inbox, &ext_inbox, &exports_dir] {
                let _ = std::fs::create_dir_all(d);
            }

            cadcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            cc.egui_ctx.all_styles_mut(|s| s.animation_time = 0.14);

            let trigger_open = internal_root.join(".pick_open");
            let trigger_for_service = trigger_open.clone();
            let exports_for_save = exports_dir.clone();
            let services = Services {
                pick_open: Some(Box::new(move || {
                    let _ = std::fs::write(&trigger_for_service, b"cad");
                    None
                })),
                pick_save: Some(Box::new(move |name: &str| {
                    let clean = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "drawing.dxf".into());
                    Some(exports_for_save.join(clean).to_string_lossy().into_owned())
                })),
                ..Services::default()
            };

            let mut cad = CadApp::new(Session::new(), services);
            if let Some(profile) = cc.storage.and_then(|s| s.get_string(cadcraft_ui_egui::options::PROFILE_KEY)) {
                cad.load_profile(&profile);
            }
            if let Some(prefs) = cc.storage.and_then(|s| s.get_string(cadcraft_ui_egui::PREFS_KEY)) {
                cad.load_prefs(&prefs);
            }
            if let Some(rs) = &cc.wgpu_render_state {
                let stencil = eframe::egui_wgpu::depth_format_from_bits(0, STENCIL_BITS);
                cad.set_wgpu(rs, stencil);
            }

            let ui_scale = 0.95_f32;
            cc.egui_ctx.set_zoom_factor(ui_scale);

            let watcher_stop = Arc::new(AtomicBool::new(false));
            let mut watch_dirs = vec![fast_inbox];
            if ext_inbox != internal_root.join("Inbox") {
                watch_dirs.push(ext_inbox);
            }
            let wake = cc.egui_ctx.clone();
            let pipe = Pipe::open(&internal_root.join("input.fifo"), move || wake.request_repaint())
                .map_err(|error| log::warn!("no mouse, pen hover or input method: {error}"))
                .ok();
            let trim_flag = internal_root.join(".trim_mem");
            let bg_rx = spawn_bg_watcher(watch_dirs, docs_dir, trim_flag, cc.egui_ctx.clone(), watcher_stop.clone());

            Self {
                cad,
                trigger_open,
                bg_rx,
                watcher_stop,
                viewport_lock: ViewportLock::default(),
                ui_scale,
                show_perf: false,
                last_frame: Instant::now(),
                ema_dt_ms: 8.3,
                pipe,
                input: Input::default(),
                taps: Vec::new(),
                android,
                keyboard: false,
                // After the threads started above, which keep every core.
                cores: Cores::claim(),
            }
        }

        fn drain_bg(&mut self, ctx: &egui::Context) {
            while let Ok(ev) = self.bg_rx.try_recv() {
                match ev {
                    BgEvent::OpenPath(dest) => {
                        self.cad.open_path(&dest);
                        ctx.request_repaint();
                    }
                    BgEvent::TrimMemory => {
                        android_purge_allocator();
                        log::info!("cadcraft-android: trimmed memory on Android onTrimMemory (rss={} MiB)", current_rss_mib());
                    }
                }
            }
        }

        fn draw_tablet_bar(&mut self, ctx: &egui::Context, current: Option<View>) {
            let active_fill = egui::Color32::from_rgb(16, 128, 96);
            let idle_fill = egui::Color32::from_rgba_unmultiplied(26, 31, 38, 225);
            let text_col = egui::Color32::from_rgb(235, 242, 248);

            egui::Area::new(egui::Id::new("cadcraft_android_bar"))
                .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(10.0, -34.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(16, 20, 25, 220))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if ui.add(egui::Button::new(egui::RichText::new("Open").size(11.5).color(text_col)).fill(idle_fill)).clicked() {
                                    let _ = std::fs::write(&self.trigger_open, b"cad");
                                }
                                let angle_label = if self.viewport_lock.lock_angle {
                                    format!("Lock {:.0} deg", wrap_deg(self.viewport_lock.angle_deg))
                                } else {
                                    let cur = current.map_or(0.0, |v| wrap_deg(v.twist.to_degrees() as f32));
                                    format!("{:.0} deg", cur)
                                };
                                if ui
                                    .add(
                                        egui::Button::new(egui::RichText::new(angle_label).size(11.5).color(text_col))
                                            .fill(if self.viewport_lock.lock_angle { active_fill } else { idle_fill }),
                                    )
                                    .clicked()
                                {
                                    self.viewport_lock.angle_popup = !self.viewport_lock.angle_popup;
                                }
                                let zl = if self.viewport_lock.blocks_zoom() { "Lock Zoom" } else { "Zoom" };
                                if ui
                                    .add(
                                        egui::Button::new(egui::RichText::new(zl).size(11.5).color(text_col))
                                            .fill(if self.viewport_lock.blocks_zoom() { active_fill } else { idle_fill }),
                                    )
                                    .clicked()
                                {
                                    if self.viewport_lock.lock_view {
                                        self.viewport_lock.lock_view = false;
                                        self.viewport_lock.locked_center = None;
                                    }
                                    self.viewport_lock.lock_zoom = !self.viewport_lock.lock_zoom;
                                    self.viewport_lock.locked_height = if self.viewport_lock.lock_zoom { current.map(|v| v.height) } else { None };
                                }
                                let vl = if self.viewport_lock.lock_view { "Lock Frame" } else { "Frame" };
                                if ui
                                    .add(
                                        egui::Button::new(egui::RichText::new(vl).size(11.5).color(text_col))
                                            .fill(if self.viewport_lock.lock_view { active_fill } else { idle_fill }),
                                    )
                                    .clicked()
                                {
                                    self.viewport_lock.lock_view = !self.viewport_lock.lock_view;
                                    if self.viewport_lock.lock_view {
                                        if let Some(v) = current {
                                            self.viewport_lock.lock_angle = true;
                                            self.viewport_lock.angle_deg = wrap_deg(v.twist.to_degrees() as f32);
                                            self.viewport_lock.lock_zoom = true;
                                            self.viewport_lock.locked_height = Some(v.height);
                                            self.viewport_lock.locked_center = Some((v.center.x, v.center.y));
                                        }
                                    } else {
                                        self.viewport_lock.locked_center = None;
                                    }
                                }
                                // What a drawing command needs from a keyboard, for a tablet without one.
                                for (label, key) in [("Esc", egui::Key::Escape), ("Enter", egui::Key::Enter)] {
                                    if ui.add(egui::Button::new(egui::RichText::new(label).size(11.5).color(text_col)).fill(idle_fill)).clicked() {
                                        self.taps.push(key);
                                    }
                                }
                                let keys = egui::Button::new(egui::RichText::new("Keys").size(11.5).color(text_col));
                                if ui.add(keys.fill(if self.keyboard { active_fill } else { idle_fill })).clicked() {
                                    self.keyboard = !self.keyboard;
                                    if self.keyboard {
                                        self.android.show_soft_input(true);
                                    } else {
                                        self.android.hide_soft_input(false);
                                    }
                                }
                                if ui.add(egui::Button::new(egui::RichText::new("UI-").size(11.0).color(text_col)).fill(idle_fill)).clicked() {
                                    self.ui_scale = (self.ui_scale - 0.05).clamp(0.75, 1.5);
                                    ctx.set_zoom_factor(self.ui_scale);
                                }
                                if ui.add(egui::Button::new(egui::RichText::new("UI+").size(11.0).color(text_col)).fill(idle_fill)).clicked() {
                                    self.ui_scale = (self.ui_scale + 0.05).clamp(0.75, 1.5);
                                    ctx.set_zoom_factor(self.ui_scale);
                                }
                                if ui
                                    .add(
                                        egui::Button::new(egui::RichText::new("FPS").size(11.0).color(text_col))
                                            .fill(if self.show_perf { active_fill } else { idle_fill }),
                                    )
                                    .clicked()
                                {
                                    self.show_perf = !self.show_perf;
                                }
                            });
                        });
                });

            if self.viewport_lock.angle_popup {
                egui::Area::new(egui::Id::new("cadcraft_android_angle_popup"))
                    .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(10.0, -70.0))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(22, 26, 32, 245))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_min_width(210.0);
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut self.viewport_lock.lock_angle, egui::RichText::new("Lock Angle").color(text_col));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("X").clicked() {
                                            self.viewport_lock.angle_popup = false;
                                        }
                                    });
                                });
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::DragValue::new(&mut self.viewport_lock.angle_deg).range(-180.0..=180.0).speed(1.0).suffix(" deg"),
                                    );
                                    if resp.changed() {
                                        self.viewport_lock.angle_deg = wrap_deg(self.viewport_lock.angle_deg);
                                        self.viewport_lock.lock_angle = true;
                                    }
                                    if let Some(v) = current
                                        && ui.small_button("Current").clicked()
                                    {
                                        self.viewport_lock.angle_deg = wrap_deg(v.twist.to_degrees() as f32);
                                        self.viewport_lock.lock_angle = true;
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    for preset in [0.0_f32, -45.0, -30.0, -15.0, 15.0, 30.0, 45.0, 90.0] {
                                        if ui.small_button(format!("{preset:.0}")).clicked() {
                                            self.viewport_lock.angle_deg = preset;
                                            self.viewport_lock.lock_angle = true;
                                        }
                                    }
                                });
                            });
                    });
            }

            if self.show_perf {
                let dt = (self.last_frame.elapsed().as_secs_f64() * 1000.0).clamp(1.0, 250.0);
                self.last_frame = Instant::now();
                self.ema_dt_ms = self.ema_dt_ms * 0.85 + dt * 0.15;
                let fps = 1000.0 / self.ema_dt_ms.max(0.1);
                let text = format!(
                    "ARM64 Vulkan · {fps:.0} fps · {:.1} ms (build {:.1} / draw {:.1}) · RSS {}M",
                    self.ema_dt_ms,
                    self.cad.canvas.build_ms,
                    self.cad.canvas.draw_ms,
                    current_rss_mib(),
                );
                egui::Area::new(egui::Id::new("cadcraft_android_perf"))
                    .anchor(egui::Align2::LEFT_TOP, egui::vec2(10.0, 36.0))
                    .order(egui::Order::Foreground)
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(12, 16, 20, 215))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(text).monospace().size(11.0).color(egui::Color32::from_rgb(90, 232, 175)));
                            });
                    });
            }
        }
    }

    impl eframe::App for AndroidShell {
        fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            self.drain_bg(ctx);
            self.cad.guarded_logic(ctx);
            self.cad.close_path(ctx);
        }

        fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
            let messages = self.pipe.as_mut().map(Pipe::read).unwrap_or_default();
            let asked = self.input.apply(raw, messages, ctx.pixels_per_point());
            if asked.paste {
                // The window's glue holds the text copied here; it sends a paste next frame.
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::RequestPaste);
            }
            if let Some(due) = asked.due {
                ctx.request_repaint_after(Duration::from_secs_f64(due));
            }
            for key in self.taps.drain(..) {
                for pressed in [true, false] {
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
                }
            }
            if self.viewport_lock.blocks_zoom() {
                raw.events.retain(|ev| match ev {
                    egui::Event::Zoom(_) => false,
                    egui::Event::MouseWheel { modifiers, .. } if modifiers.ctrl || modifiers.command || modifiers.mac_cmd => false,
                    _ => true,
                });
            }
            self.cad.raw_input_hook(ctx, raw);
            self.cad.before_input(ctx);
        }

        fn save(&mut self, storage: &mut dyn eframe::Storage) {
            storage.set_string(cadcraft_ui_egui::options::PROFILE_KEY, self.cad.profile_json());
            storage.set_string(cadcraft_ui_egui::PREFS_KEY, self.cad.prefs_json());
            storage.set_string(cadcraft_ui_egui::autosave::PREFS_KEY, cadcraft_ui_egui::autosave::prefs_json());
        }

        fn persist_egui_memory(&self) -> bool {
            false
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            let ctx = ui.ctx().clone();
            if let Ok(state) = self.cad.session.state_mut() {
                let mut v = state.view();
                if self.viewport_lock.enforce(&mut v) {
                    state.set_view_quiet(v);
                }
            }
            self.cad.guarded_ui(ui);
            let current_view = if let Ok(state) = self.cad.session.state_mut() {
                let mut v = state.view();
                if self.viewport_lock.enforce(&mut v) {
                    state.set_view_quiet(v);
                }
                Some(state.view())
            } else {
                None
            };
            self.draw_tablet_bar(&ctx, current_view);
            if !self.taps.is_empty() {
                ctx.request_repaint();
            }
            if let Some(cores) = &mut self.cores {
                cores.tick(Instant::now());
            }
        }

        fn on_exit(&mut self) {
            self.watcher_stop.store(true, Ordering::Relaxed);
            self.cad.cancel_screenshots();
            self.cad.shutdown_autosave();
            android_purge_allocator();
        }
    }

    fn unique_dest(dir: &Path, name: &str) -> PathBuf {
        let clean = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "drawing.dxf".into());
        let candidate = dir.join(&clean);
        if !candidate.exists() {
            return candidate;
        }
        let stem = Path::new(&clean).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "drawing".into());
        let ext = Path::new(&clean).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        for i in 1..10_000 {
            let next = dir.join(format!("{stem}_{i}{ext}"));
            if !next.exists() {
                return next;
            }
        }
        dir.join(clean)
    }

    fn install_io_hooks() {
        cadcraft_engine::cmd::file::set_io(cadcraft_engine::cmd::file::IoHooks {
            read: |b, name| cadcraft_io::read(b, name).map_err(|e| e.to_string()),
            write: |d, name| cadcraft_io::write(d, name).map_err(|e| e.to_string()),
            plot: Some(|d, space, opts| cadcraft_io::plotter::plot(d, space, opts).map_err(|e| e.to_string())),
        });
        cadcraft_engine::cmd::file::set_controlled_read(|b, name, control| {
            cadcraft_io::read_controlled(b, name, control).map_err(|e| e.to_string())
        });
        cadcraft_engine::cmd::file::set_noted_io(cadcraft_engine::cmd::file::NotedIo {
            write: |d, name| cadcraft_io::write_framed_noted(d, name, None).map_err(|e| e.to_string()),
            plot: |d, space, opts| cadcraft_io::plotter::plot_noted(d, space, opts).map_err(|e| e.to_string()),
        });
        cadcraft_engine::cmd::file::set_image_decoder(|b| cadcraft_io::raster::decode(b).map_err(|e| e.to_string()));
        cadcraft_engine::cmd::file::set_write_as(|d, name, o| {
            cadcraft_io::write_with(d, name, &cadcraft_io::SaveOptions { version: o.version, binary: o.binary }).map_err(|e| e.to_string())
        });
        cadcraft_engine::cmd::exchange::set_pdf_import(|bytes, options| cadcraft_io::pdf_read::read_json(bytes, options).map_err(|e| e.to_string()));
        cadcraft_engine::cmd::file::set_entity_codec(cadcraft_engine::cmd::file::EntityCodec {
            groups: cadcraft_io::entity_groups,
            entity: cadcraft_io::entity_from_groups,
        });
        cadcraft_engine::cmd::file::set_entity_sub_record(cadcraft_io::entity_sub_record);
        cadcraft_engine::cmd::file::set_object_records(cadcraft_io::object_records);
        cadcraft_engine::cmd::file::set_proxies_lost(cadcraft_io::proxies_lost);
        cadcraft_engine::cmd::file::set_dwg_compat_lost(cadcraft_io::dwg_compat_lost);
        cadcraft_engine::cmd::file::set_dwg_notes(cadcraft_io::dwg_notes);
    }

    pub fn run(app: AndroidApp) {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Info);
        install_io_hooks();

        let internal_root = app
            .internal_data_path()
            .or_else(|| app.external_data_path())
            .unwrap_or_else(|| PathBuf::from("/data/local/tmp/cadcraft"));
        let external_root = app.external_data_path().unwrap_or_else(|| internal_root.clone());

        let config_dir = internal_root.join("Config");
        let _ = std::fs::create_dir_all(&config_dir);
        cadcraft_engine::settings_dir::set(Some(config_dir));

        let android = app.clone();
        let mut options = eframe::NativeOptions {
            android_app: Some(app),
            stencil_buffer: STENCIL_BITS,
            system_font_fallback: false,
            persist_window: false,
            persistence_path: Some(internal_root.join("eframe.ron")),
            ..Default::default()
        };
        options.wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoVsync;
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
            create.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
            create.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
            let default_desc = create.device_descriptor.clone();
            create.device_descriptor = Arc::new(move |adapter| {
                if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
                    return default_desc(adapter);
                }
                eframe::wgpu::DeviceDescriptor {
                    label: Some("cadcraft android window"),
                    required_limits: adapter.limits(),
                    memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
                    ..Default::default()
                }
            });
        }

        if let Err(e) = eframe::run_native(
            "CADCraft",
            options,
            Box::new(move |cc| Ok(Box::new(AndroidShell::new(cc, android, internal_root, external_root)))),
        ) {
            log::error!("cadcraft-android terminated with error: {e}");
        }
    }
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn android_main(app: android_activity::AndroidApp) {
    android_app::run(app);
}
