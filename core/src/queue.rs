//! 佇列的復原與切換。
//!
//! 每次改動前記下整份佇列，按復原就回去，正在播的歌盡量不中斷。被整份換掉的佇列另外存進資料庫，之後可以切換回來。
use crate::db::lock;
use crate::library as lib;
use crate::player::Shot;
use crate::radio::Seed;
use crate::server::{all_ids, ok, internal, App, Ctx, Radio, Reply};
use axum::extract::State;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

type Result<T> = std::result::Result<T, String>;

/// 從整份曲目、最愛、最近播放開始的佇列的名稱，畫面上會照介面的語言換。
const WHOLE: [&str; 3] = ["曲目", "最愛", "最近播放"];

/// 編號用過就不會再給別首歌，檔案搬走也不變，所以只記編號；副本接手原檔時編號會換，由 `renumber` 跟上。`key` 用來認出同一組歌。
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS pl_queue(id INTEGER PRIMARY KEY AUTOINCREMENT, at REAL, name TEXT NOT NULL, key INT NOT NULL, n INT NOT NULL, ids TEXT NOT NULL, idx INT NOT NULL, pos REAL NOT NULL, radio TEXT);";

/// 可以復原幾次、記得幾份換掉的佇列。
const UNDO: usize = 20;
const KEEP: i64 = 8;

/// 停在中間、那一首還沒算過播放次數的佇列（`pl_queue` 的編號）。沒記的是以前存的，停在中間的都當作算過了。
const FRESH: &str = "queue_fresh";

fn fresh(db: &Connection) -> Vec<i64> {
    lib::kv_get(db, FRESH).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

#[derive(Default)]
pub(crate) struct Past {
    steps: Mutex<Vec<Step>>,
    /// 目前這份佇列是從哪裡來的
    pub name: Mutex<String>,
}

pub(crate) struct Step {
    shot: Shot,
    /// 只動了幾首，不是整份換掉：復原時不打斷正在播的歌
    edit: bool,
    radio: Tuned,
    name: String,
}

impl Step {
    pub(crate) fn ids(&self) -> &[i64] {
        &self.shot.ids
    }
}

struct Tuned {
    seed: Option<Seed>,
    title: String,
    why: HashMap<i64, Value>,
    gone: Vec<i64>,
}

impl Tuned {
    fn of(r: &Radio) -> Self {
        Self { seed: r.seed, title: r.title.clone(), why: r.why.clone(), gone: r.gone.clone() }
    }
}

/// 副本接手原檔的編號後，把記著的舊編號換成新的。
fn follow(ids: &HashMap<i64, i64>, l: &mut [i64]) {
    for x in l {
        *x = ids.get(x).copied().unwrap_or(*x);
    }
}

fn follow_radio(ids: &HashMap<i64, i64>, seed: &mut Option<Seed>, why: &mut HashMap<i64, Value>, gone: &mut [i64]) {
    if let Some(Seed::Track(x)) = seed {
        *x = ids.get(x).copied().unwrap_or(*x);
    }
    *why = std::mem::take(why).into_iter().map(|(k, v)| (ids.get(&k).copied().unwrap_or(k), v)).collect();
    follow(ids, gone);
}

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn mix(h: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

const START: u64 = 0xcbf2_9ce4_8422_2325;

/// 同一組歌，不管順序。
fn key(ids: &[i64]) -> i64 {
    let mut l = ids.to_vec();
    l.sort_unstable();
    l.iter().fold(START, |h, i| mix(h, &i.to_le_bytes())) as i64
}

fn store(db: &Connection, name: &str, s: &Shot, seed: Option<Seed>) -> Result<()> {
    let k = key(&s.ids);
    db.execute("DELETE FROM pl_queue WHERE key=?", [k]).map_err(err)?;
    db.execute("INSERT INTO pl_queue(at,name,key,n,ids,idx,pos,radio) VALUES(?,?,?,?,?,?,?,?)",
        params![lib::now(), name, k, s.ids.len() as i64, json!(s.ids).to_string(), s.index, s.pos, seed.map(|x| x.json().to_string())]).map_err(err)?;
    let new = db.last_insert_rowid();
    db.execute("DELETE FROM pl_queue WHERE id NOT IN (SELECT id FROM pl_queue ORDER BY id DESC LIMIT ?)", [KEEP]).map_err(err)?;
    let all = lib::ids(db, "SELECT id FROM pl_queue", vec![])?;
    let mut list = fresh(db);
    list.retain(|i| *i != new && all.contains(i));
    list.extend(s.fresh().then_some(new));
    lib::kv_set(db, FRESH, &json!(list))
}

/// 存起來的佇列也換成新的編號。
fn renumber(db: &Connection, ids: &HashMap<i64, i64>) -> Result<()> {
    let all: Vec<(i64, String, Option<String>)> = db.prepare("SELECT id,ids,radio FROM pl_queue").map_err(err)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    for (id, old, radio) in all {
        let Ok(mut l) = serde_json::from_str::<Vec<i64>>(&old) else { continue };
        follow(ids, &mut l);
        let mut seed = radio.as_deref().and_then(|s| Seed::load(&serde_json::from_str(s).ok()?));
        follow_radio(ids, &mut seed, &mut HashMap::new(), &mut []);
        db.execute("UPDATE pl_queue SET ids=?,key=?,radio=? WHERE id=?", params![json!(l).to_string(), key(&l), seed.map(|x| x.json().to_string()), id]).map_err(err)?;
    }
    Ok(())
}

type Kept = (String, Shot, Option<(Seed, String)>);

/// 拿出一份存起來的佇列；已經不在音樂庫裡的歌不放回去。
fn fetch(db: &Connection, id: i64) -> Result<Option<Kept>> {
    let row = db.query_row("SELECT name,ids,idx,pos,radio FROM pl_queue WHERE id=?", [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, f64>(3)?, r.get::<_, Option<String>>(4)?))).optional().map_err(err)?;
    let Some((name, ids, idx, pos, seed)) = row else { return Ok(None) };
    let ids: Vec<i64> = serde_json::from_str(&ids).map_err(|e| e.to_string())?;
    let mut shot = Shot::new(ids, idx, pos, pos > 0.0 && !fresh(db).contains(&id));
    shot.keep(&all_ids(db)?);
    let seed = seed.and_then(|s| Seed::load(&serde_json::from_str(&s).ok()?));
    let radio = match seed { Some(s) => s.title(db)?.map(|t| (s, t)), None => None };
    Ok(Some((name, shot, radio)))
}

fn list(db: &Connection, now: i64) -> Result<Vec<Value>> {
    // 沒有名字的（例如從搜尋結果播的）用停下來的那首歌當名字
    lib::rows(db, "SELECT q.id,q.name,q.n,q.at,t.title FROM pl_queue q LEFT JOIN tracks t ON t.id=json_extract(q.ids,'$['||MAX(q.idx,0)||']') WHERE q.key<>? ORDER BY q.id DESC", vec![now.into()])
}

pub(crate) async fn kept(State(app): State<Ctx>) -> Reply {
    let now = key(&app.player.queue().0);
    ok(app.query(move |db| list(db, now)).await.map_err(internal)?)
}

impl App {
    /// 改動佇列之前叫一次；做完把它交給 `done`。
    pub(crate) fn before(&self, edit: bool) -> Step {
        Step { shot: self.player.shot(), edit, radio: Tuned::of(&lock(&self.radio)), name: lock(&self.past.name).clone() }
    }

    /// 佇列真的變了才記下來。整份換掉的另外存起來，名字換成 `name`。
    pub(crate) fn done(&self, s: Step, name: Option<String>) {
        let now = self.player.queue();
        if let Some(n) = name {
            *lock(&self.past.name) = n;
        }
        if now == (s.shot.ids.clone(), s.shot.index) || s.shot.ids.is_empty() {
            return;
        }
        if !s.edit && s.shot.ids.len() > 1 && key(&now.0) != key(&s.shot.ids) {
            let (n, shot, seed) = (s.name.clone(), s.shot.clone(), s.radio.seed);
            self.db.post(move |db| store(db, &n, &shot, seed));
        }
        {
            let mut l = lock(&self.past.steps);
            l.push(s);
            let over = l.len().saturating_sub(UNDO);
            l.drain(..over);
        }
        self.changed(false);
    }

    /// 有歌換了編號：正在播的、可以復原的、存起來的佇列和電台都跟著換。
    pub(crate) fn renumber(&self, ids: HashMap<i64, i64>) {
        {
            let mut r = lock(&self.radio);
            let r = &mut *r;
            follow_radio(&ids, &mut r.seed, &mut r.why, &mut r.gone);
            self.keep_radio(r);
        }
        for s in lock(&self.past.steps).iter_mut() {
            follow(&ids, &mut s.shot.ids);
            follow_radio(&ids, &mut s.radio.seed, &mut s.radio.why, &mut s.radio.gone);
        }
        self.player.renumber(&ids);
        self.db.post(move |db| renumber(db, &ids));
    }

    pub(crate) fn can_undo(&self) -> bool {
        !lock(&self.past.steps).is_empty()
    }

    pub(crate) async fn undo(self: &std::sync::Arc<Self>) -> Result<()> {
        let Some(mut s) = lock(&self.past.steps).pop() else { return Ok(()) };
        let k = key(&s.shot.ids);
        s.shot.keep(&self.query(all_ids).await?);
        self.db.post(move |db| db.execute("DELETE FROM pl_queue WHERE key=?", [k]).map(drop).map_err(err));
        self.put(&s.shot, s.edit, s.radio, s.name).await
    }

    /// 換回以前的佇列，從停下來的地方接著播；現在這份存起來。不存在時是 `false`。
    pub(crate) async fn switch(self: &std::sync::Arc<Self>, id: i64) -> Result<bool> {
        // 還排著沒寫完的先寫完
        self.db.write(|_| Ok(())).await?;
        let Some((name, shot, radio)) = self.query(move |db| fetch(db, id)).await? else { return Ok(false) };
        if shot.ids.is_empty() {
            return Err("這份佇列的歌都已經不在音樂庫裡".into());
        }
        let s = self.before(false);
        let (seed, title) = radio.map_or((None, String::new()), |(s, t)| (Some(s), t));
        self.put(&shot, false, Tuned { seed, title, why: HashMap::new(), gone: vec![] }, name).await?;
        self.db.post(move |db| db.execute("DELETE FROM pl_queue WHERE id=?", [id]).map(drop).map_err(err));
        self.done(s, None);
        Ok(true)
    }

    async fn put(&self, shot: &Shot, edit: bool, t: Tuned, name: String) -> Result<()> {
        {
            let mut r = lock(&self.radio);
            r.turn += 1;
            (r.seed, r.title, r.why, r.gone) = (t.seed, t.title, t.why, t.gone);
            self.keep_radio(&r);
        }
        *lock(&self.past.name) = name;
        let r = self.player.back(shot, edit).await;
        self.redial();
        r
    }

    /// 佇列的名字：從哪一份清單、專輯、人物、電台來的。
    pub(crate) async fn name_of(self: &std::sync::Arc<Self>, b: &Value) -> String {
        if let Some(s) = Seed::load(b) {
            let name = self.query(move |db| s.title(db)).await.ok().flatten().unwrap_or_default();
            // 清單自己就叫「最愛」的，後面多一個看不見的空格，畫面才分得出來，不會跟著介面的語言翻譯
            return if WHOLE.contains(&name.as_str()) { name + " " } else { name };
        }
        match b["kind"].as_str() { Some("all") => WHOLE[0], Some("liked") => WHOLE[1], Some("recent") => WHOLE[2], _ => "" }.into()
    }
}
