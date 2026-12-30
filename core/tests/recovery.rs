//! 中斷、讀不到、寫不進去之後，資料與狀態仍要正確。
mod common;
use common::{has_ffmpeg, make};
use rondo_core::ext::store::Store;
use rondo_core::library as lib;
use rondo_core::server::{App, Config};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn scan(db: &Path, cache: &Path, roots: &[&Path]) -> lib::Summary {
    let roots: Vec<String> = roots.iter().map(|r| r.to_str().unwrap().to_string()).collect();
    lib::scan(db, cache, &roots, &|_, _, _| (), Some(2)).unwrap()
}

/// 每首歌的檔名與編號。
fn ids(db: &Path) -> Vec<(String, i64)> {
    let db = lib::connect(db).unwrap();
    let mut v: Vec<(String, i64)> = lib::tracks(&db, "all", 1000, 0).unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap())).collect();
    v.sort();
    v
}

/// 讓檔案暫時讀不到：Windows 用獨占開啟；其他系統換成指向資料夾的連結，開得了但讀取會失敗。
fn unreadable<T>(file: &Path, f: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    {
        // 時間也要變，才會重讀；先關掉一次，資料夾清單上的時間才會更新
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::OpenOptions::new().write(true).open(file).unwrap().set_modified(time).unwrap();
        let _hold = std::os::windows::fs::OpenOptionsExt::share_mode(fs::OpenOptions::new().read(true), 0).open(file).unwrap();
        f()
    }
    #[cfg(unix)]
    {
        let away = file.with_extension("away");
        fs::rename(file, &away).unwrap();
        std::os::unix::fs::symlink(file.parent().unwrap(), file).unwrap();
        let r = f();
        fs::remove_file(file).unwrap();
        fs::rename(&away, file).unwrap();
        r
    }
}

/// 檔案剛好讀不到時，原本正確的 tag 不能被蓋掉；新的檔案讀得到之後要補讀。
#[test]
fn unreadable_file_keeps_its_tags_and_is_read_later() {
    if !has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (root, db, cache) = (tmp.path().join("m"), tmp.path().join("l.db"), tmp.path().join("c"));
    let (old, new) = (root.join("a.flac"), root.join("b.flac"));
    make(&old, 0.2, 440, &[("title", "舊歌")]);
    let go = || scan(&db, &cache, &[&root]);
    go();
    let names = || ids(&db).into_iter().map(|x| x.0).collect::<Vec<_>>();
    assert_eq!(unreadable(&old, go).errors, 1);
    assert_eq!(names(), ["舊歌"]);
    go();
    assert_eq!(names(), ["舊歌"]);
    make(&new, 0.2, 440, &[("title", "新歌")]);
    assert_eq!(unreadable(&new, go).errors, 1);
    // 還讀不到的新檔不列出來，免得用檔名當歌名；下次讀得到就補上
    assert_eq!(names(), ["舊歌"]);
    assert_eq!(go().errors, 0);
    assert_eq!(names(), ["新歌", "舊歌"]);
    assert_eq!(go().added, 0);
}

/// 讀到一半斷線的，不能記成「沒有讀音」：檔案沒變就不會再讀。
#[test]
fn readings_are_not_lost_when_the_file_drops_out() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.wav");
    common::wav(&f, 0.2, 1, &[("title", "歌"), ("title_sort", "ウタ")]);
    let read = || rondo_core::tags::sorts(&f).map(|m| m.get("title_sort").is_some());
    assert_eq!(read(), Some(true));
    assert_eq!(unreadable(&f, read), None);
    assert_eq!(read(), Some(true));
}

fn png(side: u32) -> Vec<u8> {
    let mut b = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(side, side, |x, y| image::Rgb([x as u8, y as u8, 9])).write_to(&mut b, image::ImageFormat::Png).unwrap();
    b.into_inner()
}

/// 縮圖寫不進去（磁碟滿、資料夾不見）時，下次掃描要再做。
#[test]
fn covers_are_retried_when_they_could_not_be_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, db, cache) = (tmp.path().join("m"), tmp.path().join("l.db"), tmp.path().join("c"));
    fs::create_dir_all(root.join("壞圖")).unwrap();
    fs::write(root.join("a.wav"), "a").unwrap();
    fs::write(root.join("cover.png"), png(64)).unwrap();
    fs::write(root.join("壞圖/b.wav"), "b").unwrap();
    fs::write(root.join("壞圖/cover.png"), "不是圖").unwrap();
    scan(&db, &cache, &[&root]);
    let covers = || lib::albums(&lib::connect(&db).unwrap()).unwrap().iter().filter(|a| !a["cover"].is_null()).count();
    assert_eq!(covers(), 0);
    fs::create_dir(&cache).unwrap();
    scan(&db, &cache, &[&root]);
    assert_eq!(covers(), 1);
    // 看不懂的圖片不必每次重試
    let left: i64 = lib::connect(&db).unwrap().query_row("SELECT COUNT(*) FROM albums WHERE cover_sig IS NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

/// 磁碟在最後一段才滿：不能把半張圖當成完成。
#[cfg(target_os = "linux")]
#[test]
fn half_written_cover_is_not_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("c");
    fs::create_dir(&cache).unwrap();
    fs::write(tmp.path().join("cover.png"), png(16)).unwrap();
    let go = || rondo_core::tags::cover(&[], tmp.path(), &cache);
    let hash = go().unwrap().unwrap();
    for f in fs::read_dir(&cache).unwrap() {
        fs::remove_file(f.unwrap().path()).unwrap();
    }
    let full = cache.join(format!("{hash}_l.{:?}.tmp", std::thread::current().id()));
    std::os::unix::fs::symlink("/dev/full", &full).unwrap();
    assert!(go().is_err() && !cache.join(format!("{hash}_l.jpg")).exists());
}

/// 清單會用到的外部封面表壞掉：換新的，不能連音樂庫都打不開。
#[test]
fn damaged_external_covers_do_not_block_the_library() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let store = Store::open(&path).unwrap();
    store.set_art("a", Some("b")).unwrap();
    drop(store);
    let file = tmp.path().join("external.db");
    let (page, size): (i64, i64) = rusqlite::Connection::open(&file).unwrap()
        .query_row("SELECT rootpage,(SELECT page_size FROM pragma_page_size) FROM sqlite_master WHERE name='x_art'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let mut f = fs::OpenOptions::new().write(true).open(&file).unwrap();
    f.seek(SeekFrom::Start(((page - 1) * size) as u64)).unwrap();
    f.write_all(&vec![0xA5; size as usize]).unwrap();
    drop(f);
    drop(Store::open(&path).unwrap());
    let mut db = lib::connect(&path).unwrap();
    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES('/1.flac',1,1,'{}',1)", []).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    assert_eq!(lib::tracks(&db, "all", 10, 0).map(|t| t.len()), Ok(1));
    assert!(fs::read_dir(tmp.path()).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("external.db.bad")));
}

/// 升級備份沒做完：不能留下占磁碟的半份檔案，否則每次啟動多一份，最後連音樂庫都打不開。
#[cfg(unix)]
#[test]
fn failed_backup_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let db = lib::open(&tmp.path().join("library.db")).unwrap();
    db.execute("INSERT INTO kv VALUES('大',?)", ["x".repeat(3 << 20)]).unwrap();
    db.execute_batch("PRAGMA user_version=3").unwrap();
    drop(db);
    // 還沒寫回主檔的內容先寫回去，不然撞到上限的會是它而不是備份
    let flush = || lib::open(&tmp.path().join("library.db")).unwrap().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    flush();
    // 限制單一檔案的大小來模擬磁碟滿；mpv 用一個馬上結束的程式代替，做完備份就會自己停
    let run = |limit: &str| {
        let sh = format!("ulimit -c 0; {limit} exec \"$0\" serve --data \"$1\" --port 0 --null-audio --offline");
        std::process::Command::new("sh").arg("-c").arg(sh).arg(env!("CARGO_BIN_EXE_rondo-tool")).arg(tmp.path())
            .env("RONDO_MPV", "/usr/bin/false").stderr(std::process::Stdio::null()).status().unwrap();
        fs::read_dir(tmp.path().join("backups")).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(run("trap '' XFSZ; ulimit -f 2000;"), [""; 0]); // 寫不進去
    flush();
    assert!(!run("ulimit -f 2000;").is_empty()); // 做到一半被強制結束
    let mut left = run("");
    left.sort();
    assert!(left.len() == 2 && left[0].starts_with("external-3-") && left[1].starts_with("library-3-"), "{left:?}");
}

/// 掃描卡在讀不動的檔案時，結束程式不必等它。
#[cfg(unix)]
#[test]
fn quitting_does_not_wait_for_a_scan() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (tmp.path().join("d"), tmp.path().join("m"));
    let stuck = root.join("a.wav"); // 沒有人寫入的管道，開啟時會一直等
    fs::create_dir_all(&data).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&stuck).status().unwrap().success());
    lib::kv_set(&lib::open(&data.join("library.db")).unwrap(), "folders", &serde_json::json!([root])).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            let app = App::start(Config { data, mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
            let me = app.clone();
            let run = tokio::spawn(async move { me.run(l).await });
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(format!("POST /api/scan HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await.unwrap();
            let mut reply = String::new();
            s.read_to_string(&mut reply).await.unwrap();
            assert!(reply.contains("200 OK"), "{reply}");
            tokio::time::sleep(Duration::from_millis(300)).await;
            app.quit();
            run.await.unwrap().unwrap();
        });
        drop(rt);
        tx.send(()).unwrap();
    });
    let quit = rx.recv_timeout(Duration::from_secs(10));
    drop(fs::OpenOptions::new().read(true).write(true).open(&stuck)); // 放開卡住的執行緒
    quit.expect("還在等掃描");
}

/// 資料夾設定壞掉時不能當成「沒有資料夾」，把整個音樂庫清空。
#[tokio::test]
async fn unreadable_settings_do_not_empty_the_library() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let db = lib::open(&tmp.path().join("library.db")).unwrap();
    db.execute_batch("INSERT INTO files(path,mtime,size,tags,added) VALUES('/1.flac',1,1,'{}',1); INSERT INTO kv VALUES('folders','[')").unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = App::start(Config { data: tmp.path().into(), mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
    let me = app.clone();
    let run = tokio::spawn(async move { me.run(l).await });
    let post = async |path: &str, body: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).await.unwrap();
        assert!(reply.contains("200 OK"), "{reply}");
    };
    let files = || db.query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0)).unwrap();
    post("/api/scan", "{}").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(files(), 1);
    // 重新設定就恢復正常；清單真的是空的才清掉
    post("/api/folders", r#"{"folders": []}"#).await;
    for _ in 0..200 {
        if files() == 0 { break }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(files(), 0);
    app.quit();
    run.await.unwrap().unwrap();
}
