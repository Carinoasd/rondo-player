//! 從 Roon 搬家：清單、最愛、播放次數與標籤，匯入 → 重開 → 備份還原 → 復原。
#![allow(dead_code)]
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::library as lib;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::path::Path;

fn base64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    d.chunks(3).flat_map(|c| {
        let n = c.iter().fold(0u32, |a, b| a << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        (0..4).map(move |i| if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' })
    }).collect()
}

fn csv(rows: &[(&str, &str, usize)]) -> String {
    let mut out = "Album Artist,Album,Disc#,Track#,Title,Track Artist(s)\n".to_string();
    for (album, title, n) in rows {
        out += &format!("花澤香菜,{album},1,1,{title},花澤香菜\n").repeat(*n);
    }
    out
}

fn dump(data: &Path) -> Vec<Vec<Value>> {
    let db = lib::connect(&data.join("library.db")).unwrap();
    ["SELECT path,at FROM likes ORDER BY path", "SELECT path,at FROM plays ORDER BY path,at", "SELECT tag,kind,key,at FROM pl_tagged ORDER BY tag,key", "SELECT name FROM pl_list WHERE gone IS NULL ORDER BY id", "SELECT name FROM pl_tag WHERE gone IS NULL ORDER BY id"]
        .into_iter().map(|q| lib::rows(&db, q, vec![]).unwrap()).collect()
}

#[tokio::test]
async fn moving_in_from_another_player() {
    let tmp = tempfile::Builder::new().prefix("音樂 庫").tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    let add = |name: &str, n: u8| wav(&root.join(name).join("01.wav"), 1.0, n, &[("title", &format!("{name}の歌")), ("artist", "花澤香菜"), ("album", name), ("track", "1")]);
    for (i, n) in ["春", "夏", "秋"].into_iter().enumerate() {
        add(n, i as u8 + 1);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    let albums = async |r: &Rig, n: usize| within(30, "掃描", async || r.json("/api/browse/albums").await.as_array().unwrap().len() == n && r.json("/api/library").await["scanning"] == false).await;
    albums(&r, 3).await;
    let tracks = async |r: &Rig| -> Vec<(String, i64, bool, i64)> {
        let mut l: Vec<_> = r.json("/api/tracks?limit=99").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().to_string(), t["plays"].as_i64().unwrap(), t["liked"] == 1 || t["liked"] == true, t["id"].as_i64().unwrap())).collect();
        l.sort();
        l
    };
    let brief = async |r: &Rig| tracks(r).await.into_iter().map(|t| (t.0, t.1, t.2)).collect::<Vec<_>>();
    let summer = tracks(&r).await.into_iter().find(|t| t.0 == "夏の歌").unwrap().3;
    assert_eq!(r.post("/api/do/like", &json!({"id": summer, "on": true}).to_string()).await.0, 200);
    let own = dump(&data);

    let preview = async |r: &Rig, text: &str| {
        let (code, v) = r.post("/api/pl/import", &json!({"files": [{"name": "Roon.csv", "data": base64(text.as_bytes())}]}).to_string()).await;
        assert_eq!(code, 200, "{v}");
        v
    };
    let commit = async |r: &Rig, v: &Value, to: &str| {
        let (code, v) = r.post(&format!("/api/pl/import/{}", v["job"]), &json!({"files": [{"plan": 0, "to": to, "name": "Roon"}]}).to_string()).await;
        assert_eq!(code, 200, "{v}");
        v
    };
    let heard = csv(&[("春", "春の歌", 80), ("夏", "夏の歌", 2), ("冬", "冬の歌", 5)]);
    // 預覽之後音樂庫更新過，不必重選
    let v = preview(&r, &heard).await;
    add("新", 9);
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    albums(&r, 4).await;
    let plays = commit(&r, &v, "plays").await;
    assert_eq!((&plays["plays"], &plays["missing"]), (&json!(2), &json!(5)));
    let liked = commit(&r, &preview(&r, &csv(&[("春", "春の歌", 1), ("夏", "夏の歌", 1)])).await, "likes").await;
    assert_eq!(liked["likes"], 1);
    let tag = commit(&r, &preview(&r, &csv(&[("秋", "秋の歌", 1)])).await, "tag").await;
    let list = commit(&r, &preview(&r, &csv(&[("秋", "秋の歌", 1)])).await, "list").await;
    let want: Vec<(String, i64, bool)> = [("夏の歌", 2, true), ("新の歌", 0, false), ("春の歌", 80, true), ("秋の歌", 0, false)].map(|(a, b, c)| (a.to_string(), b, c)).into();
    let mut want = want;
    want.sort();
    assert_eq!(brief(&r).await, want);
    // 同一份再匯入一次，次數不變
    let again = commit(&r, &preview(&r, &heard).await, "plays").await;
    assert_eq!(brief(&r).await, want);
    // 最近播放不出現；人物的次數算進去
    assert_eq!(r.json("/api/tracks?kind=recent&limit=9").await.as_array().map_or(0, Vec::len), 0);
    let who = r.json("/api/browse/people").await;
    assert_eq!(who.as_array().unwrap().iter().find(|p| p["name"] == "花澤香菜").unwrap()["plays"], 82);
    assert!(r.json("/api/backup").await["list"].as_array().unwrap().iter().any(|b| b["kind"] == "before"), "匯入前有備份");
    let (code, made) = r.post("/api/backup", &json!({"dir": tmp.path()}).to_string()).await;
    assert_eq!(code, 200, "{made}");
    r.stop().await;

    let r = Rig::new(&data, None).await.unwrap();
    assert_eq!(brief(&r).await, want, "重開");
    for x in [&plays, &again] {
        assert_eq!(r.post(&format!("/api/pl/batch/{}", x["batch"]), r#"{"undo":true}"#).await.0, 200);
    }
    assert!(brief(&r).await.iter().all(|t| t.1 == 0));
    let (code, v) = r.post("/api/backup/restore", &json!({"path": made["path"]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    let (app, task) = (r.app, r.task);
    task.await.unwrap().unwrap();
    drop(app);
    let r = Rig::new(&data, None).await.unwrap();
    within(30, "還原", async || brief(&r).await == want).await;
    for x in [&plays, &again, &liked, &tag, &list] {
        assert_eq!(r.post(&format!("/api/pl/batch/{}", x["batch"]), r#"{"undo":true}"#).await.0, 200);
    }
    assert_eq!(dump(&data), own, "復原後和匯入前一樣");
    r.stop().await;
}

/// Roon 的舊版 Excel；每一列是專輯、碟、軌、歌名、演出者、路徑。
fn xls(rows: &[[&str; 6]]) -> String {
    let head = ["Album Artist", "Album", "Disc#", "Track#", "Title", "Track Artist(s)", "Composer(s)", "External Id", "Source", "Is Dup?", "Is Hidden?", "Tags", "Path"];
    let rows = std::iter::once(head).chain(rows.iter().map(|[album, disc, no, title, artist, path]| ["花澤香菜", album, disc, no, title, artist, "", "", "Local", "no", "no", "", path]))
        .map(|r| format!("<Row>{}</Row>", r.map(|c| format!("<Cell><Data ss:Type=\"String\">{c}</Data></Cell>")).concat())).collect::<String>();
    format!("<?xml version=\"1.0\"?><Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\" xmlns:ss=\"urn:schemas-microsoft-com:office:spreadsheet\"><Worksheet><Table>{rows}</Table></Worksheet></Workbook>")
}

/// 同一份 Roon 清單匯出成 Soundiiz 的 CSV 與 Excel，兩個檔案一起選：是同一份，次數不能算兩次。
#[tokio::test]
async fn both_exports_of_one_list_count_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    for (i, n) in ["春", "夏"].into_iter().enumerate() {
        wav(&root.join(n).join("01.wav"), 1.0, i as u8 + 1, &[("title", &format!("{n}の歌")), ("artist", "花澤香菜"), ("album", n), ("track", "1")]);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    within(30, "掃描", async || r.json("/api/tracks?limit=9").await.as_array().unwrap().len() == 2 && r.json("/api/library").await["scanning"] == false).await;

    let songs = ["春", "夏", "春", "春", "冬"];
    let csv = songs.iter().fold("title;artist;album;isrc\r\n".to_string(), |s, n| s + &format!("{n}の歌;花澤香菜;{n};\r\n"));
    // Excel 另外排過；演出者寫得比較多
    let mut sorted = songs;
    sorted.sort_unstable();
    let more = sorted.map(|n| (n, format!("{n}の歌"), format!("D:\\SONGS\\{n}\\01.wav")));
    let xls = xls(&more.each_ref().map(|(n, title, path)| [n, "1", "1", title, "花澤香菜 / 別人", path]));
    let (code, v) = r.post("/api/pl/import", &json!({"files": [{"name": "最愛.csv", "data": base64(csv.as_bytes())}, {"name": "最愛.xls", "data": base64(xls.as_bytes())}]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    let all: Vec<Value> = v["files"].as_array().unwrap().iter().map(|f| json!({"plan": f["plan"], "to": "plays"})).collect();
    let (code, done) = r.post(&format!("/api/pl/import/{}", v["job"]), &json!({"files": all}).to_string()).await;
    assert_eq!(code, 200, "{done}");
    let mut plays: Vec<(String, i64)> = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["plays"].as_i64().unwrap())).collect();
    plays.sort();
    assert_eq!(plays, [("夏の歌".to_string(), 1), ("春の歌".into(), 3)]);
    assert_eq!((all.len(), &done["missing"]), (1, &json!(1)));
    r.stop().await;
}

/// 音樂庫、匯入與清單：`add` 放一首歌（專輯、碟、軌、歌名、演出者），`bring` 匯入一個檔案，`show` 是清單裡每一列現在的歌名，找不到的加「?」。
struct Move(tempfile::TempDir, Rig);

impl Move {
    async fn new() -> Option<Self> {
        let tmp = tempfile::tempdir().unwrap();
        let r = Rig::new(&tmp.path().join("資料"), None).await?;
        std::fs::create_dir(tmp.path().join("音樂")).unwrap();
        assert_eq!(r.post("/api/folders", &json!({"folders": [tmp.path().join("音樂")]}).to_string()).await.0, 200);
        until("第一次掃描", async || !r.app.scanning()).await;
        Some(Self(tmp, r))
    }

    fn add(&self, file: &str, (album, disc, no, title, artist): (&str, &str, &str, &str, &str)) -> String {
        let p = common::at(&self.0.path().join("音樂"), file);
        let seed = file.bytes().fold(7, |a: u8, b| a.wrapping_mul(31).wrapping_add(b));
        wav(&p, 1.0, seed, &[("title", title), ("artist", artist), ("album", album), ("track", no), ("disc", disc)]);
        p.to_str().unwrap().into()
    }

    /// 重新掃描，等到有 `n` 首。
    async fn scan(&self, n: usize) {
        until("上一次掃描", async || !self.1.app.scanning()).await;
        assert_eq!(self.1.post("/api/scan", "{}").await.0, 200);
        within(30, "掃描", async || !self.1.app.scanning() && self.1.json("/api/ids?kind=all").await.as_array().unwrap().len() == n).await;
    }

    async fn bring(&self, name: &str, text: &str, how: Value) -> (Value, Value) {
        self.bring_all(&[(name, text)], how).await
    }

    /// 一起選的幾個檔案，是同一份清單。
    async fn bring_all(&self, files: &[(&str, &str)], how: Value) -> (Value, Value) {
        let files: Vec<Value> = files.iter().map(|(name, text)| json!({"name": name, "data": base64(text.as_bytes())})).collect();
        let (code, v) = self.1.post("/api/pl/import", &json!({"files": files}).to_string()).await;
        assert_eq!(code, 200, "{v}");
        let mut f = json!({"plan": 0, "name": "清單"});
        f.as_object_mut().unwrap().extend(how.as_object().unwrap().clone());
        let (code, done) = self.1.post(&format!("/api/pl/import/{}", v["job"]), &json!({"files": [f]}).to_string()).await;
        assert_eq!(code, 200, "{done}");
        (v["files"][0]["rows"].clone(), done)
    }

    /// 清單變成這樣。剛寫好的檔案，監看可能先讀到一半、過一下才讀完整，所以等一等。
    async fn shows(&self, done: &Value, want: &[&str], what: &str) {
        let at = std::time::Instant::now();
        while self.show(done).await != want && at.elapsed().as_secs() < 20 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(self.show(done).await, want, "{what}");
    }

    async fn show(&self, done: &Value) -> Vec<String> {
        let v = self.1.json(&format!("/api/pl/{}", done["lists"][0])).await;
        let mut out = Vec::new();
        for (n, id) in v["ids"].as_array().unwrap().iter().enumerate() {
            out.push(if *id == 0 { format!("?{}", v["lost"][n.to_string()]["title"].as_str().unwrap()) } else {
                let t = self.1.json(&format!("/api/rows?ids={id}")).await;
                format!("{}／{}", t[0]["title"].as_str().unwrap(), t[0]["album"].as_str().unwrap())
            });
        }
        out
    }
}

const FULL: &str = "Album Artist,Album,Disc#,Track#,Title,Track Artist(s)\n";

/// 沒勾「保留找不到的歌」，也要說有幾首找不到。
#[tokio::test]
async fn songs_left_out_are_still_counted() {
    let Some(m) = Move::new().await else { return };
    m.add("甲.wav", ("星", "1", "1", "夜", "花澤香菜"));
    m.scan(1).await;
    let text = format!("{FULL}花澤香菜,星,1,1,夜,花澤香菜\n花澤香菜,星,1,2,風,花澤香菜\n花澤香菜,星,1,3,雨,花澤香菜\n");
    for (how, n) in [(json!({"keep": false}), 1), (json!({"keep": true}), 3), (json!({"keep": false, "to": "likes"}), 0)] {
        let (_, done) = m.bring("a.csv", &text, how.clone()).await;
        assert_eq!(done["missing"], 2, "{how}");
        if n > 0 {
            assert_eq!(m.show(&done).await.len(), n);
        }
    }
    m.1.stop().await;
}

/// 預覽時選了「都不是」的，之後掃描不能又接上同一首；真正的那首加進來時才接。
#[tokio::test]
async fn a_rejected_song_does_not_come_back() {
    let Some(m) = Move::new().await else { return };
    let path = m.add("甲/01.wav", ("星", "1", "1", "夜", "花澤香菜"));
    m.scan(1).await;
    // 第二片的那一首還不在音樂庫；路徑一樣、歌名不同，是檔案換過了
    let (rows, disc) = m.bring("a.csv", &format!("{FULL}花澤香菜,星,2,1,夜,花澤香菜\n"), json!({"picks": {"0": 0}})).await;
    assert_eq!(rows[0]["options"].as_array().unwrap().len(), 1);
    let (rows, same) = m.bring("a.m3u8", &format!("#EXTM3U\n#EXTINF:1,花澤香菜 - 朝\n{path}\n"), json!({"picks": {"0": 0}})).await;
    assert_eq!(rows[0]["options"].as_array().unwrap().len(), 1);
    assert_eq!((&disc["missing"], &same["missing"]), (&json!(1), &json!(1)));
    let both = async || (m.show(&disc).await, m.show(&same).await);
    let none = (vec!["?夜".to_string()], vec!["?朝".to_string()]);
    assert_eq!(both().await, none, "剛匯入");
    m.scan(1).await;
    assert_eq!(both().await, none, "掃描過");
    // 被拒絕的那首改了名字也還是它
    std::fs::rename(&path, common::at(&m.0.path().join("音樂"), "甲/換名字.wav")).unwrap();
    m.add("別張.wav", ("月", "1", "1", "光", "別人"));
    m.scan(2).await;
    assert_eq!(both().await, none, "改名之後");
    m.add("乙/01.wav", ("星", "2", "1", "夜", "花澤香菜"));
    m.scan(3).await;
    m.shows(&disc, &["夜／星"], "真正的那首加進來").await;
    let v = m.1.json(&format!("/api/pl/{}", disc["lists"][0])).await;
    assert_eq!(m.1.json(&format!("/api/rows?ids={}", v["ids"][0])).await[0]["disc"], 2, "{v}");
    assert_eq!(m.show(&same).await, none.1);
    m.1.stop().await;
}

/// 匯入時還沒有的歌，之後加進音樂庫：和預覽用同一套比對，確定的才接。
#[tokio::test]
async fn songs_added_later_are_found_like_in_the_preview() {
    let Some(m) = Move::new().await else { return };
    m.add("別張.wav", ("月", "1", "1", "光", "別人"));
    m.scan(1).await;
    // 兩位演出者的寫法不同；演出者是羅馬字，要看路徑；沒寫演出者的只能算可能
    let text = "Album Artist,Album,Disc#,Track#,Title,Track Artist(s),Path\n花澤香菜,星,1,1,夜,花澤香菜 / 水瀬いのり,\nHanazawa Kana,Claire,1,3,眠るサカナ,Hanazawa Kana,D:\\SONGS\\花澤香菜\\claire\\03 眠るサカナ.wav\n,星,,,風,,\n";
    let (rows, done) = m.bring("a.csv", text, json!({})).await;
    assert!(rows.as_array().unwrap().iter().all(|r| r.get("id").is_none() && r.get("options").is_none()), "{rows}");
    m.add("甲/01.wav", ("星", "1", "1", "夜", "花澤香菜, 水瀬いのり"));
    m.add("花澤香菜/claire/03 眠るサカナ.wav", ("claire", "1", "3", "眠るサカナ", "花澤香菜"));
    m.add("甲/02.wav", ("星", "1", "2", "風", "花澤香菜"));
    m.scan(4).await;
    m.shows(&done, &["夜／星", "眠るサカナ／claire", "?風"], "加進來之後").await;
    // 現在匯入會是什麼結果，留著的就要是什麼結果
    let (rows, _) = m.bring("a.csv", text, json!({})).await;
    assert_eq!(rows.as_array().unwrap().iter().map(|r| r["id"].is_i64()).collect::<Vec<_>>(), [true, true, false], "{rows}");
    m.1.stop().await;
}

/// 每一卷都有同名的資料夾與歌（BD 的特典 CD、每年的現場），一卷一卷加進來：先來的那一卷不能把別卷的也接走。
#[tokio::test]
async fn volumes_added_one_by_one_keep_their_own() {
    let Some(m) = Move::new().await else { return };
    m.add("別張.wav", ("月", "1", "1", "光", "別人"));
    m.scan(1).await;
    let mut text = "Album Artist,Album,Disc#,Track#,Title,Track Artist(s),Path\n".to_string();
    let all: Vec<(String, String)> = (1..4).flat_map(|v| [(format!("Vol.{v} 特典CD"), format!("動畫/BD Vol.{v}/特典CD")), (format!("現場 201{v}"), format!("水樹奈々/201{v}/LIVE"))]).collect();
    for (album, dir) in &all {
        text += &format!("水樹奈々,{album},1,1,序曲,水樹奈々,D:\\SONGS\\{}\\01 序曲.wav\n", dir.replace('/', "\\"));
    }
    let (_, done) = m.bring("a.csv", &text, json!({})).await;
    let mut want = vec!["?序曲".to_string(); 6];
    // 先來的不一定是第一卷
    for (n, i) in [2, 3, 0, 1, 4, 5].into_iter().enumerate() {
        m.add(&format!("{}/01 序曲.wav", all[i].1), (&all[i].0, "1", "1", "序曲", "水樹奈々"));
        m.scan(n + 2).await;
        want[i] = format!("序曲／{}", all[i].0);
        m.shows(&done, &want.iter().map(String::as_str).collect::<Vec<_>>(), &format!("加進第 {} 張", n + 1)).await;
    }
    m.1.stop().await;
}

/// 整軌裡的歌寫的是同一個檔案，留著時也要各是各的，加進來之後各接各的。
#[tokio::test]
async fn songs_of_one_image_stay_apart() {
    let Some(m) = Move::new().await else { return };
    let path = common::at(&m.0.path().join("音樂"), "全/全.wav");
    let text = format!("#EXTM3U\n#EXTINF:20,花澤香菜 - 上\n#EXTVLCOPT:start-time=0.000\n#EXTVLCOPT:stop-time=20.000\n{0}\n#EXTINF:20,花澤香菜 - 下\n#EXTVLCOPT:start-time=20.000\n{0}\n", path.to_str().unwrap());
    // 別的程式不寫起點
    let bare: String = text.lines().filter(|l| !l.contains("VLCOPT")).map(|l| format!("{l}\n")).collect();
    let (_, done) = m.bring("a.m3u8", &text, json!({})).await;
    let (_, other) = m.bring("b.m3u8", &bare, json!({})).await;
    assert_eq!((m.show(&done).await, m.show(&other).await), (vec!["?上".to_string(), "?下".into()], vec!["?上".to_string(), "?下".into()]));
    wav(&path, 40.0, 3, &[]);
    std::fs::write(path.with_extension("cue"), "PERFORMER \"花澤香菜\"\nTITLE \"全\"\nFILE \"全.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"上\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"下\"\nINDEX 01 00:20:00\n").unwrap();
    m.scan(2).await;
    m.shows(&done, &["上／全", "下／全"], "寫了起點").await;
    m.shows(&other, &["上／全", "下／全"], "沒寫起點").await;
    m.1.stop().await;
}

/// 兩碟都有同名的歌、兩個檔案的順序又不同：是哪幾首知道，不選也不能漏。先後照曲序排，可以換。
#[tokio::test]
async fn same_named_songs_on_two_discs_are_all_there() {
    let Some(m) = Move::new().await else { return };
    let song = |disc: &str, no: &str, title: &str| drop(m.add(&format!("星/Disc {disc}/0{no}.wav"), ("星", disc, no, title, "花澤香菜")));
    song("1", "1", "序曲");
    song("1", "2", "夜");
    m.scan(2).await;
    let csv = format!("title;artist;album;isrc\r\n{}", ["序曲", "夜", "序曲"].map(|t| format!("{t};花澤香菜;星;\r\n")).concat());
    let excel = xls(&[["星", "1", "2", "夜", "花澤香菜", ""], ["星", "2", "1", "序曲", "花澤香菜", ""], ["星", "1", "1", "序曲", "花澤香菜", ""]]);
    let files = [("a.csv", csv.as_str()), ("a.xls", excel.as_str())];
    let discs = async |done: &Value| {
        let mut out = Vec::new();
        for id in m.1.json(&format!("/api/pl/{}", done["lists"][0])).await["ids"].as_array().unwrap() {
            out.push(if *id == 0 { 0 } else { m.1.json(&format!("/api/rows?ids={id}")).await[0]["disc"].as_i64().unwrap() });
        }
        out
    };
    let (_, half) = m.bring_all(&files, json!({})).await;
    assert_eq!(discs(&half).await, [1, 1, 0], "第二碟還沒有");
    song("2", "1", "序曲");
    m.scan(3).await;
    m.shows(&half, &["序曲／星", "夜／星", "序曲／星"], "第二碟加進來").await;
    assert_eq!(discs(&half).await, [1, 1, 2]);

    let (rows, done) = m.bring_all(&files, json!({"to": "likes"})).await;
    assert_eq!((&done["likes"], &done["missing"]), (&json!(3), &json!(0)), "{rows}");
    let both = rows[0]["options"].clone();
    assert_eq!((both.as_array().unwrap().len(), &rows[0]["guess"], &rows[2]["guess"], &rows[2]["options"]), (2, &both[0], &both[1], &both), "{rows}");
    assert_eq!((&rows[1]["id"].is_i64(), &rows[2]["id"], &rows[2]["disc"], &rows[2]["no"]), (&true, &Value::Null, &json!(2), &json!(1)));
    for (picks, want) in [(json!({}), [1, 1, 2]), (json!({"0": both[1], "2": both[0]}), [2, 1, 1])] {
        let (_, done) = m.bring_all(&files, json!({"picks": picks})).await;
        assert_eq!(discs(&done).await, want);
    }
    let (_, done) = m.bring_all(&files, json!({"picks": {"0": 0}})).await;
    m.scan(3).await;
    assert_eq!(discs(&done).await, [0, 1, 2], "說不是的，不能又接回去");
    m.1.stop().await;
}

/// 同一個檔案一次匯到好幾個地方：找不到的那幾首只說一次。
#[tokio::test]
async fn lost_songs_are_counted_once_per_file() {
    let Some(m) = Move::new().await else { return };
    m.add("甲.wav", ("星", "1", "1", "夜", "花澤香菜"));
    m.scan(1).await;
    let file = |name: &str| json!({"name": name, "data": base64(format!("{FULL}花澤香菜,星,1,1,夜,花澤香菜\n花澤香菜,星,1,2,風{name},花澤香菜\n").as_bytes())});
    let (code, v) = m.1.post("/api/pl/import", &json!({"files": [file("a.csv"), file("b.csv")]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    let to = |plan: i64, to: &str| json!({"plan": plan, "to": to, "name": "匯"});
    let (code, v) = m.1.post(&format!("/api/pl/import/{}", v["job"]), &json!({"files": [to(0, "list"), to(0, "likes"), to(0, "plays"), to(0, "tag"), to(1, "likes")]}).to_string()).await;
    assert_eq!((code, &v["missing"]), (200, &json!(2)), "{v}");
    m.1.stop().await;
}
