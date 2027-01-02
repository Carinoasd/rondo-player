//! 第一次使用的引導：選資料夾、選輸出裝置、開始掃描；第一次掃描途中就能播放。
use crate::library::Result;
use crate::server::{bad, error, internal, not_found, ok, Ctx, Reply};
use crate::update::{up_get, up_set};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Semaphore;

const SEEN: &str = "welcome";
/// 見面禮看過、收起來了。
const GIFT: &str = "gift";

/// 只放在電腦端；手機的功能在 `server::shared`。
pub fn routes() -> Router<Ctx> {
    let one = Arc::new(Semaphore::new(1));
    Router::new()
        .route("/api/welcome", get(view).post(done))
        .route("/api/gift", get(gift).post(kept))
        .route("/api/alarm", get(crate::alarm::view).post(crate::alarm::set))
        .route("/api/seasons", get(crate::season::view))
        .route("/api/likes/lost", get(lost))
        .route("/api/chain", get(crate::chain::answer))
        .route("/api/quiz", post(crate::quiz::new))
        .route("/api/quiz/play", post(crate::quiz::play))
        .route("/api/stickers", post(crate::sticker::make))
        .route("/api/folder/pick", post(move |State(app): State<Ctx>, body: Bytes| pick(app, one.clone(), body)))
}

/// 從來沒設定過資料夾（清空過的有 `folders`，不算）、沒有任何資料，也沒看完或略過引導。
pub fn first(db: &Connection) -> Result<bool> {
    let empty: bool = db.query_row("SELECT NOT (EXISTS(SELECT 1 FROM kv WHERE k='folders') OR EXISTS(SELECT 1 FROM files) OR EXISTS(SELECT 1 FROM tracks)
        OR EXISTS(SELECT 1 FROM likes) OR EXISTS(SELECT 1 FROM plays))", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    Ok(empty && up_get(db, SEEN).is_none())
}

async fn view(State(app): State<Ctx>) -> Reply {
    let first = app.query(first).await.map_err(internal)?;
    ok(json!({"first": first, "pick": app.shell.get().is_some()}))
}

async fn done(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if b["done"] != true {
        return Err(bad("done"));
    }
    app.db.write(|db| up_set(db, SEEN, &json!(true))).await.map_err(internal)?;
    ok(json!({"ok": true}))
}

/// 首頁的見面禮：第一次掃描完才有，收起來之後不再出現。還在掃描時數字會一直變，先不給。
async fn gift(State(app): State<Ctx>) -> Reply {
    if app.scanning() {
        return ok(Value::Null);
    }
    let me = app.clone();
    ok(app.query(move |db| {
        if up_get(db, GIFT).is_some() {
            return Ok(Value::Null);
        }
        let works = crate::works::list(db, &me.works(db)?.iter().collect::<Vec<_>>())?;
        crate::browse::gift(db, &works)
    }).await.map_err(internal)?)
}

async fn lost(State(app): State<Ctx>) -> Reply {
    ok(app.query(crate::browse::lost).await.map_err(internal)?)
}

async fn kept(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if b["done"] != true {
        return Err(bad("done"));
    }
    app.db.write(|db| up_set(db, GIFT, &json!(true))).await.map_err(internal)?;
    ok(json!({"ok": true}))
}

/// 選資料夾；`{backup: true}` 是選備份檔。
async fn pick(app: Ctx, one: Arc<Semaphore>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let file = b["backup"] == true;
    if app.shell.get().is_none() {
        return Err(not_found());
    }
    let turn = one.try_acquire_owned().map_err(|_| error(StatusCode::CONFLICT, "選擇的視窗已經開著"))?;
    let path = tokio::task::spawn_blocking(move || {
        // 網頁先斷線時視窗還開著，等它關了才讓下一個開
        let _turn = turn;
        app.shell.get().and_then(|s| if file { s.pick_backup() } else { s.pick_folder() })
    }).await.map_err(|e| internal(e.to_string()))?;
    ok(json!({"path": path.map(|p| p.to_string_lossy().into_owned())}))
}

/// 第一次掃描讀到第幾個檔案時，先建一次索引讓使用者能播：約 50、200、800……每次至少是上次的四倍，
/// 所以全部加起來最多是一次完整重建的 4/3（五萬首約多 4 秒）。
///
/// 停在專輯資料夾讀完的地方：不會出現只有半張的專輯，專輯與人物的編號也和一次建完相同。
/// 同一個資料夾放了太多歌、等不到讀完時才在中間停，這時只有人物的編號順序會不同。
pub(crate) fn early(paths: &[&str]) -> HashSet<usize> {
    let folders: Vec<&Path> = paths.iter().map(|p| album_folder(Path::new(p))).collect();
    let last: HashMap<&Path, usize> = folders.iter().enumerate().map(|(i, f)| (*f, i + 1)).collect();
    let (mut out, mut want, mut open) = (HashSet::new(), 50, 0);
    for (i, f) in folders.iter().enumerate() {
        let n = i + 1;
        open = open.max(last[f]);
        // 讀完時本來就會建索引
        if n < paths.len() && n >= want && (open == n || n >= want * 4) {
            out.insert(n);
            want = n * 4;
        }
    }
    out
}

/// 專輯可能分成 CD1、Disc 2 幾個資料夾。只看開頭，寧可多併也不拆開。
pub(crate) fn album_folder(file: &Path) -> &Path {
    let mut dir = file.parent().unwrap_or(file);
    while let (Some(name), Some(up)) = (dir.file_name(), dir.parent()) {
        let name = name.to_string_lossy().to_lowercase();
        if !["cd", "disc", "disk"].iter().any(|x| name.starts_with(x)) {
            break;
        }
        dir = up;
    }
    dir
}

#[cfg(test)]
mod tests {
    use super::early;

    fn at(paths: &[String]) -> Vec<usize> {
        let mut v: Vec<usize> = early(&paths.iter().map(String::as_str).collect::<Vec<_>>()).into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn stops_between_albums_and_stays_cheap() {
        let albums = |n: usize, each: usize| (0..n).map(|i| format!("/m/{}/{i}.flac", i / each)).collect::<Vec<_>>();
        assert_eq!(at(&albums(50_000, 12)), [60, 240, 960, 3840, 15360]);
        assert!(at(&albums(50, 12)).is_empty() && at(&[]).is_empty());
        // 兩片裝的專輯要兩片都讀完
        let discs: Vec<String> = (0..200).map(|i| format!("/m/{}/{}/{i}.flac", i / 40, if i % 40 < 20 { "CD1" } else { "Disc 2" })).collect();
        assert_eq!(at(&discs), [80]);
        // 全部放在同一個資料夾也不會等到最後
        assert_eq!(at(&albums(5000, 5000)), [200, 3200]);
    }
}
