//! Entry point (web, desktop and the iOS and Android apps).

#[cfg(any(feature = "desktop", not(target_arch = "wasm32")))]
use reyin_editor_ui::App;

fn main() {
    // Hidden child mode: the macOS Bluetooth preflight (see `reyin::bluetooth_check`).
    #[cfg(all(feature = "desktop", target_os = "macos"))]
    if let Some(code) =
        reyin::bluetooth_check::answer_child(&std::env::args_os().collect::<Vec<_>>())
    {
        std::process::exit(i32::from(code));
    }
    // Debug builds log every template resolve at DEBUG level; keep the terminal readable.
    dioxus::logger::init(dioxus::logger::tracing::Level::INFO).ok();
    #[cfg(feature = "desktop")]
    {
        use dioxus::desktop::{Config, WindowBuilder, tao::dpi::LogicalSize};
        // The window is resized to the screen once it is up (see `view_scale`).
        let window = WindowBuilder::new()
            .with_title("reyin")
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
    #[cfg(kind_mobile)]
    launch_mobile();
    #[cfg(all(
        not(feature = "desktop"),
        not(target_arch = "wasm32"),
        not(kind_mobile)
    ))]
    dioxus::launch(App);
}

/// The phone app (iOS and Android): the native host is installed before the window, the page runs
/// under the same content security policy as the desktop (plus the typing echo guard of the
/// mobile builds, `page::mobile_head`), and any navigation the framework does not handle itself
/// is refused.
#[cfg(kind_mobile)]
fn launch_mobile() {
    #[cfg(target_os = "ios")]
    {
        let vtable = reyin_mobile_host::swift_vtable();
        let host = reyin_mobile_host::BridgeHost::new(vtable)
            .expect("the Swift host speaks a bridge version this build knows");
        // Installing it does not touch Bluetooth: the permission question waits for the person.
        reyin_editor_ui::mobile_native::install_ble(std::sync::Arc::new(
            reyin_mobile_host::BridgeBle::new(&host),
        ));
        if let Err(problem) = reyin_editor_ui::mobile_native::start(std::sync::Arc::new(host)) {
            // Without its folders the app cannot keep anything; say so on stderr and go on, so
            // the person can still design a label (saving then reports the problem).
            eprintln!("Reyin: {problem}");
        }
    }
    // Android: the Kotlin host, installed the same way, Bluetooth included.
    #[cfg(target_os = "android")]
    {
        // Back presses reach the editor through a small queue (`mobile_native::back_listener`);
        // with no listener the Kotlin host moves the app to the background by itself.
        reyin_mobile_host::on_back(reyin_editor_ui::mobile_native::back_listener());
        let started = reyin_mobile_host::android_vtable().and_then(|vtable| {
            let host = reyin_mobile_host::BridgeHost::new(vtable)
                .ok_or("the Kotlin host speaks another bridge version")?;
            // As on iOS, installing it does not touch Bluetooth: the permission question waits
            // until the person taps the search.
            reyin_editor_ui::mobile_native::install_ble(std::sync::Arc::new(
                reyin_mobile_host::BridgeBle::new(&host),
            ));
            reyin_editor_ui::mobile_native::start(std::sync::Arc::new(host))
        });
        if let Err(problem) = started {
            eprintln!("Reyin: {problem}");
        }
    }
    dioxus::LaunchBuilder::mobile()
        .with_cfg(
            dioxus::mobile::Config::new()
                .with_custom_index(reyin_editor_ui::page::mobile_index())
                .with_custom_head(reyin_editor_ui::page::mobile_head())
                .with_navigation_handler(|_| false),
        )
        .launch(App);
}
