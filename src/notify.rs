//! Desktop notifications (GNOME / freedesktop).

use std::process::Command;

/// Best-effort notification via `notify-send`.
pub fn send(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args([
            "--app-name=Saphire",
            "--icon=saphire",
            "--urgency=normal",
            "--expire-time=8000",
            summary,
            body,
        ])
        .status();
}

pub fn starting() {
    send(
        "Saphire — starting",
        "Please wait for the camera light to turn on…",
    );
}

pub fn stopping() {
    send(
        "Saphire — stopping",
        "Please wait for the camera light to turn off…",
    );
}

pub fn started_ok() {
    send(
        "Saphire — on",
        "Camera relay is running. Pick “Saphire” in Meet/Zoom.",
    );
}

pub fn stopped_ok() {
    send(
        "Saphire — off",
        "Camera relay stopped. Light should be off.",
    );
}

pub fn failed(err: &str) {
    send("Saphire — error", err);
}
