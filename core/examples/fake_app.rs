//! 測試更新用的假程式，一個執行檔扮演三個角色：Rondo、安裝檔（結尾附有內容、長度、SETUP）、旁邊的程式。
//! 「新版」的行為寫在安裝資料夾的 `mpv/version`：版本，空白，ok／crash／hang。
use rondo_core::{guard, library};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn main() {
    let exe = std::env::current_exe().unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let me = std::fs::read(&exe).unwrap();
    if let Some((rest, size)) = me.strip_suffix(b"SETUP").and_then(|m| m.split_last_chunk::<4>()) {
        std::process::exit(install(&serde_json::from_slice(&rest[rest.len() - u32::from_le_bytes(*size) as usize..]).unwrap()));
    }
    match args.first().map(String::as_str) {
        Some("--guard") => {
            let limits = guard::Limits { close: Duration::from_secs(5), install: Duration::from_secs(10), open: Duration::from_secs(6) };
            if let Err(e) = guard::run(Path::new(&args[1]), &std::env::var("RONDO_TEST_KEY").unwrap(), &limits) {
                eprintln!("{e}");
            }
        }
        // 照參數裡的工作開始更新，然後結束
        Some("--begin") => {
            let v: Value = serde_json::from_str(&args[1]).unwrap();
            guard::begin(&guard::Job::new(Path::new(&args[2]), v), &exe).unwrap();
        }
        _ => app(&exe, Path::new(&args[1])),
    }
}

fn install(v: &Value) -> i32 {
    let dir = PathBuf::from(v["dir"].as_str().unwrap());
    std::fs::write(dir.join("mpv/version"), v["version"].as_str().unwrap()).unwrap();
    v["code"].as_i64().unwrap() as i32
}

fn app(exe: &Path, data: &Path) {
    let line = std::fs::read_to_string(exe.with_file_name("mpv").join("version")).unwrap();
    let (version, act) = line.split_once(' ').unwrap();
    let start = guard::on_start(data, version);
    writeln!(std::fs::File::options().create(true).append(true).open(data.join("starts")).unwrap(), "{version} {start:?}").unwrap();
    if start == guard::Start::Leave {
        return;
    }
    if version == "2.0.0" {
        // 新版改了資料庫的格式，之後才壞掉
        let db = rusqlite::Connection::open(data.join("library.db")).unwrap();
        db.execute_batch("PRAGMA user_version=99").unwrap();
        library::kv_set(&db, "a", &json!("新版改過")).unwrap();
    }
    match act {
        "crash" => std::process::exit(3),
        "hang" => std::thread::sleep(Duration::from_secs(60)),
        _ => guard::alive(data, version),
    }
}
