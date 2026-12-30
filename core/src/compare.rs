//! 比對兩個音樂庫：Python 版與 Rust 版掃描同一批檔案後，內容應該完全相同。
//!
//! 只讀取，不更動任何一邊。編號與掃描時間可以不同，不列入比對。
use crate::library::cell;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, String>;
type Table = BTreeMap<String, Map<String, Value>>;

pub struct Section {
    pub name: &'static str,
    pub counts: (usize, usize),
    pub diffs: Vec<String>,
}

/// 接受資料庫檔，或裡面有 library.db 的資料夾。
pub fn open(path: &Path) -> Result<Connection> {
    let file: PathBuf = if path.is_dir() { path.join("library.db") } else { path.into() };
    if !file.is_file() {
        return Err(format!("找不到資料庫：{}", file.display()));
    }
    let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    db.query_row("SELECT COUNT(*) FROM files", [], |_| Ok(())).map_err(|e| format!("{} 不是 Rondo 的音樂庫：{e}", file.display()))?;
    Ok(db)
}

/// 第一欄是鍵，其餘欄位逐一比對；鍵重複的列合併成清單。
fn table(db: &Connection, sql: &str) -> Result<Table> {
    let mut q = db.prepare(sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = q.column_names().map(str::to_string).collect();
    let mut rows = q.query([]).map_err(|e| e.to_string())?;
    let mut out = Table::new();
    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
        let v = |i: usize| r.get_ref(i).map(cell).map_err(|e| e.to_string());
        let key = v(0)?.as_str().unwrap_or_default().to_string();
        let m = out.entry(key).or_default();
        for (i, n) in names.iter().enumerate().skip(1) {
            if n == "tags" {
                // 錯誤訊息的文字由各自的函式庫決定
                let t = v(i)?.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
                if let Value::Object(t) = t {
                    m.extend(t.into_iter().filter(|(k, v)| k != "err" && !v.is_null()));
                }
            } else {
                m.insert(n.clone(), v(i)?);
            }
        }
    }
    Ok(out)
}

fn credits(db: &Connection, sql: &str) -> Result<Table> {
    let mut q = db.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = q.query([]).map_err(|e| e.to_string())?;
    let mut out = Table::new();
    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
        let get = |i: usize| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default).map_err(|e| e.to_string());
        let (key, role, name, ch) = (get(0)?, get(1)?, get(2)?, get(3)?);
        let text = if ch.is_empty() { name } else { format!("{ch} (CV. {name})") };
        let list = out.entry(key).or_default().entry(role).or_insert_with(|| Value::Array(vec![]));
        if let Value::Array(v) = list {
            v.push(Value::String(text));
        }
    }
    Ok(out)
}

fn same(k: &str, a: &Value, b: &Value, n: f64) -> bool {
    match (k, a.as_f64(), b.as_f64()) {
        // 時長的末位可能差一點
        ("dur", Some(x), Some(y)) => (x - y).abs() <= 0.011 * n,
        (_, Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn diff(name: &'static str, a: &Table, b: &Table) -> Section {
    let mut diffs = Vec::new();
    for (k, x) in a {
        let Some(y) = b.get(k) else {
            diffs.push(format!("只在 A：{k}"));
            continue;
        };
        let n = x.get("n").and_then(Value::as_f64).unwrap_or(1.0).max(1.0);
        for f in x.keys().chain(y.keys().filter(|f| !x.contains_key(*f))) {
            let (p, q) = (x.get(f).unwrap_or(&Value::Null), y.get(f).unwrap_or(&Value::Null));
            if !same(f, p, q, n) {
                diffs.push(format!("{k}\n    {f}：A {p}\n    {f}：B {q}"));
            }
        }
    }
    diffs.extend(b.keys().filter(|k| !a.contains_key(*k)).map(|k| format!("只在 B：{k}")));
    Section { name, counts: (a.len(), b.len()), diffs }
}

pub fn compare(a: &Path, b: &Path) -> Result<Vec<Section>> {
    let (a, b) = (open(a)?, open(b)?);
    let plain = [
        ("檔案", "SELECT path,size,tags FROM files"),
        ("專輯", "SELECT key,title,artist,year,label,catalog,folder,n,dur,norm,cover IS NOT NULL AS cover FROM albums WHERE n>0"),
        ("曲目", "SELECT t.path,a.key album,t.title,t.artist,t.disc,t.no,t.dur,t.rate,t.bits,t.ext,t.norm FROM tracks t JOIN albums a ON a.id=t.album_id"),
        ("人物", "SELECT key,name,is_char,n,norm FROM people WHERE n>0"),
    ];
    let linked = [
        ("專輯演出者", "SELECT a.key,'artists',p.name,c.name FROM album_artists x JOIN albums a ON a.id=x.album_id
            JOIN people p ON p.id=x.person_id LEFT JOIN people c ON c.id=x.char_id ORDER BY a.key,x.pos"),
        ("credits", "SELECT t.path,x.role,p.name,c.name FROM credits x JOIN tracks t ON t.id=x.track_id
            JOIN people p ON p.id=x.person_id LEFT JOIN people c ON c.id=x.char_id ORDER BY t.path,x.pos"),
    ];
    let mut out = Vec::new();
    for (name, sql) in plain {
        out.push(diff(name, &table(&a, sql)?, &table(&b, sql)?));
    }
    for (name, sql) in linked {
        out.push(diff(name, &credits(&a, sql)?, &credits(&b, sql)?));
    }
    Ok(out)
}
