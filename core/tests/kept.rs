//! 檔案搬家、刪除、更正與還原之後，每首歌自己的資料都要跟對。
mod common;
use common::wav;
use rondo_core::rule::Rule;
use rondo_core::sync::{self, Options};
use rondo_core::{backup, edit, library as lib, playlist as pl};
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

struct Home { _tmp: tempfile::TempDir, data: PathBuf, root: PathBuf }

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        fs::create_dir(&root).unwrap();
        Self { _tmp: tmp, data, root }
    }
    fn song(&self, p: &str, title: &str, artist: &str, album: &str, sec: f64) {
        wav(&self.root.join(p), sec, title.len() as u8, &[("title", title), ("artist", artist), ("album", album), ("genre", "Pop")]);
    }
    fn db(&self) -> Connection { lib::connect(&self.data.join("library.db")).unwrap() }
    fn seen(&self, paths: Option<&[&str]>) -> lib::Summary {
        let (db, cache, roots) = (self.data.join("library.db"), self.data.join("covers"), [self.root.to_str().unwrap().to_string()]);
        let s = match paths {
            Some(p) => sync::refresh(&db, &cache, &roots, &p.iter().map(|p| common::at(&self.root, p).to_str().unwrap().into()).collect::<Vec<_>>(), &Options::default()).unwrap(),
            None => sync::scan(&db, &cache, &roots, &Options::default()).unwrap(),
        };
        pl::relink(&self.db()).unwrap();
        s
    }
    fn path(&self, p: &str) -> String { common::at(&self.root, p).to_str().unwrap().into() }
    fn id(&self, p: &str) -> i64 { self.one(&format!("SELECT id FROM files WHERE path='{}'", self.path(p))) }
    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T { self.db().query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}")) }
    fn title(&self, p: &str) -> String { self.one(&format!("SELECT title FROM tracks WHERE path='{}'", self.path(p))) }
    fn edit(&self, kind: &str, id: i64, set: serde_json::Value) {
        let mut db = self.db();
        let hit = edit::set(&mut db, kind, &[id], set.as_object().unwrap()).unwrap();
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &[self.root.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
        pl::relink(&self.db()).unwrap();
    }
}

/// 兩份一樣的檔案，各自更正過；刪掉一份，留下的那份要維持自己的更正。
#[test]
fn deleting_a_copy_keeps_the_other_ones_edit() {
    let h = Home::new();
    h.song("甲/01.wav", "一", "甲", "專輯", 1.0);
    h.song("乙/09.wav", "別的", "甲", "別的", 1.3);
    fs::create_dir_all(h.root.join("丙")).unwrap();
    fs::copy(h.root.join("甲/01.wav"), h.root.join("丙/01.wav")).unwrap();
    h.seen(None);
    h.edit("track", h.id("甲/01.wav"), json!({"title": "甲的更正"}));
    h.edit("track", h.id("丙/01.wav"), json!({"title": "丙的更正"}));
    fs::remove_file(h.root.join("甲/01.wav")).unwrap();
    h.seen(Some(&["甲/01.wav"]));
    let all: String = h.one("SELECT group_concat(key||'='||value,' ; ') FROM lb_edit");
    assert_eq!(h.title("丙/01.wav"), "丙的更正", "{all}");
}

/// 刪掉 01，之後把 02 改名成 01：02 不能拿到 01 的最愛與更正。
#[test]
fn a_song_moved_onto_a_deleted_one_does_not_inherit() {
    let h = Home::new();
    h.song("01.wav", "一", "甲", "專輯", 1.0);
    h.song("02.wav", "二二", "甲", "專輯", 1.4);
    h.song("03.wav", "三三三", "甲", "專輯", 1.8);
    h.seen(None);
    lib::like(&h.db(), h.id("01.wav"), true).unwrap();
    lib::played(&h.db(), h.id("01.wav"), 5.0).unwrap();
    h.edit("track", h.id("01.wav"), json!({"title": "一（更正）"}));
    let two = h.id("02.wav");
    fs::remove_file(h.root.join("01.wav")).unwrap();
    h.seen(Some(&["01.wav"]));
    fs::rename(h.root.join("02.wav"), h.root.join("01.wav")).unwrap();
    h.seen(Some(&["01.wav", "02.wav"]));
    assert_eq!(h.id("01.wav"), two, "要認得是搬家");
    let got = (h.title("01.wav"), h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), h.one::<i64>("SELECT COUNT(*) FROM plays l JOIN tracks t ON t.path=l.path"));
    assert_eq!(got, ("二二".into(), 0, 0));
}

/// 更正過曲風（歌與專輯）之後，智慧清單要用更正後的。
#[test]
fn smart_lists_use_corrected_genres() {
    let h = Home::new();
    h.song("a/01.wav", "一", "甲", "專輯", 1.0);
    h.song("b/02.wav", "二二", "甲", "別張", 1.4);
    h.seen(None);
    h.edit("track", h.id("a/01.wav"), json!({"genre": "Jazz"}));
    h.edit("album", h.one("SELECT id FROM albums WHERE title='別張'"), json!({"genre": "Jazz"}));
    let run = |g: &str| rondo_core::rule::run(&h.db(), &Rule::parse(&json!({"rules": [{"f": "genre", "op": "is", "v": g}]})).unwrap(), 1).unwrap().len();
    let shown = rondo_core::browse::facets(&h.db()).unwrap();
    assert!(shown.values().all(|v| v["genre"] == json!(["Jazz"])), "專輯清單顯示的：{shown:?}");
    assert_eq!((run("Jazz"), run("Pop")), (2, 0));
}

/// 專輯改名、整張搬走、分批搬走之後，專輯標籤要跟著。
#[test]
fn album_tags_follow() {
    let h = Home::new();
    for i in 1..=6 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
    h.song("z/1.wav", "zzzzz", "乙", "他", 1.0);
    h.seen(None);
    let db = h.db();
    let tag = pl::make_tag(&db, "標").unwrap();
    pl::set_tag(&db, tag, "album", &[h.one("SELECT id FROM albums WHERE title='專輯'")], true).unwrap();
    let n = || pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len();
    assert_eq!(n(), 6);
    for part in [1..=2, 3..=4, 5..=6] {
        let mut all = vec![];
        for i in part { fs::create_dir_all(h.root.join("b")).unwrap(); fs::rename(h.root.join(format!("a/{i}.wav")), h.root.join(format!("b/{i}.wav"))).unwrap(); all.extend([format!("a/{i}.wav"), format!("b/{i}.wav")]); }
        h.seen(Some(&all.iter().map(String::as_str).collect::<Vec<_>>()));
    }
    assert_eq!(n(), 6, "分批搬走");
    let ids: Vec<i64> = (1..=6).map(|i| h.id(&format!("b/{i}.wav"))).collect();
    let hit = edit::set(&mut h.db(), "track", &ids, json!({"album": "新名"}).as_object().unwrap()).unwrap();
    sync::redo(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
    pl::relink(&h.db()).unwrap();
    assert_eq!(n(), 6, "整張改專輯名稱");
}

/// 改了專輯名稱（每首的 album）再還原，專輯標籤與專輯更正要回來。
#[test]
fn reload_after_restore_keeps_tags() {
    let h = Home::new();
    for i in 1..=3 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
    h.seen(None);
    let db = h.db();
    let tag = pl::make_tag(&db, "標").unwrap();
    pl::set_tag(&db, tag, "album", &[h.one("SELECT id FROM albums")], true).unwrap();
    pl::set_tag(&db, tag, "person", &[h.one("SELECT id FROM people")], true).unwrap();
    drop(db);
    let file = backup::make(&h.data, h._tmp.path(), backup::Kind::Manual).unwrap();
    fs::rename(h.root.join("a"), h.root.join("b")).unwrap();
    h.seen(None);
    backup::prepare(&h.data, &file).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    h.seen(None);
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), 3);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM pl_tagged k JOIN albums a ON a.key=k.key AND a.n>0"), 1);
}

/// 清單裡有副本時刪掉原檔：清單與佇列記的編號。
#[test]
fn the_copy_in_use_keeps_its_id() {
    let h = Home::new();
    h.song("甲/01.wav", "一", "甲", "專輯", 1.0);
    h.song("乙/09.wav", "別的", "甲", "別的", 1.3);
    h.seen(None);
    fs::create_dir_all(h.root.join("丙")).unwrap();
    fs::copy(h.root.join("甲/01.wav"), h.root.join("丙/01.wav")).unwrap();
    h.seen(Some(&["丙/01.wav"]));
    let copy = h.id("丙/01.wav");
    let db = h.db();
    let list = pl::create(&db, "清單", None, None).unwrap();
    pl::add(&db, list, &[pl::Add::Track(copy)], pl::Dup::All).unwrap();
    fs::remove_file(h.root.join("甲/01.wav")).unwrap();
    let s = h.seen(Some(&["甲/01.wav"]));
    assert_eq!(pl::tracks(&h.db(), list).unwrap().unwrap().len(), 1);
    assert_eq!(s.ids.get(&copy).copied().unwrap_or(copy), h.id("丙/01.wav"), "佇列才知道換成哪個編號");
}

/// 有兩份一樣的，一份刪掉、一份換地方，同一次掃描才看到：不管紀錄在哪一份，都要接到留下的那份。
#[test]
fn the_last_copy_keeps_everything() {
    let mut bad = vec![];
    for (liked, edited) in [("a", "a"), ("z", "z"), ("a", "z"), ("z", "a")] {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for d in ["a", "z"] {
            for i in 1..=3 {
                if d == "a" { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0) } else { fs::create_dir_all(h.root.join("z")).unwrap(); fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("z/{i}.wav"))).unwrap(); }
            }
            h.seen(None);
        }
        let db = h.db();
        for i in 1..=3 {
            lib::like(&db, h.id(&format!("{liked}/{i}.wav")), true).unwrap();
            lib::played(&db, h.id(&format!("{liked}/{i}.wav")), i as f64).unwrap();
            lib::played(&db, h.id(&format!("{}/{i}.wav", if liked == "a" { "z" } else { "a" })), 9.0 + i as f64).unwrap();
            h.edit("track", h.id(&format!("{edited}/{i}.wav")), json!({"title": format!("改{i}")}));
        }
        let list = pl::create(&db, "清單", None, None).unwrap();
        pl::add(&db, list, &[pl::Add::Track(h.id("a/1.wav")), pl::Add::Track(h.id("z/2.wav"))], pl::Dup::All).unwrap();
        fs::remove_dir_all(h.root.join("a")).unwrap();
        fs::rename(h.root.join("z"), h.root.join("新的")).unwrap();
        h.seen(None);
        let n = |sql: &str| h.one::<i64>(sql);
        let got = (n("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), n("SELECT COUNT(*) FROM lb_edit e JOIN tracks t ON t.path=e.key AND e.kind='track'"), pl::tracks(&h.db(), list).unwrap().unwrap().len());
        // 兩份各自的播放次數都算
        let plays = n("SELECT COUNT(*) FROM plays p JOIN tracks t ON t.path=p.path");
        if got != (3, 3, 2) || plays != 6 {
            bad.push(format!("最愛在 {liked}、更正在 {edited}：{got:?} 播放 {plays}"));
        }
        assert_eq!(n("SELECT COUNT(*) FROM files"), 4);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 留下的那份改過專輯名稱，另一份聽過：專輯的更正要跟著，播放次數也要算進來。
#[test]
fn the_last_copy_keeps_its_album_edits() {
    for edited in ["a", "z"] {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for i in 1..=2 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
        h.seen(None);
        fs::create_dir(h.root.join("z")).unwrap();
        for i in 1..=2 { fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("z/{i}.wav"))).unwrap(); }
        h.seen(None);
        let other = if edited == "a" { "z" } else { "a" };
        lib::played(&h.db(), h.id(&format!("{other}/1.wav")), 5.0).unwrap();
        h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(&format!("{edited}/1.wav")))), json!({"title": "改好的", "year": 2001}));
        fs::remove_dir_all(h.root.join("a")).unwrap();
        fs::rename(h.root.join("z"), h.root.join("新的")).unwrap();
        h.seen(None);
        let got: (String, i64) = (h.one(&format!("SELECT a.title||a.year||a.n FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id={}", h.id("新的/1.wav"))), h.one("SELECT COUNT(*) FROM plays p JOIN tracks t ON t.path=p.path"));
        assert_eq!(got, ("改好的20012".into(), 1), "更正在 {edited}");
    }
}

/// 手動配對也算專輯的資料：只有一份有就要跟著，兩份都有資料時留原本接手的那份。
#[test]
fn the_last_copy_keeps_its_chosen_match() {
    for (matched, edited) in [("a", ""), ("z", ""), ("a", "z"), ("z", "z")] {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for i in 1..=2 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
        h.seen(None);
        fs::create_dir(h.root.join("z")).unwrap();
        for i in 1..=2 { fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("z/{i}.wav"))).unwrap(); }
        h.seen(None);
        let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
        h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','選的','user' FROM albums WHERE id=?", [album(&format!("{matched}/1.wav"))]).unwrap();
        if !edited.is_empty() { h.edit("album", album(&format!("{edited}/1.wav")), json!({"title": "改好的"})); }
        fs::remove_dir_all(h.root.join("a")).unwrap();
        fs::rename(h.root.join("z"), h.root.join("新的")).unwrap();
        h.seen(None);
        rondo_core::upkeep::rekey(&h.db()).unwrap();
        let got: String = h.one(&format!("SELECT a.title||a.n||COALESCE((SELECT ref FROM x_item WHERE kind='album' AND key=a.key),'') FROM albums a WHERE id={}", album("新的/1.wav")));
        assert_eq!(got, if matched == edited { "改好的2選的" } else { "專輯2選的" }, "配對在 {matched}，更正在 {edited}");
    }
}

/// 拿掉改過專輯的那份：留下的那份比較早加入、放回原本的位置、還有好幾份，或掃描中斷過，專輯的更正與手動配對都要跟過去。
/// 留下的那張自己有的時候不動。
#[test]
fn album_edits_go_to_whichever_copy_is_left() {
    let song = |h: &Home, d: &str| for i in 1..=2 {
        fs::create_dir_all(h.root.join(d)).unwrap();
        if d == "a" { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); } else { fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("{d}/{i}.wav"))).unwrap(); }
    };
    let made = |copies: &[&str], own: &str| {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for d in copies { song(&h, d); h.seen(None); }
        let id: i64 = h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(&format!("{own}/1.wav"))));
        h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','選的','user' FROM albums WHERE id=?", [id]).unwrap();
        h.edit("album", id, json!({"title": "改好的", "year": 2001}));
        lib::like(&h.db(), h.id(&format!("{own}/1.wav")), true).unwrap();
        h
    };
    let shown = |h: &Home, d: &str| {
        rondo_core::upkeep::rekey(&h.db()).unwrap();
        let of = |sql: &str| h.one::<String>(&format!("SELECT {sql} FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id={}", h.id(&format!("{d}/1.wav"))));
        (of("a.title||COALESCE(a.year,'')||a.n"), of("COALESCE((SELECT ref FROM x_item WHERE kind='album' AND key=a.key),'')"), h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"))
    };
    let all = ("改好的20012".to_string(), "選的".to_string(), 1);
    // 改過的是後來加入的那份
    let h = made(&["a", "z"], "z");
    fs::remove_dir_all(h.root.join("z")).unwrap();
    h.seen(None);
    assert_eq!(shown(&h, "a"), all, "留下比較早的");
    // 刪掉舊的，改過的搬到它的位置
    let h = made(&["a", "z"], "z");
    fs::remove_dir_all(h.root.join("a")).unwrap();
    fs::rename(h.root.join("z"), h.root.join("a")).unwrap();
    h.seen(None);
    assert_eq!(shown(&h, "a"), all, "搬到舊的位置");
    // 還有兩份：給後來加入的（先複製、後刪除時才是搬過去的那份）
    let h = made(&["a", "備份", "新的"], "a");
    fs::remove_dir_all(h.root.join("a")).unwrap();
    h.seen(None);
    assert_eq!(shown(&h, "新的"), all, "還有兩份");
    // 有一首在別的地方也有一份：整張要到同一個資料夾
    let h = made(&["a", "新的"], "a");
    fs::create_dir(h.root.join("精選")).unwrap();
    fs::copy(h.root.join("a/1.wav"), h.root.join("精選/1.wav")).unwrap();
    h.seen(None);
    fs::remove_dir_all(h.root.join("a")).unwrap();
    h.seen(None);
    assert_eq!((shown(&h, "新的"), shown(&h, "精選").0), (all.clone(), "專輯1".into()), "有一首也在精選");
    // 改過的是後來加入的那份、又換了資料夾名稱，精選裡也有其中一首：整張仍然要在一起
    for i in 1..=2 {
        let h = made(&["a", "z"], "z");
        fs::create_dir(h.root.join("精選")).unwrap();
        fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("精選/{i}.wav"))).unwrap();
        h.seen(None);
        fs::remove_dir_all(h.root.join("a")).unwrap();
        fs::rename(h.root.join("z"), h.root.join("新z")).unwrap();
        h.seen(None);
        assert_eq!(shown(&h, "新z"), all, "精選有第 {i} 首");
    }
    // 每片碟一個資料夾：各片要接到同一份，不能一片接一份
    let h = Home::new();
    let discs = ["Disc 1/1.wav", "Disc 1/2.wav", "Disc 2/1.wav"];
    for (i, p) in discs.iter().enumerate() { h.song(&format!("a/{p}"), &"曲".repeat(i + 1), "甲", "專輯", 1.0 + i as f64 / 5.0); }
    h.seen(None);
    for (d, all) in [("c", &discs[..]), ("z", &discs[1..])] {
        for p in all { fs::create_dir_all(h.root.join(d).join(p).parent().unwrap()).unwrap(); fs::copy(h.root.join("a").join(p), h.root.join(d).join(p)).unwrap(); }
        h.seen(None);
    }
    h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id("a/Disc 1/1.wav"))), json!({"title": "改好的"}));
    fs::remove_dir_all(h.root.join("a")).unwrap();
    fs::rename(h.root.join("z"), h.root.join("新z")).unwrap();
    h.seen(None);
    assert_eq!(discs.map(|p| h.one::<String>(&format!("SELECT a.title FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id={}", h.id(&format!("c/{p}"))))), ["改好的"; 3], "多碟");
    // 先複製、聽過新的那份一首，再刪舊的；一次刪完或分兩次
    for parts in [&["1.wav", "2.wav"][..], &["1.wav"], &["2.wav"]] {
        let h = made(&["a", "新的"], "a");
        h.db().execute("INSERT INTO plays VALUES(?,5)", [h.path("新的/1.wav")]).unwrap();
        for p in parts { fs::remove_file(h.root.join("a").join(p)).unwrap(); }
        h.seen(None);
        let _ = fs::remove_dir_all(h.root.join("a"));
        h.seen(None);
        assert_eq!(shown(&h, "新的"), all, "先刪 {parts:?}");
    }
    // 選過「設為主要版本」：同一組的每一張都有一列，沒選到的是空的，都不算自己的更正
    for main in ["a", "新的"] {
        let h = made(&["a", "新的"], "a");
        h.db().execute(&format!("INSERT INTO lb_edition(key,main) SELECT a.key,CASE WHEN t.id={} THEN 5 END FROM albums a JOIN tracks t ON t.album_id=a.id WHERE t.path LIKE '%1.wav' GROUP BY a.id", h.id(&format!("{main}/1.wav"))), []).unwrap();
        fs::remove_dir_all(h.root.join("a")).unwrap();
        h.seen(None);
        assert_eq!(shown(&h, "新的"), all, "主要版本選 {main}");
    }
    // 複製到一半掃描被中斷，之後才接著掃描
    let h = made(&["a", "z"], "z");
    fs::rename(h.root.join("a"), h.root.join("新a")).unwrap();
    fs::rename(h.root.join("z"), h.root.join("新z")).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let step = |stage: &'static str, done: usize, _: usize| if stage == "tags" && done > 0 { stop.store(true, std::sync::atomic::Ordering::SeqCst) };
    let _ = sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().to_string()], &Options { progress: &step, stop: &stop, ..Default::default() });
    h.seen(None);
    let got = [shown(&h, "新a"), shown(&h, "新z")];
    assert!(got.contains(&all), "掃描中斷過：{got:?}");
    // 留下的那張有自己的更正
    let h = made(&["a", "z"], "z");
    h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id("a/1.wav"))), json!({"title": "自己的"}));
    fs::remove_dir_all(h.root.join("z")).unwrap();
    h.seen(None);
    assert_eq!(shown(&h, "a").0, "自己的2");
}

/// 佇列記的是編號：好幾份依序刪到剩一份，每次都要說換成哪一首，不然歌會從佇列裡消失。
#[test]
fn the_queue_follows_to_the_last_copy() {
    for order in [["a", "b"], ["b", "a"], ["c", "b"], ["b", "c"], ["a", "c"], ["c", "a"]] {
        let h = Home::new();
        for i in 1..=3 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
        h.seen(None);
        for d in ["b", "c"] {
            fs::create_dir(h.root.join(d)).unwrap();
            for i in 1..=3 { fs::copy(h.root.join(format!("a/{i}.wav")), h.root.join(format!("{d}/{i}.wav"))).unwrap(); }
            h.seen(None);
        }
        let mut queue: Vec<(i64, String)> = ["a", "b", "c"].iter().flat_map(|d| (1..=3).map(move |i| format!("{d}/{i}.wav"))).map(|p| (h.id(&p), h.title(&p))).collect();
        for gone in order {
            fs::remove_dir_all(h.root.join(gone)).unwrap();
            let ids = h.seen(None).ids;
            queue.iter_mut().for_each(|x| x.0 = ids.get(&x.0).copied().unwrap_or(x.0));
            for (id, title) in &queue { assert_eq!(h.one::<String>(&format!("SELECT COALESCE((SELECT title FROM tracks WHERE id={id}),'不見了')")), *title, "{order:?} 刪 {gone}"); }
        }
    }
}

/// 分不出是哪一份時：內容與歌名都相同的，給哪一份都對，不能因為選不出來就丟掉；只是大小剛好相同的不算。
#[test]
fn any_equal_copy_will_do() {
    let setup = |titles: [&str; 3]| {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for (d, t) in ["a", "b", "c"].iter().zip(titles) {
            h.song(&format!("{d}/1.wav"), t, "甲", "專輯", 1.0);
            h.seen(None);
        }
        for (d, at) in [("a", 1.0), ("b", 2.0), ("c", 3.0)] {
            let id = h.id(&format!("{d}/1.wav"));
            if d != "c" { lib::like(&h.db(), id, true).unwrap(); }
            lib::played(&h.db(), id, at).unwrap();
            lib::rate(&h.db(), id, if d == "c" { 1 } else { -1 }).unwrap();
        }
        h
    };
    let seen = |h: &Home| ["likes", "plays"].map(|t| h.one::<i64>(&format!("SELECT COUNT(*) FROM {t} x JOIN tracks t ON t.path=x.path")));
    // 三份刪掉一份：接到最後加入的那份，另一份原本的還在
    let h = setup(["一", "一", "一"]);
    fs::remove_dir_all(h.root.join("a")).unwrap();
    h.seen(None);
    assert_eq!((seen(&h), h.one::<i64>(&format!("SELECT COUNT(*) FROM likes WHERE path='{}'", h.path("c/1.wav")))), ([2, 3], 1));
    // 再刪掉一份：多播、少播照後說的
    fs::remove_dir_all(h.root.join("b")).unwrap();
    h.seen(None);
    assert_eq!((seen(&h), lib::rated(&h.db()).unwrap()), ([1, 3], vec![(h.id("c/1.wav"), 1)]));
    // 兩份同時改名：各自接到一份
    let h = setup(["一", "一", "一"]);
    for d in ["a", "b"] { fs::rename(h.root.join(d), h.root.join(format!("新{d}"))).unwrap(); }
    h.seen(None);
    assert_eq!((seen(&h), h.one::<i64>("SELECT COUNT(*) FROM likes WHERE path LIKE '%新%'")), ([2, 3], 2));
    // 大小、長度、演出者、專輯都相同的另外兩首
    let h = setup(["一", "二", "三"]);
    fs::remove_dir_all(h.root.join("a")).unwrap();
    h.seen(None);
    assert_eq!(seen(&h), [1, 2]);
}

/// 刪掉以前記得的那份，同時把另一份放回來：兩筆紀錄都指到同一個位置，掃描不能一直失敗。
#[test]
fn a_returning_copy_does_not_stop_scans() {
    let h = Home::new();
    let at = std::time::SystemTime::now();
    for d in ["a", "b", "c"] {
        h.song(&format!("{d}/1.wav"), "一", "甲", "專輯", 1.0);
        fs::File::options().write(true).open(h.root.join(format!("{d}/1.wav"))).unwrap().set_modified(at).unwrap();
    }
    h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
    h.seen(None);
    for d in ["a", "b", "c"] { lib::like(&h.db(), h.id(&format!("{d}/1.wav")), true).unwrap(); }
    let away = h._tmp.path().join("外面");
    fs::rename(h.root.join("c"), &away).unwrap();
    h.seen(None);
    fs::rename(&away, h.root.join("c")).unwrap();
    fs::remove_dir_all(h.root.join("a")).unwrap();
    h.seen(None);
    h.song("新的/1.wav", "新", "丙", "新", 2.0);
    h.seen(None);
    assert_eq!((h.title("新的/1.wav"), h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path")), ("新".into(), 2));
}

/// 兩份都不見、分兩次回來，看資料夾就知道是哪一份的：各自拿回自己的，先回來的不能全部拿走。
#[test]
fn copies_that_come_back_one_by_one_keep_their_own() {
    for (place, touched) in [("", true), ("新/", false), ("新/", true)] {
        let h = Home::new();
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        h.song("a/1.wav", "一", "甲", "專輯", 1.0);
        h.seen(None);
        fs::create_dir(h.root.join("z")).unwrap();
        fs::copy(h.root.join("a/1.wav"), h.root.join("z/1.wav")).unwrap();
        h.seen(None);
        lib::played(&h.db(), h.id("a/1.wav"), 5.0).unwrap();
        lib::like(&h.db(), h.id("z/1.wav"), true).unwrap();
        h.edit("track", h.id("z/1.wav"), json!({"title": "改了"}));
        let (ids, away) = (["a", "z"].map(|d| h.id(&format!("{d}/1.wav"))), h._tmp.path().join("外面"));
        fs::create_dir(&away).unwrap();
        for d in ["a", "z"] { fs::rename(h.root.join(d), away.join(d)).unwrap(); }
        h.seen(None);
        for d in ["a", "z"] {
            let to = common::at(&h.root, &format!("{place}{d}"));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(away.join(d), &to).unwrap();
            // 重新複製的，時間不一樣
            if touched { fs::File::options().write(true).open(to.join("1.wav")).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap(); }
            h.seen(None);
        }
        let (a, z) = (format!("{place}a/1.wav"), format!("{place}z/1.wav"));
        let n = |t: &str, p: &str| h.one::<i64>(&format!("SELECT COUNT(*) FROM {t} WHERE path='{}'", h.path(p)));
        assert_eq!(([&a, &z].map(|p| h.id(p)), [&a, &z].map(|p| (n("plays", p), n("likes", p), h.title(p)))), (ids, [(1, 0, "一".into()), (0, 1, "改了".into())]), "{place} {touched}");
    }
}

/// 從舊版升級：資料都在，而且留一份舊的。
#[test]
fn upgrades_from_every_old_version() {
    for v in [0, 2, 3, 4] {
        let h = Home::new();
        for i in 1..=3 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
        h.seen(None);
        let path = h.data.join("library.db");
        {
            let db = lib::open(&path).unwrap();
            lib::like(&db, 1, true).unwrap();
            lib::played(&db, 2, 9.0).unwrap();
            let extra: Vec<String> = db.prepare("SELECT 'DROP '||type||' '||name FROM sqlite_master WHERE sql IS NOT NULL AND (name LIKE 'lb\\_%' ESCAPE '\\' OR name LIKE 'pl\\_%' ESCAPE '\\' OR name LIKE 'up\\_%' ESCAPE '\\') ORDER BY type").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
            for s in extra.iter().filter(|s| s.starts_with("DROP index")).chain(extra.iter().filter(|s| s.starts_with("DROP table"))) { db.execute_batch(s).unwrap(); }
            db.execute_batch(&format!("DELETE FROM kv WHERE k LIKE 'lb%' OR k LIKE 'pl%'; PRAGMA user_version={v}")).unwrap();
        }
        assert!(lib::upgrade(&path).unwrap().is_some());
        assert!(lib::upgrade(&path).unwrap().is_none());
        h.seen(None);
        assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), h.one::<i64>("SELECT COUNT(*) FROM plays"), h.one::<i64>("PRAGMA user_version")), (1, 1, lib::VERSION), "{v}");
        assert_eq!(h.id("a/1.wav") + h.id("a/2.wav") + h.id("a/3.wav"), 6);
        let file = backup::make(&h.data, h._tmp.path(), backup::Kind::Manual).unwrap();
        backup::prepare(&h.data, &file).unwrap();
        backup::apply(&h.data).unwrap().unwrap();
    }
}

/// 資料版本沒變、只換了程式版本的更新，一樣先留一份；同一版只留一次，新建立的不必。
#[test]
fn a_new_program_keeps_a_copy_first() {
    let h = Home::new();
    h.song("a/1.wav", "一", "甲", "專輯", 1.0);
    h.seen(None);
    let path = h.data.join("library.db");
    assert_eq!(lib::upgrade(&path).unwrap(), None, "剛建立的");
    for old in ["DELETE FROM kv WHERE k='lb_app'", "UPDATE kv SET v='\"0.0.1\"' WHERE k='lb_app'", "INSERT OR REPLACE INTO kv VALUES('names','2')"] {
        h.db().execute_batch(old).unwrap();
        let kept = lib::upgrade(&path).unwrap().expect("換了版本");
        assert_eq!(rusqlite::Connection::open(&kept).unwrap().query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(lib::upgrade(&path).unwrap(), None, "還沒更新完就關掉，不必再留一份：{old}");
        // 開啟之後會重建索引，記下現在的拆法
        lib::refresh(&mut h.db(), &[h.root.to_str().unwrap().into()]).unwrap();
        assert_eq!(lib::upgrade(&path).unwrap(), None);
        assert_eq!(h.one::<i64>("PRAGMA user_version"), lib::VERSION, "舊版還開得起來");
        std::thread::sleep(std::time::Duration::from_millis(1100)); // 檔名以秒計
    }
    assert_eq!(backup::upgrades(&h.data).len(), 3);
    // 外部資料備份不了（磁碟滿、被鎖住）：音樂庫那份照樣留下，下次再做就已經是改過的了
    let stuck = h.data.join("backups/external.tmp");
    fs::create_dir_all(stuck.join("裡面有東西")).unwrap();
    fs::write(h.data.join("external.db"), []).unwrap();
    h.db().execute_batch("DELETE FROM kv WHERE k='lb_app'").unwrap();
    assert!(lib::upgrade(&path).unwrap().is_some_and(|p| p.exists()));
    assert_eq!((lib::upgrade(&path).unwrap(), backup::upgrades(&h.data).len()), (None, 4));
    fs::remove_dir_all(stuck).unwrap();
    // 比自己新的不碰
    h.db().execute_batch(&format!("PRAGMA user_version={}; DELETE FROM kv WHERE k='lb_app'", lib::VERSION + 1)).unwrap();
    assert_eq!(lib::upgrade(&path).unwrap(), None);
}

/// 隨機搬移、改名、互換、消失、回來，同時按最愛、播放、更正、加清單與標籤：每首歌的東西都要跟著內容走。
/// 也會搬到別首歌以前的位置，或在同一次掃描裡蓋掉別首歌。
#[test]
fn everything_follows_the_song() {
    let seeds: Vec<u64> = std::env::var("SEED").ok().map(|s| vec![s.parse().unwrap()]).unwrap_or((0..std::env::var("SEEDS").ok().map_or(60, |n| n.parse().unwrap())).collect());
    let mut bad = vec![];
    for seed in seeds {
        if let Err(e) = std::panic::catch_unwind(|| fuzz(seed)) {
            bad.push(format!("{seed}：{}", e.downcast_ref::<String>().cloned().unwrap_or_default()));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[derive(Clone, Default, Debug)]
struct Fact { at: Option<String>, last: String, id: i64, liked: bool, plays: i64, title: String, listed: bool, tagged: bool }

fn fuzz(seed: u64) {
    let mut r = fastrand::Rng::with_seed(seed);
    let h = Home::new();
    let mut all: Vec<Fact> = Vec::new();
    for i in 0..14usize {
        let (title, p) = (format!("曲{}號", char::from(b'A' + i as u8)), format!("夾{}/{i}.wav", i % 3));
        h.song(&p, &title, ["甲", "乙"][i % 2], ["春", "夏", "秋"][i % 3], 1.0 + i as f64 / 10.0);
        all.push(Fact { at: Some(p.clone()), last: p, title, ..Default::default() });
    }
    h.seen(None);
    all.iter_mut().for_each(|f| f.id = h.id(f.at.as_ref().unwrap()));
    let db = h.db();
    let list = pl::create(&db, "清單", None, None).unwrap();
    let tag = pl::make_tag(&db, "標").unwrap();
    let store = h._tmp.path().join("外面");
    fs::create_dir(&store).unwrap();
    let mut fresh = 100;
    let mut log = vec![];
    for step in 0..25 {
        let mut touched: Vec<String> = vec![];
        for _ in 0..r.usize(1..4) {
            let i = r.usize(4..all.len());
            let mv = |a: &PathBuf, b: &PathBuf| { fs::create_dir_all(b.parent().unwrap()).unwrap(); fs::rename(a, b).unwrap(); };
            fresh += 1;
            if touched.contains(&all[i].last) { continue }
            let mut new = format!("夾{}/{}.wav", r.usize(0..5), fresh);
            // 別首歌不在時，用它原本的位置
            let used = all[r.usize(4..all.len())].clone();
            if r.usize(0..3) == 0 && used.at.is_none() && !h.root.join(&used.last).exists() {
                new = used.last;
            }
            match (r.usize(0..5), all[i].at.clone()) {
                (0, Some(p)) => { mv(&h.root.join(&p), &h.root.join(&new)); touched.extend([p.clone(), new.clone()]); log.push(format!("{step} {i} {p}→{new}")); all[i].at = Some(new.clone()); all[i].last = new; }
                (1, Some(p)) => {
                    let j = r.usize(4..all.len());
                    let Some(q) = all[j].at.clone().filter(|_| i != j) else { continue };
                    if touched.contains(&p) || touched.contains(&q) { continue }
                    mv(&h.root.join(&p), &store.join("tmp")); mv(&h.root.join(&q), &h.root.join(&p)); mv(&store.join("tmp"), &h.root.join(&q));
                    log.push(format!("{step} {i}⇄{j} {p} {q}"));
                    touched.extend([p.clone(), q.clone()]);
                    (all[i].at, all[i].last, all[j].at, all[j].last) = (Some(q.clone()), q, Some(p.clone()), p);
                }
                (2, Some(p)) => { mv(&h.root.join(&p), &store.join(i.to_string())); log.push(format!("{step} {i} 拿走 {p}")); touched.push(p); all[i].at = None; }
                (3 | 4, None) => { let p = if r.bool() { all[i].last.clone() } else { new }; if h.root.join(&p).exists() { continue } mv(&store.join(i.to_string()), &h.root.join(&p)); log.push(format!("{step} {i} 回來 {p}")); touched.push(p.clone()); all[i].at = Some(p.clone()); all[i].last = p; }
                _ => {}
            }
        }
        touched.sort(); touched.dedup();
        match r.usize(0..3) { 0 => { h.seen(None); } _ => { h.seen(Some(&touched.iter().map(String::as_str).collect::<Vec<_>>())); } }
        let i = r.usize(0..all.len());
        if all[i].at.is_some() {
            let id = h.id(all[i].at.as_ref().unwrap());
            match r.usize(0..5) {
                0 => { lib::like(&h.db(), id, true).unwrap(); all[i].liked = true }
                1 => { lib::played(&h.db(), id, step as f64).unwrap(); all[i].plays += 1 }
                2 => { let t = format!("更正{i}-{step}"); h.edit("track", id, json!({"title": t})); all[i].title = t; }
                3 => { pl::add(&h.db(), list, &[pl::Add::Track(id)], pl::Dup::Skip).unwrap(); all[i].listed = true }
                _ => { pl::set_tag(&h.db(), tag, "track", &[id], true).unwrap(); all[i].tagged = true }
            }
            log.push(format!("{step} {i} 標記"));
        }
        let db = h.db();
        let (inlist, intag) = (pl::tracks(&db, list).unwrap().unwrap(), pl::tag_tracks(&db, tag).unwrap().unwrap());
        for (i, f) in all.iter().enumerate() {
            let Some(p) = &f.at else { continue };
            let id: i64 = db.query_row("SELECT COALESCE((SELECT id FROM files WHERE path=?),-1)", [h.path(p)], |r| r.get(0)).unwrap();
            let n = |t: &str| db.query_row(&format!("SELECT COUNT(*) FROM {t} WHERE path=?"), [h.path(p)], |r| r.get::<_, i64>(0)).unwrap();
            let got = Fact { at: f.at.clone(), last: f.last.clone(), id, liked: n("likes") > 0, plays: n("plays"), title: if id < 0 { String::new() } else { h.title(p) }, listed: inlist.contains(&id), tagged: intag.contains(&id) };
            assert!(format!("{got:?}") == format!("{f:?}"), "第 {step} 步，第 {i} 首\n要 {f:?}\n是 {got:?}\n{}", log.join("\n"));
        }
    }
}

/// 磁碟滿了（要先掛一個小的 tmpfs，路徑放在 RONDO_SMALL）。
#[test]
fn full_disk() {
    let Some(small) = std::env::var_os("RONDO_SMALL").map(PathBuf::from) else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (small.join("資料"), tmp.path().join("音樂"));
    let _ = fs::remove_dir_all(&data);
    let _ = fs::remove_file(small.join("塞滿"));
    fs::create_dir_all(data.join("covers")).unwrap();
    fs::create_dir(&root).unwrap();
    let h = Home { _tmp: tmp, data, root };
    let fill = |left: usize| {
        let f = small.join("塞滿");
        let _ = fs::remove_file(&f);
        let mut out = fs::File::create(&f).unwrap();
        use std::io::Write;
        while out.write_all(&[0; 4096]).is_ok() {}
        let n = out.metadata().unwrap().len();
        out.set_len(n.saturating_sub(left as u64)).unwrap();
    };
    let free = || drop(fs::remove_file(small.join("塞滿")));
    for i in 0..60 { h.song(&format!("a{}/{i}.wav", i % 5), &format!("曲{i}"), "甲", &format!("輯{}", i % 5), 0.3 + i as f64 / 50.0); }
    h.seen(None);
    let db = h.db();
    lib::kv_set(&db, "folders", &json!([h.root])).unwrap();
    for i in 0..60 { lib::like(&db, i + 1, true).unwrap(); }
    let list = pl::create(&db, "清單", None, None).unwrap();
    pl::add(&db, list, &(1..=60).map(pl::Add::Track).collect::<Vec<_>>(), pl::Dup::All).unwrap();
    drop(db);
    let whole = |what: &str| {
        let n = |s: &str| h.one::<i64>(s);
        assert_eq!([n("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), n("SELECT COUNT(*) FROM pl_item i JOIN pl_song s ON s.id=i.song JOIN tracks t ON t.path=s.path"), h.db().query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap().eq("ok") as i64], [60, 60, 1], "{what}");
    };
    let files = || { let mut v: Vec<String> = walk(&h.data); v.sort(); v };
    let good = backup::make(&h.data, &h.data.join("backups"), backup::Kind::Manual).unwrap();
    let keep = h._tmp.path().join("好.rondo-backup");
    fs::copy(&good, &keep).unwrap();
    fs::remove_file(&good).unwrap();
    let mut seen = vec![];
    for left in [0, 8, 32, 64, 128, 256, 400, 600, 800, 1200].map(|k| k << 10) {
        fill(left);
        let r = backup::make(&h.data, &h.data.join("backups"), backup::Kind::Manual);
        if let Ok(p) = &r { fs::remove_file(p).unwrap(); }
        fill(left);
        let up = { lib::open(&h.data.join("library.db")).and_then(|db| db.execute_batch("PRAGMA user_version=3").map_err(|e| e.to_string())).and_then(|_| lib::upgrade(&h.data.join("library.db")).map(drop)) };
        free();
        let left_over: Vec<String> = files().into_iter().filter(|f| f.contains("tmp")).collect();
        lib::open(&h.data.join("library.db")).unwrap().execute_batch(&format!("PRAGMA user_version={}", lib::VERSION)).unwrap();
        whole("備份與升級");
        for f in fs::read_dir(h.data.join("backups")).unwrap() { fs::remove_file(f.unwrap().path()).unwrap(); }
        // 還原：準備時、套用時都可能不夠
        fill(left);
        let p = backup::prepare(&h.data, &keep).map(drop);
        free();
        backup::prepare(&h.data, &keep).unwrap();
        fill(left);
        let a = backup::apply(&h.data).map(|x| x.is_some());
        let now = files();
        free();
        assert!(a.as_ref().err().is_none_or(|e| e.contains("磁碟空間不足")), "要說清楚是磁碟滿了：{a:?}");
        whole(&format!("還原 {}K {a:?} 準備 {p:?} likes={} files={} tracks={}", left >> 10, h.one::<i64>("SELECT COUNT(*) FROM likes"), h.one::<i64>("SELECT COUNT(*) FROM files"), h.one::<i64>("SELECT COUNT(*) FROM tracks")));
        let again = backup::apply(&h.data).map(|x| x.is_some());
        for f in fs::read_dir(h.data.join("backups")).into_iter().flatten() { fs::remove_file(f.unwrap().path()).unwrap(); }
        // 掃描途中磁碟滿
        fill(left);
        fs::rename(h.root.join("a1"), h.root.join("搬")).unwrap();
        let (dbp, cache, roots) = (h.data.join("library.db"), h.data.join("covers"), [h.root.to_str().unwrap().to_string()]);
        let s = sync::scan(&dbp, &cache, &roots, &Options::default()).map(|s| s.moved);
        free();
        h.seen(None);
        whole("掃描");
        fs::rename(h.root.join("搬"), h.root.join("a1")).unwrap();
        h.seen(None);
        whole("搬回來");
        seen.push(format!("{}K 備份 {r:?}｜升級 {up:?} 殘留 {left_over:?}｜準備 {p:?}｜套用 {a:?} 再 {again:?}｜掃描 {s:?}｜{}", left >> 10, now.iter().filter(|f| f.contains("tmp") || f.contains("pending")).cloned().collect::<Vec<_>>().join(",")));
    }
    println!("{}", seen.join("\n"));
}

fn walk(d: &std::path::Path) -> Vec<String> {
    fs::read_dir(d).unwrap().flatten().flat_map(|f| if f.path().is_dir() { walk(&f.path()) } else { vec![f.path().to_string_lossy().into_owned()] }).collect()
}

/// 拆開一個人（「甲と乙」其實是兩個人）之後，原本的智慧清單條件與人物標籤。
#[test]
fn split_people_keep_lists_and_tags() {
    let h = Home::new();
    h.song("a/01.wav", "一", "甲と乙", "專輯", 1.0);
    h.song("b/02.wav", "二二", "丙", "別張", 1.4);
    h.seen(None);
    let who: i64 = h.one("SELECT id FROM people WHERE name='甲と乙'");
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    pl::set_tag(&h.db(), tag, "person", &[who], true).unwrap();
    let rule = Rule::parse(&json!({"rules": [{"f": "person", "op": "is", "v": "甲と乙"}]})).unwrap();
    let n = || (rondo_core::rule::run(&h.db(), &rule, 1).unwrap().len(), pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len());
    assert_eq!(n(), (1, 1));
    h.edit("person", who, json!({"split": ["甲", "乙"]}));
    assert_eq!(n(), (1, 1));
}

/// 合併兩個人再取消：對方身上不能多出原本沒有的標籤。
#[test]
fn undoing_a_merge_takes_the_tag_back() {
    let h = Home::new();
    h.song("a/01.wav", "一", "甲", "專輯", 1.0);
    h.song("b/02.wav", "二二", "乙", "別張", 1.4);
    h.seen(None);
    let (a, b): (i64, i64) = (h.one("SELECT id FROM people WHERE name='甲'"), h.one("SELECT id FROM people WHERE name='乙'"));
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    pl::set_tag(&h.db(), tag, "person", &[a], true).unwrap();
    h.edit("person", a, json!({"merge": b}));
    h.edit("person", a, json!({"merge": null}));
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap(), [h.id("a/01.wav")]);
}

/// 先把甲併到乙、再把乙併到丙；各自取消時，標籤都回到原本的樣子。自己另外貼的不受影響。
#[test]
fn chained_merges_come_apart() {
    let h = Home::new();
    for (i, who) in ["甲", "乙", "丙"].iter().enumerate() { h.song(&format!("{i}/{i}.wav"), &"曲".repeat(i + 1), who, &format!("輯{i}"), 1.0 + i as f64 / 4.0); }
    h.seen(None);
    let id = |n: &str| h.one::<i64>(&format!("SELECT id FROM people WHERE name='{n}'"));
    let (a, b, c) = (id("甲"), id("乙"), id("丙"));
    let (x, y) = (pl::make_tag(&h.db(), "一").unwrap(), pl::make_tag(&h.db(), "二").unwrap());
    pl::set_tag(&h.db(), x, "person", &[a], true).unwrap();
    pl::set_tag(&h.db(), y, "person", &[a, c], true).unwrap();
    let n = |t| pl::tag_tracks(&h.db(), t).unwrap().unwrap().len();
    h.edit("person", a, json!({"merge": b}));
    h.edit("person", b, json!({"merge": c}));
    assert_eq!((n(x), n(y)), (3, 3));
    h.edit("person", a, json!({"merge": null}));
    assert_eq!((n(x), n(y)), (1, 3), "丙的「二」是自己貼的，乙併在丙身上");
    h.edit("person", b, json!({"merge": null}));
    assert_eq!((n(x), n(y)), (1, 2));
}

/// 併進原有的專輯之後，舊資料夾又放了新的檔案：不能還是以前自己換的封面，也要能還原。
#[test]
fn custom_cover_does_not_stick() {
    let h = Home::new();
    for i in 1..=3 { h.song(&format!("a/{i}.wav"), &"曲".repeat(i), "甲", "專輯", 1.0 + i as f64 / 5.0); }
    h.song("b/9.wav", "九九九九九", "甲", "專輯", 3.0);
    h.seen(None);
    let png = image();
    let hash = edit::add_cover(&h.db(), &h.data.join("covers"), &png).unwrap();
    h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE path='{}'", h.path("a/1.wav"))), json!({"cover": hash}));
    for i in 1..=3 { fs::rename(h.root.join(format!("a/{i}.wav")), h.root.join(format!("b/{i}.wav"))).unwrap(); }
    h.seen(None);
    h.song("a/7.wav", "七七七七七七七", "甲", "專輯", 4.0);
    h.seen(None);
    let (cover, edits): (Option<String>, i64) = (h.one(&format!("SELECT cover FROM albums WHERE id=(SELECT album_id FROM tracks WHERE path='{}')", h.path("a/7.wav"))), h.one(&format!("SELECT COUNT(*) FROM lb_edit e JOIN albums a ON a.key=e.key WHERE a.id=(SELECT album_id FROM tracks WHERE path='{}')", h.path("a/7.wav"))));
    assert_eq!((cover, edits), (None, 0));
}

fn image() -> Vec<u8> {
    let f = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
    assert!(std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=300x300", "-frames:v", "1"]).arg(f.path()).status().unwrap().success());
    fs::read(f.path()).unwrap()
}

/// 同一次掃描裡：01 刪掉、02 改名成 01。02 的最愛與更正要跟著，不能換成 01 的。
#[test]
fn replacing_within_one_scan() {
    let h = Home::new();
    h.song("01.wav", "一", "甲", "專輯", 1.0);
    h.song("02.wav", "二二", "甲", "專輯", 1.4);
    h.song("03.wav", "三三三", "甲", "專輯", 1.8);
    h.seen(None);
    lib::like(&h.db(), h.id("01.wav"), true).unwrap();
    h.edit("track", h.id("02.wav"), json!({"title": "二（更正）"}));
    fs::remove_file(h.root.join("01.wav")).unwrap();
    fs::rename(h.root.join("02.wav"), h.root.join("01.wav")).unwrap();
    h.seen(None);
    assert_eq!((h.title("01.wav"), h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path")), ("二（更正）".into(), 0));
}

/// 專輯不在的時候換了音樂資料夾的位置、或還原過備份，之後在原處或別處回來：專輯自己的更正與標籤要接得上。
#[test]
fn an_album_away_keeps_its_own_data() {
    let mut bad = vec![];
    for what in ["什麼都沒做", "換資料夾位置", "還原備份", "重新掃描全部"] {
        for back in ["甲", "別處"] {
            let mut h = Home::new();
            for i in 1..=3 {
                h.song(&format!("甲/{i}.wav"), &format!("曲{i}"), "甲", "輯甲", 1.0 + i as f64 / 5.0);
                h.song(&format!("乙/{i}.wav"), &format!("歌{i}"), "甲", "輯乙", 2.0 + i as f64 / 5.0);
            }
            h.seen(None);
            let roots = |h: &Home| lib::kv_set(&h.db(), "folders", &json!([h.root])).unwrap();
            roots(&h);
            let album = h.one::<i64>("SELECT album_id FROM tracks WHERE title='曲1'");
            let tag = pl::make_tag(&h.db(), "標").unwrap();
            pl::set_tag(&h.db(), tag, "album", &[album], true).unwrap();
            h.edit("album", album, json!({"title": "更正的專輯"}));
            let away = h._tmp.path().join("拿走");
            fs::rename(h.root.join("甲"), &away).unwrap();
            h.seen(None);
            match what {
                "換資料夾位置" => {
                    let to = h._tmp.path().join("新的音樂");
                    fs::rename(&h.root, &to).unwrap();
                    sync::relocate(&h.data.join("library.db"), &[h.root.to_str().unwrap().into()], h.root.to_str().unwrap(), to.to_str().unwrap()).unwrap();
                    h.root = to;
                    roots(&h);
                }
                "還原備份" => {
                    let f = backup::make(&h.data, h._tmp.path(), backup::Kind::Manual).unwrap();
                    backup::prepare(&h.data, &f).unwrap();
                    backup::apply(&h.data).unwrap().unwrap();
                }
                "重新掃描全部" => drop(sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { rebuild: true, ..Default::default() }).unwrap()),
                _ => {}
            }
            h.seen(None);
            fs::rename(&away, h.root.join(back)).unwrap();
            h.seen(None);
            let got: (String, i64) = h.db().query_row("SELECT a.title,(SELECT COUNT(*) FROM pl_tagged WHERE kind='album' AND key=a.key) FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.title='曲1'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            if got != ("更正的專輯".to_string(), 1) {
                bad.push(format!("{what}、{back}：{got:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 同名的專輯（初回盤與通常盤）在程式關著時互換資料夾名稱，或一個接一個往後改名：各自的更正、標籤與手動配對要跟著內容。
#[test]
fn same_named_albums_trade_folders() {
    let mut bad = vec![];
    for (what, moves) in [("互換", [("甲", "暫"), ("乙", "甲"), ("暫", "乙")].as_slice()), ("往後", &[("乙", "丙"), ("甲", "乙")]), ("往前", &[("甲", "丙"), ("乙", "甲")])] {
        for all in [false, true] {
            let h = Home::new();
            for i in 1..=3 {
                h.song(&format!("甲/{i}.wav"), &format!("曲{i}"), "甲", "同名", 1.0 + i as f64 / 5.0);
                h.song(&format!("乙/{i}.wav"), &format!("歌{i}"), "甲", "同名", 2.0 + i as f64 / 5.0);
            }
            h.song("別的/1.wav", "別的", "甲", "別的", 0.5);
            h.seen(None);
            for (song, own) in [("曲1", "甲的"), ("歌1", "乙的")] {
                let id: i64 = h.one(&format!("SELECT album_id FROM tracks WHERE title='{song}'"));
                let tag = pl::make_tag(&h.db(), own).unwrap();
                pl::set_tag(&h.db(), tag, "album", &[id], true).unwrap();
                h.edit("album", id, json!({"title": own}));
                h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok',?,'user' FROM albums WHERE id=?", rusqlite::params![own, id]).unwrap();
            }
            for (a, b) in moves { fs::rename(h.root.join(a), h.root.join(b)).unwrap(); }
            if all {
                sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { rebuild: true, ..Default::default() }).unwrap();
            }
            h.seen(None);
            rondo_core::upkeep::rekey(&h.db()).unwrap();
            for (song, own) in [("曲1", "甲的"), ("歌1", "乙的")] {
                let got: (String, Option<String>, Option<String>) = h.db().query_row("SELECT a.title,(SELECT group_concat(g.name) FROM pl_tagged p JOIN pl_tag g ON g.id=p.tag WHERE p.kind='album' AND p.key=a.key),
                    (SELECT ref FROM x_item WHERE kind='album' AND key=a.key) FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.title=?", [song], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
                if got != (own.into(), Some(own.into()), Some(own.into())) {
                    bad.push(format!("{what}（重建 {all}）{own}：{got:?}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 同名的三張：一張的歌併進另一張，同一次整理裡第三張又搬進它原本的位置。各自的更正、標籤與配對不能混。
#[test]
fn a_place_left_by_a_merge_starts_clean() {
    let mut bad = vec![];
    for (all, own) in [(false, true), (true, true), (false, false), (true, false)] {
        let h = Home::new();
        for (dir, n, sec) in [("大", 6, 1.0), ("甲", 3, 3.0), ("丙", 3, 5.0)] {
            (1..=n).for_each(|i| h.song(&format!("{dir}/{dir}{i}.wav"), &format!("{dir}{i}"), "甲", "同名", sec + i as f64 / 5.0));
        }
        h.song("別的/1.wav", "別的", "甲", "別的", 0.5);
        h.seen(None);
        let id = |t: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE title='{t}'"));
        let was = id("丙1");
        for dir in ["大", "甲", "丙"].into_iter().filter(|d| own || *d != "丙") {
            let tag = pl::make_tag(&h.db(), dir).unwrap();
            pl::set_tag(&h.db(), tag, "album", &[id(&format!("{dir}1"))], true).unwrap();
            h.edit("album", id(&format!("{dir}1")), json!({"title": format!("{dir}的"), "year": 2000}));
            h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok',?,'user' FROM albums WHERE id=?", rusqlite::params![dir, id(&format!("{dir}1"))]).unwrap();
        }
        (1..=3).for_each(|i| fs::rename(h.root.join(format!("甲/甲{i}.wav")), h.root.join(format!("大/甲{i}.wav"))).unwrap());
        fs::remove_dir(h.root.join("甲")).unwrap();
        fs::rename(h.root.join("丙"), h.root.join("甲")).unwrap();
        if all {
            sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { rebuild: true, ..Default::default() }).unwrap();
        }
        h.seen(None);
        rondo_core::upkeep::rekey(&h.db()).unwrap();
        let look = |t: &str| h.db().query_row("SELECT a.title,a.n,(SELECT group_concat(g.name) FROM pl_tagged p JOIN pl_tag g ON g.id=p.tag WHERE p.kind='album' AND p.key=a.key AND g.name<>'甲'),
            (SELECT ref FROM x_item WHERE kind='album' AND key=a.key) FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.title=?", [t],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))).unwrap();
        let mine = |s: &str| own.then(|| s.to_string());
        for (t, want) in [("大1", ("大的".to_string(), 9, Some("大".to_string()), Some("大".to_string()))), ("丙1", (mine("丙的").unwrap_or("同名".into()), 3, mine("丙"), mine("丙")))] {
            if look(t) != want {
                bad.push(format!("重建 {all}、有更正 {own}：{t} {:?}", look(t)));
            }
        }
        if id("丙1") != was {
            bad.push(format!("重建 {all}、有更正 {own}：專輯換了編號"));
        }
        // 併掉的那張的更正沒有丟掉
        assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_edit WHERE kind='album' AND value='\"甲的\"'"), 1);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 0.7 以前讀不到標籤的檔案：先用讀不到的內容掃描並留下紀錄，再換成現在讀得到的寫法。大小與時間都不變，和真的更新一樣。
struct Old(Home);

impl Old {
    fn song(&self, p: &str, title: &str, artist: &str, album: &str, sec: f64) {
        self.0.song(p, title, artist, album, sec);
        self.hide(p);
    }
    fn hide(&self, p: &str) {
        self.swap(p, b"id3 ", b"xxx ");
        self.swap(p, b"ID3\x04", b"yyy\x04");
    }
    /// 變成大寫的區塊名稱：0.7 以前讀不到，現在讀得到。
    fn good(&self, p: &str) {
        self.swap(p, b"xxx ", b"ID3 ");
        self.swap(p, b"yyy\x04", b"ID3\x04");
    }
    /// 換掉音檔裡的幾個位元組，時間不變。
    fn swap(&self, p: &str, from: &[u8], to: &[u8]) {
        let p = self.0.root.join(p);
        let (mut d, at) = (fs::read(&p).unwrap(), fs::metadata(&p).unwrap().modified().unwrap());
        let i = d.windows(from.len()).position(|w| w == from).unwrap();
        d[i..i + to.len()].copy_from_slice(to);
        fs::write(&p, d).unwrap();
        fs::File::options().write(true).open(&p).unwrap().set_modified(at).unwrap();
    }
    fn mend(&self, list: &[&str]) {
        list.iter().for_each(|p| self.good(p));
        // 舊版沒有這個記號
        self.0.db().execute("DELETE FROM kv WHERE k LIKE 'lb_bare%'", []).unwrap();
    }
    fn rows(&self, sql: &str) -> Vec<String> {
        self.0.db().prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
}

/// 更新後補讀以前讀不到的標籤：專輯重新分組，每一樣使用者自己的資料都跟著，一筆不少。
#[test]
fn names_found_after_an_update_keep_everything() {
    let o = Old(Home::new());
    let h = &o.0;
    // 整張換名稱、分成兩張、加入原本就有的一張、真的沒有標籤、原本就讀得到
    for (i, t) in ["一", "二", "三"].iter().enumerate() { o.song(&format!("夾一/0{}.wav", i + 1), t, "東山奈央", "正式的名稱", 1.0 + i as f64 / 10.0); }
    o.song("夾二/甲.wav", "四", "甲", "春", 1.4);
    o.song("夾二/乙.wav", "五", "乙", "夏", 1.5);
    h.song("夾三/01.wav", "六", "丙", "秋", 1.6);
    h.song("夾三/02.wav", "七", "丙", "秋", 1.65);
    o.song("夾三/03.wav", "八", "丙", "秋", 1.7);
    o.song("夾四/沒有.wav", "九", "丁", "冬", 1.8);
    h.song("夾五/01.wav", "十", "戊", "原本", 1.9);
    h.seen(None);
    let paths = ["夾一/01.wav", "夾一/02.wav", "夾一/03.wav", "夾二/甲.wav", "夾二/乙.wav", "夾三/01.wav", "夾三/02.wav", "夾三/03.wav", "夾四/沒有.wav", "夾五/01.wav"];
    assert_eq!((h.title("夾一/01.wav"), h.one::<String>("SELECT group_concat(title,'／') FROM (SELECT title FROM albums WHERE n>0 ORDER BY title)")), ("01".into(), "原本／夾一／夾三／夾二／夾四／秋".into()));
    let ids: Vec<i64> = paths.iter().map(|p| h.id(p)).collect();
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    let db = h.db();
    let list = pl::create(&db, "清單", None, None).unwrap();
    let tag = pl::make_tag(&db, "標").unwrap();
    for id in &ids {
        lib::like(&db, *id, true).unwrap();
        lib::played(&db, *id, 5.0).unwrap();
        lib::rate(&db, *id, 1).unwrap();
        pl::add(&db, list, &[pl::Add::Track(*id)], pl::Dup::All).unwrap();
        pl::set_tag(&db, tag, "track", &[*id], true).unwrap();
    }
    let one = album("夾一/01.wav");
    pl::set_tag(&db, tag, "album", &[one], true).unwrap();
    h.edit("track", h.id("夾一/02.wav"), json!({"title": "更正的歌名"}));
    h.edit("album", one, json!({"title": "更正的專輯", "year": 1999}));
    for p in ["夾一/01.wav", "夾二/甲.wav", "夾三/03.wav"] {
        db.execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok',?1,'user' FROM albums WHERE id=?2", rusqlite::params![p, album(p)]).unwrap();
    }
    // 調過的歌詞時間以歌名、演出者、長度為準；`01||1` 是第一首
    db.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('shift','01||1','ok','a','user','1.5',1e18)", []).unwrap();
    lib::kv_set(&db, "queue", &json!({"ids": ids, "index": 3})).unwrap();
    let tables = ["likes", "plays", "taste", "pl_item", "pl_song", "pl_tagged", "lb_edit", "files", "tracks", "x_item"];
    let count = || tables.map(|t| h.one::<i64>(&format!("SELECT COUNT(*) FROM {t}")));
    let mine = || o.rows("SELECT path||'|'||at FROM likes UNION ALL SELECT path||'|'||at FROM plays UNION ALL SELECT path||'|'||v FROM taste UNION ALL SELECT s.path||'|'||i.pos FROM pl_item i JOIN pl_song s ON s.id=i.song
        UNION ALL SELECT s.path||'|標' FROM pl_tagged k JOIN pl_song s ON s.id=CAST(k.key AS INT) WHERE k.kind='track' UNION ALL SELECT v FROM kv WHERE k='queue' UNION ALL SELECT id||path||size||mtime||added FROM files ORDER BY 1");
    let (was, before) = (count(), mine());

    o.mend(&["夾一/01.wav", "夾一/02.wav", "夾一/03.wav", "夾二/甲.wav", "夾二/乙.wav", "夾三/03.wav"]);
    // 原本讀得到的不會重讀：內容換了、大小時間沒變，看不出來才對
    o.swap("夾五/01.wav", "原本".as_bytes(), "不該".as_bytes());
    let bytes: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(h.root.join(p)).unwrap()).collect();
    let s = h.seen(None);
    assert!(s.changed() && s.added == 0 && s.moved == 0 && s.removed == 0);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(paths.map(|p| h.title(p)), ["一", "更正的歌名", "三", "四", "五", "六", "七", "八", "沒有", "十"]);
    assert_eq!(o.rows("SELECT title||n FROM albums WHERE n>0 ORDER BY title"), ["原本1", "夏1", "夾四1", "春1", "更正的專輯3", "秋3"]);
    assert_eq!((mine(), paths.map(|p| h.id(p)).to_vec()), (before, ids.clone()));
    // 歌詞時間的舊鍵可能還有別首在用，所以多抄一份；其他一筆不多、一筆不少
    let mut want = was;
    want[9] += 1;
    assert_eq!(count(), want, "{tables:?}");
    assert_eq!(o.rows("SELECT key FROM x_item WHERE kind='shift' ORDER BY key"), ["01||1", "一|東山奈央|1"]);
    // 整張換名稱：同一個編號，更正、配對、標籤都在現在的專輯上
    assert_eq!(album("夾一/01.wav"), one);
    assert_eq!(h.one::<String>(&format!("SELECT x.ref||a.year FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='album' AND a.id={one}")), "夾一/01.wav1999");
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM pl_tagged k JOIN albums a ON a.key=k.key AND a.n=3 WHERE k.kind='album'"), 1);
    assert_eq!(pl::tracks(&h.db(), list).unwrap().unwrap(), ids);
    assert_eq!(paths.map(|p| fs::read(h.root.join(p)).unwrap()).to_vec(), bytes);

    // 仍然讀不到的，之後不再試；結果和整個重建相同
    o.good("夾四/沒有.wav");
    let all = || o.rows("SELECT id||tags FROM files UNION ALL SELECT id||title||artist||album_id FROM tracks UNION ALL SELECT key||title||artist||n FROM albums WHERE n>0 UNION ALL SELECT v FROM kv WHERE k LIKE 'lb_bare%'");
    let now = all();
    assert!(!h.seen(None).changed());
    assert_eq!(all(), now);
    lib::rebuild(&mut h.db(), &[h.root.to_str().unwrap().into()]).unwrap();
    assert_eq!(all(), now);
    // 檔案真的改過就會再讀
    let p = h.root.join("夾四/沒有.wav");
    fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
    h.seen(None);
    assert_eq!(h.title("夾四/沒有.wav"), "九");
}

/// 原本併成一張的，補讀後分成好幾張：專輯的更正、復原紀錄與標籤跟著歌最多的那張，不會變成看不到。
#[test]
fn a_split_album_keeps_its_edits_and_tags() {
    let o = Old(Home::new());
    let h = &o.0;
    let list = [("夾/1.wav", "春"), ("夾/2.wav", "夏"), ("夾/3.wav", "夏"), ("夾/4.wav", "秋")];
    for (i, (p, album)) in list.iter().enumerate() { o.song(p, &format!("曲{i}"), "甲", album, 1.0 + i as f64 / 10.0); }
    // 原本就讀得到的那張有自己的更正，不能被蓋掉
    for i in 5..9 { h.song(&format!("夾/{i}.wav"), &format!("曲{i}"), "甲", "秋", 1.0 + i as f64 / 10.0); }
    h.seen(None);
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    assert_eq!(album("夾/1.wav"), album("夾/4.wav"));
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    pl::set_tag(&h.db(), tag, "album", &[album("夾/1.wav")], true).unwrap();
    h.edit("album", album("夾/5.wav"), json!({"title": "秋的"}));
    let set = json!({"title": "改好的", "year": 2001});
    let (hit, batch) = edit::change(&mut h.db(), "album", &[album("夾/1.wav")], set.as_object().unwrap()).unwrap();
    sync::redo(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
    o.mend(&list.map(|x| x.0));
    h.seen(None);
    assert_eq!(o.rows("SELECT title||n FROM albums WHERE n>0 ORDER BY title"), ["改好的2", "春1", "秋的5"]);
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap(), [h.id("夾/2.wav"), h.id("夾/3.wav")]);
    // 還復原得了；之後再搬資料夾，標籤與更正也跟得上
    let r = rondo_core::undo::run(&mut h.db(), batch.unwrap(), &[h.root.to_str().unwrap().into()]).unwrap();
    assert_eq!((r.done, r.skipped), (1, 0));
    h.edit("album", album("夾/2.wav"), json!({"title": "再改"}));
    fs::rename(h.root.join("夾"), h.root.join("搬走")).unwrap();
    h.seen(None);
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap(), [h.id("搬走/2.wav"), h.id("搬走/3.wav")]);
    assert_eq!(o.rows("SELECT title||n FROM albums WHERE n>0 ORDER BY title"), ["再改2", "春1", "秋的5"]);
}

/// 一張拆成好幾張的其他情形：誰有更正、標籤貼在哪、更正之後在哪張。
#[test]
fn a_split_album_goes_to_the_largest_new_one() {
    // 十三首，前五首是「春」，其他是「夏」；標籤記住的是前五首
    let songs: Vec<(String, &str)> = (1..=13).map(|i| (format!("夾/{i:02}.wav"), if i <= 5 { "春" } else { "夏" })).collect();
    let paths: Vec<&str> = songs.iter().map(|x| x.0.as_str()).collect();
    let made = || {
        let o = Old(Home::new());
        for (i, (p, album)) in songs.iter().enumerate() { o.song(p, &format!("曲{i}"), "甲", album, 1.0 + i as f64 / 20.0); }
        o.0.song("別處/1.wav", "別", "甲", "夏", 3.0);
        o.0.seen(None);
        let tag = pl::make_tag(&o.0.db(), "標").unwrap();
        pl::set_tag(&o.0.db(), tag, "album", &[o.0.one("SELECT album_id FROM tracks WHERE title='01'")], true).unwrap();
        o.0.edit("album", o.0.one("SELECT album_id FROM tracks WHERE title='01'"), json!({"title": "改好的", "year": 2001}));
        (o, tag)
    };
    let shown = |o: &Old| o.rows("SELECT title||COALESCE(year,'')||'×'||n FROM albums WHERE n>0 ORDER BY title,n");
    let tagged = |o: &Old, tag: i64| pl::tag_tracks(&o.0.db(), tag).unwrap().unwrap().len();
    // 更正與標籤在同一張
    let (o, tag) = made();
    o.mend(&paths);
    o.0.seen(None);
    assert_eq!((shown(&o), tagged(&o, tag)), (vec!["夏×1".into(), "改好的2001×8".into(), "春×5".into()], 8));
    // 有幾首真的沒有標籤、留在原處：一樣跟著歌最多的那張；留下的比較多時才留在原處
    for (still, want) in [(3, vec!["夏×1", "夾×3", "改好的2001×5", "春×5"]), (9, vec!["夏×1", "改好的2001×9", "春×4"])] {
        let (o, tag) = made();
        o.mend(&paths[..paths.len() - still]);
        o.0.seen(None);
        assert_eq!((shown(&o), tagged(&o, tag)), (want.iter().map(|x| x.to_string()).collect(), if still == 3 { 5 } else { 9 }), "{still}");
    }
    // 關著的時候，另一張有自己更正的「夏」搬進同一個資料夾：那張的更正不能不見，標籤可以一起貼
    let (o, tag) = made();
    o.0.edit("album", o.0.one("SELECT album_id FROM tracks WHERE title='別'"), json!({"title": "夏的", "label": "廠牌"}));
    fs::rename(o.0.root.join("別處/1.wav"), o.0.root.join("夾/99.wav")).unwrap();
    o.mend(&paths);
    o.0.seen(None);
    assert_eq!((shown(&o), tagged(&o, tag)), (vec!["夏的×9".into(), "春×5".into()], 9));
    assert_eq!(o.rows("SELECT field||value FROM lb_edit ORDER BY value"), ["title\"夏的\"", "label\"廠牌\"", "title\"改好的\"", "year2001"]);
    // 分兩次才讀到
    let (o, tag) = made();
    o.mend(&paths);
    let wait: Vec<String> = paths[8..].iter().map(|p| o.0.path(p)).collect();
    let (db, cache, roots) = (o.0.data.join("library.db"), o.0.data.join("covers"), [o.0.root.to_str().unwrap().to_string()]);
    sync::scan(&db, &cache, &roots, &Options { skip: &|p| wait.iter().any(|w| w == p), ..Default::default() }).unwrap();
    pl::relink(&o.0.db()).unwrap();
    o.0.seen(None);
    // 標籤第一次就跟著記住的歌到「春」了
    assert_eq!((shown(&o), tagged(&o, tag)), (vec!["夏×1".into(), "改好的2001×8".into(), "春×5".into()], 5));
    // 讀完、還沒重建索引就關掉；下次開啟時先整理清單，再接著掃描
    let (o, tag) = made();
    o.mend(&paths);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let step = |stage: &'static str, done: usize, total: usize| if stage == "index" || stage == "tags" && total > 0 && done == total { stop.store(true, std::sync::atomic::Ordering::SeqCst) };
    let _ = sync::scan(&o.0.data.join("library.db"), &o.0.data.join("covers"), &[o.0.root.to_str().unwrap().to_string()], &Options { progress: &step, stop: &stop, ..Default::default() });
    pl::relink(&o.0.db()).unwrap();
    o.0.seen(None);
    assert_eq!((shown(&o), tagged(&o, tag)), (vec!["夏×1".into(), "改好的2001×8".into(), "春×5".into()], 8));
}

/// 補讀之前就改了名、離線、或刪掉又放回來的檔案，一樣認得出來。
#[test]
fn names_found_after_an_update_and_a_move() {
    let o = Old(Home::new());
    let h = &o.0;
    let old = ["甲/01.wav", "乙/02.wav", "丙/03.wav", "丁/04.wav"];
    for (i, p) in old.iter().enumerate() { o.song(p, ["一", "二", "三", "四"][i], "東山奈央", &format!("第{i}張"), 1.0 + i as f64 / 5.0); }
    h.song("戊/05.wav", "五", "東山奈央", "別的", 2.0);
    h.seen(None);
    let ids = old.map(|p| h.id(p));
    ids.iter().for_each(|i| lib::like(&h.db(), *i, true).unwrap());
    let away = h._tmp.path().join("外面");
    fs::create_dir(&away).unwrap();
    // 三、四在更新之前就刪掉了
    for p in &old[2..] { fs::rename(h.root.join(p), away.join(&p[p.len() - 6..])).unwrap(); }
    h.seen(None);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), 2);
    fs::rename(away.join("03.wav"), h.root.join("丙/03.wav")).unwrap();
    fs::rename(away.join("04.wav"), h.root.join("丁/04.wav")).unwrap();
    o.mend(&old);
    let to = ["甲/新的名稱.wav", "別處/另一個.wav", "丙/03.wav", "丁/換了.wav"];
    fs::create_dir(h.root.join("別處")).unwrap();
    for (a, z) in old.iter().zip(to) { fs::rename(h.root.join(a), h.root.join(z)).unwrap(); }
    h.seen(None);
    assert_eq!(to.map(|p| h.id(p)), ids);
    assert_eq!(to.map(|p| h.title(p)), ["一", "二", "三", "四"]);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), 4);
}

/// 沒有標籤、或以前讀不到標籤的重複檔案：刪掉一份、另一份的資料夾改名，紀錄與更正一樣要留住。
#[test]
fn copies_without_names_keep_everything() {
    let same_time = |h: &Home, from: &str, to: &str| {
        fs::create_dir_all(h.root.join(to).parent().unwrap()).unwrap();
        fs::copy(h.root.join(from), h.root.join(to)).unwrap();
        let at = fs::metadata(h.root.join(from)).unwrap().modified().unwrap();
        fs::File::options().write(true).open(h.root.join(to)).unwrap().set_modified(at).unwrap();
    };
    let seen = |h: &Home| ["likes", "plays", "taste"].map(|t| h.one::<i64>(&format!("SELECT COUNT(*) FROM {t} x JOIN tracks t ON t.path=x.path")));
    for (first, readable) in [("a", false), ("b", false), ("a", true), ("b", true)] {
        let o = Old(Home::new());
        let h = &o.0;
        h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
        for i in 1..=2 { o.song(&format!("a/{i}.wav"), &format!("曲{i}"), "甲", "專輯", 1.0 + i as f64 / 5.0); }
        h.seen(None);
        for i in 1..=2 { same_time(h, &format!("a/{i}.wav"), &format!("b/{i}.wav")); }
        h.seen(None);
        // 資料在哪一份都一樣
        for i in 1..=2 {
            let id = h.id(&format!("{first}/{i}.wav"));
            lib::like(&h.db(), id, true).unwrap();
            lib::played(&h.db(), id, 5.0).unwrap();
            lib::rate(&h.db(), id, 1).unwrap();
        }
        h.edit("track", h.id(&format!("{first}/1.wav")), json!({"title": "改過"}));
        h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(&format!("{first}/1.wav")))), json!({"title": "改好的"}));
        fs::remove_dir_all(h.root.join("a")).unwrap();
        fs::rename(h.root.join("b"), h.root.join("整理好")).unwrap();
        if readable { o.mend(&["整理好/1.wav", "整理好/2.wav"]); }
        h.seen(None);
        assert_eq!((seen(h), h.title("整理好/1.wav"), h.one::<i64>("SELECT n FROM albums WHERE title='改好的'")), ([2, 2, 2], "改過".into(), 2), "{first} {readable}");
    }
    // 大小、時間都相同，檔名不同的是另一首
    let o = Old(Home::new());
    let h = &o.0;
    h.song("別的/1.wav", "別的", "乙", "別的", 3.0);
    for p in ["a/鳥.wav", "a/雨.wav"] { o.song(p, "錄音", "甲", "專輯", 1.0); }
    let at = fs::metadata(h.root.join("a/鳥.wav")).unwrap().modified().unwrap();
    fs::File::options().write(true).open(h.root.join("a/雨.wav")).unwrap().set_modified(at).unwrap();
    same_time(h, "a/鳥.wav", "b/鳥.wav");
    h.seen(None);
    let (bird, rain) = (h.id("a/鳥.wav"), h.id("a/雨.wav"));
    lib::played(&h.db(), bird, 5.0).unwrap();
    lib::like(&h.db(), rain, true).unwrap();
    // 只刪雨：鳥有兩份，都不能拿到雨的
    fs::remove_file(h.root.join("a/雨.wav")).unwrap();
    h.seen(None);
    assert_eq!(seen(h), [0, 1, 0]);
}

/// 磁碟不在的時候不試，也不算試過；接回來再補。
#[test]
fn names_wait_for_the_disk() {
    let o = Old(Home::new());
    let h = &o.0;
    o.song("甲/01.wav", "一", "東山奈央", "專輯", 1.0);
    h.seen(None);
    o.mend(&["甲/01.wav"]);
    let off = h.root.with_extension("off");
    fs::rename(&h.root, &off).unwrap();
    h.seen(None);
    fs::rename(&off, &h.root).unwrap();
    assert_eq!(h.title("甲/01.wav"), "01");
    h.seen(None);
    assert_eq!(h.title("甲/01.wav"), "一");
}

/// 只補到歌名的：一樣只重讀一次，改了名也認得出來。
#[test]
fn a_title_alone_is_found_once() {
    let o = Old(Home::new());
    let h = &o.0;
    for (i, (p, tags)) in [("甲/01.wav", &[("title", "一")][..]), ("乙/02.wav", &[("title", "二")]), ("丙/歌.wav", &[("title", "歌"), ("track", "7")])].into_iter().enumerate() {
        wav(&h.root.join(p), 1.0 + i as f64, 1, tags);
        o.hide(p);
    }
    h.seen(None);
    let ids = ["甲/01.wav", "乙/02.wav"].map(|p| h.id(p));
    lib::like(&h.db(), ids[1], true).unwrap();
    o.mend(&["甲/01.wav", "乙/02.wav", "丙/歌.wav"]);
    fs::rename(h.root.join("乙/02.wav"), h.root.join("乙/換了.wav")).unwrap();
    h.seen(None);
    assert_eq!(["甲/01.wav", "乙/換了.wav"].map(|p| (h.id(p), h.title(p))), [(ids[0], "一".into()), (ids[1], "二".into())]);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), 1);
    assert_eq!(h.one::<i64>("SELECT no FROM tracks WHERE title='歌'"), 7);
    // 大小與時間都沒變：再掃描不會打開
    o.swap("甲/01.wav", "一".as_bytes(), "三".as_bytes());
    h.seen(None);
    assert_eq!(h.title("甲/01.wav"), "一");
}

// ---------- 0.8.0 以前認錯編碼的 ----------

use encoding_rs::{Encoding, BIG5, EUC_KR, GBK, SHIFT_JIS, WINDOWS_1252};

/// 舊的 MP3：標籤寫著 Latin-1，其實是別的編碼。先照現在的方法掃描，再把資料庫改成 0.8.0 讀到的樣子。
type Song = (&'static str, &'static Encoding, [&'static str; 3]);

fn bytes(e: &'static Encoding, s: &str) -> Vec<u8> {
    let (b, _, bad) = e.encode(s);
    assert!(!bad, "{s}");
    b.into_owned()
}

/// 0.8.0 看到的字。
fn garbled(e: &'static Encoding, s: &str) -> String {
    bytes(e, s).into_iter().map(char::from).collect()
}

impl Home {
    fn mp3(&self, (p, e, text): &Song) {
        let tag = common::id3(0, &["title", "artist", "album"].iter().zip(text).map(|(k, v)| (*k, bytes(e, v))).collect::<Vec<_>>());
        fs::create_dir_all(self.root.join(p).parent().unwrap()).unwrap();
        fs::write(self.root.join(p), common::mp3(&tag, b"")).unwrap();
    }
    /// 改寫存著的標籤，像是 0.8.0 讀的。
    fn before(&self, list: &[Song]) {
        for (p, e, text) in list {
            let t = json!({"title": garbled(e, text[0]), "artist": [garbled(e, text[1])], "album": garbled(e, text[2])}).to_string();
            assert_eq!(self.db().execute("UPDATE files SET tags=json_patch(tags,?) WHERE path=?", [t, self.path(p)]).unwrap(), 1);
        }
        self.db().execute("DELETE FROM kv WHERE k IN ('lb_code1','lb_since1')", []).unwrap();
        self.again();
    }
    fn again(&self) {
        lib::rebuild(&mut self.db(), &[self.root.to_str().unwrap().into()]).unwrap();
        pl::relink(&self.db()).unwrap();
    }
    fn rows(&self, sql: &str) -> Vec<String> {
        self.db().prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
    fn songs(&self) -> Vec<String> {
        self.rows("SELECT t.title||'／'||t.artist||'／'||a.title FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.path")
    }
    /// 使用者自己的資料：最愛、播放、多播、清單、歌的標籤與更正。
    fn mine(&self) -> Vec<String> {
        self.rows("SELECT path||'|'||at FROM likes UNION ALL SELECT path||'|'||at FROM plays UNION ALL SELECT path||'|'||v FROM taste UNION ALL SELECT s.path||'|'||i.pos FROM pl_item i JOIN pl_song s ON s.id=i.song
            UNION ALL SELECT s.path||'|標' FROM pl_tagged k JOIN pl_song s ON s.id=CAST(k.key AS INT) WHERE k.kind='track' UNION ALL SELECT key||field||value||at FROM lb_edit WHERE kind='track' ORDER BY 1")
    }
    /// 這首歌現在的歌詞用什麼當鍵（同 `ext::local::song_key`）；`by` 是使用者選過的一筆。
    fn lyrics(&self, id: i64, by: Option<&str>) -> String {
        let (title, artist, dur): (String, String, f64) = self.db().query_row("SELECT title,artist,COALESCE(dur,0) FROM tracks WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        let key = format!("{}|{}|{dur:.0}", rondo_core::ext::judge::tkey(&title), rondo_core::names::key(&artist));
        if let Some(kind) = by {
            self.db().execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES(?1,?2,'ok','a','user','1.5',1e18)", [kind, &key]).unwrap();
        }
        key
    }
    /// 使用者選過的這一種，這首歌查得到。
    fn found(&self, id: i64, kind: &str) -> bool {
        self.db().query_row("SELECT EXISTS(SELECT 1 FROM x_item WHERE kind=? AND key=? AND by='user')", [kind, &self.lyrics(id, None)], |r| r.get(0)).unwrap()
    }
    fn use_all(&self) -> (i64, i64) {
        let db = self.db();
        let (list, tag) = (pl::create(&db, "清單", None, None).unwrap(), pl::make_tag(&db, "標").unwrap());
        for id in lib::track_ids(&db, "all").unwrap() {
            lib::like(&db, id, true).unwrap();
            lib::played(&db, id, 5.0).unwrap();
            lib::rate(&db, id, 1).unwrap();
            pl::add(&db, list, &[pl::Add::Track(id)], pl::Dup::All).unwrap();
            pl::set_tag(&db, tag, "track", &[id], true).unwrap();
        }
        (list, tag)
    }
}

/// 認錯編碼的標籤重讀一次：歌名、專輯、人名換成對的，使用者自己的資料一筆不少，自己改過的照自己改的。
#[test]
fn misread_tags_are_read_again_and_everything_follows() {
    let h = Home::new();
    let odd: [Song; 9] = [
        ("七里香/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("七里香/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("七里香/03.mp3", BIG5, ["外婆", "周杰倫", "七里香"]),
        ("真綾/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"]), ("真綾/02.mp3", SHIFT_JIS, ["指輪", "坂本真綾", "シングルコレクション"]),
        ("老歌/01.mp3", GBK, ["涛声依旧", "毛宁", "怀旧金曲"]), ("老歌/02.mp3", GBK, ["弯弯的月亮", "刘欢", "怀旧金曲"]),
        ("西洋/01.mp3", WINDOWS_1252, ["It’s My Life", "Bon Jovi", "Crush"]), ("台語/01.mp3", BIG5, ["樹枝孤鳥", "伍佰", "樹枝孤鳥"]),
    ];
    let fine: [Song; 2] = [("西洋/02.mp3", WINDOWS_1252, ["Déjà Vu", "Beyoncé", "B"]), ("西洋/03.mp3", WINDOWS_1252, ["Für Elise", "Édith", "Crush"])];
    odd.iter().chain(&fine).for_each(|s| h.mp3(s));
    h.song("別的/01.wav", "コネクト", "ClariS", "Magia", 1.3);
    h.song("別的/02.wav", "朋友", "劉歡", "朋友", 1.4);
    h.song("別的/03.wav", "心雨", "毛宁", "心雨", 1.5);
    h.song("別的/04.wav", "浪人情歌", "伍佰", "浪人情歌", 1.6);
    h.seen(None);
    let right = h.songs();
    assert!(right.contains(&"我的地盤／周杰倫／七里香".into()) && right.contains(&"It’s My Life／Bon Jovi／Crush".into()), "{right:?}");
    h.before(&odd);
    assert!(h.songs().contains(&"§Úªº¦a½L／©PªN\u{ad}Û／¤C¨½\u{ad}»".into()), "{:?}", h.songs());

    let (list, tag) = h.use_all();
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    let (jay, maaya) = (album("七里香/01.mp3"), album("真綾/01.mp3"));
    pl::set_tag(&h.db(), tag, "album", &[jay], true).unwrap();
    // 已經自己改過的歌名（看到亂碼時改的），以及專輯的更正
    h.edit("track", h.id("七里香/02.mp3"), json!({"title": "藉口（我改的）", "artist": [{"name": "周董"}]}));
    h.edit("album", jay, json!({"title": "七里香（我改的）", "year": 2004}));
    // 人名：改成別的寫法、貼標籤、手動配對；亂碼的併到自己認得的那個人（寫法相同或不同）；另有讀對的歌的，只改了亂碼的那一個
    let person = |name: &str| h.one::<i64>(&format!("SELECT id FROM people WHERE name='{name}' AND n>0"));
    h.edit("person", person(&garbled(SHIFT_JIS, "坂本真綾")), json!({"name": "Maaya"}));
    h.edit("person", person(&garbled(BIG5, "伍佰")), json!({"name": "吳俊霖"}));
    pl::set_tag(&h.db(), tag, "person", &[person("Maaya")], true).unwrap();
    for (from, to) in [("刘欢", "劉歡"), ("毛宁", "毛宁")] {
        h.edit("person", person(&garbled(GBK, from)), json!({"merge": person(to)}));
    }
    let key = |s: &str| rondo_core::names::key(s);
    for (kind, k) in [("album", h.one::<String>(&format!("SELECT key FROM albums WHERE id={maaya}"))), ("person", key(&garbled(SHIFT_JIS, "坂本真綾")))] {
        h.db().execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES(?1,?2,'ok',?1,'user','1.5',1e18)", [kind, &k]).unwrap();
    }
    let picked = ["七里香/03.mp3", "真綾/02.mp3", "老歌/02.mp3", "別的/03.wav", "別的/04.wav"].map(|p| h.id(p));
    for (id, k) in picked.iter().flat_map(|id| ["shift", "lyrics"].map(|k| (*id, k))) {
        h.lyrics(id, Some(k));
    }
    let (was, ids) = (h.mine(), h.rows("SELECT id||path||size||mtime||added FROM files ORDER BY id"));
    let sound: Vec<Vec<u8>> = odd.iter().chain(&fine).map(|s| fs::read(h.root.join(s.0)).unwrap()).collect();

    // 先把讀過的時間設得很早，看哪些檔案真的被打開
    let early = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    let files: Vec<PathBuf> = odd.iter().chain(&fine).map(|s| h.root.join(s.0)).chain([h.root.join("別的/01.wav")]).collect();
    let untouched = || if cfg!(unix) { files.iter().for_each(|f| fs::File::open(f).unwrap().set_times(fs::FileTimes::new().set_accessed(early)).unwrap()) };
    let opened = || files.iter().filter(|f| fs::metadata(f).unwrap().accessed().unwrap() != early).count();
    untouched();
    let s = h.seen(None);
    assert!(s.changed() && (s.added, s.moved, s.removed) == (0, 0, 0));
    if cfg!(unix) {
        assert_eq!(opened(), odd.len(), "只有像是認錯的才打開");
    }
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    pl::relink(&h.db()).unwrap();

    let mut want: Vec<String> = right.iter().map(|s| s.replace("／周杰倫／七里香", "／周杰倫／七里香（我改的）").replace("藉口／周杰倫", "藉口（我改的）／周董").replace("坂本真綾", "Maaya").replace("刘欢", "劉歡")).collect();
    want.sort();
    let mut got = h.songs();
    got.sort();
    assert_eq!(got, want);
    assert_eq!((h.mine(), h.rows("SELECT id||path||size||mtime||added FROM files ORDER BY id")), (was, ids));
    assert_eq!((album("七里香/01.mp3"), album("真綾/01.mp3")), (jay, maaya), "專輯是同一個編號");
    assert_eq!(h.one::<i64>(&format!("SELECT year FROM albums WHERE id={jay}")), 2004);
    assert_eq!(pl::tracks(&h.db(), list).unwrap().unwrap().len(), 15);
    assert_eq!(h.rows("SELECT name||n FROM people WHERE n>0 AND name IN ('劉歡','刘欢','毛宁') ORDER BY 1"), ["劉歡2", "毛宁2"], "併起來的還是併起來");
    // 專輯與人物的標籤、手動配對、歌詞都在新的鍵上
    assert_eq!(h.rows("SELECT k.kind||a.title FROM pl_tagged k JOIN albums a ON a.key=k.key AND a.n>0 WHERE k.kind='album'"), ["album七里香（我改的）"]);
    assert_eq!(h.rows("SELECT k.key||'|'||p.name||p.n FROM pl_tagged k JOIN people p ON p.key=k.key AND p.n>0 WHERE k.kind='person'"), ["坂本真綾|Maaya2"]);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM pl_tagged WHERE kind='person'"), 1);
    assert_eq!(h.one::<i64>(&format!("SELECT COUNT(*) FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='album' AND a.id={maaya}")), 1);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM x_item WHERE kind='person' AND key='坂本真綾' AND by='user'"), 1);
    assert_eq!(picked.map(|id| (h.found(id, "shift"), h.found(id, "lyrics"))), [(true, true); 5], "{:?}", picked.map(|id| h.lyrics(id, None)));
    assert_eq!(odd.iter().chain(&fine).map(|s| fs::read(h.root.join(s.0)).unwrap()).collect::<Vec<_>>(), sound);

    // 只讀一次；和整個重建、重新掃描一個新的音樂庫相同
    untouched();
    assert!(!h.seen(None).changed());
    if cfg!(unix) {
        assert_eq!(opened(), 0);
    }
    h.again();
    let mut got = h.songs();
    got.sort();
    assert_eq!(got, want);
    let new = h._tmp.path().join("新的");
    fs::create_dir_all(new.join("covers")).unwrap();
    sync::scan(&new.join("library.db"), &new.join("covers"), &[h.root.to_str().unwrap().into()], &Options::default()).unwrap();
    let all = |db: Connection| db.prepare("SELECT path||tags FROM files ORDER BY path").unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(all(h.db()), all(lib::connect(&new.join("library.db")).unwrap()));
}

/// 認不出來的不會每次都重讀；磁碟不在的下次再試，不算試過。
#[test]
fn misread_tags_wait_for_the_disk() {
    let h = Home::new();
    let list: [Song; 2] = [("甲/01.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("乙/01.mp3", BIG5, ["楓", "Jay", "November"])];
    list.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    let odd = h.title("乙/01.mp3");
    assert_ne!(odd, "楓", "一個字分不出來，照舊");
    h.before(&list);
    let off = h.root.with_extension("off");
    fs::rename(&h.root, &off).unwrap();
    h.seen(None);
    fs::rename(&off, &h.root).unwrap();
    assert_eq!(h.title("甲/01.mp3"), garbled(BIG5, "藉口"));
    h.seen(None);
    assert_eq!((h.title("甲/01.mp3"), h.title("乙/01.mp3")), ("藉口".into(), odd.clone()));
    // 記下來了，之後不再打開
    assert_eq!(h.one::<String>("SELECT v FROM kv WHERE k='lb_code1'"), format!("[{}]", h.id("乙/01.mp3")));
    assert!(!h.seen(None).changed());
    assert_eq!(h.title("乙/01.mp3"), odd);
}

/// 同一個人還有歌在別的地方沒讀到：已經讀到的與還沒讀到的，都照使用者改過的名字與標籤；全部讀到之後，亂碼的那個不留下來。
#[test]
fn a_misread_person_on_two_disks() {
    let h = Home::new();
    let list: [Song; 2] = [("甲/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"]), ("乙/01.mp3", SHIFT_JIS, ["指輪", "坂本真綾", "ベスト"])];
    list.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    h.before(&list);
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    let who = || h.one::<i64>("SELECT p.id FROM people p JOIN credits c ON c.person_id=p.id JOIN tracks t ON t.id=c.track_id WHERE t.path LIKE '%乙%'");
    pl::set_tag(&h.db(), tag, "person", &[who()], true).unwrap();
    h.edit("person", who(), json!({"name": "Maaya"}));
    let busy = h.path("乙");
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| p.starts_with(&busy), ..Default::default() }).unwrap();
    pl::relink(&h.db()).unwrap();
    assert_eq!(h.songs(), [format!("{}／Maaya／{}", garbled(SHIFT_JIS, "指輪"), garbled(SHIFT_JIS, "ベスト")), "プラチナ／Maaya／シングルコレクション".into()]);
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), 2);
    h.seen(None);
    assert_eq!(h.songs(), ["指輪／Maaya／ベスト", "プラチナ／Maaya／シングルコレクション"]);
    assert_eq!((pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), h.rows("SELECT key FROM pl_tagged WHERE kind='person'")), (2, vec!["坂本真綾".into()]));
}

/// 亂碼的人讀對之後：清單的條件、填在別首歌上的名字都跟著；合併、拆開過的還列得出來、取消得掉，因為合併才貼上的標籤也撕得下來。
#[test]
fn a_misread_person_keeps_lists_merges_and_undo() {
    let h = Home::new();
    let odd: [Song; 7] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("乙/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"]), ("丙/01.mp3", SHIFT_JIS, ["約束はいらない", "菅野よう子", "グレープフルーツ"]),
                          ("丁/01.mp3", BIG5, ["浪人情歌", "伍佰", "浪人情歌"]), ("戊/01.mp3", BIG5, ["聽海", "張惠妹", "姊妹專輯"]), ("己/01.mp3", GBK, ["涛声依旧", "毛宁", "怀旧金曲"])];
    odd.iter().for_each(|s| h.mp3(s));
    for (i, who) in ["Maaya", "別人", "合唱"].iter().enumerate() {
        h.song(&format!("別的/0{i}.wav"), &format!("曲{i}"), who, "別的", 1.0 + i as f64);
    }
    h.seen(None);
    let right = h.songs();
    h.before(&odd);
    // 真的音樂庫還沒看過對的名字
    h.db().execute("DELETE FROM people WHERE n=0", []).unwrap();
    let person = |e, n: &str| h.one::<i64>(&format!("SELECT id FROM people WHERE name='{}'", garbled(e, n)));
    let named = |n: &str| h.one::<i64>(&format!("SELECT id FROM people WHERE name='{n}' AND n>0"));
    let smart = |op: &str, id: i64| {
        let r = json!({"rules": [{"f": "person", "op": op, "v": h.one::<String>(&format!("SELECT key FROM people WHERE id={id}"))}]});
        pl::create(&h.db(), op, Some(&Rule::parse(&r).unwrap()), None).unwrap()
    };
    let count = |list: i64| pl::tracks(&h.db(), list).unwrap().unwrap().len();
    let jay = person(BIG5, "周杰倫");
    let lists = [smart("is", jay), smart("not", jay)];
    // 亂碼的貼了標籤，併到讀得對的人；亂碼的併到亂碼的；亂碼的拆成兩個人
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    pl::set_tag(&h.db(), tag, "person", &[person(SHIFT_JIS, "坂本真綾")], true).unwrap();
    h.edit("person", person(SHIFT_JIS, "坂本真綾"), json!({"merge": named("Maaya")}));
    h.edit("person", person(BIG5, "伍佰"), json!({"merge": person(BIG5, "張惠妹")}));
    h.edit("person", person(GBK, "毛宁"), json!({"split": ["毛", "宁"]}));
    // 讀得對的歌，自己多加一個人：表單裡原本的那個是亂碼
    h.edit("track", h.id("別的/02.wav"), json!({"artist": [{"name": "合唱"}, {"name": garbled(BIG5, "周杰倫"), "char": garbled(BIG5, "張惠妹")}]}));
    let typed = h.id("別的/02.wav");
    ["shift", "lyrics"].iter().for_each(|k| drop(h.lyrics(typed, Some(k))));
    // 改名又還原
    let yoko = person(SHIFT_JIS, "菅野よう子");
    h.edit("person", yoko, json!({"name": "Yoko"}));
    h.edit("person", yoko, json!({"name": null}));
    assert_eq!((lists.map(count), pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len()), ([3, 7], 2));

    h.seen(None);
    let mut want: Vec<String> = right.iter().map(|s| s.replace("坂本真綾", "Maaya").replace("伍佰", "張惠妹").replace("毛宁", "毛, 宁").replace("合唱", "合唱, 張惠妹 (CV. 周杰倫)")).collect();
    let mut got = h.songs();
    want.sort();
    got.sort();
    assert_eq!(got, want);
    assert_eq!(lists.map(count), [3, 7]);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert!(h.found(typed, "shift") && h.found(typed, "lyrics"), "畫面上的演出者跟著變了，選過的歌詞還找得到");
    assert_eq!((named("周杰倫"), named("菅野よう子")), (jay, yoko), "開著的頁面與電台記的是編號");
    // 每一筆人物的更正都列在「更正」頁，名字是對的
    let all = || -> Vec<String> { let mut l: Vec<String> = edit::all(&h.db(), 100, 0).unwrap().iter().filter(|x| x["kind"] == "person").map(|x| format!("{} {}", x["name"].as_str().unwrap(), x["field"].as_str().unwrap())).collect(); l.sort(); l };
    assert_eq!(all(), ["伍佰 merge", "坂本真綾 merge", "毛宁 split"]);
    let merged = |n: &str| edit::view(&h.db(), "person", named(n), &[]).unwrap().unwrap()["merged"].as_array().unwrap().iter().map(|m| (m["id"].as_i64().unwrap(), m["name"].as_str().unwrap().to_string())).collect::<Vec<_>>();
    let (maaya, five) = (merged("Maaya"), merged("張惠妹"));
    assert_eq!((maaya[0].1.as_str(), five[0].1.as_str(), maaya.len(), five.len()), ("坂本真綾", "伍佰", 1, 1));
    // 取消合併：標籤只剩原本的那個人
    h.edit("person", maaya[0].0, json!({"merge": null}));
    h.edit("person", five[0].0, json!({"merge": null}));
    assert_eq!((h.title("乙/01.mp3"), h.rows("SELECT p.name||p.n FROM pl_tagged k JOIN people p ON p.key=k.key WHERE k.kind='person'")), ("プラチナ".into(), vec!["坂本真綾1".to_string()]));
    assert_eq!(h.rows("SELECT artist FROM tracks WHERE path LIKE '%浪人%' OR title='浪人情歌'"), ["伍佰"]);
    // 「復原」列的是對的名字，按下去回到上一個名字
    let last = rondo_core::undo::recent(&h.db()).unwrap().into_iter().find(|x| x["kind"] == "person").unwrap();
    assert_eq!(last["name"], "菅野よう子");
    let mut db = h.db();
    let r = rondo_core::undo::run(&mut db, last["id"].as_i64().unwrap(), &[h.root.to_str().unwrap().into()]).unwrap();
    sync::redo(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &r.hit, &Options::default()).unwrap();
    assert_eq!((r.done, h.rows("SELECT artist FROM tracks WHERE title='約束はいらない'")), (1, vec!["Yoko".to_string()]));
}

/// 重讀分好幾批（一批四百首）、或分兩次才讀完時，同一個人的更正、復原紀錄、分開都只留一份，每一首都照使用者說的。
#[test]
fn a_misread_person_in_many_batches_is_listed_once() {
    for busy in [false, true] {
        let h = Home::new();
        let list: Vec<Song> = (0..450).map(|i| (&*Box::leak(format!("{}/{i:03}.mp3", if i < 440 { "甲" } else { "乙" }).into_boxed_str()), SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"])).collect();
        list.iter().for_each(|s| h.mp3(s));
        h.seen(None);
        h.before(&list);
        let who = h.one::<i64>("SELECT id FROM people WHERE n>0");
        let tag = pl::make_tag(&h.db(), "標").unwrap();
        pl::set_tag(&h.db(), tag, "person", &[who], true).unwrap();
        h.edit("person", who, json!({"name": "Maaya"}));
        h.edit("person", who, json!({"apart": {"name": "同名的另一位", "tracks": [h.id("甲/001.mp3"), h.id("乙/449.mp3")]}}));
        let other = || h.rows("SELECT DISTINCT artist FROM tracks t JOIN files f ON f.id=t.id WHERE f.path LIKE '%001.mp3' OR f.path LIKE '%449.mp3'");
        assert_eq!(other(), ["同名的另一位"]);
        if busy {
            let wait = h.path("乙");
            sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| p.starts_with(&wait), ..Default::default() }).unwrap();
            lib::rebuild(&mut h.db(), &[h.root.to_str().unwrap().into()]).unwrap();
            assert_eq!((other(), pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len()), (vec!["同名的另一位".to_string()], 448));
        }
        h.seen(None);
        assert_eq!((other(), h.rows("SELECT name||n FROM people WHERE n>0 ORDER BY n")), (vec!["同名的另一位".to_string()], vec!["同名的另一位2".to_string(), "Maaya448".into()]));
        assert_eq!(h.rows("SELECT key||field FROM lb_edit WHERE kind='person' UNION ALL SELECT key||field FROM lb_undo WHERE kind='person' UNION ALL SELECT key FROM pl_tagged WHERE kind='person'"), ["坂本真綾name", "坂本真綾name", "坂本真綾"]);
        assert_eq!(h.rows("SELECT DISTINCT field FROM lb_edit WHERE field LIKE 'who:%'"), ["who:坂本真綾"]);
        assert_eq!(rondo_core::undo::recent(&h.db()).unwrap()[0]["name"], "Maaya");
    }
}

/// 亂碼時看成一整串的「角色【CV：聲優】」，讀對之後拆成兩個人：標籤與清單跟到聲優。真的是兩個人的分不出是誰，不猜。
#[test]
fn a_misread_role_goes_to_its_voice() {
    let h = Home::new();
    let list: [Song; 3] = [("甲/01.mp3", SHIFT_JIS, ["夜の歌と朝の歌", "くろむ【CV：東山奈央】", "シングルコレクション"]), ("乙/01.mp3", SHIFT_JIS, ["明日への扉を開けて", "しろむ（C.V.：三森すずこ）", "グレープフルーツ"]), ("丙/01.mp3", SHIFT_JIS, ["雨の日の散歩道", "小松未歩、倉木麻衣", "さよならの向こう側"])];
    list.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    let right = h.songs();
    assert!(right.iter().any(|s| s.contains("【CV：東山奈央】")) && right.iter().any(|s| s.contains("小松未歩、倉木麻衣")), "{right:?}");
    h.before(&list);
    let who = |p: &str| h.one::<i64>(&format!("SELECT c.person_id FROM credits c WHERE c.track_id={}", h.id(p)));
    let of = list.map(|s| {
        let tag = pl::make_tag(&h.db(), s.0).unwrap();
        pl::set_tag(&h.db(), tag, "person", &[who(s.0)], true).unwrap();
        let r = json!({"rules": [{"f": "person", "op": "is", "v": h.one::<String>(&format!("SELECT key FROM people WHERE id={}", who(s.0)))}]});
        (tag, pl::create(&h.db(), s.0, Some(&Rule::parse(&r).unwrap()), None).unwrap())
    });
    // 改成「角色（聲優）」是把亂碼改好，不是要聲優改名
    h.edit("person", who("甲/01.mp3"), json!({"name": "くろむ（東山奈央）"}));
    h.edit("person", who("乙/01.mp3"), json!({"name": "みもりん"}));
    h.seen(None);
    let count = |(tag, list): (i64, i64)| (pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), pl::tracks(&h.db(), list).unwrap().unwrap().len());
    assert_eq!(of.map(count), [(1, 1), (1, 1), (0, 0)]);
    assert_eq!(h.rows("SELECT p.name||COALESCE('<'||r.name,'') FROM credits c JOIN people p ON p.id=c.person_id LEFT JOIN people r ON r.id=c.char_id ORDER BY 1"), ["みもりん<しろむ", "倉木麻衣", "小松未歩", "東山奈央<くろむ"]);
}

/// 亂碼的名字按過「不要配對」：讀對之後，本人已經自動配好的不能因此拿掉。
#[test]
fn not_matching_a_misread_name_leaves_the_real_person_matched() {
    let h = Home::new();
    let list: [Song; 2] = [("甲/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"]), ("乙/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"])];
    list.iter().for_each(|s| h.mp3(s));
    h.song("別的/01.wav", "指輪", "坂本真綾", "別的", 1.5);
    h.seen(None);
    h.before(&list);
    let key = |e, n: &str| rondo_core::names::key(&garbled(e, n));
    for (k, state, by) in [(key(SHIFT_JIS, "坂本真綾"), "off", "user"), ("坂本真綾".into(), "ok", "auto"), (key(BIG5, "周杰倫"), "off", "user")] {
        h.db().execute("INSERT INTO x_item(kind,key,state,by,due) VALUES('person',?,?,?,1e18)", [k.as_str(), state, by]).unwrap();
    }
    h.seen(None);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.rows("SELECT x.key||x.state||x.by FROM x_item x JOIN people p ON p.key=x.key AND p.n>0 WHERE x.kind='person' ORDER BY 1"), ["周杰倫offuser", "坂本真綾okauto"]);
}

/// 一張專輯裡字太少、單獨看認不出編碼的那一首，看旁邊的歌：專輯不會拆成兩張。之後改名、搬走、複製一份，還是同一首。
#[test]
fn a_short_title_goes_with_its_album() {
    let h = Home::new();
    let list: [Song; 4] = [("甲/01.mp3", EUC_KR, ["나 어떡해", "산울림", "산울림 전집"]), ("甲/02.mp3", EUC_KR, ["아니 벌써", "산울림", "산울림 전집"]), ("甲/03.mp3", EUC_KR, ["청춘", "산울림", "산울림 전집"]), ("甲/04.mp3", EUC_KR, ["내 마음에 주단을 깔고", "산울림", "산울림 전집"])];
    list.iter().for_each(|s| h.mp3(s));
    // 單獨看，不是每一首都認得出來
    let alone: Vec<&str> = list.iter().filter(|s| rondo_core::tags::read(&h.root.join(s.0))["title"] != s.2[0]).map(|s| s.0).collect();
    assert!(!alone.is_empty() && alone.len() < 4, "{alone:?}");
    let right: Vec<String> = list.iter().map(|s| s.2.join("／")).collect();
    h.seen(None);
    assert_eq!(h.songs(), right);
    // 已經在音樂庫裡的也一樣
    h.before(&list);
    let (one, title) = (list[2].0, list[2].2[0]);
    assert!(alone.contains(&one));
    let id = h.id(one);
    lib::like(&h.db(), id, true).unwrap();
    h.seen(None);
    assert_eq!((h.songs(), h.rows("SELECT title||n FROM albums WHERE n>0")), (right.clone(), vec!["산울림 전집4".to_string()]));
    assert!(!h.seen(None).changed());
    // 換檔名、換資料夾，旁邊沒有別的歌了
    fs::create_dir(h.root.join("別處")).unwrap();
    for to in ["甲/新的名稱.mp3", "別處/又換了.mp3"] {
        fs::rename(h.path(&h.rows(&format!("SELECT path FROM files WHERE id={id}"))[0]), h.root.join(to)).unwrap();
        let s = h.seen(None);
        assert_eq!((s.added, s.removed, h.id(to), h.title(to)), (0, 0, id, title.to_string()), "{to}");
        assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), 1);
    }
    // 先不見，之後在別的地方出現
    let away = h._tmp.path().join("外面.mp3");
    fs::rename(h.root.join("別處/又換了.mp3"), &away).unwrap();
    h.seen(Some(&["別處/又換了.mp3"]));
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), 1);
    fs::rename(&away, h.root.join("別處/回來了.mp3")).unwrap();
    h.seen(None);
    assert_eq!((h.id("別處/回來了.mp3"), h.title("別處/回來了.mp3")), (id, title.to_string()));
}

/// 重讀到一半關掉程式：做完的那幾批留著，還沒和旁邊比過的下次接著做。
#[test]
fn rereading_continues_after_a_stop() {
    let h = Home::new();
    let first: [Song; 2] = [("甲/01.mp3", EUC_KR, ["나 어떡해", "산울림", "산울림 전집"]), ("甲/02.mp3", EUC_KR, ["청춘", "산울림", "산울림 전집"])];
    first.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    let rest: Vec<Song> = (0..1200).map(|i| (&*Box::leak(format!("乙/{i:04}.mp3").into_boxed_str()), SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"])).collect();
    rest.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    h.before(&[&first[..], &rest].concat());
    let stop = std::sync::atomic::AtomicBool::new(false);
    let step = |kind: &str, n: usize, _: usize| if kind == "tags" && n >= 400 { stop.store(true, std::sync::atomic::Ordering::SeqCst) };
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { progress: &step, stop: &stop, ..Default::default() }).unwrap_err();
    let look = |p: &str| h.one::<String>(&format!("SELECT tags->>'$.title' FROM files WHERE path='{}'", h.path(p)));
    assert_eq!((look("甲/01.mp3"), look("甲/02.mp3")), ("나 어떡해".into(), garbled(EUC_KR, "청춘")));
    h.seen(None);
    assert_eq!((look("甲/01.mp3"), look("甲/02.mp3")), ("나 어떡해".into(), "청춘".into()));
    assert_eq!(h.rows("SELECT title||n FROM albums WHERE n>0 ORDER BY 1"), ["シングルコレクション1200", "산울림 전집2"]);
    assert!(!h.seen(None).changed());
}

/// 更新的同時檔案也改了名、搬了家、刪掉又放回來、只留下一份：一樣認得是同一首。
#[test]
fn misread_files_are_recognised_after_a_move() {
    let h = Home::new();
    let list: [Song; 5] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("乙/02.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"]), ("丙/03.mp3", GBK, ["涛声依旧", "毛宁", "怀旧金曲"]),
                           ("丁/04.mp3", BIG5, ["家後", "江蕙", "落雨聲"]), ("戊/05.mp3", BIG5, ["浪人情歌", "伍佰", "浪人情歌"])];
    list.iter().for_each(|s| h.mp3(s));
    h.song("己/06.wav", "別的", "乙", "別的", 2.0);
    let copy = |from: &str, to: &str| {
        fs::create_dir_all(h.root.join(to).parent().unwrap()).unwrap();
        fs::copy(h.root.join(from), h.root.join(to)).unwrap();
        let at = fs::metadata(h.root.join(from)).unwrap().modified().unwrap();
        fs::File::options().write(true).open(h.root.join(to)).unwrap().set_modified(at).unwrap();
    };
    h.seen(None);
    h.before(&list);
    let ids = list.map(|s| h.id(s.0));
    for id in ids {
        lib::like(&h.db(), id, true).unwrap();
        lib::played(&h.db(), id, 5.0).unwrap();
    }
    h.edit("track", ids[0], json!({"title": "我改的"}));
    ids[1..3].iter().for_each(|i| drop(h.lyrics(*i, Some("lyrics"))));
    // 第四首在更新之前就不見了，之後放到別的地方
    let away = h._tmp.path().join("外面.mp3");
    fs::rename(h.root.join("丁/04.mp3"), &away).unwrap();
    h.seen(Some(&["丁/04.mp3"]));
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), 1);
    // 改檔名、換資料夾；第五首多了一份，原本的刪掉
    let to = ["甲/新的名稱.mp3", "別處/乙.mp3", "丙/03.mp3", "放回來/四.mp3", "整理好/五.mp3"];
    ["別處", "放回來"].iter().for_each(|d| fs::create_dir_all(h.root.join(d)).unwrap());
    for i in 0..2 {
        fs::rename(h.root.join(list[i].0), h.root.join(to[i])).unwrap();
    }
    fs::rename(&away, h.root.join(to[3])).unwrap();
    copy("戊/05.mp3", to[4]);
    fs::remove_file(h.root.join("戊/05.mp3")).unwrap();
    h.seen(None);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(to.map(|p| h.id(p)), ids);
    assert_eq!(to.map(|p| h.title(p)), ["我改的", "プラチナ", "涛声依旧", "家後", "浪人情歌"]);
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), h.one::<i64>("SELECT COUNT(*) FROM plays l JOIN tracks t ON t.path=l.path")), (5, 5));
    assert_eq!([ids[1], ids[2]].map(|i| h.found(i, "lyrics")), [true, true], "{:?}", h.rows("SELECT key FROM x_item"));
    let songs = h.songs();
    assert!(!h.seen(None).changed());
    assert_eq!(h.songs(), songs);
}

/// 一張專輯有的歌讀得對、有的是亂碼，以前是兩張：合起來之後，兩邊的更正與標籤都還在。
#[test]
fn a_half_misread_album_becomes_one() {
    let h = Home::new();
    let odd: [Song; 2] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"])];
    odd.iter().for_each(|s| h.mp3(s));
    for (i, t) in ["外婆", "將軍", "擱淺"].iter().enumerate() {
        h.song(&format!("甲/1{i}.wav"), t, "周杰倫", "七里香", 1.0 + i as f64);
    }
    h.seen(None);
    h.before(&odd);
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    let (bad, good) = (album("甲/01.mp3"), album("甲/10.wav"));
    assert_ne!(bad, good);
    let tag = pl::make_tag(&h.db(), "標").unwrap();
    pl::set_tag(&h.db(), tag, "album", &[bad], true).unwrap();
    h.edit("album", bad, json!({"title": "我改的七里香", "label": "廠牌", "year": 1999}));
    h.edit("album", good, json!({"year": 2004}));
    h.seen(None);
    assert_eq!(h.rows("SELECT title||n||label||year FROM albums WHERE n>0"), ["我改的七里香5廠牌2004"], "各自改過的都在，同一項照本來就讀得對的那邊");
    assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), 5);
}

/// 每首十秒的 CUE。
fn sheet(artist: &str, album: &str, songs: &[&str]) -> String {
    let mut t = format!("PERFORMER \"{artist}\"\r\nTITLE \"{album}\"\r\nFILE \"CDImage.wav\" WAVE\r\n");
    for (i, x) in songs.iter().enumerate() {
        t += &format!("  TRACK {:02} AUDIO\r\n    TITLE \"{x}\"\r\n    INDEX 01 00:{:02}:00\r\n", i + 1, i * 10);
    }
    t
}

/// 一張整軌：資料夾、CUE 的編碼、演出者、專輯、歌名。
type Disc = (&'static str, &'static Encoding, &'static str, &'static str, &'static [&'static str]);

impl Home {
    fn sheets(&self, discs: &[Disc]) {
        for (d, e, artist, album, songs) in discs {
            wav(&self.root.join(d).join("CDImage.wav"), songs.len() as f64 * 10.0, d.len() as u8, &[]);
            fs::write(self.root.join(d).join("a.cue"), bytes(e, &sheet(artist, album, songs))).unwrap();
        }
        self.seen(None);
    }
    /// 改成 0.8.0 分的樣子：Big5 當成簡中、西歐當成日文；讀對的也是舊的記號。
    fn sheets_before(&self, discs: &[Disc]) {
        let db = self.db();
        let look = |t: &str| -> String {
            // 讀不通的字不會存進來
            let turn = |a: &'static Encoding, z: &'static Encoding, s: &str| z.decode(&bytes(a, s)).0.replace('\u{fffd}', "");
            let mut v: serde_json::Value = serde_json::from_str(t).unwrap();
            let from = |s: &str| discs.iter().find(|d| d.4.contains(&s) || [d.2, d.3].contains(&s)).unwrap().1;
            let odd = |s: &str| match from(s) { e if e == BIG5 => turn(e, GBK, s), e if e == WINDOWS_1252 => turn(e, SHIFT_JIS, s), _ => s.to_string() };
            for k in ["title", "album"] { v[k] = json!(odd(v[k].as_str().unwrap())); }
            for k in ["artist", "albumartist"] { v[k] = json!([odd(v[k][0].as_str().unwrap())]); }
            lib::dumps(&v)
        };
        let long = |p: &str| fs::metadata(rondo_core::cue::real(p)).unwrap().len() as i64;
        for (id, p, t) in db.prepare("SELECT id,path,tags FROM files").unwrap().query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>() {
            db.execute("UPDATE files SET tags=?,size=? WHERE id=?", rusqlite::params![look(&t), rondo_core::cue::size(long(&p), &look(&t)), id]).unwrap();
        }
        for (f, v) in db.prepare("SELECT folder,val FROM lb_cue").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>() {
            let cuts: rondo_core::cue::Cuts = serde_json::from_str(&v).unwrap();
            let cuts: rondo_core::cue::Cuts = cuts.into_iter().map(|(n, l)| (n, l.into_iter().map(|(i, t)| (i, serde_json::from_str(&look(&t.to_string())).unwrap())).collect())).collect();
            db.execute("UPDATE lb_cue SET sig='1'||substr(sig,2),val=? WHERE folder=?", [serde_json::to_string(&cuts).unwrap(), f]).unwrap();
        }
        self.again();
    }
}

/// 認錯編碼的整軌加 CUE 重讀一次：每一首還是同一首，自己的資料都在；讀對的與離線的不打開。
#[test]
fn misread_sheets_are_read_again() {
    let h = Home::new();
    let discs: [Disc; 7] = [
        ("甲", BIG5, "周杰倫", "八度空間", &["半獸人", "半島鐵盒", "暗號", "龍拳"]), ("乙", WINDOWS_1252, "Sigur Rós", "Ágætis byrjun", &["Svefn-g-englar", "Starálfur", "Ný batterí", "Viðrar vel"]),
        ("丙", SHIFT_JIS, "坂本真綾", "シングルコレクション", &["プラチナ", "指輪", "奇跡の海", "走る"]), ("丁", GBK, "许巍", "那一年", &["故乡", "水妖", "漫步", "温暖"]),
        // 讀不通的字以前直接拿掉，看起來全是英文；真的全是英文的也只看一眼 CUE
        ("戊", WINDOWS_1252, "Fabrizio De André", "Città", &["Perché", "Don Raffaè", "Khorakhané", "Verità"]), ("己", WINDOWS_1252, "Queen", "Jazz", &["Mustapha", "Jealousy", "Bicycle Race", "Fun It"]),
        // 拿掉之後還剩幾個字的：倒推回去看不出少了什麼
        ("庚", WINDOWS_1252, "Mina", "È", &["Città vuota", "Più su", "Papà", "Bontà"]),
    ];
    h.sheets(&discs);
    let right = h.songs();
    assert!(right.contains(&"半獸人／周杰倫／八度空間".into()) && right.contains(&"Starálfur／Sigur Rós／Ágætis byrjun".into()), "{right:?}");
    h.sheets_before(&discs);
    let odd = h.songs();
    assert_eq!(odd.iter().filter(|s| right.contains(s)).count(), 12, "{odd:?}");
    assert!(odd.contains(&"Perch／Fabrizio De Andr／Citt".into()) && odd.contains(&"Pap／Mina／ﾈ".into()), "{odd:?}");
    assert!(!h.differs(), "存著的還是照以前的，不會當成檔案變了");

    h.use_all();
    let at = |d: &str, n: usize| cue_part(&h.path(&format!("{d}/CDImage.wav")), n);
    let id = |d: &str, n: usize| h.one::<i64>(&format!("SELECT id FROM files WHERE path='{}'", at(d, n)));
    h.edit("track", id("甲", 2), json!({"title": "半島鐵盒（我改的）"}));
    let album = |d: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", id(d, 1)));
    let (one, two) = (album("甲"), album("乙"));
    h.edit("album", one, json!({"year": 2002}));
    h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','x','user' FROM albums WHERE id=?", [two]).unwrap();
    let song = id("甲", 3);
    h.lyrics(song, Some("shift"));
    let (was, ids) = (h.mine(), h.rows("SELECT id||path||mtime||added FROM files ORDER BY id"));

    // 乙現在還不能看；其他的讀對的不打開
    let early = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    let files: Vec<PathBuf> = ["甲", "丙", "丁", "戊", "己", "庚"].iter().flat_map(|d| ["a.cue", "CDImage.wav"].map(|f| h.root.join(d).join(f))).collect();
    if cfg!(unix) {
        files.iter().for_each(|f| fs::File::open(f).unwrap().set_times(fs::FileTimes::new().set_accessed(early)).unwrap());
    }
    let busy = h.path("乙");
    let s = sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| p.starts_with(&busy), ..Default::default() }).unwrap();
    assert_eq!((s.added, s.moved, s.removed, s.held), (0, 0, 0, 0));
    if cfg!(unix) {
        let opened: Vec<bool> = files.iter().map(|f| fs::metadata(f).unwrap().accessed().unwrap() != early).collect();
        assert_eq!(opened, [true, true, false, false, true, true, true, true, true, false, true, true], "有假名的倒推得準；全是英文的只看 CUE");
    }
    assert!(h.songs().contains(&"半獸人／周杰倫／八度空間".into()) && !h.songs().contains(&"Starálfur／Sigur Rós／Ágætis byrjun".into()));
    h.seen(None);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    pl::relink(&h.db()).unwrap();

    let want: Vec<String> = right.iter().map(|s| s.replace("半島鐵盒／", "半島鐵盒（我改的）／")).collect();
    assert_eq!(h.songs(), want);
    assert_eq!((h.mine(), h.rows("SELECT id||path||mtime||added FROM files ORDER BY id")), (was, ids));
    assert_eq!((album("甲"), album("乙")), (one, two));
    assert_eq!(h.one::<i64>(&format!("SELECT year FROM albums WHERE id={one}")), 2002);
    assert_eq!(h.one::<i64>(&format!("SELECT COUNT(*) FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='album' AND a.id={two}")), 1);
    assert!(h.lyrics(song, None).starts_with("暗號|周杰倫|") && h.found(song, "shift"));
    assert_eq!(h.rows("SELECT DISTINCT substr(sig,1,1) FROM lb_cue"), ["3"]);
    // 之後不再讀，結果和重建相同
    assert!(!h.seen(None).changed() && !h.differs());
    h.again();
    assert_eq!(h.songs(), want);
}

/// 換新版的同時音檔或 CUE 也改了檔名、資料夾也搬了：還是同一首，自己的資料都在，字也換成對的。
#[test]
fn misread_sheets_are_recognised_after_a_rename() {
    let h = Home::new();
    let discs: [Disc; 6] = [("甲", BIG5, "周杰倫", "八度空間", &["半獸人", "半島鐵盒", "暗號", "龍拳"]), ("乙", WINDOWS_1252, "Sigur Rós", "Ágætis byrjun", &["Svefn-g-englar", "Starálfur", "Ný batterí", "Viðrar vel"]),
                           ("丙", SHIFT_JIS, "坂本真綾", "シングルコレクション", &["プラチナ", "指輪", "奇跡の海", "走る"]), ("丁", BIG5, "伍佰", "樹枝孤鳥", &["樹枝孤鳥", "夏夜晚風", "煞到妳", "萬丈深坑"]),
                           ("戊", SHIFT_JIS, "坂本真綾", "グレープフルーツ", &["約束はいらない", "青い瞳", "マイ・ベスト・フレンド", "ともだち"]),
                           ("己", BIG5, "羅大佑", "未來的主人翁", &["稻草人", "未來的主人翁", "亞細亞的孤兒", "現象七十二變", "吾鄉印象"])];
    h.sheets(&discs);
    let right = h.songs();
    h.sheets_before(&discs);
    assert_ne!(h.songs(), right);
    let (list, _) = h.use_all();
    let ids = |names: [&str; 6]| -> Vec<i64> { names.iter().flat_map(|n| (1..=4).map(|i| h.id(&cue_part(n, i))).collect::<Vec<_>>()).collect() };
    let was = ids(["甲/CDImage.wav", "乙/CDImage.wav", "丙/CDImage.wav", "丁/CDImage.wav", "戊/CDImage.wav", "己/CDImage.wav"]);
    h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", was[0])), json!({"year": 2002}));
    h.edit("person", h.one(&format!("SELECT person_id FROM credits WHERE track_id={}", was[0])), json!({"name": "Jay"}));
    h.lyrics(was[1], Some("shift"));
    // 音檔改名；CUE 改名；讀對的也改名；CUE 與音檔都改，CUE 裡寫的還是原本的名稱；資料夾也搬了
    for (from, to) in [("甲/CDImage.wav", "甲/八度空間.wav"), ("乙/a.cue", "乙/b.cue"), ("丙/CDImage.wav", "丙/全.wav"), ("丁/CDImage.wav", "丁/樹枝孤鳥.wav"), ("丁/a.cue", "丁/樹枝孤鳥.cue"),
                       ("己/CDImage.wav", "己/主人翁.wav"), ("己", "羅大佑")] {
        fs::rename(h.root.join(from), h.root.join(to)).unwrap();
    }
    // 本來就讀得對的，使用者自己改了 CUE 裡的歌名：照新的
    fs::write(h.root.join("戊/a.cue"), bytes(SHIFT_JIS, &sheet("坂本真綾", "グレープフルーツ", &["約束はいらない", "青い瞳（新しい）", "マイ・ベスト・フレンド", "ともだち"]))).unwrap();
    h.seen(None);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(ids(["甲/八度空間.wav", "乙/CDImage.wav", "丙/全.wav", "丁/樹枝孤鳥.wav", "戊/CDImage.wav", "羅大佑/主人翁.wav"]), was);
    assert_eq!(h.rows("SELECT title FROM tracks ORDER BY id"), h.rows("SELECT tags->>'$.title' FROM files ORDER BY id"));
    let mut now = h.songs();
    now.sort();
    let mut want: Vec<String> = right.iter().map(|s| s.replace("／周杰倫／", "／Jay／").replace("青い瞳／", "青い瞳（新しい）／")).collect();
    want.sort();
    assert_eq!(now, want);
    let have = |t: &str| h.one::<i64>(&format!("SELECT COUNT(DISTINCT t.id) FROM {t} x JOIN tracks t ON t.path=x.path"));
    assert_eq!((["likes", "plays", "taste"].map(have), pl::tracks(&h.db(), list).unwrap().unwrap().len()), ([25; 3], 25));
    assert_eq!((h.one::<i64>("SELECT year FROM albums WHERE title='八度空間' AND n=4"), h.found(was[1], "shift")), (2002, true));
    assert!(!h.seen(None).changed() && !h.differs());
}

/// 兩張的曲數與長度剛好一樣，又都改了檔名、搬了資料夾：分不出哪一張是哪一張，不能把一張的紀錄接到另一張。
#[test]
fn sheets_of_the_same_length_are_not_mixed_up() {
    let h = Home::new();
    let discs: [Disc; 2] = [("甲", BIG5, "周杰倫", "八度空間", &["半獸人", "半島鐵盒"]), ("乙", BIG5, "伍佰", "樹枝孤鳥", &["樹枝孤鳥", "夏夜晚風"])];
    h.sheets(&discs);
    h.sheets_before(&discs);
    lib::like(&h.db(), h.id(&cue_part("甲/CDImage.wav", 1)), true).unwrap();
    for (from, to) in [("甲", "丁/戊"), ("乙", "丙")] {
        fs::rename(h.root.join(from).join("CDImage.wav"), h.root.join(from).join("全.wav")).unwrap();
        fs::create_dir_all(h.root.join(to).parent().unwrap()).unwrap();
        fs::rename(h.root.join(from), h.root.join(to)).unwrap();
    }
    h.seen(None);
    assert_eq!(h.rows("SELECT title FROM tracks WHERE path IN (SELECT path FROM likes) AND title<>'半獸人'"), [""; 0]);
    assert_eq!(h.rows("SELECT title FROM tracks ORDER BY path"), ["半獸人", "半島鐵盒", "樹枝孤鳥", "夏夜晚風"]);
}

fn cue_part(p: &str, n: usize) -> String {
    rondo_core::cue::part(p, n as i64)
}

impl Home {
    /// 監看會不會以為硬碟和資料庫不同。
    fn differs(&self) -> bool {
        !sync::differs(&self.data.join("library.db"), self.root.to_str().unwrap(), &std::sync::atomic::AtomicBool::new(false)).unwrap().is_empty()
    }
}

// ---------- 0.8.0 以前有一項寫壞就整個讀不到的 APE、WavPack ----------

impl Old {
    /// 標籤有一項寫壞的檔案。先標成沒有定義的種類，現在的程式也整個不收，資料庫裡才會是 0.8.0 的樣子。
    fn torn(&self, p: &str, sec: u32, tags: &[(&str, &str)]) {
        let mut tags: Vec<(&str, &[u8])> = tags.iter().map(|(k, v)| (*k, v.as_bytes())).collect();
        tags.push(("Comment", &"壞掉的註解".as_bytes()[..14]));
        let to = self.0.root.join(p);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::write(to, common::lossless(p.rsplit_once('.').unwrap().1, sec, &tags)).unwrap();
        self.swap(p, b"\0\0\0\0Comment", b"\x06\0\0\0Comment");
    }
    /// 資料庫改成 0.8.0 寫的，檔案換成真的寫法；大小與時間都不變。
    fn untorn(&self, list: &[&str]) {
        let db = self.0.db();
        assert_eq!(db.execute("UPDATE files SET tags=json_patch(tags,'{\"err\":\"incomplete utf-8 byte sequence from index 12\"}') WHERE json_extract(tags,'$.ok')=0", []).unwrap(), list.len());
        db.execute("UPDATE lb_cue SET sig='1'||substr(sig,2) WHERE sig LIKE '3%'", []).unwrap();
        list.iter().for_each(|p| self.swap(p, b"\x06\0\0\0Comment", b"\0\0\0\0Comment"));
    }
}

/// 更新後補上長度與取樣率，整軌照 CUE 分成歌；使用者自己的資料一筆不少，原本那一整首的留著，拿掉 CUE 就回來。
#[test]
fn torn_files_are_read_again_and_everything_follows() {
    let o = Old(Home::new());
    let h = &o.0;
    o.torn("單曲/01.wv", 200, &[("Title", "一"), ("Artist", "東山奈央"), ("Album", "彩色")]);
    o.torn("單曲/02.ape", 210, &[("Title", "二"), ("Artist", "東山奈央"), ("Album", "彩色")]);
    o.torn("單曲/只有檔名.wv", 220, &[]);
    o.torn("單曲/還是壞的.wv", 225, &[]);
    fs::write(h.root.join("單曲/04.wv"), common::lossless("wv", 230, &[("Title", "四".as_bytes()), ("Artist", "東山奈央".as_bytes()), ("Album", "彩色".as_bytes())])).unwrap();
    o.torn("旁邊/全.ape", 30, &[("Album", "歌集")]);
    o.torn("內嵌/長.wv", 660, &[("Album", "內嵌"), ("Cuesheet", &sheet("東山奈央", "內嵌", &["子", "丑", "寅"]))]);
    o.torn("兩片/CD2.wv", 30, &[("Album", "兩片")]);
    fs::write(h.root.join("兩片/CD1.wv"), common::lossless("wv", 30, &[("Album", "兩片".as_bytes())])).unwrap();
    for (p, songs) in [("旁邊/全.ape", ["甲", "乙", "丙"]), ("兩片/CD1.wv", ["春", "夏", "秋"]), ("兩片/CD2.wv", ["金", "木", "水"])] {
        fs::write(h.root.join(p).with_extension("cue"), sheet("東山奈央", "歌集", &songs)).unwrap();
    }
    h.seen(None);
    let torn = ["單曲/01.wv", "單曲/02.ape", "單曲/只有檔名.wv", "單曲/還是壞的.wv", "旁邊/全.ape", "內嵌/長.wv", "兩片/CD2.wv"];
    o.untorn(&torn);
    // 標籤還有別的地方不合規定的，現在一樣讀不到
    o.swap("單曲/還是壞的.wv", b"\0\0\0\0Comment", b"\x06\0\0\0Comment");
    h.again();
    let all = |sql: &str| o.rows(&format!("SELECT {sql} FROM tracks ORDER BY path"));
    let base = |s: &str| s.rsplit(['/', '\\']).next().unwrap().to_string();
    let old: Vec<String> = all("path||'：'||title||COALESCE(dur,'')").iter().map(|s| base(s)).collect();
    assert_eq!(old, ["長.wv：長", "CD1.wv|01：春10.0", "CD1.wv|02：夏10.0", "CD1.wv|03：秋10.0", "CD2.wv：CD2", "01.wv：一", "02.ape：二", "04.wv：四230.0", "只有檔名.wv：只有檔名", "還是壞的.wv：還是壞的", "全.ape：全"]);

    let (list, _) = h.use_all();
    h.edit("track", h.id("單曲/02.ape"), json!({"title": "二（我改的）"}));
    h.edit("track", h.id("旁邊/全.ape"), json!({"title": "整張（我改的）"}));
    let one = h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id("單曲/01.wv")));
    h.edit("album", one, json!({"title": "彩色（我改的）", "year": 2018}));
    let singles = ["單曲/01.wv", "單曲/02.ape", "單曲/只有檔名.wv", "單曲/還是壞的.wv", "單曲/04.wv"].map(|p| h.id(p));
    for (id, k) in singles.iter().flat_map(|id| ["shift", "lyrics"].map(|k| (*id, k))) {
        h.lyrics(id, Some(k));
    }
    let kept = "SELECT id||path||size||mtime||added FROM files WHERE path LIKE '%單曲%' OR path LIKE '%CD1%' ORDER BY id";
    let (was, ids, first) = (h.mine(), h.rows(kept), h.id("旁邊/全.ape"));
    let files: Vec<PathBuf> = torn.iter().chain(&["單曲/04.wv", "兩片/CD1.wv"]).map(|p| h.root.join(p)).collect();
    let sound: Vec<Vec<u8>> = files.iter().map(|f| fs::read(f).unwrap()).collect();
    let early = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    let untouched = || if cfg!(unix) { files.iter().for_each(|f| fs::File::open(f).unwrap().set_times(fs::FileTimes::new().set_accessed(early)).unwrap()) };
    let opened = || files.iter().filter(|f| fs::metadata(f).unwrap().accessed().unwrap() != early).map(|f| base(f.to_str().unwrap())).collect::<Vec<_>>();
    // 磁碟不在時什麼都不動，接回來再做
    let off = h.root.with_extension("off");
    fs::rename(&h.root, &off).unwrap();
    h.seen(None);
    fs::rename(&off, &h.root).unwrap();
    assert_eq!(all("path||'：'||title||COALESCE(dur,'')").len(), old.len());
    untouched();
    let s = h.seen(None);
    assert!(s.changed() && s.held == 0, "{s:?}");
    if cfg!(unix) {
        // CD1 和讀不到的 CD2 在同一個資料夾，要一起看
        assert_eq!(opened(), torn.map(base).into_iter().chain(["CD1.wv".into()]).collect::<Vec<_>>(), "其他讀得到的不必再讀");
    }
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    pl::relink(&h.db()).unwrap();
    let now: Vec<String> = all("path||'：'||title||COALESCE(dur,'')").iter().map(|s| base(s)).collect();
    assert_eq!(now, ["長.wv|01：子10.0", "長.wv|02：丑10.0", "長.wv|03：寅640.0", "CD1.wv|01：春10.0", "CD1.wv|02：夏10.0", "CD1.wv|03：秋10.0", "CD2.wv|01：金10.0", "CD2.wv|02：木10.0", "CD2.wv|03：水10.0",
        "01.wv：一200.0", "02.ape：二（我改的）210.0", "04.wv：四230.0", "只有檔名.wv：只有檔名220.0", "還是壞的.wv：還是壞的", "全.ape|01：甲10.0", "全.ape|02：乙10.0", "全.ape|03：丙10.0"]);
    assert_eq!((h.mine(), h.rows(kept)), (was.clone(), ids));
    assert_eq!(singles.map(|id| (h.found(id, "shift"), h.found(id, "lyrics"))), [(true, true); 5], "選過的歌詞用長度當鍵，要跟著");
    assert_eq!(h.rows(&format!("SELECT title||year FROM albums WHERE id={one}")), ["彩色（我改的）2018"]);
    assert_eq!(files.iter().map(|f| fs::read(f).unwrap()).collect::<Vec<_>>(), sound);
    // 清單裡的整首標成找不到，不會變成分出來的某一首
    let seen = |h: &Home| (lib::track_ids(&h.db(), "liked").unwrap().len(), pl::tracks(&h.db(), list).unwrap().unwrap().iter().filter(|i| **i > 0).count());
    assert_eq!(seen(h), (8, 8));

    // 只做一次，還是讀不到的也不再打開；和重新掃描一個新的音樂庫相同
    untouched();
    assert!(!h.seen(None).changed());
    if cfg!(unix) {
        assert_eq!(opened(), [""; 0]);
    }
    let new = h._tmp.path().join("新的");
    fs::create_dir_all(new.join("covers")).unwrap();
    sync::scan(&new.join("library.db"), &new.join("covers"), &[h.root.to_str().unwrap().into()], &Options::default()).unwrap();
    let every = |db: Connection| db.prepare("SELECT path||tags FROM files ORDER BY path").unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(every(h.db()), every(lib::connect(&new.join("library.db")).unwrap()));

    // 拿掉 CUE：原本那一整首回來，最愛、播放紀錄、更正、清單都還在，長度也有
    for p in ["旁邊/全.cue", "兩片/CD2.cue"] {
        fs::remove_file(h.root.join(p)).unwrap();
    }
    h.seen(None);
    pl::relink(&h.db()).unwrap();
    assert_eq!((h.id("旁邊/全.ape"), h.title("旁邊/全.ape"), h.mine()), (first, "整張（我改的）".into(), was));
    assert_eq!(h.one::<f64>(&format!("SELECT dur FROM tracks WHERE id={first}")), 30.0);
    assert_eq!(seen(h), (10, 10));
}

/// 更新的同時改了檔名：大小與時間相同，照樣認得是同一首。
#[test]
fn torn_files_are_recognised_after_a_move() {
    let o = Old(Home::new());
    let h = &o.0;
    o.torn("甲/01.wv", 200, &[("Title", "一"), ("Artist", "東山奈央"), ("Album", "彩色")]);
    o.torn("甲/檔名.ape", 210, &[]);
    h.seen(None);
    o.untorn(&["甲/01.wv", "甲/檔名.ape"]);
    h.again();
    let ids = ["甲/01.wv", "甲/檔名.ape"].map(|p| h.id(p));
    h.use_all();
    ids.iter().for_each(|id| drop(h.lyrics(*id, Some("shift"))));
    for (from, to) in [("甲/01.wv", "乙/換了.wv"), ("甲/檔名.ape", "乙/另一個.ape")] {
        fs::create_dir_all(h.root.join("乙")).unwrap();
        fs::rename(h.root.join(from), h.root.join(to)).unwrap();
    }
    let s = h.seen(None);
    assert_eq!((s.moved, ["乙/換了.wv", "乙/另一個.ape"].map(|p| h.id(p))), (2, ids));
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.rows("SELECT title||dur FROM tracks ORDER BY path"), ["另一個210.0", "一200.0"]);
    assert_eq!((lib::track_ids(&h.db(), "liked").unwrap().len(), h.found(ids[0], "shift")), (2, true));
}

// ---------- 0.8.0 以前只看 ID3v1、不看 APE 的 MP3 ----------

impl Old {
    /// 只有 ID3v1（Shift_JIS）與 APE 標籤的 MP3，各寫了歌名、演出者、專輯；APE 還可以寫曲號與片號。
    /// 先把 APE 標壞，現在的程式也只看得到 ID3v1，資料庫裡才會是 0.8.0 的樣子。
    fn tails(&self, list: &[(&'static str, [&'static str; 3], &[&str])]) {
        for (p, short, long) in list {
            let ape = common::ape(&["Title", "Artist", "Album", "Track", "Disc"].into_iter().zip(long.iter().map(|s| s.as_bytes())).collect::<Vec<_>>());
            let to = self.0.root.join(p);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            let v1 = short.map(|s| bytes(SHIFT_JIS, s));
            fs::write(to, common::mp3(b"", &[ape, common::id3v1([&v1[0], &v1[1], &v1[2]])].concat())).unwrap();
            self.swap(p, b"APETAGEX", b"XPETAGEX");
        }
        self.0.seen(None);
        list.iter().for_each(|x| self.swap(x.0, b"XPETAGEX", b"APETAGEX"));
        self.0.before(&list.iter().filter(|x| !x.1.concat().is_ascii()).map(|(p, short, _)| (*p, SHIFT_JIS, *short)).collect::<Vec<Song>>());
    }
}

/// 以前讀到的和現在不同、從存著的字又看不出來的（ID3v1 是羅馬字，APE 是日文）：字照舊，改名、搬走、先複製再刪掉、拿走又放回來，都還是同一首。
#[test]
fn files_read_in_another_way_are_recognised() {
    for full in [true, false] {
        let o = Old(Home::new());
        let h = &o.0;
        let list: [(_, _, &[&str]); 5] = [("甲/01.mp3", ["Hikari", "Utada Hikaru", "Single Collection"], &["光", "宇多田ヒカル", "シングルコレクション"]),
                    ("甲/02.mp3", ["Traveling", "Utada Hikaru", "Single Collection"], &["traveling（シングル・バージョン）", "宇多田ヒカル", "シングルコレクション"]),
                    ("乙/03.mp3", ["Sakura Drops", "Utada Hikaru", "Deep River"], &["サクラドロップス", "宇多田ヒカル", "ディープ・リバー"]),
                    ("乙/04.mp3", ["Letters", "Utada Hikaru", "Deep River"], &["手紙", "宇多田ヒカル", "ディープ・リバー"]),
                    ("丙/05.mp3", ["Colors", "Utada Hikaru", "Colors"], &["色", "宇多田ヒカル", "カラーズ"])];
        o.tails(&list);
        let look = |dirs: &[&str]| h.seen((!full).then_some(dirs));
        assert!(!h.seen(None).changed() && h.title("甲/01.mp3") == "Hikari");
        let ids = list.map(|x| h.id(x.0));
        let (songs, _) = h.use_all();
        h.edit("track", ids[0], json!({"title": "光（我改的）"}));
        fs::create_dir(h.root.join("別處")).unwrap();
        // 換檔名、換資料夾
        fs::rename(h.root.join("甲/01.mp3"), h.root.join("甲/01 光.mp3")).unwrap();
        fs::rename(h.root.join("甲/02.mp3"), h.root.join("別處/旅行.mp3")).unwrap();
        let s = look(&["甲", "別處"]);
        assert_eq!((s.moved, s.added, s.removed), (2, 0, 0));
        assert_eq!((h.id("甲/01 光.mp3"), h.id("別處/旅行.mp3"), h.title("別處/旅行.mp3")), (ids[0], ids[1], "Traveling".to_string()));
        // 多複製一份，聽過之後刪掉的是新的那份：留下的才是以前讀的
        fs::copy(h.root.join("別處/旅行.mp3"), h.root.join("別處/旅行 2.mp3")).unwrap();
        look(&["別處"]);
        lib::played(&h.db(), h.id("別處/旅行 2.mp3"), 5.0).unwrap();
        fs::remove_file(h.root.join("別處/旅行 2.mp3")).unwrap();
        look(&["別處"]);
        // 先複製，之後才刪掉原本的
        fs::copy(h.root.join("乙/03.mp3"), h.root.join("別處/櫻.mp3")).unwrap();
        look(&["別處"]);
        fs::remove_file(h.root.join("乙/03.mp3")).unwrap();
        look(&["乙"]);
        // 複製與刪除在同一次
        fs::copy(h.root.join("丙/05.mp3"), h.root.join("別處/色.mp3")).unwrap();
        fs::remove_file(h.root.join("丙/05.mp3")).unwrap();
        look(&["別處", "丙"]);
        // 拿走，之後放到別的地方；時間也變了
        let away = h._tmp.path().join("外面.mp3");
        fs::rename(h.root.join("乙/04.mp3"), &away).unwrap();
        look(&["乙"]);
        fs::copy(&away, h.root.join("別處/信.mp3")).unwrap();
        look(&["別處"]);
        assert_eq!(["甲/01 光.mp3", "別處/旅行.mp3", "別處/櫻.mp3", "別處/信.mp3", "別處/色.mp3"].map(|p| h.id(p)), ids, "{full}");
        assert_eq!(h.title("甲/01 光.mp3"), "光（我改的）");
        let have = |t: &str| h.one::<i64>(&format!("SELECT COUNT(DISTINCT t.id) FROM {t} x JOIN tracks t ON t.path=x.path"));
        assert_eq!((["likes", "plays", "taste"].map(have), pl::tracks(&h.db(), songs).unwrap().unwrap().len(), h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), h.one::<i64>("SELECT COUNT(*) FROM plays p JOIN tracks t ON t.path=p.path")), ([5; 3], 5, 1, 6), "只有多出來的那一份不見：{full}：{:?}", h.mine());
    }
}

/// ID3v1 每欄只有 30 個位元組，寫不進去的字是問號：以前旁邊有完整的 APE 也不看。像是這樣的重讀一次，資料都跟著；之後同一張新加的歌才不會自己一張。
#[test]
fn cut_names_are_completed() {
    let o = Old(Home::new());
    let h = &o.0;
    let long = "The Complete Recordings on Deutsche Grammophon";
    let (first, second) = ("Symphony No. 5 in C minor, Op. 67: I. Allegro con brio", "Symphony No. 5 in C minor, Op. 67: II. Andante con moto");
    let (who, club) = ("Karajan", "The Academy of Ancient Music Ensemble");
    // 第 30 個位元組剛好是空白
    let two = "Concerto for Two Violins in D minor";
    let list: [(_, _, &[&str]); 10] = [("甲/01.mp3", [first, who, long], &[first, who, long]), ("甲/02.mp3", [second, who, long], &[second, who, long]), ("甲/03.mp3", ["Egmont", club, long], &["Egmont", club, long]),
                ("乙/01.mp3", ["?????", "????", "????"], &["ロビンソン", "スピッツ", "ハチミツ"]), ("丁/01.mp3", ["????", "????", "????"], &["渚にまつわるエトセトラ", "ＰＵＦＦＹ", "ＪＥＴ"]), ("乙/02.mp3", [two, "Somebody", "Bach"], &[two, "Somebody", "Bach"]),
                // 剛好 30 個字的、從存著的字看不出來的
                ("丙/01.mp3", ["Exactly Thirty Letters In Here", "Somebody", "Short"], &["Exactly Thirty Letters In Here", "ある人", "短い"]), ("丙/02.mp3", ["Hikari", "Somebody", "Short"], &["光", "ある人", "短い"]),
                // 只有一個字母寫不進去的；真的是問號的
                ("戊/01.mp3", ["Na?ve", "Somebody", "Best"], &["Naïve", "Somebody", "Best"]), ("戊/02.mp3", ["Why? Because!", "Somebody", "Best"], &["Why? Because!", "Somebody", "Best"])];
    // 沒有 APE 的、標籤正確的，讀到什麼都一樣
    fs::create_dir(h.root.join("丙")).unwrap();
    fs::write(h.root.join("丙/03.mp3"), common::mp3(b"", &common::id3v1([long.as_bytes(), b"Somebody", b"Short"]))).unwrap();
    fs::write(h.root.join("丙/04.mp3"), common::mp3(&common::id3(3, &[("title", long[..30].into()), ("artist", b"Somebody".into()), ("album", b"Short".into())]), b"")).unwrap();
    o.tails(&list);
    let old = h.songs();
    assert_eq!(old, ["????／????／????", "Exactly Thirty Letters In Here／Somebody／Short", "Hikari／Somebody／Short", "The Complete Recordings on Deu／Somebody／Short", "The Complete Recordings on Deu／Somebody／Short", "?????／????／????", "Concerto for Two Violins in D／Somebody／Bach", "Na?ve／Somebody／Best", "Why? Because!／Somebody／Best",
                     "Symphony No. 5 in C minor, Op.／Karajan／The Complete Recordings on Deu", "Symphony No. 5 in C minor, Op.／Karajan／The Complete Recordings on Deu", "Egmont／The Academy of Ancient Music E／The Complete Recordings on Deu"]);
    let (songs, _) = h.use_all();
    let tag = pl::make_tag(&h.db(), "人").unwrap();
    pl::set_tag(&h.db(), tag, "person", &[h.one("SELECT id FROM people WHERE n>0 AND name='The Academy of Ancient Music E'")], true).unwrap();
    h.edit("track", h.id("甲/02.mp3"), json!({"title": "第二樂章（我改的）"}));
    let [smart, _] = [("照專輯", &long[..30]), ("問號", "????")].map(|(n, v)| pl::create(&h.db(), n, Some(&Rule::parse(&json!({"rules": [{"f": "album", "op": "is", "v": v}]})).unwrap()), None).unwrap());
    h.edit("album", h.one(&format!("SELECT album_id FROM tracks WHERE id={}", h.id("甲/01.mp3"))), json!({"year": 1984}));
    h.lyrics(h.id("甲/01.mp3"), Some("shift"));
    let (mine, ids) = (h.mine(), h.rows("SELECT id||path||size||mtime||added FROM files ORDER BY id"));
    // 磁碟不在時什麼都不動，接回來再做
    let off = h.root.with_extension("off");
    fs::rename(&h.root, &off).unwrap();
    h.seen(None);
    fs::rename(&off, &h.root).unwrap();
    let left = || h.one::<i64>("SELECT json_array_length(v,'$[1]') FROM kv WHERE k='lb_since1'");
    assert_eq!((h.songs().len(), left()), (old.len(), 10));
    h.seen(None);
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.songs(), [&["渚にまつわるエトセトラ／ＰＵＦＦＹ／ＪＥＴ".into()], &old[1..5], &["ロビンソン／スピッツ／ハチミツ".into(), format!("{two}／Somebody／Bach"), "Naïve／Somebody／Best".into(), old[8].clone(), format!("{first}／{who}／{long}"), format!("第二樂章（我改的）／{who}／{long}"), format!("Egmont／{club}／{long}")]].concat());
    assert_eq!((h.mine(), h.rows("SELECT id||path||size||mtime||added FROM files ORDER BY id")), (mine, ids));
    assert_eq!((pl::tracks(&h.db(), songs).unwrap().unwrap().len(), pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), h.found(h.id("甲/01.mp3"), "shift")), (12, 1, true));
    assert_eq!(h.rows("SELECT title||year||n FROM albums WHERE n=3"), [format!("{long}19843")]);
    assert_eq!(pl::tracks(&h.db(), smart).unwrap().unwrap().len(), 3);
    assert_eq!(h.one::<String>("SELECT rule->>'$.rules[0].v' FROM pl_list WHERE name='問號'"), "????", "有兩張，不知道是說哪一張");
    assert!(!h.seen(None).changed() && left() == 0, "只讀一次");
    // 同一張新加的一首
    let ape = common::ape(&[("Title", b"Coriolan"), ("Artist", who.as_bytes()), ("Album", long.as_bytes())]);
    fs::write(h.root.join("甲/04.mp3"), common::mp3(b"", &[ape, common::id3v1([b"Coriolan", who.as_bytes(), long.as_bytes()])].concat())).unwrap();
    h.seen(None);
    assert_eq!(h.rows("SELECT title||year||n FROM albums WHERE n=4 AND title LIKE 'The%'"), [format!("{long}19844")]);
}

/// 一張裡只有幾首看得出來讀錯了：其他幾首也一起換，不然會拆成兩張，曲號與片號也對不起來。
#[test]
fn the_whole_album_is_read_again() {
    let o = Old(Home::new());
    let h = &o.0;
    // 日文的歌名是亂碼，英文的看起來沒有問題
    let list: [(_, _, &[&str]); 8] = [("甲/Opening.mp3", ["Opening", "Somebody", "Best"], &["Opening", "Somebody", "ベスト"]), ("甲/夢の途中.mp3", ["夢の途中", "Somebody", "Best"], &["夢の途中", "Somebody", "ベスト"]),
               ("乙/Ending.mp3", ["Ending", "Somebody", "Selection"], &["Ending", "Somebody", "Selection", "3", "2"]), ("乙/指輪.mp3", ["指輪", "Somebody", "Selection"], &["指輪", "Somebody", "Selection", "4", "2"]),
               // 同一個資料夾的另一張、下一層的，不是同一張
               ("甲/別張.mp3", ["Other", "Somebody", "Other"], &["Other", "Somebody", "別張"]), ("甲/裡面/同名.mp3", ["Same", "Somebody", "Best"], &["Same", "Somebody", "ベスト"]),
               // 歌名剛好三十個字，自己看不必換
               ("丙/01.mp3", ["Exactly Thirty Letters In Here", "Somebody", "Short"], &["Exactly Thirty Letters In Here", "Somebody", "短い"]), ("丙/02.mp3", ["夢の途中", "Somebody", "Short"], &["夢の途中", "Somebody", "短い"])];
    h.mp3(&("甲/壞的.mp3", SHIFT_JIS, ["Broken", "Somebody", "Broken"]));
    o.tails(&list);
    // 資料庫裡有存壞的，不能讓整次掃描失敗
    h.db().execute("UPDATE files SET tags='{' WHERE path=?", [h.path("甲/壞的.mp3")]).unwrap();
    let look = || h.rows("SELECT a.title||a.n||'｜'||t.disc||'｜'||COALESCE(t.no,'')||'｜'||t.title FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.path NOT LIKE '%壞的%' ORDER BY t.path");
    let sjis = |s: &str| garbled(SHIFT_JIS, s);
    assert_eq!(look(), ["Short2｜1｜｜Exactly Thirty Letters In Here".into(), format!("Short2｜1｜｜{}", sjis("夢の途中")), "Selection2｜1｜｜Ending".into(), format!("Selection2｜1｜｜{}", sjis("指輪")), "Best2｜1｜｜Opening".into(), "Other1｜1｜｜Other".into(), format!("Best2｜1｜｜{}", sjis("夢の途中")), "Best1｜1｜｜Same".into()]);
    h.use_all();
    let mine = h.mine();
    let smart = pl::create(&h.db(), "照專輯", Some(&Rule::parse(&json!({"rules": [{"f": "album", "op": "is", "v": "Best"}]})).unwrap()), None).unwrap();
    // 第一次有幾首剛好讀不到，下次再補
    let busy = ["甲/Opening.mp3", "乙/Ending.mp3"].map(|p| h.path(p));
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| busy.iter().any(|b| b == p), ..Default::default() }).unwrap();
    assert_eq!(h.rows("SELECT title||disc FROM tracks WHERE path LIKE '%乙%' ORDER BY path"), ["Ending1", "指輪2"]);
    h.seen(None);
    assert_eq!(pl::tracks(&h.db(), smart).unwrap().unwrap(), [h.id("甲/裡面/同名.mp3")], "還有別張真的叫這個名稱，條件不動");
    assert_eq!(look(), ["短い2｜1｜｜Exactly Thirty Letters In Here", "短い2｜1｜｜夢の途中", "Selection2｜2｜3｜Ending", "Selection2｜2｜4｜指輪", "ベスト2｜1｜｜Opening", "Other1｜1｜｜Other", "ベスト2｜1｜｜夢の途中", "Best1｜1｜｜Same"]);
    assert_eq!(h.mine(), mine);
    assert!(!h.seen(None).changed());
}

/// 一首一首加進來的專輯：先來的那幾首單獨看認不出編碼，等旁邊有認得出來的再比一次，不會一直是兩張。
#[test]
fn songs_added_one_by_one_share_an_album() {
    let korean: [Song; 4] = [("甲/01.mp3", EUC_KR, ["나 어떡해", "산울림", "산울림 전집"]), ("甲/02.mp3", EUC_KR, ["아니 벌써", "산울림", "산울림 전집"]), ("甲/03.mp3", EUC_KR, ["청춘", "산울림", "산울림 전집"]), ("甲/04.mp3", EUC_KR, ["내 마음에 주단을 깔고", "산울림", "산울림 전집"])];
    let right: Vec<String> = korean.iter().map(|s| s.2.join("／")).collect();
    let one = |h: &Home| (h.songs(), h.rows("SELECT title||n FROM albums WHERE n>0")) == (right.clone(), vec!["산울림 전집4".to_string()]);
    // 不管先後，也不管是一首一首寫進來、還是從別的資料夾搬來；中間夾著完整掃描也一樣
    for (order, moved) in [[2, 0, 1, 3], [2, 1, 3, 0], [0, 2, 3, 1], [3, 1, 0, 2]].into_iter().flat_map(|o| [(o, false), (o, true)]) {
        let h = Home::new();
        let mut liked = 0;
        for (k, i) in order.into_iter().enumerate() {
            let (to, e, text) = korean[i];
            if moved {
                let from: Song = (Box::leak(format!("下載/{i}/{i}.mp3").into_boxed_str()), e, text);
                h.mp3(&from);
                h.seen((k != 1).then_some(&["下載"][..]));
                fs::create_dir_all(h.root.join("甲")).unwrap();
                fs::rename(h.root.join(from.0), h.root.join(to)).unwrap();
                h.seen(Some(&["下載", "甲"]));
            } else {
                h.mp3(&korean[i]);
                h.seen((k != 1).then_some(&[to][..]));
            }
            if k == 0 {
                liked = h.id(to);
                lib::like(&h.db(), liked, true).unwrap();
            }
        }
        assert!(one(&h), "{order:?} {moved}：{:?}", h.songs());
        assert_eq!(h.rows("SELECT t.id||'' FROM likes l JOIN tracks t ON t.path=l.path"), [liked.to_string()]);
        assert!(!h.seen(None).changed());
    }
    // 第一次掃描時其他幾首還讀不到（正在寫）
    let h = Home::new();
    korean.iter().for_each(|s| h.mp3(s));
    let busy = [0, 1, 3].map(|i| h.path(korean[i].0));
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| busy.iter().any(|b| b == p), ..Default::default() }).unwrap();
    assert_ne!(h.songs(), [right[2].clone()], "單獨看認不出來");
    h.seen(None);
    assert!(one(&h), "{:?}", h.songs());
    // 單曲放在演出者的資料夾，後來才有專輯放在它底下
    let h = Home::new();
    h.mp3(&("산울림/01.mp3", EUC_KR, ["청춘", "산울림", "산울림 전집"]));
    h.seen(None);
    h.mp3(&("산울림/전집/01.mp3", EUC_KR, ["나 어떡해", "산울림", "전집"]));
    h.seen(Some(&["산울림/전집"]));
    assert_eq!(h.title("산울림/01.mp3"), "청춘");
}

impl Home {
    fn album(&self, p: &str) -> i64 { self.one(&format!("SELECT album_id FROM tracks WHERE path='{}'", self.path(p))) }
    fn redo(&self, hit: &std::collections::HashSet<i64>) {
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &[self.root.to_str().unwrap().into()], hit, &Options::default()).unwrap();
    }
    fn change(&self, kind: &str, ids: &[i64], set: serde_json::Value) {
        let hit = edit::set(&mut self.db(), kind, ids, set.as_object().unwrap()).unwrap();
        self.redo(&hit);
    }
    /// 復原最近一次更正。
    fn undo(&self) {
        let id = rondo_core::undo::recent(&self.db()).unwrap()[0]["id"].as_i64().unwrap();
        let r = rondo_core::undo::run(&mut self.db(), id, &[self.root.to_str().unwrap().into()]).unwrap();
        self.redo(&r.hit);
    }
    fn mv(&self, from: &str, to: &str) {
        fs::create_dir_all(self.root.join(to).parent().unwrap()).unwrap();
        fs::rename(self.root.join(from), self.root.join(to)).unwrap();
    }
}

/// 一張專輯只有幾首讀得到，其他的還在寫、或在別的磁碟上：更正留在歌比較多的那邊，全部讀到之後還是一張。
#[test]
fn an_album_read_in_two_steps_keeps_its_edits() {
    let h = Home::new();
    let list: [Song; 5] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("甲/03.mp3", BIG5, ["外婆", "周杰倫", "七里香"]), ("甲/04.mp3", BIG5, ["將軍的故事", "周杰倫", "七里香"]),
                           ("乙/01.mp3", BIG5, ["擱淺的人魚", "周杰倫", "七里香"])];
    list.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    h.before(&list);
    h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
    let rule = Rule::parse(&json!({"rules": [{"f": "album", "op": "is", "v": garbled(BIG5, "七里香")}]})).unwrap();
    let smart = pl::create(&h.db(), "照專輯", Some(&rule), None).unwrap();
    let look = || h.rows("SELECT title||'｜'||n||'｜'||COALESCE(year,'') FROM albums WHERE n>0 ORDER BY key");
    let busy = list[1..].iter().map(|s| h.path(s.0)).collect::<Vec<_>>();
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.root.to_str().unwrap().into()], &Options { skip: &|p| busy.iter().any(|b| b == p), ..Default::default() }).unwrap();
    let odd = garbled(BIG5, "七里香");
    assert_eq!(look(), [format!("{odd}｜1｜"), format!("{odd}｜3｜2004"), "七里香｜1｜".into()]);
    assert_eq!(pl::tracks(&h.db(), smart).unwrap().unwrap(), [h.id("甲/01.mp3")], "已經換成對的，剩下的之後才讀得到");
    h.seen(None);
    assert_eq!(look(), ["七里香｜1｜", "七里香｜4｜2004"]);
    assert_eq!(pl::tracks(&h.db(), smart).unwrap().unwrap().len(), 5);
}

/// 認錯編碼的專輯名稱換成對的：用專輯記著的都要跟著換。同樣的動作在名稱一開始就正確的音樂庫做一次，結果要相同。
#[test]
fn everything_kept_by_album_follows_the_new_name() {
    type Steps = (&'static str, fn(&Home), fn(&Home));
    let list: [Song; 7] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("甲/03.mp3", BIG5, ["外婆", "周杰倫", "七里香"]), ("甲/04.mp3", BIG5, ["將軍的故事", "周杰倫", "七里香"]),
                           ("乙/01.mp3", BIG5, ["樹枝孤鳥", "伍佰", "樹枝孤鳥"]), ("乙/02.mp3", BIG5, ["夏夜晚風", "伍佰", "樹枝孤鳥"]), ("丙/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"])];
    const JOIN: fn(&Home) = |h| {
        let two = [h.album("甲/01.mp3"), h.album("乙/01.mp3")];
        h.change("album", &two[..1], json!({"year": 2004}));
        h.change("album", &two[1..], json!({"year": 1998, "label": "魔岩"}));
        let hit = rondo_core::tidy::join(&mut h.db(), &two).unwrap();
        h.redo(&hit);
    };
    let all: [Steps; 10] = [
        ("智慧清單", |h| {
            let name = |p: &str, col: &str| h.one::<String>(&format!("SELECT {col} FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.path='{}'", h.path(p)));
            let (album, genre) = (name("甲/01.mp3", "a.title"), name("甲/01.mp3", "f.tags->>'$.genre'"));
            for (f, v) in [("album", album), ("genre", genre)] {
                for op in ["is", "not", "has", "hasnt"] {
                    let rule = Rule::parse(&json!({"rules": [{"f": f, "op": op, "v": v}, {"f": "year", "op": "le", "v": 3000}], "all": false, "sort": "title"})).unwrap();
                    pl::create(&h.db(), &format!("{f} {op}"), Some(&rule), None).unwrap();
                }
            }
        }, |_| ()),
        ("合成一張，再拆開", JOIN, |h| {
            let hit = rondo_core::tidy::part(&mut h.db(), h.album("甲/01.mp3")).unwrap();
            h.redo(&hit);
        }),
        ("合成一張，還沒拆開", JOIN, |h| {
            h.mv("乙/02.mp3", "乙/2.mp3");
            h.seen(None);
        }),
        ("合成一張，有一首自己改過專輯名稱", |h| {
            h.change("track", &[h.id("甲/04.mp3")], json!({"album": "七里香"}));
            JOIN(h);
        }, |_| ()),
        ("分兩次搬", |h| {
            h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
            ["1", "2", "3"].iter().for_each(|i| h.mv(&format!("甲/0{i}.mp3"), &format!("丁/0{i}.mp3")));
            h.seen(Some(&["甲", "丁"]));
        }, |h| {
            h.mv("甲/04.mp3", "丁/04.mp3");
            h.seen(None);
        }),
        ("更新的同時搬走一半", |h| {
            h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
            ["1", "2", "3"].iter().for_each(|i| h.mv(&format!("甲/0{i}.mp3"), &format!("丁/0{i}.mp3")));
        }, |_| ()),
        ("整張併進別張，再復原兩次", |h| {
            h.change("album", &[h.album("乙/01.mp3")], json!({"year": 1998}));
            h.mv("乙/01.mp3", "甲/11.mp3");
            h.mv("乙/02.mp3", "甲/12.mp3");
            h.seen(Some(&["甲", "乙"]));
            let to: String = h.one(&format!("SELECT title FROM albums WHERE id={}", h.album("甲/01.mp3")));
            h.change("track", &[h.id("甲/11.mp3"), h.id("甲/12.mp3")], json!({"album": to}));
        }, |h| {
            h.undo();
            h.undo();
        }),
        ("有一首本來在別張，再復原", |h| {
            h.change("track", &[h.id("甲/04.mp3")], json!({"album": "新專輯"}));
            h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
            h.change("track", &["甲/01.mp3", "甲/02.mp3", "甲/03.mp3", "甲/04.mp3"].map(|p| h.id(p)), json!({"album": "改過的"}));
        }, |h| h.undo()),
        ("有一首本來在別張，全部改成正確的名稱，再復原", |h| {
            h.change("track", &[h.id("甲/04.mp3")], json!({"album": "新專輯"}));
            h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
            h.change("track", &["甲/01.mp3", "甲/02.mp3", "甲/03.mp3", "甲/04.mp3"].map(|p| h.id(p)), json!({"album": "七里香"}));
        }, |h| h.undo()),
        ("忽略的建議", |h| {
            for key in h.rows("SELECT key FROM albums WHERE n>0") {
                rondo_core::tidy::skip(&h.db(), "cover", &key, true).unwrap();
            }
        }, |_| ()),
    ];
    let mut bad = Vec::new();
    for (name, first, then) in all {
        let [old, new] = [true, false].map(|odd| {
            let h = Home::new();
            for s in &list {
                h.mp3(s);
                let (p, e, t) = s;
                let tag = common::id3(0, &["title", "artist", "album", "genre"].iter().zip([t[0], t[1], t[2], if *e == BIG5 { "國語流行" } else { "アニメ" }]).map(|(k, v)| (*k, bytes(e, v))).collect::<Vec<_>>());
                fs::write(h.root.join(p), common::mp3(&tag, b"")).unwrap();
            }
            h.seen(None);
            if odd {
                for (genre, e) in [("國語流行", BIG5), ("アニメ", SHIFT_JIS)] {
                    h.db().execute("UPDATE files SET tags=json_set(tags,'$.genre',?) WHERE tags->>'$.genre'=?", [&garbled(e, genre), genre]).unwrap();
                }
                h.before(&list);
            }
            first(&h);
            // 更新：讀錯的重讀一次
            h.seen(None);
            then(&h);
            let cut = h.root.to_str().unwrap().chars().count() + 2;
            let mut out = h.rows(&format!("SELECT substr(t.path,{cut})||'｜'||t.title||'｜'||t.artist||'｜'||a.title||'｜'||COALESCE(a.year,'')||'｜'||COALESCE(a.label,'')||'｜'||a.n FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.path"));
            for id in lib::ids(&h.db(), "SELECT id FROM pl_list ORDER BY id", vec![]).unwrap() {
                out.push(format!("{}：{:?}", h.one::<String>(&format!("SELECT name FROM pl_list WHERE id={id}")), pl::tracks(&h.db(), id).unwrap().unwrap()));
            }
            out.push(format!("沒有封面的建議：{}", rondo_core::tidy::report(&h.db(), false).unwrap()["cover"].as_array().unwrap().len()));
            assert!(!h.seen(None).changed(), "{name}");
            out
        });
        bad.extend((old != new).then(|| format!("{name}\n  更新後　　　{old:?}\n  一開始就正確{new:?}")));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 一張專輯一半是亂碼、一半讀得對，使用者自己合成一張、改過、貼了標籤。不管先選哪一張、有沒有連第三張一起合：讀對之後還是同一張，改過的都在。
#[test]
fn halves_joined_by_hand_keep_their_edits() {
    let odd: [Song; 2] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"])];
    let fine = [("甲/03.mp3", "外婆", "七里香"), ("甲/04.mp3", "將軍", "七里香"), ("甲/05.mp3", "擱淺", "七里香"), ("乙/01.mp3", "安靜", "范特西"), ("乙/02.mp3", "簡單愛", "范特西")];
    let (bad, good, other) = ("甲/01.mp3", "甲/03.mp3", "乙/01.mp3");
    let mut wrong = Vec::new();
    // 合起來的（先選的在前）、之後那一張有幾首、其他還有哪些
    for (join, n, rest) in [(&[bad, good][..], 5, &["范特西｜｜｜2"][..]), (&[good, bad], 5, &["范特西｜｜｜2"]), (&[bad, other], 7, &[]), (&[bad, good, other], 7, &[]), (&[good, bad, other], 7, &[]), (&[other, bad, good], 7, &[]), (&[other, bad], 4, &["七里香｜｜｜3"])] {
        let h = Home::new();
        odd.iter().for_each(|s| h.mp3(s));
        for (p, title, album) in fine {
            fs::create_dir_all(h.root.join(p).parent().unwrap()).unwrap();
            fs::write(h.root.join(p), common::mp3(&common::id3(3, &[("title", title.into()), ("artist", "周杰倫".into()), ("album", album.into())]), b"")).unwrap();
        }
        h.seen(None);
        h.before(&odd);
        let ids: Vec<i64> = join.iter().map(|p| h.album(p)).collect();
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), join.len(), "合之前是分開的");
        let hit = rondo_core::tidy::join(&mut h.db(), &ids).unwrap();
        h.redo(&hit);
        let id = h.album(join[0]);
        h.change("album", &[id], json!({"title": "珍藏", "year": 2004, "label": "阿爾發"}));
        let t = pl::make_tag(&h.db(), "常聽").unwrap();
        pl::set_tag(&h.db(), t, "album", &[id], true).unwrap();
        for step in ["更新後", "再掃一次"] {
            h.seen(None);
            let mut got = h.rows("SELECT title||'｜'||COALESCE(year,'')||'｜'||COALESCE(label,'')||'｜'||n FROM albums WHERE n>0 ORDER BY year IS NULL,title");
            got.push(format!("標籤 {}", pl::tag_tracks(&h.db(), t).unwrap().unwrap().len()));
            let want: Vec<String> = [&format!("珍藏｜2004｜阿爾發｜{n}")[..]].iter().chain(rest).map(|s| s.to_string()).chain([format!("標籤 {n}")]).collect();
            if got != want {
                wrong.push(format!("{join:?} {step}：{got:?}，應該是 {want:?}"));
            }
        }
        assert!(!h.seen(None).changed());
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 一張專輯一半是亂碼、一半讀得對，兩半各自改過：其實是同一張，同一項留比較晚改的。亂碼那半已經合到別張去的，它藏著的更正不能跑到讀得對的那半。
#[test]
fn halves_edited_apart_keep_the_later_edit() {
    let odd: [Song; 2] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"])];
    let fine = [("甲/03.mp3", "外婆", "七里香"), ("甲/04.mp3", "將軍", "七里香"), ("乙/01.mp3", "安靜", "范特西")];
    let (bad, good, other) = ("甲/01.mp3", "甲/03.mp3", "乙/01.mp3");
    for (what, hide) in [("亂碼那半後改", false), ("讀得對的那半後改", false), ("亂碼那半合到別張", true)] {
        let h = Home::new();
        odd.iter().for_each(|s| h.mp3(s));
        for (p, title, album) in fine {
            fs::create_dir_all(h.root.join(p).parent().unwrap()).unwrap();
            fs::write(h.root.join(p), common::mp3(&common::id3(3, &[("title", title.into()), ("artist", "周杰倫".into()), ("album", album.into())]), b"")).unwrap();
        }
        h.seen(None);
        h.before(&odd);
        let year = |p: &str, set: serde_json::Value| h.change("album", &[h.album(p)], set);
        if hide {
            year(bad, json!({"title": "藏起來的", "year": 2001}));
            let hit = rondo_core::tidy::join(&mut h.db(), &[h.album(other), h.album(bad)]).unwrap();
            h.redo(&hit);
        } else {
            let two = [(bad, json!({"year": 2001, "label": "牌"})), (good, json!({"year": 2004}))];
            let last = usize::from(what.starts_with("讀得對"));
            year(two[1 - last].0, two[1 - last].1.clone());
            h.db().execute("UPDATE lb_edit SET at=at-60", []).unwrap();
            year(two[last].0, two[last].1.clone());
        }
        h.seen(None);
        let look = || h.rows("SELECT title||'｜'||COALESCE(year,'')||'｜'||COALESCE(label,'')||'｜'||n FROM albums WHERE n>0 ORDER BY title");
        let want: &[&str] = match what { "亂碼那半後改" => &["七里香｜2001｜牌｜4", "范特西｜｜｜1"], "讀得對的那半後改" => &["七里香｜2004｜牌｜4", "范特西｜｜｜1"], _ => &["七里香｜｜｜2", "范特西｜｜｜3"] };
        assert_eq!(look(), want, "{what}");
        // 整個重建也一樣，不是只有畫面沒更新
        lib::rebuild(&mut h.db(), &[h.root.to_str().unwrap().into()]).unwrap();
        assert_eq!(look(), want, "{what}：重建之後");
    }
}

/// 用名字記的資料：調過的歌詞時間、人名的更正、人的標籤。更新的時候檔案不在，之後才放回來的也要跟著。
#[test]
fn misread_files_that_were_away_keep_what_is_kept_by_name() {
    let list: [Song; 5] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("乙/01.mp3", BIG5, ["樹枝孤鳥", "伍佰", "樹枝孤鳥"]), ("乙/02.mp3", BIG5, ["夏夜晚風", "伍佰", "樹枝孤鳥"]),
                           ("丙/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"])];
    // 放回原處、整張放到別的地方；完整掃描才看到、或監看先看到
    for (to, full) in [("乙", true), ("乙", false), ("放回來", true), ("放回來", false)] {
        let h = Home::new();
        list.iter().for_each(|s| h.mp3(s));
        h.seen(None);
        h.before(&list);
        let ids = list.map(|s| h.id(s.0));
        let who = |i: i64| h.one::<i64>(&format!("SELECT person_id FROM credits WHERE track_id={i}"));
        h.edit("person", who(ids[2]), json!({"name": "Wu Bai"}));
        let tag = pl::make_tag(&h.db(), "男").unwrap();
        pl::set_tag(&h.db(), tag, "person", &[who(ids[2])], true).unwrap();
        ids.iter().for_each(|i| drop(h.lyrics(*i, Some("shift"))));
        // 選過歌詞之後才更正歌名：復原時要找得回來
        h.lyrics(ids[0], Some("lyrics"));
        h.edit("track", ids[0], json!({"title": "改過的"}));
        let away = h._tmp.path().join("外面");
        fs::rename(h.root.join("乙"), &away).unwrap();
        h.seen(Some(&["乙"]));
        // 換新版：在的都重讀了
        h.seen(None);
        assert_eq!(h.songs(), ["プラチナ／坂本真綾／シングルコレクション", "改過的／周杰倫／七里香", "藉口／周杰倫／七里香"]);
        fs::rename(&away, h.root.join(to)).unwrap();
        if !full {
            h.seen(Some(&[to]));
        }
        h.seen(None);
        rondo_core::upkeep::rekey(&h.db()).unwrap();
        pl::relink(&h.db()).unwrap();
        assert_eq!([format!("{to}/01.mp3"), format!("{to}/02.mp3")].map(|p| h.id(&p)), ids[2..4], "{to} {full}");
        let songs = h.songs();
        assert!(["樹枝孤鳥／Wu Bai／樹枝孤鳥", "夏夜晚風／Wu Bai／樹枝孤鳥"].iter().all(|s| songs.contains(&s.to_string())), "{to} {full}：{songs:?}");
        h.edit("track", ids[0], json!({"title": null}));
        assert_eq!((h.title("甲/01.mp3"), h.found(ids[0], "lyrics")), ("我的地盤".to_string(), true));
        assert_eq!(ids.map(|i| h.found(i, "shift")), [true; 5], "{to} {full}：{:?}", h.rows("SELECT key FROM x_item"));
        assert_eq!(pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), 2, "{to} {full}");
        assert!(!h.seen(None).changed());
    }
}

/// 換了磁碟：更新時舊的已經不在，先加入複製過去的那一份，再拿掉舊的。
#[test]
fn a_replaced_disk_keeps_what_is_kept_by_name() {
    let h = Home::new();
    let list: [Song; 4] = [("甲/01.mp3", BIG5, ["我的地盤", "周杰倫", "七里香"]), ("甲/02.mp3", BIG5, ["藉口", "周杰倫", "七里香"]), ("乙/01.mp3", BIG5, ["樹枝孤鳥", "伍佰", "樹枝孤鳥"]), ("丙/01.mp3", SHIFT_JIS, ["プラチナ", "坂本真綾", "シングルコレクション"])];
    list.iter().for_each(|s| h.mp3(s));
    h.seen(None);
    h.before(&list);
    let ids = list.map(|s| h.id(s.0));
    let who = |i: i64| h.one::<i64>(&format!("SELECT person_id FROM credits WHERE track_id={i}"));
    h.edit("person", who(ids[0]), json!({"name": "Jay"}));
    h.change("album", &[h.album("甲/01.mp3")], json!({"year": 2004}));
    let tag = pl::make_tag(&h.db(), "男").unwrap();
    pl::set_tag(&h.db(), tag, "person", &[who(ids[0]), who(ids[2])], true).unwrap();
    let rule = Rule::parse(&json!({"rules": [{"f": "album", "op": "is", "v": garbled(BIG5, "七里香")}]})).unwrap();
    let smart = pl::create(&h.db(), "照專輯", Some(&rule), None).unwrap();
    for i in ids {
        h.lyrics(i, Some("shift"));
        lib::like(&h.db(), i, true).unwrap();
    }
    let (old, new) = (h.root.to_str().unwrap().to_string(), h._tmp.path().join("新碟"));
    fs::rename(&h.root, &new).unwrap();
    let new = new.to_str().unwrap().to_string();
    for roots in [&[old, new.clone()][..], &[new]] {
        sync::scan(&h.data.join("library.db"), &h.data.join("covers"), roots, &Options::default()).unwrap();
        pl::relink(&h.db()).unwrap();
    }
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.rows("SELECT t.id||t.title||'／'||t.artist||'／'||a.title||COALESCE(a.year,'') FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.id"), {
        let mut v = [(ids[0], "我的地盤／Jay／七里香2004"), (ids[1], "藉口／Jay／七里香2004"), (ids[2], "樹枝孤鳥／伍佰／樹枝孤鳥"), (ids[3], "プラチナ／坂本真綾／シングルコレクション")];
        v.sort();
        v.map(|(i, s)| format!("{i}{s}"))
    });
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), pl::tag_tracks(&h.db(), tag).unwrap().unwrap().len(), pl::tracks(&h.db(), smart).unwrap().unwrap().len()), (4, 3, 2));
    assert_eq!(ids.map(|i| h.found(i, "shift")), [true; 4], "{:?}", h.rows("SELECT key FROM x_item"));
}

// ---------- 0.8.0 以前只讀到一部分的 ----------

type Tags = serde_json::Map<String, serde_json::Value>;

/// 每個檔案存著的內容。
fn stored(db: &Connection) -> Vec<(String, Tags)> {
    db.prepare("SELECT path,tags FROM files ORDER BY path").unwrap().query_map([], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).unwrap().map(Result::unwrap).collect()
}

impl Home {
    /// 資料庫改成 0.8.0 寫的：`old` 把現在讀到的換成那時候的樣子，也沒有讀過的記號。
    fn rewind(&self, old: impl Fn(&str, &mut Tags)) {
        let db = self.db();
        for (path, mut t) in stored(&db) {
            let now = t.clone();
            old(&path, &mut t);
            if t != now {
                db.execute("UPDATE files SET tags=? WHERE path=?", rusqlite::params![json!(t).to_string(), path]).unwrap();
            }
        }
        db.execute("DELETE FROM kv WHERE k='lb_more1'", []).unwrap();
        self.again();
    }
    fn m4a(&self, p: &str, sec: u32, title: &str, album: &str, more: &[(&str, &str)]) {
        let to = self.root.join(p);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::write(to, common::m4a(sec, &[&[("\u{a9}nam", title), ("\u{a9}alb", album)], more].concat())).unwrap();
    }
}

/// 自訂欄位那時候一項都不讀。
fn no_custom_fields(path: &str, t: &mut Tags) {
    if path.ends_with(".m4a") {
        t.retain(|k, _| !["lyricist", "arranger", "label", "catalog", "isrc", "mb_album", "mb_artist", "mb_track"].contains(&k.as_str()));
    }
    if path.ends_with("只有自訂.m4a") {
        t.remove("artist");
    }
}

/// 更新後補上 M4A 的作詞、編曲、廠牌與編號：歌名、演出者、專輯都不變，使用者自己的資料一筆不少，自己填過的照自己填的。
#[test]
fn m4a_fields_are_added_and_nothing_else_changes() {
    let h = Home::new();
    let (who, id) = (("\u{a9}ART", "東山奈央"), "11111111-1111-4111-8111-111111111111");
    h.m4a("甲/01.m4a", 200, "一", "彩色", &[who, ("----:LYRICIST", "畑亜貴"), ("----:ARRANGER", "川田瑠夏"), ("----:LABEL", "廠牌"), ("----:CATALOGNUMBER", "ABCD-1234"), ("----:MusicBrainz Album Id", id)]);
    h.m4a("甲/02.m4a", 210, "二", "彩色", &[who, ("----:LYRICIST", "畑亜貴"), ("----:LYRICIST", "東山奈央")]);
    h.m4a("甲/03.m4a", 220, "三", "彩色", &[who]);
    h.m4a("乙/01.m4a", 230, "四", "別張", &[who, ("\u{a9}pub", "檔案寫的廠牌")]);
    h.m4a("丙/只有自訂.m4a", 240, "五", "合唱", &[("----:ARTIST", "東山奈央"), ("----:ARTIST", "小倉唯")]);
    h.song("丁/01.wav", "六", "畑亜貴", "自己唱", 1.2);
    h.seen(None);
    let right = stored(&h.db());
    h.rewind(no_custom_fields);
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM credits WHERE role<>'artist'"), h.one::<i64>("SELECT COUNT(label)+COUNT(catalog) FROM albums")), (0, 0));

    let (list, tag) = h.use_all();
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    let person = |name: &str| h.one::<i64>(&format!("SELECT id FROM people WHERE name='{name}' AND n>0"));
    let (first, other) = (album("甲/01.m4a"), album("乙/01.m4a"));
    pl::set_tag(&h.db(), tag, "album", &[first], true).unwrap();
    pl::set_tag(&h.db(), tag, "person", &[person("畑亜貴")], true).unwrap();
    // 以前讀不到，所以自己填過的作詞與廠牌
    h.edit("track", h.id("甲/02.m4a"), json!({"title": "二（我改的）", "lyricist": [{"name": "我填的作詞"}]}));
    h.edit("album", other, json!({"label": "我填的廠牌"}));
    h.edit("person", person("東山奈央"), json!({"name": "NAO"}));
    let batch = edit::change(&mut h.db(), "album", &[first], json!({"title": "彩色（我改的）", "year": 2018}).as_object().unwrap()).unwrap().1.unwrap();
    h.again();
    h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','x','user' FROM albums WHERE id=?", [first]).unwrap();
    let songs = ["甲/01.m4a", "甲/02.m4a", "甲/03.m4a", "乙/01.m4a", "丙/只有自訂.m4a", "丁/01.wav"];
    let ids = songs.map(|p| h.id(p));
    for (id, k) in ids.iter().flat_map(|id| ["shift", "lyrics"].map(|k| (*id, k))) {
        h.lyrics(id, Some(k));
    }
    let kept = || (h.mine(), h.rows("SELECT id||path||size||mtime||added FROM files ORDER BY id"), h.rows("SELECT t.id||t.title||a.id||a.key||a.title||COALESCE(a.year,'') FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.id"),
                      h.rows("SELECT kind||key||field||value FROM lb_edit ORDER BY 1"), h.rows("SELECT kind||key FROM pl_tagged ORDER BY 1"), pl::tracks(&h.db(), list).unwrap());
    let (was, shown) = (kept(), h.songs());
    let sound = songs.map(|p| fs::read(h.root.join(p)).unwrap());

    let early = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    let untouched = || if cfg!(unix) { songs.iter().for_each(|p| fs::File::open(h.root.join(p)).unwrap().set_times(fs::FileTimes::new().set_accessed(early)).unwrap()) };
    let opened = || songs.iter().filter(|p| fs::metadata(h.root.join(p)).unwrap().accessed().unwrap() != early).copied().collect::<Vec<_>>();
    // 磁碟不在時什麼都不動，也不算讀過
    let off = h.root.with_extension("off");
    fs::rename(&h.root, &off).unwrap();
    h.seen(None);
    fs::rename(&off, &h.root).unwrap();
    assert_eq!(kept(), was);
    untouched();
    let s = h.seen(None);
    assert!(s.changed() && (s.added, s.moved, s.removed) == (0, 0, 0), "{s:?}");
    if cfg!(unix) {
        assert_eq!(opened(), songs[..5], "只打開 M4A");
    }
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    pl::relink(&h.db()).unwrap();

    assert_eq!(kept(), was);
    // 以前看不到演出者的那一首現在有了，其他的畫面上都一樣
    assert!(shown.contains(&"五／／合唱".into()), "{shown:?}");
    assert_eq!(h.songs(), shown.iter().map(|s| s.replace("五／／合唱", "五／NAO, 小倉唯／合唱")).collect::<Vec<_>>());
    assert_eq!(stored(&h.db()), right);
    assert_eq!(h.rows("SELECT t.path||c.role||p.name FROM credits c JOIN tracks t ON t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE c.role<>'artist' ORDER BY t.id,c.role").iter().map(|x| x.rsplit(['/', '\\']).next().unwrap().to_string()).collect::<Vec<_>>(),
        ["01.m4aarranger川田瑠夏", "01.m4alyricist畑亜貴", "02.m4alyricist我填的作詞"]);
    assert_eq!(h.rows("SELECT title||COALESCE(label,'')||COALESCE(catalog,'') FROM albums WHERE n>0 ORDER BY 1"), ["別張我填的廠牌", "合唱", "彩色（我改的）廠牌ABCD-1234", "自己唱"]);
    assert_eq!(ids.map(|id| (h.found(id, "shift"), h.found(id, "lyrics"))), [(true, true); 6]);
    assert_eq!(songs.map(|p| fs::read(h.root.join(p)).unwrap()), sound);

    // 只讀一次；沒有這些欄位的也不再打開
    untouched();
    assert!(!h.seen(None).changed());
    if cfg!(unix) {
        assert_eq!(opened(), [""; 0]);
    }
    // 以前做的更正還復原得了
    let r = rondo_core::undo::run(&mut h.db(), batch, &[h.root.to_str().unwrap().into()]).unwrap();
    assert_eq!((r.done, r.skipped), (1, 0));
    h.again();
    assert_eq!(h.rows(&format!("SELECT title||COALESCE(year,'')||label FROM albums WHERE id={first}")), ["彩色廠牌"]);
}

/// 更新的同時 M4A 也改了名、搬了家、不見之後又放回來：一樣認得是同一首。
#[test]
fn m4a_files_are_recognised_after_a_move() {
    let h = Home::new();
    let old = ["甲/01.m4a", "甲/02.m4a", "甲/03.m4a"];
    for (i, p) in old.iter().enumerate() {
        // 第一、三首沒有寫演出者：線索不齊，要照以前的方法讀出一樣的內容才認得
        let who = if i == 1 { "\u{a9}ART" } else { "\u{a9}wrt" };
        h.m4a(p, 200 + i as u32, ["一", "二", "三"][i], "彩色", &[(who, "東山奈央"), ("----:LYRICIST", "畑亜貴"), ("----:LABEL", &"廠牌".repeat(i + 1))]);
    }
    h.song("乙/01.wav", "四", "別人", "別張", 1.2);
    h.seen(None);
    let right: Vec<Tags> = stored(&h.db()).into_iter().map(|x| x.1).filter(|t| t["album"] == "彩色").collect();
    h.rewind(no_custom_fields);
    h.use_all();
    let ids = old.map(|p| h.id(p));
    ids.iter().for_each(|id| drop(h.lyrics(*id, Some("lyrics"))));
    let away = h._tmp.path().join("外面.m4a");
    fs::rename(h.root.join(old[2]), &away).unwrap();
    h.seen(Some(&[old[2]]));
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), 1);
    // 那一次只看有變動的資料夾，其他的還沒重讀
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM files WHERE tags LIKE '%畑亜貴%'"), 0);
    let to = ["甲/新的名稱.m4a", "別處/換了.m4a", "放回來/三.m4a"];
    ["別處", "放回來"].iter().for_each(|d| fs::create_dir_all(h.root.join(d)).unwrap());
    fs::rename(h.root.join(old[0]), h.root.join(to[0])).unwrap();
    fs::rename(h.root.join(old[1]), h.root.join(to[1])).unwrap();
    fs::rename(&away, h.root.join(to[2])).unwrap();
    let s = h.seen(None);
    assert_eq!((s.removed, to.map(|p| h.id(p))), (0, ids));
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!((lib::track_ids(&h.db(), "liked").unwrap().len(), ids.map(|id| h.found(id, "lyrics"))), (4, [true; 3]));
    let now = to.map(|p| stored(&h.db()).into_iter().find(|x| x.0 == h.path(p)).unwrap().1);
    assert_eq!(now.to_vec(), right);
}

/// 好幾個值那時候沒有拆開。
fn glued(path: &str, t: &mut Tags) {
    if !path.ends_with(".wv") && !path.ends_with(".ape") {
        return;
    }
    let all: Vec<String> = t["artist"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().into()).collect();
    t.insert("artist".into(), json!([all.join("\0")]));
    for (k, now, was) in [("album", "專輯", "專輯\0別名"), ("genre", "Anime", "Anime\0J-Pop")] {
        if t.get(k) == Some(&json!(now)) {
            t.insert(k.into(), json!(was));
        }
    }
}

/// APE、WavPack 的好幾個演出者更新後拆開：只重讀看得到黏在一起的，使用者自己的資料一筆不少；同時改了檔名、搬了家的也一樣。
#[test]
fn glued_values_are_split_and_everything_follows() {
    let h = Home::new();
    let put = |p: &str, sec: u32, title: &str, artist: &str, more: &[(&str, &str)]| {
        let tags: Vec<(&str, &[u8])> = [&[("Title", title), ("Artist", artist)], more].concat().into_iter().map(|(k, v)| (k, v.as_bytes())).collect();
        fs::create_dir_all(h.root.join(p).parent().unwrap()).unwrap();
        fs::write(h.root.join(p), common::lossless(p.rsplit_once('.').unwrap().1, sec, &tags)).unwrap();
    };
    let (two, more) = ("東山奈央\0小倉唯", [("Album", "專輯\0別名"), ("Genre", "Anime\0J-Pop")]);
    put("甲/01.wv", 200, "一", two, &more);
    put("甲/02.ape", 210, "二", two, &more);
    put("乙/03.wv", 220, "三", two, &[]);
    put("丙/04.wv", 230, "四", two, &[]);
    put("丁/05.wv", 240, "五", "東山奈央", &[("Album", "別張")]);
    h.seen(None);
    let right = stored(&h.db());
    h.rewind(glued);
    assert_eq!(h.songs(), ["五／東山奈央／別張", "四／東山奈央\0小倉唯／丙", "三／東山奈央\0小倉唯／乙", "一／東山奈央\0小倉唯／專輯\0別名", "二／東山奈央\0小倉唯／專輯\0別名"]);

    let (list, tag) = h.use_all();
    let album = |p: &str| h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(p)));
    let first = album("甲/01.wv");
    pl::set_tag(&h.db(), tag, "album", &[first], true).unwrap();
    h.edit("album", first, json!({"title": "我改的專輯", "year": 2018}));
    h.edit("track", h.id("甲/02.ape"), json!({"title": "二（我改的）"}));
    let ids = ["甲/01.wv", "甲/02.ape", "乙/03.wv", "丙/04.wv"].map(|p| h.id(p));
    for (id, k) in ids.iter().flat_map(|id| ["shift", "lyrics"].map(|k| (*id, k))) {
        h.lyrics(id, Some(k));
    }
    let was = h.mine();
    fs::create_dir(h.root.join("別處")).unwrap();
    fs::rename(h.root.join("乙/03.wv"), h.root.join("別處/搬走.wv")).unwrap();
    // 這一首連修改時間也變了
    fs::rename(h.root.join("丙/04.wv"), h.root.join("別處/換了.wv")).unwrap();
    fs::File::options().write(true).open(h.root.join("別處/換了.wv")).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000)).unwrap();
    // 沒有黏在一起的不打開：內容換了、大小時間沒變，看不出來才對
    let still = h.root.join("丁/05.wv");
    let at = fs::metadata(&still).unwrap().modified().unwrap();
    put("丁/05.wv", 240, "不", "東山奈央", &[("Album", "別張")]);
    fs::File::options().write(true).open(&still).unwrap().set_modified(at).unwrap();

    let s = h.seen(None);
    assert_eq!((s.added, s.removed, h.id("別處/搬走.wv"), h.id("別處/換了.wv")), (0, 0, ids[2], ids[3]), "{s:?}");
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    pl::relink(&h.db()).unwrap();
    assert_eq!(h.songs(), ["五／東山奈央／別張", "四／東山奈央, 小倉唯／別處", "三／東山奈央, 小倉唯／別處", "一／東山奈央, 小倉唯／我改的專輯", "二（我改的）／東山奈央, 小倉唯／我改的專輯"]);
    let moved = |x: &str| x.replace(&h.path("丙/04.wv"), &h.path("別處/換了.wv")).replace(&h.path("乙/03.wv"), &h.path("別處/搬走.wv"));
    let mut want: Vec<String> = was.iter().map(|x| moved(x)).collect();
    want.sort();
    assert_eq!(h.mine(), want);
    assert_eq!((album("甲/01.wv"), h.one::<i64>(&format!("SELECT year FROM albums WHERE id={first}")), pl::tracks(&h.db(), list).unwrap().unwrap().len()), (first, 2018, 5));
    assert_eq!(h.rows("SELECT a.title FROM pl_tagged k JOIN albums a ON a.key=k.key AND a.n=2 WHERE k.kind='album'"), ["我改的專輯"]);
    assert_eq!(ids.map(|id| (h.found(id, "shift"), h.found(id, "lyrics"))), [(true, true); 4], "選過的歌詞用演出者當鍵，要跟著");
    let mut want: Vec<(String, Tags)> = right.into_iter().map(|(p, t)| (moved(&p), t)).collect();
    want.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(stored(&h.db()), want);
    assert!(!h.seen(None).changed());
}

/// 好幾個演出者、又有一項寫壞的（0.8.0 存的已經是拆開的）：更新的同時改了檔名，一樣認得是同一首。
#[test]
fn torn_files_with_many_artists_are_recognised_after_a_rename() {
    let o = Old(Home::new());
    let h = &o.0;
    let (from, to) = (["甲/01.wv", "甲/02.ape"], ["甲/新的名稱.wv", "甲/另一個.ape"]);
    from.iter().for_each(|p| o.torn(p, 200, &[("Title", "一"), ("Artist", "東山奈央\0小倉唯"), ("Album", "彩色")]));
    h.song("乙/03.wav", "三", "別人", "別張", 1.2);
    h.seen(None);
    o.untorn(&from);
    h.again();
    let ids = from.map(|p| h.id(p));
    h.use_all();
    from.iter().zip(to).for_each(|(a, z)| fs::rename(h.root.join(a), h.root.join(z)).unwrap());
    let s = h.seen(None);
    assert_eq!((s.moved, s.removed, to.map(|p| h.id(p))), (2, 0, ids), "{s:?}");
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.songs()[1..], ["一／東山奈央, 小倉唯／彩色", "一／東山奈央, 小倉唯／彩色"]);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path"), 3);
}

/// 0.10 把英文曲名旁邊只有幾個日文符號的 Shift_JIS 當成西歐文字存起來：更新後自己重讀，最愛、次數與更正都在。
#[test]
fn symbols_beside_english_are_read_again() {
    let h = Home::new();
    let discs: [Disc; 5] = [
        ("甲", SHIFT_JIS, "TM NETWORK", "BEST　OF　TM", &["GET　WILD", "SELF　CONTROL", "LOVE TRAIN"]), ("乙", SHIFT_JIS, "Aimer", "Brave Shine", &["Brave Shine", "Brave Shine＜TV size＞", "Brave Shine【instrumental】"]),
        ("丙", SHIFT_JIS, "KONAMI", "GRADIUSⅡ", &["OPENING", "STAGEⅠ", "BGM①", "STAGE１"]), ("丁", SHIFT_JIS, "Various", "Hits", &["TOKYOﾅｲﾄ", "OPﾃｰﾏ", "PARTYﾀｲﾑ"]), ("戊", WINDOWS_1252, "Björk", "Début", &["Jóga", "Mötley", "Café"]),
    ];
    h.sheets(&discs);
    let right = h.songs();
    assert!(right.contains(&"GET　WILD／TM NETWORK／BEST　OF　TM".into()) && right.contains(&"Brave Shine＜TV size＞／Aimer／Brave Shine".into()) && right.contains(&"Jóga／Björk／Début".into()), "{right:?}");
    // 換成 0.10 存的樣子
    let db = h.db();
    let turn = |s: &str| WINDOWS_1252.decode(&bytes(SHIFT_JIS, s)).0.replace(|c: char| c.is_control(), "");
    let look = |t: &str| -> String {
        let mut v: serde_json::Value = serde_json::from_str(t).unwrap();
        if v["artist"][0] != "Björk" {
            for k in ["title", "album"] { v[k] = json!(turn(v[k].as_str().unwrap())); }
        }
        lib::dumps(&v)
    };
    for (id, p, t) in db.prepare("SELECT id,path,tags FROM files").unwrap().query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>() {
        let long = fs::metadata(rondo_core::cue::real(&p)).unwrap().len() as i64;
        db.execute("UPDATE files SET tags=?,size=? WHERE id=?", rusqlite::params![look(&t), rondo_core::cue::size(long, &look(&t)), id]).unwrap();
    }
    for (f, v) in db.prepare("SELECT folder,val FROM lb_cue").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>() {
        let cuts: rondo_core::cue::Cuts = serde_json::from_str(&v).unwrap();
        let cuts: rondo_core::cue::Cuts = cuts.into_iter().map(|(n, l)| (n, l.into_iter().map(|(i, t)| (i, serde_json::from_str(&look(&t.to_string())).unwrap())).collect())).collect();
        db.execute("UPDATE lb_cue SET sig=rtrim(sig,'.'),val=? WHERE folder=?", [serde_json::to_string(&cuts).unwrap(), f]).unwrap();
    }
    h.again();
    let odd = h.songs();
    assert!(odd.contains(&"GET@WILD／TM NETWORK／BEST@OF@TM".into()) && odd.contains(&"TOKYOÅ²Ä／Various／Hits".into()), "{odd:?}");
    assert!(!h.differs(), "存著的還是照以前的，不會當成檔案變了");

    h.use_all();
    let id = |d: &str, n: usize| h.one::<i64>(&format!("SELECT id FROM files WHERE path='{}'", cue_part(&h.path(&format!("{d}/CDImage.wav")), n)));
    let album = h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", id("甲", 1)));
    h.edit("album", album, json!({"year": 1987}));
    h.lyrics(id("丁", 1), Some("shift"));
    let (was, ids) = (h.mine(), h.rows("SELECT id||path||mtime||added FROM files ORDER BY id"));
    let s = h.seen(None);
    assert_eq!((s.added, s.moved, s.removed), (0, 0, 0));
    rondo_core::upkeep::rekey(&h.db()).unwrap();
    assert_eq!(h.songs(), right);
    assert_eq!((h.mine(), h.rows("SELECT id||path||mtime||added FROM files ORDER BY id")), (was, ids), "最愛、次數、清單都在同一首");
    assert_eq!(h.one::<i64>(&format!("SELECT year FROM albums WHERE id={album} AND title='BEST　OF　TM'")), 1987);
    assert!(h.found(id("丁", 1), "shift"));
    assert!(!h.seen(None).changed() && !h.differs());
}
