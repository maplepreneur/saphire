//! Main control window (GTK4 + libadwaita).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use anyhow::Result;
use gtk4::gdk::{MemoryFormat, MemoryTexture};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, Box as GtkBox, Button, ContentFit, DropDown, Entry, Frame, Label,
    Orientation, Picture, Scale, SpinButton, Switch,
};
use libadwaita::prelude::*;
use libadwaita::{ActionRow, Application, ApplicationWindow, HeaderBar, PreferencesGroup};
use tokio::runtime::Runtime;

use crate::config::{resolution_dims, resolution_label, Config, FPS_OPTIONS, RESOLUTIONS};
use crate::ipc::Client;
use crate::preview::{FramingShared, PreviewWorker};
use crate::session;
use crate::status::{FixStatus, VIRTUAL_DEV};

const APP_ID: &str = "org.voxelnorth.Saphire";

struct UiState {
    rt: Arc<Runtime>,
    status_label: Label,
    mode_label: Label,
    feedback: Label,
    res_drop: DropDown,
    fps_drop: DropDown,
    zoom_spin: SpinButton,
    pan_x_spin: SpinButton,
    pan_y_spin: SpinButton,
    preview_picture: Picture,
    preview_status: Label,
    framing: FramingShared,
    /// Guards against double-clicks while a long pkexec op is in flight.
    busy: Arc<AtomicBool>,
}

/// Labeled slider + spin for zoom/pan (full-width, easy to drag or type).
fn framing_control(
    title: &str,
    subtitle: &str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
) -> (ActionRow, SpinButton) {
    let adj = Adjustment::new(value, min, max, step, step * 5.0, 0.0);
    let scale = Scale::new(Orientation::Horizontal, Some(&adj));
    scale.set_draw_value(false);
    scale.set_hexpand(true);
    scale.set_width_request(160);
    scale.set_digits(0);
    scale.set_valign(Align::Center);

    let spin = SpinButton::new(Some(&adj), step, 0);
    spin.set_width_chars(4);
    spin.set_valign(Align::Center);
    spin.set_adjustment(&adj);

    let box_ = GtkBox::new(Orientation::Horizontal, 10);
    box_.set_valign(Align::Center);
    box_.set_hexpand(true);
    box_.append(&scale);
    box_.append(&spin);

    let row = ActionRow::new();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.add_suffix(&box_);
    row.set_activatable(false);
    (row, spin)
}

pub fn run() -> Result<()> {
    let rt = Arc::new(Runtime::new()?);
    rt.block_on(crate::app::ensure_daemon())?;

    let app = Application::builder().application_id(APP_ID).build();
    let rt_for_activate = Arc::clone(&rt);

    app.connect_activate(move |app| {
        // Prefer raising an existing window (second launch / tray "Open Saphire…")
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        if let Err(e) = build_window(app, Arc::clone(&rt_for_activate)) {
            eprintln!("saphire: UI failed: {e:#}");
            app.quit();
        }
    });

    // Do **not** pass process argv into GtkApplication — `saphire preferences`
    // would be treated as a file open request ("This application can not open files").
    let code = app.run_with_args::<String>(&[]);
    if code != gtk4::glib::ExitCode::SUCCESS {
        anyhow::bail!("window exited with {code:?}");
    }
    Ok(())
}

fn status_block(s: &FixStatus) -> String {
    s.detail_lines().join("\n")
}

fn res_index(label: &str) -> u32 {
    RESOLUTIONS.iter().position(|r| *r == label).unwrap_or(2) as u32 // default 1080p
}

fn fps_index(fps: u32) -> u32 {
    FPS_OPTIONS.iter().position(|f| *f == fps).unwrap_or(0) as u32
}

/// Run a D-Bus client op off the GTK thread, then apply the result on the main loop.
/// Blocking `rt.block_on` on the GTK thread freezes/crashes the window during pkexec.
///
/// GTK widgets are not `Send`, so we deliver results through an `mpsc` channel and
/// poll it with a main-thread timeout source.
fn run_ipc<F>(state: &Rc<RefCell<UiState>>, busy_msg: &str, work: F)
where
    F: FnOnce(&Runtime) -> Result<FixStatus, String> + Send + 'static,
{
    let rt = {
        let st = state.borrow();
        if st.busy.swap(true, Ordering::SeqCst) {
            st.feedback
                .set_text("Please wait — an operation is already running…");
            return;
        }
        st.feedback.set_text(busy_msg);
        Arc::clone(&st.rt)
    };

    let (tx, rx) = std::sync::mpsc::channel::<Result<FixStatus, String>>();

    thread::spawn(move || {
        let result = work(&rt);
        let _ = tx.send(result);
    });

    let state = Rc::clone(state);
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        match rx.try_recv() {
            Ok(result) => {
                let st = state.borrow();
                st.busy.store(false, Ordering::SeqCst);
                match result {
                    Ok(s) => {
                        st.status_label.set_text(&status_block(&s));
                        st.mode_label.set_text(&s.mode_summary());
                        st.res_drop
                            .set_selected(res_index(resolution_label(s.width, s.height).as_str()));
                        st.fps_drop.set_selected(fps_index(s.fps));
                        st.zoom_spin.set_value(s.zoom as f64);
                        st.pan_x_spin.set_value(s.pan_x as f64);
                        st.pan_y_spin.set_value(s.pan_y as f64);
                        st.framing.set_applied(s.zoom, s.pan_x, s.pan_y);
                        st.framing.set_output(s.width, s.height);
                        let note = if s.active {
                            if s.camera_present {
                                "Relay started. In Meet pick “Saphire”."
                            } else {
                                "Relay service is up but Opal USB was not seen."
                            }
                        } else {
                            "Done."
                        };
                        st.feedback.set_text(note);
                    }
                    Err(e) => {
                        st.feedback.set_text(&format!("Error: {e}"));
                    }
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let st = state.borrow();
                st.busy.store(false, Ordering::SeqCst);
                st.feedback
                    .set_text("Error: background task ended unexpectedly");
                glib::ControlFlow::Break
            }
        }
    });
}

fn build_window(app: &Application, rt: Arc<Runtime>) -> Result<()> {
    let initial = rt.block_on(async {
        let client = Client::connect().await?;
        client.get_status().await
    })?;

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Saphire")
        .default_width(520)
        .default_height(900)
        .build();

    let header = HeaderBar::new();
    header.set_title_widget(Some(&Label::new(Some("Saphire"))));

    let content = GtkBox::new(Orientation::Vertical, 0);
    content.append(&header);

    let page = GtkBox::new(Orientation::Vertical, 18);
    page.set_margin_top(18);
    page.set_margin_bottom(18);
    page.set_margin_start(18);
    page.set_margin_end(18);

    // ── Status ──────────────────────────────────────────────────────
    let status_group = PreferencesGroup::new();
    status_group.set_title("Status");
    status_group.set_description(Some(
        "Opal C1 virtual camera relay. Apps should use “Saphire”.",
    ));

    let status_label = Label::new(Some(&status_block(&initial)));
    status_label.set_wrap(true);
    status_label.set_xalign(0.0);
    status_label.add_css_class("dim-label");

    let status_row = ActionRow::new();
    status_row.set_title("Relay");
    status_row.add_suffix(&status_label);
    status_group.add(&status_row);

    let mode_label = Label::new(Some(&initial.mode_summary()));
    mode_label.set_xalign(0.0);
    let mode_row = ActionRow::new();
    mode_row.set_title("Mode");
    mode_row.add_suffix(&mode_label);
    status_group.add(&mode_row);

    let power_box = GtkBox::new(Orientation::Horizontal, 8);
    power_box.set_halign(Align::Start);
    power_box.add_css_class("linked");

    let start_btn = Button::with_label("Start");
    let stop_btn = Button::with_label("Stop");
    let refresh_btn = Button::with_label("Refresh");
    power_box.append(&start_btn);
    power_box.append(&stop_btn);
    power_box.append(&refresh_btn);

    let power_row = ActionRow::new();
    power_row.set_title("Power");
    power_row.set_subtitle("Start or stop the continuous camera relay");
    power_row.add_suffix(&power_box);
    status_group.add(&power_row);

    page.append(&status_group);

    // ── Stream settings ─────────────────────────────────────────────
    let stream_group = PreferencesGroup::new();
    stream_group.set_title("Virtual camera output");
    stream_group.set_description(Some(
        "What Meet/Zoom sees. The Opal is always captured at 4K, then cropped and \
         scaled to this size. Prefer 1080p@30 for calls (light for browsers).",
    ));

    let res_drop = DropDown::from_strings(RESOLUTIONS);
    res_drop.set_selected(res_index(
        resolution_label(initial.width, initial.height).as_str(),
    ));
    res_drop.set_valign(Align::Center);
    let res_row = ActionRow::new();
    res_row.set_title("Output resolution");
    res_row.set_subtitle("4K sensor → this size after zoom/center");
    res_row.add_suffix(&res_drop);
    stream_group.add(&res_row);

    let fps_owned: Vec<String> = FPS_OPTIONS.iter().map(|f| format!("{f} fps")).collect();
    let fps_refs: Vec<&str> = fps_owned.iter().map(|s| s.as_str()).collect();
    let fps_drop = DropDown::from_strings(&fps_refs);
    fps_drop.set_selected(fps_index(initial.fps));
    fps_drop.set_valign(Align::Center);
    let fps_row = ActionRow::new();
    fps_row.set_title("Frame rate");
    fps_row.add_suffix(&fps_drop);
    stream_group.add(&fps_row);

    page.append(&stream_group);

    // ── Framing: crop inside 4K, then scale to output (e.g. 1080p) ──
    let frame_group = PreferencesGroup::new();
    frame_group.set_title("Framing — zoom & center");
    frame_group.set_description(Some(
        "Drag the sliders to preview instantly, then Apply to push framing to Meet/Zoom. \
         Opal is captured at 4K; output above is what apps receive (prefer 1080p).",
    ));

    // Live preview of Saphire + client-side crop for unapplied slider values
    let preview_picture = Picture::new();
    preview_picture.set_content_fit(ContentFit::Contain);
    preview_picture.set_size_request(480, 270);
    preview_picture.set_hexpand(true);
    preview_picture.set_can_shrink(true);

    let preview_frame = Frame::new(Some("Preview"));
    preview_frame.set_child(Some(&preview_picture));
    preview_frame.set_margin_top(4);
    preview_frame.set_margin_bottom(4);
    preview_frame.set_margin_start(4);
    preview_frame.set_margin_end(4);

    let preview_status = Label::new(Some(
        "Waiting for Saphire feed… start the relay if this stays blank.",
    ));
    preview_status.set_wrap(true);
    preview_status.set_xalign(0.0);
    preview_status.add_css_class("dim-label");
    preview_status.set_margin_start(8);
    preview_status.set_margin_end(8);
    preview_status.set_margin_bottom(8);

    let preview_box = GtkBox::new(Orientation::Vertical, 4);
    preview_box.append(&preview_frame);
    preview_box.append(&preview_status);

    let (zoom_row, zoom_spin) = framing_control(
        "Zoom %",
        "100 = full frame · 160–200 = tighter headshot from 4K",
        initial.zoom as f64,
        100.0,
        400.0,
        5.0,
    );
    frame_group.add(&zoom_row);

    let (pan_x_row, pan_x_spin) = framing_control(
        "Pan horizontal",
        "−100 left · 0 center · +100 right",
        initial.pan_x as f64,
        -100.0,
        100.0,
        5.0,
    );
    frame_group.add(&pan_x_row);

    let (pan_y_row, pan_y_spin) = framing_control(
        "Pan vertical",
        "−100 up · 0 center · +100 down",
        initial.pan_y as f64,
        -100.0,
        100.0,
        5.0,
    );
    frame_group.add(&pan_y_row);

    let frame_btn_box = GtkBox::new(Orientation::Horizontal, 8);
    frame_btn_box.set_valign(Align::Center);
    frame_btn_box.set_halign(Align::End);
    let apply_btn = Button::with_label("Apply");
    apply_btn.add_css_class("suggested-action");
    apply_btn.set_tooltip_text(Some(
        "Save output size + zoom/pan and update the Saphire virtual camera",
    ));
    let reset_frame_btn = Button::with_label("Reset to full frame");
    reset_frame_btn.set_tooltip_text(Some(
        "Zoom 100%, pan 0 — preview updates immediately; Apply for Meet",
    ));
    frame_btn_box.append(&reset_frame_btn);
    frame_btn_box.append(&apply_btn);
    let apply_row = ActionRow::new();
    apply_row.set_title("Apply framing");
    apply_row.set_subtitle("Pushes the preview crop to the live Saphire camera");
    apply_row.add_suffix(&frame_btn_box);
    frame_group.add(&apply_row);

    // Preview sits above the sliders for natural “see then adjust” flow
    page.append(&preview_box);
    page.append(&frame_group);

    // ── Desktop & hotkeys ───────────────────────────────────────────
    let user_cfg = Config::load().unwrap_or_default();

    let desktop_group = PreferencesGroup::new();
    desktop_group.set_title("Desktop");
    desktop_group.set_description(Some(
        "Appearance and global shortcuts (GNOME / Zorin). Changes apply immediately.",
    ));

    let hide_dash_switch = Switch::new();
    hide_dash_switch.set_active(user_cfg.hide_dash_icon);
    hide_dash_switch.set_valign(Align::Center);
    let hide_dash_row = ActionRow::new();
    hide_dash_row.set_title("Hide from app grid / dash");
    hide_dash_row.set_subtitle("Removes Saphire from the launcher list");
    hide_dash_row.add_suffix(&hide_dash_switch);
    hide_dash_row.set_activatable_widget(Some(&hide_dash_switch));
    desktop_group.add(&hide_dash_row);

    let hide_tray_switch = Switch::new();
    hide_tray_switch.set_active(user_cfg.hide_tray_icon);
    hide_tray_switch.set_valign(Align::Center);
    let hide_tray_row = ActionRow::new();
    hide_tray_row.set_title("Hide tray icon");
    hide_tray_row
        .set_subtitle("Hides the gem in the system tray (use hotkeys or `saphire` to control)");
    hide_tray_row.add_suffix(&hide_tray_switch);
    hide_tray_row.set_activatable_widget(Some(&hide_tray_switch));
    desktop_group.add(&hide_tray_row);

    let hotkeys_switch = Switch::new();
    hotkeys_switch.set_active(user_cfg.hotkeys_enabled);
    hotkeys_switch.set_valign(Align::Center);
    let hotkeys_row = ActionRow::new();
    hotkeys_row.set_title("Enable global hotkeys");
    hotkeys_row.set_subtitle("Registers shortcuts with GNOME Settings");
    hotkeys_row.add_suffix(&hotkeys_switch);
    hotkeys_row.set_activatable_widget(Some(&hotkeys_switch));
    desktop_group.add(&hotkeys_row);

    let toggle_entry = Entry::new();
    toggle_entry.set_text(&session::from_gnome_accelerator(&user_cfg.hotkey_toggle));
    toggle_entry.set_placeholder_text(Some("Super+Shift+S"));
    toggle_entry.set_width_chars(18);
    toggle_entry.set_valign(Align::Center);
    let toggle_hk_row = ActionRow::new();
    toggle_hk_row.set_title("Toggle camera");
    toggle_hk_row.set_subtitle("Default Super+Shift+S — shows a notification");
    toggle_hk_row.add_suffix(&toggle_entry);
    desktop_group.add(&toggle_hk_row);

    let settings_entry = Entry::new();
    settings_entry.set_text(&session::from_gnome_accelerator(&user_cfg.hotkey_settings));
    settings_entry.set_placeholder_text(Some("Super+Shift+Ctrl+S"));
    settings_entry.set_width_chars(18);
    settings_entry.set_valign(Align::Center);
    let settings_hk_row = ActionRow::new();
    settings_hk_row.set_title("Open settings");
    settings_hk_row.set_subtitle("Default Super+Shift+Ctrl+S");
    settings_hk_row.add_suffix(&settings_entry);
    desktop_group.add(&settings_hk_row);

    let apply_desktop_btn = Button::with_label("Apply desktop settings");
    apply_desktop_btn.add_css_class("suggested-action");
    apply_desktop_btn.set_halign(Align::Start);
    let apply_desktop_row = ActionRow::new();
    apply_desktop_row.set_title("Apply");
    apply_desktop_row.set_subtitle("Save config and update GNOME keybindings");
    apply_desktop_row.add_suffix(&apply_desktop_btn);
    desktop_group.add(&apply_desktop_row);

    page.append(&desktop_group);

    // ── Install ─────────────────────────────────────────────────────
    let install_group = PreferencesGroup::new();
    install_group.set_title("Installation");
    install_group.set_description(Some(
        "Installs v4l2loopback, udev rules, and the systemd relay. Requires admin.",
    ));

    let install_btn = Button::with_label("Install fix");
    install_btn.add_css_class("suggested-action");
    let uninstall_btn = Button::with_label("Uninstall fix");
    uninstall_btn.add_css_class("destructive-action");

    let inst_box = GtkBox::new(Orientation::Horizontal, 8);
    inst_box.set_halign(Align::Start);
    inst_box.append(&install_btn);
    inst_box.append(&uninstall_btn);

    let inst_row = ActionRow::new();
    inst_row.set_title("Virtual camera fix");
    inst_row.add_suffix(&inst_box);
    install_group.add(&inst_row);

    page.append(&install_group);

    // ── Help ────────────────────────────────────────────────────────
    let help_group = PreferencesGroup::new();
    help_group.set_title("Tips");
    let help = Label::new(Some(
        "• In Zoom/Meet pick “Saphire”, not the raw Opal device.\n\
         • Pipeline: Opal 4K in → zoom/center → virtual cam out (e.g. 1080p).\n\
         • Set output to 1080p@30 for calls; zoom ~150–200% for a tighter headshot.\n\
         • Stopping the relay no longer kills browsers that were using Saphire.\n\
         • Super+Shift+S toggles the camera (notification + wait for the LED).\n\
         • Super+Shift+Ctrl+S opens this window (hotkeys are customizable above).\n\
         • Camera LED stays on while the relay is running.",
    ));
    help.set_wrap(true);
    help.set_xalign(0.0);
    help.add_css_class("dim-label");
    let help_row = ActionRow::new();
    help_row.set_title("Using Saphire");
    help_row.add_suffix(&help);
    help_group.add(&help_row);
    page.append(&help_group);

    let feedback = Label::new(Some(""));
    feedback.set_wrap(true);
    feedback.set_xalign(0.0);
    feedback.add_css_class("dim-label");
    page.append(&feedback);

    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .child(&page)
        .vexpand(true)
        .build();
    content.append(&scroll);
    window.set_content(Some(&content));

    let framing = FramingShared::new(
        initial.zoom,
        initial.pan_x,
        initial.pan_y,
        initial.width,
        initial.height,
    );

    let state = Rc::new(RefCell::new(UiState {
        rt: Arc::clone(&rt),
        status_label: status_label.clone(),
        mode_label: mode_label.clone(),
        feedback: feedback.clone(),
        res_drop: res_drop.clone(),
        fps_drop: fps_drop.clone(),
        zoom_spin: zoom_spin.clone(),
        pan_x_spin: pan_x_spin.clone(),
        pan_y_spin: pan_y_spin.clone(),
        preview_picture: preview_picture.clone(),
        preview_status: preview_status.clone(),
        framing: framing.clone(),
        busy: Arc::new(AtomicBool::new(false)),
    }));

    // Live preview worker → UI channel
    let (preview_tx, preview_rx) = std::sync::mpsc::sync_channel(1);
    let preview_worker = PreviewWorker::start(VIRTUAL_DEV.into(), framing.clone(), preview_tx);
    // Keep worker alive for the window lifetime (moved into destroy handler)
    let preview_worker = Rc::new(RefCell::new(Some(preview_worker)));

    {
        let state = Rc::clone(&state);
        glib::timeout_add_local(
            std::time::Duration::from_millis(50),
            move || match preview_rx.try_recv() {
                Ok(frame) => {
                    let st = state.borrow();
                    let stride = frame.width as usize * 3;
                    let bytes = glib::Bytes::from_owned(frame.rgb);
                    match MemoryTexture::new(
                        frame.width as i32,
                        frame.height as i32,
                        MemoryFormat::R8g8b8,
                        &bytes,
                        stride,
                    ) {
                        tex => {
                            st.preview_picture.set_paintable(Some(&tex));
                            st.preview_status.set_text(
                                "Live preview · drag zoom/pan to crop · Apply updates Meet/Zoom",
                            );
                        }
                    }
                    glib::ControlFlow::Continue
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let st = state.borrow();
                    st.preview_status
                        .set_text("Preview stopped. Close and reopen settings to restart.");
                    glib::ControlFlow::Break
                }
            },
        );
    }

    // Keep framing shared knobs in sync with sliders (instant client-side crop)
    {
        let framing_z = framing.clone();
        let z = zoom_spin.clone();
        let px = pan_x_spin.clone();
        let py = pan_y_spin.clone();
        zoom_spin.connect_value_changed(move |_| {
            framing_z.set_target(
                z.value().round() as i32,
                px.value().round() as i32,
                py.value().round() as i32,
            );
        });
        let framing_x = framing.clone();
        let z = zoom_spin.clone();
        let px = pan_x_spin.clone();
        let py = pan_y_spin.clone();
        pan_x_spin.connect_value_changed(move |_| {
            framing_x.set_target(
                z.value().round() as i32,
                px.value().round() as i32,
                py.value().round() as i32,
            );
        });
        let framing_y = framing.clone();
        let z = zoom_spin.clone();
        let px = pan_x_spin.clone();
        let py = pan_y_spin.clone();
        pan_y_spin.connect_value_changed(move |_| {
            framing_y.set_target(
                z.value().round() as i32,
                px.value().round() as i32,
                py.value().round() as i32,
            );
        });
    }

    // Stop preview when the window closes
    {
        let preview_worker = Rc::clone(&preview_worker);
        window.connect_close_request(move |_| {
            if let Some(w) = preview_worker.borrow_mut().take() {
                w.stop();
            }
            glib::Propagation::Proceed
        });
    }

    {
        let state = Rc::clone(&state);
        start_btn.connect_clicked(move |_| {
            run_ipc(&state, "Starting relay (admin prompt if needed)…", |rt| {
                rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.start().await.map_err(|e| e.to_string())
                })
            });
        });
    }
    {
        let state = Rc::clone(&state);
        stop_btn.connect_clicked(move |_| {
            run_ipc(&state, "Stopping relay…", |rt| {
                rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.stop().await.map_err(|e| e.to_string())
                })
            });
        });
    }
    {
        let state = Rc::clone(&state);
        refresh_btn.connect_clicked(move |_| {
            run_ipc(&state, "Refreshing…", |rt| {
                rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.get_status().await.map_err(|e| e.to_string())
                })
            });
        });
    }
    {
        let state = Rc::clone(&state);
        apply_btn.connect_clicked(move |_| {
            let (label, fps, w, h, zoom, pan_x, pan_y) = {
                let st = state.borrow();
                let res_i = st.res_drop.selected() as usize;
                let fps_i = st.fps_drop.selected() as usize;
                let label = RESOLUTIONS.get(res_i).copied().unwrap_or("1080p");
                let fps = FPS_OPTIONS.get(fps_i).copied().unwrap_or(30);
                let Some((w, h)) = resolution_dims(label) else {
                    st.feedback.set_text("Unknown resolution");
                    return;
                };
                let zoom = st.zoom_spin.value().round() as i32;
                let pan_x = st.pan_x_spin.value().round() as i32;
                let pan_y = st.pan_y_spin.value().round() as i32;
                (label.to_string(), fps, w, h, zoom, pan_x, pan_y)
            };
            let msg = format!("Applying {label} @ {fps} · zoom {zoom}% · pan {pan_x},{pan_y}…");
            // Optimistically update preview base so relative crop stays accurate after Apply
            {
                let st = state.borrow();
                st.framing.set_output(w, h);
                st.framing.set_applied(zoom, pan_x, pan_y);
            }
            run_ipc(&state, &msg, move |rt| {
                let s = rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.set_mode(w, h, fps, zoom, pan_x, pan_y)
                        .await
                        .map_err(|e| e.to_string())
                })?;
                let mut cfg = Config::load().unwrap_or_default();
                cfg.last_resolution = label;
                cfg.last_fps = fps;
                let _ = cfg.save();
                Ok(s)
            });
        });
    }
    {
        let state = Rc::clone(&state);
        reset_frame_btn.connect_clicked(move |_| {
            let st = state.borrow();
            st.zoom_spin.set_value(100.0);
            st.pan_x_spin.set_value(0.0);
            st.pan_y_spin.set_value(0.0);
            st.framing.set_target(100, 0, 0);
            st.feedback.set_text(
                "Preview reset to full frame — click Apply so Meet/Zoom get the same crop.",
            );
        });
    }
    {
        let state = Rc::clone(&state);
        let hide_dash_switch = hide_dash_switch.clone();
        let hide_tray_switch = hide_tray_switch.clone();
        let hotkeys_switch = hotkeys_switch.clone();
        let toggle_entry = toggle_entry.clone();
        let settings_entry = settings_entry.clone();
        apply_desktop_btn.connect_clicked(move |_| {
            let st = state.borrow();
            let mut cfg = Config::load().unwrap_or_default();
            cfg.hide_dash_icon = hide_dash_switch.is_active();
            cfg.hide_tray_icon = hide_tray_switch.is_active();
            cfg.hotkeys_enabled = hotkeys_switch.is_active();

            let toggle_raw = toggle_entry.text().to_string();
            let settings_raw = settings_entry.text().to_string();
            match session::to_gnome_accelerator(&toggle_raw) {
                Ok(a) => cfg.hotkey_toggle = a,
                Err(e) => {
                    st.feedback
                        .set_text(&format!("Toggle hotkey invalid: {e}"));
                    return;
                }
            }
            match session::to_gnome_accelerator(&settings_raw) {
                Ok(a) => cfg.hotkey_settings = a,
                Err(e) => {
                    st.feedback
                        .set_text(&format!("Settings hotkey invalid: {e}"));
                    return;
                }
            }

            // Normalize entry fields to pretty form
            toggle_entry.set_text(&session::from_gnome_accelerator(&cfg.hotkey_toggle));
            settings_entry.set_text(&session::from_gnome_accelerator(&cfg.hotkey_settings));

            if let Err(e) = cfg.save() {
                st.feedback.set_text(&format!("Could not save config: {e}"));
                return;
            }
            match session::apply(&cfg) {
                Ok(()) => {
                    let mut msg = format!(
                        "Desktop settings saved. Toggle: {} · Settings: {}",
                        session::from_gnome_accelerator(&cfg.hotkey_toggle),
                        session::from_gnome_accelerator(&cfg.hotkey_settings)
                    );
                    if cfg.hide_tray_icon {
                        msg.push_str(" · Tray hidden (takes effect within a few seconds).");
                    }
                    if cfg.hide_tray_icon && cfg.hide_dash_icon && !cfg.hotkeys_enabled {
                        msg.push_str(
                            " Warning: tray, dash, and hotkeys are all off — use `saphire` in a terminal.",
                        );
                    }
                    st.feedback.set_text(&msg);
                }
                Err(e) => {
                    st.feedback
                        .set_text(&format!("Saved config, but applying failed: {e:#}"));
                }
            }
        });
    }
    {
        let state = Rc::clone(&state);
        install_btn.connect_clicked(move |_| {
            run_ipc(&state, "Installing fix (admin prompt)…", |rt| {
                rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.install().await.map_err(|e| e.to_string())
                })
            });
        });
    }
    {
        let state = Rc::clone(&state);
        uninstall_btn.connect_clicked(move |_| {
            run_ipc(&state, "Uninstalling fix (admin prompt)…", |rt| {
                rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.uninstall().await.map_err(|e| e.to_string())
                })
            });
        });
    }

    window.present();
    Ok(())
}
