#![windows_subsystem = "windows"]

fn main() {
    let has = |flag: &str| std::env::args().any(|argument| argument == flag);
    if let Err(error) = gonavo::launcher_window::start(has("--background"), has("--settings")) {
        gonavo::launcher_window::alert(&error.to_string());
    }
}
