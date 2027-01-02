//! CD 盒的貼紙：一張專輯一個代號，印成 QR code，手機一掃就開那張。
//!
//! 代號存在 `lb_edit` 的 `sticker`，和自己更正的內容放在一起：專輯改名、搬家、還原備份之後都跟著走，舊貼紙還找得到。
//! 它不算更正，不列在「更正過的項目」。
use crate::library::{self as lib, Result};
use crate::server::{bad, internal, not_found, ok, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::{Path, State};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub const FIELD: &str = "sticker";
/// 一次最多印幾張。
const MOST: usize = 200;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 這張專輯的代號，沒有就給一個。
fn code(db: &Connection, key: &str) -> Result<String> {
    let old: Option<String> = db.prepare_cached("SELECT value->>'$' FROM lb_edit WHERE kind='album' AND key=? AND field=? AND json_valid(value)").map_err(err)?
        .query_row([key, FIELD], |r| r.get(0)).optional().map_err(err)?.flatten();
    if let Some(c) = old {
        return Ok(c);
    }
    let c = crate::remote::new_code()?;
    crate::edit::put(db, "album", key, FIELD, Some(&json!(c)))?;
    Ok(c)
}

/// 這幾張專輯的代號，順序照給的；不在的略過，多片套裝裡的每一片都是整套那一張。
pub fn codes(db: &mut Connection, ids: &[i64]) -> Result<Vec<Value>> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let mut out: Vec<Value> = Vec::new();
    for id in ids {
        let found: Option<(i64, String)> = tx.prepare_cached("SELECT a.id,a.key FROM albums a WHERE a.n>0 AND a.id=COALESCE((SELECT main FROM lb_disc WHERE album_id=?1),?1)").map_err(err)?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?;
        let Some((id, key)) = found else { continue };
        if out.iter().any(|x| x["id"] == id) {
            continue;
        }
        let Some(a) = lib::head(&tx, &[id])? else { continue };
        out.push(json!({"id": id, "title": a["title"], "artist": a["artist"], "code": code(&tx, &key)?}));
    }
    tx.commit().map_err(err)?;
    Ok(out)
}

/// 代號是哪一張；專輯現在不在音樂庫時沒有。
pub fn find(db: &Connection, code: &str) -> Result<Option<i64>> {
    db.prepare_cached("SELECT a.id FROM lb_edit e JOIN albums a ON a.key=e.key AND a.n>0 WHERE e.kind='album' AND e.field=? AND e.value=? ORDER BY e.at LIMIT 1").map_err(err)?
        .query_row([FIELD, &json!(code).to_string()], |r| r.get(0)).optional().map_err(err)
}

/// 要印的貼紙：每一張的代號與 QR code。`base` 是手機連過來的位址，要是現在真的能連的其中一個。
pub async fn make(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let ids: Vec<i64> = b["ids"].as_array().and_then(|l| l.iter().map(Value::as_i64).collect()).filter(|l: &Vec<i64>| l.len() <= MOST).ok_or_else(|| bad("ids"))?;
    let bases = app.remote.bases();
    let base = b["base"].as_str().and_then(|u| bases.iter().find(|x| x["url"] == u)).or(bases.first()).and_then(|x| x["url"].as_str()).map(String::from);
    let mut list = crate::upkeep::away(&app, move |app| codes(&mut lib::connect(&app.db_path)?, &ids)).await.map_err(internal)?;
    if let Some(base) = &base {
        for x in &mut list {
            x["qr"] = crate::remote::qr(&format!("{base}/#/cd/{}", x["code"].as_str().unwrap_or_default()));
        }
    }
    ok(json!({"bases": bases, "base": base, "list": list}))
}

/// 手機掃了貼紙。
pub async fn open(State(app): State<Ctx>, Path(code): Path<String>) -> Reply {
    let code = code.to_uppercase();
    match app.query(move |db| find(db, &code)).await.map_err(internal)? {
        Some(id) => ok(json!({"id": id})),
        None => Err(not_found()),
    }
}
