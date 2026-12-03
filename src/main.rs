//! Disk Sweeper: find what uses your disk, with vim-style navigation.
// No console window on Windows (ignored on other platforms).
#![windows_subsystem = "windows"]

mod app;
mod ops;
mod roots;
mod scan;
mod size;

use gpui::{App, Bounds, QuitMode, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    gpui_ce_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            app::bind_keys(cx);
            // gpui_ce_macos 0.3.0 runs this callback while still holding its platform
            // lock, so opening a window here deadlocks on macOS. Open it on the next
            // main-loop turn instead, after the lock is released.
            cx.spawn(async move |cx| {
                cx.update(|cx| {
                    let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
                    cx.open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            titlebar: Some(gpui::TitlebarOptions {
                                title: Some("Disk Sweeper".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        |window, cx| cx.new(|cx| app::DiskSweeper::new(window, cx)),
                    )
                    .expect("failed to open window");
                    cx.activate(true);
                });
            })
            .detach();
        });
}
