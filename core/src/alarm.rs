//! 早上自動放歌：到了時間，用設定的音量放每日推薦或一份播放清單，放一段時間就停。
//!
//! 電腦要開著、沒有睡著，Rondo 也要在執行；晚了十分鐘以上就跳過那一天。正在播的不打斷。音量最多到 `LOUDEST`。
use crate::db::lock;
use crate::library::{self as lib, Result};
use crate::player::Sleep;
use crate::server::{bad, error, ids_of, internal, ok, App, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const KEY: &str = "alarm";
/// 晚了幾分鐘還算
const LATE: i64 = 10;
pub const LOUDEST: f64 = 60.0;

#[derive(Clone, Debug, PartialEq)]
struct Set {
    on: bool,
    /// 一天的第幾分鐘
    at: i64,
    /// 星期日開始的七天
    days: [bool; 7],
    /// 播放清單；沒有就是每日推薦
    list: Option<i64>,
    volume: f64,
    minutes: i64,
    /// 上次是哪一天響的（或跳過的）；同一天不再響
    last: String,
}

impl Set {
    fn load(v: &Value) -> Self {
        let days = v["days"].as_array().filter(|d| d.len() == 7);
        Self {
            on: v["on"] == true,
            at: v["at"].as_i64().filter(|m| (0..1440).contains(m)).unwrap_or(450),
            days: std::array::from_fn(|i| days.is_none_or(|d| d[i] == true)),
            list: v["list"].as_i64(),
            volume: v["volume"].as_f64().filter(|n| n.is_finite()).unwrap_or(25.0).clamp(1.0, LOUDEST),
            minutes: v["minutes"].as_i64().unwrap_or(60).clamp(5, 480),
            last: v["last"].as_str().unwrap_or_default().into(),
        }
    }

    fn json(&self) -> Value {
        json!({"on": self.on, "at": self.at, "days": self.days, "list": self.list, "volume": self.volume, "minutes": self.minutes, "last": self.last})
    }

    /// 現在該不該響。
    fn due(&self, now: &Now) -> bool {
        self.on && self.days[now.day] && self.last != now.date && (0..LATE).contains(&(now.at - self.at))
    }
}

/// 這台電腦的日期、星期幾、第幾分鐘。
struct Now {
    date: String,
    day: usize,
    at: i64,
}

fn now(db: &Connection) -> Result<Now> {
    db.query_row("SELECT strftime('%Y-%m-%d',?1,'unixepoch','localtime'),CAST(strftime('%w',?1,'unixepoch','localtime') AS INT),strftime('%H',?1,'unixepoch','localtime')*60+strftime('%M',?1,'unixepoch','localtime')", [lib::now()],
        |r| Ok(Now { date: r.get(0)?, day: r.get::<_, i64>(1)?.rem_euclid(7) as usize, at: r.get(2)? })).map_err(|e| e.to_string())
}

pub struct Alarm(Mutex<Set>);

impl Alarm {
    pub fn load(db: &Connection) -> Self {
        Self(Mutex::new(Set::load(&lib::kv_get(db, KEY).unwrap_or_default())))
    }

    /// 開著時 Rondo 不能自己結束。
    pub fn on(&self) -> bool {
        lock(&self.0).on
    }

    /// 改好了就記下來。
    async fn change(&self, app: &App, f: impl FnOnce(&mut Set)) -> Result<()> {
        let v = {
            let mut s = lock(&self.0);
            f(&mut s);
            s.json()
        };
        app.db.write(move |db| lib::kv_set(db, KEY, &v)).await
    }
}

/// 每十秒看一次，直到 Rondo 結束。
pub async fn watch(app: std::sync::Weak<App>) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let Some(app) = app.upgrade() else { return };
        if !app.alarm.on() {
            continue;
        }
        let Ok(now) = app.query(now).await else { continue };
        if !lock(&app.alarm.0).due(&now) {
            continue;
        }
        // 先記下再放：放到一半當掉重開，不會再響一次
        if let Err(e) = app.alarm.change(&app, |s| s.last = now.date).await {
            crate::log(&format!("早上放歌：{e}"));
            continue;
        }
        if app.player.playing() {
            continue;
        }
        if let Err(e) = ring(&app).await {
            crate::log(&format!("早上放歌：{e}"));
        }
    }
}

/// 選好的歌；清單刪掉了或是空的，改放每日推薦，再沒有就放最愛。
async fn songs(app: &Ctx, list: Option<i64>) -> Result<(Vec<i64>, Value, bool)> {
    if let Some(list) = list {
        let src = json!({"list": list});
        if let Ok(ids) = ids_of(app, &src).await {
            if !ids.is_empty() {
                return Ok((ids, src, true));
            }
        }
    }
    let me = app.clone();
    let day = app.query(move |db| me.today(db)).await?;
    let ids: Vec<i64> = ["new", "old"].iter().flat_map(|k| day[k].as_array().into_iter().flatten()).filter_map(|t| t["id"].as_i64()).collect();
    if !ids.is_empty() {
        return Ok((ids, json!({}), false));
    }
    let src = json!({"kind": "liked"});
    Ok((ids_of(app, &src).await.unwrap_or_default(), src, true))
}

/// 現在就放。
async fn ring(app: &Ctx) -> Result<()> {
    let s = lock(&app.alarm.0).clone();
    let (ids, src, mix) = songs(app, s.list).await?;
    if ids.is_empty() {
        return Err("沒有歌可以放".into());
    }
    // 先調小聲再出聲。播放機待機時調不到，叫醒之後再調一次
    app.volume(s.volume).await?;
    let name = app.name_of(&src).await;
    app.put_on(ids, 0, mix, name, || false).await?;
    app.volume(s.volume).await?;
    app.player.set_sleep(Some(Sleep::At(Instant::now() + Duration::from_secs(s.minutes as u64 * 60)))).await
}

pub async fn view(State(app): State<Ctx>) -> Reply {
    let mut v = lock(&app.alarm.0).json();
    v["loudest"] = json!(LOUDEST);
    ok(v)
}

/// 改設定；`try` 是現在放一次聽聽看。
pub async fn set(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if b["try"] == true {
        ring(&app).await.map_err(|e| error(StatusCode::CONFLICT, e))?;
        return ok(json!({"ok": true}));
    }
    // 只收看得懂的；給錯的整個不改
    let mut v = lock(&app.alarm.0).json();
    for (k, x) in b.as_object().ok_or_else(|| bad("JSON"))? {
        if k == "last" || v.get(k).is_none() {
            return Err(bad(k));
        }
        v[k] = x.clone();
    }
    let new = Set::load(&v);
    let kept = new.json();
    if let Some(k) = b.as_object().into_iter().flatten().map(|x| x.0).find(|k| kept[k.as_str()] != v[k.as_str()] && (kept[k.as_str()].as_f64().is_none() || kept[k.as_str()].as_f64() != v[k.as_str()].as_f64())) {
        return Err(bad(k));
    }
    let now = app.query(now).await.map_err(internal)?;
    app.alarm.change(&app, |s| {
        let timed = (s.at, s.on) != (new.at, new.on);
        *s = Set { last: std::mem::take(&mut s.last), ..new };
        // 改了時間：晚一點的今天還會響；剛好過了的今天不響，不會一改好就出聲
        if timed {
            s.last = if now.at >= s.at { now.date } else { String::new() };
        }
    }).await.map_err(internal)?;
    view(State(app)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_once_on_the_right_days() {
        let mut s = Set::load(&json!({"on": true, "at": 450, "days": [false, true, true, true, true, true, false]}));
        let now = |date: &str, day, at| Now { date: date.into(), day, at };
        for (at, due) in [(0, false), (449, false), (450, true), (459, true), (460, false), (1439, false)] {
            assert_eq!(s.due(&now("2027-01-04", 1, at)), due, "{at}");
        }
        assert!(!s.due(&now("2027-01-03", 0, 450)), "星期日不響");
        s.last = "2027-01-04".into();
        assert!(!s.due(&now("2027-01-04", 1, 452)) && s.due(&now("2027-01-05", 2, 452)));
        s.on = false;
        assert!(!s.due(&now("2027-01-05", 2, 452)));
    }

    #[test]
    fn never_loud() {
        // 沒設定過的是關著；壞掉的設定用平常的
        let s = Set::load(&Value::Null);
        assert_eq!((s.on, s.at, s.volume, s.minutes, s.days), (false, 450, 25.0, 60, [true; 7]));
        assert_eq!(Set::load(&json!({"volume": 100})).volume, LOUDEST);
        assert_eq!(Set::load(&json!({"volume": -3, "at": 9999, "minutes": 0, "days": [true]})).json(), json!({"on": false, "at": 450, "days": [true, true, true, true, true, true, true], "list": null, "volume": 1.0, "minutes": 5, "last": ""}));
        let kept = Set::load(&json!({"on": true, "at": 0, "days": [true, false, true, false, true, false, true], "list": 3, "volume": 12.0, "minutes": 30, "last": "x"}));
        assert_eq!(Set::load(&kept.json()), kept);
    }
}
