//! 資料庫損壞後的自動修復。資料全部是自製的。
mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;
use rondo_core::backup::{self, mend, Kind};
use rondo_core::ext::store::{Item, Store};
use rondo_core::library as lib;
use rusqlite::{params, Connection};
use serde_json::json;
use server::{until, Rig};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const SONGS: usize = 1500;

fn song(i: usize) -> String {
    lib::normpath(&format!("/音樂/專輯 {}/{i:04}.flac", i / 10))
}

/// 使用者的紀錄；專輯、歌曲、人物可以重新推導，不在這裡比。
fn records(db: &Connection) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for sql in ["SELECT 'plays|'||path||'|'||at FROM plays", "SELECT 'likes|'||path FROM likes", "SELECT 'edit|'||kind||key||field||value FROM lb_edit",
                "SELECT 'item|'||id||'|'||list||'|'||song FROM pl_item", "SELECT 'list|'||id||name FROM pl_list", "SELECT 'file|'||id||path||tags FROM files", "SELECT 'set|'||v FROM kv WHERE k='folders'",
                "SELECT 'heard|'||batch||path||'|'||n FROM pl_heard", "SELECT 'given|'||batch||path FROM pl_given", "SELECT 'undo|'||batch||key||new FROM lb_undo"] {
        out.extend(db.prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap));
    }
    out
}

fn write(db: &mut Connection, from: usize, to: usize) {
    let tx = db.transaction().unwrap();
    for i in from..to {
        let tags = json!({"title": format!("曲{i}"), "artist": ["甲"], "album": format!("專輯 {}", i / 10), "track": i % 10 + 1, "note": "字".repeat(60)});
        tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,7)", params![song(i), i as i64, tags.to_string()]).unwrap();
        tx.execute("INSERT INTO plays VALUES(?,?)", params![song(i), i as f64 + 0.5]).unwrap();
        tx.execute("INSERT INTO pl_heard(batch,path,n) VALUES(1,?,?)", params![song(i), i as i64 + 1]).unwrap();
        tx.execute("INSERT INTO pl_given(batch,path,at) VALUES(1,?,7)", [song(i)]).unwrap();
        tx.execute("INSERT INTO lb_edit VALUES('track',?,'title',?,1)", params![song(i), json!(format!("改{i}")).to_string()]).unwrap();
        tx.execute("INSERT INTO lb_undo VALUES('track',?,'title',1,NULL,?,NULL)", params![song(i), json!(format!("改{i}")).to_string()]).unwrap();
        tx.execute("INSERT INTO pl_item(list,song,pos) VALUES(1,?,?)", params![i as i64, i as i64]).unwrap();
        if i % 3 == 0 {
            tx.execute("INSERT INTO likes VALUES(?,1)", [song(i)]).unwrap();
        }
    }
    tx.commit().unwrap();
}

struct Home { tmp: tempfile::TempDir }

impl Home {
    /// 三分之二在備份裡，三分之一是備份之後才有的，另外刪掉一個備份裡有的最愛。
    fn new(saved: bool) -> Self {
        let me = Self { tmp: tempfile::tempdir().unwrap() };
        let mut db = lib::open(&me.live()).unwrap();
        lib::kv_set(&db, "folders", &json!(["/音樂"])).unwrap();
        db.execute("INSERT INTO pl_list(name) VALUES('清單')", []).unwrap();
        write(&mut db, 0, SONGS * 2 / 3);
        lib::rebuild(&mut db, &["/音樂".into()]).unwrap();
        if saved {
            fs::create_dir_all(me.data().join("backups")).unwrap();
            backup::make(me.data(), &me.data().join("backups"), Kind::Auto).unwrap();
        }
        write(&mut db, SONGS * 2 / 3, SONGS);
        db.execute("DELETE FROM likes WHERE path=?", [song(0)]).unwrap();
        lib::rebuild(&mut db, &["/音樂".into()]).unwrap();
        me
    }
    fn data(&self) -> &Path { self.tmp.path() }
    fn live(&self) -> PathBuf { self.data().join("library.db") }
    fn mend(&self) {
        assert!(mend::look(self.data()));
        mend::run(self.data()).unwrap();
        backup::apply(self.data()).unwrap().unwrap();
        assert!(!mend::look(self.data()));
    }
    fn kept(&self) -> bool {
        fs::read_dir(self.data()).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("library.db.bad"))
    }
}

fn pages(db: &Path) -> (u64, u64) {
    let size = Connection::open(db).unwrap().query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0)).unwrap() as u64;
    (size, fs::metadata(db).unwrap().len() / size)
}

fn smash(db: &Path, at: u64, with: &[u8]) {
    let mut f = fs::OpenOptions::new().write(true).open(db).unwrap();
    f.seek(SeekFrom::Start(at)).unwrap();
    f.write_all(with).unwrap();
}

fn root(db: &Path, name: &str) -> u64 {
    Connection::open(db).unwrap().query_row("SELECT rootpage FROM sqlite_master WHERE name=?", [name], |r| r.get::<_, i64>(0)).unwrap() as u64
}

/// 隨機弄壞幾頁：備份裡有的都在，之後的只少掉壞掉那幾頁上的，也不會多出沒有過的東西。
#[test]
fn random_damage_keeps_everything_readable() {
    let home = Home::new(true);
    let was = records(&lib::open(&home.live()).unwrap());
    let old = {
        let r = home.data().join("看");
        fs::create_dir_all(&r).unwrap();
        let b = backup::list(home.data()).remove(0);
        backup::prepare(&r, &b.path).unwrap();
        backup::apply(&r).unwrap().unwrap();
        records(&lib::open(&r.join("library.db")).unwrap())
    };
    let whole = fs::read(home.live()).unwrap();
    let (size, count) = pages(&home.live());
    let seeds: u64 = std::env::var("SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(25);
    let (mut hit, mut many) = (0, 0);
    for seed in 0..seeds {
        let mut r = fastrand::Rng::with_seed(seed);
        fs::write(home.live(), &whole).unwrap();
        let bad = r.usize(1..4);
        for _ in 0..bad {
            let junk: Vec<u8> = if r.bool() { vec![0; size as usize] } else { std::iter::repeat_with(|| r.u8(..)).take(size as usize).collect() };
            smash(&home.live(), r.u64(1..count) * size, &junk);
        }
        // 剛好壞在沒有用到的頁
        if !mend::look(home.data()) {
            continue;
        }
        hit += 1;
        home.mend();
        let now = records(&lib::open(&home.live()).unwrap());
        let gone: Vec<_> = was.intersection(&old).filter(|x| !now.contains(*x)).collect();
        assert!(gone.is_empty(), "{seed}：{gone:?}");
        let odd: Vec<_> = now.iter().filter(|x| !was.contains(*x) && !old.contains(*x)).collect();
        assert!(odd.is_empty(), "{seed}：{odd:?}");
        // 一頁最多毀掉一張表備份之後的部分（壞的剛好是樹根）；多數時候只少那一頁上的
        let lost = was.difference(&now).count();
        assert!(lost <= bad * SONGS / 3, "{seed}：少了 {lost} 筆");
        many += u64::from(lost > 150);
        assert!(home.kept());
    }
    assert!(hit > seeds / 2 && many * 5 < hit, "{many}/{hit}");
}

/// 只壞了一張表的一頁：別的表照損壞的檔案，之後取消的最愛不會跑回來。
#[test]
fn later_changes_win_over_the_backup() {
    let home = Home::new(true);
    let was = records(&lib::open(&home.live()).unwrap());
    let (size, _) = pages(&home.live());
    smash(&home.live(), (root(&home.live(), "albums") - 1) * size, &vec![0; size as usize]);
    home.mend();
    let mut db = lib::connect(&home.live()).unwrap();
    assert_eq!(records(&db), was);
    // 索引要重建，專輯就都回來了
    assert!(lib::outdated(&db));
    lib::refresh(&mut db, &["/音樂".into()]).unwrap();
    assert_eq!(lib::albums(&db).unwrap().len(), SONGS / 10);
}

/// 只毀了開頭：借備份的目錄，之後的紀錄也找得回來。
#[test]
fn a_lost_header_loses_nothing() {
    let home = Home::new(true);
    let was = records(&lib::open(&home.live()).unwrap());
    smash(&home.live(), 0, &[0xA5; 4096]);
    // 上次修到一半被關掉
    fs::create_dir_all(home.data().join("restore")).unwrap();
    for t in ["", "-wal", "-shm"] { fs::write(home.data().join(format!("restore/rondo-1-2-0.tmp{t}")), "半份").unwrap(); }
    home.mend();
    assert_eq!(fs::read_dir(home.data().join("restore")).unwrap().count(), 0);
    assert_eq!(records(&lib::open(&home.live()).unwrap()), was);
}

/// 還原過之後每張表的位置都換了，舊備份的目錄對不上：不能把別的內容當成紀錄。
#[test]
fn a_foreign_layout_is_not_trusted() {
    let home = Home::new(true);
    let mut old = records(&lib::open(&home.live()).unwrap());
    let db = lib::open(&home.live()).unwrap();
    db.execute("DELETE FROM likes", []).unwrap();
    db.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE au_new(x); DROP TABLE likes; DROP TABLE lb_edit; VACUUM").unwrap();
    drop(db);
    let mut db = lib::open(&home.live()).unwrap();
    lib::rebuild(&mut db, &["/音樂".into()]).unwrap();
    drop(db);
    old.extend(records(&lib::open(&home.live()).unwrap()));
    old.insert(format!("likes|{}", song(0)));
    smash(&home.live(), 0, &[0; 4096]);
    home.mend();
    let now = records(&lib::open(&home.live()).unwrap());
    let odd: Vec<_> = now.difference(&old).take(5).collect();
    assert!(odd.is_empty(), "{odd:?}");
    assert!(now.iter().filter(|r| r.starts_with("plays")).count() >= SONGS * 2 / 3);
}

/// 整個檔案都不是資料庫了：用備份。
#[test]
fn a_ruined_file_falls_back_to_the_backup() {
    let home = Home::new(true);
    let len = fs::metadata(home.live()).unwrap().len();
    fs::write(home.live(), vec![7; len as usize]).unwrap();
    home.mend();
    let db = lib::open(&home.live()).unwrap();
    assert_eq!(records(&db).iter().filter(|r| r.starts_with("plays")).count(), SONGS * 2 / 3);
    drop(db);
    assert!(home.kept());
}

/// 最近的備份也壞了就用再前一份；完全沒有備份時，讀得到的都留下。
#[test]
fn bad_or_missing_backups() {
    let home = Home::new(true);
    let good = backup::list(home.data()).remove(0).path;
    fs::write(good.with_file_name("rondo-20990101-000000-auto.rondo-backup"), "壞的").unwrap();
    fs::write(home.live(), [7; 9000]).unwrap();
    home.mend();
    assert_eq!(lib::open(&home.live()).unwrap().query_row("SELECT COUNT(*) FROM plays", [], |r| r.get::<_, isize>(0)).unwrap(), SONGS as isize * 2 / 3);

    let home = Home::new(false);
    let (size, _) = pages(&home.live());
    smash(&home.live(), (root(&home.live(), "p_path") - 1) * size, &vec![0; size as usize]);
    let was = {
        let db = Connection::open(home.live()).unwrap();
        db.query_row("SELECT COUNT(*) FROM plays NOT INDEXED", [], |r| r.get::<_, isize>(0)).unwrap()
    };
    assert_eq!(was, SONGS as isize);
    home.mend();
    assert_eq!(lib::open(&home.live()).unwrap().query_row("SELECT COUNT(*) FROM plays", [], |r| r.get::<_, isize>(0)).unwrap(), SONGS as isize);

    // 什麼都沒有：原檔不動
    let home = Home::new(false);
    smash(&home.live(), 0, &[0; 4096]);
    let was = fs::read(home.live()).unwrap();
    assert!(mend::look(home.data()));
    assert!(mend::run(home.data()).is_err());
    assert!(backup::apply(home.data()).unwrap().is_none());
    assert_eq!(fs::read(home.live()).unwrap(), was);
}

/// 沒有壞的不動，刪過的清單的編號也不會再發出來。
#[test]
fn numbers_are_not_reused() {
    let home = Home::new(true);
    assert!(!mend::look(home.data()));
    let db = lib::open(&home.live()).unwrap();
    db.execute_batch("INSERT INTO pl_list(name) VALUES('刪掉的'); DELETE FROM pl_list WHERE id=2; INSERT INTO files(id,path) VALUES(9000,'/音樂/x'); DELETE FROM files WHERE id=9000").unwrap();
    lib::kv_set(&db, "lb_last_id", &json!(9000)).unwrap();
    drop(db);
    let (size, _) = pages(&home.live());
    smash(&home.live(), (root(&home.live(), "plays") - 1) * size, &vec![0; size as usize]);
    home.mend();
    let db = lib::open(&home.live()).unwrap();
    db.execute("INSERT INTO pl_list(name) VALUES('新的')", []).unwrap();
    assert_eq!(db.last_insert_rowid(), 3);
    assert!(lib::kv_get(&db, "lb_last_id").unwrap().as_i64().unwrap() >= 9000);
}

/// 外部資料壞掉：手動配對從備份與讀得到的部分找回來。
#[test]
fn matches_survive_a_broken_external_file() {
    let home = Home::new(true);
    let pick = |s: &Store, key: &str| s.put("album", key, &Item { state: "ok".into(), id: format!("選-{key}"), by: "user".into(), data: json!({}), ..Default::default() }).unwrap();
    let s = Store::open(&home.live()).unwrap();
    pick(&s, "甲");
    drop(s);
    backup::make(home.data(), &home.data().join("backups"), Kind::Manual).unwrap();
    let s = Store::open(&home.live()).unwrap();
    pick(&s, "乙");
    drop(s);
    let file = home.data().join("external.db");
    let (size, _) = pages(&file);
    let whole = fs::read(&file).unwrap();
    smash(&file, (root(&file, "x_art") - 1) * size, &vec![0xA5; size as usize]);
    let has = |key: &str| Store::open(&home.live()).unwrap().get("album", key).is_some_and(|i| i.by == "user" && i.id == format!("選-{key}"));
    assert!(has("甲") && has("乙"));
    // 開頭也毀了，只剩備份
    fs::write(&file, &whole).unwrap();
    smash(&file, 0, &[1; 4096]);
    assert!(has("甲") && !has("乙"));
}

/// 給下一個測試用：在另一個程序裡開啟，才能強制結束。
#[test]
fn opens_in_another_process() {
    let Some(data) = std::env::var_os("RONDO_MEND").map(PathBuf::from) else { return };
    mend::run(&data).unwrap();
    Store::open(&data.join("library.db")).unwrap();
}

/// 換外部資料換到一半被強制結束，下次開啟要接著做，手動配對不能只剩在壞掉的檔案裡。
#[test]
fn matches_survive_being_killed_halfway() {
    let home = Home::new(false);
    let file = home.data().join("external.db");
    let s = Store::open(&home.live()).unwrap();
    s.with(|db| {
        let tx = db.unchecked_transaction()?;
        for i in 0..60_000 {
            tx.prepare_cached("INSERT INTO x_item(kind,key,state,ref,by,data) VALUES('album',?1,'ok',?1,'user',?2)")?.execute(params![format!("輯{i}"), "字".repeat(40)])?;
        }
        tx.commit()?;
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    }).unwrap();
    drop(s);
    let (size, _) = pages(&file);
    smash(&file, (root(&file, "x_art") - 1) * size, &vec![0xA5; size as usize]);
    let broken = fs::read(&file).unwrap();
    let names = || fs::read_dir(home.data()).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("external.db")).collect::<BTreeSet<_>>();
    // 檔案每多出一種樣子的那一刻，以及之後的不同時間點
    for wait in [0, 5, 20, 60, 120, 250, 400, 700] {
        for f in names() { fs::remove_file(home.data().join(f)).unwrap(); }
        fs::write(&file, &broken).unwrap();
        let was = names();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "opens_in_another_process"]).env("RONDO_MEND", home.data()).stdout(std::process::Stdio::null()).spawn().unwrap();
        while names() == was && child.try_wait().unwrap().is_none() {}
        std::thread::sleep(std::time::Duration::from_millis(wait));
        let _ = child.kill();
        child.wait().unwrap();
        let seen = names();
        mend::run(home.data()).unwrap();
        let n = Store::open(&home.live()).unwrap().with(|db| db.query_row("SELECT COUNT(*) FROM x_item WHERE by='user'", [], |r| r.get::<_, i64>(0))).unwrap();
        assert_eq!(n, 60_000, "{wait} 毫秒：{seen:?}");
        assert!(names().iter().any(|n| n.starts_with("external.db.bad-")));
    }
}

/// 主檔已經搬開、`-wal` 還留在原地就斷電：裡面最後選的也要找得回來，而且不能混進新檔案。
#[test]
fn a_power_cut_between_the_parts_of_a_file() {
    let home = Home::new(false);
    let file = home.data().join("external.db");
    let part = |tail: &str| home.data().join(format!("external.db{tail}"));
    let s = Store::open(&home.live()).unwrap();
    let pick = |key: &str| s.put("album", key, &Item { state: "ok".into(), id: format!("選-{key}"), by: "user".into(), data: json!({}), ..Default::default() }).unwrap();
    pick("甲");
    s.with(|db| db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))).unwrap();
    pick("乙");
    // 還開著的時候複製，-wal 裡就有還沒寫回去的
    let (main, wal) = (fs::read(&file).unwrap(), fs::read(part("-wal")).unwrap());
    assert!(!wal.is_empty());
    drop(s);
    for f in ["", "-wal", "-shm"] { let _ = fs::remove_file(part(f)); }
    fs::write(part(".mend"), main).unwrap();
    fs::write(part("-wal"), wal).unwrap();
    mend::run(home.data()).unwrap();
    let s = Store::open(&home.live()).unwrap();
    assert_eq!(["甲", "乙"].map(|k| s.get("album", k).map(|i| i.id)), [Some("選-甲".into()), Some("選-乙".into())]);
    assert!(!part(".mend").exists());
}

/// 損壞的音樂庫已經搬開、還沒換上修好的就斷電，下次又剛好磁碟滿：不能變成空的音樂庫。
#[test]
fn a_full_disk_after_a_power_cut_does_not_end_empty() {
    let home = Home::new(true);
    let was = records(&lib::open(&home.live()).unwrap());
    smash(&home.live(), 0, &[0; 4096]);
    assert!(mend::look(home.data()));
    mend::run(home.data()).unwrap();
    let cut = std::panic::catch_unwind(|| backup::apply_with(home.data(), &mut |s| if matches!(s, backup::Step::Copy(_)) { panic!("斷電") } else { Ok(()) }));
    assert!(cut.is_err());
    assert!(backup::apply_with(home.data(), &mut |s| if matches!(s, backup::Step::Copy(_)) { Err("磁碟滿".into()) } else { Ok(()) }).is_err());
    // 之後有空間了：同一次或下一次啟動
    drop(lib::open(&home.live()));
    if mend::look(home.data()) {
        mend::run(home.data()).unwrap();
    }
    backup::apply(home.data()).unwrap();
    let now = records(&lib::open(&home.live()).unwrap());
    assert!(was.difference(&now).count() < was.len() / 10, "少了 {} / {}", was.difference(&now).count(), was.len());
}

/// 磁碟放不下解開的備份時，不能當成沒有備份：有空間之後，備份裡的要找得回來（同 `kept::full_disk`，路徑放在 RONDO_SMALL）。
#[test]
fn a_full_disk_is_not_a_missing_backup() {
    let Some(small) = std::env::var_os("RONDO_SMALL").map(PathBuf::from) else { return };
    let home = Home::new(true);
    let pick = |s: &Store, key: &str| s.put("album", key, &Item { state: "ok".into(), id: format!("選-{key}"), by: "user".into(), data: json!({}), ..Default::default() }).unwrap();
    pick(&Store::open(&home.live()).unwrap(), "甲");
    let good = backup::make(home.data(), &home.data().join("backups"), Kind::Manual).unwrap();
    let was = records(&lib::open(&home.live()).unwrap());
    let data = small.join("修復");
    for broken in ["external.db", "library.db"] {
        let _ = fs::remove_dir_all(&data);
        fs::create_dir_all(data.join("backups")).unwrap();
        fs::copy(&good, data.join("backups").join(good.file_name().unwrap())).unwrap();
        for f in ["library.db", "external.db"] {
            rusqlite::Connection::open(home.data().join(f)).unwrap().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
            fs::copy(home.data().join(f), data.join(f)).unwrap();
        }
        let file = data.join(broken);
        if broken == "external.db" {
            smash(&file, 0, &[1; 4096]);
        } else {
            let (size, _) = pages(&file);
            smash(&file, (root(&file, "likes") - 1) * size, &vec![0xA5; size as usize]);
        }
        let stuff = small.join("塞滿");
        let mut out = fs::File::create(&stuff).unwrap();
        while out.write_all(&[0; 4096]).is_ok() {}
        out.set_len(out.metadata().unwrap().len() - (500 << 10)).unwrap();
        drop(out);
        let start = || {
            let _ = mend::run(&data);
            let _ = backup::apply(&data);
            drop(Store::open(&data.join("library.db")).unwrap());
            assert!(lib::connect(&data.join("library.db")).is_ok(), "照樣能開啟");
        };
        mend::look(&data);
        start();
        fs::remove_file(&stuff).unwrap();
        mend::look(&data);
        start();
        // 空間不足的那次之後選的要留著，之前的也要回來
        assert_eq!(Store::open(&data.join("library.db")).unwrap().get("album", "甲").map(|i| i.id).as_deref(), Some("選-甲"), "{broken}");
        assert_eq!(records(&lib::open(&data.join("library.db")).unwrap()), was, "{broken}");
    }
    fs::remove_dir_all(&data).unwrap();
}

/// 整個程式：打不開時自己修好再開，修好後歌都在。
#[tokio::test]
async fn the_program_opens_after_repair() {
    let home = Home::new(true);
    smash(&home.live(), 0, &[0; 4096]);
    let r = Rig::new(home.data(), None).await.unwrap();
    until("索引建好", async || r.json("/api/browse/albums").await.as_array().unwrap().len() == SONGS / 10).await;
    r.stop().await;
}
