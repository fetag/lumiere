//! Where a window is allowed to appear.

/// Whether the window rectangle touches any of the monitor rectangles.
///
/// Every rectangle is `(x_min, y_min, x_max, y_max)` in one shared coordinate
/// space, which makes the test the plain axis-aligned intersection check; each
/// platform implementation converts its inputs into that form first. Shared so
/// the geometry can be exercised without a display.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn rects_touch(window: (f64, f64, f64, f64), monitors: &[(f64, f64, f64, f64)]) -> bool {
    monitors
        .iter()
        .any(|&(m_x_min, m_y_min, m_x_max, m_y_max)| {
            window.0 < m_x_max && window.2 > m_x_min && window.1 < m_y_max && window.3 > m_y_min
        })
}

/// Whether a window of this size at this position is reachable on any display.
///
/// A position remembered on a display that has since been unplugged puts the
/// title bar off screen, and then the window can only be moved by guessing.
/// macOS and Windows enumerate the current displays; on Linux the position is
/// still taken on trust.
#[cfg(target_os = "macos")]
pub fn position_is_on_screen(x: f32, y: f32, width: f32, height: f32) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let Some(mtm) = MainThreadMarker::new() else {
        return true;
    };
    let screens = NSScreen::screens(mtm);

    // egui measures from the top left of the primary display downwards, Cocoa
    // from its bottom left upwards, so the window has to be flipped before the
    // two can be compared.
    let primary = screens
        .iter()
        .find(|screen| screen.frame().origin.x == 0.0 && screen.frame().origin.y == 0.0)
        .or_else(|| screens.firstObject())
        .expect("NSScreen::screens is never empty");
    let primary_height = primary.frame().size.height;

    let left = f64::from(x);
    let right = left + f64::from(width);
    let bottom = primary_height - f64::from(y) - f64::from(height);
    let top = bottom + f64::from(height);

    let monitors: Vec<(f64, f64, f64, f64)> = screens
        .iter()
        .map(|screen| {
            let frame = screen.frame();
            (
                frame.origin.x,
                frame.origin.y,
                frame.origin.x + frame.size.width,
                frame.origin.y + frame.size.height,
            )
        })
        .collect();
    rects_touch((left, bottom, right, top), &monitors)
}

/// The state the Win32 monitor enumeration works on; it travels back and forth
/// through the callback's `LPARAM` pointer.
#[cfg(target_os = "windows")]
struct MonitorQuery {
    window: (f64, f64, f64, f64),
    monitors: Vec<(f64, f64, f64, f64)>,
}

/// Hands every enumerated monitor to [`MonitorQuery`]; the whole rectangle of
/// each monitor (`rcMonitor`, virtual-desktop coordinates) is collected, the
/// intersection itself is left to [`rects_touch`].
#[cfg(target_os = "windows")]
unsafe extern "system" fn monitor_enum_proc(
    hmonitor: windows_sys::Win32::Graphics::Gdi::HMONITOR,
    _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    _clip_rect: *mut windows_sys::Win32::Foundation::RECT,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::BOOL {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};

    let query = &mut *(lparam as *mut MonitorQuery);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dwFlags: 0,
    };
    if GetMonitorInfoW(hmonitor, &mut info) != 0 {
        let monitor = info.rcMonitor;
        query.monitors.push((
            f64::from(monitor.left),
            f64::from(monitor.top),
            f64::from(monitor.right),
            f64::from(monitor.bottom),
        ));
    }
    1 // keep enumerating
}

#[cfg(target_os = "windows")]
pub fn position_is_on_screen(x: f32, y: f32, width: f32, height: f32) -> bool {
    use windows_sys::Win32::Foundation::LPARAM;
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX,
    };

    // The stored position is in egui points, the monitor rectangles below in
    // physical pixels; egui converts the position back to pixels with the
    // primary monitor's scale when it restores it, so scale by the primary's
    // DPI before comparing.
    let scale = unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            1.0
        } else {
            let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
            ReleaseDC(std::ptr::null_mut(), hdc);
            if dpi > 0 {
                f64::from(dpi) / 96.0
            } else {
                1.0
            }
        }
    };

    let mut query = MonitorQuery {
        window: (
            f64::from(x) * scale,
            f64::from(y) * scale,
            f64::from(x + width) * scale,
            f64::from(y + height) * scale,
        ),
        monitors: Vec::new(),
    };
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(monitor_enum_proc),
            &mut query as *mut MonitorQuery as LPARAM,
        );
    }
    if query.monitors.is_empty() {
        // Nothing could be enumerated; take the position on trust rather than
        // throw away a perfectly good one.
        return true;
    }
    rects_touch(query.window, &query.monitors)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn position_is_on_screen(_x: f32, _y: f32, _width: f32, _height: f32) -> bool {
    // Monitor enumeration (X11/XRandR) is not wired up here yet; the position
    // is taken on trust.
    true
}

#[cfg(test)]
mod tests {
    use super::rects_touch;

    /// A single 1920×1080 monitor at the origin.
    fn single_monitor() -> Vec<(f64, f64, f64, f64)> {
        vec![(0.0, 0.0, 1920.0, 1080.0)]
    }

    #[test]
    fn a_window_on_the_only_monitor_touches_it() {
        assert!(rects_touch((100.0, 100.0, 820.0, 640.0), &single_monitor()));
    }

    #[test]
    fn a_window_left_on_a_removed_monitor_is_rejected() {
        // Saved on the second screen to the right of a 1920-wide primary;
        // that screen is gone, so nothing intersects any more.
        assert!(!rects_touch(
            (1920.0, 0.0, 3040.0, 740.0),
            &single_monitor()
        ));
    }

    #[test]
    fn a_window_straddling_the_screen_edge_is_kept() {
        // Part of it is still on the primary, so the position is worth
        // restoring.
        assert!(rects_touch(
            (1800.0, 100.0, 2920.0, 840.0),
            &single_monitor()
        ));
    }

    #[test]
    fn a_screen_left_of_the_primary_is_reachable() {
        // Virtual-desktop coordinates go negative for screens left of or above
        // the primary; a window saved there is still reachable.
        let monitors = vec![(-1920.0, 0.0, 0.0, 1080.0), (0.0, 0.0, 1920.0, 1080.0)];
        assert!(rects_touch((-1000.0, 200.0, 120.0, 940.0), &monitors));
    }

    #[test]
    fn a_window_in_a_gap_between_screens_is_rejected() {
        // Two screens with a gap: the desktop's bounding box would cover the
        // hole, but no single screen does.
        let monitors = vec![(0.0, 0.0, 1920.0, 1080.0), (0.0, 1200.0, 1920.0, 2280.0)];
        assert!(!rects_touch((0.0, 1090.0, 1920.0, 1190.0), &monitors));
    }
}
