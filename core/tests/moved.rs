//! 音樂資料夾換位置：除了路徑，什麼都不能變。
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{backup, edit, editions, library as lib, mute, playlist as pl, tidy};
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 每張表的每一列；欄位值裡的 `from` 換成 `to`。
fn dump(db: &Connection, from: &Path, to: &Path) -> BTreeMap<String, Vec<String>> {
    let (a, z) = (from.to_str().unwrap(), to.to_str().unwrap());
    // JSON 裡的反斜線是兩個
    let esc = |s: &str| s.replace('\\', "\\\\");
    let names: Vec<(String, String)> = ["main", "ext"].iter().flat_map(|s| {
        db.prepare(&format!("SELECT name FROM {s}.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")).unwrap()
            .query_map([], |r| r.get::<_, String>(0)).unwrap().map(|n| (s.to_string(), n.unwrap())).collect::<Vec<_>>()
    }).collect();
    names.into_iter().map(|(s, t)| {
        let mut q = db.prepare(&format!("SELECT * FROM {s}.\"{t}\"")).unwrap();
        let n = q.column_count();
        let mut rows = q.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            out.push((0..n).map(|i| match r.get_ref(i).unwrap() {
                ValueRef::Text(t) => {
                    let t = std::str::from_utf8(t).unwrap();
                    t.replace(&esc(a), &esc(z)).replace(a, z).replace(&esc(a).to_lowercase(), &esc(z).to_lowercase()).replace(&a.to_lowercase(), &z.to_lowercase())
                }
                x => format!("{x:?}"),
            }).collect::<Vec<_>>().join(" ¦ "));
        }
        out.sort();
        (format!("{s}.{t}"), out)
    }).collect()
}

/// 複製整個資料夾，修改時間也要一樣。
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let (a, b) = (e.path(), to.join(e.file_name()));
        if a.is_dir() { copy(&a, &b); continue }
        fs::copy(&a, &b).unwrap();
        fs::File::options().write(true).open(&b).unwrap().set_modified(a.metadata().unwrap().modified().unwrap()).unwrap();
    }
}

struct Home { _tmp: tempfile::TempDir, data: PathBuf, old: PathBuf, new: PathBuf }

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p);
        let h = Self { data: at("資料"), old: at("Old 舊"), new: at("新 おんがく").join("Music"), _tmp: tmp };
        fs::create_dir_all(h.data.join("covers")).unwrap();
        fs::create_dir_all(h.new.parent().unwrap()).unwrap();
        for (p, title, album, sec) in [("A/01.wav", "一", "專輯 A", 1.0), ("A/02.wav", "二", "專輯 A", 1.1), ("A 初回/01.wav", "一", "專輯 A (初回限定盤)", 1.0), ("A 初回/02.wav", "二", "專輯 A (初回限定盤)", 1.1),
                                       ("B/01.wav", "三", "專輯 B", 1.2), ("B/02.wav", "四", "專輯 B", 1.3), ("B/03.wav", "五", "專輯 B", 1.4)] {
            wav(&h.old.join(p), sec, (sec * 10.0) as u8, &[("title", title), ("artist", "東山奈央"), ("album", album), ("artist_sort", "トウヤマナオ")]);
        }
        // 整軌：一個檔案兩首
        wav(&h.old.join("C/全.wav"), 40.0, 77, &[("artist", "東山奈央"), ("album", "專輯 C"), ("title_sort", "センシュウ"), ("artist_sort", "トウヤマナオ")]);
        fs::write(h.old.join("C/全.cue"), "PERFORMER \"東山奈央\"\nTITLE \"專輯 C\"\nFILE \"全.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"六\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"七\"\nINDEX 01 00:20:00\n").unwrap();
        h
    }
    fn db(&self) -> Connection { lib::connect(&self.data.join("library.db")).unwrap() }
    fn scan(&self, root: &Path, rebuild: bool) {
        sync::scan(&self.data.join("library.db"), &self.data.join("covers"), &[root.to_str().unwrap().into()], &Options { rebuild, ..Default::default() }).unwrap();
        pl::relink(&self.db()).unwrap();
    }
    fn id(&self, p: &str) -> i64 { self.db().query_row("SELECT id FROM files WHERE path=?", [common::at(&self.old, p).to_str().unwrap()], |r| r.get(0)).unwrap() }
    fn album(&self, p: &str) -> i64 { self.db().query_row("SELECT album_id FROM tracks WHERE id=?", [self.id(p)], |r| r.get(0)).unwrap() }
    /// 每一種使用者自己的資料都放一些。
    fn fill(&self) {
        let mut db = self.db();
        let (a, b) = (self.id("A/01.wav"), self.id("B/01.wav"));
        lib::like(&db, a, true).unwrap();
        db.execute("INSERT INTO plays VALUES(?,5),(?,6)", [common::at(&self.old, "A/02.wav").to_str().unwrap(), common::at(&self.old, "B/01.wav").to_str().unwrap()]).unwrap();
        for (kind, id, set) in [("track", b, json!({"title": "更正的歌名"})), ("album", self.album("B/01.wav"), json!({"title": "更正的專輯"}))] {
            let hit = edit::set(&mut db, kind, &[id], set.as_object().unwrap()).unwrap();
            sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &[self.old.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
        }
        editions::change(&mut db, "main", &[self.album("A 初回/01.wav")]).unwrap();
        // 合成一張的、忽略的
        let hit = tidy::join(&mut db, &[self.album("A/01.wav"), self.album("B/01.wav")]).unwrap();
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &[self.old.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
        assert_eq!(self.album("A/01.wav"), self.album("B/01.wav"));
        // 自己排成多片的
        let set = [self.album("A 初回/01.wav"), self.album("C/全.wav|01")];
        editions::change(&mut db, "merge", &set).unwrap();
        editions::change(&mut db, "box", &set).unwrap();
        let key: String = db.query_row("SELECT key FROM albums WHERE id=?", [self.album("A 初回/01.wav")], |r| r.get(0)).unwrap();
        tidy::skip(&db, "cover", &key, true).unwrap();
        let list = pl::create(&db, "清單", None, None).unwrap();
        pl::add(&db, list, &[pl::Add::Track(b), pl::Add::Track(a)], pl::Dup::All).unwrap();
        let tag = pl::make_tag(&db, "標籤").unwrap();
        pl::set_tag(&db, tag, "track", &[a], true).unwrap();
        pl::set_tag(&db, tag, "album", &[self.album("A/01.wav")], true).unwrap();
        // 手動配對的外部資料
        db.execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','vgmdb:1','user' FROM albums WHERE id=?", [self.album("B/01.wav")]).unwrap();
        // 0.6.0 的：整軌裡的一首、少播、調過的歌詞時間、換掉的佇列
        let c = self.id("C/全.wav|02");
        lib::like(&db, c, true).unwrap();
        lib::rate(&db, c, -1).unwrap();
        lib::rate(&db, a, 1).unwrap();
        // 電台不播的專輯與人物
        assert!(mute::set(&db, "album", self.album("B/01.wav"), true).unwrap());
        assert!(mute::set(&db, "person", db.query_row("SELECT person_id FROM credits LIMIT 1", [], |r| r.get(0)).unwrap(), true).unwrap());
        pl::add(&db, list, &[pl::Add::Track(c)], pl::Dup::All).unwrap();
        db.execute("INSERT INTO plays VALUES(?,7)", [common::at(&self.old, "C/全.wav|01").to_str().unwrap()]).unwrap();
        let hit = edit::set(&mut db, "track", &[c], json!({"title": "更正的整軌"}).as_object().unwrap()).unwrap();
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &[self.old.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
        db.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('shift','六|東山奈央|20','ok','a','user','1.5',1e18)", []).unwrap();
        db.execute("INSERT INTO pl_queue(at,name,key,n,ids,idx,pos) VALUES(1,'以前的',1,2,?,0,1.5)", [json!([c, a]).to_string()]).unwrap();
        db.execute("INSERT INTO x_art SELECT key,'0123456789abcdef0123' FROM albums WHERE id=?", [self.album("A/01.wav")]).unwrap();
        // 匯入時說不是 B/02 的歌
        let (other, not) = (pl::create(&db, "匯入的", None, None).unwrap(), vec![common::at(&self.old, "B/02.wav").to_str().unwrap().to_string()]);
        pl::add(&db, other, &[pl::Add::Ghost(pl::Ghost { title: "四".into(), artist: "東山奈央".into(), not, ..Default::default() })], pl::Dup::All).unwrap();
        pl::relink(&db).unwrap();
    }
    /// 讀音是背景補的，等它讀完再比。
    async fn read(&self) {
        until("讀音讀完", async || self.db().query_row("SELECT COUNT(*)=0 FROM files WHERE path NOT IN (SELECT path FROM yomi)", [], |r| r.get::<_, bool>(0)).unwrap()).await;
    }
    /// 裡面有檔案開著時，Windows 不讓整個資料夾改名；那時和搬到別顆磁碟一樣，複製完再刪掉。
    fn move_files(&self) {
        match fs::rename(&self.old, &self.new) {
            Err(e) if cfg!(windows) => { eprintln!("改用複製：{e}"); copy(&self.old, &self.new); fs::remove_dir_all(&self.old).unwrap(); }
            r => r.unwrap(),
        }
    }
    fn relocate(&self, to: &Path) -> Result<(), String> {
        lib::kv_set(&self.db(), "folders", &json!([self.old])).unwrap();
        sync::relocate(&self.data.join("library.db"), &[self.old.to_str().unwrap().into()], self.old.to_str().unwrap(), to.to_str().unwrap())
    }
}

/// 每次整理都會變的時間，以及隨時在存的佇列與電台（佇列另外比）。
const BUSY: [&str; 4] = ["pl_seen ¦ ", "queue ¦ ", "queue_name ¦ ", "radio ¦ "];

fn same(a: &BTreeMap<String, Vec<String>>, b: &BTreeMap<String, Vec<String>>) {
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    let rows = |x: &[String]| x.iter().filter(|r| !BUSY.iter().any(|b| r.starts_with(b))).cloned().collect::<Vec<_>>();
    for (t, list) in a {
        assert_eq!(rows(list), rows(&b[t]), "{t}");
    }
}

/// 使用者的資料裡不能還留著舊的位置。`dump` 前後都把舊的換成新的，看不出來。
fn left(db: &Connection, old: &Path) {
    let nowhere = Path::new("/絕對/不會/有");
    let old = old.to_str().unwrap().to_lowercase();
    for (t, rows) in dump(db, nowhere, nowhere) {
        if ["main.lb_edit", "main.lb_undo", "main.lb_edition", "main.lb_box", "main.lb_skip", "main.albums", "main.lb_gone", "main.lb_back", "main.pl_tagged", "main.pl_not", "main.likes", "main.taste", "main.lb_mute"].contains(&t.as_str()) {
            // 專輯只看鍵；空的那一列還留著以前的資料夾，會用到時才重做
            let bad: Vec<_> = rows.iter().map(|r| if t == "main.albums" { r.split(" ¦ ").nth(1).unwrap() } else { r }).filter(|r| {
                let r = r.to_lowercase();
                r.contains(&old) || r.contains(&old.replace('\\', "\\\\")) // JSON 裡的反斜線是兩個
            }).collect();
            assert!(bad.is_empty(), "{t}：{bad:#?}");
        }
    }
}

/// 專輯分兩次搬到別的資料夾，中間音樂資料夾換了位置：搬完之後，專輯自己的更正還是跟過去。
#[test]
fn an_album_moved_in_two_steps_keeps_its_edits() {
    let h = Home::new();
    h.scan(&h.old, false);
    let hit = edit::set(&mut h.db(), "album", &[h.album("B/01.wav")], json!({"year": 1999}).as_object().unwrap()).unwrap();
    sync::redo(&h.data.join("library.db"), &h.data.join("covers"), &[h.old.to_str().unwrap().into()], &hit, &Options::default()).unwrap();
    fs::create_dir(h.old.join("D")).unwrap();
    for p in ["01.wav", "02.wav"] {
        fs::rename(h.old.join("B").join(p), h.old.join("D").join(p)).unwrap();
    }
    h.scan(&h.old, false);
    h.move_files();
    h.relocate(&h.new).unwrap();
    fs::rename(h.new.join("B/03.wav"), h.new.join("D/03.wav")).unwrap();
    h.scan(&h.new, false);
    let got: (i64, Option<i64>) = h.db().query_row("SELECT n,year FROM albums WHERE n>0 AND title='專輯 B'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(got, (3, Some(1999)));
}

/// 整個程式一起，從網頁的要求開始。
#[tokio::test]
async fn nothing_but_the_path_changes() {
    let h = Home::new();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let idle = async || !r.app.scanning() && r.json("/api/library").await["scanning"] == false;
    assert_eq!(r.post("/api/folders", &json!({"folders": [h.old]}).to_string()).await.0, 200);
    until("掃描完成", async || idle().await && r.json("/api/settings").await["tracks"] == 9).await;
    h.fill();
    // 刪掉一首有最愛的：之後在新位置放回來，還是要接得上
    lib::like(&h.db(), h.id("B/03.wav"), true).unwrap();
    let (gone, kept) = (h.id("B/03.wav"), h.data.join("留著.wav"));
    fs::rename(h.old.join("B/03.wav"), &kept).unwrap();
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    until("刪掉一首", async || idle().await && r.json("/api/settings").await["tracks"] == 8).await;
    h.db().execute("INSERT INTO au_loud(path,mtime,size,lufs) SELECT path,mtime,size,-14.0 FROM files", []).unwrap();
    // 從長的開始，暫停之前不會算成聽過
    let ids = [h.id("C/全.wav|01"), h.id("A/01.wav"), h.id("B/02.wav")];
    assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
    // 暫停，才不會一邊比對一邊多出播放紀錄
    assert_eq!(r.post("/api/do/toggle", "{}").await.0, 200);
    until("暫停", async || r.app.player.state()["playing"] == false).await;
    h.read().await;
    let queue = r.app.player.queue().0;
    let was = dump(&h.db(), &h.old, &h.new);

    h.move_files();
    // Windows 不會通知根目錄自己被移走，靠每 30 秒看一次
    within(45, "離線", async || r.json("/api/library").await["away"] == json!([h.old])).await;
    let go = async |to: &Path, yes: bool| r.post("/api/folders/move", &json!({"from": h.old, "to": to, "do": yes}).to_string()).await;
    let wrong = h.data.join("covers");
    for (to, why) in [(wrong.as_path(), "這裡找不到原本的音樂"), (&h.data.join("沒有"), "找不到資料夾")] {
        let (code, v) = go(to, true).await;
        assert!(code == 400 && v["error"].as_str().unwrap().contains(why), "{v}");
    }
    assert_eq!(go(&h.new, false).await, (200, json!({"all": 8, "here": 8})));
    assert_eq!(r.json("/api/settings").await["folders"], json!([h.old])); // 只是看看
    assert_eq!(go(&h.new, true).await.0, 200);
    until("新位置掃描完", async || idle().await && r.json("/api/library").await["away"] == json!([])).await;
    assert_eq!(r.json("/api/settings").await["folders"], json!([h.new]));
    same(&was, &dump(&h.db(), &h.old, &h.new));
    left(&h.db(), &h.old);
    assert_eq!(r.app.player.queue().0, queue);
    assert!(backup::list(&h.data).iter().any(|b| b.json()["kind"] == "before"));

    fs::rename(&kept, h.new.join("B/03.wav")).unwrap();
    until("放回來的", async || r.json("/api/settings").await["tracks"] == 9).await;
    let (id, liked): (i64, bool) = h.db().query_row("SELECT id,EXISTS(SELECT 1 FROM likes l WHERE l.path=t.path) FROM tracks t WHERE path=?", [common::at(&h.new, "B/03.wav").to_str().unwrap()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((id, liked), (gone, true));
    r.stop().await;
}

/// 改完設定、還沒重新整理就關掉：下次開啟時的補查要接得完。
#[test]
fn a_power_cut_before_the_scan_is_fine() {
    let h = Home::new();
    h.scan(&h.old, true);
    h.fill();
    let db = h.db();
    lib::kv_set(&db, "folders", &json!([h.old])).unwrap();
    let was = dump(&db, &h.old, &h.new);
    h.move_files();
    h.relocate(&h.new).unwrap();
    // 補查不會整個重建
    h.scan(&h.new, false);
    let mut quick = dump(&db, &h.old, &h.new);
    // 外部資料的配對由程式接著搬（上一項測試），這裡只看有沒有排進去
    assert_eq!(quick.insert("main.lb_rekey".into(), Vec::new()).unwrap().len(), 4);
    same(&was, &quick.iter().map(|(t, l)| (t.clone(), if t.starts_with("ext.") { was[t].clone() } else { l.clone() })).collect());
    db.execute("DELETE FROM lb_rekey", []).unwrap();
    h.scan(&h.new, true);
    same(&quick, &dump(&db, &h.old, &h.new));
    let keys: Vec<String> = db.prepare("SELECT key FROM albums WHERE n>0").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    left(&db, &h.old);
    assert!(keys.len() == 3 && keys.iter().all(|k| k.starts_with(&h.new.to_str().unwrap().to_lowercase())), "{keys:?}");
}

/// 新位置已經先加進來、掃過了，也按過最愛。
#[test]
fn works_after_the_new_place_was_already_scanned() {
    let h = Home::new();
    h.scan(&h.old, true);
    h.fill();
    let (a, title) = (h.id("A/01.wav"), "SELECT title FROM tracks WHERE path LIKE '%B/01.wav' OR path LIKE '%B\\01.wav'");
    h.move_files();
    sync::scan(&h.data.join("library.db"), &h.data.join("covers"), &[h.old.to_str().unwrap().into(), h.new.to_str().unwrap().into()], &Options { rebuild: true, ..Default::default() }).unwrap();
    let db = h.db();
    let n = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(n("SELECT COUNT(*) FROM files"), 18);
    let b2: i64 = db.query_row("SELECT id FROM files WHERE path=?", [common::at(&h.new, "B/02.wav").to_str().unwrap()], |r| r.get(0)).unwrap();
    lib::like(&db, b2, true).unwrap();
    h.relocate(&h.new).unwrap();
    h.scan(&h.new, true);
    assert_eq!((n("SELECT COUNT(*) FROM files"), n("SELECT COUNT(*) FROM likes"), n("SELECT COUNT(*) FROM plays")), (9, 3, 3));
    assert_eq!(db.query_row("SELECT path FROM files WHERE id=?", [a], |r| r.get::<_, String>(0)).unwrap(), common::at(&h.new, "A/01.wav").to_str().unwrap());
    assert_eq!(db.query_row(title, [], |r| r.get::<_, String>(0)).unwrap(), "更正的歌名");
    let list: Value = pl::view(&db, 1).unwrap().unwrap();
    assert!(list["ids"].as_array().unwrap().iter().all(|i| i.as_i64() > Some(0)), "{list}");
}

#[test]
fn refuses_what_would_mix_things_up() {
    let h = Home::new();
    h.scan(&h.old, true);
    let was = dump(&h.db(), &h.old, &h.old);
    for to in [h.old.join("A"), h.old.parent().unwrap().to_path_buf()] {
        assert!(h.relocate(&to).unwrap_err().contains("新位置不能"));
    }
    assert_eq!(was["main.files"], dump(&h.db(), &h.old, &h.old)["main.files"]);
}

/// 換電腦：舊的備份 → 新的還原 → 更改位置。封面不在備份裡，要重新做出來。
#[tokio::test]
async fn a_new_computer_ends_up_the_same() {
    let h = Home::new();
    assert!(!common::has_ffmpeg() || std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "color=c=red:s=600x600", "-frames:v", "1"]).arg(h.old.join("B/cover.jpg")).status().unwrap().success());
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let settled = async |r: &Rig| !r.app.scanning() && r.json("/api/library").await["scanning"] == false;
    assert_eq!(r.post("/api/folders", &json!({"folders": [h.old]}).to_string()).await.0, 200);
    until("掃描完成", async || settled(&r).await && r.json("/api/settings").await["tracks"] == 9).await;
    h.fill();
    h.read().await;
    let out = h.data.with_file_name("隨身碟");
    fs::create_dir(&out).unwrap();
    let (code, made) = r.post("/api/backup", &json!({"dir": out}).to_string()).await;
    assert_eq!(code, 200, "{made}");
    r.stop().await;
    let was = dump(&h.db(), &h.old, &h.new);
    h.move_files();

    let new = h.data.with_file_name("新電腦");
    let r = Rig::new(&new, None).await.unwrap();
    assert_eq!(r.json("/api/welcome").await["first"], true);
    let (code, v) = r.post("/api/backup/restore", &json!({"path": made["path"]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    r.task.await.unwrap().unwrap();
    drop(r.app);

    let r = Rig::new(&new, None).await.unwrap();
    assert_eq!(r.json("/api/welcome").await["first"], false);
    // Windows 不會通知根目錄自己被移走，靠每 30 秒看一次
    within(45, "離線", async || r.json("/api/library").await["away"] == json!([h.old])).await;
    until("整理完", async || settled(&r).await).await;
    let (code, v) = r.post("/api/folders/move", &json!({"from": h.old, "to": h.new, "do": true}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    until("新位置掃描完", async || settled(&r).await && r.json("/api/library").await["away"] == json!([])).await;
    let db = lib::connect(&new.join("library.db")).unwrap();
    let now = dump(&db, &h.old, &h.new);
    for t in ["files", "tracks", "albums", "people", "likes", "plays", "lb_edit", "lb_undo", "lb_batch", "lb_edition", "lb_box", "lb_disc", "pl_list", "pl_song", "pl_not", "pl_tag", "pl_tagged", "pl_album", "taste", "lb_mute", "lb_mute_who", "pl_queue", "yomi"] {
        let t = format!("main.{t}");
        // 併進別張的專輯只剩空的一列，封面不會重做
        let rows = |x: &[String]| x.iter().filter(|r| t != "main.albums" || !r.contains(" ¦ Integer(0) ¦ ")).cloned().collect::<Vec<_>>();
        assert_eq!(rows(&was[&t]), rows(&now[&t]), "{t}");
    }
    // 可以重抓的內容不在備份裡，抓取時間會不同；配對本身要一樣
    let pair = |x: &[String]| x.iter().map(|r| r.split(" ¦ ").take(5).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
    assert_eq!(pair(&was["ext.x_item"]), pair(&now["ext.x_item"]));
    let cover: String = db.query_row("SELECT cover FROM albums WHERE cover IS NOT NULL AND cover<>''", [], |r| r.get(0)).unwrap();
    assert!(fs::read_dir(new.join("covers")).unwrap().any(|f| f.unwrap().file_name().to_str().unwrap().starts_with(&cover)), "{cover}");
    r.stop().await;
}

/// 整軌的排序欄位在音檔裡：演出者的讀音每一首都有，整張的讀音不能變成每一首的歌名；很多首時也不能擋住後面的檔案。
#[test]
fn readings_inside_an_image() {
    let h = Home::new();
    let tracks: String = (1..=30).map(|i| format!("TRACK {i:02} AUDIO\nTITLE \"整軌{i}\"\nINDEX 01 00:{i:02}:00\n")).collect();
    wav(&h.old.join("0/全.wav"), 32.0, 5, &[("artist", "東山奈央"), ("title_sort", "センシュウ"), ("artist_sort", "トウヤマナオ")]);
    fs::write(h.old.join("0/全.cue"), format!("FILE \"全.wav\" WAVE\n{tracks}")).unwrap();
    h.scan(&h.old, true);
    let n = rondo_core::romaji::fill(&h.data.join("library.db"), &|| false).unwrap();
    let read = |like: &str| h.db().prepare("SELECT data FROM yomi WHERE path LIKE ?").unwrap().query_map([like], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!((n, read("%").len()), (39, 39));
    assert!(read("%|__").iter().all(|d| d.contains("トウヤマナオ") && !d.contains("センシュウ")));
}
