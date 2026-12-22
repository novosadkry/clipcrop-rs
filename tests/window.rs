//! Runs the window test in `src/window_test.rs`. winit wants the main thread,
//! so this file has its own `main` in place of Rust's test harness.

// The binary's code, compiled again because a binary cannot be imported.
#[allow(dead_code, unused_imports)]
#[path = "../src/main.rs"]
mod clipcrop;

fn main() {
    clipcrop::window_test::run();
}
