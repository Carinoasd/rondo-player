//! 播放清單、智慧清單、標籤與匯入的網址。手機只拿得到 `shared` 裡的：看與播放；`phone` 裡的要在電腦上另外開。
use crate::brought;
use crate::import::{Books, Hit, Row};
use crate::library as lib;
use crate::playlist::{self as pl, Add, Dup, Ghost};
use crate::remote::Paired;
use crate::rule::{self, Rule};
use crate::server::{bad, error, ids_of, internal, not_found, number, ok, to_int, App, Args, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as Seg, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

type Result<T> = std::result::Result<T, String>;
type Fail<T> = std::result::Result<T, Response>;

/// 匯入檔合計最多這麼大；base64 會再多三分之一。
const FILES: usize = 32 << 20;

pub(crate) fn shared() -> Router<Ctx> {
    Router::new().route("/api/pl", get(lists)).route("/api/pl/{id}", get(list)).route("/api/tags", get(tags)).route("/api/tags/{id}", get(tag))
}

pub(crate) fn local() -> Router<Ctx> {
    Router::new()
        .route("/api/pl", post(create))
        .route("/api/pl/{id}", post(edit))
        .route("/api/pl/{id}/m3u8", get(export))
        .route("/api/pl/later", post(later))
        .route("/api/pl/{id}/dups", get(dups))
        .route("/api/pl/preview", post(preview))
        .route("/api/pl/options", get(options))
        .route("/api/pl/trash", get(trash))
        .route("/api/pl/batch/{id}", post(undo))
        .route("/api/pl/import", post(read).layer(DefaultBodyLimit::max(FILES * 4 / 3 + 4096)))
        .route("/api/pl/import/{job}", post(commit))
        .route("/api/tags", post(make_tag))
        .route("/api/tags/{id}", post(edit_tag))
}

/// 手機在電腦上開了「清單」之後能做的：新增、改名、加歌、拿掉歌、復原、一項一項換順序，以及貼上與撕掉標籤。
/// 刪除整份、整份重排、條件、匯入，和標籤本身的新增、改名、刪除都不行。
pub(crate) fn phone() -> Router<Ctx> {
    Router::new().route("/api/pl", post(phone_create)).route("/api/pl/{id}", post(phone_edit)).route("/api/pl/later", post(phone_later)).route("/api/tags/{id}", post(phone_tag))
}

type Me = Extension<Paired>;

/// 有沒有這個權限，而且帶的欄位都屬於同一種准許的動作；兩種混在一起時只會做一種，所以不收。
fn only(app: &Ctx, me: &Me, b: &Bytes, kinds: &[&[&str]]) -> Fail<()> {
    if !app.remote.can(me.0.0, crate::remote::LISTS) {
        return Err(error(StatusCode::FORBIDDEN, "電腦沒有開放這個權限"));
    }
    match body(b)?.as_object().is_some_and(|m| kinds.iter().any(|keys| m.keys().all(|k| keys.contains(&k.as_str())))) {
        true => Ok(()),
        false => Err(error(StatusCode::FORBIDDEN, "手機不能改這個設定")),
    }
}

async fn phone_create(State(app): State<Ctx>, me: Me, b: Bytes) -> Reply {
    only(&app, &me, &b, &[&["name", "add"]])?;
    create(State(app), b).await
}

async fn phone_edit(State(app): State<Ctx>, me: Me, id: Seg<String>, b: Bytes) -> Reply {
    only(&app, &me, &b, &[&["add", "dup"], &["remove"], &["restore"], &["name"], &["move", "before"]])?;
    edit(State(app), id, b).await
}

async fn phone_later(State(app): State<Ctx>, me: Me, b: Bytes) -> Reply {
    only(&app, &me, &b, &[&["ids", "album", "person", "list", "tag", "kind", "role", "with", "queue"]])?;
    later(State(app), b).await
}

async fn phone_tag(State(app): State<Ctx>, me: Me, id: Seg<String>, b: Bytes) -> Reply {
    only(&app, &me, &b, &[&["kind", "ids", "on"]])?;
    edit_tag(State(app), id, b).await
}

// ---------- 共用 ----------

fn body(b: &Bytes) -> Fail<Value> {
    let b: Value = serde_json::from_slice(b).map_err(bad)?;
    if b.is_object() { Ok(b) } else { Err(bad("JSON")) }
}

fn title(b: &Value) -> Fail<String> {
    b["name"].as_str().and_then(pl::name).ok_or_else(|| bad("name"))
}

fn numbers(v: &Value, k: &str) -> Fail<Vec<i64>> {
    v.as_array().filter(|l| l.len() <= pl::MOST).and_then(|l| l.iter().map(to_int).collect()).ok_or_else(|| bad(k))
}

fn rule_of(v: &Value) -> Fail<Rule> {
    Rule::parse(v).map_err(|e| error(StatusCode::BAD_REQUEST, e))
}

/// 在寫入執行緒做完，再通知每個畫面。`Err` 是可以直接給使用者看的原因。
async fn change<T: Send + 'static>(app: &Ctx, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Fail<T> {
    let out = Arc::new(Mutex::new(None));
    let to = out.clone();
    let r = app.db.write(move |db| {
        *crate::db::lock(&to) = Some(pl::change(db, f)?);
        Ok(())
    }).await;
    r.map_err(|e| error(StatusCode::CONFLICT, e))?;
    app.broadcast(&json!({"type": "pl"}));
    let got = crate::db::lock(&out).take();
    got.ok_or_else(|| internal("沒有結果".into()))
}

/// 清單或標籤裡可以播的歌；不存在時 404。
pub(crate) async fn source(app: &Ctx, b: &Value) -> Fail<Option<Vec<i64>>> {
    let get = |k: &str| b.get(k).map(|v| to_int(v).ok_or_else(|| bad(k))).transpose();
    if b["queue"] == true {
        return Ok(Some(app.player.queue().0));
    }
    let (list, tag) = (get("list")?, get("tag")?);
    if list.is_none() && tag.is_none() {
        return Ok(None);
    }
    let r = app.query(move |db| list.map_or_else(|| pl::tag_tracks(db, tag.unwrap_or_default()), |l| pl::tracks(db, l))).await.map_err(internal)?;
    r.map(Some).ok_or_else(not_found)
}

/// 從清單中間開始播的位置。畫面上的智慧清單可能已經過時（剛聽過就不再符合），點到的那首仍然要播。
pub(crate) async fn start(app: &Ctx, b: &Value, ids: &mut Vec<i64>) -> Fail<Option<usize>> {
    let (Some(list), item, first) = (b.get("list").and_then(to_int), b.get("item").and_then(to_int), b.get("start").and_then(to_int)) else { return Ok(None) };
    if let Some(item) = item {
        if let Some(n) = app.query(move |db| pl::place(db, list, item)).await.map_err(internal)? {
            return Ok(Some(n));
        }
    }
    let Some(first) = first else { return Ok(None) };
    if let Some(n) = ids.iter().position(|i| *i == first) {
        return Ok(Some(n));
    }
    if !app.query(move |db| lib::ids(db, "SELECT id FROM tracks WHERE id=?", vec![first.into()])).await.map_err(internal)?.is_empty() {
        ids.insert(0, first);
    }
    Ok(Some(0))
}

// ---------- 清單 ----------

async fn lists(State(app): State<Ctx>) -> Reply {
    ok(app.query(|db| Ok(json!({"lists": pl::lists(db)?, "tags": pl::tags(db, None)?, "batches": pl::batches(db)?}))).await.map_err(internal)?)
}

async fn list(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    ok(app.query(move |db| pl::view(db, id)).await.map_err(internal)?.ok_or_else(not_found)?)
}

async fn trash(State(app): State<Ctx>) -> Reply {
    ok(app.query(pl::trash).await.map_err(internal)?)
}

/// 新增清單；給了 `rule` 就是智慧清單，給了 `add` 就先放進這些歌。
async fn create(State(app): State<Ctx>, b: Bytes) -> Reply {
    let b = body(&b)?;
    let (name, rule) = (title(&b)?, b.get("rule").map(rule_of).transpose()?);
    let add: Vec<Add> = match b.get("add") {
        Some(a) if rule.is_none() => ids_of(&app, a).await?.into_iter().map(Add::Track).collect(),
        _ => vec![],
    };
    let id = change(&app, move |db| {
        let id = pl::create(db, &name, rule.as_ref(), None)?;
        pl::add(db, id, &add, Dup::All)?;
        Ok(id)
    }).await?;
    ok(json!({"id": id}))
}

async fn edit(State(app): State<Ctx>, Seg(id): Seg<String>, b: Bytes) -> Reply {
    let (id, b) = (number(&id)?, body(&b)?);
    // 復原刪除時清單還是「不存在」的狀態，不能先檢查
    if let Some(on) = b["delete"].as_bool() {
        change(&app, move |db| pl::delete(db, id, on)).await?;
        return ok(json!({"ok": true}));
    }
    let (_, smart) = app.query(move |db| pl::head(db, id)).await.map_err(internal)?.ok_or_else(not_found)?;
    if b.get("name").is_some() {
        let name = title(&b)?;
        change(&app, move |db| pl::rename(db, id, &name)).await?;
    } else if let (Some(r), true) = (b.get("rule"), smart.is_some()) {
        let r = rule_of(r)?;
        change(&app, move |db| pl::set_rule(db, id, &r)).await?;
    } else if smart.is_some() {
        return Err(bad("智慧清單的內容由條件決定"));
    } else if let Some(a) = b.get("add") {
        let ids: Vec<Add> = ids_of(&app, a).await?.into_iter().map(Add::Track).collect();
        let (n, dup) = (ids.len(), match b["dup"].as_str() { Some("skip") => Dup::Skip, Some("all") => Dup::All, None => Dup::Ask, _ => return Err(bad("dup")) });
        let r = change(&app, move |db| pl::add(db, id, &ids, dup)).await?;
        return ok(json!({"added": r.added, "dups": r.dups, "of": n}));
    } else if let Some(v) = b.get("remove").or(b.get("restore")) {
        let (items, on) = (numbers(v, "items")?, b.get("remove").is_some());
        change(&app, move |db| pl::remove(db, id, &items, on)).await?;
    } else if let Some(by) = b.get("sort") {
        let (by, desc) = (by.as_str().ok_or_else(|| bad("sort"))?.to_string(), b["desc"] == true);
        let old = change(&app, move |db| pl::sort(db, id, &by, desc)).await?;
        return ok(json!({"old": old}));
    } else if let Some(v) = b.get("order") {
        let order = numbers(v, "order")?;
        change(&app, move |db| pl::arrange(db, id, &order)).await?;
    } else if let Some(v) = b.get("move") {
        let (items, before) = (numbers(v, "move")?, Some(&b["before"]).filter(|v| !v.is_null()).map(|v| to_int(v).ok_or_else(|| bad("before"))).transpose()?);
        change(&app, move |db| pl::reorder(db, id, &items, before)).await?;
    } else {
        return Err(bad("動作"));
    }
    ok(json!({"ok": true}))
}

async fn dups(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    ok(app.query(move |db| pl::dups(db, id)).await.map_err(internal)?)
}

async fn later(State(app): State<Ctx>, b: Bytes) -> Reply {
    let ids = ids_of(&app, &body(&b)?).await?;
    let name = app.said("稍後播放");
    let r = change(&app, move |db| pl::later(db, &ids, &name)).await?;
    ok(json!({"added": r.added, "dups": r.dups}))
}

async fn preview(State(app): State<Ctx>, b: Bytes) -> Reply {
    let r = rule_of(&body(&b)?)?;
    ok(app.query(move |db| pl::preview(db, &r)).await.map_err(internal)?)
}

async fn options(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let text = |k: &str| q.get(k).map(|s| s.chars().take(200).collect::<String>()).unwrap_or_default();
    let (f, q) = (text("f"), text("q"));
    ok(app.query(move |db| rule::options(db, &f, &q)).await.map_err(internal)?)
}

async fn export(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    let (name, text) = app.query(move |db| pl::m3u(db, id)).await.map_err(internal)?.ok_or_else(not_found)?;
    let file: String = name.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let file = crate::ext::net::enc(&format!("{}.m3u8", file.trim_end_matches(['.', ' '])));
    Ok(([(header::CONTENT_TYPE, "audio/x-mpegurl; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"playlist.m3u8\"; filename*=UTF-8''{file}"))], text).into_response())
}

// ---------- 標籤 ----------

async fn tags(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let on = match (q.get("kind"), q.get("id")) {
        (Some(k), Some(id)) => Some((kind(k)?, number(id)?)),
        _ => None,
    };
    ok(app.query(move |db| pl::tags(db, on)).await.map_err(internal)?)
}

fn kind(k: &str) -> Fail<&'static str> {
    pl::KINDS.into_iter().find(|x| *x == k).ok_or_else(|| bad("kind"))
}

async fn tag(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    ok(app.query(move |db| pl::tag_view(db, id)).await.map_err(internal)?.ok_or_else(not_found)?)
}

type Target = (&'static str, Vec<i64>, bool);

/// 要加上或拿掉標籤的對象；沒有給就沒有。
fn target(b: &Value) -> Fail<Option<Target>> {
    let Some(k) = b.get("kind") else { return Ok(None) };
    Ok(Some((kind(k.as_str().unwrap_or_default())?, numbers(&b["ids"], "ids")?, b["on"].as_bool().unwrap_or(true))))
}

async fn make_tag(State(app): State<Ctx>, b: Bytes) -> Reply {
    let b = body(&b)?;
    let (name, to) = (title(&b)?, target(&b)?);
    let id = change(&app, move |db| {
        let id = pl::make_tag(db, &name)?;
        if let Some((k, ids, on)) = to {
            pl::set_tag(db, id, k, &ids, on)?;
        }
        Ok(id)
    }).await?;
    ok(json!({"id": id}))
}

async fn edit_tag(State(app): State<Ctx>, Seg(id): Seg<String>, b: Bytes) -> Reply {
    let (id, b) = (number(&id)?, body(&b)?);
    if let Some(on) = b["delete"].as_bool() {
        change(&app, move |db| pl::delete_tag(db, id, on)).await?;
        return ok(json!({"ok": true}));
    }
    app.query(move |db| pl::tag_name(db, id)).await.map_err(internal)?.ok_or_else(not_found)?;
    if let Some((k, ids, on)) = target(&b)? {
        change(&app, move |db| pl::set_tag(db, id, k, &ids, on)).await?;
    } else {
        let name = title(&b)?;
        change(&app, move |db| pl::rename_tag(db, id, &name)).await?;
    }
    ok(json!({"ok": true}))
}

// ---------- 匯入 ----------

struct Plan {
    title: String,
    rows: Vec<(Row, Hit)>,
}

/// 一次預覽。
struct Job {
    id: i64,
    plans: Vec<Plan>,
    /// 預覽裡每個曲目編號那時的檔案；之後掃描過，編號可能已經換成別首歌，要照檔案重新對應
    paths: HashMap<i64, String>,
}

/// 匯入成什麼。
enum To {
    List(String),
    Likes,
    Plays,
    Tag(String),
}

/// 讀過、還沒決定要不要匯入的檔案。只留最近幾次，關掉視窗就不會一直占著記憶體。
#[derive(Default)]
pub(crate) struct Imports(Mutex<Jobs>);

#[derive(Default)]
struct Jobs {
    last: i64,
    open: VecDeque<Job>,
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => return None };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// 讀檔並比對，只預覽，不改任何東西。掃描還沒完時不收：還沒讀到的歌會當成找不到，最愛、次數與標籤之後也不會補上。
async fn read(State(app): State<Ctx>, b: Bytes) -> Reply {
    if app.scanning() {
        return Err(error(StatusCode::CONFLICT, "掃描進行中，完成後再匯入"));
    }
    let b = body(&b)?;
    let files: Vec<(String, Vec<u8>)> = b["files"].as_array().filter(|l| (1..=100).contains(&l.len())).and_then(|l| {
        l.iter().map(|f| Some((f["name"].as_str()?.chars().take(400).collect(), base64(f["data"].as_str()?)?))).collect()
    }).ok_or_else(|| bad("files"))?;
    let (plans, paths, shown) = app.query(move |db| {
        let books = Books::load(db)?;
        let (mut plans, mut shown) = (vec![], vec![]);
        let mut read: Vec<(String, Result<crate::import::File>)> = files.into_iter().map(|(name, data)| { let f = crate::import::read(&name, &data, &books); (name, f) }).collect();
        // 同一份清單的 CSV 與 Excel 合成一份，次數才不會算兩次
        let mut i = 0;
        while i < read.len() {
            let (from, mut rest) = (read[i].0.clone(), (0..read.len()).filter(|j| *j != i).collect::<Vec<_>>().into_iter());
            let to = rest.find(|j| match read.get_disjoint_mut([*j, i]) { Ok([(_, Ok(a)), (_, Ok(b))]) => crate::import::join(a, b), _ => false });
            match to {
                Some(j) => { read[j].0 += &format!("、{from}"); drop(read.remove(i)); }
                None => i += 1,
            }
        }
        for (name, file) in read {
            match file {
                Err(e) => shown.push(json!({"file": name, "error": e})),
                Ok(f) => {
                    let rows: Vec<(Row, Hit)> = f.rows.into_iter().map(|r| { let h = books.find(&r); (r, h) }).collect();
                    // 同一張專輯裡同名的幾首都在，只是先後不確定：先照排好的，讓人可以換
                    let mut twins: HashMap<(&str, &str), Vec<i64>> = HashMap::new();
                    for (r, h) in rows.iter().filter(|x| x.0.twin) {
                        if let Hit::Sure(id) = h {
                            let l = twins.entry((&r.title, &r.album)).or_default();
                            if !l.contains(id) {
                                l.push(*id);
                            }
                        }
                    }
                    shown.push(json!({"file": name, "plan": plans.len(), "format": f.format, "name": pl::name(&f.title).unwrap_or(name.clone()), "rows": rows.iter().map(|(r, h)| row(r, h, twins.get(&(r.title.as_str(), r.album.as_str())).filter(|l| r.twin && l.len() > 1))).collect::<Vec<_>>()}));
                    plans.push(Plan { title: name, rows });
                }
            }
        }
        let mut paths = HashMap::new();
        let mut path = db.prepare("SELECT path FROM files WHERE id=?").map_err(|e| e.to_string())?;
        for (_, h) in plans.iter().flat_map(|p: &Plan| &p.rows) {
            for id in ids(h) {
                if let std::collections::hash_map::Entry::Vacant(e) = paths.entry(*id) {
                    e.insert(path.query_row([id], |r| r.get(0)).map_err(|e| e.to_string())?);
                }
            }
        }
        drop(path);
        Ok((plans, paths, shown))
    }).await.map_err(internal)?;
    let job = {
        let mut m = crate::db::lock(&app.imports.0);
        m.last += 1;
        let id = m.last;
        m.open.push_back(Job { id, plans, paths });
        if m.open.len() > 3 {
            m.open.pop_front();
        }
        id
    };
    ok(json!({"job": job, "files": shown}))
}

fn ids(h: &Hit) -> &[i64] {
    match h { Hit::Sure(id) => std::slice::from_ref(id), Hit::Maybe(l) => l, Hit::None => &[] }
}

/// 預覽的一列：`id` 是確定的，`options` 讓人選；`guess` 是先後不確定的同名歌，沒有改就用它。
fn row(r: &Row, h: &Hit, twins: Option<&Vec<i64>>) -> Value {
    let mut v = json!({"title": r.title, "artist": if r.artist.is_empty() { &r.album_artist } else { &r.artist }, "album": r.album});
    match h {
        Hit::Sure(id) => match twins {
            Some(l) => (v["guess"], v["options"], v["disc"], v["no"]) = (json!(id), json!(l), json!(r.disc), json!(r.no)),
            None => v["id"] = json!(id),
        },
        Hit::Maybe(l) => v["options"] = json!(l),
        Hit::None => {}
    }
    v
}

/// 確定匯入：`files` 裡每一項是 { plan, to, name, picks: { 第幾列: 曲目編號 }, keep }；`to` 是 list（預設）、likes、plays、tag。沒選的不確定項目和找不到的一樣處理。
async fn commit(State(app): State<Ctx>, Seg(job): Seg<String>, b: Bytes) -> Reply {
    let (job, b) = (number(&job)?, body(&b)?);
    let Job { plans, paths, .. } = {
        let mut m = crate::db::lock(&app.imports.0);
        // 先拿走，連按兩次也只會匯入一次
        let at = m.open.iter().position(|x| x.id == job);
        at.and_then(|i| m.open.remove(i))
    }.ok_or_else(|| error(StatusCode::NOT_FOUND, "預覽已經過期，請重新選擇檔案"))?;
    type Songs = Vec<(Option<i64>, Option<Ghost>)>;
    let mut make: Vec<(u64, To, Songs)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for f in b["files"].as_array().ok_or_else(|| bad("files"))? {
        let plan = f["plan"].as_u64().and_then(|i| plans.get(i as usize)).ok_or_else(|| bad("plan"))?;
        let keep = f["keep"].as_bool().unwrap_or(true);
        // 同一個檔案寫了好幾首的是整軌：記路徑的話，留著的每一首都會變成第一首
        let mut titles: HashMap<&str, &str> = HashMap::new();
        let image: HashSet<&str> = plan.rows.iter().filter(|(r, _)| r.start.is_some() || *titles.entry(&r.path).or_insert(&r.title) != r.title).map(|(r, _)| r.path.as_str()).collect();
        let mut out = Vec::with_capacity(plan.rows.len());
        for (i, (r, h)) in plan.rows.iter().enumerate() {
            let pick = f["picks"].get(i.to_string()).and_then(to_int);
            let id = match (pick, h) { (Some(p), _) => (p > 0).then_some(p), (None, Hit::Sure(id)) => Some(*id), _ => None };
            let ghost = (keep && !(r.title.is_empty() && r.path.is_empty())).then(|| Ghost {
                path: if image.contains(r.path.as_str()) { String::new() } else { r.path.clone() }, title: r.title.clone(), artist: if r.artist.is_empty() { r.album_artist.clone() } else { r.artist.clone() }, album: r.album.clone(), disc: r.disc, no: r.no, dur: r.dur,
                not: if pick == Some(0) { ids(h).iter().filter_map(|i| paths.get(i).cloned()).collect() } else { vec![] },
            });
            out.push((id, ghost));
        }
        files.push(plan.title.clone());
        make.push((f["plan"].as_u64().unwrap_or_default(), match f["to"].as_str() { None | Some("list") => To::List(title(f)?), Some("likes") => To::Likes, Some("plays") => To::Plays, Some("tag") => To::Tag(title(f)?), _ => return Err(bad("to")) }, out));
    }
    if make.is_empty() {
        return Err(bad("files"));
    }
    let what = pl::name(&files.join("、")).unwrap_or_else(|| "匯入".into());
    let more = make.iter().any(|m| !matches!(m.1, To::List(_)));
    if more {
        // 一次會改很多：先留一份可以還原的
        let me = app.clone();
        tokio::task::spawn_blocking(move || crate::backup::make(me.data(), &me.data().join("backups"), crate::backup::Kind::Before)).await.map_err(|e| internal(e.to_string()))?
            .map_err(|e| error(StatusCode::CONFLICT, format!("備份失敗，沒有匯入：{e}")))?;
    }
    let done = change(&app, move |db| {
        let batch = pl::batch(db, &what)?;
        let (mut lists, mut likes, mut tagged, mut heard) = (Vec::new(), 0, 0, Vec::new());
        // 同一個檔案匯到好幾個地方的，找不到的只算一次
        let mut lost: HashMap<u64, usize> = HashMap::new();
        for (plan, to, rows) in make {
            let all = rows.len();
            // 預覽之後音樂庫可能更新過，用檔案找回現在的編號
            let mut now = Vec::with_capacity(all);
            for (id, ghost) in rows {
                match (match id { Some(id) => still(db, id, paths.get(&id))?, None => None }, ghost) {
                    (Some(id), _) => now.push(Add::Track(id)),
                    (None, Some(g)) => now.push(Add::Ghost(g)),
                    _ => {}
                }
            }
            let ids: Vec<i64> = now.iter().filter_map(|a| if let Add::Track(id) = a { Some(*id) } else { None }).collect();
            let n = lost.entry(plan).or_default();
            *n = (*n).max(all - ids.len());
            match to {
                To::List(name) => {
                    let id = pl::create(db, &name, None, Some(batch))?;
                    pl::add(db, id, &now, Dup::All)?;
                    lists.push(id);
                }
                To::Likes => likes += brought::likes(db, batch, &ids)?,
                To::Tag(name) => tagged += brought::tag(db, batch, &name, &ids)?,
                To::Plays => heard.extend(ids),
            }
        }
        // 分成幾個檔案匯出的，加在一起才是總次數
        let plays = brought::plays(db, batch, &heard)?;
        Ok(json!({"batch": batch, "lists": lists, "likes": likes, "tagged": tagged, "plays": plays, "missing": lost.into_values().sum::<usize>()}))
    }).await?;
    if more {
        app.brought();
    }
    ok(done)
}

fn still(db: &Connection, id: i64, path: Option<&String>) -> Result<Option<i64>> {
    use rusqlite::OptionalExtension;
    let Some(path) = path else { return Ok(Some(id)) };
    db.prepare_cached("SELECT id FROM tracks WHERE id=(SELECT id FROM files WHERE path=?)").and_then(|mut q| q.query_row([path], |r| r.get(0)).optional()).map_err(|e| e.to_string())
}

async fn undo(State(app): State<Ctx>, Seg(id): Seg<String>, b: Bytes) -> Reply {
    let (id, on) = (number(&id)?, body(&b)?["undo"].as_bool().ok_or_else(|| bad("undo"))?);
    let n = change(&app, move |db| pl::undo(db, id, on)).await?;
    app.brought();
    ok(json!({"lists": n}))
}

impl App {
    /// 掃描完、以及啟動時：把移動過的檔案接回清單與標籤。失敗不影響掃描本身。
    pub(crate) fn relink(&self, db: &Connection) {
        match pl::relink(db) {
            Ok(0) => {}
            Ok(n) => crate::log(&format!("清單與標籤裡有 {n} 首歌換了位置，已經接上")),
            Err(e) => crate::log(&format!("整理清單失敗：{e}")),
        }
        self.broadcast(&json!({"type": "pl"}));
    }
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn reads_base64() {
        assert_eq!(base64("5puyIDE=").unwrap(), "曲 1".as_bytes());
        assert_eq!(base64("").unwrap(), b"");
        assert!(base64("a b").is_none() && base64("a=b").is_none());
    }
}
