//! UI scale (zoom of the whole editor) and the desktop window size.

use dioxus::prelude::*;

/// The scales offered, in percent.
pub(crate) const SCALES: [u32; 6] = [80, 90, 100, 110, 125, 150];
/// The scale used when nothing was saved.
pub(crate) const DEFAULT_SCALE: u32 = 100;
const SETTING: &str = "ui-scale";

/// The current UI scale in percent, remembered between runs.
pub(crate) static UI_SCALE: GlobalSignal<u32> = Signal::global(load_scale);

fn load_scale() -> u32 {
    crate::storage::read_setting(SETTING)
        .and_then(|t| t.trim().parse::<u32>().ok())
        .filter(|s| SCALES.contains(s))
        .unwrap_or(DEFAULT_SCALE)
}

/// Remember a scale between runs; false (nothing kept) unless it is one of [`SCALES`].
fn remember_scale(percent: u32) -> bool {
    let ok = SCALES.contains(&percent);
    if ok {
        crate::storage::write_setting(SETTING, &percent.to_string());
    }
    ok
}

/// Set the scale (ignored unless it is one of [`SCALES`]) and remember it.
pub(crate) fn set_scale(percent: u32) {
    if remember_scale(percent) {
        *UI_SCALE.write() = percent;
        #[cfg(feature = "desktop")]
        if let Some(win) = try_consume_context::<dioxus::desktop::DesktopContext>() {
            update_window_width(&win, percent);
        }
    }
}

/// The next scale up (`+1`) or down (`-1`) from `current`; stays at the ends.
pub(crate) fn step_scale(current: u32, direction: i32) -> u32 {
    let pos = SCALES
        .iter()
        .position(|s| *s >= current)
        .unwrap_or(SCALES.len() - 1);
    let next = (pos as i32 + direction).clamp(0, SCALES.len() as i32 - 1) as usize;
    SCALES[next]
}

/// What a scale shortcut asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScaleKey {
    Bigger,
    Smaller,
    Reset,
}

/// Cmd/Ctrl with `+`, `=`, `-` or `0`.
pub(crate) fn scale_key(key: &str, command: bool) -> Option<ScaleKey> {
    if !command {
        return None;
    }
    match key {
        "+" | "=" => Some(ScaleKey::Bigger),
        "-" | "_" => Some(ScaleKey::Smaller),
        "0" => Some(ScaleKey::Reset),
        _ => None,
    }
}

/// Apply a scale shortcut.
pub(crate) fn apply_scale_key(k: ScaleKey) {
    let now = *UI_SCALE.peek();
    set_scale(match k {
        ScaleKey::Bigger => step_scale(now, 1),
        ScaleKey::Smaller => step_scale(now, -1),
        ScaleKey::Reset => DEFAULT_SCALE,
    });
}

// Leave room for the page padding around the toolbar at the default UI scale.
#[cfg(any(feature = "desktop", test))]
const PAGE_INSETS: f64 = 48.0;
#[cfg(any(feature = "desktop", test))]
const TOOLBAR_WIDTH: f64 = 1212.0;

/// Keep the toolbar usable when the monitor cannot fit it at the chosen UI scale.
#[cfg(any(feature = "desktop", test))]
pub(crate) fn toolbar_zoom(viewport: f64, percent: u32) -> f64 {
    let available = viewport / (f64::from(percent) / 100.0) - PAGE_INSETS;
    (available / TOOLBAR_WIDTH).clamp(0.1, 1.0)
}

#[cfg(any(feature = "desktop", test))]
fn minimum_width(percent: u32) -> f64 {
    (TOOLBAR_WIDTH + PAGE_INSETS) * f64::from(percent) / 100.0
}

/// Initial content size and resize limits, in logical pixels.
#[cfg(any(feature = "desktop", test))]
pub(crate) fn window_size_for(
    screen_w: f64,
    screen_h: f64,
    percent: u32,
) -> ((f64, f64), (f64, f64)) {
    let min_width = minimum_width(percent).min(screen_w);
    let size = (
        1440f64.min(screen_w * 0.95).max(min_width),
        900f64.min(screen_h * 0.9).max(480.0),
    );
    (size, (min_width, 640f64.min(size.1)))
}

#[cfg(feature = "desktop")]
fn update_window_width(win: &dioxus::desktop::DesktopContext, percent: u32) {
    use dioxus::desktop::tao::dpi::{LogicalPosition, LogicalSize};
    let current = win.inner_size().to_logical::<f64>(win.scale_factor());
    let monitor = win.current_monitor();
    let (min_width, min_height) =
        monitor
            .as_ref()
            .map_or((minimum_width(percent), 640.0), |monitor| {
                let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
                window_size_for(screen.width, screen.height, percent).1
            });
    win.set_min_inner_size(Some(LogicalSize::new(min_width, min_height)));
    let width = if let Some(monitor) = &monitor {
        let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
        current.width.clamp(min_width, screen.width)
    } else {
        current.width.max(min_width)
    };
    if (current.width - width).abs() >= 0.5 {
        win.set_inner_size(LogicalSize::new(width, current.height));
    }
    if let (Some(monitor), Ok(position)) = (monitor, win.outer_position()) {
        let scale = monitor.scale_factor();
        let screen = monitor.size().to_logical::<f64>(scale);
        let origin = monitor.position().to_logical::<f64>(scale);
        let position = position.to_logical::<f64>(scale);
        let x = position
            .x
            .clamp(origin.x, origin.x + (screen.width - width).max(0.0));
        if (position.x - x).abs() >= 0.5 {
            win.set_outer_position(LogicalPosition::new(x, position.y));
        }
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn use_window_sizing() {
    use dioxus::desktop::{
        tao::event::{Event, WindowEvent},
        use_wry_event_handler, window,
    };
    let win = use_hook(|| {
        fit_window_to_screen();
        window()
    });
    let window_id = win.id();
    let mut monitor = win.current_monitor();
    use_wry_event_handler(move |event, _| {
        if let Event::WindowEvent {
            window_id: id,
            event: WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. },
            ..
        } = event
            && *id == window_id
        {
            let current = win.current_monitor();
            if current != monitor {
                monitor = current;
                update_window_width(&win, load_scale());
            }
        }
    });
}

/// Resize the desktop window to fit this screen (it opens at a fixed size first).
#[cfg(feature = "desktop")]
fn fit_window_to_screen() {
    use dioxus::desktop::tao::dpi::LogicalSize;
    let win = dioxus::desktop::window();
    let Some(monitor) = win.window.current_monitor() else {
        return;
    };
    let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
    let (size, min) = window_size_for(screen.width, screen.height, load_scale());
    win.set_min_inner_size(Some(LogicalSize::new(min.0, min.1)));
    win.set_inner_size(LogicalSize::new(size.0, size.1));
    // Center the window when it fits and keep its leading edge visible otherwise.
    let origin = monitor.position().to_logical::<f64>(monitor.scale_factor());
    win.set_outer_position(dioxus::desktop::tao::dpi::LogicalPosition::new(
        origin.x + (screen.width - size.0).max(0.0) / 2.0,
        origin.y + (screen.height - size.1) / 2.0,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepping_walks_the_list_and_stops_at_the_ends() {
        assert_eq!(step_scale(100, 1), 110);
        assert_eq!(step_scale(100, -1), 90);
        assert_eq!(step_scale(150, 1), 150);
        assert_eq!(step_scale(80, -1), 80);
        assert_eq!(step_scale(105, 1), 125);
    }

    #[test]
    fn shortcut_keys_need_the_command_key() {
        assert_eq!(scale_key("+", true), Some(ScaleKey::Bigger));
        assert_eq!(scale_key("=", true), Some(ScaleKey::Bigger));
        assert_eq!(scale_key("-", true), Some(ScaleKey::Smaller));
        assert_eq!(scale_key("0", true), Some(ScaleKey::Reset));
        assert_eq!(scale_key("-", false), None);
        assert_eq!(scale_key("a", true), None);
    }

    #[test]
    fn the_window_and_toolbar_fit_big_and_small_screens() {
        let (s, m) = window_size_for(2560.0, 1440.0, 100);
        assert_eq!(s, (1440.0, 900.0));
        assert_eq!(m, (1260.0, 640.0));
        assert_eq!(toolbar_zoom(m.0, 100), 1.0);
        let (s, m) = window_size_for(1100.0, 720.0, 125);
        assert_eq!(s.0, 1100.0);
        assert_eq!(minimum_width(125), 1575.0);
        assert_eq!(m.0, s.0);
        let toolbar_width = TOOLBAR_WIDTH * toolbar_zoom(m.0, 125);
        assert!(((toolbar_width + PAGE_INSETS) * 1.25 - m.0).abs() < 1e-9);
        assert!(s.1 <= 720.0 * 0.9 + 1e-9);
        assert!(m.0 <= s.0 && m.1 <= s.1);
    }

    // Writes the real settings file under the desktop feature, so host only.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_bad_scale_is_ignored_and_a_good_one_is_kept() {
        assert!(remember_scale(125));
        assert_eq!(load_scale(), 125);
        assert!(!remember_scale(77));
        assert_eq!(load_scale(), 125);
        assert!(remember_scale(DEFAULT_SCALE));
    }
}
