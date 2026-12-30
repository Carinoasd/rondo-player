//! 開啟檔案位置：在檔案總管裡指出音樂庫的歌或專輯。只收編號、只開啟，不改任何檔案；只有電腦上的 Rondo 視窗能用。
use crate::cue;
use crate::library::{self as lib, Result};
use crate::server::{bad, error, internal, not_found, ok, to_int, Ctx, Reply};
use crate::welcome::album_folder;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 檔案總管收得下的長度，超過時會改開「文件」。
const LONGEST: usize = 259;
/// 網路位置斷線時，問一次可能要等很久。
const WAIT: Duration = Duration::from_secs(12);

/// 只放在電腦端；手機的功能在 `server::shared`。
pub fn routes() -> Router<Ctx> {
    Router::new().route("/api/reveal", post(reveal))
}

/// 一個資料夾：代表它的歌，以及要指出的檔案或資料夾。
#[derive(Clone, Debug, PartialEq)]
struct Spot {
    track: i64,
    show: PathBuf,
}

/// 歌曲的編號與檔案。專輯照片號、曲號排；分軌的歌都在同一個檔案裡。
fn files(db: &Connection, column: &str, id: i64) -> Result<Vec<(i64, PathBuf)>> {
    let ids = if column == "album_id" { crate::discs::whole(db, id)? } else { vec![id] };
    let mut q = db.prepare(&format!("SELECT t.id,t.path FROM tracks t{} WHERE t.{column} IN (SELECT value FROM json_each(?)) ORDER BY {},t.id", lib::DISCS, lib::WITHIN)).map_err(|e| e.to_string())?;
    let rows = q.query_map([json!(ids).to_string()], |r| Ok((r.get(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
    rows.map(|r| r.map(|(id, p)| (id, PathBuf::from(cue::real(&p)))).map_err(|e| e.to_string())).collect()
}

/// 專輯分在幾個資料夾。CD1、CD2 這種在同一層的只算一處，指出第一片，旁邊就看得到其他片。
fn spots(files: &[(i64, PathBuf)]) -> Vec<Spot> {
    let mut out: Vec<(&Path, bool, Spot)> = Vec::new();
    for (track, file) in files {
        let (home, dir) = (album_folder(file), file.parent().unwrap_or(file));
        match out.iter_mut().find(|x| x.0 == home) {
            None => out.push((home, dir == home, Spot { track: *track, show: file.clone() })),
            // 第一首直接放在這一層就指出它；否則分片時改指片的資料夾
            Some((_, false, s)) if s.show.is_file() && s.show.parent() != Some(dir) => {
                let up = s.show.ancestors().find(|p| p.parent() == Some(home)).map(Path::to_path_buf);
                s.show = up.unwrap_or_else(|| s.show.clone());
            }
            Some(_) => {}
        }
    }
    out.into_iter().map(|x| x.2).collect()
}

/// 路徑太長時，改指出收得下的那一層資料夾。
fn reachable(path: &Path) -> &Path {
    path.ancestors().find(|p| p.as_os_str().to_string_lossy().encode_utf16().count() <= LONGEST).unwrap_or(path)
}

/// 為什麼打不開。
fn missing(path: &Path, roots: &[String]) -> String {
    let root = roots.iter().map(Path::new).find(|r| path.starts_with(r));
    match root.filter(|r| !r.is_dir()) {
        Some(r) => format!("找不到資料夾，磁碟或網路位置可能沒有連上：{}", r.display()),
        None => format!("檔案已經不在這裡：{}", path.display()),
    }
}

/// `{track}` 或 `{album}`。專輯分在好幾處時不開，回傳每一處讓使用者選，選了再用那一首的編號來開。
async fn reveal(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let album = b.get("album").is_some();
    let (column, key) = if album { ("album_id", "album") } else { ("id", "track") };
    let id = to_int(&b[key]).ok_or_else(|| bad(key))?;
    if app.shell.get().is_none() {
        return Err(not_found());
    }
    let list = app.query(move |db| files(db, column, id)).await.map_err(internal)?;
    let Some((_, first)) = list.first().cloned() else { return Err(not_found()) };
    let roots = app.folders().map_err(internal)?;
    let work = tokio::task::spawn_blocking(move || {
        // 有幾首不見時，用還在的那些
        let here: Vec<_> = list.into_iter().filter(|(_, p)| p.is_file()).collect();
        if here.is_empty() {
            return Err(missing(&first, &roots));
        }
        let mut spots = if album { spots(&here) } else { here.into_iter().map(|(track, show)| Spot { track, show }).collect() };
        if spots.len() > 1 {
            let folder = |s: &Spot| s.show.parent().unwrap_or(&s.show).to_string_lossy().into_owned();
            return Ok(Err(json!({"choose": spots.iter().map(|s| json!({"track": s.track, "folder": folder(s)})).collect::<Vec<_>>()})));
        }
        Ok(Ok(spots.remove(0).show))
    });
    // 檢查與開啟分開：已經說沒有回應之後，檔案總管才不會突然跳出來
    let found = match tokio::time::timeout(WAIT, work).await {
        Err(_) => return Err(error(StatusCode::GATEWAY_TIMEOUT, "磁碟或網路位置沒有回應")),
        Ok(r) => r.map_err(|e| internal(e.to_string()))?.map_err(|m| error(StatusCode::NOT_FOUND, m))?,
    };
    let show = match found {
        Ok(show) => show,
        Err(choose) => return ok(choose),
    };
    let near = reachable(&show).to_path_buf();
    let short = near != show;
    tokio::task::spawn_blocking(move || app.shell.get().map(|s| s.reveal(&near))).await.map_err(|e| internal(e.to_string()))?;
    ok(json!({"opened": true, "short": short}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discs_side_by_side_are_one_place() {
        let tmp = tempfile::tempdir().unwrap();
        let put = |p: &str| {
            let f = tmp.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "").unwrap();
            f
        };
        let list = |x: &[&str]| x.iter().enumerate().map(|(i, p)| (i as i64 + 1, put(p))).collect::<Vec<_>>();
        let at = |p: &str| tmp.path().join(p);
        let same = |x: &[&str], want: &[(i64, &str)]| assert_eq!(spots(&list(x)), want.iter().map(|(track, p)| Spot { track: *track, show: at(p) }).collect::<Vec<_>>(), "{x:?}");
        same(&["甲/1.flac", "甲/2.flac"], &[(1, "甲/1.flac")]);
        same(&["乙/CD1/1.flac", "乙/CD1/2.flac", "乙/CD2/1.flac", "乙/CD3/1.flac"], &[(1, "乙/CD1")]);
        // 只有一片在資料夾裡時，直接指出歌
        same(&["丙/Disc 2/1.flac", "丙/Disc 2/2.flac"], &[(1, "丙/Disc 2/1.flac")]);
        same(&["丁/1.flac", "丁/CD2/1.flac"], &[(1, "丁/1.flac")]);
        same(&["戊/1.flac", "別處/戊/2.flac"], &[(1, "戊/1.flac"), (2, "別處/戊/2.flac")]);
    }

    #[test]
    fn long_paths_stop_at_a_folder_that_fits() {
        let short = Path::new("/音樂/a.flac");
        assert_eq!(reachable(short), short);
        let dir = Path::new("/音樂").join("長".repeat(100));
        let deep = dir.join("名".repeat(100)).join("曲".repeat(100));
        assert_eq!(reachable(&deep), deep.parent().unwrap());
        // 以 UTF-16 計算，罕用字算兩個
        assert_eq!(reachable(&dir.join("𠮷".repeat(80))), dir);
    }
}
