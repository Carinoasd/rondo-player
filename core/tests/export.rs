//! 匯出：內容、格式、檔名、失敗時不留半成品。資料全部是自製的，不需要音檔。
use rondo_core::export::{self, Exported, List, Part, PARTS};
use rondo_core::{edit, editions, library as lib};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// 2026-12-23T01:02:03Z
const AT: f64 = 1_797_987_723.0;

struct Home {
    tmp: TempDir,
    data: PathBuf,
    out: PathBuf,
}

/// 四首歌、三張專輯：`甲/01`、`甲/02`、`乙/01`、`乙 限定/01`。
fn home() -> Home {
    let tmp = tempfile::tempdir().unwrap();
    let (data, out) = (tmp.path().join("資料"), tmp.path().join("匯出 先"));
    fs::create_dir(&data).unwrap();
    fs::create_dir(&out).unwrap();
    let h = Home { tmp, data, out };
    let mut db = h.db();
    for (path, title, artist, album, no) in [("甲/01", "夜の歌", "手嶌葵", "甲", 1), ("甲/02", "二\r\n#EXTINF:9,假的\n/etc/passwd", "手嶌葵", "甲", 2), ("乙/01", "三", "別人", "乙", 1), ("乙 限定/01", "三", "別人", "乙 限定盤", 1)] {
        let t = json!({"ok": true, "title": title, "artist": [artist], "album": album, "track": no, "disc": 1, "dur": 200.6, "year": 2001, "genre": ["Pop"]});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", params![h.song(path), t.to_string()]).unwrap();
    }
    lib::kv_set(&db, "remote", &json!({"on": true, "phones": [{"id": 1, "name": "秘密手機", "hash": "SECRET-TOKEN"}]})).unwrap();
    lib::kv_set(&db, "folders", &json!([lib::normpath(h.tmp.path().join("音樂 庫").to_str().unwrap())])).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    for (i, p) in ["甲/01", "甲/02", "拔掉的 碟/舊歌"].iter().enumerate() {
        db.execute("INSERT INTO likes VALUES(?,?)", params![h.song(p), AT - i as f64]).unwrap();
    }
    for (i, p) in ["甲/01", "拔掉的 碟/舊歌", "甲/01"].iter().enumerate() {
        db.execute("INSERT INTO plays VALUES(?,?)", params![h.song(p), AT + i as f64]).unwrap();
    }
    h
}

impl Home {
    fn db(&self) -> Connection {
        lib::open(&self.data.join("library.db")).unwrap()
    }

    fn song(&self, p: &str) -> String {
        lib::normpath(self.tmp.path().join("音樂 庫").join(format!("{p}.flac")).to_str().unwrap())
    }

    fn export(&self) -> PathBuf {
        export::export(&self.data, &self.out).unwrap()
    }
}

fn read(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("rondo.json")).unwrap()).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

fn id(db: &Connection, sql: &str, arg: &str) -> i64 {
    db.query_row(sql, [arg], |r| r.get(0)).unwrap()
}

#[test]
fn favourites_and_plays() {
    let h = home();
    let dir = h.export();
    assert_eq!(dir.parent().unwrap(), h.out);
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert!(name.len() == 21 && name.starts_with("Rondo-") && name.as_bytes()[14] == b'-', "{name}");
    assert_eq!((names(&h.out), names(&dir)), (vec![name.to_string()], vec!["rondo.json".to_string(), "最愛.m3u8".into()]));

    let v = read(&dir);
    assert_eq!((&v["format"], &v["version"]), (&json!("rondo-export"), &json!(1)));
    let at = v["exported"].as_str().unwrap();
    assert!(at.len() == 20 && at.ends_with('Z') && at.as_bytes()[10] == b'T', "{at}");
    let song = json!({"path": h.song("甲/01"), "title": "夜の歌", "artist": "手嶌葵", "album": "甲", "track": 1, "disc": 1, "duration": 200.6, "at": "2026-12-23T01:02:03Z"});
    let gone = |at: &str| json!({"path": h.song("拔掉的 碟/舊歌"), "title": null, "artist": null, "album": null, "track": null, "disc": null, "duration": null, "at": at});
    let fav = &v["favorites"][0];
    assert_eq!((&fav["name"], &fav["file"], fav["songs"].as_array().unwrap().len()), (&json!("最愛"), &json!("最愛.m3u8"), 3));
    assert_eq!((&fav["songs"][0], &fav["songs"][2]), (&song, &gone("2026-12-23T01:02:01Z")));
    let plays = v["plays"].as_array().unwrap();
    assert_eq!((plays.len(), &plays[0], &plays[1]), (3, &song, &gone("2026-12-23T01:02:04Z")));
    assert_eq!((&v["edits"], &v["editions"]), (&json!([]), &json!([])));

    // 歌名裡的換行不會變成假的一行
    let m3u = fs::read_to_string(dir.join("最愛.m3u8")).unwrap();
    assert_eq!(m3u, format!("#EXTM3U\n#EXTINF:201,手嶌葵 - 夜の歌\n{}\n#EXTINF:201,手嶌葵 - 二  #EXTINF:9,假的 /etc/passwd\n{}\n#EXTINF:-1,舊歌\n{}\n", h.song("甲/01"), h.song("甲/02"), h.song("拔掉的 碟/舊歌")));

    // 再匯出一次不會蓋掉上一次的
    assert_ne!(h.export(), dir);
    assert_eq!(names(&h.out).len(), 2);
}

#[test]
fn settings_and_tokens_stay_home() {
    let h = home();
    let dir = h.export();
    for f in names(&dir) {
        let text = fs::read_to_string(dir.join(&f)).unwrap();
        assert!(!["SECRET-TOKEN", "秘密手機", "phones", "folders"].iter().any(|s| text.contains(s)), "{f}");
    }
}

#[test]
fn edits_covers_and_editions() {
    let h = home();
    let mut db = h.db();
    let track = id(&db, "SELECT id FROM tracks WHERE path=?", &h.song("甲/01"));
    let album = |db: &Connection, t: &str| id(db, "SELECT id FROM albums WHERE title=?", t);
    let (a, b, c) = (album(&db, "甲"), album(&db, "乙"), album(&db, "乙 限定盤"));
    let who = id(&db, "SELECT id FROM people WHERE name=?", "別人");
    let mut png = Vec::new();
    image::RgbImage::from_pixel(600, 600, image::Rgb([200, 20, 20])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let cache = h.tmp.path().join("covers");
    fs::create_dir(&cache).unwrap();
    let hash = edit::add_cover(&db, &cache, &png).unwrap();
    db.execute("INSERT INTO lb_cover VALUES('00ff00ff00ff00ff00ff',x'00',?)", [lib::now()]).unwrap(); // 沒有在用的
    let mut set = |kind: &str, id: i64, v: Value| drop(edit::set(&mut db, kind, &[id], v.as_object().unwrap()).unwrap());
    set("track", track, json!({"title": "改過的", "composer": [{"name": "丙"}]}));
    set("album", a, json!({"title": "新名稱", "year": 1999, "cover": hash}));
    set("person", who, json!({"name": "本名"}));
    set("person", who, json!({"apart": {"name": "同名的人", "albums": [b]}}));
    db.execute("INSERT INTO lb_edit VALUES('track',?,'title','\"不在了\"',?)", params![h.song("沒了"), AT]).unwrap();
    editions::change(&mut db, "merge", &[a, b]).unwrap();
    editions::change(&mut db, "main", &[b]).unwrap();
    editions::change(&mut db, "split", &[c]).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();

    let dir = h.export();
    let v = read(&dir);
    let find = |kind: &str, k: &str, x: &str| v["edits"].as_array().unwrap().iter().find(|e| e["kind"] == kind && e[k] == x).unwrap_or_else(|| panic!("{kind} {x}")).clone();
    let change = |e: &Value, f: &str| {
        let c = e["changes"].as_array().unwrap().iter().find(|c| c["field"].as_str().unwrap().starts_with(f)).unwrap_or_else(|| panic!("{f} {e}")).clone();
        assert!(c["at"].as_str().unwrap().ends_with('Z'));
        (c["value"].clone(), c["original"].clone())
    };
    let t = find("track", "path", &h.song("甲/01"));
    assert_eq!((&t["title"], &t["album"]), (&json!("改過的"), &json!("新名稱")));
    assert_eq!(change(&t, "title"), (json!("改過的"), json!("夜の歌")));
    assert_eq!(change(&t, "composer"), (json!([{"name": "丙"}]), json!([])));
    assert_eq!(change(&find("track", "path", &h.song("乙/01")), "who:"), (json!("同名的人"), json!("別人")));
    assert_eq!(change(&find("track", "path", &h.song("沒了")), "title"), (json!("不在了"), Value::Null));
    let x = find("album", "title", "新名稱");
    assert_eq!((change(&x, "title"), change(&x, "year")), ((json!("新名稱"), json!("甲")), (json!(1999), json!(2001))));
    assert_eq!(change(&find("person", "name", "本名"), "name"), (json!("本名"), json!("別人")));

    // 只有在用的封面，JSON 指得到檔案
    let file = change(&x, "cover").0;
    assert_eq!(names(&dir.join("covers")), [format!("{hash}.jpg")]);
    assert!(fs::read(dir.join(file.as_str().unwrap())).unwrap().starts_with(&[0xff, 0xd8]));

    let ed = |t: &str| v["editions"].as_array().unwrap().iter().find(|e| e["title"] == t).unwrap_or_else(|| panic!("{t} {}", v["editions"])).clone();
    let (a, b, c) = (ed("新名稱"), ed("乙"), ed("乙 限定盤"));
    assert_eq!((&a["choice"], &a["group"], &a["main_since"]), (&json!("merged"), &b["group"], &Value::Null));
    assert!(b["group"].is_string() && b["main_since"].is_string());
    assert_eq!((&c["choice"], &c["group"]), (&json!("separate"), &Value::Null));
}

/// 假的播放清單模組：自己的資料表，在這裡只登記一行。
fn lists(db: &Connection) -> Result<Exported, String> {
    let mut q = db.prepare("SELECT name,path FROM pl_fake ORDER BY rowid").map_err(|e| e.to_string())?;
    let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<Vec<(String, String)>>>().unwrap();
    Ok(Exported::Lists(rows.into_iter().map(|(name, path)| List {
        name, info: json!({"color": "紅"}), songs: vec![(path.clone(), json!({"note": "第一次", "path": "不能蓋掉"})), (path, Value::Null)],
    }).collect()))
}

/// 匯出途中有人播歌：寫得進去，但不在這次的內容裡。
fn busy(db: &Connection) -> Result<Exported, String> {
    lib::open(Path::new(db.path().unwrap()))?.execute("INSERT INTO plays VALUES('途中',1)", []).map_err(|e| e.to_string())?;
    assert!(db.execute("DELETE FROM likes", []).is_err(), "連線要是唯讀的");
    Ok(Exported::Json(json!({"rules": [1, 2]})))
}

fn broken(_: &Connection) -> Result<Exported, String> {
    Err("故意的".into())
}

#[test]
fn registered_parts_and_odd_names() {
    let h = home();
    h.db().execute_batch("CREATE TABLE pl_fake(name TEXT, path TEXT)").unwrap();
    for n in ["../../逃出去", "CON", "睡前. ", "Mix", "mix", "最愛", "a\n#EXTM3U"] {
        h.db().execute("INSERT INTO pl_fake VALUES(?,?)", [n, &h.song("甲/01")]).unwrap();
    }
    h.db().execute("INSERT INTO pl_fake VALUES('換行','/a\n/b.flac')", []).unwrap();
    let parts = [Part { name: "favorites", read: PARTS[0].read }, Part { name: "playlists", read: lists }, Part { name: "smart", read: busy }];
    let dir = export::export_with(&h.data, &h.out, &parts).unwrap();
    let v = read(&dir);
    assert_eq!(v["smart"], json!({"rules": [1, 2]}));
    let all = v["playlists"].as_array().unwrap();
    let files: Vec<&str> = all.iter().map(|l| l["file"].as_str().unwrap()).collect();
    assert_eq!(files, [".._.._逃出去.m3u8", "_CON.m3u8", "睡前.m3u8", "Mix.m3u8", "mix (2).m3u8", "最愛 (2).m3u8", "a_#EXTM3U.m3u8", "換行.m3u8"]);
    assert_eq!(names(&dir).len(), files.len() + 2);
    assert_eq!((&all[0]["name"], &all[0]["info"]), (&json!("../../逃出去"), &json!({"color": "紅"})));
    let s = &all[0]["songs"];
    assert_eq!((&s[0]["title"], &s[0]["note"], &s[0]["path"], s.as_array().unwrap().len()), (&json!("夜の歌"), &json!("第一次"), &json!(h.song("甲/01")), 2));
    assert_eq!(fs::read_to_string(dir.join("mix (2).m3u8")).unwrap().matches("#EXTINF:201,手嶌葵 - 夜の歌\n").count(), 2);
    // 路徑有換行的寫不進 M3U8，JSON 裡還在
    assert_eq!(fs::read_to_string(dir.join("換行.m3u8")).unwrap(), "#EXTM3U\n");
    assert_eq!(all[7]["songs"][0]["path"], "/a\n/b.flac");
    // 途中寫入的不在這次，但有存進去
    assert_eq!(v["plays"].as_array().unwrap().len(), 3);
    assert_eq!(id(&h.db(), "SELECT COUNT(*) FROM plays WHERE path=?", "途中"), 1);
}

#[test]
fn failures_leave_nothing_behind() {
    let h = home();
    fs::write(h.out.join("別人的.txt"), "x").unwrap();
    let parts = [Part { name: "favorites", read: PARTS[0].read }, Part { name: "bad", read: broken }];
    let e = export::export_with(&h.data, &h.out, &parts).unwrap_err();
    assert!(e.contains("bad") && e.contains("故意的"), "{e}");
    assert_eq!(names(&h.out), ["別人的.txt"]);

    let nothing = h.tmp.path().join("沒有這個");
    for dir in [Path::new("相對"), &nothing, &h.out.join("別人的.txt")] {
        assert!(export::export(&h.data, dir).is_err(), "{dir:?}");
    }
    assert!(!nothing.exists());
    assert!(export::export(&nothing, &h.out).is_err(), "沒有資料庫");
    assert!(!nothing.exists());
    #[cfg(target_os = "linux")]
    assert!(export::export(&h.data, Path::new("/proc")).is_err(), "不可寫入");
    assert_eq!(names(&h.out), ["別人的.txt"]);
}

/// 播放紀錄很多時邊讀邊寫，也不會慢到不能用。
#[test]
fn many_plays() {
    let h = home();
    h.db().execute("INSERT INTO plays WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<30000) SELECT ?,i FROM n", [h.song("乙/01")]).unwrap();
    assert_eq!(read(&h.export())["plays"].as_array().unwrap().len(), 30_003);
}
