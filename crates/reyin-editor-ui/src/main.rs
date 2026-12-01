//! Entry point (web and desktop).

#[cfg(any(feature = "desktop", not(target_arch = "wasm32")))]
use reyin_editor_ui::App;

fn main() {
    // Debug builds log every template resolve at DEBUG level; keep the terminal readable.
    dioxus::logger::init(dioxus::logger::tracing::Level::INFO).ok();
    #[cfg(feature = "desktop")]
    {
        use dioxus::desktop::{Config, WindowBuilder, tao::dpi::LogicalSize};
        // The window is resized to the screen once it is up (see `view_scale`).
        let window = WindowBuilder::new()
            .with_title("Reyin")
            .with_inner_size(LogicalSize::new(1440.0, 900.0))
            .with_min_inner_size(LogicalSize::new(1000.0, 640.0));
        // The batch and automation screens: the real adapters (local batch engine, control client)
        // are installed for the UI thread before the app starts. Without this the screens stay
        // in the state of the web build.
        reyin_editor_ui::host::install(reyin_editor_ui::host::Host::native());
        dioxus::LaunchBuilder::desktop()
            .with_cfg(
                Config::new()
                    // The content security policy of the page; see `page`.
                    .with_custom_head(reyin_editor_ui::page::csp_meta())
                    .with_window(window)
                    .with_icon(reyin_editor_ui::app_icon::window_icon())
                    .with_menu(reyin_editor_ui::native_menu()),
            )
            .launch(App);
    }
    #[cfg(all(not(feature = "desktop"), target_arch = "wasm32"))]
    reyin_editor_ui::launch_web();
    #[cfg(all(not(feature = "desktop"), not(target_arch = "wasm32")))]
    dioxus::launch(App);
}
