//! 從 `files` 的 tag 與使用者的更正推導出專輯、曲目、人物。
//!
//! 可以整個重建，也可以只重做有變動的專輯；兩種做法用同一組函式，結果必須相同（測試會比對）。
use crate::edit::{self, Edits, Fields};
use crate::library::{self as lib, load_tags, normpath, Result, ROLES};
use crate::names::{self, Credit};
use crate::tags;
use crate::text::{digits, norm, S};
use crate::undo::DUE;
use rayon::prelude::*;
use regex::Regex;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 出現最多次的一個；次數相同時取先出現的。
fn most_common<T: std::hash::Hash + Eq + Clone>(items: impl Iterator<Item = T>) -> Option<(T, usize)> {
    let (mut at, mut list): (HashMap<T, usize>, Vec<(T, usize)>) = Default::default();
    for x in items {
        let i = *at.entry(x.clone()).or_insert_with(|| {
            list.push((x, 0));
            list.len() - 1
        });
        list[i].1 += 1;
    }
    list.into_iter().rev().max_by_key(|x| x.1)
}

pub(crate) fn list<'a>(t: &'a Map<String, Value>, k: &str) -> Vec<&'a str> {
    match t.get(k) {
        Some(Value::Array(v)) => v.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(s)) => vec![s],
        _ => Vec::new(),
    }
}

pub(crate) struct Item {
    pub id: i64,
    pub path: String,
    added: f64,
    pub tags: Map<String, Value>,
    pub title: String,
    /// 演出者的文字，與搜尋用的文字
    artist: (String, String),
    folder: String,
    base: String,
    group: String,
    disc: i64,
    /// 使用者把它併進別張專輯（見 `tidy.rs`）
    joined: bool,
    pub credits: Vec<(&'static str, Vec<Credit>)>,
}

static DISC_DIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)^(?:disc|disk|cd)[{S}._-]*(\d{{1,4}})\b")).expect("內建的規則"));

/// 專輯的資料夾：每片碟各放一個資料夾的，看外面那一層。
pub(crate) fn home(path: &str) -> &str {
    let cut = |p: &str| p.rfind(std::path::MAIN_SEPARATOR).unwrap_or(0);
    let dir = &path[..cut(path)];
    let at = cut(dir);
    if DISC_DIR.is_match(dir[at..].trim_start_matches(std::path::MAIN_SEPARATOR)) { &dir[..at] } else { dir }
}

/// 拆過的人名。同一位歌手、作曲家在音樂庫裡會寫很多次。
#[derive(Default)]
struct Read(RwLock<HashMap<Written, Arc<Vec<Credit>>>>);

/// 標籤寫的，以及是不是演出者。
type Written = (bool, Vec<String>);

/// 一種寫法：是不是自己的名字、幾次、第幾個出現。
type Used = (bool, i64, i64);

impl Read {
    fn parse(&self, values: &[&str], singer: bool) -> Vec<Credit> {
        let k = (singer, values.iter().map(|x| x.to_string()).collect());
        let had = self.0.read().unwrap_or_else(|e| e.into_inner()).get(&k).cloned();
        had.unwrap_or_else(|| {
            let new = Arc::new(names::parse(values, singer));
            self.0.write().unwrap_or_else(|e| e.into_inner()).insert(k, new.clone());
            new
        }).to_vec()
    }
}

impl Item {
    fn new(id: i64, path: String, tags: &str, added: f64, roots: &[String], edits: &Edits) -> Self {
        Self::by(id, path, tags, added, roots, edits, |v, singer| names::parse(v, singer))
    }

    /// 建索引用的：只留再用到的幾欄，五萬首的其他欄位要佔一百多 MB。
    fn all(rows: Vec<Row>, roots: &[String], edits: &Edits) -> Vec<Self> {
        let read = Read::default();
        rows.into_par_iter().map(|(id, path, tags, added)| {
            let mut x = Self::by(id, path, &tags, added, roots, edits, |v, singer| read.parse(v, singer));
            x.tags.retain(|k, _| matches!(k.as_str(), "albumartist" | "artist" | "label" | "catalog" | "year" | "track" | "dur" | "rate" | "bits"));
            x
        }).collect()
    }

    fn cast(&self) -> impl Iterator<Item = (&'static str, &Credit)> {
        self.credits.iter().flat_map(|(role, list)| list.iter().map(move |c| (*role, c)))
    }

    fn by(id: i64, path: String, tags: &str, added: f64, roots: &[String], edits: &Edits, parse: impl Fn(&[&str], bool) -> Vec<Credit>) -> Self {
        static DISC_TAIL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(r"(?i)[{S}\[(（_-]*(?:disc|disk|cd)[{S}._-]*\d{{1,2}}[{S}]*[\])）]?[{S}]*$")).expect("內建的規則")
        });
        let fix = edits.track(&path);
        let mut t = load_tags(tags);
        tags::sane(&mut t);
        for k in ["title", "album", "year", "genre", "track", "disc"] {
            if let Some(v) = fix.and_then(|f| f.get(k)) {
                t.insert(k.into(), v.clone());
            }
        }
        let p = Path::new(&path);
        let show = |p: Option<&Path>| p.map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
        let name = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut folder = show(p.parent());
        let mut disc = t.get("disc").and_then(Value::as_i64);
        if let Some(m) = DISC_DIR.captures(&name(&folder)).filter(|_| !roots.contains(&folder)) {
            if !fix.is_some_and(|f| f.contains_key("disc")) {
                disc = digits(&m[1]);
            }
            folder = show(Path::new(&folder).parent());
        }
        let album = t.get("album").and_then(Value::as_str).filter(|a| !a.is_empty()).map_or_else(|| name(&folder), str::to_string);
        let base = match DISC_TAIL.replace(&album, "") {
            b if b.is_empty() => album.clone(),
            b => b.into_owned(),
        };
        let title = t.get("title").and_then(Value::as_str).map_or_else(|| show(p.file_stem().map(Path::new)), str::to_string);
        let mut artist = (list(&t, "artist").join(", "), list(&t, "artist").join(" "));
        let credits = ROLES.iter().map(|r| {
            let set = fix.and_then(|f| f.get(*r));
            let all = set.map_or_else(|| parse(&list(&t, r), *r == "artist"), edit::credits);
            if *r == "artist" {
                if set.is_some() {
                    artist = (edit::joined(&all), edit::joined(&all));
                }
                artist = (edits.text(fix, std::mem::take(&mut artist.0), &all), edits.text(fix, std::mem::take(&mut artist.1), &all));
            }
            (*r, edits.cast(fix, all))
        }).collect();
        let into = fix.and_then(|f| f.get("into"));
        let (home, at) = (into.and_then(|v| v["key"].as_str()), into.and_then(|v| v["disc"].as_i64()));
        let disc = if home.is_some() && at.is_some() && !fix.is_some_and(|f| f.contains_key("disc")) { at } else { disc };
        Item { id, group: home.map_or_else(|| format!("{folder}|{}", norm(&base)).to_lowercase(), str::to_string), joined: home.is_some(), disc: disc.filter(|d| *d != 0).unwrap_or(1),
               path, added, title, artist, folder, base, credits, tags: t }
    }
}

/// 一張專輯從各首的 tag 看出來的資料，還沒套用專輯本身的更正。
pub(crate) struct Head {
    pub title: String,
    /// 演出者原本的文字；空的就是群星
    text: String,
    pub who: Vec<Credit>,
    pub year: Option<i64>,
    pub label: Option<String>,
    pub catalog: Option<String>,
}

/// 專輯的名稱與資料夾看哪一首：使用者合成一張的看第一片。
fn lead<'a>(items: &[&'a Item]) -> Option<&'a Item> {
    if items.iter().any(|x| x.joined) { items.iter().min_by_key(|x| x.disc).copied() } else { items.last().copied() }
}

impl Head {
    pub fn of(items: &[&Item]) -> Self {
        let joined = |k: &'static str| most_common(items.iter().map(move |x| list(&x.tags, k)).filter(|v| !v.is_empty()).map(|v| v.join(" , ")));
        let mut text = joined("albumartist").map(|x| x.0).unwrap_or_default();
        let mut who = names::parse(&[&text], true);
        if who.is_empty() {
            if let Some((top, _)) = joined("artist").filter(|(_, n)| *n as f64 >= items.len() as f64 * 0.6) {
                who = names::parse(&[&top], true);
                text = top;
            }
        }
        let first = |k: &str| items.iter().filter_map(|x| x.tags.get(k)?.as_str()).find(|s| !s.is_empty()).map(str::to_string);
        let year = most_common(items.iter().filter_map(|x| x.tags.get("year")?.as_i64()).filter(|y| *y != 0)).map(|x| x.0);
        let title = lead(items).map(|x| x.base.clone()).unwrap_or_default();
        Head { title, text: if who.is_empty() { String::new() } else { text.replace(" , ", ", ") }, who, year, label: first("label"), catalog: first("catalog") }
    }

    fn fix(mut self, f: Option<&Fields>, edits: &Edits) -> Self {
        let text = |k: &str| f.and_then(|f| f.get(k)?.as_str()).map(|s| Some(s.to_string()).filter(|s| !s.is_empty()));
        if let Some(Some(t)) = text("title") {
            self.title = t;
        }
        if let Some(l) = text("label") {
            self.label = l;
        }
        if let Some(c) = text("catalog") {
            self.catalog = c;
        }
        if let Some(y) = f.and_then(|f| f.get("year")?.as_i64()) {
            self.year = Some(y).filter(|y| *y != 0);
        }
        if let Some(v) = f.and_then(|f| f.get("artist")) {
            self.who = edit::credits(v);
            self.text = edit::joined(&self.who);
        }
        self.text = edits.text(f, self.text, &self.who);
        self.who = edits.cast(f, self.who);
        if self.who.is_empty() {
            self.text = "Various Artists".into();
        }
        self
    }
}

type Row = (i64, String, String, f64);

fn load(db: &Connection, cond: &str, arg: Option<i64>) -> rusqlite::Result<Vec<Row>> {
    let sql = format!("SELECT f.id,f.path,f.tags,f.added FROM files f WHERE {cond} ORDER BY f.id");
    let mut q = db.prepare_cached(&sql)?;
    let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default(), r.get::<_, Option<f64>>(3)?.unwrap_or(0.0)));
    match arg {
        Some(a) => q.query_map([a], row)?.collect(),
        None => q.query_map([], row)?.collect(),
    }
}

/// 原本的一個名字現在是誰，以及那個名字裡寫著的每一個人（見 `renamed::Renamed`）。
pub(crate) type Was = (String, Vec<Credit>);

/// `text` 是 `now` 的哪一個人：以前團名、角色與括號會連成一個名字。`role` 是看角色，不是看人。
fn inside(text: &str, now: &[Credit], role: bool) -> Option<Was> {
    let hits: Vec<&str> = now.iter().filter_map(|n| if role { n.character.as_deref() } else { Some(&n.name) }).filter(|n| !n.is_empty() && text.contains(n)).collect();
    // 「葵」不能認成「手嶌葵」裡面的那個字
    let hits: Vec<&str> = hits.iter().copied().filter(|n| !hits.iter().any(|m| m != n && m.contains(n))).collect();
    // 「μ's [絢瀬絵里(CV.南條愛乃)]」說的是南條愛乃，不是整團；寫了好幾位聲優的才是那一團
    let mut voices: Vec<&str> = hits.iter().copied().filter(|x| now.iter().any(|n| n.name == *x && n.character.is_some())).collect();
    voices.dedup();
    let name = if voices.len() == 1 { voices[0] } else { hits.first()? };
    let rest = text.replacen(name, "\n", 1);
    let has = |x: &str| !x.is_empty() && rest.contains(x);
    let all = now.iter().filter(|n| !role && n.name == name || has(&n.name)).map(|n| Credit { name: n.name.clone(), character: n.character.clone().filter(|c| has(c)) }).collect();
    Some((name.to_string(), all))
}

/// tag 裡的每一個人與角色：鍵、寫法。不看更正。另一份是以前連著團名與括號當成一個名字的，是現在的哪一個人。
pub(crate) fn named(db: &Connection) -> rusqlite::Result<(BTreeMap<String, String>, BTreeMap<String, Was>)> {
    let who = |(_, _, tags, _): Row| {
        let t = load_tags(&tags);
        let (mut all, mut odd) = (Vec::new(), Vec::new());
        for r in ROLES.iter().chain(&["albumartist"]) {
            let (v, singer) = (list(&t, r), matches!(*r, "artist" | "albumartist"));
            let now = names::parse(&v, singer);
            // 沒寫 CV 的不會不同，不必拆兩次
            let old = if v.iter().any(|x| x.contains(['v', 'V'])) { names::before(&v, singer) } else { Vec::new() };
            for (text, role) in old.into_iter().flat_map(|c| [(Some(c.name), false), (c.character, true)]) {
                odd.extend(text.and_then(|x| Some((names::key(&x), inside(&x, &now, role)?))));
            }
            all.extend(now.into_iter().flat_map(|c| [Some(c.name), c.character]).flatten().map(|n| (names::key(&n), n)));
        }
        (all, odd)
    };
    let (all, odd): (Vec<_>, Vec<_>) = load(db, "1", None)?.into_par_iter().map(who).unzip();
    Ok((all.into_iter().flatten().collect(), odd.into_iter().flatten().collect()))
}

/// 認錯編碼時（`old`）寫的每一個人，重讀之後（`new`）是誰。分不出來的不列。
pub(crate) fn again(old: &str, new: &str) -> Vec<(String, Was)> {
    let tags = |s: &str| { let mut t = load_tags(s); tags::sane(&mut t); t };
    let (old, new) = (tags(old), tags(new));
    let mut out = Vec::new();
    for r in ROLES.iter().chain(&["albumartist"]) {
        let (old, new, singer) = (list(&old, r), list(&new, r), matches!(*r, "artist" | "albumartist"));
        // 一個值一個值對；個數不同時整欄一起看
        let size = if old.len() == new.len() { 1 } else { old.len().max(new.len()) };
        for (old, new) in old.chunks(size).zip(new.chunks(size)) {
            let (was, now) = (names::parse(old, singer), names::parse(new, singer));
            let one = if was.len() == now.len() { None } else { Some(names::before(new, singer)) };
            // 亂碼裡看不出【】與全形的冒號，「角色【CV：聲優】」和 0.8.0 一樣是一整個名字。0.8.0 也拆得開的不知道是說誰
            if one.as_ref().is_some_and(|x| was.len() != 1 || x.len() != 1) {
                continue;
            }
            for (a, z) in was.iter().zip(one.as_ref().unwrap_or(&now)) {
                let role = |c: &Credit| c.character.clone().filter(|x| !x.is_empty());
                match (role(a), role(z)) {
                    (None, Some(ch)) => out.extend(inside(&format!("{ch}({})", z.name), &now, false).map(|w| (a.name.clone(), w))),
                    (Some(_), None) => {}
                    (a2, z2) => {
                        out.extend(inside(&z.name, &now, false).map(|w| (a.name.clone(), w)));
                        out.extend(a2.zip(z2).and_then(|(a, z)| Some((a, inside(&z, &now, true)?))));
                    }
                }
            }
        }
    }
    out
}

/// 這些 tag 在畫面上會是什麼歌名與演出者。
pub(crate) fn shown(id: i64, path: &str, tags: &str, edits: &Edits) -> (String, String) {
    let x = Item::new(id, path.into(), tags, 0.0, &[], edits);
    (x.title, x.artist.0)
}

/// 這些 tag 依序寫了哪些人、在哪一張專輯（鍵與名稱），不含更正。
pub(crate) fn plain(path: &str, tags: &str) -> (Vec<String>, String, String) {
    let x = Item::new(0, path.into(), tags, 0.0, &[], &Edits::default());
    (x.credits.into_iter().flat_map(|c| c.1).flat_map(|c| [Some(c.name), c.character]).flatten().collect(), x.group, x.base)
}

/// tag 原本的內容，不含更正。
pub(crate) fn raw(db: &Connection, cond: &str, id: i64, roots: &[String]) -> Result<Vec<Item>> {
    let roots: Vec<String> = roots.iter().map(|r| normpath(r)).collect();
    Ok(load(db, cond, Some(id)).map_err(err)?.into_iter().map(|(id, path, tags, added)| Item::new(id, path, &tags, added, &roots, &Edits::default())).collect())
}

/// 這些專輯的每一首，照現在的更正該在哪張的第幾片：（歌, 目前的專輯, 專輯的鍵, 第幾片）。
pub(crate) fn groups(db: &Connection, albums: &HashSet<i64>, roots: &[String]) -> Result<Vec<(i64, i64, String, i64)>> {
    let roots: Vec<String> = roots.iter().map(|r| normpath(r)).collect();
    let run = || -> rusqlite::Result<Vec<(i64, i64, String, i64)>> {
        put_ids(db, "i_album", albums.iter().copied())?;
        let edits = Edits::load(db)?;
        let at: HashMap<i64, i64> = db.prepare("SELECT id,album_id FROM tracks WHERE album_id IN (SELECT id FROM i_album)")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let rows = load(db, "f.id IN (SELECT id FROM tracks WHERE album_id IN (SELECT id FROM i_album))", None)?;
        Ok(rows.into_par_iter().map(|(id, path, tags, added)| {
            let x = Item::new(id, path, &tags, added, &roots, &edits);
            (id, at[&id], x.group, x.disc)
        }).collect())
    };
    run().map_err(err)
}

/// 依專輯分組；組與組、組內的順序都照檔案編號。
fn grouped(items: &[Item]) -> Vec<Vec<&Item>> {
    let (mut at, mut groups): (HashMap<&str, usize>, Vec<Vec<&Item>>) = Default::default();
    for x in items {
        let i = *at.entry(&x.group).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push(x);
    }
    groups
}

/// 人物編號。`own` 是用自己的名字出現，不是從別人併過來的寫法。
struct People<'a> {
    edits: &'a Edits,
    ids: HashMap<String, i64>,
    /// 看過的寫法：是誰、是不是自己的名字
    met: HashMap<String, (i64, bool)>,
    touched: HashSet<i64>,
    /// 這張專輯裡的寫法：（人, 寫法）→（自己的, 次數, 第幾個出現）
    spell: HashMap<(i64, String), Used>,
    /// 只是核對（見 `right`）：少了誰就是不對，不加進去
    fixed: bool,
}

impl People<'_> {
    fn person(&mut self, db: &Connection, name: &str) -> rusqlite::Result<i64> {
        let (id, own) = match self.met.get(name) {
            Some(x) => *x,
            None => {
                let x = self.find(db, name)?;
                self.met.insert(name.into(), x);
                x
            }
        };
        let n = self.spell.len() as i64;
        self.spell.entry((id, name.into())).or_insert((own, 0, n)).1 += 1;
        Ok(id)
    }

    fn find(&mut self, db: &Connection, name: &str) -> rusqlite::Result<(i64, bool)> {
        let k = names::key(name);
        let to = self.edits.target(&k);
        let (key, first) = to.unwrap_or((&k, name));
        let id = match self.ids.get(key) {
            Some(id) => *id,
            None if self.fixed => return Err(rusqlite::Error::QueryReturnedNoRows),
            None => {
                let old: Option<i64> = db.prepare_cached("SELECT id FROM people WHERE key=?")?.query_row([key], |r| r.get(0)).optional()?;
                let id = match old {
                    Some(id) => id,
                    None => {
                        db.prepare_cached("INSERT INTO people(key,name) VALUES(?,?)")?.execute([key, first])?;
                        db.last_insert_rowid()
                    }
                };
                self.ids.insert(key.into(), id);
                id
            }
        };
        self.touched.insert(id);
        Ok((id, to.is_none()))
    }

    fn link(&mut self, db: &Connection, c: &Credit) -> rusqlite::Result<(i64, Option<i64>)> {
        let ch = c.character.as_deref().filter(|x| !x.is_empty()).map(|x| self.person(db, x)).transpose()?;
        Ok((self.person(db, &c.name)?, ch))
    }
}

/// 索引是用哪些規則建的；規則改了就要整個重建。直接看程式碼，就不會改了規則卻忘記說，也不必每個新版都重建。
const BUILT: &str = "lb_index";
static RULES: LazyLock<String> = LazyLock::new(|| {
    let all = [include_str!("index.rs"), include_str!("names.rs"), include_str!("text.rs"), include_str!("edit.rs"), include_str!("tags/mod.rs"), include_str!("editions.rs"), include_str!("discs.rs")];
    let mut h = Sha256::new();
    // Windows 取出的檔案換行可能不同
    all.iter().flat_map(|s| s.lines()).for_each(|l| h.update(l.as_bytes()));
    crate::remote::hex(&h.finalize()[..8])
});

pub(crate) fn built(db: &Connection) -> bool {
    lib::kv_get(db, BUILT).is_some_and(|v| v == RULES.as_str())
}

/// 整個重建，專輯版本也重新歸類。
pub fn rebuild(db: &mut Connection, roots: &[String]) -> Result<()> {
    build(db, roots, false).map(drop)
}

/// 使用者按了重新掃描：先核對，和整個重建的結果完全相同就不寫，不然照樣重建。回傳是不是本來就對。
pub fn recheck(db: &mut Connection, roots: &[String]) -> Result<bool> {
    build(db, roots, true)
}

fn build(db: &mut Connection, roots: &[String], look: bool) -> Result<bool> {
    let r = whole(db, roots, look);
    db.execute_batch("PRAGMA cache_size=-2000; PRAGMA shrink_memory").map_err(err)?;
    r
}

fn whole(db: &mut Connection, roots: &[String], look: bool) -> Result<bool> {
    let roots: Vec<String> = roots.iter().map(|r| normpath(r)).collect();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(err)?;
    let edits = Edits::load(&tx).map_err(err)?;
    let items = Item::all(load(&tx, "1", None).map_err(err)?, &roots, &edits);
    if look && settled(&tx).map_err(err)? && right(&tx, &items, &edits).map_err(err)? {
        crate::editions::regroup(&tx)?;
        return tx.commit().map(|_| true).map_err(err);
    }
    // 平常的 2 MB 放不下整個索引，會一直重讀、一直寫出去
    tx.execute_batch("PRAGMA cache_size=-32768").map_err(err)?;
    let run = || -> rusqlite::Result<()> {
        rekey(&tx, &items, None)?;
        tx.execute_batch("DELETE FROM tracks; DELETE FROM credits; DELETE FROM album_artists; DELETE FROM lb_spell; UPDATE albums SET n=0; UPDATE people SET n=0,is_char=0;")?;
        let ids = tx.prepare("SELECT key,id FROM people")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        // 搬家時可能改了專輯的更正，要重新讀
        let edits = Edits::load(&tx)?;
        let mut people = People { edits: &edits, ids, met: HashMap::new(), touched: HashSet::new(), spell: HashMap::new(), fixed: false };
        fill(&tx, &grouped(&items), &mut people)?;
        settle(&tx, &edits, None)
    };
    run().map_err(err)?;
    tx.execute_batch("DELETE FROM lb_todo WHERE kind<>'new'; DELETE FROM lb_back;").map_err(err)?;
    lib::kv_set(&tx, BUILT, &RULES.as_str().into())?;
    crate::editions::regroup(&tx)?;
    tx.commit().map(|_| false).map_err(err)
}

/// 只重做這些檔案（包含已經從 `files` 拿掉的）與這些專輯，版本也重新歸類。
pub fn update(db: &mut Connection, roots: &[String], files: &HashSet<i64>, albums: &HashSet<i64>) -> Result<HashSet<i64>> {
    let roots: Vec<String> = roots.iter().map(|r| normpath(r)).collect();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(err)?;
    let done = part(&tx, &roots, files, albums).map_err(err)?;
    crate::editions::regroup(&tx)?;
    tx.commit().map_err(err)?;
    Ok(done)
}

pub(crate) fn put_ids(db: &Connection, table: &str, ids: impl Iterator<Item = i64>) -> rusqlite::Result<()> {
    db.execute_batch(&format!("CREATE TEMP TABLE IF NOT EXISTS {table}(id INTEGER PRIMARY KEY); DELETE FROM {table};"))?;
    let mut q = db.prepare_cached(&format!("INSERT OR IGNORE INTO {table} VALUES(?)"))?;
    for i in ids {
        q.execute([i])?;
    }
    Ok(())
}

fn part(db: &Connection, roots: &[String], files: &HashSet<i64>, albums: &HashSet<i64>) -> rusqlite::Result<HashSet<i64>> {
    let edits = Edits::load(db)?;
    put_ids(db, "i_file", files.iter().copied())?;
    let mut hit = albums.clone();
    hit.extend(db.prepare("SELECT DISTINCT album_id FROM tracks WHERE id IN (SELECT id FROM i_file)")?.query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    // 變動的檔案可能加進別張現有的專輯，那張也要整張重做
    let items = loop {
        put_ids(db, "i_album", hit.iter().copied())?;
        let rows = load(db, "f.id IN (SELECT id FROM i_file) OR f.id IN (SELECT t.id FROM tracks t WHERE t.album_id IN (SELECT id FROM i_album))", None)?;
        let items = Item::all(rows, roots, &edits);
        let was = hit.len();
        let mut find = db.prepare_cached("SELECT id FROM albums WHERE key=? AND n>0")?;
        for key in items.iter().map(|x| &x.group).collect::<HashSet<_>>() {
            hit.extend(find.query_row([key], |r| r.get::<_, i64>(0)).optional()?);
        }
        if hit.len() == was {
            break items;
        }
    };
    rekey(db, &items, Some(&hit))?;
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS i_track(id INTEGER PRIMARY KEY); DELETE FROM i_track;
        INSERT INTO i_track SELECT id FROM tracks WHERE album_id IN (SELECT id FROM i_album);")?;
    let touched = db.prepare("SELECT person_id FROM credits WHERE track_id IN (SELECT id FROM i_track) UNION SELECT char_id FROM credits WHERE track_id IN (SELECT id FROM i_track) AND char_id IS NOT NULL
        UNION SELECT person_id FROM album_artists WHERE album_id IN (SELECT id FROM i_album) UNION SELECT char_id FROM album_artists WHERE album_id IN (SELECT id FROM i_album) AND char_id IS NOT NULL")?
        .query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    db.execute_batch("DELETE FROM credits WHERE track_id IN (SELECT id FROM i_track); DELETE FROM tracks WHERE id IN (SELECT id FROM i_track);
        DELETE FROM album_artists WHERE album_id IN (SELECT id FROM i_album); DELETE FROM lb_spell WHERE album_id IN (SELECT id FROM i_album); UPDATE albums SET n=0 WHERE id IN (SELECT id FROM i_album);")?;
    let edits = Edits::load(db)?;
    let mut people = People { edits: &edits, ids: HashMap::new(), met: HashMap::new(), touched, spell: HashMap::new(), fixed: false };
    hit.extend(fill(db, &grouped(&items), &mut people)?);
    settle(db, &edits, Some(&people.touched))?;
    db.execute("DELETE FROM lb_todo WHERE kind IN ('back','read') AND id IN (SELECT id FROM i_album)", [])?;
    put_ids(db, "i_album", albums.iter().copied())?;
    db.execute_batch("DELETE FROM lb_todo WHERE kind='file' AND id IN (SELECT id FROM i_file); DELETE FROM lb_todo WHERE kind='album' AND id IN (SELECT id FROM i_album); DELETE FROM lb_back WHERE id IN (SELECT id FROM i_file);")?;
    Ok(hit)
}

/// 整張專輯換了資料夾或改了名稱：沿用原本的編號，更正與外部資料的配對也跟著走。
fn rekey(db: &Connection, items: &[Item], only: Option<&HashSet<i64>>) -> rusqlite::Result<()> {
    let sql = |cond: &str| format!("SELECT t.id,a.id,a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE {cond}");
    let sql = if only.is_some() { sql("t.album_id IN (SELECT id FROM i_album)") } else { sql("1") };
    // 不見一陣子又在別處出現的檔案，看以前在哪張專輯；那張現在一個檔案都不剩才算（剛拿掉的還沒從索引移除）
    let sql = format!("{sql} UNION ALL SELECT b.id,a.id,a.key FROM lb_back b JOIN albums a ON a.key=b.key WHERE NOT EXISTS(SELECT 1 FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=a.id)");
    // 使用者併起來的不是搬家，原本那張的更正留著，拆開時還在
    let now: HashMap<i64, &str> = items.iter().filter(|x| !x.joined).map(|x| (x.id, x.group.as_str())).collect();
    // 每張舊專輯的歌現在各在哪裡、各有幾首
    let mut to: BTreeMap<i64, (String, BTreeMap<&str, i64>)> = BTreeMap::new();
    let mut q = db.prepare(&sql)?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(key) = now.get(&r.get(0)?) {
            *to.entry(r.get(1)?).or_insert_with(|| (r.get_unwrap(2), BTreeMap::new())).1.entry(key).or_default() += 1;
        }
    }
    let mut list: Vec<(i64, String, &str, i64)> = Vec::new();
    let mut left: HashSet<String> = HashSet::new();
    // 有幾張專輯的歌要搬到這個位置
    let mut coming: HashMap<&str, usize> = HashMap::new();
    to.values().flat_map(|(old, new)| new.keys().filter(move |k| **k != old)).for_each(|k| *coming.entry(k).or_default() += 1);
    // `back` 是復原更正時把幾首歌放回原處的專輯（見 `undo::run`），`read` 是補讀過標籤的（見 `sync::reread`）
    let (back, read) = (noted(db, "back")?, noted(db, "read")?);
    // 整張一起改名、還沒搬的（見 `undo::Log::whole`）：原本的鍵 → 是哪幾次更正，新的在後
    let mut due: HashMap<String, Vec<i64>> = HashMap::new();
    let cond = format!("kind='album' AND field='' AND home='{DUE}' AND {}", if only.is_some() { "key IN (SELECT key FROM albums WHERE id IN (SELECT id FROM i_album))" } else { "1" });
    for r in db.prepare(&format!("SELECT key,batch FROM lb_undo WHERE {cond} ORDER BY batch"))?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (key, batch): (String, i64) = r?;
        due.entry(key).or_default().push(batch);
    }
    db.execute(&format!("DELETE FROM lb_undo WHERE {cond}"), [])?;
    let seen: HashSet<String> = to.values().map(|x| x.0.clone()).collect();
    for (id, (old, new)) in to {
        if !new.contains_key(old.as_str()) {
            left.insert(old.clone());
        }
        // 放回去的不算又搬走，原本記的也要扣掉
        if back.contains(&id) {
            for (key, n) in &new {
                db.execute("UPDATE lb_moved SET n=n-? WHERE old=? AND new=?", params![n, key, old])?;
            }
        }
        // 有任何一首還留著，就不算搬家。跨磁碟搬動會分好幾批，先記下已經搬走幾首
        if new.len() > 1 || new.contains_key(old.as_str()) {
            for (key, n) in new.iter().filter(|x| *x.0 != old && !back.contains(&id)) {
                db.execute("INSERT INTO lb_moved VALUES(?,?,?) ON CONFLICT(old,new) DO UPDATE SET n=n+excluded.n", params![old, key, n])?;
            }
            if !read.contains(&id) {
                continue;
            }
            // 補讀之後才看得出是好幾張的：歌最多的那張（連同以前搬走的）接著當原本那張，更正、配對與標籤都跟著它。
            // 真的沒有標籤、留在原處的比較多時，還是原本那張
            let still = new.get(old.as_str()).copied().unwrap_or(0);
            let most: Option<(String, i64)> = db.query_row("SELECT new,n FROM lb_moved WHERE old=?1 AND n>?2 ORDER BY n DESC,new LIMIT 1", params![old, still], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((key, n, all)) = most.and_then(|(k, all)| new.get_key_value(k.as_str()).map(|(k, n)| (*k, *n, all))) else { continue };
            db.execute("UPDATE OR IGNORE pl_tagged SET key=? WHERE kind='album' AND key=?", [key, &old])?;
            db.execute("DELETE FROM pl_tagged WHERE kind='album' AND key=?", [&old])?;
            db.execute("DELETE FROM pl_album WHERE key=?", [&old])?;
            // 那張還有別的歌、或已經有更正時，更正留在原處：不能套到別張上
            let used: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM albums WHERE key=?1 AND n>?2) OR EXISTS(SELECT 1 FROM lb_edit WHERE kind='album' AND key=?1)", params![key, all - n], |r| r.get(0))?;
            if coming[key] == 1 && !used {
                list.push((id, old, key, n));
            }
            continue;
        }
        let (new, n) = new.into_iter().next().expect("剛好一個");
        list.push((id, old, new, n));
    }
    // 同名的專輯會互換資料夾，或搬進另一張剛讓出來的位置：全部當成同時搬，先放到 `char(1)` 開頭的鍵再一起放下
    let leaving: HashSet<String> = list.iter().map(|x| x.1.clone()).collect();
    // 每個位置之後一共有幾首
    let mut size: HashMap<&str, i64> = HashMap::new();
    items.iter().for_each(|x| *size.entry(x.group.as_str()).or_default() += 1);
    let (mut went, mut taken): (Vec<(String, &str)>, HashMap<&str, i64>) = Default::default();
    let mut stayed: Vec<(i64, String, Option<i64>)> = Vec::new();
    let mut aside: Vec<(String, String)> = Vec::new();
    let mut along: Vec<(String, &str)> = Vec::new();
    for (id, old, new, n) in list {
        let came: i64 = db.query_row("SELECT COALESCE(SUM(n),0) FROM lb_moved WHERE old=? AND new=?", [&old, new], |r| r.get(0))?;
        db.execute("DELETE FROM lb_moved WHERE old=?", [&old])?;
        // 是最近的哪一次更正造成的
        let batches = due.remove(&old).unwrap_or_default();
        let by = batches.last().copied();
        let there: Option<i64> = match taken.get(new) {
            Some(n) => Some(*n),
            None if leaving.contains(new) => None,
            // 檔案已經不在、或換成別張的歌的（見 `sync::bury`）不算
            None => db.query_row("SELECT (SELECT COUNT(*) FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=a.id) FROM albums a WHERE a.key=?", [new], |r| r.get(0)).optional()?,
        };
        // 改走之後又自己改回來的：回到原本那張，更正本來就留在那裡
        if by.is_some() && there == Some(0) && their_own(db, id, new)? {
            taken.insert(new, n);
            stayed.push((id, old, by));
            continue;
        }
        // 幾首歌併進原本就有的專輯，不是整張搬家：那張專輯維持自己的更正
        let small = there.is_some_and(|x| x > n + came);
        if back.contains(&id) || small {
            // 復原時放回去的，更正由 `undo::run` 處理；手動配對與版本照平常的條件跟著走，那裡自己有的優先
            if !small && !leaving.contains(new) {
                db.execute("UPDATE OR IGNORE lb_edition SET key=?1 WHERE key=?2", [new, &old])?;
                db.execute("UPDATE OR IGNORE lb_box SET key=?1 WHERE key=?2", [new, &old])?;
                along.push((old.clone(), new));
            }
            stayed.push((id, old, by));
            continue;
        }
        if there.is_none_or(|x| x == 0) {
            taken.insert(new, n);
            // 改名過去的位置，以前的專輯可能還留著更正：和下面一樣不能混在一起，先移開
            if let Some(batch) = by.filter(|_| !leaving.contains(new)) {
                aside.extend(park(db, new, batch)?);
            }
            db.execute("UPDATE OR IGNORE albums SET key=char(1)||? WHERE id=?", params![new, id])?;
        }
        // 記號改到現在的位置，復原時才整張搬回去；同時記下那裡原本是不是空的
        for batch in batches {
            db.execute("INSERT OR IGNORE INTO lb_undo VALUES('album',char(1)||?1,'',?2,CASE WHEN ?3 THEN '1' END,NULL,NULL)", params![new, batch, size[new] == n])?;
        }
        // 因為更正了歌的專輯名稱而和別張的歌併在一起：多出來的更正算在那次更正裡，復原時才拿得掉（見 `undo::run`）；
        // 以前的復原紀錄留在原本的鍵，分開之後還用得到
        let by = by.filter(|_| size[new] > n);
        if let Some(batch) = by {
            db.execute("INSERT OR IGNORE INTO lb_undo SELECT 'album',char(1)||?1,a.field,?3,NULL,a.value,?2 FROM lb_edit a
                WHERE a.kind='album' AND a.key=?2 AND NOT EXISTS(SELECT 1 FROM lb_edit h WHERE h.kind='album' AND h.key IN (?1,char(1)||?1) AND h.field=a.field)", params![new, old, batch])?;
        }
        for (t, cond) in [("lb_edit", "kind='album' AND "), ("lb_undo", "kind='album' AND "), ("lb_edition", ""), ("lb_box", "")] {
            if t == "lb_undo" && by.is_some() {
                continue;
            }
            db.execute(&format!("UPDATE OR IGNORE {t} SET key=char(1)||?1 WHERE {cond}key=?2"), [new, &old])?;
            db.execute(&format!("DELETE FROM {t} WHERE {cond}key=?"), [&old])?;
        }
        went.push((old, new));
    }
    // 併走的那張留下的更正，原本的位置馬上有別張搬進來時不能套給它：移到 `char(2)` 開頭的鍵，不刪
    for (id, old, by) in stayed.into_iter().filter(|x| taken.contains_key(x.1.as_str())) {
        if let Some(batch) = by {
            aside.extend(park(db, &old, batch)?);
            continue;
        }
        let new = format!("\u{2}{id}|{old}");
        db.execute("UPDATE albums SET key=? WHERE id=?", params![new, id])?;
        db.execute("UPDATE lb_edit SET key=? WHERE kind='album' AND key=?", [&new, &old])?;
        db.execute("UPDATE lb_undo SET key=? WHERE kind='album' AND key=?", [&new, &old])?;
        db.execute("UPDATE lb_edition SET key=? WHERE key=?", [&new, &old])?;
        db.execute("UPDATE lb_box SET key=? WHERE key=?", [&new, &old])?;
        aside.push((old, new));
    }
    db.execute("DELETE FROM albums WHERE n=0 AND key IN (SELECT substr(key,2) FROM albums WHERE key>=char(1) AND key<char(2))", [])?;
    for (t, cond) in [("albums", ""), ("lb_edit", "kind='album' AND "), ("lb_undo", "kind='album' AND "), ("lb_edition", ""), ("lb_box", "")] {
        db.execute(&format!("UPDATE OR IGNORE {t} SET key=substr(key,2) WHERE {cond}key>=char(1) AND key<char(2)"), [])?;
        db.execute(&format!("DELETE FROM {t} WHERE {cond}key>=char(1) AND key<char(2)"), [])?;
    }
    // 外部資料之後才一筆一筆照順序搬，所以搬進別張讓出來的位置時一樣分兩步
    let mut add = db.prepare_cached("INSERT INTO lb_rekey VALUES(?,?)")?;
    for (old, new) in &aside {
        add.execute([old, new])?;
    }
    for (old, new) in &along {
        add.execute([old.as_str(), new])?;
    }
    for (old, new) in &went {
        add.execute([old.clone(), if leaving.contains(*new) { format!("\u{1}{new}") } else { new.to_string() }])?;
    }
    for (_, new) in went.iter().filter(|x| leaving.contains(x.1)) {
        add.execute([&format!("\u{1}{new}"), *new])?;
    }
    unpark(db, &left, &seen)?;
    // 這張專輯目前不在的歌，之後回來時要認得換過的鍵。`album` 沒有索引，所以只走一遍
    if !went.is_empty() {
        let went: HashMap<String, &str> = went.into_iter().chain(aside.iter().map(|x| (x.0.clone(), x.1.as_str()))).collect();
        let gone: Vec<(i64, String)> = db.prepare("SELECT id,album FROM lb_gone WHERE album IS NOT NULL")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (id, key) in gone {
            if let Some(new) = went.get(&key) {
                db.prepare_cached("UPDATE lb_gone SET album=? WHERE id=?")?.execute(params![new, id])?;
            }
        }
    }
    Ok(())
}

/// `lb_todo` 裡這一種的編號。
fn noted(db: &Connection, kind: &str) -> rusqlite::Result<HashSet<i64>> {
    db.prepare("SELECT id FROM lb_todo WHERE kind=?")?.query_map([kind], |r| r.get(0))?.collect()
}

/// 留在這個位置的更正，就是這張的每一首歌以前留下的（改走之後又自己改回來）。
fn their_own(db: &Connection, album: i64, key: &str) -> rusqlite::Result<bool> {
    let now: HashMap<String, String> = db.prepare_cached("SELECT field,value FROM lb_edit WHERE kind='album' AND key=?")?.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    if now.is_empty() {
        return Ok(false);
    }
    // 從這張的歌找起；讓 SQLite 自己選，會把整張 `lb_undo` 走一遍
    let mut q = db.prepare_cached("SELECT t.id,u.home FROM tracks t CROSS JOIN files f ON f.id=t.id LEFT JOIN lb_undo u ON u.kind='track' AND u.key=f.path AND u.field='album' AND u.home IS NOT NULL WHERE t.album_id=?")?;
    let mut same: HashMap<i64, bool> = HashMap::new();
    for r in q.query_map([album], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?)))? {
        let (id, home) = r?;
        *same.entry(id).or_default() |= home.is_some_and(|h| serde_json::from_str::<HashMap<String, String>>(&h).is_ok_and(|h| h == now));
    }
    Ok(same.values().all(|x| *x))
}

/// 以專輯的鍵對應的表。
const KEYED: [(&str, &str); 5] = [("albums", ""), ("lb_edit", "kind='album' AND "), ("lb_undo", "kind='album' AND "), ("lb_edition", ""), ("lb_box", "")];

/// 把留在這個位置的更正移到旁邊，標上是哪一次更正造成的。回傳原本與之後的鍵。
fn park(db: &Connection, key: &str, batch: i64) -> rusqlite::Result<Option<(String, String)>> {
    let (to, mut n) = (format!("\u{2}b{batch}|{key}"), 0);
    for (t, cond) in KEYED {
        n += db.execute(&format!("UPDATE OR IGNORE {t} SET key=?1 WHERE {cond}key=?2"), [&to, key])?;
    }
    Ok((n > 0).then(|| (key.into(), to)))
}

/// 移到旁邊的放回來，後來的先放。那次更正復原了（`lb_todo` 的 `free`），占住位置的那幾首也重新整理過（`seen`）；
/// 太久以前、只是紀錄清掉的，要等位置空出來（`left`），不能套到現在那張。
fn unpark(db: &Connection, left: &HashSet<String>, seen: &HashSet<String>) -> rusqlite::Result<()> {
    let free = noted(db, "free")?;
    let mut wait: HashSet<i64> = HashSet::new();
    let all = KEYED.map(|(t, cond)| format!("SELECT key FROM {t} WHERE {cond}key>=char(2)||'b' AND key<char(2)||'c'")).join(" UNION ");
    let mut list: Vec<(i64, String)> = db.prepare_cached(&all)?.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter().filter_map(|k| Some((k[2..].split_once('|')?.0.parse().ok()?, k))).collect();
    list.sort_unstable_by(|a, b| b.cmp(a));
    for (batch, key) in list {
        let place = &key[key.find('|').map_or(0, |i| i + 1)..];
        let empty = left.contains(place) || !db.prepare_cached("SELECT 1 FROM albums WHERE key=? AND n>0")?.exists([place])?;
        if !empty && !(free.contains(&batch) && seen.contains(place)) || db.prepare_cached("SELECT 1 FROM lb_batch WHERE id=?")?.exists([batch])? {
            wait.insert(batch);
            continue;
        }
        for (t, cond) in KEYED {
            db.execute(&format!("UPDATE OR IGNORE {t} SET key=?1 WHERE {cond}key=?2"), [place, &key])?;
        }
        // 那裡已經有接手的編號時，空的這一筆不必留
        db.execute("DELETE FROM albums WHERE key=?", [&key])?;
        db.execute("UPDATE lb_gone SET album=?1 WHERE album=?2", [place, &key])?;
        db.execute("INSERT INTO lb_rekey VALUES(?,?)", [&key, place])?;
    }
    for batch in free.difference(&wait) {
        db.execute("DELETE FROM lb_todo WHERE kind='free' AND id=?", [batch])?;
    }
    Ok(())
}

/// 一張專輯要存的內容。算好才一起寫，或拿來核對。
struct Page<'a> {
    items: &'a [&'a Item],
    key: &'a str,
    head: Head,
    folder: &'a str,
    added: f64,
    dur: f64,
    norm: String,
    songs: Vec<Song<'a>>,
}

struct Song<'a> {
    item: &'a Item,
    no: Option<i64>,
    dur: Option<f64>,
    rate: Option<i64>,
    bits: Option<i64>,
    ext: String,
    norm: String,
}

fn pages<'a>(groups: &'a [Vec<&'a Item>], edits: &Edits) -> Vec<Page<'a>> {
    groups.par_iter().map(|items| {
        let last = items.last().expect("每組至少一首");
        let head = Head::of(items).fix(edits.album(&last.group), edits);
        let songs = items.iter().map(|x| {
            let n = |k: &str| x.tags.get(k).and_then(Value::as_i64);
            let ext = Path::new(crate::cue::real(&x.path)).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            Song { item: x, no: n("track"), dur: x.tags.get("dur").and_then(Value::as_f64), rate: n("rate"), bits: n("bits"), ext, norm: norm(&format!("{} {}", x.title, x.artist.1)) }
        }).collect();
        Page {
            items, key: &last.group, folder: &lead(items).unwrap_or(last).folder, songs,
            added: items.iter().map(|x| x.added).fold(f64::INFINITY, f64::min),
            dur: items.iter().filter_map(|x| x.tags.get("dur")?.as_f64()).sum(),
            norm: norm(&format!("{} {}", head.title, head.text)), head,
        }
    }).collect()
}

/// 出現的先後用「這張專輯的第一個檔案」與「在這張專輯裡的順序」表示，局部重做也排得出相同的順序。
fn order(items: &[&Item], at: i64) -> i64 {
    (items[0].id << 24) + at
}

fn fill(db: &Connection, groups: &[Vec<&Item>], people: &mut People) -> rusqlite::Result<Vec<i64>> {
    let mut add_track = db.prepare_cached("INSERT INTO tracks VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
    let mut add_credit = db.prepare_cached("INSERT INTO credits VALUES(?,?,?,?,?)")?;
    let mut done = Vec::new();
    for p in pages(groups, people.edits) {
        let h = &p.head;
        db.prepare_cached("INSERT INTO albums(key,title) VALUES(?,?) ON CONFLICT(key) DO NOTHING")?.execute([p.key, &h.title])?;
        let aid: i64 = db.prepare_cached("SELECT id FROM albums WHERE key=?")?.query_row([p.key], |r| r.get(0))?;
        done.push(aid);
        db.prepare_cached("UPDATE albums SET title=?,artist=?,year=?,label=?,catalog=?,folder=?,added=?,n=?,dur=?,norm=? WHERE id=?")?
            .execute(params![h.title, h.text, h.year, h.label, h.catalog, p.folder, p.added, p.items.len() as i64, p.dur, p.norm, aid])?;
        for (pos, c) in h.who.iter().enumerate() {
            let (pid, ch) = people.link(db, c)?;
            db.prepare_cached("INSERT INTO album_artists VALUES(?,?,?,?)")?.execute(params![aid, pid, ch, pos as i64])?;
        }
        for s in &p.songs {
            let x = s.item;
            add_track.execute(params![x.id, aid, x.title, x.artist.0, x.disc, s.no, s.dur, s.rate, s.bits, s.ext, x.path, x.added, s.norm])?;
            for (pos, (role, c)) in x.cast().enumerate() {
                let (pid, ch) = people.link(db, c)?;
                add_credit.execute(params![x.id, pid, role, ch, pos as i64])?;
            }
        }
        let mut add = db.prepare_cached("INSERT INTO lb_spell VALUES(?,?,?,?,?,?)")?;
        for ((pid, name), (own, n, at)) in people.spell.drain() {
            add.execute(params![pid, aid, name, own, n, order(p.items, at)])?;
        }
    }
    Ok(done)
}

/// 重算人物的名稱、曲數、是不是角色。
fn settle(db: &Connection, edits: &Edits, only: Option<&HashSet<i64>>) -> rusqlite::Result<()> {
    let cond = if let Some(ids) = only {
        put_ids(db, "i_person", ids.iter().copied())?;
        "id IN (SELECT id FROM i_person)"
    } else {
        "1"
    };
    let of = |col: &str| cond.replacen("id", col, 1);
    // 用過的寫法裡次數最多的；相同時取先出現的
    let mut q = db.prepare(&format!("SELECT p.id,p.key,s.name FROM (SELECT person_id,name,ROW_NUMBER() OVER (PARTITION BY person_id ORDER BY MAX(own) DESC,SUM(n) DESC,MIN(at)) r
        FROM lb_spell WHERE {} GROUP BY person_id,name) s JOIN people p ON p.id=s.person_id WHERE s.r=1", of("person_id")))?;
    let mut set = db.prepare("UPDATE people SET name=?,norm=? WHERE id=?")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (id, key, name): (i64, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let name = edits.name(&key).unwrap_or(&name);
        set.execute(params![name, norm(name), id])?;
    }
    if only.is_some() {
        db.execute_batch("UPDATE people SET is_char=EXISTS(SELECT 1 FROM credits c WHERE c.char_id=people.id) OR EXISTS(SELECT 1 FROM album_artists a WHERE a.char_id=people.id),
            n=(SELECT COUNT(*) FROM (SELECT track_id FROM credits WHERE person_id=people.id UNION SELECT track_id FROM credits WHERE char_id=people.id)) WHERE id IN (SELECT id FROM i_person)")
    } else {
        db.execute_batch("UPDATE people SET is_char=1 WHERE id IN (SELECT char_id FROM credits UNION SELECT char_id FROM album_artists);
            UPDATE people SET n=c.n FROM (SELECT pid, COUNT(DISTINCT track_id) n FROM
            (SELECT person_id pid,track_id FROM credits UNION ALL SELECT char_id,track_id FROM credits WHERE char_id IS NOT NULL)
            GROUP BY pid) c WHERE people.id=c.pid")
    }
}

// ---------- 核對 ----------

/// 沒有等著處理的：重建時除了寫索引，還會搬更正、放回移開的東西，那些不能略過。
fn settled(db: &Connection) -> rusqlite::Result<bool> {
    let parked = KEYED.map(|(t, cond)| format!("SELECT 1 FROM {t} WHERE {cond}key>=char(1) AND key<char(3)")).join(" UNION ALL ");
    db.query_row(&format!("SELECT NOT EXISTS(SELECT 1 FROM lb_todo WHERE kind<>'new') AND NOT EXISTS(SELECT 1 FROM lb_back)
        AND NOT EXISTS(SELECT 1 FROM lb_undo WHERE kind='album' AND field='' AND home='{DUE}') AND NOT EXISTS({parked})"), [], |r| r.get(0))
}

/// 查到的每一列和算出來的完全相同，一列不多一列不少。
fn same<'a, const N: usize>(q: &mut rusqlite::Statement, id: i64, want: impl Iterator<Item = [ValueRef<'a>; N]>) -> rusqlite::Result<bool> {
    let mut rows = q.query([id])?;
    for w in want {
        let Some(r) = rows.next()? else { return Ok(false) };
        for (i, v) in w.iter().enumerate() {
            if r.get_ref(i)? != *v {
                return Ok(false);
            }
        }
    }
    Ok(rows.next()?.is_none())
}

fn text(s: &str) -> ValueRef<'_> {
    ValueRef::Text(s.as_bytes())
}

fn maybe<'a, T>(v: Option<T>, f: impl Fn(T) -> ValueRef<'a>) -> ValueRef<'a> {
    v.map_or(ValueRef::Null, f)
}

/// 索引是不是和重建的結果完全相同。每一欄都比，因為重新掃描也是索引怪怪的時候的修復方法。
fn right(db: &Connection, items: &[Item], edits: &Edits) -> rusqlite::Result<bool> {
    match compare(db, items, edits) {
        // 有人還不在 `people` 裡
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        r => r,
    }
}

fn compare(db: &Connection, items: &[Item], edits: &Edits) -> rusqlite::Result<bool> {
    use ValueRef::{Integer, Real};
    let ids = db.prepare("SELECT key,id FROM people")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut people = People { edits, ids, met: HashMap::new(), touched: HashSet::new(), spell: HashMap::new(), fixed: true };
    // 每個人用過的寫法、有幾首、是不是角色，算法同 `settle`
    let mut names: HashMap<i64, HashMap<String, Used>> = HashMap::new();
    let (mut count, mut roles): (HashMap<i64, i64>, HashSet<i64>) = Default::default();
    let mut rows = [0, items.len(), 0, 0, 0];
    let mut album = db.prepare("SELECT title,artist,year,label,catalog,folder,added,n,dur,norm FROM albums WHERE id=?")?;
    let mut who = db.prepare("SELECT person_id,char_id,pos FROM album_artists WHERE album_id=? ORDER BY pos")?;
    let mut songs = db.prepare("SELECT id,title,artist,disc,no,dur,rate,bits,ext,path,added,norm FROM tracks WHERE album_id=? ORDER BY id")?;
    let mut cast = db.prepare("SELECT c.track_id,c.person_id,c.role,c.char_id,c.pos FROM tracks t CROSS JOIN credits c ON c.track_id=t.id WHERE t.album_id=? ORDER BY t.id,c.pos")?;
    let mut spell = db.prepare("SELECT person_id,name,own,n,at FROM lb_spell WHERE album_id=? ORDER BY person_id,name")?;
    for p in pages(&grouped(items), edits) {
        let h = &p.head;
        let id: Option<i64> = db.prepare_cached("SELECT id FROM albums WHERE key=?")?.query_row([p.key], |r| r.get(0)).optional()?;
        let Some(id) = id else { return Ok(false) };
        let head = [text(&h.title), text(&h.text), maybe(h.year, Integer), maybe(h.label.as_deref(), text), maybe(h.catalog.as_deref(), text), text(p.folder), Real(p.added), Integer(p.items.len() as i64), Real(p.dur), text(&p.norm)];
        let by = h.who.iter().map(|c| people.link(db, c)).collect::<rusqlite::Result<Vec<_>>>()?;
        let mut parts = Vec::new();
        for s in &p.songs {
            let mut met = HashSet::new();
            for (pos, (role, c)) in s.item.cast().enumerate() {
                let (pid, ch) = people.link(db, c)?;
                parts.push([Integer(s.item.id), Integer(pid), text(role), maybe(ch, Integer), Integer(pos as i64)]);
                met.extend([Some(pid), ch].into_iter().flatten());
                roles.extend(ch);
            }
            met.into_iter().for_each(|id| *count.entry(id).or_default() += 1);
        }
        roles.extend(by.iter().filter_map(|x| x.1));
        let mut used: Vec<((i64, String), Used)> = people.spell.drain().map(|(k, (own, n, at))| (k, (own, n, order(p.items, at)))).collect();
        used.sort_unstable();
        let list = p.songs.iter().map(|s| {
            let x = s.item;
            [Integer(x.id), text(&x.title), text(&x.artist.0), Integer(x.disc), maybe(s.no, Integer), maybe(s.dur, Real), maybe(s.rate, Integer), maybe(s.bits, Integer), text(&s.ext), text(&x.path), Real(x.added), text(&s.norm)]
        });
        if !same(&mut album, id, [head].into_iter())? || !same(&mut songs, id, list)?
            || !same(&mut who, id, by.iter().enumerate().map(|(i, x)| [Integer(x.0), maybe(x.1, Integer), Integer(i as i64)]))?
            || !same(&mut spell, id, used.iter().map(|((id, name), (own, n, at))| [Integer(*id), text(name), Integer(*own as i64), Integer(*n), Integer(*at)]))? {
            return Ok(false);
        }
        [rows[0], rows[2], rows[3], rows[4]] = [rows[0] + 1, rows[2] + parts.len(), rows[3] + by.len(), rows[4] + used.len()];
        if !same(&mut cast, id, parts.into_iter())? {
            return Ok(false);
        }
        for ((id, name), (own, n, at)) in used {
            let x = names.entry(id).or_default().entry(name).or_insert((own, 0, at));
            *x = (x.0 | own, x.1 + n, x.2.min(at));
        }
    }
    // 沒有多出來的
    for (n, t) in rows.into_iter().zip(["albums WHERE n>0", "tracks", "credits", "album_artists", "lb_spell"]) {
        if db.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0))? != n as i64 {
            return Ok(false);
        }
    }
    let mut q = db.prepare("SELECT id,key,name,n,is_char,norm FROM people")?;
    let mut all = q.query([])?;
    while let Some(r) = all.next()? {
        let id: i64 = r.get(0)?;
        let name = names.get(&id).and_then(|l| l.iter().max_by_key(|x| (x.1 .0, x.1 .1, Reverse(x.1 .2)))).map(|x| x.0.as_str());
        let key: String = r.get(1)?;
        let name = name.map(|n| edits.name(&key).unwrap_or(n));
        let sums = r.get_ref(3)? == Integer(count.get(&id).copied().unwrap_or(0)) && r.get_ref(4)? == Integer(roles.contains(&id) as i64);
        if !sums || name.is_some_and(|n| r.get_ref(2) != Ok(text(n)) || r.get_ref(5) != Ok(text(&norm(n)))) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_common_prefers_first() {
        assert_eq!(most_common(["b", "a", "a", "b"].into_iter()), Some(("b", 2)));
        assert_eq!(most_common(["b", "a", "a"].into_iter()), Some(("a", 2)));
    }

    #[test]
    fn who_a_name_was() {
        // 以前連成一個名字的，是裡面的誰
        for (text, tag, who) in [("くろむ【CV:東山奈央】", "くろむ【CV:東山奈央】", "東山奈央"), ("国木田花丸(CV.高槻かなこ) from Aqours", "国木田花丸(CV.高槻かなこ) from Aqours", "高槻かなこ"), ("μ's [絢瀬絵里(CV.南條愛乃)]", "μ's [絢瀬絵里(CV.南條愛乃)]", "南條愛乃"),
            ("チマメ隊(チノ(CV:水瀬いのり)、マヤ(CV:徳井青空))", "チマメ隊(チノ(CV:水瀬いのり)、マヤ(CV:徳井青空))", "チマメ隊"), ("手嶌葵", "葵、手嶌葵", "手嶌葵")] {
            assert_eq!(inside(text, &names::parse(&[tag], true), false).unwrap().0, who);
        }
        // 認錯編碼的重讀之後：分得出是誰的才有
        let tag = |k: &str, v: &str| serde_json::json!({k: [v]}).to_string();
        let was = |k: &str, old: &str, new: &str| again(&tag(k, old), &tag(k, new)).into_iter().map(|(old, (name, all))| format!("{old}={name} {}", all.len())).collect::<Vec<_>>();
        assert_eq!(was("artist", "ab", "坂本真綾"), ["ab=坂本真綾 1"]);
        assert_eq!(was("albumartist", "ab", "坂本真綾"), ["ab=坂本真綾 1"]);
        assert_eq!(was("composer", "ab/cd", "菅野よう子/坂本真綾"), ["ab=菅野よう子 1", "cd=坂本真綾 1"]);
        assert_eq!(was("artist", "ab (CV. cd)", "くろむ (CV. 東山奈央)"), ["cd=東山奈央 1", "ab=くろむ 0"]);
        assert_eq!(was("artist", "abcd", "くろむ【CV：東山奈央】"), ["abcd=東山奈央 1"]);
        assert_eq!(was("artist", "abcd", "小松未歩、倉木麻衣"), [""; 0]);
    }
}
