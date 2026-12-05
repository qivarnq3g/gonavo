use std::process::Command;

#[test]
fn preserves_version_when_started_without_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo")).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "Gonavo 0.1.0"
    );
}

#[test]
fn rejects_paths_in_place_of_drive_letters() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["search", "D:\\Projects", "cargo"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("ổ đĩa"));
}

#[test]
fn help_lists_the_index_and_search_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(help.contains("index D:"));
    assert!(help.contains("search D:"));
}

#[test]
fn help_exposes_privileged_broker_and_regular_query() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("broker D:"));
    assert!(help.contains("query D:"));
}

#[test]
fn regular_query_reports_unavailable_broker_without_attempting_volume_access() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["query", "B:", "cargo"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("bộ lập chỉ mục"));
}

#[test]
fn advertises_the_desktop_launcher_and_configurable_hotkey() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("launch D: ["));
}

#[test]
fn rejects_hotkeys_without_a_supported_modifier_before_opening_a_window() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["launch", "D:", "Space"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Phím tắt"));
}
