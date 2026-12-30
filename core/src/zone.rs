//! 播放位置：電腦一個、每支手機各一個。手機的佇列由手機自己管，這裡留一份，才能移到別的地方。
use crate::db::{lock, Db};
use crate::library as lib;
use crate::radio::{self, Seed};
use crate::remote::{self, Paired, Peer, Safe};
use crate::server::{self as srv, App, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

type Result<T> = std::result::Result<T, String>;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ph_zone(phone INTEGER PRIMARY KEY, rev INT, ids TEXT, state TEXT);
CREATE TABLE IF NOT EXISTS ph_plays(uid TEXT PRIMARY KEY, phone INT, at REAL);
CREATE TABLE IF NOT EXISTS ph_key(key TEXT PRIMARY KEY, path TEXT) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ph_key_path ON ph_key(path);
";
/// 佇列最多幾首
pub(crate) const MOST: usize = 200_000;
/// 送給每一支手機
const EVERYONE: i64 = 0;

#[derive(Clone)]
struct Zone {
    ids: Vec<i64>,
    index: i64,
    pos: f64,
    dur: f64,
    playing: bool,
    volume: f64,
    repeat: String,
    /// 目前這首已經算過一次播放，移到別的地方不再算
    counted: bool,
    format: Value,
    /// 電腦這邊改過幾次；手機拿舊的來存時會被擋下，先換成新的
    rev: i64,
    at: Instant,
}

impl Default for Zone {
    fn default() -> Self {
        Self { ids: Vec::new(), index: -1, pos: 0.0, dur: 0.0, playing: false, volume: 100.0, repeat: "off".into(), counted: false, format: Value::Null, rev: 0, at: Instant::now() }
    }
}

impl Zone {
    /// 手機幾秒才回報一次，中間的自己補。
    fn pos(&self) -> f64 {
        let t = self.pos + if self.playing { self.at.elapsed().as_secs_f64().min(30.0) } else { 0.0 };
        if self.dur > 0.0 { t.min(self.dur) } else { t }
    }

    fn state(&self) -> Value {
        json!({"index": self.index, "pos": self.pos(), "dur": self.dur, "playing": self.playing, "volume": self.volume, "repeat": self.repeat, "counted": self.counted, "format": self.format})
    }

    fn json(&self) -> Value {
        let mut v = self.state();
        (v["ids"], v["rev"]) = (json!(self.ids), json!(self.rev));
        v
    }

    /// 只收看得懂的欄位；沒給的不變。
    fn update(&mut self, b: &Value) -> Option<()> {
        if !b["ids"].is_null() {
            let ids: Vec<i64> = b["ids"].as_array()?.iter().map(Value::as_i64).collect::<Option<_>>()?;
            if ids.len() > MOST {
                return None;
            }
            self.ids = ids;
        }
        let real = |k: &str, old: f64, top: f64| match &b[k] {
            Value::Null => Some(old),
            v => v.as_f64().map(|x| x.clamp(0.0, top)),
        };
        (self.pos, self.dur, self.volume) = (real("pos", self.pos(), 1e7)?, real("dur", self.dur, 1e7)?, real("volume", self.volume, 100.0)?);
        self.index = b["index"].as_i64().unwrap_or(self.index).clamp(-1, self.ids.len() as i64 - 1);
        self.playing = b["playing"].as_bool().unwrap_or(self.playing);
        self.counted = b["counted"].as_bool().unwrap_or(self.counted);
        if let Some(r) = b["repeat"].as_str() {
            self.repeat = if matches!(r, "all" | "one") { r } else { "off" }.into();
        }
        if let Some(f) = b.get("format") {
            // 只留顯示要用的幾項，不替手機存別的東西
            self.format = if f.is_object() { json!({"codec": f["codec"].as_str().map(|s| s.chars().take(8).collect::<String>()), "kbps": f["kbps"].as_i64(), "rate": f["rate"].as_i64(), "bits": f["bits"].as_i64(), "converted": f["converted"] == true}) } else { Value::Null };
        }
        self.at = Instant::now();
        Some(())
    }
}

pub struct Zones {
    map: Mutex<HashMap<i64, Zone>>,
    /// 現在連著的手機，各有幾條
    here: Mutex<HashMap<i64, usize>>,
    tell: broadcast::Sender<(i64, Utf8Bytes)>,
    /// 一次只移一個
    moving: tokio::sync::Mutex<()>,
    salt: String,
    /// 上次問 Tailscale 的結果
    home: Mutex<HashMap<IpAddr, (Instant, bool)>>,
}

impl Zones {
    /// 有沒有手機正在聽。手機突然離線就收不到停止，太久沒回報的不算。
    pub fn playing(&self) -> bool {
        lock(&self.map).values().any(|z| z.playing && z.at.elapsed() < Duration::from_secs(600))
    }

    pub async fn open(db: &Db) -> Result<Self> {
        let new = remote::hex(&remote::random::<16>()?);
        db.write(move |db| {
            db.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
            // 很久以前補過的紀錄不會再送來
            db.execute("DELETE FROM ph_plays WHERE at<?", [lib::now() - 800.0 * 86400.0]).map_err(|e| e.to_string())?;
            if lib::kv_get(db, "ph_salt").is_none() { lib::kv_set(db, "ph_salt", &json!(new)) } else { Ok(()) }
        }).await?;
        let (salt, map) = db.read(|db| {
            let e = |e: rusqlite::Error| e.to_string();
            let mut q = db.prepare("SELECT phone,rev,ids,state FROM ph_zone").map_err(e)?;
            let all = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).map_err(e)?.flatten().map(|(id, rev, ids, state)| {
                let mut z = Zone { rev, ..Zone::default() };
                let mut b: Value = serde_json::from_str(&state).unwrap_or_default();
                b["ids"] = serde_json::from_str(&ids).unwrap_or_default();
                let _ = z.update(&b);
                z.playing = false;
                (id, z)
            }).collect();
            Ok((lib::kv_get(db, "ph_salt").and_then(|v| v.as_str().map(str::to_string)).ok_or("無法建立手機的資料")?, all))
        })?;
        Ok(Self { map: Mutex::new(map), here: Mutex::default(), tell: broadcast::channel(64).0, moving: Default::default(), salt, home: Mutex::default() })
    }

    fn hash(&self, path: &str) -> String {
        remote::hex(&Sha256::digest(format!("{}|{path}", self.salt).as_bytes())[..12])
    }

    /// 歌的代號：編號會重複使用，路徑不能給手機，所以另外算一個。給過的記在 `ph_key`，檔案搬家也跟著（見 `sync`），手機離線時記的才對得回來。
    pub async fn keys(&self, app: &Ctx, paths: Vec<String>) -> Result<HashMap<String, String>> {
        let e = |e: rusqlite::Error| e.to_string();
        const GET: &str = "SELECT key FROM ph_key WHERE path=? ORDER BY key LIMIT 1";
        let (mut out, new) = app.query(move |db| {
            let (mut out, mut new) = (HashMap::new(), Vec::new());
            let mut q = db.prepare_cached(GET).map_err(e)?;
            for p in paths {
                match q.query_row([&p], |r| r.get(0)).optional().map_err(e)? { Some(k) => { out.insert(p, k); } None => new.push(p) }
            }
            Ok((out, new))
        }).await?;
        if new.is_empty() {
            return Ok(out);
        }
        let mut made = Vec::new();
        for p in new {
            made.push((self.hash(&p), remote::hex(&remote::random::<12>()?), p));
        }
        let (tell, got) = tokio::sync::oneshot::channel();
        app.db.write(move |db| {
            let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate).map_err(e)?;
            let mut out = Vec::new();
            for (first, other, p) in made {
                // 這個代號可能已經給了原本在這個位置、後來搬走的歌
                if tx.query_row(GET, [&p], |r| r.get::<_, String>(0)).optional().map_err(e)?.is_none() {
                    for k in [first, other] {
                        if tx.execute("INSERT OR IGNORE INTO ph_key VALUES(?,?)", [&k, &p]).map_err(e)? == 1 {
                            break;
                        }
                    }
                }
                out.push((p.clone(), tx.query_row(GET, [&p], |r| r.get(0)).map_err(e)?));
            }
            tx.commit().map_err(e)?;
            let _ = tell.send(out);
            Ok(())
        }).await?;
        out.extend(got.await.map_err(|e| e.to_string())?);
        Ok(out)
    }

    /// 這個代號是不是這個檔案的。
    pub fn is(&self, db: &rusqlite::Connection, key: &str, path: &str) -> Result<bool> {
        Ok(match owner(db, key)? { Some(p) => p == path, None => self.hash(path) == key })
    }

    /// 音樂庫裡每首歌原本的代號，用來找還沒記進 `ph_key` 的。
    fn by_hash(&self, db: &rusqlite::Connection) -> Result<HashMap<String, i64>> {
        let e = |e: rusqlite::Error| e.to_string();
        let mut q = db.prepare("SELECT id,path FROM tracks").map_err(e)?;
        let all = q.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get(0)?))).map_err(e)?;
        all.map(|x| x.map(|(path, id)| (self.hash(&path), id)).map_err(e)).collect()
    }

    /// 用代號找現在的編號。
    pub(crate) fn find(&self, db: &rusqlite::Connection, key: &str, every: &mut Option<HashMap<String, i64>>) -> Result<Option<i64>> {
        if let Some(path) = owner(db, key)? {
            return db.query_row("SELECT id FROM tracks WHERE path=?", [path], |r| r.get(0)).optional().map_err(|e| e.to_string());
        }
        if every.is_none() {
            *every = Some(self.by_hash(db)?);
        }
        Ok(every.as_ref().and_then(|m| m.get(key).copied()))
    }

    /// 用代號找現在不在、之後可能回來的檔案原本在哪裡。`lost` 和 `find` 的 `every` 一樣，用到才算一次。
    fn gone(&self, db: &rusqlite::Connection, key: &str, lost: &mut Option<HashMap<String, String>>) -> Result<Option<String>> {
        let e = |e: rusqlite::Error| e.to_string();
        if let Some(path) = owner(db, key)? {
            return db.query_row("SELECT path FROM lb_gone WHERE path=?", [path], |r| r.get(0)).optional().map_err(e);
        }
        if lost.is_none() {
            let mut q = db.prepare("SELECT path FROM lb_gone").map_err(e)?;
            let all = q.query_map([], |r| r.get::<_, String>(0)).map_err(e)?;
            *lost = Some(all.map(|p| p.map(|p| (self.hash(&p), p))).collect::<rusqlite::Result<_>>().map_err(e)?);
        }
        Ok(lost.as_ref().and_then(|m| m.get(key).cloned()))
    }

    fn online(&self, phone: i64) -> bool {
        lock(&self.here).contains_key(&phone)
    }

    /// 有沒有手機連著。
    pub(crate) fn anyone(&self) -> bool {
        !lock(&self.here).is_empty()
    }

    fn save(&self, app: &App, phone: i64, queue: bool) {
        let Some(z) = lock(&self.map).get(&phone).cloned() else { return };
        app.db.post(move |db| {
            let state = z.state().to_string();
            let r = if queue {
                db.execute("INSERT INTO ph_zone VALUES(?,?,?,?) ON CONFLICT(phone) DO UPDATE SET rev=excluded.rev,ids=excluded.ids,state=excluded.state", params![phone, z.rev, json!(z.ids).to_string(), state])
            } else {
                db.execute("UPDATE ph_zone SET state=? WHERE phone=?", params![state, phone])
            };
            r.map(drop).map_err(|e| e.to_string())
        });
    }

    fn send(&self, phone: i64, m: &Value) {
        let _ = self.tell.send((phone, m.to_string().into()));
    }

    /// 手機被撤銷。
    pub fn forget(&self, app: &App, phone: i64) {
        lock(&self.map).remove(&phone);
        app.db.post(move |db| db.execute("DELETE FROM ph_zone WHERE phone=?", [phone]).map(drop).map_err(|e| e.to_string()));
        app.broadcast(&json!({"type": "zones"}));
    }

    /// 權限變了，讓手機重新看一次。
    pub fn permit(&self, app: &App, phone: i64) {
        self.send(phone, &json!({"type": "can"}));
        app.broadcast(&json!({"type": "zones"}));
    }

    /// 重新掃描過，歌名可能改了，編號也可能換成別首歌。不說改了什麼。
    pub fn library(&self) {
        self.send(EVERYONE, &json!({"type": "library"}));
    }

    /// 電腦上按了少播，這些是那首歌的全部版本。手機的佇列由手機自己拿掉。
    pub(crate) fn less(&self, ids: &HashSet<i64>) {
        self.send(EVERYONE, &json!({"type": "less", "ids": ids}));
    }

    /// 由電腦這邊改掉手機的播放位置；手機剛好被撤銷時不改，回傳有沒有改到。
    fn put(&self, app: &App, phone: i64, change: impl FnOnce(&mut Zone)) -> bool {
        let v = {
            let mut m = lock(&self.map);
            if !app.remote.valid(phone) {
                return false;
            }
            let z = m.entry(phone).or_default();
            change(z);
            z.rev += 1;
            z.at = Instant::now();
            z.json()
        };
        self.save(app, phone, true);
        self.send(phone, &json!({"type": "zone", "zone": v}));
        true
    }
}

// ---------- 路由 ----------

/// 只有手機有的功能。
pub fn phone(r: Router<Ctx>) -> Router<Ctx> {
    r.route("/api/phone", get(me))
        .route("/api/zone", get(mine).post(push))
        .route("/api/zone/ws", get(ws))
        .route("/api/zones", get(list))
        .route("/api/zones/move", post(transfer))
        .route("/api/plays", post(plays))
        .route("/api/phone/log", post(log))
        .route("/api/keys", post(keys))
        .route("/api/offline", post(crate::offline::songs))
        .route("/api/radio", post(tune))
}

type Me = Extension<Paired>;

const LOG: usize = 500;

pub(crate) fn may(app: &App, phone: i64, what: &[&str]) -> std::result::Result<(), Response> {
    if what.iter().any(|w| app.remote.can(phone, w)) { Ok(()) } else { Err(srv::error(StatusCode::FORBIDDEN, "電腦沒有開放這個權限")) }
}

/// 這支手機能做什麼、現在在哪裡。
async fn me(State(app): State<Ctx>, Extension(Paired(id)): Me, Extension(Peer(ip)): Extension<Peer>, Extension(Safe(safe)): Extension<Safe>) -> Reply {
    let near = near(&app, ip).await;
    let name = app.remote.phones().into_iter().find(|p| p.0 == id).map(|p| p.1);
    srv::ok(json!({"id": id, "name": name, "play": app.remote.can(id, remote::PLAY), "download": app.remote.can(id, remote::DOWNLOAD), "lists": app.remote.can(id, remote::LISTS), "secure": safe, "near": near}))
}

/// 手機記下的播放事件，只留最近 500 筆。內容由手機來，不認得的字一律不收。
async fn log(State(app): State<Ctx>, Extension(Paired(id)): Me, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let fine = |s: &str, more: &str, n: usize| s.len() <= n && s.bytes().all(|c| c.is_ascii_alphanumeric() || more.as_bytes().contains(&c));
    let new: Vec<Value> = b["list"].as_array().filter(|l| l.len() <= LOG).ok_or_else(|| srv::bad("list"))?.iter()
        .filter_map(|x| { let (at, what, more) = (x[0].as_i64()?, x[1].as_str()?, x[2].as_str().unwrap_or_default()); (fine(what, "-", 24) && fine(more, " .:-_", 40)).then(|| json!([at, what, more, id])) }).collect();
    app.db.write(move |db| {
        let mut all = lib::kv_get(db, "phone_log").and_then(|v| v.as_array().cloned()).unwrap_or_default();
        // 回應沒有送到時手機會再送一次
        let had: std::collections::HashSet<String> = all.iter().map(Value::to_string).collect();
        all.extend(new.into_iter().filter(|x| !had.contains(&x.to_string())));
        all.sort_by_key(|x| x[0].as_i64());
        let extra = all.len().saturating_sub(LOG);
        lib::kv_set(db, "phone_log", &json!(all[extra..]))
    }).await.map_err(srv::internal)?;
    srv::ok(json!({"ok": true}))
}

/// 問題報告用：時間、哪一支、事件。
pub(crate) fn log_lines(db: &rusqlite::Connection) -> Vec<String> {
    let mut q = match db.prepare("SELECT strftime('%m-%d %H:%M:%S',value->>0/1000,'unixepoch','localtime'),value->>3,value->>1,value->>2 FROM json_each((SELECT v FROM kv WHERE k='phone_log'))") { Ok(q) => q, Err(_) => return Vec::new() };
    let r = q.query_map([], |r| Ok(format!("{} 手機 {}：{} {}", r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?).trim_end().to_string())).and_then(Iterator::collect);
    r.unwrap_or_default()
}

fn owner(db: &rusqlite::Connection, key: &str) -> Result<Option<String>> {
    db.query_row("SELECT path FROM ph_key WHERE key=?", [key], |r| r.get(0)).optional().map_err(|e| e.to_string())
}

async fn mine(State(app): State<Ctx>, Extension(Paired(id)): Me) -> Reply {
    srv::ok(lock(&app.zones.map).get(&id).cloned().unwrap_or_default().json())
}

/// 手機回報自己的狀態。`rev` 對不上表示電腦這邊改過，要先換成新的。
async fn push(State(app): State<Ctx>, Extension(Paired(id)): Me, body: Bytes) -> Reply {
    may(&app, id, &[remote::PLAY, remote::DOWNLOAD])?;
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let queue = !b["ids"].is_null();
    {
        let mut m = lock(&app.zones.map);
        // 送來的途中剛好被撤銷，不能又長出來
        if !app.remote.valid(id) {
            return Err(srv::error(StatusCode::UNAUTHORIZED, "沒有配對"));
        }
        let z = m.entry(id).or_default();
        if b["rev"].as_i64() != Some(z.rev) {
            let mut r = srv::ok(json!({"error": "電腦已經改過", "zone": z.json()}))?;
            *r.status_mut() = StatusCode::CONFLICT;
            return Ok(r);
        }
        let mut new = z.clone();
        new.update(&b).ok_or_else(|| srv::bad("zone"))?;
        *z = new;
    }
    app.zones.save(&app, id, queue);
    app.broadcast(&json!({"type": "zones"}));
    srv::ok(json!({"ok": true}))
}

/// 所有的播放位置；手機只看得到電腦和自己。
pub async fn list(State(app): State<Ctx>, who: Option<Me>) -> Reply {
    let who = who.map(|w| w.0 .0);
    let s = app.player.state();
    let mut all = vec![json!({"id": "computer", "kind": "computer", "far": s["far"]["name"], "online": true, "play": true, "playing": s["playing"], "index": s["index"], "count": s["count"], "pos": s["pos"], "dur": s["dur"], "track": s["track"]})];
    for (id, name) in app.remote.phones() {
        if who.is_some_and(|w| w != id) {
            continue;
        }
        let z = lock(&app.zones.map).get(&id).cloned().unwrap_or_default();
        let online = app.zones.online(id);
        let track = usize::try_from(z.index).ok().and_then(|i| z.ids.get(i));
        all.push(json!({"id": id, "kind": "phone", "name": name, "online": online, "play": app.remote.can(id, remote::PLAY), "playing": z.playing && online, "index": z.index, "count": z.ids.len(), "pos": z.pos(), "dur": z.dur, "track": track, "format": z.format}));
    }
    let ids: Vec<i64> = all.iter().filter_map(|z| z["track"].as_i64()).collect();
    let songs: HashMap<i64, Value> = app.query(move |db| lib::tracks_by_id(db, &ids)).await.map_err(srv::internal)?.into_iter().filter_map(|t| Some((t["id"].as_i64()?, t))).collect();
    for z in &mut all {
        z["track"] = z["track"].as_i64().and_then(|i| songs.get(&i).cloned()).unwrap_or_default();
    }
    srv::ok(all)
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Computer,
    Phone(i64),
}

fn place(v: &Value) -> Option<Place> {
    if v == "computer" { Some(Place::Computer) } else { v.as_i64().map(Place::Phone) }
}

/// 把整個佇列連同位置移過去，原本那邊清空。先放好新的才清舊的，中途失敗不會弄丟。
/// 移到電腦時可以帶 `output`，例如還沒選的網路播放機：先換輸出再放歌，電腦的喇叭不會先出聲。
pub async fn transfer(State(app): State<Ctx>, who: Option<Me>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let (from, to) = (place(&b["from"]).ok_or_else(|| srv::bad("from"))?, place(&b["to"]).ok_or_else(|| srv::bad("to"))?);
    if from == to {
        return Err(srv::bad("to"));
    }
    if let Some(Extension(Paired(me))) = who {
        // 手機只能在電腦和自己之間移
        if [from, to].iter().any(|p| !matches!(p, Place::Computer) && *p != Place::Phone(me)) {
            return Err(srv::not_found());
        }
    }
    for p in [from, to] {
        if let Place::Phone(id) = p {
            if !app.remote.valid(id) {
                return Err(srv::not_found());
            }
            may(&app, id, &[remote::PLAY])?;
            // 沒連著的手機可能正在離線聽，不去動它
            if who.is_none_or(|w| w.0 .0 != id) && !app.zones.online(id) {
                return Err(srv::error(StatusCode::CONFLICT, "手機沒有連線"));
            }
        }
    }
    let _one = app.zones.moving.lock().await;
    if let Some(d) = b["output"].as_str().filter(|_| to == Place::Computer) {
        // 找播放機要幾秒，這時手機照播；找不到就什麼都不動。佇列是空的不必換
        if let Place::Phone(id) = from {
            if lock(&app.zones.map).get(&id).is_none_or(|z| z.ids.is_empty()) {
                return Err(srv::error(StatusCode::CONFLICT, "佇列是空的"));
            }
        }
        app.output_to(Some(d), None, None, who.is_some()).await?;
    }
    let mut z = match from {
        Place::Computer => {
            let ((ids, index), s) = (app.player.queue(), app.player.state());
            Zone { ids, index, pos: s["pos"].as_f64().unwrap_or(0.0), dur: s["dur"].as_f64().unwrap_or(0.0), playing: s["playing"] == true, repeat: s["repeat"].as_str().unwrap_or("off").into(), counted: app.player.counted(), ..Zone::default() }
        }
        Place::Phone(id) => lock(&app.zones.map).get(&id).cloned().unwrap_or_default(),
    };
    z.pos = z.pos();
    // 從頭播就是新的一次
    z.counted &= z.pos > 0.0;
    // 已經不在音樂庫的歌不帶過去，目前這首的位置跟著調整
    let alive = app.query(srv::all_ids).await.map_err(srv::internal)?;
    let here = usize::try_from(z.index).unwrap_or(0);
    let before = z.ids.iter().take(here).filter(|i| alive.contains(i)).count();
    if z.ids.get(here).is_some_and(|i| !alive.contains(i)) {
        (z.pos, z.counted) = (0.0, false);
    }
    z.ids.retain(|i| alive.contains(i));
    if z.ids.is_empty() {
        return Err(srv::error(StatusCode::CONFLICT, "佇列是空的"));
    }
    z.index = (before as i64).min(z.ids.len() as i64 - 1);
    match to {
        Place::Computer => {
            let old = app.before(false);
            app.dial(None);
            let r = app.player.take_over(z.ids, z.index, z.pos, !z.playing, &z.repeat, z.counted).await;
            app.redial();
            app.done(old, Some(String::new()));
            r.map_err(srv::internal)?;
        }
        Place::Phone(id) => {
            // 等候的途中可能被撤銷或收回權限，這時不能清掉原本那邊
            may(&app, id, &[remote::PLAY])?;
            let done = app.zones.put(&app, id, |me| {
                let volume = me.volume;
                *me = Zone { volume, rev: me.rev, format: Value::Null, ..z };
            });
            if !done {
                return Err(srv::not_found());
            }
        }
    }
    match from {
        Place::Computer => {
            let old = app.before(false);
            app.dial(None);
            let r = app.player.clear().await;
            app.done(old, Some(String::new()));
            r.map_err(srv::internal)?;
        }
        Place::Phone(id) => {
            app.zones.put(&app, id, |me| *me = Zone { volume: me.volume, repeat: me.repeat.clone(), rev: me.rev, ..Zone::default() });
        }
    }
    app.broadcast(&json!({"type": "zones"}));
    srv::ok(json!({"ok": true}))
}

/// 手機聽過的歌，離線的連回來才補。`uid` 每次播放一個，重送也只算一次。
async fn plays(State(app): State<Ctx>, Extension(Paired(phone)): Me, body: Bytes) -> Reply {
    may(&app, phone, &[remote::PLAY, remote::DOWNLOAD])?;
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let list = b["plays"].as_array().filter(|l| l.len() <= 500).ok_or_else(|| srv::bad("plays"))?;
    let mut all = Vec::new();
    for p in list {
        let uid = p["uid"].as_str().filter(|u| (16..=64).contains(&u.len()) && u.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).ok_or_else(|| srv::bad("uid"))?;
        let (id, key, ago) = (p["id"].as_i64().ok_or_else(|| srv::bad("id"))?, p["key"].as_str().ok_or_else(|| srv::bad("key"))?, p["ago"].as_f64().ok_or_else(|| srv::bad("ago"))?);
        // 手機的時鐘可能不準，只看隔了多久
        all.push((uid.to_string(), id, key.to_string(), lib::now() - ago.clamp(0.0, 366.0 * 86400.0)));
    }
    let me = app.clone();
    app.db.write(move |db| {
        let e = |e: rusqlite::Error| e.to_string();
        // 先讀後寫：一開始就要取得寫入權，不然中間有人寫入就會立刻失敗
        let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate).map_err(e)?;
        let (mut every, mut lost, mut later) = (None, None, false);
        for (uid, id, key, at) in all {
            let path: Option<String> = tx.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get(0)).optional().map_err(e)?;
            // 編號變了就用代號找；檔案剛好不在的記在原本的位置，回來時會接上；從來沒有過的不算
            let here = match path { Some(p) => me.zones.is(&tx, &key, &p)?, None => false };
            let id = if here { Some(id) } else { me.zones.find(&tx, &key, &mut every)? };
            let gone = if id.is_none() { me.zones.gone(&tx, &key, &mut lost)? } else { None };
            if (id.is_some() || gone.is_some()) && tx.execute("INSERT OR IGNORE INTO ph_plays VALUES(?,?,?)", params![uid, phone, at]).map_err(e)? == 1 {
                if let Some(id) = id {
                    lib::played(&tx, id, at)?;
                    me.count(id);
                    later |= crate::playlist::heard(&tx, id)?;
                } else if let Some(path) = gone {
                    tx.execute("INSERT INTO plays(path,at) VALUES(?,?)", params![path, at]).map_err(e)?;
                    later |= crate::playlist::heard_at(&tx, &path)?;
                }
            }
        }
        tx.commit().map_err(e)?;
        if later {
            me.broadcast(&json!({"type": "pl"}));
        }
        me.broadcast(&json!({"type": "played"}));
        Ok(())
    }).await.map_err(srv::internal)?;
    srv::ok(json!({"ok": true}))
}

/// 編號換成固定的代號，手機用來確認下載的歌還是同一首；給 `keys` 就反過來，用代號找現在的編號。不在音樂庫的不列。
async fn keys(State(app): State<Ctx>, Extension(Paired(phone)): Me, body: Bytes) -> Reply {
    may(&app, phone, &[remote::PLAY, remote::DOWNLOAD])?;
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    if let Some(l) = b["keys"].as_array() {
        let want: Vec<String> = Some(l).filter(|l| l.len() <= 400).and_then(|l| l.iter().map(|k| k.as_str().map(str::to_string)).collect()).ok_or_else(|| srv::bad("keys"))?;
        let me = app.clone();
        let all = app.query(move |db| {
            let (mut every, mut out) = (None, Map::new());
            for k in want {
                if let Some(id) = me.zones.find(db, &k, &mut every)? {
                    out.insert(k, json!(id));
                }
            }
            Ok(out)
        }).await.map_err(srv::internal)?;
        return srv::ok(all);
    }
    let ids: Vec<i64> = b["ids"].as_array().filter(|l| l.len() <= 400).and_then(|l| l.iter().map(Value::as_i64).collect()).ok_or_else(|| srv::bad("ids"))?;
    let paths: Vec<(i64, String)> = app.query(move |db| {
        let mut out = Vec::new();
        let mut q = db.prepare("SELECT path FROM tracks WHERE id=?").map_err(|e| e.to_string())?;
        for id in ids {
            out.extend(q.query_row([id], |r| r.get(0)).optional().map_err(|e| e.to_string())?.map(|p| (id, p)));
        }
        Ok(out)
    }).await.map_err(srv::internal)?;
    let all = app.zones.keys(&app, paths.iter().map(|x| x.1.clone()).collect()).await.map_err(srv::internal)?;
    srv::ok(paths.into_iter().filter_map(|(id, p)| Some((id.to_string(), json!(all.get(&p)?)))).collect::<Map<_, _>>())
}

/// 手機上的電台：把目前的佇列送來，拿回接下來的歌。
async fn tune(State(app): State<Ctx>, Extension(Paired(phone)): Me, body: Bytes) -> Reply {
    may(&app, phone, &[remote::PLAY])?;
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let ids = |k: &str| b[k].as_array().into_iter().flatten().filter_map(Value::as_i64).take(MOST).collect::<Vec<_>>();
    let (seed, mut queue, gone) = (Seed::load(&b).ok_or_else(|| srv::bad("track"))?, ids("queue"), ids("gone"));
    let me = app.clone();
    let r = app.query(move |db| {
        let seed = if seed.title(db)?.is_some() { Some(seed) } else { radio::seed_of(db, &queue)? };
        let Some(seed) = seed else { return Ok(None) };
        let Some(title) = seed.title(db)? else { return Ok(None) };
        let away = me.away();
        let first = if queue.is_empty() { srv::first_song(db, seed, &away)? } else { None };
        queue.extend(first);
        let x = me.index(db)?;
        let p = radio::Profile::steered(db, &x, seed, &queue)?;
        let picks = radio::pick(&x, &p, &radio::Taste::load(db)?.on(&x), &queue, &gone, 15, &mut fastrand::Rng::new());
        let mut picks = radio::explain(db, &x, &p, &picks)?;
        x.at_hand(db, &away, &mut picks)?;
        let ids: Vec<i64> = first.into_iter().chain(picks.iter().map(|p| p.0)).collect();
        let why: Map<String, Value> = picks.into_iter().map(|(i, w)| (i.to_string(), w)).collect();
        Ok(Some(json!({"seed": seed.json(), "title": title, "ids": ids, "why": why})))
    }).await.map_err(srv::internal)?;
    srv::ok(r.ok_or_else(srv::not_found)?)
}

// ---------- 即時連線 ----------

async fn ws(State(app): State<Ctx>, Extension(Paired(id)): Me, up: WebSocketUpgrade) -> Response {
    up.max_message_size(1 << 12).on_upgrade(move |s| async move {
        let count = |by: isize| {
            let mut h = lock(&app.zones.here);
            let n = h.entry(id).or_default();
            *n = n.saturating_add_signed(by);
            if *n == 0 {
                h.remove(&id);
            }
        };
        count(1);
        app.broadcast(&json!({"type": "zones"}));
        talk(&app, s, id).await;
        count(-1);
        app.broadcast(&json!({"type": "zones"}));
    })
}

/// 這條連線表示手機在線上；電腦改了它的播放位置或權限時從這裡通知。
async fn talk(app: &Ctx, mut s: WebSocket, id: i64) {
    let mut told = app.zones.tell.subscribe();
    let mut change = app.remote.watch();
    let mut beat = tokio::time::interval(Duration::from_secs(25));
    beat.tick().await;
    let mut heard = true;
    while app.remote.valid(id) {
        tokio::select! {
            m = told.recv() => match m {
                Ok((to, text)) => if (to == id || to == EVERYONE) && s.send(Message::Text(text)).await.is_err() { return },
                // 漏掉的不補，斷線讓手機重新讀一次
                Err(_) => return,
            },
            m = s.recv() => match m {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => heard = true,
            },
            _ = beat.tick() => {
                if !heard || s.send(Message::Ping(Bytes::new())).await.is_err() {
                    return;
                }
                heard = false;
            }
            _ = async { drop(change.changed().await) } => {}
        }
    }
}

// ---------- 在家還是在外面 ----------

/// 手機是不是和電腦在同一個區網。經過 Tailscale 時問它實際走哪個位址；問不到就當作在外面。
async fn near(app: &App, ip: IpAddr) -> bool {
    let lan = |ip: IpAddr| matches!(ip.to_canonical(), IpAddr::V4(ip) if ip.is_private() || ip.is_loopback() || ip.is_link_local());
    if lan(ip) {
        return true;
    }
    if let Some((_, near)) = lock(&app.zones.home).get(&ip).filter(|x| x.0.elapsed() < Duration::from_secs(15)) {
        return *near;
    }
    let near = crate::away::status().await.and_then(|s| direct(&s, ip)).is_some_and(lan);
    let mut home = lock(&app.zones.home);
    home.retain(|_, x| x.0.elapsed() < Duration::from_secs(60));
    home.insert(ip, (Instant::now(), near));
    near
}

/// 這個裝置現在直接連線的實際位址；走中繼站時沒有。
fn direct(status: &Value, ip: IpAddr) -> Option<IpAddr> {
    let has = |p: &&Value| p["TailscaleIPs"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str().and_then(|x| x.parse().ok()) == Some(ip)));
    let peer = status["Peer"].as_object()?.values().find(has)?;
    peer["CurAddr"].as_str()?.parse::<std::net::SocketAddr>().ok().map(|a| a.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_the_phone_is() {
        let s = json!({"Self": {"TailscaleIPs": ["100.90.1.1"]}, "Peer": {
            "nodekey:a": {"TailscaleIPs": ["100.90.1.2", "fd7a:115c:a1e0::2"], "CurAddr": "192.168.1.9:41641"},
            "nodekey:b": {"TailscaleIPs": ["100.90.1.3"], "CurAddr": "", "Relay": "tok"},
            "nodekey:c": {"TailscaleIPs": ["100.90.1.4"], "CurAddr": "[2001:db8::1]:41641"}}});
        let at = |ip: &str| direct(&s, ip.parse().unwrap()).map(|x| x.to_string());
        assert_eq!((at("100.90.1.2").as_deref(), at("fd7a:115c:a1e0::2").as_deref()), (Some("192.168.1.9"), Some("192.168.1.9")));
        assert_eq!((at("100.90.1.3"), at("100.90.1.4").as_deref(), at("100.90.1.9")), (None, Some("2001:db8::1"), None));
        assert_eq!(direct(&Value::Null, "100.90.1.2".parse().unwrap()), None);
    }

    #[test]
    fn only_known_fields_are_kept() {
        let mut z = Zone::default();
        assert!(z.update(&json!({"ids": [3, 4], "index": 9, "pos": -5, "dur": 100, "volume": 900, "repeat": "x", "playing": false, "format": {"codec": "abcdefghijk", "path": "/x"}})).is_some());
        assert_eq!((z.index, z.pos(), z.volume, z.repeat.as_str(), &z.format["codec"], z.format.get("path")), (1, 0.0, 100.0, "off", &json!("abcdefgh"), None));
        for bad in [json!({"ids": ["x"]}), json!({"ids": 3}), json!({"pos": "x"}), json!({"ids": vec![1; MOST + 1]})] {
            assert!(z.clone().update(&bad).is_none());
        }
        assert_eq!(z.ids, [3, 4]);
    }
}
