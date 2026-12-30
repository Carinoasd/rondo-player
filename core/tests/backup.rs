//! 備份與還原：完整來回、不可信的備份檔、每一步都可能失敗的還原。資料全部是自製的。
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use rondo_core::backup::{self, Kind, Step};
use rondo_core::ext::store::{Item, Store};
use rondo_core::library as lib;
use rusqlite::{params, types::Value as Sql, Connection};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

const DAY: i64 = 86400;

struct Home {
    tmp: TempDir,
    data: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("資料 りんどう");
        fs::create_dir_all(data.join("covers")).unwrap();
        Self { tmp, data }
    }

    fn live(&self) -> PathBuf {
        self.data.join("library.db")
    }

    fn db(&self) -> Connection {
        lib::open(&self.live()).unwrap()
    }

    fn dir(&self, name: &str) -> PathBuf {
        let d = self.tmp.path().join(name);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn root(&self) -> String {
        lib::normpath(self.tmp.path().join("音樂 庫").to_str().unwrap())
    }

    fn song(&self, i: usize) -> String {
        lib::normpath(&format!("{}/専輯 {}/{i:04}.flac", self.root(), i / 10))
    }

    /// 一個有內容的音樂庫；`n` 決定大小。
    fn fill(&self, n: usize) -> &Self {
        let mut db = self.db();
        let tx = db.transaction().unwrap();
        for i in 0..n {
            let tags = json!({"title": format!("曲{i}"), "artist": ["東山奈央"], "album": format!("専輯 {}", i / 10), "track": i % 10 + 1, "note": "字".repeat(200)});
            tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1.5,?,?,7)", params![self.song(i), i as i64, tags.to_string()]).unwrap();
        }
        tx.execute("INSERT INTO likes VALUES(?,1)", [self.song(0)]).unwrap();
        tx.execute("INSERT INTO plays VALUES(?,2)", [self.song(1)]).unwrap();
        tx.execute("INSERT INTO plays VALUES(?,3)", [self.song(1)]).unwrap();
        tx.execute_batch("CREATE TABLE ph_x(a INTEGER PRIMARY KEY, b BLOB); INSERT INTO ph_x VALUES(9,x'00ff10');
            CREATE TABLE pl_x(name TEXT, pos REAL, UNIQUE(name,pos)); INSERT INTO pl_x VALUES('夜の歌',1.5);
            CREATE TABLE \"au_x 空格\"(k TEXT PRIMARY KEY, v) WITHOUT ROWID; INSERT INTO \"au_x 空格\" VALUES('k',NULL);
            CREATE INDEX pl_i ON pl_x(pos)").unwrap();
        lib::kv_set(&tx, "folders", &json!([self.root()])).unwrap();
        lib::kv_set(&tx, "remote", &json!({"phones": ["舊手機"]})).unwrap();
        lib::kv_set(&tx, "player", &json!({"device": "wasapi/{1}", "volume": 40})).unwrap();
        tx.commit().unwrap();
        lib::rebuild(&mut db, &[self.root()]).unwrap();
        self
    }

    fn matches(&self) -> &Self {
        let s = Store::open(&self.live()).unwrap();
        let it = |id: &str, by: &str| Item { state: "ok".into(), id: id.into(), by: by.into(), data: json!({"x": id}), ..Default::default() };
        s.put("album", "甲", &it("選-甲", "user")).unwrap();
        s.put("album", "乙", &it("自動-乙", "auto")).unwrap();
        s.set_hints("甲", &[("人".into(), "p1".into())]).unwrap();
        s.set_art("甲", Some("c0")).unwrap();
        s.set_meta("on", "1").unwrap();
        s.with(|db| db.execute_batch("CREATE TABLE x_new(a INTEGER PRIMARY KEY, b TEXT); INSERT INTO x_new VALUES(3,'新')")).unwrap();
        self
    }

    fn make(&self) -> PathBuf {
        backup::make(&self.data, &self.dir("備份 USB"), Kind::Manual).unwrap()
    }

    fn restore(&self, file: &Path) -> backup::Restored {
        backup::prepare(&self.data, file).unwrap();
        backup::apply(&self.data).unwrap().unwrap()
    }

    /// 除了留下的備份以外，沒有任何半成品
    fn tidy(&self) {
        for d in [self.data.join("restore"), self.data.join("backups"), self.data.clone(), self.dir("備份 USB")] {
            for f in fs::read_dir(d).into_iter().flatten().flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                assert!(!n.contains(".tmp") && !n.contains("pending"), "{n}");
            }
        }
    }
}

/// 全部的表、全部的內容。
fn dump(db: &Connection, skip_restored: bool) -> Vec<String> {
    let names: Vec<(String, String)> = db.prepare("SELECT name,COALESCE(sql,'') FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let mut out = Vec::new();
    for (n, sql) in names {
        out.push(format!("{n}: {sql}"));
        if !sql.starts_with("CREATE TABLE") {
            continue;
        }
        let mut q = db.prepare(&format!("SELECT * FROM \"{n}\"")).unwrap();
        let c = q.column_count();
        let mut rows: Vec<String> = q.query_map([], |r| (0..c).map(|i| r.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap()
            .map(|r| format!("{n} {:?}", r.unwrap())).filter(|r| !(skip_restored && (r.contains("\"restored\"") || r.contains("\"lb_last_id\"") || r.contains("\"lb_restored_at\"")))).collect();
        rows.sort();
        out.extend(rows);
    }
    out
}

fn plain(p: &Path) -> Connection {
    Connection::open(p).unwrap()
}

fn one<T: rusqlite::types::FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn gunzip(file: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    GzDecoder::new(fs::File::open(file).unwrap()).read_to_end(&mut out).unwrap();
    out
}

fn gzip(to: &Path, bytes: &[u8]) {
    let mut gz = GzEncoder::new(fs::File::create(to).unwrap(), Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap();
}

/// 把好的備份改壞：解開、用 SQL 修改、壓回去。
fn forge(h: &Home, good: &Path, sql: &str) -> PathBuf {
    let raw = h.dir("改").join("x.db");
    let _ = fs::remove_file(&raw);
    fs::write(&raw, gunzip(good)).unwrap();
    let db = plain(&raw);
    db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false).unwrap();
    db.execute_batch(sql).unwrap();
    db.close().unwrap();
    let out = h.dir("改").join("改過.rondo-backup");
    gzip(&out, &fs::read(&raw).unwrap());
    out
}

fn refused(h: &Home, file: &Path) -> String {
    let before = dump(&plain(&h.live()), false);
    let e = backup::check(&h.data, file).unwrap_err();
    assert_eq!(backup::prepare(&h.data, file).unwrap_err(), e);
    h.tidy();
    assert!(backup::apply(&h.data).unwrap().is_none());
    assert_eq!(dump(&plain(&h.live()), false), before);
    e
}

#[test]
fn round_trip_covers_every_table() {
    let h = Home::new();
    h.fill(40).matches();
    fs::write(h.data.join("covers/0123.jpg"), "縮圖").unwrap();
    let want = dump(&h.db(), true);
    let file = h.make();
    h.tidy();
    let info = backup::check(&h.data, &file).unwrap();
    let d = info.detail.unwrap();
    assert_eq!((d.tracks, d.albums, d.likes, d.plays, info.kind), (40, 4, 1, 2, Kind::Manual));
    assert_eq!(d.app, env!("CARGO_PKG_VERSION"));
    // 備份裡沒有封面，也沒有能再抓的外部資料
    let raw = h.dir("看").join("a.db");
    fs::write(&raw, gunzip(&file)).unwrap();
    {
        let db = plain(&raw);
        assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM bk_x_item"), 1);
        assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('bk_x_art','bk_x_hint')"), 0);
    }
    assert!(!gunzip(&file).windows(6).any(|w| w == "縮圖".as_bytes()));

    // 之後的變動，還原後都要回到備份時的樣子
    {
        let db = h.db();
        db.execute_batch("DELETE FROM likes; DELETE FROM plays; DROP TABLE ph_x; UPDATE pl_x SET name='改'; CREATE TABLE later(a)").unwrap();
        let s = Store::open(&h.live()).unwrap();
        s.put("album", "甲", &Item { state: "off".into(), by: "user".into(), ..Default::default() }).unwrap();
        s.put("album", "丙", &Item::ok("選-丙", "user", Value::Null)).unwrap();
        s.set_meta("on", "0").unwrap();
        s.with(|db| db.execute_batch("DELETE FROM x_new")).unwrap();
    }
    let r = h.restore(&file);
    assert!(r.external);
    assert_eq!((r.detail.tracks, r.detail.likes), (40, 1));
    assert_eq!(dump(&h.db(), true), want);
    let s = Store::open(&h.live()).unwrap();
    let a = s.get("album", "甲").unwrap();
    assert_eq!((a.id.as_str(), a.by.as_str(), a.state.as_str(), a.due), ("選-甲", "user", "ok", 1.0));
    assert_eq!(s.get("album", "乙").unwrap().id, "自動-乙"); // 自動抓的留著
    assert!(s.get("album", "丙").is_none());
    assert_eq!(s.meta("on").as_deref(), Some("1"));
    assert_eq!(s.hint("人"), None); // 線索來自換掉的那個選擇
    assert_eq!(s.with(|db| db.query_row("SELECT b FROM x_new WHERE a=3", [], |r| r.get::<_, String>(0))).unwrap(), "新");
    // 還原前的資料留著，也能再還原回去
    let before = r.before.unwrap();
    assert_eq!(backup::list(&h.data)[0].kind, Kind::Before);
    h.restore(&before);
    assert_eq!(one::<i64>(&h.db(), "SELECT COUNT(*) FROM likes"), 0);
    assert_eq!(Store::open(&h.live()).unwrap().get("album", "甲").unwrap().state, "off");
    h.tidy();
}

#[test]
fn restore_onto_a_new_computer() {
    let h = Home::new();
    h.fill(30).matches();
    let file = h.make();
    let n = Home::new();
    fs::remove_dir(n.data.join("covers")).unwrap();
    let r = n.restore(&file);
    assert!(r.external && r.before.is_none());
    let db = n.db();
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM tracks"), 30);
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM likes"), 1);
    assert_eq!(one::<Vec<u8>>(&db, "SELECT b FROM ph_x"), [0, 255, 16]);
    assert_eq!(lib::kv_get(&db, "remote"), None); // 手機要重新配對
    let s = Store::open(&n.live()).unwrap();
    assert_eq!(s.get("album", "甲").unwrap().id, "選-甲");
    // 目的地沒有的表會照主鍵建好
    s.with(|db| db.execute("INSERT INTO x_new VALUES(3,'改') ON CONFLICT(a) DO UPDATE SET b=excluded.b", [])).unwrap();
    n.tidy();
}

/// 舊版按了還原就關掉、升級後才換上的：一樣要說已經還原。
#[test]
fn restores_prepared_by_an_older_version_are_told() {
    let h = Home::new();
    h.fill(3);
    backup::prepare(&h.data, &h.make()).unwrap();
    Connection::open(h.data.join("restore/pending.db")).unwrap().execute("DELETE FROM kv WHERE k IN ('lb_restored_at','lb_app')", []).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert!(lib::kv_get(&h.db(), "lb_restored_at").and_then(|v| v.as_f64()).is_some_and(|t| t > 1e9));
}

#[test]
fn damaged_files_are_refused() {
    let h = Home::new();
    h.fill(30).matches();
    let file = h.make();
    let (good, inside) = (fs::read(&file).unwrap(), gunzip(&file));
    let f = h.dir("改").join("壞 掉.rondo-backup");
    for cut in [0, 1, 9, 10, 18, 40, good.len() / 4, good.len() / 2, good.len() - 9, good.len() - 8, good.len() - 4, good.len() - 1] {
        fs::write(&f, &good[..cut]).unwrap();
        refused(&h, &f);
    }
    let mut hit = 0;
    for i in 0..60 {
        let mut b = good.clone();
        let at = 10 + (b.len() - 11) * i / 59;
        b[at] ^= 1 << (i % 8);
        // 有時翻了一個位元，解開還是一模一樣（重複的內容改從另一段抄），那就沒有壞
        let mut out = Vec::new();
        if GzDecoder::new(&b[..]).read_to_end(&mut out).is_ok() && out == inside {
            continue;
        }
        hit += 1;
        fs::write(&f, b).unwrap();
        refused(&h, &f);
    }
    assert!(hit > 54, "{hit}");
    for b in [b"not gzip".to_vec(), vec![0; 5000], [good.clone(), good.clone()].concat(), [&good[..], b"x"].concat()] {
        fs::write(&f, b).unwrap();
        refused(&h, &f);
    }
    // gzip 完好、裡面的資料庫壞掉：不能只靠 CRC
    let raw = gunzip(&h.make());
    let mut hit = 0;
    for page in 1..raw.len() / 4096 {
        let mut b = raw.clone();
        b[page * 4096..page * 4096 + 200].fill(0xA5);
        gzip(&f, &b);
        // 空的頁面壞了沒有影響，其他的都要擋下
        hit += backup::check(&h.data, &f).is_err() as usize;
    }
    assert!(hit * 10 > (raw.len() / 4096) * 8, "{hit}");
    assert!(backup::check(&h.data, &h.dir("改")).is_err());
    assert!(backup::check(&h.data, &h.dir("改").join("沒有")).is_err());
    h.tidy();
}

#[test]
fn bombs_stop_early() {
    let h = Home::new();
    h.fill(5);
    let raw = gunzip(&h.make());
    let f = h.dir("改").join("炸彈.rondo-backup");
    let zeros = vec![0u8; 1 << 20];
    let go = |head: &[u8], mb: usize| {
        let mut gz = GzEncoder::new(fs::File::create(&f).unwrap(), Compression::fast());
        gz.write_all(head).unwrap();
        (0..mb).for_each(|_| gz.write_all(&zeros).unwrap());
        gz.finish().unwrap();
        refused(&h, &f)
    };
    go(&[], 64); // 全是零
    go(&raw, 64); // 比檔頭說的還長
    let mut lie = raw.clone();
    lie[28..32].copy_from_slice(&u32::MAX.to_be_bytes()); // 說自己有 16 TB
    assert!(go(&lie, 1).contains("太大"));
    lie[28..32].copy_from_slice(&20_000u32.to_be_bytes()); // 說的比實際多
    go(&lie, 1);
    lie[28..32].copy_from_slice(&0u32.to_be_bytes());
    go(&lie, 1);
}

#[test]
fn hostile_databases_are_refused() {
    let h = Home::new();
    h.fill(5).matches();
    let good = h.make();
    let odd = "不認得";
    for sql in ["CREATE TRIGGER t AFTER INSERT ON plays BEGIN DELETE FROM likes; END", "CREATE VIEW v AS SELECT '密語'", "CREATE VIRTUAL TABLE v USING fts5(a)",
                // 把類型改成一般資料表也瞞不過
                "CREATE TRIGGER t AFTER INSERT ON plays BEGIN DELETE FROM likes; END; PRAGMA writable_schema=ON; UPDATE sqlite_master SET type='table',rootpage=2 WHERE name='t'"] {
        let e = refused(&h, &forge(&h, &good, sql));
        assert!(!e.contains("密語"));
        assert!(e.contains(odd) || sql.contains("writable"), "{e}");
    }
    for sql in ["PRAGMA user_version=99", "UPDATE bk_meta SET v='2' WHERE k='format'"] {
        assert!(refused(&h, &forge(&h, &good, sql)).contains("較新版"));
    }
    for sql in ["DROP TABLE files", "DROP TABLE likes", "DROP TABLE plays", "DROP TABLE kv", "DROP TABLE bk_meta", "DELETE FROM bk_meta", "ALTER TABLE files RENAME COLUMN path TO 密語",
                "DROP TABLE kv; CREATE TABLE kv(k TEXT, v TEXT)", "DROP TABLE files; CREATE TABLE files(id INT, path TEXT UNIQUE, mtime REAL, size INT, tags TEXT, added REAL)",
                "DROP TABLE lb_gone; CREATE TABLE lb_gone(id INTEGER PRIMARY KEY, path TEXT UNIQUE)", "DROP TABLE lb_todo; CREATE TABLE lb_todo(kind TEXT, id INTEGER)",
                "ALTER TABLE bk_x_item DROP COLUMN ref", "PRAGMA journal_mode=WAL", "UPDATE bk_meta SET v=x'00' WHERE k='format'"] {
        let e = refused(&h, &forge(&h, &good, sql));
        assert!(!e.contains("密語"), "{e}");
    }
    // 目前的音樂庫也有同樣的觸發程序，就是 Rondo 自己的
    let own = "CREATE TRIGGER lb_t AFTER DELETE ON likes BEGIN DELETE FROM ph_x WHERE 0; END";
    h.db().execute_batch(own).unwrap();
    h.restore(&h.make());
    assert_eq!(one::<i64>(&h.db(), "SELECT COUNT(*) FROM sqlite_master WHERE name='lb_t'"), 1);
}

#[test]
fn wicked_contents_are_cleaned() {
    let h = Home::new();
    h.fill(20).matches();
    let good = h.make();
    let mine = r"\\我的NAS\音樂";
    lib::kv_set(&h.db(), "folders", &json!([h.root(), mine])).unwrap();
    lib::kv_set(&h.db(), "remote", &json!({"phones": ["現在的"]})).unwrap();
    let nets = [r"\\evil\share", "//evil/share", r"\\?\UNC\evil\share", r"\\.\pipe\x", "相對"];
    let list = json!([h.root(), mine, nets[0], nets[1], nets[2], nets[3], nets[4], 5, null, ""]).to_string();
    let up = format!("{}{}..{}x.flac", h.root(), std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR);
    let sql = format!("UPDATE kv SET v='{list}' WHERE k='folders';
        UPDATE kv SET v='{{\"device\":\"pcm\",\"volume\":40}}' WHERE k='player';
        INSERT INTO files(path,tags) VALUES('\\\\evil\\share\\a.flac','{{}}'),('/etc/passwd','{{}}'),('{up}','{{}}'),('{}旁邊/a.flac','{{}}'),(x'00','{{}}'),(NULL,'{{}}');
        UPDATE tracks SET path='\\\\evil\\share\\b.flac';
        INSERT INTO lb_gone(id,path) VALUES(9223372036854775807,'x'),(-5,'y'); INSERT INTO lb_todo VALUES('new',9223372036854775807);
        INSERT INTO kv VALUES('eq',x'00ff'),('queue','[[[[');
        UPDATE albums SET cover='../../x',cover_sig='s' WHERE id=1; UPDATE albums SET cover='0123456789abcdef0123',cover_sig='s' WHERE id=2;
        INSERT INTO bk_x_item(kind,key,state,ref,by) VALUES('album','偽','ok','z','auto');
        CREATE TABLE bk_X_ART(key,cover); INSERT INTO bk_X_ART VALUES('偽','../x'); CREATE TABLE bk_sqlite_master(a); CREATE TABLE bk_tracks(a);", h.root());
    let bad = forge(&h, &good, &sql);
    fs::write(h.data.join("covers/0123456789abcdef0123_s.jpg"), "").unwrap();
    let info = backup::prepare(&h.data, &bad).unwrap();
    let dropped = info.detail.unwrap().dropped;
    // `//` 開頭只有在 Windows 上才是網路位置
    assert_eq!(dropped.len(), if cfg!(windows) { 5 } else { 4 }, "{dropped:?}");
    // 準備好之後才撤銷的手機，一樣不能復活
    lib::kv_set(&h.db(), "remote", &json!({"phones": []})).unwrap();
    let r = backup::apply(&h.data).unwrap().unwrap();
    assert_eq!(r.detail.dropped, dropped);
    assert!(r.external);
    let db = h.db();
    let kept = lib::kv_get(&db, "folders").unwrap();
    assert_eq!(kept.as_array().unwrap()[..2], [json!(h.root()), json!(lib::normpath(mine))]);
    assert!(!kept.to_string().contains(r"\\\\evil"), "{kept}");
    assert_eq!(lib::kv_get(&db, "remote").unwrap(), json!({"phones": []}));
    assert_eq!(lib::kv_get(&db, "player").unwrap(), json!({"volume": 40}));
    let mut paths: Vec<String> = db.prepare("SELECT path FROM tracks").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    paths.sort();
    assert_eq!(paths, (0..20).map(|i| h.song(i)).collect::<Vec<_>>());
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM files"), 20);
    assert_eq!(one::<i64>(&db, "SELECT (SELECT COUNT(*) FROM lb_gone)+(SELECT COUNT(*) FROM lb_todo)"), 0);
    assert_eq!(one::<Option<String>>(&db, "SELECT cover FROM albums WHERE id=1"), None);
    assert_eq!(one::<Option<String>>(&db, "SELECT cover_sig FROM albums WHERE id=1"), None);
    assert_eq!(one::<Option<String>>(&db, "SELECT cover FROM albums WHERE id=2").as_deref(), Some("0123456789abcdef0123"));
    let s = Store::open(&h.live()).unwrap();
    assert!(s.get("album", "偽").is_none());
    assert_eq!(s.with(|db| db.query_row("SELECT COUNT(*) FROM x_art WHERE key='偽'", [], |r| r.get::<_, i64>(0))).unwrap(), 0);
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'bk!_%' ESCAPE '!'"), 0);
}

#[test]
fn older_backup_gets_the_missing_tables() {
    let h = Home::new();
    h.fill(12);
    let f = forge(&h, &h.make(), "DROP TABLE credits; DROP TABLE album_artists; PRAGMA user_version=2; PRAGMA page_size=8192; VACUUM");
    h.restore(&f); // 頁面大小也和現在的不同
    let db = h.db();
    assert_eq!(one::<i64>(&db, "SELECT COUNT(DISTINCT track_id) FROM credits"), 12);
    assert_eq!(one::<i64>(&db, "PRAGMA page_size"), 4096);
}

#[test]
fn rotation() {
    let h = Home::new();
    assert!(backup::daily(&h.data).unwrap().is_none()); // 還沒有音樂庫
    assert!(!h.live().exists());
    drop(h.db());
    assert!(backup::daily(&h.data).unwrap().is_none()); // 空的
    h.fill(2);
    let own = h.data.join("backups");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("library-0-1.db"), "升級前的備份").unwrap();
    let hand = backup::make(&h.data, &own, Kind::Manual).unwrap();
    let t0 = 1_798_000_000 / (7 * DAY) * 7 * DAY + 100; // 一週的開頭
    let auto = || backup::list(&h.data).into_iter().filter(|b| b.kind == Kind::Auto).map(|b| (b.created - t0) / DAY).collect::<Vec<_>>();
    for day in 0..60 {
        assert!(backup::daily_at(&h.data, t0 + day * DAY).unwrap().is_some());
        assert!(backup::daily_at(&h.data, t0 + day * DAY + DAY - 1).unwrap().is_none());
    }
    assert_eq!(auto(), [59, 58, 57, 56, 55, 54, 53, 48, 41, 34]);
    // 時鐘調回一個月前：照樣每天備份，未來的不會占掉名額
    for day in 20..32 {
        assert!(backup::daily_at(&h.data, t0 + day * DAY).unwrap().is_some());
    }
    let a = auto();
    assert!((25..32).all(|d| a.contains(&d)), "{a:?}");
    assert!(a.len() <= 18);
    // 沒開的日子不影響舊的
    backup::daily_at(&h.data, t0 + 400 * DAY).unwrap().unwrap();
    assert_eq!(auto().len(), 7);
    assert!(hand.exists() && own.join("library-0-1.db").exists());

    // 同一秒的兩份不會互相蓋掉
    let two = [h.make(), h.make()];
    assert!(two[0] != two[1] && two.iter().all(|p| p.exists()));
    assert!(backup::make(&h.data, Path::new("相對"), Kind::Manual).is_err());
    assert!(backup::make(&h.data, &h.data.join("沒插的隨身碟"), Kind::Manual).is_err());
    h.tidy();
}

#[test]
fn damaged_library_keeps_the_good_backups() {
    let h = Home::new();
    h.fill(800);
    let now = lib::now() as i64;
    for i in 0..7 {
        backup::daily_at(&h.data, now - (10 - i) * DAY).unwrap().unwrap();
    }
    let before = backup::list(&h.data).len();
    let good = backup::list(&h.data)[0].path.clone();
    let mut b = fs::read(h.live()).unwrap();
    let n = b.len();
    b[n / 3..n / 3 + 40_000].fill(0x5A);
    fs::write(h.live(), &b).unwrap();
    assert!(backup::daily(&h.data).is_err());
    assert!(backup::make(&h.data, &h.dir("備份 USB"), Kind::Manual).is_err());
    assert_eq!(backup::list(&h.data).len(), before);
    h.tidy();

    // 現在的已經壞掉，還是能還原；壞掉的留在旁邊
    for junk in [b, b"junk".repeat(3000)] {
        fs::write(h.live(), &junk).unwrap();
        backup::prepare(&h.data, &good).unwrap();
        // 中途失敗時，壞掉的那份原樣搬回來
        assert!(backup::apply_with(&h.data, &mut |s| if matches!(s, Step::Copy(n) if n > 0) { Err("停".into()) } else { Ok(()) }).is_err());
        assert_eq!(fs::read(h.live()).unwrap(), junk);
        let r = h.restore(&good);
        assert_eq!(fs::read(r.before.unwrap()).unwrap(), junk);
        assert_eq!(one::<i64>(&h.db(), "SELECT COUNT(*) FROM tracks"), 800);
    }
}

#[test]
fn backup_while_writing() {
    let h = Home::new();
    h.fill(2000);
    h.db().execute_batch("CREATE TABLE pl_pair(at REAL)").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let (stop, p) = (stop.clone(), h.live());
        move || {
            let mut db = lib::open(&p).unwrap();
            let mut n = 0i64;
            while !stop.load(Ordering::Relaxed) {
                let tx = db.transaction().unwrap();
                tx.execute("INSERT INTO plays VALUES('x',?)", [n]).unwrap();
                tx.execute("INSERT INTO pl_pair VALUES(?)", [n]).unwrap();
                tx.commit().unwrap();
                n += 1;
            }
            n
        }
    });
    let files: Vec<PathBuf> = (0..3).map(|_| h.make()).collect();
    stop.store(true, Ordering::Relaxed);
    assert!(writer.join().unwrap() > 0);
    for f in files {
        backup::check(&h.data, &f).unwrap();
        let raw = h.dir("看").join("a.db");
        fs::write(&raw, gunzip(&f)).unwrap();
        let db = plain(&raw);
        assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM plays WHERE path='x'"), one::<i64>(&db, "SELECT COUNT(*) FROM pl_pair"));
    }
}

/// 舊資料與要還原的備份都準備好；兩邊的內容明顯不同。
fn ready(n: usize) -> (Home, Vec<String>, PathBuf) {
    let h = Home::new();
    h.fill(n).matches();
    let file = h.make();
    let db = h.db();
    db.execute_batch("DELETE FROM likes; UPDATE ph_x SET b=x'77'; UPDATE files SET size=-1").unwrap();
    let s = Store::open(&h.live()).unwrap();
    s.put("album", "甲", &Item::ok("後來選的", "user", Value::Null)).unwrap();
    let old = dump(&db, false);
    backup::prepare(&h.data, &file).unwrap();
    (h, old, file)
}

fn restored(h: &Home) {
    let db = h.db();
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM likes"), 1);
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM files WHERE size<0"), 0);
    assert_eq!(one::<Vec<u8>>(&db, "SELECT b FROM ph_x"), [0, 255, 16]);
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'bk!_%' ESCAPE '!'"), 0);
    assert_eq!(one::<String>(&db, "PRAGMA integrity_check"), "ok");
    assert_eq!(Store::open(&h.live()).unwrap().get("album", "甲").unwrap().id, "選-甲");
    h.tidy();
}

#[test]
fn failure_at_every_step_changes_nothing() {
    let (h, old, file) = ready(800);
    let mut steps = Vec::new();
    backup::apply_with(&h.data, &mut |s| { steps.push(s); Ok(()) }).unwrap().unwrap();
    restored(&h);
    let copied = steps.iter().position(|s| *s == Step::Copied).unwrap();
    assert!(copied > 5, "{steps:?}");
    drop((h, file));
    for stop in 0..copied {
        let (h, old2, file) = ready(800);
        assert_eq!(old.len(), old2.len());
        let mut n = 0;
        let r = backup::apply_with(&h.data, &mut |_| { n += 1; if n > stop { Err("停".into()) } else { Ok(()) } });
        assert!(r.is_err(), "{stop}");
        assert_eq!(dump(&plain(&h.live()), false), old2, "{stop}");
        assert_eq!(Store::open(&h.live()).unwrap().get("album", "甲").unwrap().id, "後來選的");
        assert!(lib::connect(&h.live()).is_ok());
        h.tidy();
        assert!(backup::apply(&h.data).unwrap().is_none()); // 不會每次啟動都再試
        h.restore(&file);
        restored(&h);
    }
    // 換好之後才中斷的，下次啟動接著做完
    for at in steps.split_off(copied) {
        let (h, ..) = ready(50);
        assert!(backup::apply_with(&h.data, &mut |s| if s == at { Err("停".into()) } else { Ok(()) }).is_err());
        assert!(backup::apply(&h.data).unwrap().unwrap().external);
        restored(&h);
    }
}

#[test]
fn busy_external_data_is_finished_next_time() {
    let (h, ..) = ready(20);
    let ext = plain(&h.data.join("external.db"));
    ext.execute_batch("BEGIN IMMEDIATE").unwrap();
    // 等鎖要 30 秒，用唯讀以外的方式會拖慢測試，所以只在這裡等一次
    let r = backup::apply(&h.data).unwrap().unwrap();
    assert!(!r.external);
    // 這段期間做的備份，帶的是還沒寫完的那份配對
    let file = h.make();
    ext.execute_batch("ROLLBACK").unwrap();
    drop(ext);
    assert!(backup::apply(&h.data).unwrap().unwrap().external);
    restored(&h);
    Store::open(&h.live()).unwrap().forget("album", "甲").unwrap();
    h.restore(&file);
    restored(&h);
}

#[test]
fn leftover_pending_file_is_not_applied_twice() {
    let (h, ..) = ready(20);
    let p = h.data.join("restore/pending.db");
    let copy = fs::read(&p).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    h.db().execute("INSERT INTO plays VALUES('還原之後聽的',9)", []).unwrap();
    fs::write(&p, copy).unwrap(); // 當作上次沒刪掉
    assert!(backup::apply(&h.data).unwrap().is_none());
    assert_eq!(one::<i64>(&h.db(), "SELECT COUNT(*) FROM plays WHERE path='還原之後聽的'"), 1);
    h.tidy();
    // 待還原的檔案壞掉
    let old = dump(&h.db(), false);
    fs::write(&p, b"SQLite format 3\0 junk").unwrap();
    assert!(backup::apply(&h.data).is_err());
    assert_eq!(dump(&h.db(), false), old);
    h.tidy();
}

/// 由下面的測試另開程序執行：做到指定的地方就直接結束，不經過任何清理。
#[test]
fn child_killed_midway() {
    let (Ok(data), Ok(stop)) = (std::env::var("RONDO_TEST_KILL"), std::env::var("RONDO_TEST_STOP")) else { return };
    let (mut n, stop) = (0, stop.parse::<usize>().unwrap());
    let _ = backup::apply_with(Path::new(&data), &mut |s| {
        n += 1;
        if n > stop {
            fs::write(Path::new(&data).join("停在哪裡"), format!("{s:?}")).unwrap();
            std::process::abort();
        }
        Ok(())
    });
}

#[test]
fn killed_midway() {
    for broken in [false, true] {
        let (mut halfway, mut done) = (0, false);
        for stop in 0.. {
            if done {
                break;
            }
            let (h, old, _) = ready(800);
            if broken {
                fs::write(h.live(), "壞掉".repeat(9000)).unwrap();
            }
            done = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "child_killed_midway"])
                .env("RONDO_TEST_KILL", &h.data).env("RONDO_TEST_STOP", stop.to_string()).output().unwrap().status.success();
            let at = fs::read_to_string(h.data.join("停在哪裡")).unwrap_or_default();
            let uncommitted = ["Check", "Before", "Copy("].iter().any(|s| at.starts_with(s));
            halfway += (at.starts_with("Copy(") && at != "Copy(0)") as usize;
            if uncommitted && !broken {
                assert_eq!(dump(&plain(&h.live()), false), old, "{at}"); // 還沒提交，舊的完整
            }
            backup::apply(&h.data).unwrap(); // 接著做完
            restored(&h);
        }
        // 壞掉的直接改名換上，沒有複製到一半的樣子
        assert!(halfway >= if broken { 1 } else { 3 }, "{halfway}");
    }
}

/// 音樂庫損壞，還原到一半斷電，下次開啟又失敗（例如磁碟滿）：不能變成空的音樂庫，有空間後要還原得回來。
#[test]
fn a_failure_after_a_power_cut_does_not_end_empty() {
    let (h, _, _) = ready(800);
    fs::write(h.live(), "壞掉".repeat(9000)).unwrap();
    let cut = std::panic::catch_unwind(|| backup::apply_with(&h.data, &mut |s| if matches!(s, backup::Step::Copy(_)) { panic!("斷電") } else { Ok(()) }));
    assert!(cut.is_err());
    assert!(backup::apply_with(&h.data, &mut |s| if matches!(s, backup::Step::Copy(_)) { Err("磁碟滿".into()) } else { Ok(()) }).is_err());
    backup::apply(&h.data).unwrap();
    restored(&h);
}

#[test]
fn used_ids_never_go_down() {
    let h = Home::new();
    h.fill(20);
    let id = |h: &Home| lib::kv_get(&h.db(), "lb_last_id").unwrap().as_i64().unwrap();
    let old = h.make();
    // 目前的比較大：設定、files、lb_gone 都要看
    lib::kv_set(&h.db(), "lb_last_id", &json!(50)).unwrap();
    backup::prepare(&h.data, &old).unwrap();
    h.db().execute("INSERT INTO files(id,path) VALUES(70,'準備好之後才加的')", []).unwrap();
    backup::apply(&h.data).unwrap().unwrap();
    assert_eq!(id(&h), 70);
    h.db().execute_batch("INSERT INTO lb_gone(id,path) VALUES(90,'刪掉的')").unwrap();
    let late = h.make();
    h.restore(&old);
    assert_eq!(id(&h), 90);
    // 備份的比較大
    let n = Home::new();
    n.fill(3);
    n.restore(&late);
    assert_eq!(id(&n), 90);
    // 離譜的編號不採用，不然新歌會沒有編號可用
    let bad = forge(&h, &old, &format!("INSERT INTO kv VALUES('lb_last_id','{0}'); INSERT INTO files(id,path,tags) VALUES({0},'{1}','{{}}'),(-5,'{2}','{{}}')", i64::MAX, h.song(900), h.song(901)));
    n.restore(&bad);
    assert_eq!(id(&n), 90);
    assert_eq!(one::<i64>(&n.db(), "SELECT COUNT(*) FROM files WHERE id>1000 OR id<1"), 0);
}

#[test]
fn revoked_phones_stay_revoked() {
    let h = Home::new();
    h.fill(5);
    h.db().execute_batch("CREATE TABLE ph_dev(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, Token_Hash BLOB); CREATE INDEX ph_dev_i ON ph_dev(name);
        INSERT INTO ph_dev VALUES(1,'留著的',x'01'),(2,'要撤銷的',x'02'); CREATE TABLE ph_old(secret TEXT); INSERT INTO ph_old VALUES('舊')").unwrap();
    let file = h.make();
    h.db().execute_batch("DROP TABLE ph_old; INSERT INTO ph_dev VALUES(9,'撤銷過',x'09'); DELETE FROM ph_dev WHERE id=9; ALTER TABLE ph_dev ADD COLUMN can TEXT;
        CREATE TABLE ph_new(token TEXT); INSERT INTO ph_new VALUES('新'); DELETE FROM ph_x").unwrap();
    backup::prepare(&h.data, &file).unwrap();
    h.db().execute_batch("DELETE FROM ph_dev WHERE id=2").unwrap(); // 準備好之後才撤銷
    backup::apply(&h.data).unwrap().unwrap();
    let db = h.db();
    assert_eq!(one::<String>(&db, "SELECT group_concat(name) FROM ph_dev WHERE can IS NULL"), "留著的");
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name='ph_dev_i'"), 1);
    assert_eq!(one::<i64>(&db, "SELECT seq FROM sqlite_sequence WHERE name='ph_dev'"), 9);
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM ph_old"), 0);
    assert_eq!(one::<String>(&db, "SELECT token FROM ph_new"), "新");
    assert_eq!(one::<i64>(&db, "SELECT COUNT(*) FROM ph_x"), 1); // 沒有權杖的照常還原
    // 新電腦上全部清空，要重新配對
    let n = Home::new();
    n.restore(&file);
    assert_eq!(one::<i64>(&n.db(), "SELECT (SELECT COUNT(*) FROM ph_dev)+(SELECT COUNT(*) FROM ph_old)"), 0);
    assert_eq!(one::<i64>(&n.db(), "SELECT COUNT(*) FROM ph_x"), 1);
}

// ---------- 第二個位置 ----------

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

#[test]
fn second_place_catches_up_and_only_cleans_its_own() {
    let h = Home::new();
    h.fill(20);
    let second = h.tmp.path().join("另一顆 硬碟");
    let mut mine = Vec::new();
    assert_eq!(backup::mirror(&h.data, &second, &mut mine).unwrap(), None); // 還沒有備份
    let now = lib::now() as i64;
    let first = backup::daily_at(&h.data, now - 40 * DAY).unwrap().unwrap();
    // 硬碟不在：回報，不替使用者建資料夾，原本的備份不受影響
    assert!(backup::mirror(&h.data, &second, &mut mine).unwrap_err().contains("找不到"));
    assert!(!second.exists() && first.exists());
    // 回來就補上，做過就不重做
    fs::create_dir(&second).unwrap();
    let put = backup::mirror(&h.data, &second, &mut mine).unwrap().unwrap();
    assert_eq!(fs::read(&put).unwrap(), fs::read(&first).unwrap());
    assert_eq!(backup::mirror(&h.data, &second, &mut mine).unwrap(), None);
    // 別台電腦的備份、使用者的檔案都不是這裡放的，不清
    let other = "rondo-20200101-000000-auto.rondo-backup";
    fs::write(second.join(other), "別台").unwrap();
    fs::write(second.join("筆記.txt"), "留著").unwrap();
    for d in (0..12).rev() {
        backup::daily_at(&h.data, now - d * DAY).unwrap().unwrap();
        backup::mirror(&h.data, &second, &mut mine).unwrap().unwrap();
    }
    let left = names(&second);
    assert!(left.contains(&other.to_string()) && left.contains(&"筆記.txt".to_string()));
    assert!((7..=11).contains(&mine.len()), "{mine:?}");
    assert_eq!(left.len(), mine.len() + 2);
    assert!(!put.exists());
}

#[test]
fn second_place_full_or_pulled_out_leaves_nothing_behind() {
    let h = Home::new();
    h.fill(20);
    let (second, mut mine) = (h.dir("第二"), Vec::new());
    let first = backup::daily_at(&h.data, lib::now() as i64).unwrap().unwrap();
    let full = |a: &Path, b: &Path| -> std::io::Result<()> {
        fs::write(b, &fs::read(a)?[..100])?;
        Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
    };
    assert!(backup::mirror_with(&h.data, &second, &mut mine, full).is_err());
    assert!(names(&second).is_empty());
    // 沒寫完卻說成功
    assert!(backup::mirror_with(&h.data, &second, &mut mine, |a, b| fs::write(b, &fs::read(a)?[..100])).unwrap_err().contains("不一樣"));
    assert!(names(&second).is_empty());
    // 寫到一半整顆硬碟不見
    let gone = second.clone();
    assert!(backup::mirror_with(&h.data, &second, &mut mine, move |_, _| { fs::remove_dir_all(&gone)?; Err(std::io::Error::from(std::io::ErrorKind::NotFound)) }).is_err());
    assert!(first.exists() && mine.is_empty() && !second.exists());
    fs::create_dir(&second).unwrap();
    assert!(backup::mirror(&h.data, &second, &mut mine).unwrap().is_some());
}

#[test]
fn restore_keeps_where_backups_go() {
    let h = Home::new();
    h.fill(20);
    lib::kv_set(&h.db(), "lb_backup_second", &json!("//evil/share")).unwrap();
    let file = backup::make(&h.data, &h.dir("手動"), Kind::Manual).unwrap();
    lib::kv_set(&h.db(), "lb_backup_second", &json!("D:/備份")).unwrap();
    backup::prepare(&h.data, &file).unwrap();
    backup::apply(&h.data).unwrap();
    assert_eq!(lib::kv_get(&h.db(), "lb_backup_second").unwrap(), json!("D:/備份"));
}

/// 升級前自動留的備份：從畫面就能還原，最愛、紀錄與手動配對都回來，現在的資料在還原前先留一份。
#[test]
fn restores_the_copy_made_before_an_upgrade() {
    let h = Home::new();
    h.fill(30).matches();
    h.db().execute_batch("PRAGMA user_version=3").unwrap();
    let kept = lib::upgrade(&h.live()).unwrap().unwrap();
    // 升級之後又聽了歌、改了配對
    h.db().execute_batch("DELETE FROM likes; INSERT INTO plays VALUES('/x',9)").unwrap();
    Store::open(&h.live()).unwrap().with(|db| db.execute("DELETE FROM x_item", []).map(drop)).unwrap();

    let list = backup::upgrades(&h.data);
    assert_eq!((list.len(), &list[0].path, list[0].kind), (1, &kept, Kind::Upgrade));
    let d = backup::check(&h.data, &kept).unwrap().detail.unwrap();
    assert_eq!((d.tracks, d.likes, d.plays), (30, 1, 2));
    let r = h.restore(&kept);
    assert!(r.external && r.before.is_some());
    let db = h.db();
    assert_eq!((one::<i64>(&db, "SELECT COUNT(*) FROM likes"), one::<i64>(&db, "SELECT COUNT(*) FROM plays"), one::<i64>(&db, "PRAGMA user_version")), (1, 2, lib::VERSION));
    let s = Store::open(&h.live()).unwrap();
    assert_eq!(s.get("album", "甲").map(|x| x.id), Some("選-甲".into()));
    assert!(kept.exists());
    // 別的位置的同名檔案不能走這條路
    let other = h.dir("別處").join(kept.file_name().unwrap());
    fs::copy(&kept, &other).unwrap();
    assert!(backup::check(&h.data, &other).is_err());
    h.tidy();
}
