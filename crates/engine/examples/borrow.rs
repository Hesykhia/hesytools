//! "Bring it forward" check: plays a macro locked to a window titled
//! `borrow-test` while another window is in front, and logs which window
//! had focus over time. Only F24 is pressed, so nothing gets typed.
//!
//!   cargo run --example borrow
//! (open a window titled borrow-test first)

use engine::macros::{play_with, Macro, PressAction, Step};
use engine::timer::Waiter;
use engine::window::{self, WindowTarget};
use engine::{input, keys::Key};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn name_of(h: isize) -> String {
    window::list().into_iter().find(|w| w.handle == h).map_or(format!("{h:#x}"), |w| format!("{} [{}]", w.exe, w.title))
}

fn main() {
    input::ensure_dpi_aware();
    let test = window::list().into_iter().find(|w| w.title == "borrow-test").expect("open the borrow-test window first");
    let before = input::foreground_window();
    let cursor = input::cursor_pos();
    println!("in front before: {}", name_of(before));
    std::thread::sleep(Duration::from_millis(1));

    let done = Arc::new(AtomicBool::new(false));
    let d2 = done.clone();
    let t0 = Instant::now();
    let sampler = std::thread::spawn(move || {
        let mut log = vec![];
        let mut last = 0;
        while !d2.load(Ordering::SeqCst) {
            let fg = input::foreground_window();
            if fg != last {
                log.push((t0.elapsed().as_millis(), fg));
                last = fg;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        log
    });

    let f24 = Key(0x87);
    let m = Macro {
        steps: vec![
            Step::Key { key: f24, action: PressAction::Tap, hold_ms: 20.0 },
            Step::Wait { ms: 50.0 },
            Step::Key { key: f24, action: PressAction::Tap, hold_ms: 20.0 },
            Step::Wait { ms: 600.0 },
            Step::Key { key: f24, action: PressAction::Tap, hold_ms: 20.0 },
            // Middle of the test window (it opens at 200,200, 300x150).
            Step::Click { button: engine::keys::MouseButton::Left, action: PressAction::Tap, hold_ms: 20.0, at: Some((350, 290)), at_found: false },
            Step::Wait { ms: 400.0 },
        ],
        repeat: 1,
        only_in: Some(WindowTarget { exe: test.exe.clone(), title: test.title.clone() }),
        bring_forward: true,
        ..Default::default()
    };
    let w = Waiter::new().unwrap();
    let r = play_with(&m, &w, |i, _| println!("{:>5} ms  step {i}", t0.elapsed().as_millis()), |wt| println!("waiting: {wt}"), &|_| None);
    std::thread::sleep(Duration::from_millis(100));
    done.store(true, Ordering::SeqCst);
    for (ms, h) in sampler.join().unwrap() {
        println!("{ms:>5} ms  in front: {}", name_of(h));
    }
    println!("test window rect after: {:?}", window::rect(test.handle));
    let after = input::foreground_window();
    println!("finished={} in {:?}, inputs refused by Windows: {}", r.finished, t0.elapsed(), r.blocked);
    println!("focus back: {}  cursor back: {}", after == before, input::cursor_pos() == cursor);
}
