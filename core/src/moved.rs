//! 音樂資料夾換了位置：換電腦、換硬碟、磁碟代號變了。
//!
//! 也可以加入新的、再移除舊的，但那樣每一首都要重新讀。這裡直接告訴索引每個檔案搬去哪裡，搬家的部分和
//! 自動更新用同一套（`sync::relocate`）。音檔完全不動。
use crate::server::{bad, error, internal, ok, Ctx, Reply};
use crate::{library as lib, sync};
use axum::{body::Bytes, extract::State, http::StatusCode, routing::post, Router};
use serde_json::{json, Value};
use std::path::Path;

pub fn routes() -> Router<Ctx> {
    Router::new().route("/api/folders/move", post(change))
}

/// `{from, to}` 只看找得到幾首；加上 `do` 才會換。
async fn change(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let text = |k: &'static str| b[k].as_str().filter(|s| !s.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(k));
    let (from, to) = (text("from")?, crate::share::typed(&text("to")?).map_err(|e| error(StatusCode::BAD_REQUEST, e))?);
    if !Path::new(&to).is_absolute() {
        return Err(bad("to"));
    }
    if !app.folders().map_err(internal)?.contains(&from) {
        return Err(bad("from"));
    }
    let (me, a) = (app.clone(), from.clone());
    let (all, here, to) = tokio::task::spawn_blocking(move || {
        std::fs::read_dir(&to).map_err(|e| crate::trouble::folder(Path::new(&to), &e))?;
        let z = lib::spelled(&to);
        me.db.read(|db| sync::look(db, &a, &z)).map(|(all, here)| (all, here, z))
    }).await.map_err(|e| internal(e.to_string()))?.map_err(|e| error(StatusCode::BAD_REQUEST, e))?;
    // 一首都對不上就是選錯了；照做的話，原本的音樂會全部變成不見了
    if all > 0 && here == 0 {
        return Err(error(StatusCode::BAD_REQUEST, "這裡找不到原本的音樂"));
    }
    if b["do"] == true {
        app.move_folder(from, to).await?;
    }
    ok(json!({"all": all, "here": here}))
}
