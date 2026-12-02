use crate::AppWindow;
use diskreview_core::state::{State, WindowGeometry};
use slint::winit_030::{
    WinitWindowAccessor,
    winit::dpi::{LogicalSize, PhysicalPosition},
};
use slint::{ComponentHandle, Timer, TimerMode};
use std::time::{Duration, Instant};

fn visible(x: i32, y: i32, monitors: &[(i32, i32, u32, u32)]) -> bool {
    monitors.iter().any(|&(left, top, width, height)| {
        let (x, y, left, top) = (i64::from(x), i64::from(y), i64::from(left), i64::from(top));
        x >= left
            && y >= top
            && x + 64 <= left + i64::from(width)
            && y + 32 <= top + i64::from(height)
    })
}

pub fn connect(app: &AppWindow) -> Timer {
    let mut saved = State::open()
        .and_then(|s| s.window_geometry())
        .ok()
        .flatten();
    let mut initialized = false;
    let mut observation = None;
    let mut since = Instant::now();
    let weak = app.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(400), move || {
        let Some(app) = weak.upgrade() else { return };
        if !app.window().is_visible() {
            return;
        }
        let current = app
            .window()
            .with_winit_window(|window| {
                if !initialized {
                    initialized = true;
                    if let Some(geometry) = saved {
                        let _ = window
                            .request_inner_size(LogicalSize::new(geometry.width, geometry.height));
                        if let Some((x, y)) = geometry.position {
                            let screens: Vec<_> = window
                                .available_monitors()
                                .map(|m| {
                                    let p = m.position();
                                    let s = m.size();
                                    (p.x, p.y, s.width, s.height)
                                })
                                .collect();
                            if visible(x, y, &screens) {
                                window.set_outer_position(PhysicalPosition::new(x, y));
                            }
                        }
                        return None;
                    }
                }
                if window.is_minimized() == Some(true) || window.is_maximized() {
                    return None;
                }
                let size = window.inner_size().to_logical::<u32>(window.scale_factor());
                Some(WindowGeometry {
                    width: size.width,
                    height: size.height,
                    position: window.outer_position().ok().map(|p| (p.x, p.y)),
                })
            })
            .flatten();
        let Some(now) = current.filter(WindowGeometry::valid) else {
            return;
        };
        if observation != Some(now) {
            observation = Some(now);
            since = Instant::now();
            return;
        }
        if saved != Some(now)
            && since.elapsed() >= Duration::from_millis(800)
            && State::open()
                .and_then(|state| state.set_window_geometry(now))
                .is_ok()
        {
            saved = Some(now);
        }
    });
    timer
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disconnected_monitor_does_not_hide_window() {
        let screens = [(-1440, 0, 1440, 900), (0, 0, 1920, 1080)];
        assert!(visible(-1000, 23, &screens));
        assert!(!visible(1880, 1060, &screens));
        assert!(!visible(4000, 30, &screens));
    }
}
