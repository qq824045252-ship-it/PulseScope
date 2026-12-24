mod ai_bridge;
mod debug_entry;
mod decoder;
mod excel;
mod history;
mod model;
mod poller;
mod modbus_sim;
mod recorder;
mod ui;
mod wizard;

use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);

            let bounds = Bounds::centered(None, size(px(1540.0), px(940.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..WindowOptions::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("PulseScope — 布袋除尘器 Modbus 可视化调试台");
                cx.new(|cx| ui::PulseScopeApp::new(cx))
            })
            .detach_and_log_err(cx);
        });
}
