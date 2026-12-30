//! 播放穩不穩定：每天播了多久、中斷幾次、自己接回幾次。只有數字，沒有歌名與裝置名稱，留 90 天。
use crate::db::lock;
use crate::library as lib;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::sync::Mutex;
use std::time::Duration;

const KEY: &str = "health";
const DAYS: usize = 90;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Count {
    seconds: f64,
    broke: u32,
    back: u32,
}

#[derive(Default)]
struct Now {
    new: Count,
    /// 中斷了還沒接回；同一次中斷會有好幾個徵兆，只算一次
    open: bool,
    at: f64,
}

#[derive(Default)]
pub struct Health(Mutex<Now>);

impl Health {
    pub fn broke(&self) {
        let mut n = lock(&self.0);
        if !std::mem::replace(&mut n.open, true) {
            n.new.broke += 1;
        }
    }

    /// 使用者自己停下來或換了歌，不算自己接回。
    pub fn gave_up(&self) {
        lock(&self.0).open = false;
    }

    /// 每隔一下看一次；`moved` 是距離上次多久。
    pub fn tick(&self, playing: bool, pos: f64, moved: Duration) {
        let mut n = lock(&self.0);
        let going = playing && pos > 0.0 && pos != n.at;
        n.at = pos;
        if going {
            // 電腦睡著的時間不算在內
            n.new.seconds += moved.as_secs_f64().min(5.0);
            if std::mem::take(&mut n.open) {
                n.new.back += 1;
            }
        }
    }

    /// 還沒寫進資料庫的，拿走。
    pub fn take(&self) -> impl FnOnce(&Connection) -> lib::Result<()> + Send + 'static {
        let new = std::mem::take(&mut lock(&self.0).new);
        move |db| if new == Count::default() { Ok(()) } else { add(db, new) }
    }
}

fn day(db: &Connection, back: i64) -> lib::Result<String> {
    db.query_row("SELECT strftime('%Y-%m-%d',?,'unixepoch','localtime')", [lib::now() - back as f64 * 86400.0], |r| r.get(0)).map_err(|e| e.to_string())
}

fn read(v: &Value) -> Count {
    let n = |i: usize| v[i].as_u64().unwrap_or(0).min(u32::MAX.into()) as u32;
    Count { seconds: v[0].as_f64().unwrap_or(0.0), broke: n(1), back: n(2) }
}

fn all(db: &Connection) -> Map<String, Value> {
    lib::kv_get(db, KEY).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn add(db: &Connection, new: Count) -> lib::Result<()> {
    let (mut m, today) = (all(db), day(db, 0)?);
    let old = m.get(&today).map(read).unwrap_or_default();
    m.insert(today, json!([(old.seconds + new.seconds).round(), old.broke + new.broke, old.back + new.back]));
    let mut days: Vec<String> = m.keys().cloned().collect();
    days.sort();
    days.iter().take(days.len().saturating_sub(DAYS)).for_each(|d| drop(m.remove(d)));
    lib::kv_set(db, KEY, &Value::Object(m))
}

/// 最近 7 天與 14 天：幾天、播放幾小時、中斷幾次、自己接回幾次。
pub fn recent(db: &Connection) -> Vec<(i64, f64, u32, u32)> {
    let m = all(db);
    [7, 14].into_iter().filter_map(|n| {
        let from = day(db, n - 1).ok()?;
        let c = m.iter().filter(|(d, _)| **d >= from).map(|(_, v)| read(v)).fold(Count::default(), |a, b| Count { seconds: a.seconds + b.seconds, broke: a.broke + b.broke, back: a.back + b.back });
        Some((n, c.seconds / 3600.0, c.broke, c.back))
    }).collect()
}

/// 問題報告用。
pub fn lines(db: &Connection) -> Vec<String> {
    recent(db).into_iter().map(|(n, hours, broke, back)| format!("最近 {n} 天：播放 {hours:.1} 小時，中斷 {broke} 次，自己接回 {back} 次")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_each_interruption_once() {
        let tmp = tempfile::tempdir().unwrap();
        let db = lib::open(&tmp.path().join("library.db")).unwrap();
        let (h, s) = (Health::default(), Duration::from_secs(1));
        let mut pos = 0.0;
        for i in 0..5 {
            for _ in 0..720 {
                pos += 1.0;
                h.tick(true, pos, s);
            }
            h.broke();
            h.tick(true, pos, s); // 停在原地
            h.broke();
            if i == 4 {
                h.gave_up();
            }
            h.take()(&db).unwrap();
        }
        pos += 1.0;
        h.tick(true, pos, s);
        h.take()(&db).unwrap();
        assert_eq!(lines(&db)[1], "最近 14 天：播放 1.0 小時，中斷 5 次，自己接回 4 次");
    }

    #[test]
    fn forgets_after_ninety_days() {
        let tmp = tempfile::tempdir().unwrap();
        let db = lib::open(&tmp.path().join("library.db")).unwrap();
        let old: Map<String, Value> = (0..200).map(|i| (format!("2020-{:02}-{:02}", i / 28 + 1, i % 28 + 1), json!([1, 1, 1]))).collect();
        lib::kv_set(&db, KEY, &Value::Object(old)).unwrap();
        add(&db, Count { seconds: 1.0, ..Default::default() }).unwrap();
        assert_eq!(all(&db).len(), DAYS);
        lib::kv_set(&db, KEY, &json!("壞的")).unwrap();
        assert!(add(&db, Count::default()).is_ok() && lines(&db).len() == 2);
    }
}
