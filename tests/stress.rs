use gonavo::actions;
use gonavo::calc;
use gonavo::catalog::{
    Catalog, EntryKind, FILE_CREATE, FILE_DELETE, QueryFilter, RENAME_NEW_NAME, Record, SortBy,
};
use gonavo::cli;
use gonavo::i18n::{ALL_SETTINGS, LanguageSetting};
use gonavo::launcher::{self, Candidate, Kind};
use gonavo::usage::{Learned, Usage};
use gonavo::web;
use std::ffi::OsString;
use std::sync::Arc;
use std::thread;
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

#[test]
fn stress_disk_cleanup_parallel_16_threads_and_large_files() {
    const GIB: u64 = 1 << 30;
    let mut catalog = Catalog::new(11, 2000);
    catalog.insert_link(make_record(20, 5, true, "Projects", 0));
    catalog.insert_link(make_record(21, 5, true, "Games", 0));
    catalog.insert_link(make_record(22, 5, true, "Temp", 0));
    let mut next_id = 30u64;
    let mut project_dirs = Vec::with_capacity(5_000);
    for proj in 0..500u64 {
        let p_id = next_id;
        next_id += 1;
        catalog.insert_link(make_record(p_id, 20, true, &format!("proj_{proj:03}"), 0));
        project_dirs.push(p_id);
        let nm_id = next_id;
        next_id += 1;
        catalog.insert_link(make_record(nm_id, p_id, true, "node_modules", 0));
        project_dirs.push(nm_id);
        let pkg_id = next_id;
        next_id += 1;
        catalog.insert_link(make_record(pkg_id, nm_id, true, "pkg", 0));
        let nested_nm = next_id;
        next_id += 1;
        catalog.insert_link(make_record(nested_nm, pkg_id, true, "node_modules", 0));
        project_dirs.push(nested_nm);
        for sub in 0..6u64 {
            let s_id = next_id;
            next_id += 1;
            catalog.insert_link(make_record(s_id, p_id, true, &format!("mod_{sub}"), 0));
            project_dirs.push(s_id);
        }
    }
    let base_file_id = 100_000u64;
    for i in 0..50_000u64 {
        let parent = match i % 20 {
            0 => 21,
            1 if i < 2_000 => 22,
            _ => project_dirs[(i as usize) % project_dirs.len()],
        };
        let size = if i < 10 {
            (5 + i) * GIB
        } else {
            ((i * 2654435761) % 2_000_000) + 64
        };
        let modified = 1_700_000_000u32 + (i % 80_000_000) as u32;
        catalog.insert_link(Record {
            id: base_file_id + i,
            parent,
            reason: 0,
            directory: false,
            name: format!("asset_{i}.dat").encode_utf16().collect(),
            size,
            modified,
        });
    }
    catalog.insert_link(Record {
        id: 900_000,
        parent: project_dirs[0],
        reason: 0,
        directory: false,
        name: "shared_big.vhdx".encode_utf16().collect(),
        size: 6 * GIB,
        modified: 1_790_000_000,
    });
    catalog.insert_link(Record {
        id: 900_000,
        parent: project_dirs[1],
        reason: 0,
        directory: false,
        name: "shared_big_link.vhdx".encode_utf16().collect(),
        size: 0,
        modified: 0,
    });
    catalog.remove_unreachable();
    let index = catalog.search_index();
    let shared = Arc::new((catalog, index));

    let handles: Vec<_> = (0..16)
        .map(|tid| {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                let (catalog, index) = (&shared.0, &shared.1);
                let fsizes = catalog.folder_sizes(None, &[21]);
                for iter in 0..8 {
                    match (tid + iter) % 6 {
                        0 => {
                            let top = index.query_filtered(
                                catalog,
                                "",
                                20,
                                &QueryFilter {
                                    kind: EntryKind::Files,
                                    exclude: vec![21],
                                    sort: SortBy::Size,
                                    ..Default::default()
                                },
                                None,
                            );
                            assert_eq!(top.len(), 20);
                            let mut prev = u64::MAX;
                            for slot in top {
                                let (dir, size, _) = catalog.entry_meta(slot).unwrap();
                                assert!(!dir);
                                assert!(size <= prev);
                                prev = size;
                                let p = catalog.path("D:\\", slot).unwrap();
                                assert!(!p.to_string_lossy().contains(r"\Games\"));
                            }
                        }
                        1 => {
                            let dirs = index.query_filtered(
                                catalog,
                                "",
                                10,
                                &QueryFilter {
                                    kind: EntryKind::Folders,
                                    max_depth: Some(1),
                                    exclude: vec![21],
                                    sort: SortBy::Size,
                                    ..Default::default()
                                },
                                Some(&fsizes),
                            );
                            assert_eq!(dirs.len(), 2);
                            assert!(
                                fsizes.get(dirs[0]) >= fsizes.get(dirs[1])
                                    && fsizes.get(dirs[0]) > 20 * GIB
                            );
                        }
                        2 => {
                            let nm = index.query_filtered(
                                catalog,
                                "node_modules",
                                600,
                                &QueryFilter {
                                    kind: EntryKind::Folders,
                                    exact: true,
                                    no_nested: true,
                                    sort: SortBy::Size,
                                    ..Default::default()
                                },
                                Some(&fsizes),
                            );
                            assert_eq!(nm.len(), 500);
                        }
                        3 => {
                            let newest = index.query_filtered(
                                catalog,
                                "",
                                25,
                                &QueryFilter {
                                    kind: EntryKind::Files,
                                    sort: SortBy::Modified,
                                    ..Default::default()
                                },
                                None,
                            );
                            assert_eq!(newest.len(), 25);
                            let mut prev = u32::MAX;
                            for slot in newest {
                                let (_, _, mtime) = catalog.entry_meta(slot).unwrap();
                                assert!(mtime <= prev);
                                prev = mtime;
                            }
                        }
                        4 => {
                            let temp = index.query_filtered(
                                catalog,
                                "",
                                20,
                                &QueryFilter {
                                    kind: EntryKind::Files,
                                    under: Some(22),
                                    modified_before: Some(1_750_000_000),
                                    sort: SortBy::Size,
                                    ..Default::default()
                                },
                                None,
                            );
                            for slot in temp {
                                let p = catalog.path("D:\\", slot).unwrap();
                                assert!(p.to_string_lossy().starts_with(r"D:\Temp\"));
                            }
                        }
                        _ => {
                            let _ = index.ranked_ids(catalog, "asset_123", 20);
                            let _ = index.fuzzy_ids(catalog, "shbg", 10);
                        }
                    }
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("parallel cleanup worker panicked");
    }
}

#[test]
fn stress_cli_argument_and_size_fuzzing() {
    let tokens = [
        "--files",
        "--folders",
        "--exact",
        "--no-nested",
        "--reverse",
        "--json",
        "--sort",
        "size",
        "modified",
        "name",
        "bogus",
        "--min-size",
        "--max-size",
        "0",
        "100B",
        "1.5GB",
        "9999999999999999999999TB",
        "-5MB",
        "NaN",
        "inf",
        "--older-than",
        "--newer-than",
        "7d",
        "24h",
        "2026-01-01",
        "999999999d",
        "0d",
        "--max-depth",
        "1",
        "0",
        "99999999999",
        "--in",
        "--exclude",
        r"D:\Projects",
        "",
        "--",
        "-n",
        "50",
        "node_modules",
        "báo cáo.pdf",
    ];
    let mut state = 0xD1B5_4A32_D192_ED03u64;
    let mut next = || -> usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize
    };
    for _ in 0..5_000 {
        let n = (next() % 8) + 1;
        let args: Vec<OsString> = (0..n)
            .map(|_| OsString::from(tokens[next() % tokens.len()]))
            .collect();
        let _ = cli::parse(&args);
        let raw = format!(
            "{}{}",
            tokens[next() % tokens.len()],
            tokens[next() % tokens.len()]
        );
        let _ = cli::parse_size(&raw);
    }
}
