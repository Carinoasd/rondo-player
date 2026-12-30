//! 整軌加 CUE：分成歌、跟著檔案變動、不重複、紀錄不掉；音檔與 CUE 不變。
mod common;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{edit, export, ext, import, library as lib, playlist as pl};
use rondo_core::db::Db;
use rondo_core::ext::net::{Reply, Request, Web};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{atomic::AtomicBool, Arc};

struct Rig {
    tmp: tempfile::TempDir,
    root: PathBuf,
}

fn s(p: &Path) -> String {
    lib::normpath(p.to_str().unwrap())
}

/// 每首十秒的 CUE。
fn sheet(file: &str, songs: &[&str]) -> String {
    let mut t = format!("PERFORMER \"東山奈央\"\r\nTITLE \"歌集\"\r\nFILE \"{file}\" WAVE\r\n");
    for (i, x) in songs.iter().enumerate() {
        t += &format!("  TRACK {:02} AUDIO\r\n    TITLE \"{x}\"\r\n    INDEX 01 00:{:02}:00\r\n", i + 1, i * 10);
    }
    t
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("整軌 庫").tempdir().unwrap();
        let root = tmp.path().join("音樂");
        fs::create_dir(&root).unwrap();
        fs::create_dir(tmp.path().join("covers")).unwrap();
        Self { tmp, root }
    }

    fn db(&self) -> PathBuf {
        self.tmp.path().join("library.db")
    }

    fn open(&self) -> Connection {
        lib::connect(&self.db()).unwrap()
    }

    fn with(&self, o: &Options) -> lib::Summary {
        sync::scan(&self.db(), &self.tmp.path().join("covers"), &[s(&self.root)], o).unwrap()
    }

    fn scan(&self) -> lib::Summary {
        self.with(&Options::default())
    }

    fn refresh(&self, paths: &[&str]) -> lib::Summary {
        let paths: Vec<String> = paths.iter().map(|p| s(&self.root.join(p))).collect();
        sync::refresh(&self.db(), &self.tmp.path().join("covers"), &[s(&self.root)], &paths, &Options::default()).unwrap()
    }

    fn put(&self, p: &str, b: impl AsRef<[u8]>) {
        fs::create_dir_all(self.root.join(p).parent().unwrap()).unwrap();
        fs::write(self.root.join(p), b).unwrap();
    }

    fn image(&self, p: &str, sec: f64) {
        wav(&self.root.join(p), sec, 7, &[]);
    }

    /// 曲名、長度，照專輯裡的順序
    fn songs(&self) -> Vec<(String, f64)> {
        let db = self.open();
        let mut q = db.prepare("SELECT title,dur FROM tracks ORDER BY album_id,disc,no,id").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn titles(&self) -> Vec<String> {
        self.songs().into_iter().map(|x| x.0).collect()
    }

    fn id(&self, title: &str) -> i64 {
        self.open().query_row("SELECT id FROM tracks WHERE title=?", [title], |r| r.get(0)).unwrap()
    }

    fn liked(&self) -> Vec<i64> {
        lib::track_ids(&self.open(), "liked").unwrap()
    }
}

#[test]
fn an_image_becomes_songs() {
    let r = Rig::new();
    r.image("甲/CDImage.wav", 30.0);
    // 檔名對不上、Shift_JIS
    r.put("甲/歌集.cue", encoding_rs::SHIFT_JIS.encode(&sheet("別的名字.ape", &["表", "ソ", "三"])).0);
    let before: Vec<Vec<u8>> = ["甲/CDImage.wav", "甲/歌集.cue"].iter().map(|p| fs::read(r.root.join(p)).unwrap()).collect();
    r.scan();
    assert_eq!(r.songs(), [("表".to_string(), 10.0), ("ソ".into(), 10.0), ("三".into(), 10.0)]);
    let a = lib::albums(&r.open()).unwrap();
    assert_eq!((a.len(), &a[0]["title"], &a[0]["artist"]), (1, &json!("歌集"), &json!("東山奈央")));
    assert!(!r.scan().changed());

    // 每一首各自有最愛、播放紀錄、更正
    let id = r.id("ソ");
    lib::like(&r.open(), id, true).unwrap();
    lib::played(&r.open(), id, 1.0).unwrap();
    edit::set(&mut r.open(), "track", &[id], json!({"title": "改過"}).as_object().unwrap()).unwrap();
    r.scan();
    assert_eq!((r.titles(), r.liked()), (vec!["表".into(), "改過".into(), "三".into()], vec![id]));

    // 搬家、改檔名
    fs::rename(r.root.join("甲"), r.root.join("乙")).unwrap();
    assert_eq!(r.refresh(&["甲", "乙"]).moved, 3);
    fs::rename(r.root.join("乙/CDImage.wav"), r.root.join("乙/改名.wav")).unwrap();
    r.refresh(&["乙/CDImage.wav", "乙/改名.wav"]);
    assert_eq!((r.id("改過"), r.liked()), (id, vec![id]));

    // 改了 CUE：只有內容變，編號不變
    r.put("乙/歌集.cue", sheet("改名.wav", &["一", "二", "三"]));
    r.refresh(&["乙/歌集.cue"]);
    assert_eq!((r.titles(), r.id("改過")), (vec!["一".into(), "改過".into(), "三".into()], id));

    // 匯出的清單播得到那一段
    let out = r.tmp.path().join("匯出");
    fs::create_dir(&out).unwrap();
    let dir = export::export(r.tmp.path(), &out).unwrap();
    let text: String = fs::read_dir(dir).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "m3u8")).map(|f| fs::read_to_string(f.path()).unwrap()).collect();
    assert!(text.contains(&format!("#EXTVLCOPT:start-time=10.000\n#EXTVLCOPT:stop-time=20.000\n{}\n", s(&r.root.join("乙/改名.wav")))), "{text}");

    // 拿掉 CUE 變回一整首，再放回來紀錄還在
    let cue = fs::read(r.root.join("乙/歌集.cue")).unwrap();
    fs::remove_file(r.root.join("乙/歌集.cue")).unwrap();
    let got = r.refresh(&["乙/歌集.cue"]);
    assert_eq!((r.songs().len(), got.held), (1, 0));
    r.put("乙/歌集.cue", &cue);
    r.refresh(&["乙/歌集.cue"]);
    assert_eq!((r.id("改過"), r.liked()), (id, vec![id]));
    assert_eq!(fs::read(r.root.join("乙/改名.wav")).unwrap(), before[0]);
}

#[test]
fn whole_and_split_do_not_appear_twice() {
    let r = Rig::new();
    r.image("甲/全.wav", 30.0);
    for i in 1..=3 {
        wav(&r.root.join(format!("甲/{i:02} 曲{i}.wav")), 10.0, i, &[("title", &format!("曲{i}")), ("album", "歌集")]);
    }
    r.scan();
    assert_eq!(r.songs().len(), 4);
    let id = r.id("曲2");
    r.put("甲/全.cue", sheet("全.wav", &["一", "二", "三"]));
    // 分好的檔案留著，整軌不列出來
    assert_eq!(r.refresh(&["甲/全.cue"]).held, 0);
    assert_eq!((r.titles(), r.id("曲2")), (vec!["曲1".into(), "曲2".into(), "曲3".into()], id));
    assert!(!r.scan().changed());
    // 分好的不見了：改用整軌的
    for i in 1..=3 {
        fs::remove_file(r.root.join(format!("甲/{i:02} 曲{i}.wav"))).unwrap();
    }
    r.refresh(&["甲/01 曲1.wav", "甲/02 曲2.wav", "甲/03 曲3.wav"]);
    assert_eq!(r.titles(), ["一", "二", "三"]);
}

#[test]
fn one_sheet_for_several_files() {
    let r = Rig::new();
    r.image("甲/A面.wav", 20.0);
    r.image("甲/B面.wav", 20.0);
    let b = sheet("B面.wav", &["三", "四"]).replace("TRACK 01", "TRACK 03").replace("TRACK 02", "TRACK 04");
    r.put("甲/全.cue", sheet("A面.wav", &["一", "二"]) + &b[b.find("FILE").unwrap()..]);
    // 每首一個檔案的 CUE 不必做什麼
    for i in 1..=2 {
        wav(&r.root.join(format!("乙/{i}.wav")), 5.0, i, &[("title", &format!("單{i}")), ("album", "乙")]);
    }
    r.put("乙/a.cue", "FILE \"1.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"x\"\nINDEX 01 00:00:00\nFILE \"2.wav\" WAVE\nTRACK 02 AUDIO\nTITLE \"y\"\nINDEX 01 00:00:00\n");
    r.scan();
    let mut t = r.titles();
    t.sort();
    assert_eq!(t, ["一", "三", "二", "單1", "單2", "四"]);
}

#[test]
fn damaged_sheets_leave_the_file_alone() {
    let r = Rig::new();
    let far = sheet("a.wav", &["一", "二"]).replace("00:10:00", "50:00:00");
    let bad: [(&str, Vec<u8>); 6] = [("空", vec![]), ("亂", (0..=255).cycle().take(5000).collect()), ("遠", far.into()), ("大", vec![b'x'; 2 << 20]),
        ("外", sheet("..\\..\\外面.wav", &["一"]).into()), ("反", sheet("a.wav", &["一", "二"]).replace("00:00:00", "00:15:00").into())];
    for (n, b) in &bad {
        r.image(&format!("{n}/a.wav"), 20.0);
        r.put(&format!("{n}/a.cue"), b);
    }
    r.scan();
    assert_eq!(r.songs().iter().map(|x| x.1).collect::<Vec<_>>(), vec![20.0; bad.len()]);
}

#[test]
fn waits_for_files_still_being_written() {
    let r = Rig::new();
    r.image("甲/全.wav", 30.0);
    r.put("甲/全.cue", sheet("全.wav", &["一", "二", "三"]));
    let audio = s(&r.root.join("甲/全.wav"));
    r.with(&Options { skip: &|p| p == audio, ..Default::default() });
    assert!(r.songs().is_empty());
    r.scan();
    let id = r.id("二");
    // 重寫途中，原有的歌不能不見
    let cue = s(&r.root.join("甲/全.cue"));
    for wait in [&audio, &cue] {
        r.with(&Options { skip: &|p| p == wait, ..Default::default() });
        assert_eq!((r.songs().len(), r.id("二")), (3, id));
    }
    // 監看漏掉通知時也看得出 CUE 變了
    let look = || sync::differs(&r.db(), &s(&r.root), &AtomicBool::new(false)).unwrap();
    assert!(look().is_empty());
    r.put("甲/全.cue", sheet("全.wav", &["一", "貳", "三"]));
    let paths = look();
    assert!(!paths.is_empty() && paths.iter().all(|p| *p == audio), "{paths:?}");
    sync::refresh(&r.db(), &r.tmp.path().join("covers"), &[s(&r.root)], &paths, &Options::default()).unwrap();
    assert_eq!(r.id("貳"), id);
}

/// 整軌直接放在音樂資料夾的最上層，又被別的程式占用著：只是那一個還不能分，不是整個資料夾斷線，其他的照讀。
#[cfg(unix)]
#[test]
fn a_busy_image_at_the_top_does_not_stop_the_rest() {
    let r = Rig::new();
    // 看得到大小、打不開的檔案
    let _busy = std::os::unix::net::UnixListener::bind(r.root.join("全.wav")).unwrap();
    r.put("全.cue", sheet("全.wav", &["一", "二"]));
    r.image("乙/歌.wav", 3.0);
    r.scan();
    assert_eq!(r.titles(), ["歌"], "第一次掃描");
    r.image("丙/新歌.wav", 3.0);
    r.scan();
    assert_eq!(r.titles().len(), 2, "後來加的");
    r.image("丁/更新.wav", 3.0);
    r.refresh(&["全.cue", "丁/更新.wav"]);
    assert_eq!(r.titles().len(), 3, "監看到的");
}

#[test]
fn a_library_of_images_is_not_mistaken_for_a_lost_disk() {
    let r = Rig::new();
    for i in 0..120 {
        r.image(&format!("{i}/a.wav"), 4.0);
    }
    r.scan();
    for i in 0..120 {
        r.put(&format!("{i}/a.cue"), sheet("a.wav", &["一", "二"]).replace("00:10:00", "00:02:00"));
    }
    let got = r.scan();
    assert_eq!((got.held, r.songs().len()), (0, 240));
}

/// 舊版把 Mac 留下的 `._歌名` 也收成歌。升級後安靜地拿掉，不說「不見的檔案」；真的歌一次少很多時照舊先留著。
#[test]
fn files_left_by_a_mac_go_quietly() {
    let r = Rig::new();
    for i in 0..120 {
        r.image(&format!("{i}/a.wav"), 1.0);
        r.image(&format!("{i}/x{i}.wav"), 1.5);
    }
    assert_eq!(r.scan().total, 240);
    let sep = std::path::MAIN_SEPARATOR;
    for i in 0..120 {
        std::fs::rename(r.root.join(format!("{i}/x{i}.wav")), r.root.join(format!("{i}/._x{i}.wav"))).unwrap();
    }
    for t in ["files", "tracks"] {
        lib::open(&r.db()).unwrap().execute(&format!("UPDATE {t} SET path=replace(path,'{sep}x','{sep}._x')"), []).unwrap();
    }
    let got = r.scan();
    assert_eq!((got.held, got.removed, r.songs().len()), (0, 120, 120));
    for i in 0..110 {
        std::fs::remove_file(r.root.join(format!("{i}/a.wav"))).unwrap();
    }
    let got = r.scan();
    assert_eq!((got.held, r.songs().len()), (110, 120));
}

#[test]
fn sheets_inside_the_audio() {
    if !common::has_ffmpeg() {
        return;
    }
    let r = Rig::new();
    let make = |p: &str, text: &str| {
        fs::create_dir_all(r.root.join(p).parent().unwrap()).unwrap();
        let ok = Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=660", "-metadata", &format!("CUESHEET={text}"), "-metadata", "ALBUM=內嵌"])
            .arg(r.root.join(p)).status().unwrap().success();
        assert!(ok);
    };
    make("甲/全.flac", &sheet("x", &["一", "二", "三"]));
    make("乙/長.flac", "不是 CUE");
    r.scan();
    let mut t = r.titles();
    t.sort();
    assert_eq!(t, ["一", "三", "二", "長"]);
    let id = r.id("二");
    assert!(!r.scan().changed());
    fs::rename(r.root.join("甲"), r.root.join("丙")).unwrap();
    assert_eq!(r.refresh(&["甲", "丙"]).moved, 3);
    assert_eq!(r.id("二"), id);
    let v: Value = r.open().query_row("SELECT json_extract(tags,'$.cue') FROM files WHERE id=?", [id], |r| r.get::<_, String>(0)).map(|t| serde_json::from_str(&t).unwrap()).unwrap();
    assert_eq!(v, json!([750, 1500]));
}

/// 後來加的格式也看得到內嵌的 CUE。檔頭是真的格式，只寫長度，沒有放聲音；CUE 在檔尾的 APE 標籤裡。
#[test]
fn sheets_inside_newer_kinds() {
    let r = Rig::new();
    const N: u32 = 660 * 8000;
    let tak = {
        // 壓縮方法、每格長度、取樣數、取樣率、位元數、聲道，由低位元往高位元排
        let x = 2u128 | 1 << 10 | u128::from(N) << 14 | (8000 - 6000) << 52 | (16 - 8) << 70;
        [&b"tBaK\x01\x0d\0\0"[..], &x.to_le_bytes()[..10], &[0; 3], &[0; 4]].concat()
    };
    let tta = [&b"TTA1"[..], &[1, 0, 1, 0, 16, 0], &8000u32.to_le_bytes(), &N.to_le_bytes(), &[0; 4]].concat();
    // 32 kHz，一格 1,152 個取樣
    let mpc = [&b"MP+\x07"[..], &(660 * 32000 / 1152u32).to_le_bytes(), &[0, 0, 3, 0], &[0; 16]].concat();
    // 8 kHz 單聲道，一格 1,024 個取樣、16 個位元組
    let aac = [&[0xff, 0xf1, 0x6c, 0x40, 0x02, 0x1f, 0xfc][..], &[0; 9]].concat().repeat(660 * 8000 / 1024);
    let sheet = sheet("x", &["一", "二", "三"]);
    let item = |k: &str, v: &str| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v.as_bytes()].concat();
    let items = [item("Album", "內嵌"), item("Cuesheet", &sheet)].concat();
    let tag = [&items[..], b"APETAGEX", &2000u32.to_le_bytes(), &(items.len() as u32 + 32).to_le_bytes(), &2u32.to_le_bytes(), &[0; 12]].concat();
    for (ext, head) in [("tak", tak), ("tta", tta), ("mpc", mpc), ("aac", aac)] {
        r.put(&format!("{ext}/全.{ext}"), [&head[..], &[0; 4000], &tag].concat());
    }
    r.scan();
    let db = r.open();
    let mut q = db.prepare("SELECT path,title,dur FROM tracks ORDER BY path").unwrap();
    let all: Vec<(String, String, f64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(all.len(), 12, "{all:?}");
    for ext in ["tak", "tta", "mpc", "aac"] {
        let mine: Vec<_> = all.iter().filter(|x| x.0.contains(&format!("全.{ext}|"))).map(|x| (x.1.as_str(), x.2.round())).collect();
        assert_eq!(mine, [("一", 10.0), ("二", 10.0), ("三", 640.0)], "{ext}");
    }
    drop(q);
    assert!(!r.scan().changed());
}

/// 標籤有一項寫壞的 APE、WavPack：旁邊的、內嵌的 CUE 都照樣分成歌。
#[test]
fn one_bad_item_does_not_stop_the_sheet() {
    let r = Rig::new();
    let cut = &"壞掉的註解".as_bytes()[..14];
    for ext in ["wv", "ape"] {
        r.put(&format!("旁邊 {ext}/全.{ext}"), common::lossless(ext, 30, &[("Album", "歌集".as_bytes()), ("Comment", cut)]));
        r.put(&format!("旁邊 {ext}/全.cue"), sheet(&format!("全.{ext}"), &["一", "二", "三"]));
        r.put(&format!("內嵌 {ext}/長.{ext}"), common::lossless(ext, 660, &[("Comment", cut), ("Cuesheet", sheet("x", &["四", "五", "六"]).as_bytes())]));
    }
    r.scan();
    let mut all: Vec<String> = r.songs().into_iter().map(|x| format!("{}{}", x.0, x.1)).collect();
    all.sort();
    assert_eq!(all, ["一10", "一10", "三10", "三10", "二10", "二10", "五10", "五10", "六640", "六640", "四10", "四10"]);
}

/// 兩片的資料夾名稱對調、往後移：各片的歌與紀錄都跟著走。
#[test]
fn discs_can_trade_places() {
    let r = Rig::new();
    let (a, b) = (["甲一", "甲二", "甲三"], ["乙一", "乙二", "乙三", "乙四"]);
    r.image("CD1/CDImage.wav", 30.0);
    r.put("CD1/CDImage.cue", sheet("CDImage.wav", &a));
    r.image("CD2/CDImage.wav", 40.0);
    r.put("CD2/CDImage.cue", sheet("CDImage.wav", &b));
    r.scan();
    let id = r.id("乙四");
    lib::like(&r.open(), id, true).unwrap();
    let mv = |a: &str, b: &str| fs::rename(r.root.join(a), r.root.join(b)).unwrap();
    let of = |d: &str| -> Vec<String> {
        let db = r.open();
        let mut q = db.prepare("SELECT title FROM tracks WHERE path LIKE ? ORDER BY no").unwrap();
        q.query_map([format!("%{d}%")], |x| x.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let swap = || { mv("CD1", "x"); mv("CD2", "CD1"); mv("x", "CD2"); };
    swap();
    r.scan();
    assert_eq!((of("CD1"), of("CD2"), r.liked()), (b.map(String::from).to_vec(), a.map(String::from).to_vec(), vec![id]));
    swap();
    r.refresh(&["CD1", "CD2"]);
    assert_eq!((of("CD1"), of("CD2"), r.id("乙四")), (a.map(String::from).to_vec(), b.map(String::from).to_vec(), id));
    mv("CD2", "CD3");
    mv("CD1", "CD2");
    r.refresh(&["CD1", "CD2", "CD3"]);
    assert_eq!((of("CD1").len(), of("CD2"), of("CD3"), r.liked()), (0, a.map(String::from).to_vec(), b.map(String::from).to_vec(), vec![id]));
}

/// 旁邊剛好有長度相近、但不是同一批的歌：整軌不能不見。
#[test]
fn similar_lengths_do_not_hide_an_image() {
    let r = Rig::new();
    r.image("甲/全.wav", 20.0);
    r.put("甲/全.cue", sheet("全.wav", &["新歌", "另一首"]));
    for i in 1..=5 {
        wav(&r.root.join(format!("甲/{i:02} 別的{i}.wav")), 8.0 + i as f64, i, &[("title", &format!("別的{i}")), ("album", "雜")]);
    }
    r.scan();
    let t = r.titles();
    assert!(t.len() == 7 && t.contains(&"新歌".into()) && t.contains(&"另一首".into()), "{t:?}");
}

#[test]
fn odd_rows_from_a_backup_do_not_stop_scans() {
    let r = Rig::new();
    r.image("甲/全.wav", 20.0);
    r.put("甲/全.cue", sheet("全.wav", &["一", "二"]));
    r.scan();
    let id = r.id("二");
    for sql in ["INSERT OR REPLACE INTO lb_cue VALUES('x',NULL,'{}')", "INSERT OR REPLACE INTO lb_cue VALUES('y','1',NULL)", "INSERT OR REPLACE INTO lb_cue VALUES(x'00','1',x'01')",
                "UPDATE lb_cue SET val=NULL", "UPDATE lb_cue SET val='不是 JSON'", "UPDATE lb_cue SET val='{\"全.wav\":[[150,{\"title\":\"假\",\"dur\":1}]]}'"] {
        r.open().execute_batch(sql).unwrap();
        r.scan();
        assert_eq!((r.titles(), r.id("二")), (vec!["一".into(), "二".into()], id), "{sql}");
    }
}

/// 音檔或 CUE 壞掉、只剩一截：原有的歌與最愛先留著，修好後照常更新。
#[test]
fn damage_does_not_remove_songs() {
    let r = Rig::new();
    r.image("甲/全.wav", 30.0);
    r.put("甲/全.cue", sheet("全.wav", &["一", "二", "三"]));
    r.image("甲/別的.wav", 5.0);
    r.scan();
    let id = r.id("二");
    lib::like(&r.open(), id, true).unwrap();
    for f in ["甲/全.wav", "甲/全.cue"] {
        let good = fs::read(r.root.join(f)).unwrap();
        r.put(f, "");
        for _ in 0..2 {
            assert_eq!(r.refresh(&[f]).removed, 0);
            r.scan();
            assert_eq!((r.songs().len(), r.id("二"), r.liked()), (4, id, vec![id]), "{f}");
        }
        r.put(f, &good);
        r.refresh(&[f]);
        assert_eq!((r.songs().len(), r.liked()), (4, vec![id]));
    }
    r.put("甲/全.cue", sheet("全.wav", &["一", "貳", "三"]));
    r.refresh(&["甲/全.cue"]);
    assert_eq!(r.id("貳"), id);
}

/// 內嵌的只記那一個檔案：同資料夾的其他檔案有變動時，不必重讀。
#[cfg(unix)]
#[test]
fn one_long_file_does_not_make_the_folder_slow() {
    if !common::has_ffmpeg() {
        return;
    }
    let r = Rig::new();
    let make = |p: &str, sec: u32, text: &str| {
        fs::create_dir_all(r.root.join(p).parent().unwrap()).unwrap();
        let ok = Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("anullsrc=r=8000:cl=mono:d={sec}"), "-metadata", &format!("CUESHEET={text}"), "-metadata", "ALBUM=雜"])
            .arg(r.root.join(p)).status().unwrap().success();
        assert!(ok);
    };
    make("雜/全.flac", 660, &sheet("x", &["一", "二", "三"]));
    make("雜/長.flac", 700, "不是 CUE");
    (0..5).for_each(|i| make(&format!("雜/短{i}.flac"), 2, "也不是"));
    r.scan();
    assert_eq!(r.songs().len(), 9);
    // 讀過就會更新存取時間；設成很早，看有沒有再被讀
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    let all: Vec<PathBuf> = fs::read_dir(r.root.join("雜")).unwrap().map(|e| e.unwrap().path()).collect();
    for f in &all {
        fs::File::open(f).unwrap().set_times(fs::FileTimes::new().set_accessed(old)).unwrap();
    }
    make("雜/新.flac", 2, "");
    r.refresh(&["雜/新.flac"]);
    r.scan();
    assert_eq!(r.songs().len(), 10);
    for f in &all {
        assert_eq!(fs::metadata(f).unwrap().accessed().unwrap(), old, "{f:?}");
    }
    // 換了內嵌的內容，紀錄跟著走
    let id = r.id("二");
    make("雜/全.flac", 660, &sheet("x", &["一", "貳", "三"]));
    r.refresh(&["雜/全.flac"]);
    assert_eq!((r.songs().len(), r.id("貳")), (10, id));
    // 還在寫別的檔案時，這個資料夾其他的照常進來
    make("雜/新二.flac", 2, "");
    let busy = s(&r.root.join("雜/新.flac"));
    r.with(&Options { skip: &|p| p == busy, ..Default::default() });
    assert_eq!(r.songs().len(), 11);
}

struct Offline;

impl Web for Offline {
    fn send(&self, _: &Request) -> Result<Reply, String> {
        Err("離線".into())
    }
}

/// 匯出要帶走 0.6.0 新的資料；自己匯出的清單，匯入時要認得回整軌裡的每一首。
#[test]
fn an_exported_image_comes_back() {
    let r = Rig::new();
    r.image("甲/全.wav", 30.0);
    // 整張的歌詞放在旁邊
    r.put("甲/全.lrc", "[00:01.00]整張的\n");
    r.put("甲/全.cue", sheet("全.wav", &["一", "二", "三"]));
    r.scan();
    let db = lib::connect(&r.db()).unwrap();
    let (a, b, c) = (r.id("一"), r.id("二"), r.id("三"));
    let list = pl::create(&db, "清單", None, None).unwrap();
    pl::add(&db, list, &[c, a, b].map(pl::Add::Track), pl::Dup::All).unwrap();
    lib::rate(&db, b, -1).unwrap();
    lib::rate(&db, c, 1).unwrap();
    let x = ext::Ext::open(&r.db(), &r.tmp.path().join("ext"), Arc::new(Db::open(r.db()).unwrap()), Arc::new(Offline), 0.0, false).unwrap();
    x.set_shift(b, 1.5).unwrap();
    assert_eq!(x.lyrics_view(b).unwrap().unwrap()["shift"], 1.5, "整軌的歌詞不是這一首的");
    x.stop();

    let out = r.tmp.path().join("匯出");
    fs::create_dir(&out).unwrap();
    let dir = export::export(r.tmp.path(), &out).unwrap();
    let v: Value = serde_json::from_slice(&fs::read(dir.join("rondo.json")).unwrap()).unwrap();
    let rows = |k: &str| v[k].as_array().unwrap().iter().map(|x| (x["title"].as_str().unwrap().to_string(), x["start"].as_f64().unwrap(), x["value"].clone())).collect::<Vec<_>>();
    assert_eq!(rows("ratings"), [("二".to_string(), 10.0, json!("less")), ("三".into(), 20.0, json!("more"))]);
    assert_eq!(rows("lyrics_offsets"), [("二".to_string(), 10.0, json!(1.5))]);

    let books = import::Books::load(&db).unwrap();
    let text = fs::read(dir.join("清單.m3u8")).unwrap();
    let got: Vec<i64> = import::read("清單.m3u8", &text, &books).unwrap().rows.iter().map(|x| match books.find(x) { import::Hit::Sure(i) => i, import::Hit::Maybe(v) => -v[0], import::Hit::None => 0 }).collect();
    assert_eq!(got, [c, a, b]);
    // 別的程式只寫整個檔案時，不能猜成其中一首
    let whole = import::read("a.m3u8", format!("#EXTM3U\n{}\n", s(&r.root.join("甲/全.wav"))).as_bytes(), &books).unwrap();
    assert!(!matches!(books.find(&whole.rows[0]), import::Hit::Sure(_)));
    assert_eq!(pl::m3u(&db, list).unwrap().unwrap().1.matches("stop-time").count(), 2);
}

/// CUE 拿掉的期間，專輯的更正跟著整張檔案；放回 CUE 的同時資料夾也搬了家，更正要接得上。
#[test]
fn a_returning_sheet_in_a_moved_folder_keeps_the_album() {
    for twice in [false, true] {
        let r = Rig::new();
        wav(&r.root.join("甲/全.wav"), 30.0, 7, &[("title", "整張"), ("album", "歌集")]);
        r.image("乙/別的.wav", 12.0);
        let cue = sheet("全.wav", &["一", "二", "三"]);
        let title = || r.open().query_row("SELECT a.title FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.title IN ('一','整張')", [], |r| r.get::<_, String>(0)).unwrap();
        r.put("甲/全.cue", &cue);
        r.scan();
        let album: i64 = r.open().query_row("SELECT album_id FROM tracks WHERE title='一'", [], |r| r.get(0)).unwrap();
        edit::set(&mut r.open(), "album", &[album], json!({"title": "更正的專輯"}).as_object().unwrap()).unwrap();
        fs::remove_file(r.root.join("甲/全.cue")).unwrap();
        r.scan();
        assert_eq!(title(), "更正的專輯");
        let mut at = "甲";
        if twice {
            fs::rename(r.root.join(at), r.root.join("中途")).unwrap();
            at = "中途";
            r.scan();
            assert_eq!(title(), "更正的專輯");
        }
        fs::rename(r.root.join(at), r.root.join("丙")).unwrap();
        r.put("丙/全.cue", &cue);
        r.scan();
        assert_eq!(title(), "更正的專輯", "搬兩次：{twice}");
    }
}
