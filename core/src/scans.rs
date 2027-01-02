//! 翻內頁：專輯資料夾裡的掃圖，一頁一頁看。只讀不寫；手機只拿得到第幾頁，看不到檔案在哪裡。
use crate::library::{self as lib, Result};
use crate::server::{internal, not_found, ok, Ctx, Reply};
use crate::{cover, cue, discs, tags};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// 畫面上一頁最寬幾點
const WIDE: u32 = 2600;

/// 這張專輯（多片套裝是整套）自己的資料夾。同一個資料夾還有別張專輯的歌時，圖是誰的說不準，不看。
/// 上一層裡沒有別張專輯的話也算：各片一個資料夾、掃圖放在外面的那種。只有一片時，上一層可能是演出者的資料夾，只看裡面叫 Scans 之類的（`false`）。
pub fn homes(db: &Connection, id: i64) -> Result<Vec<(PathBuf, bool)>> {
    let set = json!(discs::whole(db, id)?).to_string();
    let err = |e: rusqlite::Error| e.to_string();
    let songs: Vec<String> = db.prepare_cached("SELECT path FROM tracks WHERE album_id IN (SELECT value FROM json_each(?))").and_then(|mut q| q.query_map([&set], |r| r.get(0))?.collect()).map_err(err)?;
    let dirs: BTreeSet<PathBuf> = songs.iter().filter_map(|p| Some(std::path::Path::new(cue::real(p)).parent()?.to_path_buf())).collect();
    let roots: Vec<PathBuf> = lib::kv_get(db, "folders").and_then(|v| v.as_array().map(|l| l.iter().filter_map(|x| x.as_str().map(PathBuf::from)).collect())).unwrap_or_default();
    let mut q = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM tracks WHERE substr(path,1,length(?1))=?1 AND album_id NOT IN (SELECT value FROM json_each(?2)))").map_err(err)?;
    let mut alone = |d: &std::path::Path| -> Result<bool> {
        if roots.iter().any(|r| r == d || r.starts_with(d)) {
            return Ok(false);
        }
        let mut p = d.to_string_lossy().into_owned();
        if !p.ends_with(std::path::MAIN_SEPARATOR) {
            p.push(std::path::MAIN_SEPARATOR);
        }
        q.query_row([&p, &set], |r| r.get::<_, bool>(0)).map(|x| !x).map_err(err)
    };
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    for d in &dirs {
        if let Some(up) = d.parent() {
            if !out.iter().any(|o| o.0 == up) && !dirs.contains(up) && alone(up)? {
                out.push((up.into(), dirs.iter().filter(|d| d.parent() == Some(up)).count() > 1));
            }
        }
    }
    for d in dirs {
        if alone(&d)? {
            out.push((d, true));
        }
    }
    Ok(out)
}

async fn pages(app: &Ctx, id: i64) -> Result<Vec<PathBuf>> {
    let dirs = app.query(move |db| homes(db, id)).await?;
    // 硬碟在睡、網路資料夾斷了時不能一直等
    let look = tokio::task::spawn_blocking(move || cover::pages(&dirs));
    Ok(tokio::time::timeout(std::time::Duration::from_secs(20), look).await.ok().and_then(|r| r.ok()).unwrap_or_default())
}

/// 有幾頁。
pub async fn count(State(app): State<Ctx>, Path(id): Path<i64>) -> Reply {
    ok(json!({"n": pages(&app, id).await.map_err(internal)?.len()}))
}

/// 第 `n` 頁。
pub async fn page(State(app): State<Ctx>, Path((id, n)): Path<(i64, usize)>) -> Reply {
    let file = pages(&app, id).await.map_err(internal)?.into_iter().nth(n).ok_or_else(not_found)?;
    // 一頁解開可能有一兩百 MB，一次只做一頁
    let _turn = app.scans_turn.acquire().await.map_err(|e| internal(e.to_string()))?;
    let made = tokio::task::spawn_blocking(move || std::fs::read(file).ok().and_then(|d| tags::page(&d, WIDE).ok())).await.ok().flatten().ok_or_else(not_found)?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=3600")], made).into_response())
}
