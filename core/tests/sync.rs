//! 自動更新：只看有變動的路徑，結果要和整個重建相同；移動的檔案要認得；磁碟不見時什麼都不能少。
mod common;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{edit, editions, index, library as lib};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

struct Rig {
    tmp: tempfile::TempDir,
    db: PathBuf,
    cache: PathBuf,
    root: PathBuf,
}

/// 測試裡的相對路徑都用 `/`；資料庫裡是系統的寫法。
fn s(p: &Path) -> String {
    lib::normpath(p.to_str().unwrap())
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("音樂 庫").tempdir().unwrap();
        let (db, cache, root) = (tmp.path().join("library.db"), tmp.path().join("covers"), tmp.path().join("音樂"));
        fs::create_dir(&cache).unwrap();
        fs::create_dir(&root).unwrap();
        Self { tmp, db, cache, root }
    }

    fn roots(&self) -> Vec<String> {
        vec![s(&self.root)]
    }

    fn scan(&self) -> lib::Summary {
        sync::scan(&self.db, &self.cache, &self.roots(), &Options::default()).unwrap()
    }

    fn refresh(&self, paths: &[&str]) -> lib::Summary {
        let paths: Vec<String> = paths.iter().map(|p| s(&self.root.join(p))).collect();
        sync::refresh(&self.db, &self.cache, &self.roots(), &paths, &Options::default()).unwrap()
    }

    fn open(&self) -> Connection {
        lib::connect(&self.db).unwrap()
    }

    fn song(&self, p: &str, album: &str, title: &str, sec: f64) {
        wav(&self.root.join(p), sec, title.len() as u8, &[("title", title), ("artist", "くろむ (CV. 東山奈央)"), ("album", album)]);
    }

    fn id(&self, p: &str) -> i64 {
        self.open().query_row("SELECT t.id FROM tracks t JOIN files f ON f.id=t.id WHERE t.path=? AND f.path=t.path", [s(&self.root.join(p))], |r| r.get(0)).unwrap_or(-1)
    }

    fn mv(&self, a: &str, b: &str) {
        let to = self.root.join(b);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(self.root.join(a), to).unwrap();
    }

    fn liked(&self) -> Vec<i64> {
        lib::track_ids(&self.open(), "liked").unwrap()
    }
}

/// 推導出來的全部內容。編號也要相同。
fn dump(db: &Connection) -> Vec<(String, BTreeSet<String>)> {
    ["SELECT * FROM albums WHERE n>0", "SELECT * FROM tracks", "SELECT id,key,name,is_char,n,norm FROM people WHERE n>0 OR id IN (SELECT person_id FROM album_artists)", "SELECT * FROM credits", "SELECT * FROM album_artists",
     "SELECT * FROM lb_spell", "SELECT * FROM lb_same"].iter().map(|q| {
        let mut st = db.prepare(q).unwrap();
        let n = st.column_count();
        let rows = st.query_map([], |r| Ok((0..n).map(|i| lib::cell(r.get_ref(i).unwrap()).to_string()).collect::<Vec<_>>().join("|"))).unwrap();
        (q.to_string(), rows.map(Result::unwrap).collect())
    }).collect()
}

/// 局部更新之後，整個重建不應該有任何不同。
fn same_as_rebuild(r: &Rig, what: &str) {
    let (copy, db) = (r.tmp.path().join("copy.db"), r.open());
    let _ = fs::remove_file(&copy);
    db.execute("VACUUM INTO ?", [s(&copy)]).unwrap();
    let mut c = lib::open(&copy).unwrap();
    index::rebuild(&mut c, &r.roots()).unwrap();
    editions::group(&mut c).unwrap();
    for (a, b) in dump(&db).into_iter().zip(dump(&c)) {
        let (x, y): (Vec<_>, Vec<_>) = (a.1.difference(&b.1).collect(), b.1.difference(&a.1).collect());
        assert!(x.is_empty() && y.is_empty(), "{what}：{}\n局部 {x:#?}\n重建 {y:#?}", a.0);
    }
    // 剛重建好的，核對起來一定是對的
    assert!(index::recheck(&mut c, &r.roots()).unwrap(), "{what}：核對");
}

/// 按了重新掃描時先核對：什麼都沒變就不寫；任何一張表的任何一欄不對、少一列、多一列，都要修好。
#[test]
fn a_rescan_repairs_any_damage() {
    let r = Rig::new();
    for (d, n) in [("甲", 3), ("乙", 2), ("乙 (限定盤)", 2)] {
        (0..n).for_each(|i| r.song(&format!("{d}/{i}.wav"), d, &format!("{d}{i}"), 1.0 + i as f64 / 5.0));
    }
    wav(&r.root.join("甲/9.wav"), 2.0, 9, &[("title", "合唱"), ("artist", "東山奈央、村瀬歩 feat. 本渡楓"), ("album", "甲"), ("albumartist", "東山奈央"), ("composer", "村瀬歩")]);
    r.scan();
    let mut db = r.open();
    let id = |db: &Connection, name: &str| db.query_row("SELECT id FROM people WHERE name=?", [name], |r| r.get::<_, i64>(0)).unwrap();
    let who = id(&db, "村瀬歩");
    edit::set(&mut db, "person", &[who], json!({"name": "別的寫法"}).as_object().unwrap()).unwrap();
    // 還沒整理的更正不能略過
    assert!(!index::recheck(&mut db, &r.roots()).unwrap());
    let (good, all) = (dump(&db), |db: &mut Connection| index::recheck(db, &r.roots()).unwrap());
    assert!(all(&mut db) && good.iter().all(|x| !x.1.is_empty()));
    let mut tried = 0;
    for (t, skip) in [("albums", &["id", "cover", "cover_sig"][..]), ("tracks", &[]), ("credits", &[]), ("album_artists", &[]), ("lb_spell", &[]), ("people", &["id"])] {
        let cols: Vec<String> = db.prepare(&format!("SELECT name FROM pragma_table_info('{t}')")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        // 人物的鍵改了，那個人就是新的編號，和重建一樣
        let sets = cols.iter().filter(|c| !skip.contains(&c.as_str()) && (t, c.as_str()) != ("people", "key") && (t, c.as_str()) != ("albums", "key"));
        let key = if t == "lb_spell" { "(person_id,album_id,name)=(SELECT person_id,album_id,name FROM lb_spell LIMIT 1)" } else { "rowid=(SELECT MAX(rowid) FROM TT)" }.replace("TT", t);
        for how in sets.map(|c| format!("UPDATE OR REPLACE {t} SET {c}=CASE WHEN {c} IS NULL THEN 7 WHEN typeof({c})='text' THEN {c}||'x' ELSE {c}+1 END WHERE {key}")).chain((t != "people" && t != "albums").then(|| format!("DELETE FROM {t} WHERE {key}")))
            .chain((t == "credits" || t == "album_artists").then(|| format!("INSERT INTO {t} SELECT * FROM {t} WHERE {key}"))) {
            assert_eq!(db.execute(&how, []).unwrap(), 1, "{how}");
            assert!(!all(&mut db), "沒看出來：{how}");
            assert_eq!(dump(&db), good, "{how}");
            assert!(all(&mut db), "{how}");
            tried += 1;
        }
    }
    assert!(tried > 40, "{tried}");
}

#[test]
fn new_album_only_reads_new_files() {
    let r = Rig::new();
    r.song("甲/01.wav", "甲", "一", 1.0);
    r.song("甲/02.wav", "甲", "二", 1.2);
    assert_eq!(r.scan().added, 2);
    let old = r.id("甲/01.wav");
    r.song("乙/01.wav", "乙", "三", 1.4);
    r.song("乙/02.wav", "乙", "四", 1.6);
    // 沒說有變動的不會去看
    fs::write(r.root.join("甲/02.wav"), "壞掉").unwrap();
    let got = r.refresh(&["乙"]);
    assert_eq!((got.added, got.removed, got.moved, got.errors), (2, 0, 0, 0));
    assert_eq!((lib::albums(&r.open()).unwrap().len(), r.id("甲/01.wav")), (2, old));
    same_as_rebuild(&r, "新增");
    // 沒有變動就什麼都不寫
    let before = r.open().query_row("PRAGMA data_version", [], |x| x.get::<_, i64>(0)).unwrap();
    let got = r.refresh(&["乙", "乙/01.wav"]);
    assert!(!got.changed() && got.unsure.is_empty());
    assert_eq!(r.open().query_row("PRAGMA data_version", [], |x| x.get::<_, i64>(0)).unwrap(), before);
}

#[test]
fn moved_files_keep_everything() {
    let r = Rig::new();
    for (i, t) in ["一", "二", "三"].iter().enumerate() {
        r.song(&format!("甲/0{i} {t}.wav"), "甲", t, 1.0 + i as f64 / 5.0);
    }
    r.scan();
    let ids: Vec<i64> = [("甲/00 一.wav"), ("甲/01 二.wav"), ("甲/02 三.wav")].iter().map(|p| r.id(p)).collect();
    let mut db = r.open();
    // 別的功能自己的表，這裡完全不認識
    db.execute_batch("CREATE TABLE zz_item(list INT, path TEXT, note TEXT, PRIMARY KEY(list,path)); INSERT INTO zz_item SELECT 1,path,'x' FROM files; CREATE TABLE zz_gain(path TEXT PRIMARY KEY, g REAL); INSERT INTO zz_gain SELECT path,id FROM files;").unwrap();
    lib::like(&db, ids[0], true).unwrap();
    lib::played(&db, ids[1], 5.0).unwrap();
    let aid = lib::albums(&db).unwrap()[0]["id"].as_i64().unwrap();
    edit::set(&mut db, "track", &[ids[2]], json!({"title": "改過的歌名"}).as_object().unwrap()).unwrap();
    edit::set(&mut db, "album", &[aid], json!({"title": "改過的專輯", "year": 2001}).as_object().unwrap()).unwrap();
    editions::change(&mut db, "split", &[aid]).unwrap();
    let title = |r: &Rig, id: i64| lib::tracks_by_id(&r.open(), &[id]).unwrap()[0].clone();
    let check = |r: &Rig, what: &str, files: [&str; 3]| {
        assert_eq!(files.map(|f| r.id(f)).to_vec(), ids, "{what}");
        let db = r.open();
        assert_eq!(r.liked(), [ids[0]], "{what}");
        assert_eq!(lib::track_ids(&db, "recent").unwrap(), [ids[1]], "{what}");
        let t = title(r, ids[2]);
        assert_eq!((&t["title"], &t["album"], &t["album_id"]), (&json!("改過的歌名"), &json!("改過的專輯"), &json!(aid)), "{what}");
        for t in ["zz_item", "zz_gain"] {
            assert_eq!(db.query_row(&format!("SELECT COUNT(*) FROM {t} x JOIN files f ON f.path=x.path"), [], |r| r.get::<_, i64>(0)).unwrap(), 3, "{what} {t}");
        }
        assert_eq!(db.query_row("SELECT COUNT(*) FROM lb_edition e JOIN albums a ON a.key=e.key WHERE a.n=3", [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{what}");
        same_as_rebuild(r, what);
    };
    // 整個資料夾改名：不必重讀
    r.mv("甲", "新的名字");
    let got = r.refresh(&["甲", "新的名字"]);
    assert_eq!((got.moved, got.added, got.removed), (3, 0, 0));
    check(&r, "資料夾改名", ["新的名字/00 一.wav", "新的名字/01 二.wav", "新的名字/02 三.wav"]);
    // 檔案改名，兩個互換名字
    r.mv("新的名字/00 一.wav", "新的名字/x.wav");
    r.mv("新的名字/01 二.wav", "新的名字/00 一.wav");
    r.mv("新的名字/x.wav", "新的名字/01 二.wav");
    r.mv("新的名字/02 三.wav", "新的名字/別的名字.wav");
    assert_eq!(r.refresh(&["新的名字"]).moved, 3);
    check(&r, "互換", ["新的名字/01 二.wav", "新的名字/00 一.wav", "新的名字/別的名字.wav"]);
    // 關著的時候搬到更深的地方，用整個掃描找到
    r.mv("新的名字", "歌手/2001/甲");
    assert_eq!(r.scan().moved, 3);
    check(&r, "整個掃描", ["歌手/2001/甲/01 二.wav", "歌手/2001/甲/00 一.wav", "歌手/2001/甲/別的名字.wav"]);
    // 先不見、過一陣子才在別處出現
    let away = r.tmp.path().join("別處");
    r.song("另一張/1.wav", "另一張", "無關", 3.0);
    r.scan();
    fs::rename(r.root.join("歌手"), &away).unwrap();
    assert_eq!(r.refresh(&["歌手"]).removed, 3);
    assert!(r.liked().is_empty());
    r.song("另一張/2.wav", "另一張", "也無關", 3.2); // 新檔案不能拿走舊的編號
    r.refresh(&["另一張/2.wav"]);
    fs::rename(&away, r.root.join("回來了")).unwrap();
    assert_eq!(r.refresh(&["回來了"]).added, 3);
    check(&r, "回來", ["回來了/2001/甲/01 二.wav", "回來了/2001/甲/00 一.wav", "回來了/2001/甲/別的名字.wav"]);
}

#[test]
fn copied_then_deleted_and_retagged() {
    let r = Rig::new();
    r.song("甲/1.wav", "甲", "一", 1.0);
    r.song("乙/1.wav", "乙", "二", 2.0);
    r.song("乙/2.wav", "乙", "三", 2.2);
    r.scan();
    lib::like(&r.open(), r.id("甲/1.wav"), true).unwrap();
    // 跨磁碟搬移：先複製，之後才刪原本的
    fs::create_dir(r.root.join("丙")).unwrap();
    fs::copy(r.root.join("甲/1.wav"), r.root.join("丙/1.wav")).unwrap();
    r.refresh(&["丙"]);
    assert_eq!(r.liked(), [r.id("甲/1.wav")]);
    fs::remove_dir_all(r.root.join("甲")).unwrap();
    assert_eq!(r.refresh(&["甲"]).removed, 1);
    assert_eq!(r.liked(), [r.id("丙/1.wav")]);
    // 同一批裡改了 tag 又換了資料夾
    let id = r.id("乙/1.wav");
    fs::remove_file(r.root.join("乙/1.wav")).unwrap();
    r.song("丁/1.wav", "丁", "改了歌名", 2.0);
    r.refresh(&["乙/1.wav", "丁"]);
    assert_eq!(r.id("丁/1.wav"), id);
    // 原地改 tag：編號不變，專輯的編號也不變
    let (id, aid) = (r.id("乙/2.wav"), lib::tracks_by_id(&r.open(), &[r.id("乙/2.wav")]).unwrap()[0]["album_id"].clone());
    r.song("乙/2.wav", "新的專輯名稱", "三", 2.2);
    r.refresh(&["乙/2.wav"]);
    let t = lib::tracks_by_id(&r.open(), &[id]).unwrap()[0].clone();
    assert_eq!((&t["album"], &t["album_id"]), (&json!("新的專輯名稱"), &aid));
    same_as_rebuild(&r, "改 tag");
}

#[test]
fn ambiguous_files_are_not_guessed() {
    let r = Rig::new();
    // 內容完全相同的兩個檔案，同時換了名字：分不出誰是誰
    for n in ["a", "b"] {
        wav(&r.root.join(format!("x/{n}.wav")), 1.0, 0, &[]);
    }
    r.song("y/1.wav", "y", "一", 1.5);
    r.scan();
    lib::like(&r.open(), r.id("x/a.wav"), true).unwrap();
    let t = fs::metadata(r.root.join("x/a.wav")).unwrap().modified().unwrap();
    for (a, b) in [("x/a.wav", "x/c.wav"), ("x/b.wav", "x/d.wav")] {
        r.mv(a, b);
        fs::File::options().write(true).open(r.root.join(b)).unwrap().set_modified(t).unwrap();
    }
    let got = r.refresh(&["x"]);
    assert_eq!((got.moved, got.added, got.removed), (0, 2, 2));
    assert!(r.liked().is_empty());
    // 改回原本的名字，紀錄還在
    r.mv("x/c.wav", "x/a.wav");
    r.refresh(&["x"]);
    assert_eq!(r.liked(), [r.id("x/a.wav")]);
}

#[test]
fn a_missing_disk_never_empties_the_library() {
    let r = Rig::new();
    for i in 0..6 {
        r.song(&format!("專輯{i}/1.wav"), &format!("專輯{i}"), "一", 1.0 + i as f64 / 10.0);
    }
    r.scan();
    lib::like(&r.open(), r.id("專輯0/1.wav"), true).unwrap();
    let before = dump(&r.open());
    let same = |what: &str| assert!(dump(&r.open()) == before, "{what}");
    let away = r.tmp.path().join("拔掉的磁碟");
    fs::rename(&r.root, &away).unwrap();
    for i in 0..2 {
        // 整個資料夾不見：掃描、監看、甚至使用者按了確認都不能刪
        let got = if i == 0 { r.scan() } else { sync::scan(&r.db, &r.cache, &r.roots(), &Options { confirm: true, rebuild: true, ..Default::default() }).unwrap() };
        assert_eq!((got.removed, got.held), (0, 0));
        same("資料夾不見");
        let got = r.refresh(&["專輯0", "專輯1/1.wav", ""]);
        assert_eq!((got.removed, got.held), (0, 0));
        same("監看時資料夾不見");
    }
    // 只剩空的掛載點
    fs::create_dir(&r.root).unwrap();
    assert_eq!((r.scan().held, r.scan().removed), (6, 0));
    assert_eq!(r.refresh(&["專輯0", "專輯1", "專輯2", "專輯3", "專輯4", "專輯5"]).held, 6);
    same("空的掛載點");
    fs::remove_dir(&r.root).unwrap();
    fs::rename(&away, &r.root).unwrap();
    let got = r.scan();
    assert!(!got.changed() && got.held == 0);
    same("接回來");
    // 真的刪掉一張，其他的不受影響
    fs::remove_dir_all(r.root.join("專輯5")).unwrap();
    assert_eq!(r.refresh(&["專輯5"]).removed, 1);
    // 全部刪掉要使用者確認
    for i in 0..5 {
        fs::remove_dir_all(r.root.join(format!("專輯{i}"))).unwrap();
    }
    assert_eq!((r.scan().held, lib::albums(&r.open()).unwrap().len()), (5, 5));
    let got = sync::scan(&r.db, &r.cache, &r.roots(), &Options { confirm: true, ..Default::default() }).unwrap();
    assert_eq!((got.removed, lib::albums(&r.open()).unwrap().len()), (5, 0));
}

#[cfg(unix)]
#[test]
fn unreadable_folders_are_not_deletions() {
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::new();
    r.song("甲/1.wav", "甲", "一", 1.0);
    r.song("乙/1.wav", "乙", "二", 1.0);
    r.scan();
    let dir = r.root.join("甲");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read_dir(&dir).is_ok() {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        return; // 用 root 執行時擋不住
    }
    let (a, b) = (r.scan(), r.refresh(&["甲/1.wav", "甲"]));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((a.removed, a.held, b.removed, b.held), (0, 0, 0, 0));
    assert!(!a.unsure.is_empty() && !b.unsure.is_empty());
}

#[test]
fn case_only_renames() {
    let r = Rig::new();
    r.song("Album/Song.wav", "Album", "一", 1.0);
    r.song("Other/Song.wav", "Other", "二", 1.3);
    r.scan();
    let id = r.id("Album/Song.wav");
    r.mv("Album", "ALBUM");
    r.mv("ALBUM/Song.wav", "ALBUM/SONG.wav");
    r.refresh(&["Album", "ALBUM", "ALBUM/Song.wav", "ALBUM/SONG.wav"]);
    assert_eq!((r.id("ALBUM/SONG.wav"), r.id("Album/Song.wav")), (id, -1));
    assert_eq!(lib::albums(&r.open()).unwrap().len(), 2);
}

/// 隨機做一堆事，每一步都和整個重建比對。
#[test]
fn random_changes_match_a_full_rebuild() {
    for seed in 0..6u64 {
        let r = Rig::new();
        let mut g = fastrand::Rng::with_seed(seed);
        let people = ["東山奈央", "東山 奈央", "花澤香菜", "ClariS", "ＣｌａｒｉＳ", "くろむ (CV. 東山奈央)", "くろむ (CV. 花澤香菜, 竹達彩奈)", "竹達彩奈", "V.A.", "A&B"];
        let write = |g: &mut fastrand::Rng, p: &str| {
            let (a, b, c, t) = (g.choice(people).unwrap(), g.choice(people).unwrap(), g.choice(people).unwrap(), format!("曲{}", g.u8(0..30)));
            let mut tags = vec![("title", t.as_str()), ("artist", a), ("composer", b), ("date", ["1999", "2005", "2012"][g.usize(0..3)])];
            if g.bool() { tags.push(("albumartist", c)); }
            let album = format!("專輯{}", g.u8(0..3));
            if g.u8(0..4) > 0 { tags.push(("album", &album)); }
            wav(&r.root.join(p), g.f64() + 0.2, g.u8(..), &tags);
        };
        let place = |g: &mut fastrand::Rng| format!("{}/{}{}.wav", ["甲", "乙", "丙/Disc 1", "丙/Disc 2", "丁"][g.usize(0..5)], ["", "0"][g.usize(0..2)], g.u8(1..6));
        for _ in 0..12 { let p = place(&mut g); write(&mut g, &p); }
        r.scan();
        for step in 0..14 {
            let mut touched: Vec<String> = Vec::new();
            for _ in 0..g.usize(1..4) {
                let all: Vec<String> = lib::rows(&r.open(), "SELECT path FROM files", vec![]).unwrap().iter().map(|x| x["path"].as_str().unwrap().to_string()).filter(|p| Path::new(p).exists()).collect();
                let old = g.choice(&all).map(|p| Path::new(p).strip_prefix(&r.root).unwrap().to_str().unwrap().replace('\\', "/"));
                let new = place(&mut g);
                match (g.u8(0..6), old) {
                    (0 | 1, _) | (_, None) => { write(&mut g, &new); touched.push(new); }
                    (2, Some(old)) => { write(&mut g, &old); touched.push(old); }
                    (3, Some(old)) => { fs::remove_file(r.root.join(&old)).unwrap(); touched.push(old); }
                    (4, Some(old)) if old != new => { r.mv(&old, &new); touched.extend([old, new]); }
                    (_, Some(old)) => {
                        let mut db = r.open();
                        let id = r.id(&old);
                        if id < 0 { continue; }
                        let t = lib::tracks_by_id(&db, &[id]).unwrap()[0].clone();
                        let (who, other) = (t["credits"][0]["id"].as_i64(), g.choice(lib::people(&db, None).unwrap()).map(|p| p["id"].clone()).unwrap_or_default());
                        let revert = g.u8(0..3) == 0;
                        let pick = |v: Value| if revert { Value::Null } else { v };
                        let hit = match (g.u8(0..6), who) {
                            (0, Some(w)) => edit::set(&mut db, "person", &[w], json!({"name": pick(json!("新的名字"))}).as_object().unwrap()),
                            (1, Some(w)) => edit::set(&mut db, "person", &[w], json!({"merge": pick(other)}).as_object().unwrap()),
                            (2, Some(w)) => edit::set(&mut db, "person", &[w], json!({"split": pick(json!(["甲某", "乙某"]))}).as_object().unwrap()),
                            (3, Some(w)) => edit::set(&mut db, "person", &[w], json!({"apart": {"tracks": [id], "name": pick(json!("同名的人"))}}).as_object().unwrap()),
                            (4, _) => edit::set(&mut db, "album", &[t["album_id"].as_i64().unwrap()], json!({"title": pick(json!("改名")), "artist": pick(json!([{"name": "ClariS"}]))}).as_object().unwrap()),
                            _ => edit::set(&mut db, "track", &[id], json!({"artist": pick(json!([{"name": "新人", "char": "角色"}])), "album": pick(json!("專輯9"))}).as_object().unwrap()),
                        };
                        // 合併到自己之類的會被拒絕
                        if let Ok(hit) = hit {
                            drop(db);
                            sync::redo(&r.db, &r.cache, &r.roots(), &hit, &Options::default()).unwrap();
                        }
                    }
                }
            }
            let t: Vec<&str> = touched.iter().map(String::as_str).collect();
            r.refresh(&t);
            same_as_rebuild(&r, &format!("種子 {seed} 第 {step} 步 {touched:?}"));
            // 監看漏掉也一樣：整個掃描不應該再發現什麼
            let again = r.scan();
            assert!(again.held > 0 || (again.added, again.moved) == (0, 0), "種子 {seed} 第 {step} 步 {again:?}");
        }
    }
}

/// 編號給過就不再給別的檔案：刪掉最新的專輯、紀錄也過期後，新加入的仍拿新編號。
#[test]
fn ids_are_never_reused() {
    let r = Rig::new();
    let scan = || sync::scan(&r.db, &r.cache, &r.roots(), &Options { confirm: true, ..Default::default() }).unwrap();
    r.song("甲/1.wav", "甲", "一", 1.0);
    r.song("乙/1.wav", "乙", "二二", 2.0);
    scan();
    let old = r.id("甲/1.wav").max(r.id("乙/1.wav"));
    fs::remove_dir_all(r.root.join("乙")).unwrap();
    r.song("丙/1.wav", "丙", "三三三", 3.0);
    scan();
    let last = r.id("丙/1.wav");
    assert!(last > old);
    fs::remove_dir_all(r.root.join("丙")).unwrap();
    scan();
    r.open().execute("DELETE FROM lb_gone", []).unwrap();
    r.song("丁/1.wav", "丁", "四四四四", 4.0);
    scan();
    assert!(r.id("丁/1.wav") > last);
}

/// 專輯、曲目、人物會整個重建。使用者資料的表若用外鍵指過去，重建時會跟著不見或擋住重建。
#[test]
fn user_tables_never_point_at_derived_ones() {
    let r = Rig::new();
    let db = lib::open(&r.db).unwrap();
    let names: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    for n in names {
        let to: Vec<String> = db.prepare(&format!("SELECT \"table\" FROM pragma_foreign_key_list('{n}')")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert!(!to.iter().any(|t| ["files", "albums", "tracks", "people", "credits", "album_artists"].contains(&t.as_str())), "{n} → {to:?}");
    }
}

impl Rig {
    /// 讀了 `n` 個檔案後就停下，像是掃描到一半關掉程式。
    fn stopped(&self, n: usize) {
        let stop = AtomicBool::new(false);
        let step = |stage: &'static str, done: usize, _: usize| if stage == "tags" && done >= n { stop.store(true, Ordering::SeqCst) };
        sync::scan(&self.db, &self.cache, &self.roots(), &Options { progress: &step, stop: &stop, ..Default::default() }).unwrap_err();
    }

    fn album_of(&self, id: i64) -> (i64, String, Value) {
        let t = lib::tracks_by_id(&self.open(), &[id]).unwrap()[0].clone();
        (t["album_id"].as_i64().unwrap(), t["album"].as_str().unwrap().into(), t["title"].clone())
    }
}

#[test]
fn an_interrupted_scan_is_finished_next_time() {
    let r = Rig::new();
    r.song("甲/1.wav", "甲", "一", 1.0);
    r.scan();
    let id = r.id("甲/1.wav");
    r.mv("甲/1.wav", "搬/1.wav");
    r.song("乙/1.wav", "乙", "二", 1.2);
    r.stopped(1);
    // 還沒重做索引，最愛也要記在新的路徑
    lib::like(&r.open(), id, true).unwrap();
    assert_eq!((r.id("搬/1.wav"), r.liked()), (id, vec![id]));
    // 自己補查就要接著做完，不必等使用者重新掃描
    let got = r.scan();
    assert!(got.changed() && got.added == 0);
    assert_eq!((lib::albums(&r.open()).unwrap().len(), r.liked()), (2, vec![id]));
    same_as_rebuild(&r, "中斷後");
    assert!(!r.scan().changed());

    // 更正存好了，索引還沒重做就關掉
    let aid = r.album_of(id).0;
    edit::set(&mut r.open(), "album", &[aid], json!({"title": "改過"}).as_object().unwrap()).unwrap();
    assert!(r.scan().changed());
    assert_eq!(r.album_of(id).1, "改過");
}

#[test]
fn files_read_before_an_interruption_are_still_recognised() {
    let r = Rig::new();
    let song = |dir: &str, i: usize, album: &str| r.song(&format!("{dir}/{i:03}.wav"), album, &format!("曲{i}"), 0.1 + i as f64 / 500.0);
    (0..900).for_each(|i| song("甲", i, "舊專輯"));
    r.scan();
    let ids: Vec<i64> = (0..900).map(|i| r.id(&format!("甲/{i:03}.wav"))).collect();
    fs::remove_dir_all(r.root.join("甲")).unwrap();
    (0..900).for_each(|i| song("乙", i, "改了名稱的專輯")); // 搬家又改過 tag：要讀過才認得
    r.stopped(400);
    let got = r.scan();
    assert_eq!((got.moved, got.removed, got.held), (900, 0, 0));
    assert_eq!((0..900).map(|i| r.id(&format!("乙/{i:03}.wav"))).collect::<Vec<_>>(), ids);
    same_as_rebuild(&r, "中斷後認回來");
}

#[test]
fn a_new_place_for_the_whole_library() {
    let r = Rig::new();
    for i in 1..=3 {
        r.song(&format!("甲/{i}.wav"), "甲", &format!("曲{i}"), i as f64);
    }
    r.scan();
    let id = r.id("甲/1.wav");
    lib::like(&r.open(), id, true).unwrap();
    edit::set(&mut r.open(), "album", &[r.album_of(id).0], json!({"title": "改過"}).as_object().unwrap()).unwrap();
    // 磁碟代號變了：先加新的資料夾，再拿掉已經離線的舊資料夾
    let new = r.tmp.path().join("新磁碟");
    fs::rename(&r.root, &new).unwrap();
    let scan = |roots: &[String]| sync::scan(&r.db, &r.cache, roots, &Options::default()).unwrap();
    assert_eq!(scan(&[s(&r.root), s(&new)]).added, 3);
    scan(&[s(&new)]);
    assert_eq!((r.liked(), r.album_of(id).1.as_str(), lib::albums(&r.open()).unwrap().len()), (vec![id], "改過", 1));
    let path: String = r.open().query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get(0)).unwrap();
    assert_eq!(path, s(&new.join("甲/1.wav")));
    assert_eq!(r.open().query_row("SELECT COUNT(*) FROM lb_rekey", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn an_album_moved_in_parts_keeps_its_edits() {
    let r = Rig::new();
    for i in 1..=5 {
        r.song(&format!("甲/{i}.wav"), "甲", &format!("曲{i}"), i as f64 / 4.0);
        r.song(&format!("別張/{i}.wav"), "別張", &format!("別{i}"), i as f64 / 3.0);
    }
    r.scan();
    let id = r.id("甲/1.wav");
    edit::set(&mut r.open(), "album", &[r.album_of(id).0], json!({"title": "改過"}).as_object().unwrap()).unwrap();
    r.scan();
    (1..=3).for_each(|i| r.mv(&format!("甲/{i}.wav"), &format!("乙/{i}.wav")));
    r.refresh(&["甲", "乙"]);
    assert_eq!(r.album_of(r.id("甲/5.wav")).1, "改過");
    (4..=5).for_each(|i| r.mv(&format!("甲/{i}.wav"), &format!("乙/{i}.wav")));
    r.refresh(&["甲", "乙"]);
    assert_eq!((r.id("乙/1.wav"), r.album_of(id).1.as_str()), (id, "改過"));
    same_as_rebuild(&r, "分批搬家");

    // 併進原本就有的專輯：那張維持自己的名稱
    let to = r.root.join("別張");
    for i in 1..=5 {
        wav(&r.root.join(format!("乙/{i}.wav")), i as f64 / 4.0, 9, &[("title", &format!("曲{i}")), ("album", "別張")]);
        fs::rename(r.root.join(format!("乙/{i}.wav")), to.join(format!("1{i}.wav"))).unwrap();
    }
    r.refresh(&["乙", "別張"]);
    assert_eq!(r.album_of(r.id("別張/1.wav")).1, "別張");
}

#[test]
fn a_missed_notice_only_lists_what_differs() {
    let r = Rig::new();
    (1..=3).for_each(|i| r.song(&format!("甲/{i}.wav"), "甲", &format!("曲{i}"), i as f64));
    r.scan();
    let look = |stop: bool| {
        let mut v = sync::differs(&r.db, &s(&r.root), &AtomicBool::new(stop)).unwrap();
        v.sort();
        v
    };
    assert!(look(false).is_empty());
    fs::remove_file(r.root.join("甲/1.wav")).unwrap();
    r.song("甲/2.wav", "甲", "改過的曲名", 2.0);
    r.song("乙/1.wav", "乙", "新", 1.0);
    let mut want = ["甲/1.wav", "甲/2.wav", "乙/1.wav"].map(|p| s(&r.root.join(p)));
    want.sort();
    assert_eq!(look(false), want);
    assert!(look(true).is_empty()); // 中途停下：不能當成全部不見
    let away = r.tmp.path().join("拔掉");
    fs::rename(&r.root, away).unwrap();
    assert!(look(false).is_empty());
}

/// 沒有 tag、大小與時間都相同的檔案，旁邊還有整個資料夾的複本。
#[test]
fn renamed_next_to_identical_copies() {
    let r = Rig::new();
    let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let put = |p: String| {
        wav(&r.root.join(&p), 1.0, 0, &[]);
        fs::File::options().write(true).open(r.root.join(p)).unwrap().set_modified(at).unwrap();
    };
    (1..=3).for_each(|i| put(format!("專輯/曲 {i}.wav")));
    r.scan();
    let id = r.id("專輯/曲 2.wav");
    lib::like(&r.open(), id, true).unwrap();
    (1..=3).for_each(|i| put(format!("專輯 新/曲 {i}.wav")));
    r.refresh(&["專輯 新"]);
    r.mv("專輯/曲 2.wav", "專輯/改名.wav");
    // 剛改名、還在等的時候，每日的補查剛好開始：不能認到複本上
    let wait = ["專輯/曲 2.wav", "專輯/改名.wav"].map(|p| s(&r.root.join(p)));
    let up = s(&r.root.join("專輯"));
    for skip in [&(|p: &str| wait.iter().any(|w| w == p)) as &(dyn Fn(&str) -> bool + Sync), &|p| p == up] {
        sync::scan(&r.db, &r.cache, &r.roots(), &Options { skip, ..Default::default() }).unwrap();
        assert_eq!(r.liked(), [id]);
        assert_eq!(r.open().query_row("SELECT path FROM files WHERE id=?", [id], |x| x.get::<_, String>(0)).unwrap(), wait[0]);
        if skip(&up) {
            break;
        }
    }
    r.refresh(&["專輯/曲 2.wav", "專輯/改名.wav"]);
    assert_eq!((r.id("專輯/改名.wav"), r.liked(), r.album_of(id).2), (id, vec![id], json!("改名")));
}

/// 說過多播、少播的那一份已經有人用，刪掉另一份時編號不變。
#[test]
fn a_rated_copy_keeps_its_number() {
    let r = Rig::new();
    r.song("甲/1.wav", "甲", "一", 1.0);
    r.scan();
    fs::create_dir(r.root.join("乙")).unwrap();
    fs::copy(r.root.join("甲/1.wav"), r.root.join("乙/1.wav")).unwrap();
    r.refresh(&["乙"]);
    let id = r.id("乙/1.wav");
    lib::rate(&r.open(), id, -1).unwrap();
    fs::remove_dir_all(r.root.join("甲")).unwrap();
    r.refresh(&["甲"]);
    assert_eq!((r.id("乙/1.wav"), lib::rated(&r.open()).unwrap()), (id, vec![(id, -1)]));
}
