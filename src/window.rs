//! Main control window (GTK4 + libadwaita).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, DropDown, Label, Orientation};
use libadwaita::prelude::*;
use libadwaita::{ActionRow, Application, ApplicationWindow, HeaderBar, PreferencesGroup};
use tokio::runtime::Runtime;

use crate::config::{resolution_dims, resolution_label, Config, FPS_OPTIONS, RESOLUTIONS};
use crate::ipc::Client;
use crate::status::FixStatus;

const APP_ID: &str = "org.voxelnorth.Saphire";

struct UiState {
    rt: Arc<Runtime>,
    status_label: Label,
    mode_label: Label,
    feedback: Label,
    res_drop: DropDown,
    fps_drop: DropDown,
}

pub fn run() -> Result<()> {
    let rt = Arc::new(Runtime::new()?);
    rt.block_on(crate::app::ensure_daemon())?;

    let app = Application::builder().application_id(APP_ID).build();
    let rt_for_activate = Arc::clone(&rt);

    app.connect_activate(move |app| {
        if let Err(e) = build_window(app, Arc::clone(&rt_for_activate)) {
            eprintln!("saphire: UI failed: {e:#}");
            app.quit();
        }
    });

    let code = app.run();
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
        .unwrap_or(0) as u32
}

fn fps_index(fps: u32) -> u32 {
    FPS_OPTIONS
        .iter()
        .position(|f| *f == fps)
        .unwrap_or(0) as u32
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
        "Opal C1 virtual camera relay. Apps should use “Opal C1 (Virtual)”.",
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
        "Lower resolution cools the CPU. Sensor is 30 fps; 15/10 drop frames after capture.",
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
        "• In Zoom/Meet/OBS pick “Opal C1 (Virtual)”, not the raw Opal device.\n\
         • 4K@30 keeps the CPU hot; try 1080p@30 for calls.\n\
         • If install fails on Secure Boot, sign v4l2loopback (MOK) then retry.\n\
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
    }));

    let apply_status = {
        let state = Rc::clone(&state);
        move |s: &FixStatus| {
            let st = state.borrow();
            st.status_label.set_text(&status_block(s));
            st.mode_label.set_text(&s.mode_summary());
            st.res_drop
                .set_selected(res_index(resolution_label(s.width, s.height).as_str()));
            st.fps_drop.set_selected(fps_index(s.fps));
        }
    };

    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        start_btn.connect_clicked(move |_| {
            let st = state.borrow();
            st.feedback.set_text("Starting relay…");
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.start().await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    st.feedback.set_text("Relay started.");
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        stop_btn.connect_clicked(move |_| {
            let st = state.borrow();
            st.feedback.set_text("Stopping relay…");
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.stop().await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    st.feedback.set_text("Relay stopped.");
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        refresh_btn.connect_clicked(move |_| {
            let st = state.borrow();
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.get_status().await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    st.feedback.set_text("Status refreshed.");
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        apply_btn.connect_clicked(move |_| {
            let st = state.borrow();
            let res_i = st.res_drop.selected() as usize;
            let fps_i = st.fps_drop.selected() as usize;
            let label = RESOLUTIONS.get(res_i).copied().unwrap_or("1080p");
            let fps = FPS_OPTIONS.get(fps_i).copied().unwrap_or(30);
            let Some((w, h)) = resolution_dims(label) else {
                st.feedback.set_text("Unknown resolution");
                return;
            };
            st.feedback
                .set_text(&format!("Applying {label} @ {fps} fps…"));
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.set_mode(w, h, fps).await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    let mut cfg = Config::load().unwrap_or_default();
                    cfg.last_resolution = label.into();
                    cfg.last_fps = fps;
                    let _ = cfg.save();
                    st.feedback
                        .set_text(&format!("Stream set to {label} @ {fps} fps."));
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        install_btn.connect_clicked(move |_| {
            let st = state.borrow();
            st.feedback.set_text("Installing fix (admin prompt)…");
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.install().await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    st.feedback.set_text("Fix installed.");
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }
    {
        let state = Rc::clone(&state);
        let apply_status = apply_status.clone();
        uninstall_btn.connect_clicked(move |_| {
            let st = state.borrow();
            st.feedback.set_text("Uninstalling fix (admin prompt)…");
            match st.rt.block_on(async {
                let c = Client::connect().await?;
                c.uninstall().await
            }) {
                Ok(s) => {
                    apply_status(&s);
                    st.feedback.set_text("Fix uninstalled.");
                }
                Err(e) => st.feedback.set_text(&format!("Error: {e}")),
            }
        });
    }

    window.present();
    Ok(())
}
