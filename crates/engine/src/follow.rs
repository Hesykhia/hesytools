//! Macros that run "only in" an app follow its window. Their screen
//! positions (clicks, moves, areas) stay as they were made, along with where
//! the window was at the time (`Macro::origin`); playback shifts them by
//! however far the window has moved since, e.g. onto the other monitor.

use crate::macros::{Macro, Step};
use crate::window::{self, WindowTarget};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow};

pub struct Follow {
    target: WindowTarget,
    origin: Option<(i32, i32)>,
    /// A screen position the macro uses, for guessing a missing origin.
    sample: Option<(i32, i32)>,
    handle: Option<isize>,
    last: (i32, i32),
}

impl Follow {
    /// None when the macro isn't tied to an app.
    pub fn new(m: &Macro) -> Option<Self> {
        Some(Self {
            target: m.only_in.clone()?,
            origin: m.origin,
            sample: first_point(&m.steps),
            handle: None,
            last: (0, 0),
        })
    }

    /// Top-left of the app's window now, if it's open and not minimized.
    fn window(&mut self) -> Option<(i32, i32, u32, u32)> {
        let alive = self.handle.filter(|h| window::rect(*h).is_some());
        let h = match alive {
            Some(h) => h,
            None => window::find(&self.target)?,
        };
        self.handle = Some(h);
        if window::is_minimized(h) {
            return None;
        }
        window::rect(h)
    }

    /// Where the window was when the macro's positions were made. Macros
    /// from before this was kept get a guess: the window sat at the same
    /// spot on whichever monitor the macro's positions are on.
    pub fn origin(&mut self) -> Option<(i32, i32)> {
        if self.origin.is_none() {
            let (x, y, w, h) = self.window()?;
            let inside = |(px, py): (i32, i32)| px >= x && py >= y && px < x + w as i32 && py < y + h as i32;
            self.origin = Some(match (self.sample, self.handle) {
                (Some(p), Some(handle)) if !inside(p) => {
                    let (wx, wy) = monitor_corner(unsafe { MonitorFromWindow(HWND(handle as *mut _), MONITOR_DEFAULTTONEAREST) });
                    let (px, py) = monitor_corner(unsafe { MonitorFromPoint(POINT { x: p.0, y: p.1 }, MONITOR_DEFAULTTONEAREST) });
                    (x - (wx - px), y - (wy - py))
                }
                _ => (x, y),
            });
        }
        self.origin
    }

    /// How far to shift the macro's positions right now. While the window
    /// can't be found, the last known shift.
    pub fn offset(&mut self) -> (i32, i32) {
        if let Some((x, y, _, _)) = self.window()
            && let Some((ox, oy)) = self.origin()
        {
            self.last = (x - ox, y - oy);
        }
        self.last
    }
}

fn monitor_corner(m: HMONITOR) -> (i32, i32) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        (info.rcMonitor.left, info.rcMonitor.top)
    } else {
        (0, 0)
    }
}

/// The first screen position in the steps (areas tied to their own window
/// don't count; they already follow it).
pub fn first_point(steps: &[Step]) -> Option<(i32, i32)> {
    steps.iter().find_map(|s| match s {
        Step::Click { at, .. } => *at,
        Step::Move { x, y } => Some((*x, *y)),
        Step::Path { points } => points.first().map(|p| (p.x, p.y)),
        Step::WaitFor { region, window: None, .. } => Some((region.x, region.y)),
        Step::If { region, window, then, otherwise, .. } => window
            .is_none()
            .then_some((region.x, region.y))
            .or_else(|| first_point(then))
            .or_else(|| first_point(otherwise)),
        Step::RepeatUntil { region, window, steps, .. } => window.is_none().then_some((region.x, region.y)).or_else(|| first_point(steps)),
        Step::Repeat { steps, .. } => first_point(steps),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::Region;
    use crate::watch::Condition;

    #[test]
    fn finds_the_first_position() {
        let region = Region { x: 5, y: 6, w: 10, h: 10 };
        let cond = Condition::Changes;
        let steps = vec![
            Step::Wait { ms: 1.0 },
            Step::If {
                region,
                window: Some(WindowTarget { exe: "a.exe".into(), title: String::new() }),
                condition: cond.clone(),
                then: vec![Step::Move { x: 1, y: 2 }],
                otherwise: vec![],
            },
        ];
        assert_eq!(first_point(&steps), Some((1, 2)));
        let steps = vec![Step::WaitFor { region, condition: cond, timeout_ms: 0.0, poll_ms: 100.0, on_timeout: Default::default(), window: None }];
        assert_eq!(first_point(&steps), Some((5, 6)));
    }
}
