//! Main control window (GTK4 + libadwaita).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use anyhow::Result;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, DropDown, Entry, Label, Orientation, Switch};
use libadwaita::prelude::*;
use libadwaita::{ActionRow, Application, ApplicationWindow, HeaderBar, PreferencesGroup};
use tokio::runtime::Runtime;

use crate::config::{resolution_dims, resolution_label, Config, FPS_OPTIONS, RESOLUTIONS};
use crate::ipc::Client;
use crate::session;
use crate::status::FixStatus;

const APP_ID: &str = "org.voxelnorth.Saphire";

struct UiState {
    rt: Arc<Runtime>,
    status_label: Label,
    mode_label: Label,
    feedback: Label,
    res_drop: DropDown,
    fps_drop: DropDown,
    /// Guards against double-clicks while a long pkexec op is in flight.
    busy: Arc<AtomicBool>,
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
    RESOLUTIONS
        .iter()
        .position(|r| *r == label)
        .unwrap_or(2) as u32 // default 1080p
}

fn fps_index(fps: u32) -> u32 {
    FPS_OPTIONS
        .iter()
        .position(|f| *f == fps)
        .unwrap_or(0) as u32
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
                        st.res_drop.set_selected(res_index(
                            resolution_label(s.width, s.height).as_str(),
                        ));
                        st.fps_drop.set_selected(fps_index(s.fps));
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
                st.feedback.set_text("Error: background task ended unexpectedly");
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
        .default_width(460)
        .default_height(640)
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
    stream_group.set_title("Stream");
    stream_group.set_description(Some(
        "1080p@30 is recommended for Meet/Zoom. 4K is heavy and some browsers ignore it.",
    ));

    let res_drop = DropDown::from_strings(RESOLUTIONS);
    res_drop.set_selected(res_index(
        resolution_label(initial.width, initial.height).as_str(),
    ));
    res_drop.set_valign(Align::Center);
    let res_row = ActionRow::new();
    res_row.set_title("Resolution");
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

    let apply_btn = Button::with_label("Apply stream settings");
    apply_btn.add_css_class("suggested-action");
    apply_btn.set_halign(Align::Start);
    let apply_row = ActionRow::new();
    apply_row.set_title("Apply");
    apply_row.set_subtitle("Restarts the relay briefly");
    apply_row.add_suffix(&apply_btn);
    stream_group.add(&apply_row);

    page.append(&stream_group);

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
    hide_tray_row.set_subtitle(
        "Hides the gem in the system tray (use hotkeys or `saphire` to control)",
    );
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
        "• In Zoom/Meet/OBS pick “Saphire”, not the raw Opal device.\n\
         • Super+Shift+S toggles the camera (notification + wait for the LED).\n\
         • Super+Shift+Ctrl+S opens this window (hotkeys are customizable above).\n\
         • Prefer 1080p@30 for calls. 4K@30 keeps the CPU hot and confuses some browsers.\n\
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

    let state = Rc::new(RefCell::new(UiState {
        rt: Arc::clone(&rt),
        status_label: status_label.clone(),
        mode_label: mode_label.clone(),
        feedback: feedback.clone(),
        res_drop: res_drop.clone(),
        fps_drop: fps_drop.clone(),
        busy: Arc::new(AtomicBool::new(false)),
    }));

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
            let (label, fps, w, h) = {
                let st = state.borrow();
                let res_i = st.res_drop.selected() as usize;
                let fps_i = st.fps_drop.selected() as usize;
                let label = RESOLUTIONS.get(res_i).copied().unwrap_or("1080p");
                let fps = FPS_OPTIONS.get(fps_i).copied().unwrap_or(30);
                let Some((w, h)) = resolution_dims(label) else {
                    st.feedback.set_text("Unknown resolution");
                    return;
                };
                (label.to_string(), fps, w, h)
            };
            let msg = format!("Applying {label} @ {fps} fps…");
            run_ipc(&state, &msg, move |rt| {
                let s = rt.block_on(async {
                    let c = Client::connect().await.map_err(|e| e.to_string())?;
                    c.set_mode(w, h, fps).await.map_err(|e| e.to_string())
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
            run_ipc(
                &state,
                "Installing fix (admin prompt)…",
                |rt| {
                    rt.block_on(async {
                        let c = Client::connect().await.map_err(|e| e.to_string())?;
                        c.install().await.map_err(|e| e.to_string())
                    })
                },
            );
        });
    }
    {
        let state = Rc::clone(&state);
        uninstall_btn.connect_clicked(move |_| {
            run_ipc(
                &state,
                "Uninstalling fix (admin prompt)…",
                |rt| {
                    rt.block_on(async {
                        let c = Client::connect().await.map_err(|e| e.to_string())?;
                        c.uninstall().await.map_err(|e| e.to_string())
                    })
                },
            );
        });
    }

    window.present();
    Ok(())
}
