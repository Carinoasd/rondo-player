//! SACD 的 ISO：讀目錄、讀聲音，換成 mpv 讀得懂的樣子。只讀不寫，不解密，也不把內容解開存到硬碟。
//!
//! 只用雙聲道區。整個雙聲道區當成一個很長的檔案，每一首是其中一段，路徑是「ISO 的路徑|曲號」，和整軌加 CUE 完全相同（見 `cue.rs`），
//! 所以最愛、播放清單、無縫接歌、波形、音量平衡、手機、網路播放機都沿用同一套。細節在 `docs/SACD-ISO.md`。
pub mod dsf;
pub mod dst;
pub mod frames;
pub mod pcm;
pub mod serve;
pub mod toc;

use serde_json::{json, Map, Value};
use std::path::Path;

pub use toc::Stop;

pub const RATE: i64 = 2_822_400;
/// 分析與轉檔時給 mpv 的：不預讀。它把這裡的位址當成網路，不說的話會多解一大段用不到的。
pub const NO_CACHE: &str = "--cache=no";

pub fn is_iso(name: &str) -> bool {
    crate::tags::ext(name) == "iso"
}

/// 給 mpv 的路徑；不是 ISO 的是 None。
pub fn url(path: &str) -> Option<String> {
    is_iso(path).then(|| serve::url(path)).flatten()
}

/// 這張光碟的每一首：曲號與 tag，寫法和 `tags::read` 相同。`cue` 是起訖。
pub fn songs(path: &Path) -> toc::Result<Vec<(i64, Value)>> {
    let d = serve::disc(path)?;
    let t = &d.toc;
    let some = |m: &mut Map<String, Value>, k: &str, v: &str| if !v.is_empty() { m.insert(k.into(), json!(v)); };
    Ok(t.tracks.iter().enumerate().map(|(i, x)| {
        let (a, b) = d.cut(i);
        let mut m = Map::from_iter([("ok", json!(true)), ("dur", json!(crate::text::round2((b - a) as f64 / toc::RATE as f64))), ("rate", json!(RATE)), ("bits", json!(1)), ("cue", json!([a, b])),
            ("year", json!(t.year)), ("track", json!(i + 1)), ("disc", json!(t.disc))].map(|(k, v)| (k.to_string(), v)));
        for (k, v) in [("artist", if x.artist.is_empty() { &t.artist } else { &x.artist }), ("albumartist", &t.artist), ("composer", &x.composer), ("lyricist", &x.writer), ("arranger", &x.arranger)] {
            if !v.is_empty() {
                m.insert(k.into(), json!([v]));
            }
        }
        m.insert("title".into(), json!(if x.title.is_empty() { format!("Track {:02}", i + 1) } else { x.title.clone() }));
        some(&mut m, "album", &t.album);
        some(&mut m, "genre", if x.genre.is_empty() { &t.genre } else { &x.genre });
        some(&mut m, "label", &t.label);
        some(&mut m, "catalog", &t.catalog);
        some(&mut m, "isrc", &x.isrc);
        (i as i64 + 1, Value::Object(m))
    }).collect())
}
