use std::process::Command;

#[test]
fn preserves_version_when_started_without_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo")).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        concat!("Gonavo ", env!("CARGO_PKG_VERSION"))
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
fn help_exposes_service_install_and_regular_query() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("gonavo install"));
    assert!(help.contains("gonavo uninstall"));
    assert!(help.contains("gonavo disable <"));
    assert!(help.contains("web-suggestions"));
    assert!(help.contains("update-check"));
    assert!(help.contains("query <"));
    assert!(help.contains("launch [Alt+Space]"));
}

#[test]
fn enable_and_disable_change_only_the_named_network_features() {
    let appdata = std::env::temp_dir().join(format!("gonavo-cli-features-{}", std::process::id()));
    let file = appdata.join("Gonavo").join("settings.ini");
    let gonavo = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gonavo"))
            .args(args)
            .env("APPDATA", &appdata)
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "hotkey=Ctrl+Space\nlanguage=ru\n").unwrap();

    assert!(
        gonavo(&["disable", "web-suggestions", "update-check"])
            .status
            .success()
    );
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("hotkey=Ctrl+Space\n"));
    assert!(written.contains("language=ru\n"));
    assert!(written.contains("web_suggestions=0\n"));
    assert!(written.contains("update_check=0\n"));

    assert!(gonavo(&["enable", "update-check"]).status.success());
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("web_suggestions=0\n"));
    assert!(written.contains("update_check=1\n"));

    let rejected = gonavo(&["disable", "update-check", "telemetry"]);
    assert_eq!(rejected.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("telemetry"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), written);
    assert_eq!(gonavo(&["disable"]).status.code(), Some(2));

    std::fs::remove_dir_all(&appdata).unwrap();
}

#[test]
fn rejects_blank_queries_before_contacting_the_service() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["query", "  "])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn query_either_answers_or_names_the_missing_service() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["query", "cargo"])
        .output()
        .unwrap();
    if !output.status.success() {
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Dịch vụ Gonavo"));
    }
}

#[test]
fn rejects_hotkeys_without_a_supported_modifier_before_opening_a_window() {
    let output = Command::new(env!("CARGO_BIN_EXE_gonavo"))
        .args(["launch", "Space"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Phím tắt"));
}
