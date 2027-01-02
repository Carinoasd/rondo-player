//! 更正整批復原：回到改之前的樣子，不是檔案標籤的值；檔案和專輯換過位置也一樣。
mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;
use common::wav;
use rondo_core::backup::{self, mend, Kind};
use rondo_core::sync::{self, Options};
use rondo_core::{edit, export, library as lib, playlist as pl, tidy, undo};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Home { tmp: tempfile::TempDir, data: PathBuf, root: PathBuf }

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        fs::create_dir(&root).unwrap();
        Self { data, root, tmp }
    }
    /// 甲、乙兩張，各三首。
    fn two() -> Self {
        let h = Self::new();
        for (dir, sec) in [("甲", 1.0), ("乙", 3.0)] {
            (1..=3).for_each(|i| h.song(&format!("{dir}/{i}.wav"), &format!("{dir}{i}"), dir, sec + i as f64 / 5.0));
        }
        h.seen(None);
        h
    }
    fn song(&self, p: &str, title: &str, album: &str, sec: f64) {
        wav(&self.root.join(p), sec, title.len() as u8, &[("title", title), ("artist", "手嶌葵"), ("album", album), ("genre", "Pop")]);
    }
    fn live(&self) -> PathBuf { self.data.join("library.db") }
    fn db(&self) -> Connection { lib::connect(&self.live()).unwrap() }
    fn roots(&self) -> [String; 1] { [self.root.to_str().unwrap().into()] }
    fn seen(&self, paths: Option<&[&str]>) {
        let (cache, roots, o) = (self.data.join("covers"), self.roots(), Options::default());
        match paths {
            Some(p) => sync::refresh(&self.live(), &cache, &roots, &p.iter().map(|p| self.path(p)).collect::<Vec<_>>(), &o),
            None => sync::scan(&self.live(), &cache, &roots, &o),
        }.unwrap();
        pl::relink(&self.db()).unwrap();
    }
    fn path(&self, p: &str) -> String { common::at(&self.root, p).to_str().unwrap().into() }
    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T { self.db().query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}")) }
    fn id(&self, p: &str) -> i64 { self.one(&format!("SELECT id FROM files WHERE path='{}'", self.path(p))) }
    fn album(&self, p: &str) -> i64 { self.one(&format!("SELECT album_id FROM tracks WHERE path='{}'", self.path(p))) }
    fn redo(&self, hit: &std::collections::HashSet<i64>) {
        sync::redo(&self.live(), &self.data.join("covers"), &self.roots(), hit, &Options::default()).unwrap();
        pl::relink(&self.db()).unwrap();
    }
    /// 改完並重新整理，回傳是哪一次。
    fn edit(&self, kind: &str, ids: &[i64], set: Value) -> Option<i64> {
        let (hit, batch) = edit::change(&mut self.db(), kind, ids, set.as_object().unwrap()).unwrap();
        self.redo(&hit);
        batch
    }
    /// 復原了幾項、跳過幾項。
    fn undo(&self, batch: Option<i64>) -> (usize, usize) {
        let r = undo::run(&mut self.db(), batch.expect("可以復原"), &self.roots()).unwrap();
        self.redo(&r.hit);
        (r.done, r.skipped)
    }
    /// 全部的更正，不看時間。
    fn edits(&self) -> Vec<String> { list(&self.db(), "SELECT kind||'|'||key||'|'||field||'='||value FROM lb_edit ORDER BY 1") }
    /// 畫面上的樣子。
    fn shown(&self) -> Vec<String> {
        list(&self.db(), "SELECT t.path||'|'||t.title||'|'||t.artist||'|'||a.title||'|'||a.artist||'|'||COALESCE(a.year,'')||'|'||COALESCE(a.cover,'') FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY 1")
    }
}

fn list(db: &Connection, sql: &str) -> Vec<String> {
    db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// 有的本來改過、有的沒有、有的這次被清掉：都要回到改之前。
#[test]
fn every_item_goes_back_to_what_it_was() {
    let h = Home::two();
    let all: Vec<i64> = (1..=3).map(|i| h.id(&format!("甲/{i}.wav"))).collect();
    h.edit("track", &all[..1], json!({"title": "手動改對的", "artist": [{"name": "乙女", "char": "角色"}]}));
    h.edit("track", &all[1..2], json!({"year": 1999}));
    h.edit("album", &[h.album("甲/1.wav")], json!({"title": "甲盤", "year": 2001}));
    let who: i64 = h.one("SELECT id FROM people WHERE name='手嶌葵'");
    h.edit("person", &[who], json!({"name": "本名"}));
    let (was, look) = (h.edits(), h.shown());

    // 重複的編號、兩個種類、清掉的
    let many: Vec<i64> = all.iter().chain(&all).copied().collect();
    for (kind, ids, set, n) in [("track", &many, json!({"title": "錯", "artist": [{"name": "錯的人"}], "year": null, "genre": ""}), 3),
        ("album", &vec![h.album("甲/1.wav"), h.album("乙/1.wav")], json!({"title": "錯", "year": null, "artist": []}), 2), ("person", &vec![who], json!({"name": "錯"}), 1)] {
        let b = h.edit(kind, ids, set);
        assert_ne!(h.edits(), was);
        assert_eq!(h.undo(b), (n, 0), "{kind}");
        assert_eq!((h.edits(), h.shown()), (was.clone(), look.clone()), "{kind}");
        // 已經復原的不能再來一次
        assert!(undo::run(&mut h.db(), b.unwrap(), &h.roots()).is_err());
    }
    // 內容都一樣的不算一次
    assert_eq!(h.edit("track", &all[..1], json!({"title": "手動改對的"})), None);
    // 合併、分開、拆開不在這裡；一起改的名稱還是記著，但不說可以整個復原
    assert_eq!(h.edit("person", &[who], json!({"split": ["甲某", "乙某"], "name": "又改"})), None);
    assert_eq!(undo::recent(&h.db()).unwrap()[0]["fields"], json!(["name"]));
}

#[test]
fn what_changed_afterwards_is_left_alone() {
    let h = Home::two();
    let id = |i: usize| h.id(&format!("甲/{i}.wav"));
    let one = |i: usize, t: &str| h.edit("track", &[id(i)], json!({"title": t}));
    let title = |i: usize| h.one::<String>(&format!("SELECT title FROM tracks WHERE id={}", id(i)));
    let all: Vec<i64> = (1..=3).map(id).collect();
    one(1, "A");
    let first = h.edit("track", &all, json!({"title": "B", "year": 2000}));
    one(2, "後來的");
    // 又改回一樣的內容，也是後來才決定的
    one(3, "C");
    let last = one(3, "B");
    assert_eq!(h.undo(first), (3, 2)); // 年份三首都復原，曲名有兩首不動
    assert_eq!((title(1), title(2), title(3)), ("A".into(), "後來的".into(), "B".into()));
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_edit WHERE field='year'"), 0);

    // 全部都不能動時，什麼都不變，也不列出來；後來的復原了，前面的又可以
    assert_eq!(h.undo(first), (0, 2));
    let seen = || undo::recent(&h.db()).unwrap().iter().map(|b| b["id"].as_i64()).collect::<Vec<_>>();
    assert!(!seen().contains(&first));
    assert_eq!(h.undo(last), (1, 0));
    assert_eq!(title(3), "C");
    assert_eq!(h.undo(seen()[0]), (1, 0)); // 改成 C 的那次
    assert_eq!(title(3), "B");
    assert_eq!(h.undo(first), (1, 1));
    assert_eq!((title(2), title(3)), ("後來的".into(), "甲3".into()));
}

/// 改名、換資料夾、互換位置、刪掉再出現：復原紀錄跟著歌與專輯走。
#[test]
fn follows_files_and_albums() {
    let moves: [(&str, &[(&str, &str)]); 5] = [
        ("檔案改名", &[("甲/1.wav", "甲/01 改名.wav")]),
        ("資料夾改名", &[("甲", "甲 新")]),
        ("搬到別張原本的位置", &[("乙", "別處"), ("甲", "乙")]),
        ("兩首互換", &[("甲/1.wav", "x.wav"), ("甲/2.wav", "甲/1.wav"), ("x.wav", "甲/2.wav")]),
        ("分批", &[("甲/1.wav", "丙/1.wav"), ("", ""), ("甲/2.wav", "丙/2.wav"), ("甲/3.wav", "丙/3.wav")]),
    ];
    let mut bad = vec![];
    for (what, list) in moves {
        for gone in [false, true] {
            let h = Home::two();
            fs::create_dir(h.root.join("丙")).unwrap();
            let songs: Vec<i64> = ["甲/1.wav", "甲/2.wav", "乙/1.wav"].iter().map(|p| h.id(p)).collect();
            let albums = [h.album("甲/1.wav"), h.album("乙/1.wav")];
            // 沒有改過的這一份，同樣搬一次，就是復原之後該有的樣子
            let run = |h: &Home, wrong: bool| {
                h.edit("track", &songs[..1], json!({"title": "A"}));
                h.edit("album", &albums[..1], json!({"title": "甲盤", "genre": "Jazz"}));
                let b = wrong.then(|| [h.edit("track", &songs, json!({"title": "B", "disc": 2})), h.edit("album", &albums, json!({"title": "錯", "genre": null, "year": 1900}))]);
                for (a, z) in list {
                    if a.is_empty() { h.seen(None); continue }
                    if gone {
                        // 先不見，下次整理之後才在別處出現
                        let away = h.tmp.path().join("暫放");
                        fs::rename(h.root.join(a), &away).unwrap();
                        h.seen(Some(&[a]));
                        fs::rename(&away, h.root.join(z)).unwrap();
                    } else {
                        fs::rename(h.root.join(a), h.root.join(z)).unwrap();
                    }
                }
                h.seen(None);
                b
            };
            let clean = Home::two();
            fs::create_dir(clean.root.join("丙")).unwrap();
            run(&clean, false);
            let (t, a) = { let b = run(&h, true).unwrap(); (b[0], b[1]) };
            let n = (h.undo(a), h.undo(t));
            let here = |x: Vec<String>, h: &Home| x.iter().map(|s| s.replace(h.root.to_str().unwrap(), "").replace(&h.root.to_str().unwrap().to_lowercase(), "")).collect::<Vec<_>>();
            let mut now = (here(h.edits(), &h), here(h.shown(), &h));
            let mut want = (here(clean.edits(), &clean), here(clean.shown(), &clean));
            [&mut now.0, &mut now.1, &mut want.0, &mut want.1].into_iter().for_each(|x| x.sort());
            if n != ((2, 0), (3, 0)) || now != want {
                bad.push(format!("{what}（先不見 {gone}）{n:?}\n  {:?}\n  {:?}", now, want));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 檔案不在的時候也能復原，回來時就是原本的樣子。
#[test]
fn works_while_files_are_away() {
    let h = Home::two();
    h.edit("track", &[h.id("甲/1.wav")], json!({"title": "A"}));
    let was = (h.edits(), h.shown());
    let b = h.edit("track", &[h.id("甲/1.wav"), h.id("甲/2.wav")], json!({"title": "B"}));
    let away = h.tmp.path().join("暫放");
    fs::rename(h.root.join("甲"), &away).unwrap();
    h.seen(Some(&["甲"]));
    assert_eq!(h.undo(b), (2, 0));
    fs::rename(&away, h.root.join("甲")).unwrap();
    h.seen(None);
    assert_eq!((h.edits(), h.shown()), was);
}

/// 兩份一樣的檔案刪掉一份：留下的那份有自己的更正，就用自己的復原。
#[test]
fn a_copy_keeps_its_own_past() {
    for own in [true, false] {
        let h = Home::new();
        h.song("甲/1.wav", "一", "專輯", 1.0);
        h.song("乙/9.wav", "別的", "別的", 1.3);
        fs::create_dir(h.root.join("丙")).unwrap();
        fs::copy(h.root.join("甲/1.wav"), h.root.join("丙/1.wav")).unwrap();
        h.seen(None);
        h.edit("track", &[h.id("甲/1.wav")], json!({"title": "甲的"}));
        if own { h.edit("track", &[h.id("丙/1.wav")], json!({"title": "丙的"})); }
        let ids = [h.id("甲/1.wav"), h.id("丙/1.wav")];
        let b = h.edit("track", if own { &ids } else { &ids[..1] }, json!({"title": "錯"}));
        fs::remove_file(h.root.join("甲/1.wav")).unwrap();
        h.seen(Some(&["甲/1.wav"]));
        h.undo(b);
        assert_eq!(h.one::<String>(&format!("SELECT title FROM tracks WHERE path='{}'", h.path("丙/1.wav"))), if own { "丙的" } else { "甲的" });
    }
}

/// 把兩張專輯的歌填成同一個專輯名稱，會併成一張。復原之後要分回兩張，各自的更正也要在。
#[test]
fn albums_merged_by_a_wrong_name_come_apart() {
    for (n, more) in [(3, false), (2, false), (3, true)] {
        let h = Home::new();
        for (name, k) in [("甲", 3), ("乙", n)] {
            (1..=k).for_each(|i| h.song(&format!("盤/{name}{i}.wav"), &format!("{name}{i}"), name, name.len() as f64 / 3.0 + i as f64 / 5.0 + if name == "乙" { 3.0 } else { 0.0 }));
        }
        h.song("別的/1.wav", "別的", "別的", 0.5);
        h.seen(None);
        for name in ["甲", "乙"] {
            h.edit("album", &[h.album(&format!("盤/{name}1.wav"))], json!({"title": format!("{name}盤"), "year": 2000}));
        }
        let was = (h.edits(), h.shown());
        let ids: Vec<i64> = (1..=3).map(|i| format!("盤/甲{i}.wav")).chain((1..=n).map(|i| format!("盤/乙{i}.wav"))).map(|p| h.id(&p)).collect();
        let b = h.edit("track", &ids, json!({"album": "錯的名稱"}));
        assert_eq!(h.album("盤/甲1.wav"), h.album("盤/乙1.wav"));
        if more { h.seen(None); }
        assert_eq!(h.undo(b), (ids.len(), 0));
        assert_eq!(h.shown(), was.1, "{n}");
        assert!(was.0.iter().all(|e| h.edits().contains(e)), "{n} {:?} {:?}", was.0, h.edits());
    }
}

/// 整張併進原本就有的另一張時，更正會跟過去；復原之後，那張不能留著別張的更正。
#[test]
fn the_other_album_does_not_keep_borrowed_edits() {
    let h = Home::two();
    let ids: Vec<i64> = (1..=3).map(|i| h.id(&format!("甲/{i}.wav"))).collect();
    h.edit("track", &ids[..2], json!({"album": "乙"}));
    let name = h.edit("album", &[h.album("甲/3.wav")], json!({"title": "改名", "year": 2001}));
    let was = (h.edits(), h.shown());
    let b = h.edit("track", &ids, json!({"album": "乙"}));
    assert_eq!(h.album("甲/1.wav"), h.album("甲/3.wav"));
    assert_eq!(undo::recent(&h.db()).unwrap()[0]["name"], "甲3", "只說使用者改的那一首");
    assert_eq!(h.undo(b), (1, 0));
    assert_eq!((h.edits(), h.shown()), was);
    assert_eq!(h.undo(name), (1, 0));

    // 併過去之後又自己改過的，是後來決定的，不動
    h.edit("album", &[h.album("甲/3.wav")], json!({"title": "改名"}));
    let b = h.edit("track", &ids, json!({"album": "乙"}));
    h.edit("album", &[h.album("甲/3.wav")], json!({"title": "自己取的"}));
    assert_eq!(h.undo(b), (1, 0));
    let title = |p: &str| h.one::<String>(&format!("SELECT title FROM albums WHERE id={}", h.album(p)));
    assert_eq!((title("甲/1.wav"), title("甲/3.wav")), ("自己取的".into(), "改名".into()));
}

/// 併在一起之後又發生別的事，再復原：各張拿回自己的更正，不多也不少。
#[test]
fn merged_albums_come_apart_whatever_happened_between() {
    let made = || {
        let h = Home::new();
        for (i, p) in ["甲1", "甲2", "甲3", "乙1", "乙2", "丙1"].iter().enumerate() { h.song(&format!("盤/{p}.wav"), p, &p[..3], 1.0 + i as f64 / 5.0); }
        h.seen(None);
        h
    };
    let track = |h: &Home, list: &[&str], album: &str| h.edit("track", &list.iter().map(|p| h.one(&format!("SELECT id FROM tracks WHERE title='{p}'"))).collect::<Vec<_>>(), json!({"album": album}));
    let name = |h: &Home, list: &[&str], title: &str| h.edit("album", &list.iter().map(|p| h.one(&format!("SELECT album_id FROM tracks WHERE title='{p}'"))).collect::<Vec<_>>(), json!({"title": title}));
    let title = |h: &Home, p: &str| h.one::<String>(&format!("SELECT a.title FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.title='{p}'"));
    let (a, b) = (["甲1", "甲2", "甲3"], ["乙1", "乙2"]);

    // 對方原本的歌先離開
    let h = made();
    name(&h, &a[..1], "甲盤");
    let merged = track(&h, &a, "乙");
    track(&h, &b, "別");
    h.undo(merged);
    assert_eq!((title(&h, "甲1"), title(&h, "乙1")), ("甲盤".into(), "別".into()));

    // 原本的位置補了新的歌
    let h = made();
    name(&h, &a[..1], "甲盤");
    let merged = track(&h, &a, "乙");
    h.song("盤/甲4.wav", "甲4", "甲", 3.0);
    h.seen(None);
    h.undo(merged);
    assert_eq!((title(&h, "甲1"), title(&h, "乙1")), ("甲盤".into(), "乙".into()));

    // 併過去之後自己又改名；先復原合併，再復原改名
    let h = made();
    name(&h, &a[..1], "甲盤");
    let merged = track(&h, &a, "乙");
    let own = name(&h, &b[..1], "自取");
    h.undo(merged);
    assert_eq!((title(&h, "甲1"), title(&h, "乙1")), ("甲盤".into(), "自取".into()));
    h.undo(own);
    assert_eq!((title(&h, "甲1"), title(&h, "乙1")), ("甲盤".into(), "乙".into()));

    // 空出來的位置被別張占用，再復原更早的更正
    let h = made();
    name(&h, &["丙1"], "丙盤");
    let both = name(&h, &["甲1", "丙1"], "同名");
    track(&h, &a, "乙");
    track(&h, &["丙1"], "甲");
    h.undo(both);
    assert_eq!(title(&h, "丙1"), "丙盤");

    // 整張加別張的一部分改成新的名稱：復原後，之後用到那個名稱的不能套上別張的更正
    let h = made();
    name(&h, &["丙1"], "丙盤");
    h.undo(track(&h, &["丙1", "甲1"], "新"));
    track(&h, &b, "新");
    assert_eq!((title(&h, "丙1"), title(&h, "乙1")), ("丙盤".into(), "新".into()));

    // 復原時檔案剛好不在
    let h = made();
    name(&h, &a[..1], "甲盤");
    let merged = track(&h, &a, "乙");
    let away = |back: bool| for p in a { let (x, z) = (h.root.join(format!("盤/{p}.wav")), h.tmp.path().join(p)); if back { fs::rename(z, x) } else { fs::rename(x, z) }.unwrap(); };
    away(false);
    h.seen(None);
    h.undo(merged);
    away(true);
    h.seen(None);
    assert_eq!((title(&h, "甲1"), title(&h, "乙1")), ("甲盤".into(), "乙".into()));

    // 不是更正造成的合併（分兩批搬到別的資料夾、復原造成的），不能算到以前的更正頭上
    let h = made();
    h.song("盤/甲4.wav", "甲4", "標錯", 3.0);
    h.seen(None);
    let one = track(&h, &["甲4"], "甲");
    let good = name(&h, &a[..1], "好名字");
    fs::create_dir(h.root.join("架")).unwrap();
    for part in [["甲1", "甲2"], ["甲3", "甲4"]] {
        for p in part { fs::rename(h.root.join(format!("盤/{p}.wav")), h.root.join(format!("架/{p}.wav"))).unwrap(); }
        h.seen(None);
    }
    h.undo(one);
    assert_eq!((title(&h, "甲1"), h.undo(good)), ("好名字".into(), (1, 0)));
    let h = made();
    let first = track(&h, &a[..1], "乙");
    let good = name(&h, &b[..1], "好名字");
    let whole = track(&h, &["甲1", "乙1", "乙2"], "新");
    track(&h, &["丙1"], "乙");
    h.undo(whole);
    h.undo(first);
    assert_eq!((title(&h, "乙1"), h.undo(good)), ("好名字".into(), (1, 0)));
}

/// 盤裡三張：甲三首、乙兩首、丙兩首；甲、乙有自己的更正。
fn three() -> Home {
    let h = Home::new();
    for (i, p) in ["甲1", "甲2", "甲3", "乙1", "乙2", "丙1", "丙2"].iter().enumerate() { h.song(&format!("盤/{p}.wav"), p, &p[..3], 1.0 + i as f64 / 5.0); }
    h.seen(None);
    h.edit("album", &[h.in_("甲1")], json!({"title": "甲盤", "year": 2001}));
    h.edit("album", &[h.in_("乙1")], json!({"title": "乙盤", "year": 2002}));
    h
}

impl Home {
    fn of(&self, titles: &[&str]) -> Vec<i64> { titles.iter().map(|t| self.one(&format!("SELECT id FROM tracks WHERE title='{t}'"))).collect() }
    fn in_(&self, title: &str) -> i64 { self.one(&format!("SELECT album_id FROM tracks WHERE title='{title}'")) }
    fn move_to(&self, titles: &[&str], album: &str) -> Option<i64> { self.edit("track", &self.of(titles), json!({"album": album})) }
    /// 畫面上的歌名、專輯、年份。
    fn seen_as(&self) -> Vec<String> { list(&self.db(), "SELECT t.title||'|'||a.title||'|'||COALESCE(a.year,'') FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY 1") }
}

/// 掃描還沒做完時接連更正，好幾次才一起重新整理：一次一次復原，專輯自己的更正都要在。關掉再開才整理也一樣。
#[test]
fn edits_made_before_the_index_catches_up() {
    for restart in [false, true] {
        let h = three();
        let was = h.seen_as();
        let mut hit = std::collections::HashSet::new();
        let mut now = |kind: &str, ids: &[i64], set: Value| {
            let (x, b) = edit::change(&mut h.db(), kind, ids, set.as_object().unwrap()).unwrap();
            hit.extend(x);
            b
        };
        let made = [
            now("track", &h.of(&["甲1", "甲2", "甲3"]), json!({"album": "新"})),
            now("album", &[h.in_("乙1")], json!({"title": "另外改的"})),
            now("track", &h.of(&["甲1", "甲2", "甲3"]), json!({"album": "更新"})),
            now("track", &h.of(&["乙1", "乙2"]), json!({"album": "丙"})),
        ];
        if restart { h.seen(None) } else { h.redo(&hit) }
        assert_eq!(h.seen_as()[4..], ["甲1|甲盤|2001", "甲2|甲盤|2001", "甲3|甲盤|2001"].map(String::from), "{restart}");
        for b in made.into_iter().rev() { assert_eq!(h.undo(b).1, 0); }
        assert_eq!(h.seen_as(), was, "{restart}");
    }
}

/// 前一次復原還沒重新整理完就按下一次（剛打開、正在掃描時）：和一次一次等它做完一樣。
#[test]
fn undoing_again_before_the_index_catches_up() {
    let undo_all = |h: &Home, made: &[Option<i64>]| {
        let mut hit = std::collections::HashSet::new();
        for b in made.iter().rev() { hit.extend(undo::run(&mut h.db(), b.unwrap(), &h.roots()).unwrap().hit); }
        h.redo(&hit);
    };
    // 整張改了名，又和別張的一部分改回來
    let h = three();
    let was = h.seen_as();
    undo_all(&h, &[h.move_to(&["乙1", "乙2"], "別"), h.move_to(&["丙2", "乙1", "乙2", "甲1"], "乙")]);
    assert_eq!(h.seen_as(), was);
    // 幾個資料夾一起改成「合輯」，其中一張本來就叫合輯
    let h = Home::new();
    for (i, p) in ["甲1", "甲2", "乙1", "乙2"].iter().enumerate() { h.song(&format!("{}/{p}.wav", &p[..3]), p, if i < 2 { "合輯" } else { "乙" }, 1.0 + i as f64 / 5.0); }
    h.seen(None);
    h.edit("album", &[h.in_("甲1")], json!({"title": "甲盤", "year": 2001}));
    let was = h.seen_as();
    undo_all(&h, &[h.move_to(&["甲1", "甲2", "乙1", "乙2"], "合輯"), h.move_to(&["甲1", "甲2"], "精選")]);
    assert_eq!(h.seen_as(), was);
}

/// 更正之後，檔案的標籤或位置在外面變過，才按復原。
#[test]
fn files_changed_outside_before_the_undo() {
    let own = |h: &Home, c: char| h.seen_as().into_iter().filter(|x| x.starts_with(c)).collect::<Vec<_>>();
    let retag = |h: &Home, titles: &[&str], album: &str| titles.iter().for_each(|t| h.song(&format!("盤/{t}.wav"), t, album, 6.0 + t.as_bytes()[3] as f64 / 9.0));
    // 填的名稱剛好和標籤一樣，後來標籤改了
    let h = three();
    let was = own(&h, '甲');
    let b = h.move_to(&["甲1", "甲2", "甲3"], "甲");
    retag(&h, &["甲1", "甲2", "甲3"], "改過的標籤");
    h.seen(None);
    h.undo(b);
    assert_eq!(own(&h, '甲'), was);
    // 整張改名之後，其中一首搬到別的資料夾，自己取了名稱
    let h = three();
    let b = h.move_to(&["甲1", "甲2", "甲3"], "新");
    fs::create_dir(h.root.join("架")).unwrap();
    fs::rename(h.root.join("盤/甲3.wav"), h.root.join("架/甲3.wav")).unwrap();
    h.seen(None);
    h.edit("album", &[h.in_("甲3")], json!({"title": "單曲"}));
    h.undo(b);
    assert_eq!(own(&h, '甲'), ["甲1|甲盤|2001", "甲2|甲盤|2001", "甲3|單曲|"]);
    // 標籤改成別張的名稱：復原後和那張在一起，自己的更正不能套給那張
    let h = three();
    let one = h.move_to(&["乙1", "乙2"], "乙");
    fs::remove_file(h.root.join("盤/乙2.wav")).unwrap();
    h.seen(None);
    let (two, three) = (h.move_to(&["乙1"], "甲"), h.move_to(&["丙1", "丙2", "乙1"], "丙"));
    retag(&h, &["乙1"], "丙");
    h.seen(None);
    for b in [three, two, one] { h.undo(b); }
    assert_eq!(own(&h, '丙'), ["丙1|丙|", "丙2|丙|"]);
}

/// 修正前的版本做的更正沒有記是不是整張搬的：照原本的規則，專輯的更正跟著走。
#[test]
fn edits_from_before_still_come_back() {
    let h = three();
    let was = h.seen_as();
    let b = h.move_to(&["甲1", "甲2", "甲3"], "新");
    h.db().execute("DELETE FROM lb_undo WHERE kind='album' AND batch=?", [b]).unwrap();
    h.undo(b);
    assert_eq!(h.seen_as(), was);
}

/// 先改一首、再整張改，照順序復原：手動配對與版本要回到看得到的那張。
#[test]
fn the_chosen_match_comes_back_too() {
    let h = three();
    let (was, id) = (h.seen_as(), h.in_("丙1"));
    h.db().execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','選的','user' FROM albums WHERE id=?", [id]).unwrap();
    h.db().execute("INSERT INTO lb_edition(key,grp) SELECT key,'' FROM albums WHERE id=?", [id]).unwrap();
    let shown = || { rondo_core::upkeep::rekey(&h.db()).unwrap(); list(&h.db(), "SELECT DISTINCT x.ref||COALESCE(e.grp,'沒有') FROM tracks t JOIN albums a ON a.id=t.album_id JOIN x_item x ON x.kind='album' AND x.key=a.key LEFT JOIN lb_edition e ON e.key=a.key WHERE t.title LIKE '丙%'") };
    assert_eq!(shown(), ["選的"]);
    let made = [h.move_to(&["丙1"], "別"), h.move_to(&["丙1", "丙2"], "別")];
    assert_eq!(shown(), ["選的"]);
    for b in made.into_iter().rev() { h.undo(b); }
    assert_eq!((shown(), h.seen_as()), (vec!["選的".to_string()], was));
}

/// 改錯之後沒有按復原，自己改回來：留在原本位置的就是它自己的更正，不能移開。
#[test]
fn moving_back_by_hand_finds_its_own_edits() {
    for gone in [false, true] {
        let h = three();
        let was = h.seen_as();
        h.move_to(&["乙1", "乙2"], "甲");
        // 原本在那裡的改了名，或被刪掉
        if gone { (1..=3).for_each(|i| fs::remove_file(h.root.join(format!("盤/甲{i}.wav"))).unwrap()); h.seen(None); } else { h.move_to(&["甲1", "甲2", "甲3"], "全集"); }
        h.move_to(&["乙1", "乙2"], "乙");
        let own = |l: Vec<String>| l.into_iter().filter(|x| x.starts_with('乙')).collect::<Vec<_>>();
        assert_eq!(own(h.seen_as()), own(was), "{gone}");
    }
}

/// 不照順序復原：位置被別張占住時，還不回去的先放在旁邊，那張走了再放回來；不能遺失，也不能套到別張。
#[test]
fn undone_out_of_order_nothing_is_lost() {
    // 併進比較大的，空出來的名稱被別張用走
    let h = three();
    let was = h.seen_as();
    let (one, two) = (h.move_to(&["乙1", "乙2"], "甲"), h.move_to(&["丙1", "丙2"], "乙"));
    h.undo(one);
    h.undo(two);
    assert_eq!(h.seen_as(), was);
    // 整張和別張的一部分改成新名稱，剩下的那首改成空出來的名稱
    let h = three();
    let was = h.seen_as();
    let (one, two) = (h.move_to(&["乙1", "乙2", "甲2", "甲3"], "別"), h.move_to(&["甲1"], "乙"));
    h.undo(one);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_edit WHERE value='\"乙盤\"'"), 1, "還在資料庫裡");
    h.undo(two);
    assert_eq!(h.seen_as(), was);
    // 帶過去的名稱之後又改過，原本的位置也被別張用走
    let h = three();
    h.edit("album", &[h.in_("乙1")], json!({"title": null}));
    let was = h.seen_as();
    let (one, two) = (h.move_to(&["甲1", "甲2", "甲3"], "乙"), h.move_to(&["丙1", "丙2"], "甲"));
    let new = h.edit("album", &[h.in_("甲1")], json!({"title": "新的名稱"}));
    h.undo(one);
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_edit WHERE value='\"甲盤\"'"), 1, "還在資料庫裡");
    h.undo(new);
    h.undo(two);
    assert_eq!(h.seen_as(), was);
}

/// 整張改名過去之後，才有同名稱的新歌加進來：復原時新歌不能留著別張的名稱與年份。
#[test]
fn songs_that_joined_later_do_not_keep_borrowed_edits() {
    let h = three();
    let mut was = h.seen_as();
    let b = h.move_to(&["甲1", "甲2", "甲3"], "新");
    h.song("盤/新來的.wav", "新來的", "新", 5.0);
    h.seen(None);
    h.undo(b);
    was.push("新來的|新|".into());
    was.sort();
    assert_eq!(h.seen_as(), was);
}

/// 一直合併再復原，資料庫不會越來越大。
#[test]
fn merging_and_undoing_leaves_nothing_behind() {
    let h = three();
    let count = || ["albums", "lb_edit", "lb_undo", "lb_todo", "lb_moved"].map(|t| h.one::<i64>(&format!("SELECT COUNT(*) FROM {t}")));
    let round = || {
        let made = [h.move_to(&["乙1", "乙2"], "甲"), h.move_to(&["丙1", "丙2"], "乙"), h.move_to(&["甲1", "甲2", "甲3", "乙1", "乙2"], "新")];
        for b in made.into_iter().rev() { h.undo(b); }
    };
    let was = h.seen_as();
    round();
    let first = count();
    (0..5).for_each(|_| round());
    assert_eq!((count(), h.seen_as()), (first, was));
}

/// 隨機更正好幾次，再由新到舊全部復原：每一步都要回到那時的樣子。
#[test]
fn everything_undone_is_where_it_began() {
    // `SEEDS=300` 跑前 300 組，`SEEDS=58..59` 只跑這一段
    let seeds = std::env::var("SEEDS").unwrap_or("60".into());
    let (from, to) = seeds.split_once("..").unwrap_or(("0", &seeds));
    let mut bad = vec![];
    for seed in from.parse().unwrap()..to.parse::<u64>().unwrap() {
        let mut r = fastrand::Rng::with_seed(seed);
        let h = Home::new();
        for (a, dir) in ["甲", "乙", "丙"].iter().enumerate() {
            (1..=3).for_each(|i| h.song(&format!("{dir}/{i}.wav"), &format!("{dir}{i}"), dir, 0.2 + a as f64 + i as f64 / 5.0));
        }
        h.seen(None);
        let (mut was, mut log) = (vec![], vec![]);
        for step in 0..9 {
            let kind = ["track", "track", "album", "album", "person"][r.usize(0..5)];
            let ids = lib::ids(&h.db(), match kind { "track" => "SELECT id FROM tracks ORDER BY id", "album" => "SELECT id FROM albums WHERE n>0 ORDER BY id", _ => "SELECT id FROM people WHERE n>0 ORDER BY id" }, vec![]).unwrap();
            let some: Vec<i64> = ids.into_iter().filter(|_| r.bool()).collect();
            if some.is_empty() { continue }
            let word = ["甲", "乙", "新", "別"][r.usize(0..4)];
            let set = match (kind, r.usize(0..5)) {
                ("track", 0..3) => json!({"album": word}),
                ("track", 3) => json!({"album": null, "title": word}),
                ("track", _) => json!({"artist": [{"name": word}], "disc": 2}),
                ("album", 0) => json!({"title": null}),
                ("album", 1..3) => json!({"title": word}),
                ("album", _) => json!({"artist": [{"name": word}], "year": 1990 + step}),
                _ => json!({"name": word}),
            };
            let before = (h.edits(), h.shown());
            let b = h.edit(kind, &some, set.clone());
            log.push(format!("{kind} {some:?} {set}"));
            if b.is_some() { was.push((b, before, log.len())); }
        }
        while let Some((b, before, n)) = was.pop() {
            let skipped = h.undo(b).1;
            if skipped > 0 || (h.edits(), h.shown()) != before {
                bad.push(format!("{seed} 第 {n} 步（跳過 {skipped}）\n{}\n後來做過又復原的\n{}\n要 {before:?}\n是 {:?}", log[..n].join("\n"), log[n..].join("\n"), (h.edits(), h.shown())));
                break;
            }
        }
    }
    assert!(bad.is_empty(), "{} 組\n{}", bad.len(), bad[..bad.len().min(3)].join("\n\n"));
}

/// 做到一半失敗：更正和復原紀錄都沒有動。
#[test]
fn half_a_change_is_never_kept() {
    let h = Home::two();
    let ids: Vec<i64> = ["甲/1.wav", "甲/2.wav", "甲/3.wav"].iter().map(|p| h.id(p)).collect();
    h.edit("track", &ids[..1], json!({"title": "A"}));
    let b = h.edit("track", &ids, json!({"title": "B"}));
    let all = || (h.edits(), list(&h.db(), "SELECT batch||key||COALESCE(old,'-')||COALESCE(new,'-') FROM lb_undo ORDER BY 1"), list(&h.db(), "SELECT id||'|'||n FROM lb_batch ORDER BY 1"), list(&h.db(), "SELECT kind||id FROM lb_todo"));
    let was = all();
    h.db().execute_batch(&format!("CREATE TRIGGER t1 BEFORE UPDATE ON lb_edit WHEN NEW.key='{0}' BEGIN SELECT RAISE(ABORT,'磁碟已滿'); END; CREATE TRIGGER t2 BEFORE DELETE ON lb_edit WHEN OLD.key='{0}' BEGIN SELECT RAISE(ABORT,'磁碟已滿'); END;", h.path("甲/3.wav"))).unwrap();
    assert!(edit::change(&mut h.db(), "track", &ids, json!({"title": "C"}).as_object().unwrap()).is_err());
    assert!(undo::run(&mut h.db(), b.unwrap(), &h.roots()).is_err());
    assert_eq!(all(), was);
}

const MANY: usize = 20_000;

/// 只有資料庫、沒有真的檔案的兩萬首，每張十首；雙數的本來就改過。
fn many() -> Home {
    let h = Home::new();
    let mut db = h.db();
    let tx = db.transaction().unwrap();
    for i in 0..MANY {
        let (path, tags) = (h.path(&format!("{}/{i:05}.flac", i / 10)), json!({"ok": true, "title": format!("曲{i}"), "artist": ["甲"], "album": format!("盤{}", i / 10), "track": i % 10 + 1}));
        tx.execute("INSERT INTO files(id,path,mtime,size,tags,added) VALUES(?,?,1,?,?,7)", params![i as i64 + 1, path, i as i64, tags.to_string()]).unwrap();
        if i % 2 == 0 {
            tx.execute("INSERT INTO lb_edit VALUES('track',?,'title',?,1)", params![path, json!(format!("A{i}")).to_string()]).unwrap();
        }
    }
    tx.commit().unwrap();
    lib::rebuild(&mut db, &h.roots()).unwrap();
    h
}

#[test]
fn twenty_thousand_at_once() {
    let h = many();
    let ids: Vec<i64> = (1..=MANY as i64).collect();
    let was = h.edits();
    let time = |what: &str, at: Instant| { let t = at.elapsed(); eprintln!("{what} {t:?}"); assert!(t < Duration::from_secs(20), "{what} {t:?}") };
    let at = Instant::now();
    let (_, b) = edit::change(&mut h.db(), "track", &ids, json!({"title": "B", "artist": [{"name": "錯的人"}], "genre": "錯"}).as_object().unwrap()).unwrap();
    time("改", at);
    let at = Instant::now();
    assert_eq!(undo::recent(&h.db()).unwrap()[0]["n"], MANY);
    time("列出", at);
    let at = Instant::now();
    let r = undo::run(&mut h.db(), b.unwrap(), &h.roots()).unwrap();
    time("復原", at);
    assert_eq!((r.done, r.skipped, r.hit.len()), (MANY, 0, MANY / 10));
    let at = Instant::now();
    h.redo(&r.hit);
    time("重新整理", at);
    assert_eq!(h.edits(), was);
    // 太多次、太多筆時清掉舊的；最近一次一定留著
    for i in 0..4 {
        edit::change(&mut h.db(), "track", &ids, json!({"title": format!("{i}"), "genre": format!("{i}")}).as_object().unwrap()).unwrap();
    }
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM lb_batch"), h.one::<i64>("SELECT COUNT(*) FROM lb_undo")), (2, 80_000));
    for i in 0..120 {
        edit::change(&mut h.db(), "track", &ids[..1], json!({"title": format!("單{i}")}).as_object().unwrap()).unwrap();
    }
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM lb_batch"), h.one::<i64>("SELECT COUNT(*) FROM lb_undo")), (100, 100));
}

/// 給下一項用的：在另一個程序裡一直改、一直復原。
#[test]
fn works_in_another_process() {
    let Ok(data) = std::env::var("RONDO_UNDO") else { return };
    let mut db = lib::connect(&PathBuf::from(data).join("library.db")).unwrap();
    let ids: Vec<i64> = (1..=MANY as i64).collect();
    loop {
        let (_, b) = edit::change(&mut db, "track", &ids, json!({"title": "B"}).as_object().unwrap()).unwrap();
        undo::run(&mut db, b.unwrap(), &[]).unwrap();
    }
}

/// 不管停在哪一刻，不是全部改了就是全部沒改；改了的一定可以復原。
#[test]
fn survives_being_killed() {
    let h = many();
    let was = h.edits();
    let mut seen = [0, 0];
    for wait in [150, 400, 650, 900, 1150, 1400, 1700, 2000] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "works_in_another_process"]).env("RONDO_UNDO", &h.data).stdout(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(wait));
        child.kill().unwrap();
        child.wait().unwrap();
        let n: i64 = h.one("SELECT COUNT(*) FROM lb_edit WHERE value='\"B\"'");
        assert!(n == 0 || n == MANY as i64, "{wait} 毫秒：改了 {n}");
        assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_undo"), n);
        seen[usize::from(n > 0)] += 1;
        if n > 0 {
            let b = undo::recent(&h.db()).unwrap()[0]["id"].as_i64().unwrap();
            assert_eq!(undo::run(&mut h.db(), b, &h.roots()).unwrap().done, MANY);
        }
        assert_eq!(h.edits(), was);
    }
    eprintln!("沒改 {}、改了 {}", seen[0], seen[1]);
}

/// 換掉的封面留到不能復原為止。
#[test]
fn covers_come_back() {
    let h = Home::two();
    let png = |c: u8| { let mut b = Vec::new(); image::RgbImage::from_pixel(600, 600, image::Rgb([c, 20, 20])).write_to(&mut std::io::Cursor::new(&mut b), image::ImageFormat::Png).unwrap(); b };
    let add = |c| edit::add_cover(&h.db(), &h.data.join("covers"), &png(c)).unwrap();
    let ids = [h.album("甲/1.wav"), h.album("乙/1.wav")];
    h.edit("album", &ids[..1], json!({"cover": add(200)}));
    let was = (h.edits(), h.shown());
    let b = h.edit("album", &ids, json!({"cover": add(90)}));
    h.db().execute("UPDATE lb_cover SET at=1", []).unwrap();
    h.edit("track", &[h.id("甲/1.wav")], json!({"year": 1})); // 會清掉沒在用的
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_cover"), 2);
    let undone = h.undo(b);
    h.undo(undo::recent(&h.db()).unwrap()[0]["id"].as_i64());
    assert_eq!((undone, h.edits(), h.shown()), ((2, 0), was.0, was.1));
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM lb_cover"), 1);
}

/// 依檔名編曲號也是一次改很多。
#[test]
fn numbering_can_be_undone() {
    let h = Home::new();
    for i in 1..=3 { h.song(&format!("甲/0{i} 曲.wav"), &format!("曲{i}"), "甲", 1.0 + i as f64 / 5.0); }
    h.seen(None);
    h.edit("track", &[h.id("甲/01 曲.wav")], json!({"track": 9}));
    let was = h.edits();
    let (hit, b) = tidy::renumber(&mut h.db(), h.album("甲/01 曲.wav")).unwrap();
    h.redo(&hit);
    assert_ne!(h.edits(), was);
    assert_eq!((h.undo(b), h.edits()), ((1, 0), was)); // 另外兩首本來就對
}

/// 備份、還原、匯出、修復都帶著；沒有這兩張表的舊備份也能還原。
#[test]
fn backups_carry_it() {
    let h = Home::two();
    lib::kv_set(&h.db(), "folders", &json!(h.roots())).unwrap();
    let ids = [h.id("甲/1.wav"), h.id("甲/2.wav")];
    h.edit("track", &ids[..1], json!({"title": "A"}));
    let was = h.edits();
    let b = h.edit("track", &ids, json!({"title": "B"}));
    let out = h.tmp.path().join("備份");
    fs::create_dir(&out).unwrap();
    let file = backup::make(&h.data, &out, Kind::Manual).unwrap();

    let v: Value = serde_json::from_str(&fs::read_to_string(export::export(&h.data, &out).unwrap().join("rondo.json")).unwrap()).unwrap();
    let x = &v["recent_edits"][0];
    assert_eq!((&x["kind"], x["changes"].as_array().unwrap().len()), (&json!("track"), 2), "{v}");
    let c = x["changes"].as_array().unwrap().iter().find(|c| c["key"] == json!(h.path("甲/1.wav"))).unwrap();
    assert_eq!((&c["field"], &c["before"], &c["after"]), (&json!("title"), &json!("A"), &json!("B")));

    h.undo(b);
    h.edit("track", &ids, json!({"title": "還原前"}));
    backup::prepare(&h.data, &file).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert_eq!((h.undo(b), h.edits()), ((2, 0), was.clone()));
    // 用過的編號不再用
    assert!(h.edit("track", &ids, json!({"title": "B"})) > b);

    // 舊的備份
    h.db().execute_batch("DROP TABLE lb_undo; DROP TABLE lb_batch").unwrap();
    let raw = Connection::open(h.live()).unwrap();
    assert_eq!(raw.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('lb_undo','lb_batch')", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    let old = backup::make(&h.data, &out, Kind::Manual).unwrap();
    export::export(&h.data, &out).unwrap();
    drop(raw);
    backup::prepare(&h.data, &old).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert!(undo::recent(&h.db()).unwrap().is_empty());
    let b = h.edit("track", &ids[..1], json!({"title": "再改"}));
    assert_eq!(h.undo(b), (1, 0));

    // 修復：壞掉的是別張表，這兩張從損壞的檔案裡讀回來
    let b = h.edit("track", &ids[..1], json!({"title": "損壞前"}));
    h.db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    let (at, size): (i64, i64) = (h.one("SELECT rootpage FROM sqlite_master WHERE name='credits'"), h.one("PRAGMA page_size"));
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = fs::File::options().write(true).open(h.live()).unwrap();
        f.seek(SeekFrom::Start(((at - 1) * size) as u64)).unwrap();
        f.write_all(&vec![0xA5; size as usize]).unwrap();
    }
    assert!(mend::look(&h.data));
    mend::run(&h.data).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert_eq!(h.undo(b), (1, 0));
}

/// 復原之後、索引還沒跟上時做的備份，還原之後也要一樣。
#[test]
fn a_backup_made_before_the_index_catches_up() {
    let undo_only = |h: &Home, b: Option<i64>| drop(undo::run(&mut h.db(), b.unwrap(), &h.roots()).unwrap());
    let through = |h: &Home| {
        lib::kv_set(&h.db(), "folders", &json!(h.roots())).unwrap();
        let out = h.tmp.path().join("備份");
        fs::create_dir_all(&out).unwrap();
        backup::prepare(&h.data, &backup::make(&h.data, &out, Kind::Manual).unwrap()).unwrap();
        backup::apply(&h.data).unwrap().unwrap();
        h.seen_as()
    };
    // 那張原本的歌都刪了，只剩借放的一首：放回原處不是整張搬家
    let h = three();
    let b = h.move_to(&["丙1"], "甲");
    (1..=3).for_each(|i| fs::remove_file(h.root.join(format!("盤/甲{i}.wav"))).unwrap());
    h.seen(None);
    undo_only(&h, b);
    assert_eq!(through(&h)[..2], ["丙1|丙|", "丙2|丙|"].map(String::from));
    // 還不回去、放在旁邊的更正
    let h = three();
    let was = h.seen_as();
    let (one, two) = (h.move_to(&["乙1", "乙2"], "甲"), h.move_to(&["丙1", "丙2"], "乙"));
    h.undo(one);
    undo_only(&h, two);
    assert_eq!(through(&h), was);
}

/// 從網頁的要求開始。
#[tokio::test]
async fn through_the_api() {
    let h = Home::two();
    lib::kv_set(&h.db(), "folders", &json!(h.roots())).unwrap();
    let ids = [h.id("甲/1.wav"), h.id("乙/1.wav")];
    let Some(r) = server::Rig::new(&h.data, None).await else { return };
    let post = async |path: &str, v: Value| { let x = r.post(path, &v.to_string()).await; assert_eq!(x.0, 200, "{path} {v}：{}", x.1); x.1 };
    server::until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    let titles = async || r.json(&format!("/api/rows?ids={},{}", ids[0], ids[1])).await.as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    post("/api/edit", json!({"kind": "track", "ids": [ids[0]], "set": {"title": "A"}})).await;
    let b = post("/api/edit", json!({"kind": "track", "ids": ids, "set": {"title": "B"}})).await["batch"].clone();
    assert!(b.is_i64());
    assert_eq!(titles().await, ["B", "B"]);
    let v = r.json("/api/edit/undo").await;
    assert_eq!((&v[0]["id"], &v[0]["kind"], &v[0]["n"], &v[0]["fields"], &v[0]["name"]), (&b, &json!("track"), &json!(2), &json!(["title"]), &Value::Null), "{v}");
    assert_eq!(v.as_array().unwrap().len(), 1, "第一次的之後又改過");
    let v = post("/api/edit/undo", json!({"batch": b})).await;
    assert_eq!((&v["done"], &v["skipped"]), (&json!(2), &json!(0)));
    assert_eq!(titles().await, ["A", "乙1"]);
    assert_eq!(r.json("/api/edit/undo").await[0]["name"], "A", "只改一項的說是哪一項");
    for v in [json!({"batch": b}), json!({"batch": "x"}), json!({})] {
        assert_eq!(r.post("/api/edit/undo", &v.to_string()).await.0, 400, "{v}");
    }
    r.stop().await;
}

/// 專輯的筆記：可以分行、搜得到、清空就沒有、可以復原；音檔的專輯名稱改了也跟著。
#[tokio::test]
async fn a_note_on_an_album() {
    let h = Home::two();
    lib::kv_set(&h.db(), "folders", &json!(h.roots())).unwrap();
    let id = h.album("甲/1.wav");
    let Some(r) = server::Rig::new(&h.data, None).await else { return };
    server::until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    let set = async |v: Value| r.post("/api/edit", &json!({"kind": "album", "ids": [id], "set": {"note": v}}).to_string()).await;
    let note = async || r.json(&format!("/api/albums/{id}")).await["jot"].clone();
    let found = async |q: &str| r.json(&format!("/api/search?q={}", q.bytes().map(|b| format!("%{b:02X}")).collect::<String>())).await["albums"].as_array().unwrap().iter().map(|a| a["id"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(note().await, Value::Null);
    assert!(found("簽名").await.is_empty());
    let first = json!(set(json!("  C86 會場買的，\r\n有簽名\n")).await.1["batch"]);
    assert_eq!(note().await, "C86 會場買的，\n有簽名");
    for q in ["簽名", "c86", "簽名 c86", "Ｃ８６"] {
        assert_eq!(found(q).await, [id], "{q}");
    }
    assert!(found("簽名 c99").await.is_empty(), "每個詞都要有");
    assert!(found("簽").await.is_empty(), "一個字的不找筆記");
    // 不能存的
    for v in [json!(""), json!("  \n"), json!(3), json!("a\u{7}b"), json!("長".repeat(2001))] {
        assert_eq!(set(v.clone()).await.0, 400, "{v}");
    }
    assert_eq!(set(json!("長".repeat(2000))).await.0, 200);
    assert_eq!(r.post("/api/edit", &json!({"kind": "track", "ids": [h.id("甲/1.wav")], "set": {"note": "x"}}).to_string()).await.0, 400, "只有專輯有");
    // 又改過了，第一次的不能復原；清空之後復原得回來
    let gone = set(Value::Null).await.1["batch"].clone();
    assert_eq!((note().await, found("簽名").await), (Value::Null, vec![]));
    assert_eq!(r.post("/api/edit/undo", &json!({"batch": gone}).to_string()).await.0, 200);
    assert_eq!(note().await, "長".repeat(2000));
    assert!(first.is_i64());
    // 改了專輯名稱還是同一張
    assert_eq!(set(json!("留著")).await.0, 200);
    assert_eq!(r.post("/api/edit", &json!({"kind": "album", "ids": [id], "set": {"title": "新名稱"}}).to_string()).await.0, 200);
    assert_eq!((note().await, found("留著").await), (json!("留著"), vec![id]));
    r.stop().await;
}

/// CD 盒的貼紙：代號不會變，不算更正；資料夾搬家、改了專輯名稱、檔案的標籤改了，舊貼紙還是開那一張。
#[tokio::test]
async fn a_sticker_keeps_working() {
    use rondo_core::sticker;
    let h = Home::two();
    lib::kv_set(&h.db(), "folders", &json!(h.roots())).unwrap();
    let id = h.album("甲/1.wav");
    let first = sticker::codes(&mut h.db(), &[id, id, 999_999]).unwrap();
    assert_eq!(first.len(), 1, "重複的、不在的都略過");
    let code = first[0]["code"].as_str().unwrap().to_string();
    assert_eq!((code.len(), first[0]["title"].as_str()), (8, Some("甲")));
    assert_eq!(sticker::codes(&mut h.db(), &[id]).unwrap(), first, "再印一次是同一個");
    let other = sticker::codes(&mut h.db(), &[h.album("乙/1.wav")]).unwrap()[0]["code"].as_str().unwrap().to_string();
    assert_ne!(other, code);
    let same = |what: &str, p: &str| {
        assert_eq!(sticker::find(&h.db(), &code).unwrap(), Some(h.album(p)), "{what}");
        assert_ne!(sticker::find(&h.db(), &other).unwrap(), Some(h.album(p)), "{what}");
    };
    same("剛印好", "甲/1.wav");
    assert_eq!(sticker::find(&h.db(), "ZZZZZZZZ").unwrap(), None);
    assert!(edit::all(&h.db(), 50, 0).unwrap().is_empty(), "不列在更正過的項目");
    h.edit("album", &[id], json!({"title": "新名稱"}));
    same("改了專輯名稱", "甲/1.wav");
    fs::rename(h.root.join("甲"), h.root.join("搬家")).unwrap();
    h.seen(None);
    same("資料夾換了位置", "搬家/1.wav");
    (1..=3).for_each(|i| h.song(&format!("搬家/{i}.wav"), &format!("甲{i}"), "檔案裡的新名稱", 1.0 + i as f64 / 5.0));
    h.seen(None);
    same("檔案的標籤改了", "搬家/1.wav");
    // 從網頁來的：沒有開放手機時沒有位址，也就沒有 QR code
    let Some(r) = server::Rig::new(&h.data, None).await else { return };
    server::until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    let now = h.album("搬家/1.wav");
    assert_eq!(r.json(&format!("/api/sticker/{}", code.to_lowercase())).await["id"], now);
    let (status, v) = r.post("/api/stickers", &json!({"ids": [now]}).to_string()).await;
    assert_eq!((status, &v["bases"], &v["list"][0]["code"], &v["list"][0]["qr"]), (200, &json!([]), &json!(code), &Value::Null));
    assert_eq!(r.post("/api/stickers", r#"{"ids":["x"]}"#).await.0, 400);
    r.stop().await;
}

/// 找不到檔案的最愛列得出來，檔案回來就不列；最愛一直都在。
#[test]
fn favorites_without_a_file_are_listed() {
    let h = Home::two();
    let id = h.album("甲/1.wav");
    let one = |sql: &str| -> i64 { h.db().query_row(sql, [], |r| r.get(0)).unwrap() };
    h.db().execute("INSERT INTO likes SELECT path,at FROM (SELECT t.path,t.id at FROM tracks t WHERE t.album_id=?)", [id]).unwrap();
    let n = one("SELECT COUNT(*) FROM likes");
    let lost = || rondo_core::browse::lost(&h.db()).unwrap();
    assert!(n > 1 && lost().is_empty());
    h.db().execute("INSERT INTO likes VALUES(?,99)", [h.root.join("沒了/歌名.wav").to_str().unwrap()]).unwrap();
    assert_eq!(lost().iter().map(|x| x["title"].clone()).collect::<Vec<_>>(), ["歌名.wav"]);
    assert_eq!(one("SELECT COUNT(*) FROM likes"), n + 1);
}
