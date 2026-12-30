//! 清單、智慧清單、標籤：檔案搬家、同名歌、超長清單，以及不動既有的資料。
use rondo_core::playlist::{self as pl, Add, Dup, Ghost};
use rondo_core::rule::{self, Rule};
use rondo_core::{library as lib, radio};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

struct Lib {
    db: Connection,
    _dir: tempfile::TempDir,
}

fn empty() -> Lib {
    let dir = tempfile::tempdir().unwrap();
    Lib { db: lib::connect(&dir.path().join("library.db")).unwrap(), _dir: dir }
}

impl Lib {
    fn put(&self, path: &str, size: i64, tags: Value) {
        self.db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,?)", params![path, size, tags.to_string(), lib::now()]).unwrap();
    }

    fn song(&self, path: &str, title: &str, artist: &str, album: &str, no: i64, dur: f64) {
        self.put(path, 1000 + (dur * 7.0) as i64, json!({"ok": true, "title": title, "artist": [artist], "album": album, "track": no, "dur": dur, "rate": 44100, "bits": 16}));
    }

    /// 檔案搬家：同一份內容換了路徑，資料庫裡是刪一筆、加一筆。
    fn mv(&self, from: &str, to: &str) {
        let (size, tags): (i64, String) = self.db.query_row("SELECT size,tags FROM files WHERE path=?", [from], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        self.rm(from);
        self.db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,?)", params![to, size, tags, lib::now()]).unwrap();
    }

    fn rm(&self, path: &str) {
        assert_eq!(self.db.execute("DELETE FROM files WHERE path=?", [path]).unwrap(), 1, "{path}");
    }

    fn scan(&mut self) {
        lib::rebuild(&mut self.db, &[]).unwrap();
        pl::relink(&self.db).unwrap();
    }

    fn id(&self, path: &str) -> i64 {
        self.db.query_row("SELECT id FROM tracks WHERE path=?", [path], |r| r.get(0)).unwrap_or_else(|_| panic!("{path}"))
    }

    fn list(&self, name: &str, paths: &[&str]) -> i64 {
        let l = pl::create(&self.db, name, None, None).unwrap();
        self.add(l, paths, Dup::All);
        l
    }

    fn add(&self, l: i64, paths: &[&str], dup: Dup) -> pl::Added {
        let what: Vec<Add> = paths.iter().map(|p| Add::Track(self.id(p))).collect();
        pl::add(&self.db, l, &what, dup).unwrap()
    }

    /// 清單目前的檔案；找不到的寫成「?曲名」。
    fn show(&self, l: i64) -> Vec<String> {
        let v = pl::view(&self.db, l).unwrap().unwrap();
        v["ids"].as_array().unwrap().iter().enumerate().map(|(n, i)| match i.as_i64().unwrap() {
            0 => format!("?{}", v["lost"][n.to_string()]["title"].as_str().unwrap()),
            i => self.db.query_row("SELECT path FROM tracks WHERE id=?", [i], |r| r.get(0)).unwrap(),
        }).collect()
    }

    fn items(&self, l: i64) -> Vec<i64> {
        serde_json::from_value(pl::view(&self.db, l).unwrap().unwrap()["items"].clone()).unwrap()
    }

    fn find(&self, rule: Value) -> Vec<String> {
        rule::run(&self.db, &Rule::parse(&rule).unwrap(), 0).unwrap().iter().map(|i| self.db.query_row("SELECT title FROM tracks WHERE id=?", [i], |r| r.get(0)).unwrap()).collect()
    }
}

fn small() -> Lib {
    let mut l = empty();
    for n in 1..=6 {
        l.song(&format!("/音樂/甲/0{n}.flac"), &format!("曲{n}"), "水樹奈々", "甲", n, 200.0 + n as f64);
    }
    l.scan();
    l
}

#[test]
fn edit_and_undo() {
    let l = small();
    let p = |n: i64| format!("/音樂/甲/0{n}.flac");
    let (a, b, c) = (p(1), p(2), p(3));
    let x = l.list("清單", &[&a, &b, &c]);
    assert_eq!(l.add(x, &[&b, &p(4)], Dup::Ask), pl::Added { added: 0, dups: 1 });
    assert_eq!(l.show(x).len(), 3, "先問過才加");
    assert_eq!(l.add(x, &[&b, &p(4), &p(4)], Dup::Skip), pl::Added { added: 1, dups: 2 });
    assert_eq!(l.add(x, &[&b], Dup::All), pl::Added { added: 1, dups: 1 });
    assert_eq!(l.show(x), [p(1), p(2), p(3), p(4), p(2)]);

    let i = l.items(x);
    assert_eq!(pl::place(&l.db, x, i[4]).unwrap(), Some(4), "第二次出現的那首");
    pl::reorder(&l.db, x, &[i[4], i[2]], Some(i[0])).unwrap();
    assert_eq!(l.show(x), [p(3), p(2), p(1), p(2), p(4)], "一起移動的保持原本的先後");
    pl::reorder(&l.db, x, &[i[2]], None).unwrap();
    pl::reorder(&l.db, x, &[i[4]], Some(i[4])).unwrap();
    assert_eq!(l.show(x), [p(2), p(1), p(2), p(4), p(3)]);
    assert!(pl::reorder(&l.db, x, &[i[0]], Some(999)).is_err());

    pl::remove(&l.db, x, &[i[1], i[0]], true).unwrap();
    assert_eq!(l.show(x), [p(2), p(4), p(3)]);
    pl::reorder(&l.db, x, &[i[2]], Some(i[4])).unwrap();
    pl::remove(&l.db, x, &[i[1], i[0]], false).unwrap();
    assert_eq!(l.show(x), [p(3), p(2), p(1), p(2), p(4)], "放回原處");

    // 別的清單的項目不受影響
    let y = l.list("另一份", &[&a]);
    pl::remove(&l.db, x, &l.items(y), true).unwrap();
    assert_eq!(l.show(y), [p(1)]);

    pl::delete(&l.db, x, true).unwrap();
    assert!(pl::view(&l.db, x).unwrap().is_none() && pl::tracks(&l.db, x).unwrap().is_none());
    assert_eq!(pl::trash(&l.db).unwrap()[0]["name"], "清單");
    pl::relink(&l.db).unwrap();
    pl::delete(&l.db, x, false).unwrap();
    assert_eq!(l.show(x).len(), 5);
    assert_eq!(pl::name(" \u{7}a\nb　"), Some("a b".into()));
    assert_eq!((pl::name(" \n"), pl::name(&"長".repeat(999)).unwrap().chars().count()), (None, 200));
}

#[test]
fn songs_survive_moves_and_come_back() {
    let mut l = small();
    let p = |n: i64| format!("/音樂/甲/0{n}.flac");
    let x = l.list("清單", &[&p(1), &p(2), &p(3), &p(4)]);
    let t = pl::make_tag(&l.db, "標").unwrap();
    pl::set_tag(&l.db, t, "track", &[l.id(&p(1)), l.id(&p(3))], true).unwrap();
    l.db.execute("INSERT INTO likes VALUES(?,1)", [p(1)]).unwrap();
    // 重新掃描
    l.scan();
    assert_eq!(l.show(x), [p(1), p(2), p(3), p(4)]);
    // 換資料夾、換檔名
    l.mv(&p(1), "/音樂/新的/01.flac");
    l.mv(&p(2), "/音樂/甲/第二首.flac");
    // 暫時不見
    l.rm(&p(3));
    l.scan();
    assert_eq!(l.show(x), ["/音樂/新的/01.flac", "/音樂/甲/第二首.flac", "?曲3", &p(4)]);
    assert_eq!(pl::tracks(&l.db, x).unwrap().unwrap().len(), 3, "播放時略過");
    assert_eq!(pl::tag_tracks(&l.db, t).unwrap().unwrap(), [l.id("/音樂/新的/01.flac")]);
    assert_eq!(pl::tag_view(&l.db, t).unwrap().unwrap()["ids"].as_array().unwrap().len(), 2);
    // 之後再掃一次也不會被別首頂替
    l.scan();
    l.song(&p(3), "曲3", "水樹奈々", "甲", 3, 203.0);
    l.scan();
    assert_eq!(l.show(x)[2], p(3));
    assert_eq!(pl::tag_tracks(&l.db, t).unwrap().unwrap().len(), 2);
    // 過了幾次掃描才出現在別處的，也接得回來
    let (size, tags): (i64, String) = l.db.query_row("SELECT size,tags FROM files WHERE path=?", [p(4)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    l.rm(&p(4));
    l.scan();
    l.scan();
    l.put("/另一顆/曲四.flac", size, serde_json::from_str(&tags).unwrap());
    l.scan();
    assert_eq!(l.show(x)[3], "/另一顆/曲四.flac");
    let liked: i64 = l.db.query_row("SELECT COUNT(*) FROM likes WHERE path=?", [p(1)], |r| r.get(0)).unwrap();
    assert_eq!(liked, 1, "最愛不歸這裡管，一筆都不動");
}

#[test]
fn renamed_onto_each_other() {
    let mut l = small();
    let p = |n: i64| format!("/音樂/甲/0{n}.flac");
    let x = l.list("清單", &[&p(1), &p(2), &p(3)]);
    // 1 和 2 互換檔名；3 搬到 4 的位置，4 刪掉
    let y = l.list("四", &[&p(4)]);
    l.mv(&p(1), "/暫");
    l.mv(&p(2), &p(1));
    l.mv("/暫", &p(2));
    l.rm(&p(4));
    l.mv(&p(3), &p(4));
    l.scan();
    assert_eq!(l.show(x), [p(2), p(1), p(4)]);
    assert_eq!(l.show(y), ["?曲4"], "不能變成搬進來的那首");
}

#[test]
fn edited_tags_and_ambiguous_files() {
    let mut l = empty();
    for d in ["甲", "乙"] {
        l.song(&format!("/{d}/1.flac"), "恋", "水樹奈々", d, 1, 200.0);
        l.song(&format!("/{d}/2.flac"), "愛", "水樹奈々", d, 2, if d == "甲" { 210.0 } else { 250.0 });
    }
    l.scan();
    let x = l.list("清單", &["/甲/1.flac", "/乙/1.flac", "/甲/2.flac"]);
    // 同名同長度的兩首都搬了家、專輯名稱也改了：只剩檔名與長度，兩首分不出來
    for d in ["甲", "乙"] {
        l.rm(&format!("/{d}/1.flac"));
        l.put(&format!("/新{d}/1.flac"), 5000, json!({"ok": true, "title": "恋", "artist": ["水樹奈々"], "album": "合輯", "dur": 200.0}));
    }
    // 改了標籤又改檔名，但長度與曲名只有一個符合
    l.rm("/甲/2.flac");
    l.put("/新甲/愛.flac", 7000, json!({"ok": true, "title": "愛", "artist": ["水樹奈々"], "album": "甲【完整版】", "dur": 210.0}));
    l.scan();
    assert_eq!(l.show(x), ["?恋", "?恋", "/新甲/愛.flac"], "分不出來就不要亂接");

    // 音樂庫原本就有的另一個版本不能頂替
    let mut l = empty();
    l.song("/單曲/恋.flac", "恋", "水樹奈々", "單曲", 1, 200.0);
    l.put("/精選/恋.mp3", 99, json!({"ok": true, "title": "恋", "artist": ["水樹奈々"], "album": "精選", "dur": 200.0}));
    l.scan();
    let x = l.list("清單", &["/單曲/恋.flac"]);
    l.rm("/單曲/恋.flac");
    l.scan();
    assert_eq!(l.show(x), ["?恋"]);
    // 完全沒有標籤的檔案改名：大小與長度都只有一個對得上才接
    let mut l = empty();
    for (n, size) in [(1, 10), (2, 20), (3, 20)] {
        l.put(&format!("/無/{n}.wav"), size, json!({"ok": true, "dur": 5.0 * size as f64}));
    }
    l.scan();
    let x = l.list("清單", &["/無/1.wav", "/無/2.wav", "/無/3.wav"]);
    for n in 1..=3 {
        l.mv(&format!("/無/{n}.wav"), &format!("/無/新{n}.wav"));
    }
    l.scan();
    assert_eq!(l.show(x), ["/無/新1.wav", "?2", "?3"]);
}

#[test]
fn merged_when_both_names_are_known() {
    let mut l = small();
    let x = l.list("清單", &["/音樂/甲/01.flac", "/音樂/甲/02.flac"]);
    let t = pl::make_tag(&l.db, "標").unwrap();
    pl::set_tag(&l.db, t, "track", &[l.id("/音樂/甲/01.flac")], true).unwrap();
    // 先多一份複本，也加進清單，之後才刪掉原本的
    let copy = l.db.query_row("SELECT size,tags FROM files WHERE path='/音樂/甲/01.flac'", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).unwrap();
    l.put("/備份/01.flac", copy.0, serde_json::from_str(&copy.1).unwrap());
    l.scan();
    l.add(x, &["/備份/01.flac"], Dup::All);
    pl::set_tag(&l.db, t, "track", &[l.id("/備份/01.flac")], true).unwrap();
    l.rm("/音樂/甲/01.flac");
    l.scan();
    assert_eq!(l.show(x), ["/備份/01.flac", "/音樂/甲/02.flac", "/備份/01.flac"]);
    assert_eq!(pl::tags(&l.db, None).unwrap()[0]["tracks"], 1);
}

#[test]
fn tags_follow_albums_and_people() {
    let mut l = small();
    let one = |l: &Lib, sql: &str| l.db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    let (album, singer) = (one(&l, "SELECT id FROM albums"), one(&l, "SELECT id FROM people WHERE name='水樹奈々'"));
    let t = pl::make_tag(&l.db, "睡前").unwrap();
    assert_eq!((pl::make_tag(&l.db, "睡 前").unwrap(), pl::make_tag(&l.db, "開車").unwrap() == t), (t, false));
    pl::set_tag(&l.db, t, "album", &[album, 999], true).unwrap();
    assert_eq!(pl::tag_tracks(&l.db, t).unwrap().unwrap().len(), 6);
    assert_eq!(pl::tags(&l.db, Some(("album", album))).unwrap().iter().filter(|t| t["on"] == true).count(), 1);
    // 整張搬走，專輯的鍵（含資料夾）跟著變
    for n in 1..=6 {
        l.mv(&format!("/音樂/甲/0{n}.flac"), &format!("/整理/甲 (2001)/0{n}.flac"));
    }
    l.scan();
    let v = pl::tag_view(&l.db, t).unwrap().unwrap();
    assert!(v["albums"].as_array().unwrap().len() == 1 && v["n"] == 6 && v["gone"].as_array().unwrap().is_empty(), "{v}");
    pl::set_tag(&l.db, t, "person", &[singer], true).unwrap();
    pl::set_tag(&l.db, t, "album", &[one(&l, "SELECT id FROM albums WHERE n>0")], false).unwrap();
    assert_eq!(pl::tag_tracks(&l.db, t).unwrap().unwrap().len(), 6);
    pl::delete_tag(&l.db, t, true).unwrap();
    assert!(pl::tag_tracks(&l.db, t).unwrap().is_none());
    let again = pl::make_tag(&l.db, "睡前").unwrap();
    assert!(again != t && pl::delete_tag(&l.db, t, false).is_err(), "同名的不能並存");
    pl::delete_tag(&l.db, again, true).unwrap();
    pl::delete_tag(&l.db, t, false).unwrap();
    assert!(pl::rename_tag(&l.db, t, "開車").is_err());
    pl::rename_tag(&l.db, t, "晚上").unwrap();
    assert_eq!(pl::tag_name(&l.db, t).unwrap().unwrap(), "晚上");
}

#[test]
fn smart_lists() {
    let mut l = empty();
    let mut n = 0;
    let mut add = |title: &str, more: Value| {
        n += 1;
        let mut t = json!({"ok": true, "title": title, "artist": ["水樹奈々"], "album": "專輯", "track": n, "dur": 200, "rate": 44100, "bits": 16, "year": 2000});
        t.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        l.put(&format!("/{}/{n}.{}", t["album"].as_str().unwrap(), t["x"].as_str().unwrap_or("flac")), n, t);
    };
    add("一", json!({"composer": ["梶浦由記"], "artist": ["Kalafina"]}));
    add("二", json!({"composer": ["梶浦由記"], "arranger": ["梶浦由記"]}));
    add("三", json!({"lyricist": ["梶浦由記"], "year": 1995, "album": "TVアニメ「星空」オリジナルサウンドトラック", "genre": "Anime; J-Pop"}));
    add("四", json!({"artist": ["ルルカ (CV. 声優子)"], "album": "角色歌", "rate": 96000, "bits": 24, "genre": "Pop", "year": 2015}));
    add("五 100%_\\", json!({"x": "mp3", "bits": 0, "album": "MP3", "year": 0}));
    l.scan();
    let db = &l.db;
    db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE title IN ('一','三')", [lib::now() - 10.0 * 86400.0]).unwrap();
    db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE title='三'", [lib::now()]).unwrap();
    db.execute("INSERT INTO likes SELECT path,1 FROM tracks WHERE title='二'", []).unwrap();
    let c = |f: &str, op: &str, v: Value| json!({"f": f, "op": op, "v": v});
    let who = |role: &str, op: &str, v: &str| json!({"f": "person", "role": role, "op": op, "v": v});
    let find = |all: bool, rules: Vec<Value>| { let mut r = l.find(json!({"all": all, "rules": rules, "sort": "title"})); r.sort(); r.join("") };
    let sorted = |s: &str| { let mut v: Vec<String> = s.chars().map(|c| if c == '五' { "五 100%_\\".into() } else { c.to_string() }).collect(); v.sort(); v.join("") };
    for (rules, want) in [
        (vec![who("any", "is", "梶浦由記"), c("plays", "eq", json!(0))], "二"), // 使用者舉的例子
        (vec![who("composer", "is", "梶浦 由記")], "一二"),
        (vec![who("arranger", "is", "梶浦由記")], "二"),
        (vec![who("any", "not", "梶浦由記")], "四五"),
        (vec![who("any", "has", "梶浦")], "一二三"),
        (vec![who("voice", "is", "声優子")], "四"),
        (vec![who("voice", "is", "Kalafina")], ""),
        (vec![who("char", "is", "ルルカ")], "四"),
        (vec![who("char", "is", "声優子")], ""),
        (vec![who("artist", "is", "沒有這個人")], ""),
        (vec![c("work", "is", json!("星空"))], "三"),
        (vec![c("work", "not", json!("星空"))], "一二四五"),
        (vec![c("album", "is", json!("専輯"))], ""),
        (vec![c("album", "is", json!("專 輯"))], "一二"),
        (vec![c("album", "has", json!("歌"))], "四"),
        (vec![c("genre", "is", json!("j-pop"))], "三"),
        (vec![c("genre", "has", json!("pop"))], "三四"),
        (vec![c("genre", "not", json!("Pop"))], "一二三五"),
        (vec![c("year", "le", json!(1999))], "三"), // 沒有年份的不算
        (vec![c("year", "ge", json!(2000)), c("year", "le", json!(2010))], "一二"),
        (vec![c("ext", "is", json!("mp3"))], "五"),
        (vec![c("quality", "is", json!(2))], "四"),
        (vec![c("rate", "ge", json!(48000))], "四"),
        (vec![c("liked", "is", json!(true))], "二"),
        (vec![c("liked", "is", json!(false)), c("played", "in", json!(30))], "一三"),
        (vec![c("played", "out", json!(5))], "一二四五"),
        (vec![c("plays", "ge", json!(2))], "三"),
        (vec![c("added", "in", json!(1))], "一二三四五"),
        (vec![c("added", "out", json!(1))], ""),
        (vec![c("title", "has", json!("100%_\\"))], "五"),
        (vec![c("title", "has", json!("kalafina"))], ""), // 演出者不算曲名
        (vec![c("dur", "ge", json!(200.5))], ""),
        (vec![], "一二三四五"),
    ] {
        assert_eq!(find(true, rules.clone()), sorted(want), "{rules:?}");
    }
    assert_eq!(find(false, vec![c("liked", "is", json!(true)), c("quality", "is", json!(2))]), sorted("二四"), "任一符合");
    // 以前把「PSYCHO-PASS」認成「YCHO-PASS」，那時做的清單照樣有效
    let mut x = empty();
    x.put("/a/1.flac", 1, json!({"ok": true, "title": "六", "artist": ["甲"], "album": "PSYCHO-PASS サイコパス 2 オリジナル・サウンドトラック", "track": 1, "dur": 200}));
    x.put("/a/2.flac", 1, json!({"ok": true, "title": "七", "artist": ["甲"], "album": "PSYCHIC FORCE ORIGINAL SOUND TRACK", "track": 1, "dur": 200}));
    x.scan();
    for (name, now, song) in [("YCHO-PASS サイコパス 2", "PSYCHO-PASS サイコパス 2", "六"), ("PSYCHO-PASS サイコパス 2", "PSYCHO-PASS サイコパス 2", "六"), ("YCHIC FORCE", "PSYCHIC FORCE", "七")] {
        let r = Rule::parse(&json!({"rules": [c("work", "is", json!(name))]})).unwrap();
        assert_eq!((x.find(r.json()), &r.shown(&x.db).unwrap()["rules"][0]["name"]), (vec![song.to_string()], &json!(now)), "{name}");
        // 從它開的電台也接得下去
        let seed = rondo_core::radio::Seed::load(&json!({"work": rondo_core::ext::judge::tkey(name)})).unwrap();
        assert_eq!((seed.title(&x.db).unwrap().as_deref(), seed.members(&x.db).unwrap().len()), (Some(now), 1), "{name}");
    }

    let order = |sort: &str, desc: bool, limit: Value| l.find(json!({"rules": [], "sort": sort, "desc": desc, "limit": limit}));
    assert_eq!(order("plays", true, json!(2)), ["三", "一"]);
    assert_eq!(order("played", true, json!(1)), ["三"]);
    assert_eq!(order("year", true, json!(1)), ["四"]);
    assert_eq!(order("random", false, json!(3)).len(), 3);
    assert_eq!(order("random", false, Value::Null), order("random", true, Value::Null), "同一天順序不變");
    for bad in [json!({}), json!({"rules": [c("path", "is", json!("x"))]}), json!({"rules": [c("year", "is", json!(1))]}), json!({"rules": [c("year", "eq", json!("1 OR 1"))]}), json!({"rules": [], "sort": "1; DROP TABLE files"}),
                json!({"rules": [], "limit": 0}), json!({"rules": [who("a' OR 1", "is", "x")]}), json!({"rules": vec![c("year", "ge", json!(1)); 41]}), json!({"rules": [c("title", "has", json!("字".repeat(201)))]}), json!({"rules": [c("title", "has", json!(" "))]})] {
        assert!(Rule::parse(&bad).is_err(), "{bad}");
    }

    // 標籤條件，以及存起來之後內容自動更新
    let t = pl::make_tag(db, "標").unwrap();
    pl::set_tag(db, t, "person", &[db.query_row("SELECT id FROM people WHERE name='声優子'", [], |r| r.get(0)).unwrap()], true).unwrap();
    assert_eq!(find(true, vec![c("tag", "is", json!(t))]), "四");
    let r = Rule::parse(&json!({"all": true, "rules": [who("any", "is", "梶浦由記"), c("plays", "eq", json!(0)), c("tag", "not", json!(t))]})).unwrap();
    let s = pl::create(db, "沒聽過", Some(&r), None).unwrap();
    let v = pl::view(db, s).unwrap().unwrap();
    assert!(v["smart"] == true && v["ids"].as_array().unwrap().len() == 1 && v["rule"]["rules"][0]["name"] == "梶浦由記" && v["rule"]["rules"][2]["name"] == "標", "{v}");
    lib::played(db, v["ids"][0].as_i64().unwrap(), lib::now()).unwrap();
    assert!(pl::tracks(db, s).unwrap().unwrap().is_empty());
    for f in ["person", "album", "work", "genre", "ext", "tag", "怪"] {
        assert_eq!(rule::options(db, f, "").unwrap().is_empty(), f == "怪", "{f}");
    }
    assert_eq!(rule::options(db, "person", "かじ%").unwrap().len(), 0);
}

#[test]
fn m3u_lists_and_missing_songs() {
    let mut l = small();
    let x = l.list("清單\n二", &["/音樂/甲/01.flac", "/音樂/甲/02.flac"]);
    l.rm("/音樂/甲/02.flac");
    l.put("/怪\n#EXTINF/壞.flac", 5, json!({"ok": true, "title": "壞\n/etc/passwd", "dur": 1}));
    l.scan();
    l.add(x, &["/怪\n#EXTINF/壞.flac"], Dup::All);
    let (_, text) = pl::m3u(&l.db, x).unwrap().unwrap();
    assert_eq!(text, "#EXTM3U\n#PLAYLIST:清單 二\n#EXTINF:201,水樹奈々 - 曲1\n/音樂/甲/01.flac\n#EXTINF:202,水樹奈々 - 曲2\n/音樂/甲/02.flac\n", "換行的檔名不能變成另一行");
    // 匯入時還沒有的歌，加進音樂庫之後就接上；同名的別首不接
    let g = |title: &str, album: &str| Add::Ghost(Ghost { title: title.into(), artist: "新人".into(), album: album.into(), ..Default::default() });
    let y = pl::create(&l.db, "匯入", None, None).unwrap();
    let r = pl::add(&l.db, y, &[g("新歌", "新碟"), Add::Track(l.id("/音樂/甲/03.flac")), g("同名", "新碟"), g("新歌", "")], Dup::All).unwrap();
    assert_eq!(r.added, 4);
    l.scan();
    assert_eq!(l.show(y), ["?新歌", "/音樂/甲/03.flac", "?同名", "?新歌"]);
    l.song("/新/1.flac", "新歌", "新人", "新碟", 1, 100.0);
    l.song("/新/2.flac", "同名", "別人", "新碟", 2, 100.0);
    l.scan();
    assert_eq!(l.show(y), ["/新/1.flac", "/音樂/甲/03.flac", "?同名", "/新/1.flac"]);
}

/// 匯入時選了「都不是」的檔案不能自己接上，自己的路徑就是它時也一樣；真正的那首來了才接。
#[test]
fn rejected_files_stay_rejected() {
    let mut l = small();
    let (one, two, three) = ("/音樂/甲/01.flac", "/音樂/甲/02.flac", "/音樂/甲/03.flac");
    let g = |title: &str, album: &str, path: &str, not: &[&str]| Add::Ghost(Ghost { title: title.into(), artist: "水樹奈々".into(), album: album.into(), path: path.into(), not: not.iter().map(|p| p.to_string()).collect(), ..Default::default() });
    let x = pl::create(&l.db, "匯入", None, None).unwrap();
    pl::add(&l.db, x, &[g("曲1", "", "", &[one, two]), g("別首", "", two, &[two]), g("曲3", "", "", &[])], Dup::All).unwrap();
    for _ in 0..2 {
        l.scan();
        assert_eq!(l.show(x), ["?曲1", "?別首", three]);
    }
    // 退回舊版時，舊版不知道有說過不是，會接回去；再升級要認得
    l.db.execute("UPDATE pl_song SET path=?,size=1207,lost=NULL WHERE title='曲1'", [one]).unwrap();
    l.scan();
    assert_eq!(l.show(x), ["?曲1", "?別首", three]);
    // 使用者在舊版裡又把它放進自己的清單、貼了標籤、標在專輯上：用的是同一筆，不能連那些一起拆掉
    for how in ["清單", "標籤", "專輯標籤"] {
        let mut l = small();
        let x = pl::create(&l.db, "匯入", None, None).unwrap();
        pl::add(&l.db, x, &[g("曲1", "", "", &[one])], Dup::All).unwrap();
        l.db.execute("UPDATE pl_song SET path=?,size=1201,lost=NULL WHERE title='曲1'", [one]).unwrap();
        let t = pl::make_tag(&l.db, "常聽").unwrap();
        let own = pl::create(&l.db, "自己的", None, None).unwrap();
        match how {
            "清單" => drop(l.add(own, &[one], Dup::All)),
            "標籤" => pl::set_tag(&l.db, t, "track", &[l.id(one)], true).unwrap(),
            _ => pl::set_tag(&l.db, t, "album", &[l.db.query_row("SELECT album_id FROM tracks WHERE path=?", [one], |r| r.get(0)).unwrap()], true).unwrap(),
        }
        for _ in 0..2 {
            l.scan();
            let kept = l.db.query_row("SELECT COUNT(*) FROM pl_song WHERE path=? AND size IS NOT NULL", [one], |r| r.get::<_, i64>(0)).unwrap();
            assert_eq!((kept, l.show(own).contains(&one.to_string()), pl::tag_tracks(&l.db, t).unwrap().unwrap().contains(&l.id(one))), (1, how == "清單", how != "清單"), "{how}");
        }
    }
    let rondo_core::export::Exported::Lists(out) = pl::export_lists(&l.db).unwrap() else { panic!() };
    assert_eq!(out[0].songs.iter().map(|s| s.1["rejected"].clone()).collect::<Vec<_>>(), [json!([one, two]), json!([two]), Value::Null]);
    l.song("/新/1.flac", "曲1", "水樹奈々", "乙", 1, 300.0);
    l.scan();
    assert_eq!(l.show(x), ["/新/1.flac", "?別首", three]);

    // 接到別份清單也有的歌，編號空出來給下一首：不能連「不是哪個檔案」也留給它
    l.rm(three);
    l.scan();
    pl::add(&l.db, x, &[g("曲3", "甲", "", &[one])], Dup::All).unwrap();
    let last = || l.db.query_row("SELECT MAX(id) FROM pl_song", [], |r| r.get::<_, i64>(0)).unwrap();
    let n = last();
    l.song(three, "曲3", "水樹奈々", "甲", 3, 203.0);
    lib::rebuild(&mut lib::connect(&l._dir.path().join("library.db")).unwrap(), &[]).unwrap();
    pl::relink(&l.db).unwrap();
    pl::add(&l.db, x, &[g("曲1", "甲", "", &[])], Dup::All).unwrap();
    assert_eq!(last(), n, "用同一個編號");
    pl::relink(&l.db).unwrap();
    assert_eq!(l.show(x), ["/新/1.flac", "?別首", three, three, one]);
}

/// 一萬首的清單、整份反過來排、超過上限。
#[test]
fn very_long_lists() {
    let mut l = empty();
    let tx = l.db.unchecked_transaction().unwrap();
    for n in 0..10_000 {
        l.db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,1)", params![format!("/長/{n:05}.flac"), n, json!({"ok": true, "title": format!("曲{n}"), "album": "長", "dur": 100}).to_string()]).unwrap();
    }
    tx.commit().unwrap();
    l.scan();
    let all: Vec<i64> = lib::ids(&l.db, "SELECT id FROM tracks ORDER BY path", vec![]).unwrap();
    let x = pl::create(&l.db, "長", None, None).unwrap();
    pl::change(&l.db, |db| pl::add(db, x, &all.iter().map(|i| Add::Track(*i)).collect::<Vec<_>>(), Dup::Ask)).unwrap();
    assert_eq!(pl::tracks(&l.db, x).unwrap().unwrap(), all);
    let items = l.items(x);
    pl::change(&l.db, |db| pl::reorder(db, x, &items[5000..], Some(items[0]))).unwrap();
    assert_eq!(pl::tracks(&l.db, x).unwrap().unwrap(), [&all[5000..], &all[..5000]].concat());
    let many: Vec<Add> = (0..pl::MOST - 10_000 + 1).map(|_| Add::Track(all[0])).collect();
    assert!(pl::change(&l.db, |db| pl::add(db, x, &many, Dup::All)).is_err());
    assert_eq!(pl::tracks(&l.db, x).unwrap().unwrap().len(), 10_000, "失敗時什麼都沒加");
    // 整個資料夾搬走
    l.db.execute("UPDATE files SET path='/搬家'||path,id=id+20000,added=?", [lib::now()]).unwrap();
    l.scan();
    assert_eq!(pl::tracks(&l.db, x).unwrap().unwrap().len(), 10_000);
}

/// 電腦與手機各拿著過時的畫面，隨機交錯地換順序、加歌、拿掉、復原。每一步都和最簡單的寫法比對。
#[test]
fn stale_views_never_lose_or_double_a_song() {
    let l = small();
    let songs = ["/音樂/甲/01.flac", "/音樂/甲/02.flac"];
    for seed in 0..60 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let x = l.list("一起改", &[songs[0], songs[1], songs[0], songs[0]]);
        // 對照用：項目與在不在清單裡
        let mut want: Vec<(i64, bool)> = l.items(x).into_iter().map(|i| (i, true)).collect();
        let mut views = vec![l.items(x); 2];
        for step in 0..80 {
            let who = rng.usize(..2);
            if rng.u32(0..5) == 0 {
                views[who] = l.items(x);
            }
            let seen = &views[who];
            let any = |rng: &mut fastrand::Rng| seen.get(rng.usize(..seen.len().max(1))).copied();
            match rng.u32(0..8) {
                0..=3 => {
                    let (Some(a), Some(b)) = (any(&mut rng), any(&mut rng)) else { continue };
                    let before = (rng.u32(0..5) > 0).then_some(b);
                    pl::change(&l.db, |db| pl::reorder(db, x, &[a], before)).unwrap();
                    if before == Some(a) {
                        // 移到自己前面就是不動
                    } else {
                        let it = want.remove(want.iter().position(|w| w.0 == a).unwrap());
                        let to = before.map_or(want.len(), |b| want.iter().position(|w| w.0 == b).unwrap());
                        want.insert(to, it);
                    }
                }
                4 | 5 => {
                    l.add(x, &[songs[rng.usize(..2)]], Dup::All);
                    let new = l.items(x).into_iter().max().unwrap();
                    assert!(want.iter().all(|w| w.0 != new));
                    want.push((new, true));
                }
                n => {
                    let Some(a) = any(&mut rng) else { continue };
                    pl::change(&l.db, |db| pl::remove(db, x, &[a], n == 6)).unwrap();
                    want.iter_mut().find(|w| w.0 == a).unwrap().1 = n != 6;
                }
            }
            assert_eq!(l.items(x), want.iter().filter(|w| w.1).map(|w| w.0).collect::<Vec<_>>(), "seed {seed} 第 {step} 步");
        }
    }
}

#[test]
fn radio_from_a_list() {
    let l = small();
    let x = l.list("清單", &["/音樂/甲/01.flac", "/音樂/甲/02.flac"]);
    let seed = radio::Seed::load(&json!({"list": x})).unwrap();
    assert_eq!((seed, seed.title(&l.db).unwrap().unwrap(), radio::Seed::load(&seed.json())), (radio::Seed::List(x), "清單".into(), Some(seed)));
    let i = radio::Index::build(&l.db, &HashMap::new()).unwrap();
    let p = radio::Profile::new(&l.db, &i, seed).unwrap();
    let got = radio::pick(&i, &p, &radio::Taste::load(&l.db).unwrap(), &[l.id("/音樂/甲/01.flac")], &[], 3, &mut fastrand::Rng::with_seed(1));
    assert!(got.len() == 3 && got.iter().all(|g| g.1.is_some()));
    pl::delete(&l.db, x, true).unwrap();
    assert!(seed.title(&l.db).unwrap().is_none() && seed.members(&l.db).unwrap().is_empty());
}

/// 0.4.0 的資料庫直接升級：原本的表一個字都不能變。
#[test]
fn upgrade_leaves_everything_alone() {
    let mut l = small();
    l.db.execute_batch("INSERT INTO likes SELECT path,2 FROM tracks LIMIT 3; INSERT INTO plays SELECT path,3 FROM tracks LIMIT 4; INSERT INTO kv VALUES('queue','{\"ids\": [1], \"index\": 0}');
        DROP TABLE pl_song; DROP TABLE pl_list; DROP TABLE pl_item; DROP TABLE pl_tag; DROP TABLE pl_tagged; DROP TABLE pl_album; DROP TABLE pl_batch; DELETE FROM kv WHERE k='pl_seen';").unwrap();
    let dump = |db: &Connection| ["files", "albums", "tracks", "people", "credits", "album_artists", "likes", "plays", "kv"].map(|t| lib::rows(db, &format!("SELECT * FROM {t}{}", if t == "kv" { " WHERE k<>'pl_seen'" } else { "" }), vec![]).unwrap());
    let old = dump(&l.db);
    let path = l._dir.path().join("library.db");
    l.db = lib::connect(&path).unwrap();
    pl::relink(&l.db).unwrap();
    assert_eq!(dump(&l.db), old);
    assert!(pl::lists(&l.db).unwrap().is_empty());
}

/// 新表不能用外鍵指向會重建的表：重建時會先清空，清單與標籤就跟著不見。
#[test]
fn no_foreign_keys_and_rebuilds_change_nothing() {
    let mut l = small();
    let (a, b) = ("/音樂/甲/01.flac", "/音樂/甲/02.flac");
    let x = l.list("清單", &[a, b, a]);
    let t = pl::make_tag(&l.db, "標籤").unwrap();
    let (album, person): (i64, i64) = l.db.query_row("SELECT t.album_id,c.person_id FROM tracks t JOIN credits c ON c.track_id=t.id WHERE t.path=?", [a], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    for (kind, id) in [("track", l.id(b)), ("album", album), ("person", person)] {
        pl::set_tag(&l.db, t, kind, &[id], true).unwrap();
    }
    pl::relink(&l.db).unwrap();
    for table in ["files", "tracks", "albums", "people", "credits", "album_artists"] {
        let n: i64 = l.db.query_row("SELECT COUNT(*) FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f WHERE m.type='table' AND f.\"table\"=?", [table], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{table}");
    }
    let dump = |db: &Connection| ["pl_song", "pl_list", "pl_item", "pl_tag", "pl_tagged", "pl_album", "pl_batch"].map(|t| lib::rows(db, &format!("SELECT * FROM {t}"), vec![]).unwrap());
    let (old, tagged) = (dump(&l.db), pl::tag_tracks(&l.db, t).unwrap().unwrap());
    assert!(!tagged.is_empty() && old[2].len() == 3 && old[4].len() == 3);
    for _ in 0..2 {
        l.scan();
        assert_eq!(dump(&l.db), old);
        assert_eq!((l.show(x), pl::tag_tracks(&l.db, t).unwrap().unwrap()), (vec![a.into(), b.into(), a.into()], tagged.clone()));
    }
    assert!(!l.db.query_row("PRAGMA foreign_key_check", [], |_| Ok(())).is_ok());
}

/// 刪掉編號最大的歌再加入別首，新歌會拿到同一個編號；清單不能因此變成別首歌。
#[test]
fn reused_track_numbers_do_not_leak_into_lists() {
    let mut l = small();
    l.song("/音樂/末/最後.flac", "最後一首", "某人", "末", 1, 111.0);
    l.scan();
    let old = l.id("/音樂/末/最後.flac");
    let x = l.list("清單", &["/音樂/末/最後.flac"]);
    l.rm("/音樂/末/最後.flac");
    l.song("/音樂/新/別首.flac", "別首", "別人", "新", 1, 222.0);
    l.scan();
    assert_eq!(l.id("/音樂/新/別首.flac"), old, "這個測試要編號真的被重複使用");
    assert_eq!(l.show(x), ["?最後一首"]);
}

#[test]
fn sort_once_then_stay_put() {
    let mut l = empty();
    for (n, (title, dur)) in [("乙", 300.0), ("丙", 100.0), ("甲", 200.0)].into_iter().enumerate() {
        l.song(&format!("/{n}.flac"), title, "人", "碟", n as i64, dur);
    }
    l.scan();
    let x = l.list("清單", &["/0.flac", "/1.flac", "/2.flac", "/0.flac"]);
    let before = l.items(x);
    l.rm("/2.flac");
    l.scan();
    let old = pl::sort(&l.db, x, "dur", false).unwrap();
    assert_eq!((l.show(x), &old), (vec!["/1.flac".into(), "/0.flac".into(), "/0.flac".into(), "?甲".into()], &before), "找不到的留在最後");
    pl::arrange(&l.db, x, &old).unwrap();
    assert_eq!(l.items(x), before, "可以復原");
    // 之後加進來的歌不會跟著重排，也不會因為復原而不見
    pl::sort(&l.db, x, "dur", true).unwrap();
    l.add(x, &["/1.flac"], Dup::All);
    pl::arrange(&l.db, x, &old).unwrap();
    assert_eq!(l.show(x), ["/0.flac", "/1.flac", "?甲", "/0.flac", "/1.flac"]);
    assert!(pl::sort(&l.db, x, "random", false).is_err() && pl::sort(&l.db, x, "t.id;--", false).is_err());
}

#[test]
fn duplicates_are_grouped_by_what_they_are() {
    let mut l = empty();
    l.song("/a.flac", "曲", "人", "單曲", 1, 200.0);
    l.song("/b.flac", "Ｂ 曲", "人", "專輯", 1, 100.0);
    l.song("/c.mp3", "曲", "人", "精選", 1, 201.5);
    l.song("/d.flac", "曲", "人", "現場", 1, 320.0);
    l.song("/e.flac", "曲", "別人", "專輯", 2, 200.0);
    l.song("/f.flac", "b曲", "人", "精選", 2, 101.0);
    l.scan();
    let x = l.list("清單", &["/a.flac", "/b.flac", "/c.mp3", "/d.flac", "/a.flac", "/e.flac", "/f.flac"]);
    let g = pl::dups(&l.db, x).unwrap();
    let shown: Vec<Vec<(i64, bool)>> = g.iter().map(|g| g["items"].as_array().unwrap().iter().map(|i| (i["no"].as_i64().unwrap(), i["same"] == true)).collect()).collect();
    // 長度差很多的、不同人的不算；同一個檔案第二次出現才標成一樣
    assert_eq!(shown, [vec![(1, false), (3, false), (5, true)], vec![(2, false), (7, false)]]);
    assert!(pl::dups(&l.db, l.list("沒有重複", &["/a.flac", "/d.flac"])).unwrap().is_empty());
}

#[test]
fn later_empties_itself_as_you_listen() {
    let l = small();
    let p = |n: i64| format!("/音樂/甲/0{n}.flac");
    let id = |n: i64| l.id(&p(n));
    assert!(!pl::heard(&l.db, id(1)).unwrap(), "還沒用過就什麼都不做");
    assert_eq!(pl::later(&l.db, &[id(1), id(2)], "稍後播放").unwrap().added, 2);
    assert_eq!(pl::later(&l.db, &[id(2), id(3)], "稍後播放").unwrap(), pl::Added { added: 1, dups: 1 });
    let x = pl::lists(&l.db).unwrap()[0]["id"].as_i64().unwrap();
    let other = l.list("別的清單", &[&p(1)]);
    assert!(pl::heard(&l.db, id(1)).unwrap() && !pl::heard(&l.db, id(1)).unwrap());
    assert_eq!((l.show(x), l.show(other)), (vec![p(2), p(3)], vec![p(1)]));
    pl::rename(&l.db, x, "待聽").unwrap();
    pl::later(&l.db, &[id(1)], "稍後播放").unwrap();
    assert_eq!(l.show(x).len(), 3, "改名後還是同一份");
    pl::delete(&l.db, x, true).unwrap();
    pl::later(&l.db, &[id(4)], "稍後播放").unwrap();
    assert_eq!(pl::lists(&l.db).unwrap().iter().filter(|x| x["name"] == "稍後播放").count(), 1);
    // 換了語言之後還是同一份；重新建立時才用新的名稱
    pl::later(&l.db, &[id(5)], "Play later").unwrap();
    let names = || pl::lists(&l.db).unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(!names().contains(&"Play later".to_string()));
    let now = pl::lists(&l.db).unwrap().iter().find(|x| x["name"] == "稍後播放").unwrap()["id"].as_i64().unwrap();
    pl::delete(&l.db, now, true).unwrap();
    pl::later(&l.db, &[id(5)], "Play later").unwrap();
    assert!(names().contains(&"Play later".to_string()));
}

/// 「最近刪除」列得出標籤，拿回來時貼過的都還在。
#[test]
fn deleted_tags_can_be_found() {
    let mut l = small();
    let ids: Vec<i64> = l.db.prepare("SELECT id FROM tracks ORDER BY id LIMIT 2").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let t = pl::make_tag(&l.db, "睡前").unwrap();
    pl::set_tag(&l.db, t, "track", &ids, true).unwrap();
    assert!(pl::trash(&l.db).unwrap().is_empty());
    pl::delete_tag(&l.db, t, true).unwrap();
    pl::delete_tag(&l.db, pl::make_tag(&l.db, "另一個").unwrap(), true).unwrap();
    let all = pl::trash(&l.db).unwrap();
    assert!(all.len() == 2 && all.iter().all(|x| x["tag"] == 1 && x["gone"].is_f64()) && all[1]["id"] == t && all[1]["name"] == "睡前", "{all:?}");
    pl::delete_tag(&l.db, t, false).unwrap();
    assert_eq!((pl::trash(&l.db).unwrap().len(), pl::tag_tracks(&l.db, t).unwrap().unwrap().len()), (1, 2));
    l.scan();
}
