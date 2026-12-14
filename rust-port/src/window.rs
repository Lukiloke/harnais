//! Native desktop window around the local web interface.
//!
//! The page, the agent and the server are the same as `harnais --web`. The
//! window only replaces the browser tab: one system web view (WebView2 on
//! Windows, WKWebView on macOS, WebKitGTK on Linux), the same dark design, a
//! native title bar and no console URL to copy.

use anyhow::{Context, Result};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Icon, Theme, WindowBuilder},
};
use wry::WebViewBuilder;

const BACKGROUND: (u8, u8, u8, u8) = (9, 14, 28, 255);

/// Draws the app mark: a cyan core in a violet ring on the page background,
/// rounded so the taskbar icon matches the window. No asset file to ship.
fn app_icon() -> Option<Icon> {
    const SIZE: u32 = 64;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = px - SIZE as f32 / 2.0;
            let dy = py - SIZE as f32 / 2.0;
            let radius = (dx * dx + dy * dy).sqrt();
            let inside = rounded_square(px, py, SIZE as f32, 12.0);
            if !inside {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let color = if radius < 13.0 {
                [103, 232, 249, 255]
            } else if radius < 19.0 {
                [167, 139, 250, 255]
            } else {
                [9, 14, 28, 255]
            };
            rgba.extend_from_slice(&color);
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).ok()
}

fn rounded_square(x: f32, y: f32, size: f32, radius: f32) -> bool {
    let left = x < radius;
    let right = x > size - radius;
    let top = y < radius;
    let bottom = y > size - radius;
    if !((left || right) && (top || bottom)) {
        return true;
    }
    let cx = if left { radius } else { size - radius };
    let cy = if top { radius } else { size - radius };
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

/// Opens `url` in a desktop window and runs until the user closes it.
pub fn run(url: &str) -> Result<()> {
    let event_loop = EventLoopBuilder::new().build();
    let window = WindowBuilder::new()
        .with_title("harnais")
        .with_window_icon(app_icon())
        .with_inner_size(LogicalSize::new(1280.0, 900.0))
        .with_min_inner_size(LogicalSize::new(720.0, 560.0))
        .with_theme(Some(Theme::Dark))
        .with_background_color(BACKGROUND)
        .build(&event_loop)
        .context("could not build the window")?;
    let webview = WebViewBuilder::new()
        .with_url(url)
        .with_background_color(BACKGROUND);
    // Opt-in DevTools port, so a real window can be inspected and clicked
    // through by a test. Only WebView2 exposes this switch.
    #[cfg(target_os = "windows")]
    let webview = {
        use wry::WebViewBuilderExtWindows;
        match std::env::var("HARNATS_WEBVIEW_DEBUG_PORT") {
            Ok(port) if !port.trim().is_empty() => {
                webview.with_additional_browser_args(format!("--remote-debugging-port={port}"))
            }
            _ => webview,
        }
    };
    let _webview = webview
        .build(&window)
        .context("could not start the web view")?;
    // The loop never returns: closing the window ends the process, and with
    // it the local server thread.
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
