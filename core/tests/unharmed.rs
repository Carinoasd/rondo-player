//! 使用者的紀錄不能無聲地不見，也不能算到別首歌：音樂庫的檔案不見、修復留下壞資料、改標籤又改檔名、大小剛好相同的歌、不見的又回來。
mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;
use common::wav;
use rondo_core::backup::{self, mend, Kind};
use rondo_core::sync::{self, Options};
use rondo_core::{edit, library as lib};
use rusqlite::Connection;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::fs;
use std::path::{Path, PathBuf};

const DAY: i64 = 86400;

struct Home { tmp: tempfile::TempDir, data: PathBuf, root: PathBuf }

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        fs::create_dir(&root).unwrap();
        Self { tmp, data, root }
    }
    fn live(&self) -> PathBuf { self.data.join("library.db") }
    /// 刪掉音樂庫的檔案。剛關掉的 Rondo 可能還有一條連線沒放手，Windows 上那時刪不掉。
    fn lose(&self, ends: &[&str]) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        for p in ends.iter().map(|e| PathBuf::from(format!("{}{e}", self.live().display()))) {
            while let Err(e) = fs::remove_file(&p) {
                if e.kind() == std::io::ErrorKind::NotFound { break }
                assert!(cfg!(windows) && std::time::Instant::now() < end, "{}：{e}", p.display());
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    fn db(&self) -> Connection { lib::connect(&self.live()).unwrap() }
    fn roots(&self) -> [String; 1] { [lib::normpath(self.root.to_str().unwrap())] }
    fn try_scan(&self) -> Result<lib::Summary, String> { sync::scan(&self.live(), &self.data.join("covers"), &self.roots(), &Options::default()) }
    fn scan(&self) -> lib::Summary { self.try_scan().unwrap() }
    fn path(&self, p: &str) -> String { common::at(&self.root, p).to_str().unwrap().into() }
    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T { self.db().query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}")) }
    fn id(&self, p: &str) -> i64 { self.one(&format!("SELECT COALESCE((SELECT id FROM files WHERE path='{}'),-1)", self.path(p))) }
    fn song(&self, s: &Song) { wav(&common::at(&self.root, s.path), s.sec, s.seed, &[("title", s.title), ("artist", s.artist), ("album", s.album), ("track", s.track)]); }
    fn put(&self, list: &[Song]) { list.iter().for_each(|s| self.song(s)); }
    fn drop(&self, list: &[Song]) { list.iter().for_each(|s| fs::remove_file(common::at(&self.root, s.path)).unwrap()); }
    /// 每首都按最愛、播放一次、更正曲風。回傳編號。
    fn use_all(&self, list: &[Song]) -> Vec<i64> {
        list.iter().map(|s| {
            let id = self.id(s.path);
            lib::like(&self.db(), id, true).unwrap();
            lib::played(&self.db(), id, 5.0).unwrap();
            edit::set(&mut self.db(), "track", &[id], json!({"genre": format!("曲風{id}")}).as_object().unwrap()).unwrap();
            id
        }).collect()
    }
    /// 畫面上看得到的最愛、播放、更正各幾個。
    fn mine(&self, p: &str) -> [i64; 3] {
        [("likes", "path"), ("plays", "path"), ("lb_edit", "key")].map(|(t, k)| self.one(&format!("SELECT COUNT(*) FROM {t} WHERE {k}='{}'", self.path(p))))
    }
}

#[derive(Clone, Copy)]
struct Song { path: &'static str, title: &'static str, artist: &'static str, album: &'static str, track: &'static str, sec: f64, seed: u8 }

fn song(path: &'static str, title: &'static str, artist: &'static str, album: &'static str, track: &'static str, sec: f64) -> Song {
    Song { path, title, artist, album, track, sec, seed: track.len() as u8 }
}

/// 一首在旁邊、不會動的歌：只剩一首不見時才不會被當成整個資料夾出問題。
fn other() -> Song { song("別的/01.wav", "別的", "丁", "別的", "1", 9.0) }

/// `from` 換成 `to`（同一次掃描），每一首都要接得上。
fn follows(what: &str, from: &[Song], to: &[Song], more: &[Song]) {
    let h = Home::new();
    h.put(from);
    h.put(more);
    h.song(&other());
    h.scan();
    let ids = h.use_all(from);
    h.drop(from);
    h.put(to);
    h.scan();
    for (s, id) in to.iter().zip(ids) {
        assert_eq!((h.id(s.path), h.mine(s.path)), (id, [1, 1, 1]), "{what}：{}", s.path);
    }
}

/// 換成的是別首歌：不能接過去，原本的紀錄也要留著；檔案放回來就全部恢復。
fn stays(what: &str, from: &[Song], to: &[Song], more: &[Song]) {
    let h = Home::new();
    h.put(from);
    h.put(more);
    h.song(&other());
    h.scan();
    let ids = h.use_all(from);
    h.drop(from);
    h.put(to);
    h.scan();
    for s in to.iter().chain(more) {
        assert_eq!(h.mine(s.path), [0, 0, 0], "{what}：{}", s.path);
    }
    h.drop(to);
    h.put(from);
    h.scan();
    for (s, id) in from.iter().zip(ids) {
        assert_eq!((h.id(s.path), h.mine(s.path)), (id, [1, 1, 1]), "{what}，放回來：{}", s.path);
    }
}

/// 用 Mp3tag 之類的改了標籤，又順手依標籤改檔名，兩件事在同一次掃描裡看到。
#[test]
fn retagged_and_renamed_together() {
    let a = [song("甲/01.wav", "歌一", "甲", "專輯", "1", 3.2), song("甲/02.wav", "歌二", "甲", "專輯", "2", 3.4), song("甲/03.wav", "歌三", "甲", "專輯", "3", 3.6)];
    let rest = [song("甲/04.wav", "歌四", "甲", "專輯", "4", 3.8)];
    let one = |s: Song| follows(s.title, &a[..1], &[s], &[a[1], a[2], rest[0]]);
    one(Song { path: "甲/01 歌名改了.wav", title: "歌名改了", ..a[0] });
    one(Song { path: "甲/01 歌一 (Album Ver.).wav", title: "歌一 (Album Ver.)", ..a[0] });
    one(Song { path: "甲/01 歌一.wav", album: "專輯 (Remaster)", ..a[0] });
    one(Song { path: "甲/01 歌一.wav", artist: "甲 feat. 乙", ..a[0] });
    one(Song { path: "甲/11 歌一.wav", album: "專輯 (Remaster)", track: "11", ..a[0] });
    // 整張一起：歌名、演出者、專輯全部改掉
    let all = [Song { path: "甲/01 Song One.wav", title: "Song One", artist: "Kou", album: "Album", ..a[0] }, Song { path: "甲/02 Song Two.wav", title: "Song Two", artist: "Kou", album: "Album", ..a[1] }, Song { path: "甲/03 Song Three.wav", title: "Song Three", artist: "Kou", album: "Album", ..a[2] }];
    follows("整張", &a, &all, &[]);
    // 連資料夾也換了
    let away = [Song { path: "Kou/Album/01 Song One.wav", ..all[0] }, Song { path: "Kou/Album/02 Song Two.wav", ..all[1] }, Song { path: "Kou/Album/03 Song Three.wav", ..all[2] }];
    follows("整張換資料夾", &a, &away, &[]);
    // 單曲：本曲和伴奏一樣長，靠曲號分
    let single = [song("單/01.wav", "夢", "甲", "夢", "1", 4.5), song("單/02.wav", "夢 (Instrumental)", "甲", "夢", "2", 4.5)];
    let better = [Song { path: "單/01 ゆめ.wav", title: "ゆめ", ..single[0] }, Song { path: "單/02 ゆめ (Instrumental).wav", title: "ゆめ (Instrumental)", ..single[1] }];
    follows("單曲", &single, &better, &[]);
    let there = [Song { path: "單曲集/夢/01 夢 -本編-.wav", album: "夢 (初回盤)", ..single[0] }, Song { path: "單曲集/夢/02 夢 (Instrumental) -.wav", album: "夢 (初回盤)", ..single[1] }];
    follows("單曲換資料夾", &single, &there, &[]);
}

/// 專輯的更正也要跟著整張。
#[test]
fn album_edits_follow_a_retagged_album() {
    let h = Home::new();
    let a = [song("甲/01.wav", "一", "甲", "專輯", "1", 3.2), song("甲/02.wav", "二", "甲", "專輯", "2", 3.4), song("甲/03.wav", "三", "甲", "專輯", "3", 3.6)];
    h.put(&a);
    h.song(&other());
    h.scan();
    let album = h.one::<i64>(&format!("SELECT album_id FROM tracks WHERE id={}", h.id(a[0].path)));
    edit::set(&mut h.db(), "album", &[album], json!({"year": 2001}).as_object().unwrap()).unwrap();
    h.scan();
    h.drop(&a);
    let b = [Song { path: "新/01 一.wav", album: "換了", ..a[0] }, Song { path: "新/02 二.wav", album: "換了", ..a[1] }, Song { path: "新/03 三.wav", album: "換了", ..a[2] }];
    h.put(&b);
    h.scan();
    assert_eq!(h.one::<String>(&format!("SELECT a.title||a.year||a.n FROM albums a JOIN tracks t ON t.album_id=a.id WHERE t.id={}", h.id(b[1].path))), "換了20013");
}

/// 認錯比認不出來糟。
#[test]
fn another_song_does_not_take_over() {
    let a = song("甲/01.wav", "歌一", "甲", "專輯", "1", 90.0 / 20.0);
    let more = [song("甲/05.wav", "歌五", "甲", "專輯", "5", 3.8)];
    stays("一樣長的另一首", &[a], &[Song { path: "甲/03 歌三.wav", title: "歌三", track: "3", ..a }], &more);
    stays("換成伴奏", &[a], &[Song { path: "甲/02 歌一 (Instrumental).wav", title: "歌一 (Instrumental)", track: "2", ..a }], &more);
    stays("曲號相同的伴奏", &[a], &[Song { path: "甲/01 歌一 (off vocal).wav", title: "歌一 (off vocal)", ..a }], &more);
    stays("同一個人的另一首 TV size", &[a], &[Song { path: "甲/01 別首.wav", title: "別首", album: "另一張", ..a }], &more);
    stays("同一張、曲號相同、別人唱的另一首", &[a], &[Song { path: "甲/01 別首.wav", title: "別首", artist: "乙", ..a }], &more);
    stays("別人的歌", &[a], &[Song { path: "甲/01 別首.wav", title: "別首", artist: "乙", album: "合輯", ..a }], &more);
    stays("有兩首都像", &[a], &[Song { path: "甲/01 x.wav", title: "x", ..a }, Song { path: "甲/01 y.wav", title: "y", ..a }], &more);
    // 整張換成伴奏盤
    let v = [a, song("甲/02.wav", "歌二", "甲", "專輯", "2", 3.4), song("甲/03.wav", "歌三", "甲", "專輯", "3", 3.6)];
    let off = [Song { path: "乙/01 歌一 (Instrumental).wav", title: "歌一 (Instrumental)", album: "專輯 伴奏", ..v[0] }, Song { path: "乙/02 歌二 (Instrumental).wav", title: "歌二 (Instrumental)", album: "專輯 伴奏", ..v[1] }, Song { path: "乙/03 歌三 (Instrumental).wav", title: "歌三 (Instrumental)", album: "專輯 伴奏", ..v[2] }];
    stays("整張換成伴奏", &v, &off, &[]);
    // 每首都一樣長的試聽、語音：長度不算證據
    let clip = |p, t, n| song(p, t, "甲", "試聽", n, 3.0);
    stays("一樣長的一整批", &[clip("甲/a.wav", "試一", "1"), clip("甲/b.wav", "試二", "2"), clip("甲/c.wav", "試三", "3")],
          &[Song { artist: "乙", album: "別批", ..clip("乙/d.wav", "聽四", "1") }, Song { artist: "乙", album: "別批", ..clip("乙/e.wav", "聽五", "2") }, Song { artist: "乙", album: "別批", ..clip("乙/f.wav", "聽六", "3") }], &[]);
}

/// 大小、長度、演出者、專輯都相同的另一首：檔案有一次掃描時不在，紀錄不能跑到它那裡。
#[test]
fn a_song_of_the_same_size_does_not_inherit() {
    let a = song("甲/01.wav", "Alpha", "甲", "專輯", "1", 3.0);
    let twin = Song { path: "甲/02.wav", title: "Gamma", track: "2", seed: 7, ..a };
    stays("旁邊本來就有", &[a], &[], &[twin]);
    stays("同一次掃描出現", &[a], &[twin], &[]);
    // 先不見，之後才出現
    let h = Home::new();
    h.put(&[a, other()]);
    h.scan();
    let id = h.use_all(&[a])[0];
    h.drop(&[a]);
    h.scan();
    h.song(&twin);
    h.scan();
    assert_eq!((h.id(twin.path) == id, h.mine(twin.path)), (false, [0; 3]));
    h.song(&a);
    h.scan();
    assert_eq!((h.id(a.path), h.mine(a.path)), (id, [1, 1, 1]));
    // 沒有標籤、大小剛好相同的
    let h = Home::new();
    for (p, n) in [("甲/a.wav", 1), ("甲/b.wav", 2), ("別的/c.wav", 3)] { wav(&common::at(&h.root, p), if n == 3 { 5.0 } else { 3.0 }, n, &[]); }
    let mark = |p: &str, at: u64| fs::File::options().write(true).open(common::at(&h.root, p)).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
    mark("甲/a.wav", 1_700_000_000);
    mark("甲/b.wav", 1_700_009_000);
    h.scan();
    lib::like(&h.db(), h.id("甲/a.wav"), true).unwrap();
    fs::rename(h.path("甲/a.wav"), h.tmp.path().join("a.wav")).unwrap();
    h.scan();
    assert_eq!(h.mine("甲/b.wav"), [0, 0, 0]);
    fs::rename(h.tmp.path().join("a.wav"), h.path("甲/a.wav")).unwrap();
    h.scan();
    assert_eq!(h.mine("甲/a.wav"), [1, 0, 0]);
}

/// 0.11 以前的自動修復留下的壞資料列：掃描要照常，自己清掉，好的一列都不能少。
#[test]
fn broken_rows_do_not_stop_scans() {
    let h = Home::new();
    let a = song("甲/01.wav", "一", "甲", "專輯", "1", 3.0);
    h.put(&[a, other()]);
    h.scan();
    h.use_all(&[a]);
    let db = h.db();
    db.execute("INSERT INTO files(id) VALUES(0)", []).unwrap();
    db.execute("INSERT INTO files(id,path,tags) VALUES(88,?,?)", ["\0".repeat(80), "\0".repeat(20)]).unwrap();
    db.execute("INSERT INTO files(id,path) VALUES(89,?)", [format!("{}\0\0", &h.path("甲")[..4])]).unwrap();
    db.execute("INSERT INTO lb_gone(id) VALUES(90)", []).unwrap();
    db.execute("INSERT INTO files(id,path) VALUES(91,x'0000')", []).unwrap();
    drop(db);
    h.song(&song("新/01.wav", "新", "甲", "新的", "1", 4.0));
    assert_eq!(h.try_scan().map(|s| (s.added, s.held)), Ok((1, 0)));
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM files"), h.one::<i64>("SELECT COUNT(*) FROM lb_gone"), h.mine(a.path)), (3, 0, [1, 1, 1]));
    // 還沒重建過索引的也開得起來
    h.db().execute_batch("INSERT INTO files(id) VALUES(0); DELETE FROM kv WHERE k='names'").unwrap();
    lib::upgrade(&h.live()).unwrap();
    assert!(lib::refresh(&mut h.db(), &h.roots()).unwrap());
}

fn many(h: &Home, n: usize) {
    let mut db = h.db();
    lib::kv_set(&db, "folders", &json!(["/音樂"])).unwrap();
    let tx = db.transaction().unwrap();
    for i in 0..n {
        let p = lib::normpath(&format!("/音樂/専輯 {}/{i:04}.flac", i / 10));
        tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,7)", rusqlite::params![p, i as i64, json!({"ok": true, "title": format!("曲{i}"), "artist": ["甲"], "album": format!("専輯 {}", i / 10), "track": i % 10 + 1}).to_string()]).unwrap();
        tx.execute("INSERT INTO plays VALUES(?,?)", rusqlite::params![p, i as f64 + 0.5]).unwrap();
        if i % 3 == 0 { tx.execute("INSERT INTO likes VALUES(?,1)", [p]).unwrap(); }
    }
    tx.commit().unwrap();
    lib::rebuild(&mut db, &["/音樂".into()]).unwrap();
}

/// 截短之後修好的，不能留下空的、讀不懂的資料列。
#[test]
fn a_cut_file_leaves_no_broken_rows() {
    let h = Home::new();
    many(&h, 600);
    fs::create_dir_all(h.data.join("backups")).unwrap();
    backup::make(&h.data, &h.data.join("backups"), Kind::Auto).unwrap();
    drop(h.db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())));
    let whole = fs::read(h.live()).unwrap();
    let mut bad = Vec::new();
    for cut in (10..100).step_by(5) {
        h.lose(&["", "-wal", "-shm"]);
        fs::write(h.live(), &whole[..whole.len() * cut / 100]).unwrap();
        assert!(mend::look(&h.data), "{cut}");
        mend::run(&h.data).unwrap();
        backup::apply(&h.data).unwrap().unwrap();
        let n = |sql: &str| h.one::<i64>(sql);
        let odd = |t: &str, k: &str| n(&format!("SELECT COUNT(*) FROM {t} WHERE {k} IS NULL OR instr(CAST({k} AS BLOB),x'00')>0"));
        let got = (n("SELECT COUNT(*) FROM files"), n("SELECT COUNT(*) FROM likes"), n("SELECT COUNT(DISTINCT path) FROM plays"), odd("files", "path"), odd("files", "tags"), odd("likes", "path"), odd("plays", "path"), odd("kv", "k"));
        if got != (600, 200, 600, 0, 0, 0, 0, 0) || !lib::refresh(&mut h.db(), &["/音樂".into()]).is_ok_and(|x| x) { bad.push((cut, got)); }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// 有幾頁變成 0，或檔案被截短：讀起來沒有出錯，其實少了幾列。備份裡有的一樣都不能少，也不能多出沒有過的。
#[test]
fn quiet_damage_loses_nothing_that_is_in_the_backup() {
    let h = Home::new();
    many(&h, 600);
    {
        let db = h.db();
        db.execute_batch("INSERT INTO pl_list(name) SELECT '清單'||id FROM files WHERE id<=60; INSERT INTO pl_item(list,song,pos) SELECT id%60+1,id,id FROM files; INSERT INTO taste SELECT path,1,2 FROM files").unwrap();
        for i in 0..150 { lib::kv_set(&db, &format!("設定{i}"), &json!("值".repeat(40))).unwrap(); }
    }
    fs::create_dir_all(h.data.join("backups")).unwrap();
    backup::make(&h.data, &h.data.join("backups"), Kind::Auto).unwrap();
    h.db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    let whole = fs::read(h.live()).unwrap();
    let left = || -> Vec<i64> {
        let db = h.db();
        ["files", "likes", "plays", "taste", "pl_list", "pl_item"].iter().map(|t| db.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap())
            .chain([db.query_row("SELECT COUNT(*) FROM kv WHERE k LIKE '設定%' OR k='folders'", [], |r| r.get(0)).unwrap()]).collect()
    };
    let (all, pages, mut bad, mut tried) = (left(), whole.len() / 4096, Vec::new(), 0);
    let mut hurt = |what: String, bytes: &[u8]| {
        h.lose(&["", "-wal", "-shm"]);
        fs::write(h.live(), bytes).unwrap();
        if !mend::look(&h.data) { return; }
        tried += 1;
        mend::run(&h.data).unwrap();
        backup::apply(&h.data).unwrap().unwrap();
        let got = left();
        if got != all { bad.push((what, got)); }
    };
    for p in (1..pages).step_by(3) {
        let mut b = whole.clone();
        b[p * 4096..(p + 1) * 4096].fill(0);
        hurt(format!("第 {p} 頁是 0"), &b);
    }
    for n in 1..24 { hurt(format!("剩 {n}/24"), &whole[..whole.len() * n / 24]); }
    hurt("少一個位元組".into(), &whole[..whole.len() - 1]);
    assert!(tried > 40 && bad.is_empty(), "{tried} 次裡 {} 次少了：{all:?}\n{bad:#?}", bad.len());
}

/// 每日備份都沒有了、只剩升級前那一份時，修復也要用它。
#[test]
fn mending_with_only_the_copy_made_before_an_upgrade() {
    let h = Home::new();
    many(&h, 300);
    h.db().execute_batch("DELETE FROM kv WHERE k='lb_app'").unwrap();
    assert!(lib::upgrade(&h.live()).unwrap().is_some());
    fs::write(h.live(), "壞掉".repeat(9000)).unwrap();
    h.lose(&["-wal", "-shm"]);
    assert!(mend::look(&h.data));
    mend::run(&h.data).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert_eq!((h.one::<i64>("SELECT COUNT(*) FROM files"), h.one::<i64>("SELECT COUNT(*) FROM likes")), (300, 100));
}

/// 還原好幾次：第一次還原前的那一份才是真正原本的，不能被之後的擠掉。
#[test]
fn the_first_copy_before_restoring_is_kept() {
    let h = Home::new();
    many(&h, 20);
    let file = backup::make(&h.data, h.tmp.path(), Kind::Manual).unwrap();
    h.db().execute("INSERT INTO plays VALUES('/只有這時候有',9)", []).unwrap();
    let mut first = None;
    for _ in 0..6 {
        backup::prepare(&h.data, &file).unwrap();
        first = first.or(backup::apply(&h.data).unwrap().unwrap().before);
    }
    let left: Vec<PathBuf> = backup::list(&h.data).into_iter().filter(|b| b.kind == Kind::Before).map(|b| b.path).collect();
    assert!(left.len() <= 7 && left.contains(first.as_ref().unwrap()), "{left:?}");
}

async fn call(r: &Rig, path: &str, v: Value) -> Value {
    let (code, out) = r.post(path, &v.to_string()).await;
    assert_eq!(code, 200, "{path} {out}");
    out
}

async fn said(r: &Rig) -> Value { r.json("/api/notices").await }

/// 音樂庫的檔案不見、變成 0 位元組：要說，最近的備份不能被之後的每日備份擠掉，按一下就還原得回來。
#[tokio::test]
async fn a_lost_library_is_noticed_and_its_backup_kept() {
    for how in ["不見", "空的", "被開成新的"] {
        let h = Home::new();
        many(&h, 30);
        let now = lib::now() as i64;
        for d in [20, 3, 2, 1] { backup::daily_at(&h.data, now - d * DAY).unwrap().unwrap(); }
        h.lose(&["", "-wal", "-shm"]);
        match how { "空的" => fs::write(h.live(), "").unwrap(), "被開成新的" => drop(h.db()), _ => {} }
        let Some(r) = Rig::new(&h.data, None).await else { return };
        let v = said(&r).await;
        assert!(v["list"].as_array().unwrap().len() == 1 && v["lost"].is_string(), "{how}：{v}");
        assert!(backup::upgrades(&h.data).is_empty(), "空的不必留升級前的備份");
        // 不理它，照引導重新開始用
        let song = other();
        h.song(&song);
        call(&r, "/api/folders", json!({"folders": [h.root]})).await;
        until("掃描", async || r.json("/api/settings").await["tracks"] == 1).await;
        r.stop().await;
        for d in 1..60 { backup::daily_at(&h.data, now + d * DAY).unwrap().unwrap(); }
        // 還沒決定之前，每次開都要說
        let r = Rig::new(&h.data, None).await.unwrap();
        let v = said(&r).await;
        let file = v["lost"].as_str().unwrap_or_else(|| panic!("{how}：{v}")).to_string();
        let d = backup::check(&h.data, Path::new(&file)).unwrap().detail.unwrap();
        assert_eq!((d.tracks, d.likes, d.plays), (30, 10, 30), "{how}");
        r.stop().await;
        backup::prepare(&h.data, Path::new(&file)).unwrap();
        let r = Rig::new(&h.data, None).await.unwrap();
        let v = said(&r).await;
        assert!(v["lost"].is_null() && v["list"].as_array().unwrap().len() == 1, "只剩「已還原」：{v}");
        assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM likes"), 10);
        r.stop().await;
    }
}

/// 按「知道了」之後不再說；真的第一次使用的人看不到。
#[tokio::test]
async fn a_new_user_is_not_told_about_a_lost_library() {
    let h = Home::new();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let quiet = async |r: &Rig| { let v = said(r).await; assert!(v["list"].as_array().unwrap().is_empty() && v["lost"].is_null(), "{v}") };
    quiet(&r).await;
    // 音樂庫還是空的時候自己備份過
    call(&r, "/api/backup", json!({"dir": h.data.join("backups")})).await;
    r.stop().await;
    let r = Rig::new(&h.data, None).await.unwrap();
    quiet(&r).await;
    r.stop().await;

    let h = Home::new();
    many(&h, 10);
    backup::daily(&h.data).unwrap().unwrap();
    // 平常開啟
    let r = Rig::new(&h.data, None).await.unwrap();
    quiet(&r).await;
    r.stop().await;
    // 這裡不能用 lose：它等的時候占住唯一的執行緒，剛關掉的 Rondo 最後那則通知醒不過來，一直拿著資料庫
    until("刪掉音樂庫", async || ["", "-wal", "-shm"].iter().all(|end| fs::remove_file(format!("{}{end}", h.live().display())).is_ok() || !Path::new(&format!("{}{end}", h.live().display())).exists())).await;
    let r = Rig::new(&h.data, None).await.unwrap();
    assert!(said(&r).await["lost"].is_string());
    call(&r, "/api/notices", json!({})).await;
    quiet(&r).await;
    r.stop().await;
    let r = Rig::new(&h.data, None).await.unwrap();
    quiet(&r).await;
    r.stop().await;
}

/// 升級前的備份沒做成、之後才補做的，裡面已經是用過的資料，要說清楚。
#[tokio::test]
async fn a_late_copy_is_not_called_before_the_upgrade() {
    let h = Home::new();
    many(&h, 10);
    h.db().execute_batch("DELETE FROM kv WHERE k='lb_app'").unwrap();
    fs::write(h.data.join("backups"), "擋住").unwrap();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let v = said(&r).await;
    assert!(v["list"].as_array().unwrap().len() == 1 && v["list"][0].as_str().unwrap().starts_with("升級前的備份沒有做成"), "{v}");
    r.stop().await;
    fs::remove_file(h.data.join("backups")).unwrap();
    let r = Rig::new(&h.data, None).await.unwrap();
    let v = said(&r).await;
    assert!(v["list"].as_array().unwrap().len() == 1, "{v}");
    let list = r.json("/api/backup").await["list"].clone();
    assert_eq!((list[0]["kind"].as_str(), list.as_array().unwrap().len()), (Some("late"), 1), "{list}");
    assert_eq!(backup::upgrades(&h.data).len(), 1, "檔名不變，舊版的清單也看得到");
    r.stop().await;
}

/// 開啟時資料夾是空的，之後東西回來了：「不見了幾首」要自己歸零，不必等到隔天。監看收不到通知的也一樣。
#[tokio::test]
async fn the_missing_count_goes_back_to_zero() {
    let h = Home::new();
    for i in 0..4 { wav(&common::at(&h.root, &format!("甲/0{i}.wav")), 1.0 + f64::from(i), 1, &[("title", &format!("曲{i}")), ("album", "甲")]); }
    // 有封面的，回來時會重找封面：不能因此當成還有變動
    image::RgbImage::new(300, 300).save(common::at(&h.root, "甲/cover.png")).unwrap();
    lib::kv_set(&h.db(), "folders", &json!([h.root])).unwrap();
    h.scan();
    let away = h.tmp.path().join("還沒掛好");
    fs::rename(h.root.join("甲"), &away).unwrap();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    within(40, "先留著", async || r.json("/api/library").await["held"] == 4).await;
    fs::rename(&away, h.root.join("甲")).unwrap();
    within(120, "歸零", async || r.json("/api/library").await["held"] == 0).await;
    assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM tracks"), 4);
    r.stop().await;
}

/// 同一個資料夾裡互換檔名、又都改了標籤：最愛、次數、更正跟著聲音走，不跟著檔名走。
#[test]
fn swapped_and_retagged_together() {
    let at = |path: &'static str, title: &'static str, track: &'static str, sec: f64, seed: u8| Song { path, title, artist: "甲", album: "專輯", track, sec, seed };
    let (a, b, c) = (at("甲/Track 01.wav", "夜", "2", 100.0, 1), at("甲/Track 02.wav", "朝", "1", 150.0, 2), at("甲/Track 03.wav", "昼", "3", 205.0, 3));
    let run = |what: &str, now: &[Song], who: &[usize]| {
        let h = Home::new();
        h.put(&[a, b, c, other()]);
        h.scan();
        let ids = h.use_all(&[a, b, c]);
        // 每首多按幾次，才看得出是誰的
        for (n, id) in ids.iter().enumerate() { (0..n).for_each(|_| lib::played(&h.db(), *id, 9.0).unwrap()) }
        h.put(now);
        h.scan();
        for (s, w) in now.iter().zip(who) {
            assert_eq!((h.id(s.path), h.mine(s.path)), (ids[*w], [1, 1 + *w as i64, 1]), "{what}：{}", s.path);
            assert_eq!(h.one::<String>(&format!("SELECT title FROM tracks WHERE id={}", ids[*w])), s.title, "{what}");
        }
        assert_eq!(h.one::<i64>("SELECT COUNT(*) FROM files"), 4, "{what}");
        // 換回去就和原本一樣
        h.put(&[a, b, c]);
        h.scan();
        assert_eq!([a, b, c].map(|s| h.id(s.path)).to_vec(), ids, "{what}，換回去");
        for (n, s) in [a, b, c].iter().enumerate() { assert_eq!(h.mine(s.path), [1, 1 + n as i64, 1], "{what}，換回去") }
    };
    let (x, y) = (Song { path: a.path, title: "朝 -本編-", track: "1", ..b }, Song { path: b.path, title: "夜 (改)", track: "2", ..a });
    run("兩首對調", &[x, y], &[1, 0]);
    run("三首輪換", &[Song { path: a.path, title: "一", ..b }, Song { path: b.path, title: "二", ..c }, Song { path: c.path, title: "三", ..a }], &[1, 2, 0]);
    // 只改標籤、沒有換：照舊
    run("只改標籤", &[Song { title: "夜 改", ..a }, Song { title: "朝 改", ..b }], &[0, 1]);
}

/// 看起來像互換、其實不確定的都不猜，照舊跟著路徑。
#[test]
fn unsure_swaps_are_left_alone() {
    let at = |path: &'static str, title: &'static str, sec: f64, seed: u8| Song { path, title, artist: "甲", album: "專輯", track: "1", sec, seed };
    let (a, b, c) = (at("甲/01.wav", "夜", 100.0, 1), at("甲/02.wav", "朝", 150.0, 2), at("甲/03.wav", "昼", 150.0, 3));
    let run = |what: &str, first: &[Song], now: &[Song]| {
        let h = Home::new();
        h.put(first);
        h.song(&other());
        h.scan();
        let ids = h.use_all(first);
        h.put(now);
        h.scan();
        for (s, id) in first.iter().zip(ids) { assert_eq!((h.id(s.path), h.mine(s.path)), (id, [1, 1, 1]), "{what}：{}", s.path) }
    };
    // 朝、昼一樣長：不知道是哪一首
    run("有兩首一樣長", &[a, b, c], &[Song { path: a.path, title: "誰", ..b }, Song { path: b.path, title: "夜 改", ..a }, Song { title: "昼 改", ..c }]);
    // 只有一邊像：另一邊換成別的長度
    run("湊不成一圈", &[a, b], &[Song { path: a.path, title: "朝 改", ..b }, Song { path: b.path, title: "新", sec: 125.0, ..a }]);
    // 不同資料夾的不看
    let d = Song { path: "乙/02.wav", ..b };
    run("不同資料夾", &[a, d], &[Song { path: a.path, title: "朝 改", ..b }, Song { path: d.path, title: "夜 改", ..a }]);
}
