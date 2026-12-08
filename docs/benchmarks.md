# Gonavo benchmarks

This page holds the measurements behind the [performance summary](../README.md#performance) in the README. Each section states its scope, the Gonavo version and the sample size. Compare numbers only within one table, because the sections used different builds, workloads and machine load.

## Test machine

Windows 11 Pro x64 (build 26300), Intel Core i5-12450HX, 11.8 GB RAM, NVIDIA GeForce RTX 3050 Laptop GPU, and two NVMe SSDs formatted as NTFS (`C:` with 225.6 GB used, `D:` with 192.9 GB used).

Release builds use `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"` and a statically linked C runtime (`+crt-static`).

## 1. Gonavo and Everything on the same drive

Measured on 2026-12-04 and published with v0.2.10; not repeated since. Both tools ran at the same time against the same live NTFS volume (`D:`, about 1.04 million items), in 3 runs of 300 interleaved paired queries (`n = 900`, 15 query patterns shuffled in each round). Timing covers the client request through result retrieval, with no process start and no drawing. Everything 1.4.1.1032 was queried through its official SDK with size and date indexing turned off. Gonavo applied its per-user NTFS permission check to every query. Percentiles use the nearest-rank method `sorted[ceil(p * n) - 1]`.

![Paired benchmark of Gonavo and Everything 1.4](../assets/bench-everything.svg)

| Metric | Scope and sample | Gonavo | Everything 1.4.1.1032 | Notes |
|---|---|---|---|---|
| Query latency, median | Median of 3 runs, `n = 900` paired queries | 2.90 ms | 11.82 ms | Same paths in the same order on 900 of 900 pairs |
| Query latency, 95th percentile | Median of 3 runs, `n = 900` paired queries | 4.85 ms | 15.89 ms | Gonavo faster on 899 of 900 pairs |
| Initial index ready | One observation (`n = 1`), warm OS cache | 1.99 s | 7.47 s | Fresh MFT scan of about 1.04 million items |
| Process memory (working set) | Median of 10 idle samples | 94.7 MiB | 61.9 MiB | The Everything figure counts its client process only, not its shared service |

## 2. Search engine scaling and stress

In-process `Catalog` and `SearchIndex` benchmarks from [`tests/extreme_bench.rs`](../tests/extreme_bench.rs), on synthetic corpora that include realistic system and build noise folders (`WinSxS`, `node_modules`, `.cargo`, `target/.fingerprint`). They exclude IPC and permission checks. Percentiles use the nearest-rank method `sorted[floor(p * n)]`. Each figure is the median of three release runs. These figures predate v0.2.27. Its name filter keeps a 1,024-bit map of byte pairs for every block of 64 names, which is 2 bytes per item by design. Rerun three times on each version in alternation on 2026-12-07, the memory-scaling benchmark gave least-squares fits of 49.1 bytes per item for v0.2.26 and 52.4 for v0.2.27; at one million items the three v0.2.27 runs differed by up to 2.8 bytes per item.

![Memory scaling and query latency on one million items](../assets/bench-scale.svg)

| Benchmark | Sample or workload | Result |
|---|---|---|
| Memory scaling | 100k, 300k, 600k and 1.0M items | 4.5 MB (84 ms), 14.5 MB (316 ms), 29.1 MB (631 ms), 47.3 MB (1,090 ms); least-squares fit 49.8 bytes per item (`R^2 = 0.9995`) |
| Query latency on 1,000,016 items | `n = 300` (20 rounds of 15 patterns) | p50 1.16 ms, p95 5.53 ms, p99 6.44 ms, max 6.81 ms, all below one 60 Hz frame (16.67 ms) |
| USN update storm | 20,000 events (8k create, 6k rename, 6k delete) | 12 ms including `SearchIndex::update` |
| Parallel reads, 16 threads | `n = 1,600` concurrent queries on 250k items | 131 ms wall time (12,213 queries per second); p50 0.54 ms, p95 3.78 ms, p99 5.38 ms |
| Index snapshot on disk | 250,000 items written, read back and counted | 13.1 MB (about 55 bytes per item); write 54 ms (about 243 MB/s), read 69 ms (about 190 MB/s) |
| Input fuzzing | 10,000 random inputs for each of 7 parsers (about 70k calls) | 31 ms in total, no panics, no hangs |
| Leak check under churn | 50 cycles of 3,000 USN operations (150,000 changes) | 44 ms in total; baseline `(50004, 12)` preserved exactly, no leaked slots |

## 3. Installed service on live drives

### v0.2.27

Measured on 2026-12-07 on the same machine against the installed `Gonavo` Windows service indexing `C:` and `D:` live, with the client and patterns of the v0.2.18 test below: a persistent named pipe client (no process start), the per-user NTFS permission check included, 24 query patterns shuffled in each round, and nearest-rank percentiles `sorted[ceil(p * n) - 1]`. v0.2.26 was measured the same day, just before the in-app update to v0.2.27. Each pattern returned the same number of results in both versions.

| Test | Sample | v0.2.26 | v0.2.27 |
|---|---|---|---|
| Service query latency, median | `n = 1,440` (3 runs of 20 rounds of 24 patterns), all succeeded | 9.6 ms | 3.2 ms |
| Service query latency, 95th percentile | Same queries | 30.1 ms | 10.3 ms |
| One letter (`a`, `e`, `s`, `m`), median | `n = 240` | 8.1 ms | 3.4 ms |
| Short words (`co`, `src`, `lib`, `doc`), median | `n = 240` | 12.1 ms | 3.5 ms |
| Whole names (`cargo.toml`, `readme`, `config`, `main`, `notepad`, `explorer.exe`), median | `n = 360` | 9.1 ms | 2.6 ms |
| Extension filters (`*.pdf`, `*.rs`, `report *.docx`, `.png icon`), median | `n = 240` | 10.0 ms | 2.9 ms |
| Vietnamese (`báo cáo`, `tài liệu`, `hình ảnh`), median | `n = 180` | 5.6 ms | 1.4 ms |
| Fuzzy fallback (`crgotml`, `gnvsrvc`, `zzqxv`), median | `n = 180` | 27.0 ms | 9.8 ms |

v0.2.27 closes the directory handles used by the permission check after it sends the answer, so a client that connects again at once waits for that cleanup. In these back-to-back runs, the median time to open the pipe was about 0.14 ms after every pattern in v0.2.26, and between 0.16 ms (after Vietnamese patterns) and 0.49 ms (after short words) in v0.2.27; the latencies above include it. With pauses of 30 to 600 ms between queries, as between keystrokes, the median connection time in v0.2.27 was 0.12 to 0.18 ms (two patterns, `n = 10` for each pause and pattern). Read ten times at one-second intervals while the service was idle after these runs, its working set was 88.2 MiB and its private memory 110.2 MiB in every sample. The number of indexed items was not recorded, so these figures are not comparable with the v0.2.18 row below, which was read right after the index build.

### v0.2.18

Measured against the installed `Gonavo` Windows service indexing `C:` and `D:` live (1.64 million items). Query timing uses a persistent named pipe client (no process start) and includes the per-user NTFS permission check. 24 query patterns are shuffled in each round, and percentiles use the nearest-rank method `sorted[ceil(p * n) - 1]`.

| Test | Sample or condition | Result |
|---|---|---|
| Service query latency | `n = 1,440` (3 runs of 20 rounds of 24 patterns) | 1,440 of 1,440 succeeded; p50 5.0 ms, p95 14.9 ms |
| Same index build before the scheduling fix | `n = 1,440`, same day and machine | p50 17.6 ms, p95 55.6 ms; Windows ran the service threads on efficiency cores until the service requested high quality of service (HighQoS) |
| Service memory after the index build | Idle service after startup | Private 100.5 MiB (v0.2.17: 190.6 MiB), working set 68.5 MiB |
| Executable sizes | Release builds with `+crt-static` | `gonavo.exe` 2.15 MB, `gonavo-launcher.exe` 2.03 MB |

### v0.2.9

End-to-end tests in which each command-line query timing includes starting `gonavo.exe`, the named pipe round trip and the per-user NTFS permission check.

![Live stress test and 97 percent RAM pressure test](../assets/bench-stress.svg)

| Test | Sample or condition | Result |
|---|---|---|
| Executable sizes | Release builds with `+crt-static` | `gonavo.exe` 1.61 MB, `gonavo-launcher.exe` 1.37 MB, no `VCRUNTIME140.dll` imports |
| Baseline query latency | `n = 30`, normal load (about 86% RAM in use) | 30 of 30 succeeded; p50 39 ms, p95 87 ms, max 88 ms |
| Sustained sequential burst | `n = 300`, 20 mixed patterns | 300 of 300 succeeded; p50 41 ms, p95 86 ms, p99 119 ms, max 218 ms |
| Concurrent clients | 20 parallel workers with 10 queries each (`n = 200`) | 200 of 200 succeeded, no broken pipes |
| 97% RAM in use and 4 threads of CPU load | `n = 50` with 356 MB of physical memory free | 50 of 50 succeeded; p50 75 ms, p95 134 ms, max 155 ms |
| Memory after a repeated burst | Second `n = 100` burst on a warm service | Working set 142.8 MB before and after, private 208.6 MB before and after, 135 handles before and after |
| Hard memory cap (Windows job object) | `JOB_OBJECT_LIMIT_PROCESS_MEMORY` | `gonavo query` passes with a 4 MB cap (40 ms); the 100k stress suite passes with a 16 MB cap (167 ms) |
| Live USN propagation on `D:` | One probe each for create, rename and delete, then a command-line query | Delete 48 ms, create 54 ms, rename 71 ms |

## 4. Command-line search vs disk walkers

Measured on 2026-12-08 on the same laptop (`C:` and `D:`, 1,484,913 files listed by `rg --files --hidden --no-ignore C:\ D:\` in a 204.5 s warmup pass). All timings are end-to-end wall clock from Python `subprocess.run` (or PowerShell `Stopwatch` for `Get-ChildItem`), including process startup and, for Gonavo, per-user NTFS permission checks.

### Same-pass disk-walker baseline (v0.2.30)

Captured sequentially right after the warmup pass. Free physical memory dropped from 4.08 GB before the run to 0.77 GB after the full-drive scans warmed the OS file cache. In v0.2.30, `gonavo q` still shared the search window's ranking caps (max 2 duplicate names and 20 results total).

| Scenario | Method | Sample | Median | Matches |
|---|---|---|---|---|
| Whole PC: `operator-contract.md` (3 copies on disk) | `gonavo q` (v0.2.30) | `n = 5` | 26.6 ms | 2 |
| Same | `rg --files --hidden --no-ignore -g` | `n = 1` | 10,922.9 ms | 3 |
| Same | `rg --files -g` (default ignore/hidden rules) | `n = 1` | 31,943.2 ms | 1 |
| Same | `cmd /c dir /s /b /a` | `n = 1` | 63,137.8 ms | 3 |
| Same | GNU `find /c /d -iname` | `n = 1` | 99,833.1 ms | 2 (re-run: 98.0 s, 3) |
| Same | PowerShell `Get-ChildItem -Recurse -Force -Filter` | `n = 1` | 161,471.6 ms | 3 |
| Single repo (`D:\Projects\gonavo`): `launcher_window.rs` | `gonavo q` (v0.2.30) | `n = 5` | 26.3 ms | 1 |
| Same | `rg --files -g` | `n = 5` | 35.7 ms | 1 |
| Same | `cmd /c dir /s /b /a` | `n = 3` | 274.7 ms | 1 |
| Same | PowerShell `Get-ChildItem -Recurse -Force -Filter` | `n = 3` | 596.6 ms | 1 |
| Same | GNU `find` | `n = 3` | 715.3 ms | 1 |
| Whole PC: `*.mp4` | `gonavo q .mp4 -n 1000` (v0.2.30) | `n = 3` | 33.3 ms | 20 |
| Same | `rg --files --hidden --no-ignore -g *.mp4` | `n = 1` | 44,446.9 ms | 636 |

An empty `powershell -NoProfile -ExecutionPolicy Bypass -File` invocation alone took a median of 171.6 ms (`n = 5`).

### v0.2.31 live CLI measurements

Measured on the same day after installing v0.2.31 (which decoupled CLI ranking from the search window, raised the limit to 1,000 per drive and added server-side `--in` and `--files`/`--folders` filtering):

| Command | Sample | Median | Matches |
|---|---|---|---|
| `gonavo q operator-contract.md -n 50` | `n = 5` | 20.2 ms | 3 (all copies) |
| `gonavo q --folders agentconfig -n 50` | `n = 5` | 24.1 ms | 50 |
| `gonavo q .mp4 -n 1000` | `n = 5` | 63.9 ms | 633 across `C:` and `D:` |
| `gonavo q --in . HEAD` (in `D:\Projects\gonavo`) | `n = 5` | 30.1 ms | 20 (`.git\HEAD` first) |
| `gonavo q --in . in: ranked_with .rs` | `n = 3` | 40.1 ms | 6 |
| `gonavo q bao cao .pdf --json` | `n = 5` | 19.3 ms | 2 (accent-insensitive, ASCII JSON) |

Same-minute paired comparison inside `D:\Projects\gonavo` (`n = 5` each, v0.2.31 vs `ripgrep`):

| Query | `gonavo q --in .` | `ripgrep --files` | Notes |
|---|---|---|---|
| `launcher_window.rs` | 16.9 ms (1) | 21.3 ms (1) | Same file |
| `main.rs` | 19.0 ms (4) | 30.1 ms (1) | `gonavo` includes gitignored `target/` paths ranked after `src\main.rs` |
| `.rs` (`-n 100` / `-g *.rs`) | 16.8 ms (44) | 24.3 ms (37) | `gonavo` includes gitignored `.rs` files |

## Reproduce

Run the engine stress suite and regenerate the charts from a PowerShell prompt in the repository root:

```powershell
cargo test --release --test extreme_bench -- --ignored --nocapture --test-threads=1
python scripts/plot_benchmarks.py
```
