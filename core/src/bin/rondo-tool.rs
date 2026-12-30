//! 指令列工具：核對兩個音樂庫、單獨掃描、複製資料、不開視窗執行伺服器。
use rondo_core::ext::net::{Https, Nowhere};
use rondo_core::{compare, library, player, remote, server};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const HELP: &str = "用法：
  rondo-tool compare <A> <B> [--all]
      比對兩個音樂庫（library.db，或裡面有 library.db 的資料夾），列出檔案、專輯、曲目、人物、credits 的差異
  rondo-tool scan --data <資料夾> <音樂資料夾>...
      掃描到指定的資料夾，不影響平常使用的音樂庫
  rondo-tool rebuild <資料夾>
      只重建索引，不讀音檔
  rondo-tool copy-data <來源資料夾> <目的資料夾>
      把 Python 版的音樂庫、最愛、播放紀錄、佇列與縮圖複製給新版使用
  rondo-tool serve --data <資料夾> [--port 7474] [--null-audio] [--offline]
      不開視窗執行伺服器
  rondo-tool check-update <update.json> <stable|beta> <更新資訊.json> <安裝檔>
      發布前確認：程式會不會接受這份更新資訊與安裝檔";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let r = match args.first().map(String::as_str) {
        Some("compare") => compare(rest),
        Some("scan") => scan(rest),
        Some("rebuild") => rebuild(rest),
        Some("copy-data") => copy(rest),
        Some("serve") => serve(rest),
        Some("check-update") => check_update(rest),
        _ => Err(HELP.to_string()),
    };
    r.unwrap_or_else(|e| {
        eprintln!("{e}");
        ExitCode::from(2)
    })
}

type Result<T> = std::result::Result<T, String>;

/// 分成 `--名稱 值` 與其餘參數。
fn option(args: &[String], name: &str) -> (Option<String>, Vec<String>) {
    let mut rest = args.to_vec();
    match rest.iter().position(|a| a == name) {
        Some(i) if i + 1 < rest.len() => {
            let v = rest.remove(i + 1);
            rest.remove(i);
            (Some(v), rest)
        }
        _ => (None, rest),
    }
}

fn compare(args: &[String]) -> Result<ExitCode> {
    let all = args.iter().any(|a| a == "--all");
    let paths: Vec<&String> = args.iter().filter(|a| *a != "--all").collect();
    let [a, b] = paths[..] else { return Err(HELP.into()) };
    let (mut total, top) = (0, if all { usize::MAX } else { 50 });
    println!("A：{a}\nB：{b}");
    for s in compare::compare(Path::new(a), Path::new(b))? {
        println!("\n{}：A {}，B {}，差異 {}", s.name, s.counts.0, s.counts.1, s.diffs.len());
        s.diffs.iter().take(top).for_each(|d| println!("  {d}"));
        if s.diffs.len() > top {
            println!("  還有 {} 項，加上 --all 全部列出", s.diffs.len() - top);
        }
        total += s.diffs.len();
    }
    println!("\n{}", if total == 0 { "完全一致".to_string() } else { format!("共 {total} 項差異") });
    Ok(ExitCode::from((total > 0) as u8))
}

fn scan(args: &[String]) -> Result<ExitCode> {
    let (data, roots) = option(args, "--data");
    let data = PathBuf::from(data.ok_or(HELP)?);
    if roots.is_empty() {
        return Err(HELP.into());
    }
    if let Some(r) = roots.iter().find(|r| !Path::new(r).is_absolute() || !Path::new(r).is_dir()) {
        return Err(format!("找不到資料夾（要用完整路徑）：{r}"));
    }
    let cache = data.join("covers");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let start = Instant::now();
    let last = std::sync::Mutex::new("");
    let s = library::scan(&data.join("library.db"), &cache, &roots, &|stage, done, total| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if *last != stage || (total > 0 && done == total) {
            println!("{:7.2} 秒  {stage} {done}/{total}", start.elapsed().as_secs_f64());
            *last = stage;
        }
    }, None)?;
    println!("{:7.2} 秒  完成：共 {} 首，讀取 {}，移除 {}，錯誤 {}", start.elapsed().as_secs_f64(), s.total, s.added, s.removed, s.errors);
    Ok(ExitCode::SUCCESS)
}

fn rebuild(args: &[String]) -> Result<ExitCode> {
    let [data] = args else { return Err(HELP.into()) };
    let file = Path::new(data).join("library.db");
    compare::open(&file)?;
    let mut db = library::connect(&file)?;
    let roots: Vec<String> = library::kv_get(&db, "folders").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let start = Instant::now();
    library::rebuild(&mut db, &roots)?;
    println!("重建索引 {:.2} 秒", start.elapsed().as_secs_f64());
    Ok(ExitCode::SUCCESS)
}

fn copy(args: &[String]) -> Result<ExitCode> {
    let [from, to] = args else { return Err(HELP.into()) };
    let (from, to) = (Path::new(from), Path::new(to));
    let target = to.join("library.db");
    if target.exists() {
        return Err(format!("{} 已經存在，不會覆蓋", target.display()));
    }
    let src = compare::open(from)?;
    std::fs::create_dir_all(to.join("covers")).map_err(|e| e.to_string())?;
    // 用 SQLite 的備份功能，原本的程式還開著也能取得完整內容
    let mut dst = rusqlite::Connection::open(&target).map_err(|e| e.to_string())?;
    rusqlite::backup::Backup::new(&src, &mut dst).and_then(|b| b.run_to_completion(1000, Duration::ZERO, None)).map_err(|e| e.to_string())?;
    // 外部資料與使用者選過的配對也一起帶走
    let (ext, ext_to) = (from.join("external.db"), to.join("external.db"));
    if ext.exists() {
        let src = rusqlite::Connection::open(ext).map_err(|e| e.to_string())?;
        let mut dst = rusqlite::Connection::open(ext_to).map_err(|e| e.to_string())?;
        rusqlite::backup::Backup::new(&src, &mut dst).and_then(|b| b.run_to_completion(1000, Duration::ZERO, None)).map_err(|e| e.to_string())?;
    }
    let mut n = 0;
    for f in std::fs::read_dir(from.join("covers")).into_iter().flatten().flatten() {
        n += std::fs::copy(f.path(), to.join("covers").join(f.file_name())).is_ok() as usize;
    }
    println!("已複製到 {}，縮圖 {n} 張", to.display());
    Ok(ExitCode::SUCCESS)
}

/// 用和程式相同的規則檢查，發布的人在上傳之前就知道別人收不收得到。
fn check_update(args: &[String]) -> Result<ExitCode> {
    use rondo_core::{guard, update};
    let [setup, channel, info, file] = args else { return Err(HELP.into()) };
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("讀不到 {p}：{e}"));
    let setup = update::Setup::parse(&String::from_utf8_lossy(&read(setup)?)).ok_or("公鑰或網址不正確")?;
    let v: serde_json::Value = serde_json::from_slice(&read(info)?).map_err(|e| e.to_string())?;
    let (s, p) = (|x: &serde_json::Value| x.as_str().unwrap_or_default().to_string(), &v["platforms"]["windows-x86_64"]);
    let found = update::Found { version: s(&v["version"]), url: s(&p["url"]), signature: s(&p["signature"]), notes: String::new() };
    let to = setup.judge(&semver::Version::new(0, 0, 0), update::Channel::parse(channel).ok_or(HELP)?, &[], &found)?.ok_or("不是新版")?;
    guard::verify(&setup.key, &found.signature, &read(file)?, &to)?;
    println!("{channel}：{to} 可以發布");
    Ok(ExitCode::SUCCESS)
}

fn serve(args: &[String]) -> Result<ExitCode> {
    let (data, rest) = option(args, "--data");
    let (port, rest) = option(&rest, "--port");
    let port: u16 = port.map_or(Ok(7474), |p| p.parse()).map_err(|_| "連接埠不正確")?;
    let config = server::Config {
        data: PathBuf::from(data.ok_or(HELP)?),
        mpv: player::find_mpv().ok_or("找不到 mpv，請安裝後設定環境變數 RONDO_MPV")?,
        null_audio: rest.iter().any(|a| a == "--null-audio"),
        remote_port: remote::PORT,
        idle_exit: None,
        web: if rest.iter().any(|a| a == "--offline") { Arc::new(Nowhere) } else { Arc::new(Https::new()) },
    };
    server::serve(config, &[port], |_, port| println!("http://127.0.0.1:{port}/"))?;
    Ok(ExitCode::SUCCESS)
}
