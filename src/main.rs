mod broker;
mod catalog;
mod glass;
mod icons;
mod launcher;
mod launcher_window;
mod ntfs;
mod pipe;
mod visibility;

use catalog::Catalog;
use ntfs::Volume;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = concat!("Gonavo ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "\
Gonavo tìm tệp và thư mục theo tên trên một ổ NTFS.

  gonavo index D:
  gonavo search D: <tên>
  gonavo measure D:
  gonavo broker D:
  gonavo query D: <tên>
  gonavo launch D: [Ctrl+Alt+Space]

Lệnh index tạo hoặc cập nhật chỉ mục. Lệnh search cập nhật rồi trả tối đa 20 đường dẫn.
Lệnh measure in READY khi chỉ mục sẵn sàng, rồi đọc từng dòng truy vấn và in số kết quả cùng thời gian tính bằng nano giây.
Lệnh broker chạy bằng quyền quản trị. Lệnh query dùng kênh tìm kiếm bằng quyền của người gọi.
Lệnh launch mở trình khởi chạy bằng quyền thường và cho phép đổi phím tắt.
Lệnh index, search và measure truy cập trực tiếp ổ NTFS nên cần quyền quản trị.";

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let Some(command) = args.next() else {
        println!("{VERSION}");
        return ExitCode::SUCCESS;
    };
    let rest: Vec<_> = args.collect();
    if command == "--help" && rest.is_empty() {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if command == "--version" && rest.is_empty() {
        println!("{VERSION}");
        return ExitCode::SUCCESS;
    }
    let Some(command @ ("index" | "search" | "measure" | "broker" | "query" | "launch")) =
        command.to_str()
    else {
        eprintln!("Lệnh không hợp lệ. Dùng gonavo --help để xem cách sử dụng.");
        return ExitCode::from(2);
    };
    let expected = if matches!(command, "search" | "query") {
        2
    } else {
        1
    };
    if rest.len() != expected && !(command == "launch" && rest.len() == 2) {
        eprintln!("Số đối số không hợp lệ. Dùng gonavo --help để xem cách sử dụng.");
        return ExitCode::from(2);
    }
    let Some(drive) = rest[0].to_str().and_then(parse_drive) else {
        eprintln!("Chỉ định ổ đĩa bằng một ký tự ổ và dấu hai chấm, ví dụ D:.");
        return ExitCode::from(2);
    };
    if command == "launch" {
        let hotkey = if let Some(argument) = rest.get(1) {
            argument.to_str().and_then(launcher::Hotkey::parse)
        } else {
            launcher::Hotkey::parse(launcher::DEFAULT_HOTKEY)
        };
        let Some(hotkey) = hotkey else {
            eprintln!(
                "Phím tắt cần Ctrl hoặc Alt, có thể thêm Shift, và một chữ cái, chữ số hoặc Space."
            );
            return ExitCode::from(2);
        };
        return match launcher_window::run(&drive, hotkey) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    let query = if matches!(command, "search" | "query") {
        let Some(query) = rest[1].to_str().filter(|term| !term.trim().is_empty()) else {
            eprintln!("Nhập tên tệp hoặc thư mục cần tìm.");
            return ExitCode::from(2);
        };
        query
    } else {
        ""
    };
    match run(command, &drive, query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            match error.raw_os_error() {
                Some(5) if command != "query" => eprintln!(
                    "Không có quyền truy cập. Hãy chạy PowerShell bằng quyền quản trị. {error}"
                ),
                Some(1178 | 1179) => {
                    eprintln!("Không đọc được nhật ký thay đổi NTFS trên ổ {drive}. {error}")
                }
                _ => eprintln!("Lỗi trên ổ {drive}. {error}"),
            }
            ExitCode::FAILURE
        }
    }
}

fn parse_drive(input: &str) -> Option<String> {
    let [letter, b':'] = input.as_bytes() else {
        return None;
    };
    letter
        .is_ascii_alphabetic()
        .then(|| input.to_ascii_uppercase())
}

fn run(command: &str, drive: &str, query: &str) -> io::Result<()> {
    if command == "broker" {
        return broker::serve(drive);
    }
    if command == "query" {
        let mut output = io::stdout().lock();
        for path in broker::query(drive, query)? {
            writeln!(output, "{}", path.display())?;
        }
        return Ok(());
    }
    let volume = Volume::open(drive)?;
    let mut catalog = sync_catalog(&volume)?;
    let root = format!("{drive}\\");
    if command == "index" {
        let (files, folders) = catalog.counts();
        println!("Đã lập chỉ mục {files} tệp và {folders} thư mục trên ổ {drive}.");
    } else if command == "search" {
        let search = catalog.search_index();
        let results = search.search(&catalog, &root, query, 20);
        let mut output = io::stdout().lock();
        for path in results.paths {
            writeln!(output, "{}", path.display())?;
        }
        eprintln!("Tìm thấy {} kết quả.", results.total);
    } else {
        let search = catalog.search_index();
        let mut output = io::stdout().lock();
        let (files, directories) = catalog.counts();
        writeln!(output, "READY\t{files}\t{directories}")?;
        output.flush()?;
        for query in io::stdin().lock().lines() {
            let query = query?;
            let start = Instant::now();
            let results = search.search(&catalog, &root, &query, 20);
            std::hint::black_box(&results.paths);
            writeln!(output, "{}\t{}", results.total, start.elapsed().as_nanos())?;
            output.flush()?;
        }
    }
    Ok(())
}

fn sync_catalog(volume: &Volume) -> io::Result<Catalog> {
    let local = env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("Thiếu đường dẫn LOCALAPPDATA"))?;
    let directory = PathBuf::from(local).join("Gonavo").join("index");
    fs::create_dir_all(&directory)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(format!("{}.lock", volume.key)))?;
    lock.lock()?;
    let path = directory.join(format!("{}.bin", volume.key));
    let state = File::open(&path).and_then(Catalog::read);
    match state {
        Ok(mut catalog) => {
            let cursor = catalog.cursor;
            if volume.refresh(&mut catalog, volume.journal()?)?.is_some() {
                catalog.remove_unreachable();
                if cursor != catalog.cursor {
                    store_catalog(&path, &catalog)?;
                }
                return Ok(catalog);
            }
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
            ) => {}
        Err(error) => return Err(error),
    }

    for _ in 0..3 {
        let mut catalog = volume.build(volume.journal()?)?;
        if volume.refresh(&mut catalog, volume.journal()?)?.is_some() {
            catalog.remove_unreachable();
            store_catalog(&path, &catalog)?;
            return Ok(catalog);
        }
    }
    Err(io::Error::other(
        "Nhật ký NTFS thay đổi trong lúc lập chỉ mục. Hãy thử lại.",
    ))
}

fn store_catalog(path: &Path, catalog: &Catalog) -> io::Result<()> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let temporary = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        timestamp.as_nanos()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = catalog.write(&file);
    drop(file);
    let result = result.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
