//! 把使用者自己的資料匯出成公開格式：一個 `rondo.json`、每份清單一個 M3U8、`covers/` 裡是自己換的封面。
//!
//! 只讀資料庫裡列得出來的那幾張表；設定、手機權杖（`kv`）與外部網站抓來的資料都不碰。
//!
//! # 登記新的內容（播放清單、標籤等）
//! 在自己的模組寫一個 `fn(&Connection) -> Result<Exported>`，再到 `PARTS` 加一行，其他都不用改：
//! ```
//! use rondo_core::export::{Exported, List, Part};
//! use rusqlite::Connection;
//! use serde_json::{json, Value};
//!
//! fn read(_db: &Connection) -> Result<Exported, String> {
//!     let songs = vec![("/音樂/a.flac".to_string(), json!({"added": "2026-12-23T00:00:00Z"})), ("/音樂/b.flac".to_string(), Value::Null)];
//!     Ok(Exported::Lists(vec![List { name: "夜の歌".into(), songs, info: json!({"note": "睡前聽"}) }]))
//! }
//! const PLAYLISTS: Part = Part { name: "playlists", read };
//! ```
//! - `name` 是 `rondo.json` 頂層的欄位名稱，用英文小寫，不能和別的重複，也不能是 `format`、`version`、`exported`、`plays`、`edits`、`editions`。
//! - `Lists`：有歌的清單，會寫進 JSON，並且各存一個 M3U8。歌只要給路徑（順序照給的，可以重複，不在音樂庫裡的也可以），
//!   歌名等欄位由這裡補上；第二個值是這首歌在清單裡的其他資料（`title` 等同名的，只在音樂庫裡查不到時採用），沒有就給 `Value::Null`。`info` 是清單本身的其他資料。
//! - `Json`：沒有歌的內容，例如智慧清單的規則、專輯與人物的標籤，原樣寫進 JSON。
//! - 連線是唯讀的，已經在讀取交易裡，不要自己 `BEGIN`。時間用 `iso` 這個 SQL 片段轉換。
//! - 不要放編號（換一台電腦就對不上）、權杖或外部網站的資料。回傳錯誤時整個匯出取消，不留檔案。
use crate::index::{self, Head};
use crate::library::{self as lib, Result};
use crate::names::Credit;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Part {
    pub name: &'static str,
    pub read: fn(&Connection) -> Result<Exported>,
}

pub enum Exported {
    Lists(Vec<List>),
    Json(Value),
}

pub struct List {
    pub name: String,
    /// 路徑，與這首歌在清單裡的其他資料（物件或 null）
    pub songs: Vec<(String, Value)>,
    pub info: Value,
}

/// 要匯出的清單類內容。新的加在最後面。
pub const PARTS: &[Part] = &[
    Part { name: "favorites", read: favorites },
    Part { name: "playlists", read: crate::playlist::export_lists },
    Part { name: "smart_playlists", read: crate::playlist::export_smart },
    Part { name: "tags", read: crate::playlist::export_tags },
    Part { name: "ratings", read: ratings },
    Part { name: "lyrics_offsets", read: crate::ext::local::export_shifts },
    Part { name: "imported_plays", read: crate::brought::export },
    Part { name: "recent_edits", read: crate::undo::export },
    Part { name: "box_sets", read: crate::discs::export },
    Part { name: "radio_mutes", read: crate::mute::export },
];

/// 把存成 UTC 秒數的欄位換成 ISO 8601 的 SQL 片段；超出範圍的是 NULL。
pub fn iso(column: &str) -> String {
    format!("strftime('%Y-%m-%dT%H:%M:%SZ',{column},'unixepoch')")
}

fn favorites(db: &Connection) -> Result<Exported> {
    let mut q = db.prepare(&format!("SELECT path,{} FROM likes WHERE path>=char(3) ORDER BY at DESC,path", iso("at"))).map_err(err)?;
    let songs = q.query_map([], |r| Ok((r.get(0)?, json!({"at": r.get::<_, Option<String>>(1)?})))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    Ok(Exported::Lists(vec![List { name: "最愛".into(), songs, info: Value::Null }]))
}

/// 多播、少播。
fn ratings(db: &Connection) -> Result<Exported> {
    // 還沒用新版開過的資料庫沒有這張表
    if !db.table_exists(None, "taste").map_err(err)? {
        return Ok(Exported::Json(json!([])));
    }
    let mut q = db.prepare(&format!("SELECT path,v,{} FROM taste WHERE path>=char(3) AND v<>0 ORDER BY at,path", iso("at"))).map_err(err)?;
    let all = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<rusqlite::Result<Vec<(String, i64, Option<String>)>>>().map_err(err)?;
    all.into_iter().map(|(path, v, at)| {
        let mut s = song(db, &path)?;
        (s["value"], s["at"]) = (json!(if v > 0 { "more" } else { "less" }), json!(at));
        Ok(s)
    }).collect::<Result<Vec<_>>>().map(|v| Exported::Json(json!(v)))
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 匯出到 `dir`（已存在的完整路徑）底下的新資料夾，回傳那個資料夾。程式可以照常使用。
pub fn export(data: &Path, dir: &Path) -> Result<PathBuf> {
    export_with(data, dir, PARTS)
}

/// 同上，自己指定清單類的內容；測試用。
pub fn export_with(data: &Path, dir: &Path, parts: &[Part]) -> Result<PathBuf> {
    // 不替使用者建資料夾：隨身碟沒插時，會在別的地方建出一個同名的
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("找不到匯出資料夾".into());
    }
    let run = || {
        let db = Connection::open_with_flags(data.join("library.db"), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(err)?;
        db.busy_timeout(Duration::from_secs(30)).map_err(err)?;
        // 調過的歌詞時間在另一個檔案，一樣只讀；打不開時只少這一項
        if let Some(p) = Some(crate::ext::store::path_for(&data.join("library.db"))).filter(|p| p.is_file()).and_then(|p| p.to_str().map(str::to_string)) {
            if db.execute("ATTACH ? AS ext", [p]).is_ok() && db.prepare("SELECT kind,key,data FROM ext.x_item").is_err() {
                let _ = db.execute_batch("DETACH ext");
            }
        }
        // 全程同一個讀取交易：看到的是同一刻的內容，也不擋別人寫入
        let tx = db.unchecked_transaction().map_err(err)?;
        let (tmp, to) = place(&tx, dir)?;
        write(&tx, &tmp.0, parts)?;
        settle(&tmp.0, &to)?;
        Ok(to)
    };
    run().map_err(|e: String| format!("匯出失敗：{e}"))
}

// ---------- 檔案 ----------

/// 寫到一半的資料夾，是自己剛建立的；改名之前不論怎麼離開都會清掉。
struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 建好暫存資料夾，並決定正式的名稱；同名的已經存在就往後一秒。
fn place(db: &Connection, dir: &Path) -> Result<(Tmp, PathBuf)> {
    let mut now = lib::now() as i64;
    loop {
        let name: String = db.query_row("SELECT strftime('Rondo-%Y%m%d-%H%M%S',?,'unixepoch')", [now], |r| r.get(0)).map_err(err)?;
        let (tmp, to) = (dir.join(format!("{name}.tmp")), dir.join(name));
        if fs::symlink_metadata(&to).is_err() {
            match fs::create_dir(&tmp) {
                Ok(()) => return Ok((Tmp(tmp), to)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(err(e)),
            }
        }
        now += 1;
    }
}

fn settle(tmp: &Path, to: &Path) -> Result<()> {
    let mut tries = 0;
    // Windows 上防毒軟體正在看剛寫好的檔案時，資料夾暫時不能改名
    while let Err(e) = fs::rename(tmp, to) {
        tries += 1;
        if tries > 20 || e.kind() != ErrorKind::PermissionDenied {
            return Err(err(e));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// 邊讀邊寫的檔案。JSON 的陣列一筆一行，`sep` 是下一筆前面要寫的。
struct Out {
    file: BufWriter<File>,
    sep: &'static str,
}

impl Out {
    fn new(path: &Path) -> Result<Self> {
        Ok(Self { file: BufWriter::new(File::create_new(path).map_err(err)?), sep: "" })
    }

    fn put(&mut self, s: &str) -> Result<()> {
        self.file.write_all(s.as_bytes()).map_err(err)
    }

    fn item(&mut self, s: &str) -> Result<()> {
        self.put(self.sep)?;
        self.sep = ",\n";
        self.put(s)
    }

    fn open(&mut self, head: &str) -> Result<()> {
        self.item(head)?;
        self.sep = "\n";
        self.put("[")
    }

    fn close(&mut self, tail: &str) -> Result<()> {
        self.sep = ",\n";
        self.put("\n]")?;
        self.put(tail)
    }

    /// 確實寫進磁碟才算完成。
    fn done(self) -> Result<()> {
        self.file.into_inner().map_err(err)?.sync_all().map_err(err)
    }
}

/// 各種系統都能用的檔名（不含副檔名），不和 `used` 裡的重複。
fn file_name(name: &str, used: &mut HashSet<String>) -> String {
    let s: String = name.trim().chars().take(60).map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let mut s = s.trim_end_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let port = stem.strip_prefix("COM").or(stem.strip_prefix("LPT")).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)));
    if s.is_empty() || port || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    // 大小寫、全形半形不同也當成重複：有的檔案系統分不出來
    let (base, mut n) = (s.clone(), 1);
    while !used.insert(crate::text::norm(&s)) {
        n += 1;
        s = format!("{base} ({n})");
    }
    s
}

/// 一首歌在 M3U8 裡的兩行。路徑本身有換行的寫不進這種格式，只留在 JSON。
fn entry(song: &Value) -> String {
    let path = song["path"].as_str().unwrap_or_default();
    let line = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if path.is_empty() || path.starts_with('#') || path.contains(line) {
        return String::new();
    }
    // 整軌裡的一首：音檔加起訖時間
    let mut cut = String::new();
    for (k, name) in [("start", "start-time"), ("end", "stop-time")] {
        if let Some(t) = song[k].as_f64() {
            cut += &format!("#EXTVLCOPT:{name}={t:.3}\n");
        }
    }
    let path = crate::cue::real(path);
    let clean = |k: &str| song[k].as_str().unwrap_or_default().replace(line, " ").trim().to_string();
    let (artist, mut title) = (clean("artist"), clean("title"));
    if title.is_empty() {
        title = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let dur = song["duration"].as_f64().map_or(-1, |d| d.round() as i64);
    format!("#EXTINF:{dur},{artist}{}{title}\n{cut}{path}\n", if artist.is_empty() { "" } else { " - " })
}

// ---------- 內容 ----------

fn write(db: &Connection, dir: &Path, parts: &[Part]) -> Result<()> {
    let mut out = Out::new(&dir.join("rondo.json"))?;
    let now: String = db.query_row(&format!("SELECT {}", iso("?")), [lib::now()], |r| r.get(0)).map_err(err)?;
    out.put("{\n")?;
    out.item(&format!("\"format\": \"rondo-export\",\n\"version\": 1,\n\"exported\": {}", json!(now)))?;
    let mut used = HashSet::new();
    for p in parts {
        let head = format!("{}: ", json!(p.name));
        match (p.read)(db).map_err(|e| format!("{}：{e}", p.name))? {
            Exported::Json(v) => out.item(&format!("{head}{v}"))?,
            Exported::Lists(all) => {
                out.open(&head)?;
                for l in all {
                    list(db, dir, &mut out, l, &mut used)?;
                }
                out.close("")?;
            }
        }
    }
    out.open("\"plays\": ")?;
    let mut q = db.prepare(&format!("SELECT path,{} FROM plays WHERE path>=char(3) ORDER BY at,rowid", iso("at"))).map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let mut s = song(db, &r.get::<_, String>(0).map_err(err)?)?;
        s["at"] = json!(r.get::<_, Option<String>>(1).map_err(err)?);
        out.item(&s.to_string())?;
    }
    out.close("")?;
    out.open("\"edits\": ")?;
    edits(db, dir, &mut out)?;
    out.close("")?;
    out.open("\"editions\": ")?;
    for e in lib::rows(db, &format!("SELECT key,grp,{} main FROM lb_edition WHERE key>=char(3) AND (grp IS NOT NULL OR main IS NOT NULL) ORDER BY grp,key", iso("main")), vec![])? {
        let mut a = album(db, e["key"].as_str().unwrap_or_default())?;
        let grp = e["grp"].as_str();
        a["choice"] = json!(match grp { None => "auto", Some("") => "separate", Some(_) => "merged" });
        a["group"] = json!(grp.filter(|g| !g.is_empty()));
        a["main_since"] = e["main"].clone();
        out.item(&a.to_string())?;
    }
    out.close("")?;
    out.put("\n}\n")?;
    out.done()
}

fn list(db: &Connection, dir: &Path, out: &mut Out, l: List, used: &mut HashSet<String>) -> Result<()> {
    let file = file_name(&l.name, used) + ".m3u8";
    let mut m3u = Out::new(&dir.join(&file))?;
    m3u.put("#EXTM3U\n")?;
    out.open(&format!("{{\"name\": {}, \"file\": {}, \"info\": {}, \"songs\": ", json!(l.name), json!(file), l.info))?;
    for (path, more) in l.songs {
        let mut s = song(db, &path)?;
        for (k, v) in more.as_object().into_iter().flatten() {
            if s.get(k).is_none_or(Value::is_null) {
                s[k] = v.clone();
            }
        }
        m3u.put(&entry(&s))?;
        out.item(&s.to_string())?;
    }
    out.close("}")?;
    m3u.done()
}

fn one(db: &Connection, sql: &str, key: &str) -> Result<Value> {
    Ok(lib::rows(db, sql, vec![key.to_string().into()])?.pop().unwrap_or_default())
}

/// 畫面上看到的內容（含更正）；不在音樂庫裡的只有路徑，其他是 null。
pub(crate) fn song(db: &Connection, path: &str) -> Result<Value> {
    let mut s = one(db, "SELECT ?1 path,t.title,t.artist,a.title album,t.no track,t.disc,NULLIF(t.dur,0) duration FROM (SELECT 1)
        LEFT JOIN files f ON f.path=?1 LEFT JOIN tracks t ON t.id=f.id LEFT JOIN albums a ON a.id=t.album_id", path)?;
    if let Some((a, b)) = crate::cue::of(db, path)? {
        (s["start"], s["end"]) = (json!(a), json!(b));
    }
    Ok(s)
}

fn album(db: &Connection, key: &str) -> Result<Value> {
    one(db, "SELECT ?1 key,a.title,a.artist,a.folder FROM (SELECT 1) LEFT JOIN albums a ON a.key=?1", key)
}

/// 每個改過的項目一筆，`changes` 是改了哪些欄位。
fn edits(db: &Connection, dir: &Path, out: &mut Out) -> Result<()> {
    let roots: Vec<String> = lib::kv_get(db, "folders").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let all = lib::rows(db, &format!("SELECT kind,key,field,value,{} at FROM lb_edit WHERE key>=char(3) ORDER BY kind,key,field", iso("at")), vec![])?;
    for group in all.chunk_by(|a, b| a["kind"] == b["kind"] && a["key"] == b["key"]) {
        let (kind, key) = (group[0]["kind"].as_str().unwrap_or_default(), group[0]["key"].as_str().unwrap_or_default());
        let mut item = match kind {
            "track" => song(db, key)?,
            "album" => album(db, key)?,
            _ => one(db, "SELECT ?1 key,(SELECT name FROM people WHERE key=?1) name", key)?,
        };
        let old = originals(db, kind, key, &roots)?;
        let mut changes = Vec::new();
        for e in group {
            let (field, raw) = (e["field"].as_str().unwrap_or_default(), e["value"].as_str().unwrap_or_default());
            let mut value = serde_json::from_str(raw).unwrap_or_else(|_| json!(raw));
            if field == "cover" {
                value = json!(cover(db, dir, value.as_str().unwrap_or_default())?);
            }
            // 「這首歌裡的這個人其實是別人」：原本的值是那個人的名字
            let before = match field.strip_prefix("who:") {
                Some(k) => spelled(db, k)?,
                None => old.get(field).cloned().unwrap_or_default(),
            };
            changes.push(json!({"field": field, "value": value, "original": before, "at": e["at"]}));
        }
        item["kind"] = json!(kind);
        item["changes"] = json!(changes);
        out.item(&item.to_string())?;
    }
    Ok(())
}

/// tag 原本的值；檔案已經不在音樂庫的查不到。
fn originals(db: &Connection, kind: &str, key: &str, roots: &[String]) -> Result<Map<String, Value>> {
    let people = |v: &[Credit]| -> Value { v.iter().map(|c| match &c.character { Some(ch) => json!({"name": c.name, "char": ch}), None => json!({"name": c.name}) }).collect() };
    let (find, cond) = match kind {
        "track" => ("SELECT id FROM files WHERE path=?", "f.id=?"),
        "album" => ("SELECT id FROM albums WHERE key=? AND n>0", "f.id IN (SELECT id FROM tracks WHERE album_id=?)"),
        _ => return Ok(Map::from_iter([("name".into(), spelled(db, key)?)])),
    };
    let Some(id) = db.prepare_cached(find).and_then(|mut q| q.query_row([key], |r| r.get(0)).optional()).map_err(err)? else { return Ok(Map::new()) };
    let raw = index::raw(db, cond, id, roots)?;
    let Some(x) = raw.first() else { return Ok(Map::new()) };
    let mut m = Map::new();
    if kind == "track" {
        for k in ["album", "year", "genre", "disc", "track"] {
            m.insert(k.into(), x.tags.get(k).cloned().unwrap_or_default());
        }
        m.insert("title".into(), json!(x.title));
        m.extend(x.credits.iter().map(|(role, c)| (role.to_string(), people(c))));
    } else {
        let h = Head::of(&raw.iter().collect::<Vec<_>>());
        let genre = raw.iter().filter_map(|x| x.tags.get("genre")).find(|g| !g.is_null()).cloned().unwrap_or_default();
        for (k, v) in [("title", json!(h.title)), ("artist", people(&h.who)), ("year", json!(h.year)), ("genre", genre), ("label", json!(h.label)), ("catalog", json!(h.catalog))] {
            m.insert(k.into(), v);
        }
    }
    Ok(m)
}

/// 這個人在 tag 裡的寫法。
fn spelled(db: &Connection, key: &str) -> Result<Value> {
    Ok(one(db, "SELECT s.name FROM lb_spell s JOIN people p ON p.id=s.person_id WHERE p.key=? GROUP BY s.name ORDER BY MAX(own) DESC,SUM(s.n) DESC,MIN(at) LIMIT 1", key)?["name"].take())
}

/// 存成 `covers/<代號>.jpg`，回傳相對的檔名；資料庫裡沒有這張圖就是 None。
fn cover(db: &Connection, dir: &Path, hash: &str) -> Result<Option<String>> {
    let named = !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit());
    let data: Option<Vec<u8>> = db.query_row("SELECT data FROM lb_cover WHERE hash=?", [hash], |r| r.get(0)).optional().map_err(err)?;
    let Some(data) = data.filter(|_| named) else { return Ok(None) };
    let name = format!("covers/{hash}.jpg");
    if !dir.join(&name).exists() {
        fs::create_dir_all(dir.join("covers")).map_err(err)?;
        let mut f = File::create_new(dir.join(&name)).map_err(err)?;
        f.write_all(&data).and_then(|()| f.sync_all()).map_err(err)?;
    }
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_work_on_every_system() {
        let mut used = HashSet::new();
        for (name, want) in [("夜の歌", "夜の歌"), ("AC/DC: <best>?", "AC_DC_ _best__"), ("con", "_con"), ("NUL.txt", "_NUL.txt"), ("COM1", "_COM1"), ("LPT¹", "_LPT¹"), ("COMPLETE", "COMPLETE"),
            ("結尾. . ", "結尾"), ("..", "_"), ("", "_ (2)"), ("a\nb", "a_b"), ("Mix", "Mix"), ("mix", "mix (2)"), ("ＭＩＸ", "ＭＩＸ (3)"), ("mix (2)", "mix (2) (2)")] {
            assert_eq!(file_name(name, &mut used), want, "{name:?}");
        }
        let long = file_name(&"🎵".repeat(300), &mut used);
        assert!(long.len() + ".m3u8".len() < 255 && !long.is_empty());
    }

    #[test]
    fn part_names_are_unique() {
        let mut seen = HashSet::from(["format", "version", "exported", "plays", "edits", "editions"]);
        assert!(PARTS.iter().all(|p| seen.insert(p.name)));
    }
}
