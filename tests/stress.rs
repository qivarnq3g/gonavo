use gonavo::actions;
use gonavo::calc;
use gonavo::catalog::{Catalog, FILE_CREATE, FILE_DELETE, RENAME_NEW_NAME, Record};
use gonavo::i18n::{ALL_SETTINGS, LanguageSetting};
use gonavo::launcher::{self, Candidate, Kind};
use gonavo::usage::{Learned, Usage};
use gonavo::web;
use std::ffi::OsString;
use std::time::Instant;

fn make_record(id: u64, parent: u64, directory: bool, name: &str, reason: u32) -> Record {
    Record {
        id,
        parent,
        reason,
        directory,
        name: name.encode_utf16().collect(),
        size: 0,
        modified: 0,
    }
}

fn synthetic_catalog(total_files: u64) -> Catalog {
    let mut catalog = Catalog::new(7, 1000);
    let dirs = [
        (20, 5, "Users"),
        (21, 20, "Documents"),
        (22, 21, "Reports"),
        (23, 21, "Designs"),
        (24, 21, "Projects"),
        (25, 24, "node_modules"),
        (26, 24, "target"),
        (27, 26, ".fingerprint"),
        (28, 5, "Windows"),
        (29, 28, "WinSxS"),
    ];
    for &(id, parent, name) in &dirs {
        catalog.insert_link(make_record(id, parent, true, name, 0));
    }
    let prefixes = [
        "bao_cao", "budget", "invoice", "mockup", "banner", "project", "config", "notes", "photo",
        "lecture",
    ];
    let exts = [
        ".pdf", ".docx", ".xlsx", ".png", ".psd", ".mp4", ".rs", ".toml", ".md", ".txt",
    ];
    for i in 0..total_files {
        let id = 100 + i;
        let bucket = (i % 10) as usize;
        let parent = match i % 12 {
            0..=2 => 22,
            3 | 4 => 23,
            5 | 6 => 24,
            7 => 25,
            8 => 27,
            9 => 29,
            _ => 21,
        };
        let name = if parent == 27 {
            format!("{}-{:016x}", prefixes[bucket], i)
        } else {
            format!("{}_{}{}", prefixes[bucket], i, exts[(i / 10 % 10) as usize])
        };
        catalog.insert_link(make_record(id, parent, false, &name, 0));
    }
    catalog.insert_link(make_record(
        100 + total_files + 1,
        22,
        false,
        "Báo cáo tổng kết quý 4.pdf",
        0,
    ));
    catalog.insert_link(make_record(
        100 + total_files + 2,
        23,
        false,
        "Hero Banner Final.psd",
        0,
    ));
    catalog.insert_link(make_record(
        100 + total_files + 3,
        24,
        false,
        "Cargo.toml",
        0,
    ));
    catalog.remove_unreachable();
    catalog
}

#[test]
fn stress_100k_catalog_queries_and_incremental_usn_churn() {
    let build_start = Instant::now();
    let mut catalog = synthetic_catalog(100_000);
    let mut index = catalog.search_index();
    let build_ms = build_start.elapsed().as_millis();
    let (files, dirs) = catalog.counts();
    assert!(
        files + dirs >= 100_000,
        "expected >= 100k items, got {}",
        files + dirs
    );

    let queries = [
        "a",
        "b",
        "bao cao",
        "bao cao .pdf",
        "cargo.toml",
        "banner .psd",
        "budget .xlsx",
        "notes .md",
        "mockup .png",
        "zzznomatch",
    ];
    let mut latencies_us = Vec::with_capacity(200);
    for round in 0..20 {
        for &query in &queries {
            let start = Instant::now();
            let ranked = index.ranked_ids(&catalog, query, 120);
            if ranked.is_empty() {
                let _ = index.fuzzy_ids(&catalog, query, 80);
            }
            latencies_us.push(start.elapsed().as_micros());
            if round == 0 && query == "bao cao .pdf" {
                let paths: Vec<_> = ranked
                    .iter()
                    .filter_map(|&slot| catalog.path("D:\\", slot))
                    .collect();
                assert!(
                    paths
                        .iter()
                        .any(|p| p.to_string_lossy().contains("Báo cáo tổng kết quý 4.pdf"))
                );
            }
        }
    }
    latencies_us.sort_unstable();
    let median_us = latencies_us[latencies_us.len() / 2];
    let p95_us = latencies_us[(latencies_us.len() * 95) / 100];

    let churn_start = Instant::now();
    for i in 0..2_000u64 {
        let id = 200_000 + i;
        catalog.apply(make_record(
            id,
            24,
            false,
            &format!("live_created_{i}.rs"),
            FILE_CREATE,
        ));
    }
    for i in 0..1_500u64 {
        let id = 200_000 + i;
        catalog.apply(make_record(
            id,
            22,
            false,
            &format!("live_renamed_{i}.pdf"),
            RENAME_NEW_NAME,
        ));
    }
    for i in 0..1_500u64 {
        let id = 200_000 + i;
        catalog.apply(make_record(id, 22, false, "", FILE_DELETE));
    }
    index.update(&mut catalog);
    let churn_ms = churn_start.elapsed().as_millis();

    let remaining = index.ranked_ids(&catalog, "live_created_1999", 5);
    assert_eq!(remaining.len(), 1);
    assert!(index.ranked_ids(&catalog, "live_renamed_0", 5).is_empty());

    eprintln!(
        "[STRESS 100k] build={}ms median={}us p95={}us churn(5k)={}ms",
        build_ms, median_us, p95_us, churn_ms
    );
}

#[test]
fn stress_adversarial_inputs_and_multi_persona_ranking() {
    let adversarial = [
        "",
        "   ",
        "\t\r\n",
        "1/0",
        "0/0",
        "999999999^999999999",
        "((((((((((((((((1+1))))))))))))))))",
        "((((((1+2",
        "sqrt(-999)",
        "2026-12-05",
        "05/12/2026",
        "---+++***///%%%",
        "https://",
        "http://",
        "www.",
        "www.a",
        "https://github.com/qivarnq3g/gonavo",
        "www.google.com/search?q=test",
        "日本語 テスト .pdf",
        "Русский файл .docx",
        "中文文档 .xlsx",
        &"a".repeat(240),
        &"((1+1)+".repeat(40),
    ];
    for input in adversarial {
        let _ = calc::evaluate(input);
        let _ = web::direct_url(input);
        let _ = gonavo::catalog::Query::parse(input);
    }

    let apps = [
        Candidate {
            name: "Visual Studio Code".to_owned(),
            detail: String::new(),
            kind: Kind::Application,
            target: OsString::from("vscode"),
            shell_item: None,
            keywords: "",
        },
        Candidate {
            name: "Adobe After Effects 2027".to_owned(),
            detail: String::new(),
            kind: Kind::Application,
            target: OsString::from("ae"),
            shell_item: None,
            keywords: "",
        },
        Candidate {
            name: "Microsoft Word".to_owned(),
            detail: String::new(),
            kind: Kind::Application,
            target: OsString::from("word"),
            shell_item: None,
            keywords: "",
        },
        Candidate {
            name: "Báo cáo tài chính.pdf".to_owned(),
            detail: r"D:\Work".to_owned(),
            kind: Kind::File,
            target: OsString::from(r"D:\Work\Báo cáo tài chính.pdf"),
            shell_item: None,
            keywords: "",
        },
    ];
    let learned = Learned::default();
    let usage = Usage::default();
    for setting in ALL_SETTINGS {
        let LanguageSetting::Fixed(lang) = setting else {
            continue;
        };
        let lang_actions = actions::candidates(lang);
        let pool: Vec<&Candidate> = apps.iter().chain(lang_actions.iter()).collect();
        assert_eq!(
            launcher::ranked_with("vsc", pool.iter().copied(), &learned, &usage)[0].target,
            OsString::from("vscode")
        );
        assert_eq!(
            launcher::ranked_with("ae", pool.iter().copied(), &learned, &usage)[0].target,
            OsString::from("ae")
        );
        assert_eq!(
            launcher::ranked_with("wifi", pool.iter().copied(), &learned, &usage)[0].target,
            OsString::from("ms-settings:network-wifi")
        );
        assert_eq!(
            launcher::ranked_with("dark mode", pool.iter().copied(), &learned, &usage)[0].target,
            OsString::from("ms-settings:colors")
        );
        assert_eq!(
            launcher::ranked_with("bao cao .pdf", pool.iter().copied(), &learned, &usage)[0].target,
            OsString::from(r"D:\Work\Báo cáo tài chính.pdf")
        );
    }
}
