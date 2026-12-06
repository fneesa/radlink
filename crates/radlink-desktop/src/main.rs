//! RADLINK desktop application (Windows) with GPUI, on top of `radlink-core`.
//!
//! Run: `cargo run -p radlink-desktop -- --demo`
//!
//! This application only displays status. There are no write operations to devices.

use std::path::Path;
use std::time::Duration;

use gpui::{
    App, Application, Bounds, Context, Render, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use radlink_compat::CompatDb;
use radlink_core::{DeviceView, JournalEntry, Service};
use radlink_domain::StepStatus;
use radlink_monitor::{demo::DemoSource, platform::PlatformSource, start};

const POLL_EVERY: Duration = Duration::from_millis(500);
const STABLE_FOR: Duration = Duration::from_millis(800);
const UI_TICK: Duration = Duration::from_millis(300);
const LOG_DIR: &str = "logs";

// Simple dark palette. Status colours are kept separate so they are easy to change.
const BG: u32 = 0x14181D;
const CARD: u32 = 0x1B2026;
const BORDER: u32 = 0x2C343D;
const TEXT: u32 = 0xE6EAEF;
const MUTED: u32 = 0x97A2AF;
const OK: u32 = 0x6FD399;
const OK_BG: u32 = 0x173424;
const WARN: u32 = 0xF2C265;
const WARN_BG: u32 = 0x3A2F14;
const ERR: u32 = 0xFF8C84;
const ERR_BG: u32 = 0x3D1C1A;
const INFO_BG: u32 = 0x242B33;

struct Dashboard {
    service: Service,
}

impl Render for Dashboard {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.service.snapshot();
        let journal = self.service.journal();

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .child(header(snap.mode, &snap.db_version));

        body = body.child(section_card(
            "Device source",
            div().text_sm().text_color(rgb(MUTED)).child(snap.source_message.clone()),
        ));

        if snap.devices.is_empty() {
            let headline = if snap.source_ok {
                "Waiting for device"
            } else {
                "Source unavailable"
            };
            let hint = if snap.source_ok {
                "Plug the USB cable into the computer. No need to press any button on the radio."
            } else {
                "Detection cannot run in this mode yet."
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_4()
                    .rounded_md()
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_lg().child(headline))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(hint)),
            );
        }

        for view in &snap.devices {
            body = body.child(device_card(view));
        }

        body.child(section_card("Recent activity", journal_list(&journal))).child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(
                    "A \"possibly\" status is based only on the chipset VID/PID and does not confirm the \
                     cable model. Radio identification is not available in this release.",
                ),
        )
    }
}

fn header(mode: &'static str, db_version: &str) -> impl IntoElement {
    let mode_label = if mode == "demo" {
        "Demo mode (simulated)"
    } else {
        "Real device"
    };
    div()
        .flex()
        .justify_between()
        .items_center()
        .child(div().text_xl().child("RADLINK"))
        .child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(format!("{mode_label} · database {db_version}")),
        )
}

fn journal_list(entries: &[JournalEntry]) -> impl IntoElement {
    let mut list = div().flex().flex_col().gap_1().text_sm().text_color(rgb(MUTED));
    if entries.is_empty() {
        list = list.child("No activity yet.");
    }
    for entry in entries.iter().take(30) {
        let color = if entry.level == "error" { ERR } else { MUTED };
        list = list.child(
            div()
                .text_color(rgb(color))
                .child(format!("{} — {}", entry.at, entry.message)),
        );
    }
    list
}

fn section_card(title: &'static str, content: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .child(div().text_sm().child(title))
        .child(content)
}

fn device_card(view: &DeviceView) -> impl IntoElement {
    let report = &view.report;
    let steps = [
        ("USB", &report.usb),
        ("Driver", &report.driver),
        ("COM port", &report.port),
        ("Cable", &report.cable),
        ("Radio", &report.radio),
    ];

    let mut row = div().flex().gap_2();
    for (label, step) in steps {
        row = row.child(step_box(label, step));
    }

    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .child(div().text_base().child(report.summary.clone()))
        .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
            "{} · VID {:04X} PID {:04X}",
            view.device.description, view.device.vid, view.device.pid
        )))
        .child(row)
}

fn step_box(label: &'static str, step: &StepStatus) -> impl IntoElement {
    let (bg, fg, state_text, detail) = match step {
        StepStatus::Done { detail } => (OK_BG, OK, "Done", detail),
        StepStatus::Warning { detail } => (WARN_BG, WARN, "Needs attention", detail),
        StepStatus::Failed { detail } => (ERR_BG, ERR, "Failed", detail),
        StepStatus::Pending { detail } => (INFO_BG, MUTED, "Pending", detail),
        StepStatus::NotAvailable { detail } => (INFO_BG, MUTED, "Not available", detail),
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(rgb(bg))
        .child(div().text_sm().text_color(rgb(fg)).child(format!("{label} · {state_text}")))
        .child(div().text_xs().text_color(rgb(MUTED)).child(detail.clone()))
}

fn main() {
    let demo = std::env::args().any(|a| a == "--demo");
    let db = CompatDb::bundled().expect("bundled compatibility database is invalid");

    let handle = if demo {
        start(DemoSource::new(), POLL_EVERY, STABLE_FOR)
    } else {
        start(PlatformSource, POLL_EVERY, STABLE_FOR)
    };
    let mode: &'static str = if demo { "demo" } else { "device" };
    let service = Service::new(handle, db, mode, Some(Path::new(LOG_DIR)))
        .expect("failed to open the log file");

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(640.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| {
                let view = cx.new(|_| Dashboard { service });

                // UI polling: requests a periodic re-render so status and journal stay fresh.
                let weak = view.downgrade();
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor().timer(UI_TICK).await;
                        let alive = weak.update(cx, |_, cx| cx.notify()).is_ok();
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();

                view
            },
        )
        .expect("failed to open the RADLINK window");
        cx.activate(true);
    });
}
