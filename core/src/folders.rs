//! 依資料夾瀏覽。只看資料庫裡的路徑，不讀硬碟，磁碟沒接上也看得到。
use crate::cue;
use crate::library::{self as lib, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::path::MAIN_SEPARATOR as S;

/// 排在所有路徑後面的字。
const LAST: char = char::MAX;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 照檔案總管的順序：數字看大小，`2` 在 `10` 前面。
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else { return x.len().cmp(&y.len()).then_with(|| a.cmp(b)) };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let cut = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let ((m, p), (n, q)) = (x.split_at(cut(x)), y.split_at(cut(y)));
            let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
            match m.len().cmp(&n.len()).then_with(|| m.cmp(n)) {
                Ordering::Equal => (x, y) = (p, q),
                o => return o,
            }
        } else {
            // 分隔符號最小，資料夾裡的才會排在一起
            let key = |c: char| (c != S, c.to_lowercase().next().unwrap_or(c));
            match key(c).cmp(&key(d)) {
                Ordering::Equal => (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]),
                o => return o,
            }
        }
    }
}

/// 和畫面上一層一層往下看的順序相同：每一層先資料夾，再檔案。
fn walked(a: &str, b: &str) -> Ordering {
    let (a, b) = (cue::real(a), cue::real(b));
    let (mut x, mut y) = (a.split(S).peekable(), b.split(S).peekable());
    while let (Some(p), Some(q)) = (x.next(), y.next()) {
        let o = y.peek().is_some().cmp(&x.peek().is_some()).then_with(|| natural(p, q));
        if o != Ordering::Equal {
            return o;
        }
    }
    a.cmp(b)
}

fn inside(dir: &str) -> String {
    format!("{}{S}", dir.trim_end_matches(S))
}

/// 這個資料夾底下全部的歌，包含更裡面的。
pub fn ids(db: &Connection, dir: &str) -> Result<Vec<i64>> {
    let from = inside(dir);
    let mut q = db.prepare_cached("SELECT f.path,f.id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path>?1 AND f.path<?2").map_err(err)?;
    let mut all: Vec<(String, i64)> = q.query_map([&from, &format!("{from}{LAST}")], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    all.sort_by(|a, b| walked(&a.0, &b.0).then_with(|| a.0.cmp(&b.0)));
    Ok(all.into_iter().map(|x| x.1).collect())
}

/// 一層的內容。`roots` 是音樂資料夾；沒有給 `dir` 就列出它們。什麼都沒有時是 `None`。
pub fn view(db: &Connection, roots: &[String], dir: Option<&str>) -> Result<Option<Value>> {
    let roots: Vec<String> = roots.iter().map(|r| lib::normpath(r)).collect();
    let folder = |path: &str| -> rusqlite::Result<Value> {
        let from = inside(path);
        let to = format!("{from}{LAST}");
        let n: i64 = db.prepare_cached("SELECT COUNT(*) FROM files WHERE path>?1 AND path<?2")?.query_row([&from, &to], |r| r.get(0))?;
        let cover: Option<String> = db.prepare_cached("SELECT COALESCE(a.cover,(SELECT x.cover FROM x_art x WHERE x.key=a.key)) FROM files f JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id WHERE f.path>?1 AND f.path<?2 ORDER BY f.path LIMIT 1")?
            .query_row(params![from, to], |r| r.get(0)).optional()?.flatten();
        let name = path.trim_end_matches(S).rsplit(S).next().filter(|n| !n.is_empty()).unwrap_or(path);
        Ok(json!({"path": path, "name": name, "n": n, "cover": cover}))
    };
    let Some(dir) = dir else {
        let list = roots.iter().map(|r| folder(r).map(|mut v| { v["name"] = json!(r); v })).collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        return Ok(Some(json!({"path": null, "up": null, "name": null, "folders": list, "tracks": []})));
    };
    let dir = lib::normpath(dir);
    if !roots.iter().any(|r| *r == dir || dir.starts_with(&inside(r))) {
        return Ok(None);
    }
    let from = inside(&dir);
    let to = format!("{from}{LAST}");
    let (mut dirs, mut files): (Vec<String>, Vec<(String, i64)>) = Default::default();
    let mut next = db.prepare_cached("SELECT path,id FROM files WHERE path>?1 AND path<?2 ORDER BY path LIMIT 1").map_err(err)?;
    let mut at = from.clone();
    // 每次跳到下一個資料夾的開頭，不必看過裡面每一首
    while let Some((path, id)) = next.query_row([&at, &to], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional().map_err(err)? {
        match cue::real(&path)[from.len()..].find(S) {
            Some(n) => {
                let child = path[..from.len() + n].to_string();
                at = format!("{child}{S}{LAST}");
                dirs.push(child);
            }
            None => {
                at.clone_from(&path);
                files.push((path, id));
            }
        }
    }
    if dirs.is_empty() && files.is_empty() && !roots.contains(&dir) {
        return Ok(None);
    }
    dirs.sort_by(|a, b| natural(a, b));
    files.sort_by(|a, b| natural(&a.0, &b.0));
    let folders = dirs.iter().map(|d| folder(d)).collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
    // 多個音樂資料夾時，最上層是它們的清單
    let top = roots.contains(&dir);
    // 最上層往上是音樂資料夾的清單；只有一個時就沒有上一層
    let up = if top && roots.len() > 1 { Some(String::new()) } else { dir.rsplit_once(S).filter(|_| !top).map(|x| if roots.contains(&inside(x.0)) { inside(x.0) } else { x.0.to_string() }) };
    Ok(Some(json!({"path": dir, "up": up, "name": if top { &dir } else { &dir[dir.rfind(S).map_or(0, |i| i + S.len_utf8())..] }, "folders": folders, "tracks": files.iter().map(|f| f.1).collect::<Vec<_>>()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_size() {
        let mut v = ["10 b", "2 a", "02 a", "Ａ", "a10", "a2", "A1", "星 2", "星 10", "a"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["02 a", "2 a", "10 b", "a", "A1", "a2", "a10", "星 2", "星 10", "Ａ"]);
        let mut v = [format!("甲 2{S}1"), format!("甲{S}9"), format!("甲{S}10")];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, [format!("甲{S}9"), format!("甲{S}10"), format!("甲 2{S}1")]);
    }
}
