//! 真的在磁碟上改檔案。Windows 用系統通知，其他系統用定時列出；都不會略過。
use rondo_core::watch::{look, Pending, Signal, Watcher};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(60); // GitHub 的 Windows 機器很慢；正常時不會等到

struct Rig {
    _w: Watcher, // 放最前面、最先停止，才能刪掉暫存資料夾
    tmp: tempfile::TempDir,
    rx: Receiver<Signal>,
    q: Pending,
    log: Vec<Signal>,
}

fn text(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

impl Rig {
    fn new(prepare: impl Fn(&Path)) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("音樂");
        fs::create_dir(&root).unwrap();
        prepare(&root);
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let w = Watcher::start_with(vec![text(&root)], Duration::from_secs(1), move |s| { let _ = tx.lock().unwrap().send(s); });
        Self { _w: w, tmp, rx, q: Pending::new(), log: Vec::new() }
    }

    fn at(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.tmp.path().join("音樂"), |p, x| p.join(x))
    }

    /// 照音樂庫的用法收訊號、等寫完；回傳這段時間交出的一批，或時間到。
    fn batch(&mut self, time: Duration) -> Option<Vec<String>> {
        let end = Instant::now() + time;
        loop {
            let now = Instant::now();
            if self.q.next(now) == Some(Duration::ZERO) {
                let got = self.q.due(now, look);
                if !got.is_empty() {
                    return Some(got);
                }
            }
            if now >= end {
                return None;
            }
            let wait = self.q.next(now).unwrap_or(LONG).min(end - now);
            if let Ok(s) = self.rx.recv_timeout(wait) {
                match &s {
                    Signal::Paths(p) => self.q.note(p.clone(), Instant::now()),
                    Signal::Rescan(_) | Signal::Back(_) => {}
                    Signal::Away(r) => self.q.forget(r),
                }
                self.log.push(s);
            }
        }
    }

    /// 等到這些路徑都交出來；多出的（例如上層資料夾）不算錯。
    fn want(&mut self, rel: &[&str]) -> Vec<String> {
        let mut left: Vec<String> = rel.iter().map(|r| text(&self.at(r))).collect();
        let (mut all, end) = (Vec::new(), Instant::now() + LONG);
        while !left.is_empty() {
            let got = self.batch(end.saturating_duration_since(Instant::now())).unwrap_or_else(|| panic!("沒有等到 {left:?}\n{:?}", self.log));
            left.retain(|p| !got.contains(p));
            all.extend(got);
        }
        all
    }

    fn signal(&mut self, want: &Signal) {
        let end = Instant::now() + LONG;
        while !self.log.contains(want) {
            assert!(Instant::now() < end, "沒有等到 {want:?}：{:?}", self.log);
            self.batch(Duration::from_millis(200));
        }
    }
}

#[test]
fn new_album_with_nested_folders() {
    let mut r = Rig::new(|_| ());
    fs::create_dir_all(r.at("歌手 ~夏~/専輯 Vol.1/DISC 1")).unwrap();
    let files = ["歌手 ~夏~/専輯 Vol.1/DISC 1/01 恋🎵.flac", "歌手 ~夏~/専輯 Vol.1/DISC 1/02.mp3", "歌手 ~夏~/専輯 Vol.1/cover.jpg"];
    for f in files {
        fs::write(r.at(f), "x").unwrap();
    }
    fs::write(r.at("歌手 ~夏~/筆記.txt"), "x").unwrap();
    let got = r.want(&files);
    assert!(!got.iter().any(|p| p.ends_with(".txt")), "{got:?}");
    assert!(r.log.iter().all(|s| matches!(s, Signal::Paths(_))), "{:?}", r.log);
}

#[test]
fn half_written_file_waits() {
    let mut r = Rig::new(|_| ());
    let mut h = fs::File::create(r.at("a.flac")).unwrap();
    h.set_len(1 << 20).unwrap(); // 檔案總管會先佔好全部大小
    for _ in 0..8 {
        h.write_all(&[1; 1000]).unwrap();
        h.sync_all().unwrap();
        // Windows 看得出檔案還開著；其他系統靠內容一直在變
        assert_eq!(r.batch(Duration::from_millis(900)), None);
    }
    if cfg!(windows) {
        assert_eq!(r.batch(Duration::from_secs(5)), None);
    }
    h.write_all(b"end").unwrap();
    drop(h);
    r.want(&["a.flac"]);
}

#[test]
fn rename_and_delete() {
    let mut r = Rig::new(|d| {
        fs::create_dir(d.join("舊專輯")).unwrap();
        for f in ["舊專輯/1.flac", "舊名.flac", "刪.flac"] {
            fs::write(d.join(f), "x").unwrap();
        }
    });
    fs::rename(r.at("舊名.flac"), r.at("新名.flac")).unwrap();
    r.want(&["舊名.flac", "新名.flac"]);
    // 資料夾改名只有資料夾自己的通知，裡面的檔案要跟著交出來
    fs::rename(r.at("舊專輯"), r.at("新專輯.1")).unwrap();
    r.want(&["舊專輯", "新專輯.1", "新專輯.1/1.flac"]);
    fs::remove_file(r.at("刪.flac")).unwrap();
    r.want(&["刪.flac"]);
    fs::remove_dir_all(r.at("新專輯.1")).unwrap();
    r.want(&["新專輯.1"]);
}

#[test]
fn root_goes_away_and_comes_back() {
    let mut r = Rig::new(|d| fs::write(d.join("1.flac"), "x").unwrap());
    let (root, aside) = (r.at(""), r.tmp.path().join("別處"));
    let root = PathBuf::from(text(&root).trim_end_matches(std::path::MAIN_SEPARATOR));
    fs::rename(&root, &aside).unwrap();
    let name = text(&root);
    r.signal(&Signal::Away(name.clone()));
    fs::write(aside.join("2.flac"), "x").unwrap(); // 不在的時候變的，靠整個檢查
    fs::rename(&aside, &root).unwrap();
    r.signal(&Signal::Rescan(name.clone()));
    r.log.retain(|s| !matches!(s, Signal::Paths(_))); // 建檔的通知可能晚到
    assert_eq!(r.log, [Signal::Away(name.clone()), Signal::Back(name.clone()), Signal::Rescan(name)]);
    // 接回來後照常監看
    fs::write(r.at("3.flac"), "x").unwrap();
    r.want(&["3.flac"]);
}

#[test]
fn root_missing_at_start() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("還沒有");
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let w = Watcher::start(vec![text(&root)], move |s| { let _ = tx.lock().unwrap().send(s); });
    assert_eq!(rx.recv_timeout(LONG).unwrap(), Signal::Away(text(&root)));
    fs::create_dir(&root).unwrap();
    assert_eq!(rx.recv_timeout(LONG).unwrap(), Signal::Back(text(&root)));
    assert_eq!(rx.recv_timeout(LONG).unwrap(), Signal::Rescan(text(&root)));
    drop(w);
}

#[test]
fn flood_is_never_lost_silently() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let (tx, rx) = channel();
    let (tx, gate) = (Mutex::new(tx), Arc::new(Mutex::new(())));
    let held = gate.lock().unwrap();
    let g = gate.clone();
    let _w = Watcher::start(vec![text(&root)], move |s| {
        drop(g.lock().unwrap()); // 處理的人卡住了
        let _ = tx.lock().unwrap().send(s);
    });
    let mut left: std::collections::HashSet<String> = (0..5000).map(|i| text(&root.join(format!("很長的歌名{i:05}很長的歌名很長的歌名.flac")))).collect();
    for p in &left {
        fs::write(p, "x").unwrap();
    }
    drop(held);
    let mut rescan = false;
    while !left.is_empty() && !rescan {
        match rx.recv_timeout(LONG).unwrap_or_else(|_| panic!("漏了 {} 個", left.len())) {
            Signal::Paths(p) => p.iter().for_each(|p| { left.remove(p); }),
            Signal::Rescan(r) => { assert_eq!(r, text(&root)); rescan = true }
            s => panic!("{s:?}"),
        }
    }
    // 這麼多的變動一定超過 Windows 的緩衝區；確認真的測到溢位
    assert_eq!(rescan, cfg!(windows));
}

#[test]
fn idle_and_reading_are_silent_and_stop_is_prompt() {
    let r = Rig::new(|d| {
        fs::create_dir(d.join("a")).unwrap();
        fs::write(d.join("a/1.flac"), vec![1; 100_000]).unwrap();
    });
    // 建檔時的通知可能晚到；先等到安靜
    while r.rx.recv_timeout(Duration::from_secs(2)).is_ok() {}
    for _ in 0..3 {
        assert_eq!(fs::read(r.at("a/1.flac")).unwrap().len(), 100_000);
        assert_eq!(fs::read_dir(r.at("a")).unwrap().count(), 1);
        let got = r.rx.recv_timeout(Duration::from_millis(1200));
        assert!(got.is_err(), "{got:?}");
    }
    let t = Instant::now();
    drop(r);
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

/// 超過 260 字的路徑、結尾有斜線的根目錄。
#[test]
fn long_paths_and_trailing_separator() {
    let tmp = tempfile::tempdir().unwrap();
    // Mac 的路徑最長 1024 個位元組
    let root = (0..if cfg!(target_os = "macos") { 5 } else { 6 }).fold(tmp.path().to_path_buf(), |p, i| p.join(format!("{i}{}", "長".repeat(55))));
    assert!(text(&root).encode_utf16().count() > 260);
    fs::create_dir_all(&root).unwrap();
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let _w = Watcher::start(vec![format!("{}{}", text(&root), std::path::MAIN_SEPARATOR)], move |s| { let _ = tx.lock().unwrap().send(s); });
    let f = text(&root.join("1.flac"));
    fs::write(&f, "x").unwrap();
    match rx.recv_timeout(LONG).unwrap() {
        Signal::Paths(p) => assert_eq!(p, [f]),
        s => panic!("{s:?}"),
    }
}
