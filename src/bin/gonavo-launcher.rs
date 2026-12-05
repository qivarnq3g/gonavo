#![windows_subsystem = "windows"]

fn main() {
    if let Err(error) =
        gonavo::launcher_window::start(std::env::args().any(|argument| argument == "--background"))
    {
        gonavo::launcher_window::alert(&error.to_string());
    }
}
