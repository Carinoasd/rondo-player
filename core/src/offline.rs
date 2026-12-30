//! 手機離線時要用的：下載過的歌的曲名、專輯、人物、讀音、歌詞與波形。只給電腦現在就有的，不會因此去問外部網站。
use crate::library as lib;
use crate::remote::{self, Paired};
use crate::server::{self as srv, Ctx, Reply};
use crate::wave::Got;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// 一次最多幾首；歌詞要讀音檔，手機分批來拿。
const MOST: usize = 100;

/// 手機送來 `[代號, 上次的記號]`，回傳有變的：代號 → `{stamp, track, album, read, words, wave}`。
/// 沒有 `words` 是歌詞沒變，或音檔暫時讀不到；沒有 `wave` 是還沒算，算好之後記號會變；不在音樂庫的不列。
pub(crate) async fn songs(State(app): State<Ctx>, Extension(Paired(phone)): Extension<Paired>, body: Bytes) -> Reply {
    crate::zone::may(&app, phone, &[remote::DOWNLOAD])?;
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let want: Vec<(String, String)> = b["songs"].as_array().filter(|l| l.len() <= MOST)
        .and_then(|l| l.iter().map(|x| Some((x[0].as_str()?.into(), x[1].as_str().unwrap_or_default().into()))).collect()).ok_or_else(|| srv::bad("songs"))?;
    let me = app.clone();
    let list = app.query(move |db| {
        let (mut every, mut list) = (None, Vec::new());
        for (key, was) in want {
            if let Some(id) = me.zones.find(db, &key, &mut every)? {
                list.push((id, key, was));
            }
        }
        let mut tracks: HashMap<i64, Value> = lib::tracks_by_id(db, &list.iter().map(|x| x.0).collect::<Vec<_>>())?.into_iter().map(|t| (t["id"].as_i64().unwrap_or_default(), t)).collect();
        let ids: Vec<i64> = tracks.values().filter_map(|t| t["album_id"].as_i64()).collect();
        let albums: HashMap<i64, Value> = lib::albums_by_id(db, &ids)?.into_iter().map(|a| (a["id"].as_i64().unwrap_or_default(), a)).collect();
        Ok(list.into_iter().filter_map(|(id, key, was)| {
            let track = tracks.remove(&id)?;
            let album = track["album_id"].as_i64().and_then(|a| albums.get(&a)).cloned().unwrap_or_default();
            Some((id, key, was, track, album))
        }).collect::<Vec<_>>())
    }).await.map_err(srv::internal)?;
    let own = app.clone();
    let changed = srv::ext(&app, move |x| {
        let mut out = Vec::new();
        for (id, key, was, track, album) in list {
            // 播放次數一直在變，不算
            let mut row = track.clone();
            row.as_object_mut().map(|m| m.remove("plays"));
            let wave = match own.loudness.wave(id, false)? {
                Got::Ready(b) if !b.is_empty() => STANDARD.encode(b),
                _ => String::new(),
            };
            let row = remote::hex(&Sha256::digest(format!("{row}{album}{wave}"))[..8]);
            let (first, last) = was.split_once('.').unwrap_or_default();
            let Some((mark, words)) = x.lyrics_kept(id, last)? else { continue };
            if row != first || mark != last {
                out.push((key, format!("{row}.{mark}"), track, album, words, wave));
            }
        }
        Ok(out)
    }).await.map_err(srv::internal)?;
    if changed.is_empty() {
        return srv::ok(json!({}));
    }
    let me = app.clone();
    srv::ok(app.query(move |db| {
        let who = |t: &Value| t["credits"].as_array().into_iter().flatten().flat_map(|c| [c["id"].as_i64(), c["char_id"].as_i64()]).flatten().collect::<Vec<_>>();
        let index = me.searcher(db)?;
        let read = index.readings(&changed.iter().flat_map(|c| who(&c.2)).collect(), &changed.iter().filter_map(|c| c.3["id"].as_i64()).collect(), &changed.iter().filter_map(|c| c.2["id"].as_i64()).collect());
        let get = |n: usize, id: &Value| id.as_i64().and_then(|i| read[n].get(&i)).cloned().unwrap_or_default();
        Ok(changed.into_iter().map(|(key, stamp, track, album, words, wave)| {
            let people: Map<String, Value> = who(&track).into_iter().filter_map(|i| Some((i.to_string(), json!(read[0].get(&i)?)))).collect();
            let mut v = json!({"stamp": stamp, "read": {"t": get(2, &track["id"]), "a": get(1, &album["id"]), "p": people}, "track": track, "album": album});
            if let Some(w) = words {
                v["words"] = w;
            }
            if !wave.is_empty() {
                v["wave"] = json!(wave);
            }
            (key, v)
        }).collect::<Map<_, _>>())
    }).await.map_err(srv::internal)?)
}
