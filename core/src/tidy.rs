//! 整理音樂庫：找出分開的多片裝、重複的專輯與歌曲、缺封面、缺人名、曲號不連續，並協助修正。
//!
//! 只列出來，要不要改由使用者決定。改的都存在 `lb_edit`，音檔不動；使用者忽略的記在 `lb_skip`。
use crate::editions::{self, letters};
use crate::folders::natural;
use crate::library::{self as lib, Result};
use crate::undo::Log;
use crate::{cue, discs, edit, index};
use regex::Regex;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, MAIN_SEPARATOR as S};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_skip(kind TEXT, key TEXT, at REAL, PRIMARY KEY(kind,key)) WITHOUT ROWID;
";
pub const KINDS: [&str; 6] = ["split", "double", "twice", "cover", "names", "gaps"];

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct Album {
    id: i64,
    key: String,
    title: String,
    artist: String,
    cover: Option<String>,
    /// 有圖片，但讀不懂
    /// 沒有封面的原因，見 `cover::Hunted`；還沒看成的是 `lost`
    why: String,
    tracks: Vec<Track>,
}

struct Track {
    id: i64,
    title: String,
    disc: i64,
    no: Option<i64>,
    dur: f64,
    path: String,
    /// 有演出者
    who: bool,
    /// 曲名不是「Track 01」這種
    named: bool,
    joined: bool,
}

impl Album {
    /// 全部在同一個資料夾時，是哪一個。
    fn dir(&self) -> Option<&str> {
        let of = |t: &'_ Track| Path::new(cue::real(&t.path)).parent().and_then(Path::to_str).map(str::len);
        let n = of(self.tracks.first()?)?;
        self.tracks.iter().all(|t| of(t) == Some(n) && t.path[..n] == self.tracks[0].path[..n]).then(|| &self.tracks[0].path[..n])
    }

    fn discs(&self) -> BTreeSet<i64> {
        self.tracks.iter().map(|t| t.disc).collect()
    }

    fn view(&self) -> Value {
        json!({"id": self.id, "title": self.title, "artist": self.artist, "cover": self.cover, "n": self.tracks.len(), "folder": self.dir(), "first": self.tracks[0].id})
    }
}

/// 有平假名或一般漢字的，一定不是「Track 01」這種；大多一眼就看得出來，不必整理過再比。
fn clear(title: &str) -> bool {
    title.chars().any(|c| matches!(c, 'ぁ'..='ゖ' | '一'..='鿿') && !matches!(c, '曲' | '無' | '題'))
}

fn load(db: &Connection) -> rusqlite::Result<Vec<Album>> {
    let mut all: BTreeMap<i64, Album> = BTreeMap::new();
    let mut q = db.prepare("SELECT a.id,a.key,a.title,COALESCE(a.artist,''),COALESCE(a.cover,(SELECT x.cover FROM x_art x WHERE x.key=a.key)),COALESCE(a.cover_sig,'') FROM albums a WHERE a.n>0")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        all.insert(r.get(0)?, Album { id: r.get(0)?, key: r.get(1)?, title: r.get(2)?, artist: r.get(3)?, cover: r.get(4)?, why: match r.get::<_, String>(5)? {
            s if s.is_empty() => "lost".into(),
            s => crate::sync::why(&s).map(|x| x.1.to_string()).unwrap_or_default(),
        }, tracks: Vec::new() });
    }
    let mut joined = HashSet::new();
    let mut q = db.prepare("SELECT key FROM lb_edit WHERE kind='track' AND field='into'")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        joined.insert(r.get::<_, String>(0)?);
    }
    // 五萬首各查一次很慢，一次讀完
    let who: HashSet<i64> = db.prepare("SELECT track_id FROM credits WHERE role='artist'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut q = db.prepare("SELECT t.album_id,t.id,t.title,COALESCE(t.disc,1),t.no,COALESCE(t.dur,0),t.path FROM tracks t ORDER BY t.disc,t.no,t.id")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let path: String = r.get(6)?;
        if let Some(a) = all.get_mut(&r.get(0)?) {
            let (joined, title, id) = (joined.contains(&path), r.get::<_, String>(2)?, r.get(1)?);
            a.tracks.push(Track { id, named: clear(&title) || !editions::vague(&letters(&title)), title, disc: r.get(3)?, no: r.get::<_, Option<i64>>(4)?.filter(|n| *n > 0), dur: r.get(5)?, path, who: who.contains(&id), joined });
        }
    }
    Ok(all.into_values().filter(|a| !a.tracks.is_empty()).collect())
}

/// 多片套裝合成一張來看：曲目照第幾片排，封面用最前面有的。
fn whole(db: &Connection, all: Vec<Album>) -> rusqlite::Result<Vec<Album>> {
    let mut all: BTreeMap<i64, Album> = all.into_iter().map(|a| (a.id, a)).collect();
    let mut q = db.prepare("SELECT main,album_id,no,title,COALESCE((SELECT m.artist FROM albums m WHERE m.id=s.artist),'Various Artists') FROM lb_disc s ORDER BY main,pos")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (main, id, no): (i64, i64, Option<i64>) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let Some(mut b) = all.remove(&id) else { continue };
        b.tracks.iter_mut().for_each(|t| t.disc = no.unwrap_or(t.disc));
        match all.get_mut(&main).filter(|_| id != main) {
            Some(a) => {
                a.tracks.append(&mut b.tracks);
                a.tracks.sort_by_key(|t| t.disc);
                a.cover = a.cover.take().or(b.cover);
            }
            None => {
                (b.title, b.artist) = (r.get(3)?, r.get(4)?);
                all.insert(id, b);
            }
        }
    }
    Ok(all.into_values().collect())
}

/// 資料夾名稱裡的第幾片，以及拿掉它之後剩下的。
fn disc_of(name: &str) -> Option<(String, i64)> {
    static DISC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z])((?:disc|disk|cd)[\s._-]*(\d{1,2}))(?:[^\d]|$)").expect("內建的規則"));
    let t: String = name.nfkc().collect();
    let c = DISC.captures_iter(&t).last()?;
    let rest = format!("{} {}", &t[..c.get(1)?.start()], &t[c.get(1)?.end()..]);
    Some((letters(&rest), c[2].parse().ok()?))
}

/// 同一張專輯被分成好幾張：各片放在旁邊的資料夾，或同一個資料夾裡專輯名稱寫得不一樣。
fn split(all: &[Album]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut by: BTreeMap<(String, String, String), Vec<(i64, usize)>> = BTreeMap::new();
    let mut same: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, a) in all.iter().enumerate() {
        let Some(dir) = a.dir() else { continue };
        same.entry(dir).or_default().push(i);
        let (up, name) = dir.rsplit_once(S).unwrap_or(("", dir));
        if let Some((stem, n)) = disc_of(name) {
            by.entry((up.to_string(), stem, letters(&a.title))).or_default().push((n, i));
        }
    }
    for mut list in by.into_values() {
        list.sort_unstable();
        // 同一片有兩份就分不出誰跟誰是一組
        if list.len() > 1 && list.windows(2).all(|w| w[0].0 != w[1].0) {
            out.push(list.into_iter().map(|x| x.1).collect());
        }
    }
    for list in same.into_values().filter(|l| (2..=6).contains(&l.len())) {
        let title = |i: &usize| letters(&editions::plain(&all[*i].title).0);
        let name = title(&list[0]);
        let mut numbers: Vec<(i64, i64)> = Vec::new();
        for t in list.iter().flat_map(|i| &all[*i].tracks) {
            numbers.push((t.disc, t.no.unwrap_or(0)));
        }
        numbers.sort_unstable();
        // 曲號剛好互相補滿，就是同一張
        let whole = numbers.len() >= 4 && numbers.iter().enumerate().all(|(i, n)| *n == (numbers[0].0, i as i64 + 1));
        let apart = numbers.windows(2).all(|w| w[0] != w[1]) && numbers[0].1 > 0;
        if whole || apart && list.iter().all(|i| title(i) == name) {
            let mut list = list;
            list.sort_by_key(|i| (std::cmp::Reverse(all[*i].tracks.len()), *i));
            out.push(list);
        }
    }
    out
}

/// 同一張專輯裡重複的歌：同一片、同名、長度相同，曲號也沒有說它們是不同的歌。
fn twice(a: &Album) -> Vec<Vec<&Track>> {
    // 每首都有自己的曲號就不會重複，大多是這樣，不必比曲名
    let mut seen = HashSet::new();
    if a.tracks.iter().all(|t| t.no.is_some() && seen.insert((t.disc, t.no))) {
        return Vec::new();
    }
    let mut by: BTreeMap<(i64, String), Vec<Vec<&Track>>> = BTreeMap::new();
    for t in &a.tracks {
        let groups = by.entry((t.disc, letters(&t.title))).or_default();
        let same = |x: &Track| (x.dur - t.dur).abs() <= 1.0 && t.dur > 0.0 && (x.no == t.no || x.no.is_none() || t.no.is_none());
        match groups.iter_mut().find(|g| g.iter().all(|x| same(x))) {
            Some(g) => g.push(t),
            None => groups.push(vec![t]),
        }
    }
    by.into_values().flatten().filter(|g| g.len() > 1).collect()
}

/// 檔名開頭的曲號：`03 歌名`、`1-03 歌名`、`103 歌名`（第 1 片第 3 首）。
fn number_in(path: &str, disc: i64) -> Option<i64> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:(?:disc|cd)?\s*(\d{1,2})[-.])?(\d{1,3})(?:[\s._)\-、\]]|$)").expect("內建的規則"));
    if cue::is_part(path) {
        return None;
    }
    let name: String = Path::new(path).file_stem()?.to_str()?.nfkc().collect::<String>().to_lowercase();
    let c = NAME.captures(name.trim_start_matches(['[', '(', '#']))?;
    let n: i64 = c[2].parse().ok()?;
    // 「1-03」的 1 要真的是第幾片，否則是「1.03 …」這種別的意思
    if let Some(d) = c.get(1) {
        return (d.as_str().parse() == Ok(disc)).then_some(n).filter(|n| *n > 0);
    }
    Some(if n > 100 && n / 100 == disc { n % 100 } else { n }).filter(|n| *n > 0)
}

/// 依檔名排的曲號；每一首都要有、每片裡不重複、從 1 開始沒有跳號，而且和現在的不同。
fn numbers(a: &Album) -> Option<Vec<(i64, i64)>> {
    let mut all: BTreeSet<(i64, i64)> = BTreeSet::new();
    let mut out = Vec::new();
    for t in &a.tracks {
        let n = number_in(&t.path, t.disc)?;
        if !all.insert((t.disc, n)) {
            return None;
        }
        if t.no != Some(n) {
            out.push((t.id, n));
        }
    }
    let full = a.discs().iter().all(|d| all.range((*d, 0)..=(*d, i64::MAX)).enumerate().all(|(i, x)| x.1 == i as i64 + 1));
    (full && !out.is_empty()).then_some(out)
}

/// 每一片少了哪幾號、哪幾號重複、幾首沒有曲號。
fn gaps(a: &Album, same: &[Vec<&Track>]) -> Vec<Value> {
    // 只留一首的專輯，曲號本來就不會從 1 開始
    if a.tracks.len() == 1 {
        return Vec::new();
    }
    let dup: HashSet<i64> = same.iter().flat_map(|g| g.iter().skip(1).map(|t| t.id)).collect();
    a.discs().into_iter().filter_map(|d| {
        let list: Vec<&Track> = a.tracks.iter().filter(|t| t.disc == d && !dup.contains(&t.id)).collect();
        let mut n: BTreeMap<i64, usize> = BTreeMap::new();
        list.iter().filter_map(|t| t.no).for_each(|x| *n.entry(x).or_default() += 1);
        let none = list.iter().filter(|t| t.no.is_none()).count();
        // 有的多片裝曲號寫成 101、102
        let base = n.keys().next().filter(|x| **x > 100 && n.keys().all(|y| y / 100 == **x / 100)).map_or(0, |x| x / 100 * 100);
        let top = n.keys().last().copied().unwrap_or(0);
        let (missing, more) = {
            let mut m: Vec<i64> = (base + 1..=top.min(base + 999)).filter(|x| !n.contains_key(x)).collect();
            let more = m.len().saturating_sub(30);
            m.truncate(30);
            (m, more)
        };
        let twice: Vec<i64> = n.into_iter().filter(|x| x.1 > 1).map(|x| x.0).collect();
        (!missing.is_empty() || !twice.is_empty() || none > 0).then(|| json!({"disc": d, "missing": missing, "more": more, "twice": twice, "none": none}))
    }).collect()
}

/// 全部要整理的項目。`skipped` 是只看忽略過的。
pub fn report(db: &Connection, skipped: bool) -> Result<Value> {
    let raw = load(db).map_err(err)?;
    let skip: HashSet<(String, String)> = db.prepare("SELECT kind,key FROM lb_skip").map_err(err)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let mut out: Map<String, Value> = KINDS.iter().map(|k| ((*k).to_string(), json!([]))).collect();
    let mut hidden = 0;
    let mut add = |kind: &str, key: String, mut v: Value| {
        let was = skip.contains(&(kind.to_string(), key.clone()));
        hidden += was as usize;
        if was == skipped {
            v["key"] = json!(key);
            out[kind].as_array_mut().expect("上面建的").push(v);
        }
    };
    fn keys(all: &[Album], list: &[usize]) -> String {
        let mut k: Vec<&str> = list.iter().map(|i| all[*i].key.as_str()).collect();
        k.sort_unstable();
        k.join("\n")
    }
    let homes = discs::homes(db)?;
    let mut splits = split(&raw);
    splits.sort_by(|a, b| natural(&raw[a[0]].title, &raw[b[0]].title));
    let mut parted: HashSet<i64> = HashSet::new();
    for g in splits {
        // 已經排成一張的，畫面上不用再整理
        let home = homes.get(&raw[g[0]].id);
        let one = home.is_some() && g.iter().all(|i| homes.get(&raw[*i].id) == home);
        if !one {
            parted.extend(g.iter().map(|i| raw[*i].id));
        }
        add("split", keys(&raw, &g), json!({"albums": g.iter().map(|i| raw[*i].view()).collect::<Vec<_>>(), "one": one}));
    }
    let order = |all: &[Album]| { let mut o: Vec<usize> = (0..all.len()).collect(); o.sort_by(|a, b| natural(&all[*a].title, &all[*b].title).then(a.cmp(b))); o };
    // 一首一首的問題照每一片看，以前忽略過的才對得上
    let nos: HashMap<i64, i64> = db.prepare("SELECT album_id,no FROM lb_disc WHERE no IS NOT NULL").map_err(err)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let mut found: Vec<(&str, String, i64, Value)> = Vec::new();
    for i in order(&raw) {
        let a = &raw[i];
        let same = twice(a);
        if !same.is_empty() {
            let name = |t: &Track| Path::new(&t.path).file_name().map(|n| n.to_string_lossy().into_owned());
            let list: Vec<Value> = same.iter().map(|g| json!(g.iter().map(|t| json!({"id": t.id, "title": t.title, "file": name(t)})).collect::<Vec<_>>())).collect();
            found.push(("twice", a.key.clone(), a.id, json!({"album": null, "songs": list})));
        }
        let of = |f: &dyn Fn(&Track) -> bool| a.tracks.iter().filter(|t| f(t)).map(|t| t.id).collect::<Vec<_>>();
        let (who, named) = (of(&|t| !t.who), of(&|t| !t.named));
        if !who.is_empty() || !named.is_empty() {
            found.push(("names", a.key.clone(), a.id, json!({"album": null, "artist": who, "title": named})));
        }
        // 分開的先合起來再看曲號
        let mut gaps = if parted.contains(&a.id) { Vec::new() } else { gaps(a, &same) };
        if let Some(no) = nos.get(&a.id) {
            gaps.iter_mut().for_each(|g| g["disc"] = json!(no));
        }
        if !gaps.is_empty() {
            found.push(("gaps", a.key.clone(), a.id, json!({"album": null, "discs": gaps, "fix": null})));
        }
    }
    // 其他的把多片套裝看成一張
    let all = whole(db, raw).map_err(err)?;
    let at: HashMap<i64, usize> = all.iter().enumerate().map(|(i, a)| (a.id, i)).collect();
    for (kind, key, id, mut v) in found {
        let Some(a) = at.get(homes.get(&id).unwrap_or(&id)).map(|i| &all[*i]) else { continue };
        v["album"] = a.view();
        if kind == "gaps" {
            v["fix"] = json!(numbers(a).map(|n| n.len()));
            if homes.contains_key(&id) {
                v["set"] = json!(true);
            }
        }
        add(kind, key, v);
    }
    let mut twins: Vec<Vec<usize>> = editions::twins(db)?.into_iter().map(|g| g.iter().filter_map(|id| at.get(id).copied()).collect()).filter(|g: &Vec<usize>| g.len() > 1).collect();
    twins.iter_mut().for_each(|g| g.sort_by(|a, b| natural(all[*a].dir().unwrap_or(""), all[*b].dir().unwrap_or("")).then(a.cmp(b))));
    twins.sort_by(|a, b| natural(&all[a[0]].title, &all[b[0]].title));
    for g in twins {
        let quality = |a: &Album| lib::rows(db, "SELECT ext,MAX(COALESCE(bits,0)) bits,MAX(COALESCE(rate,0)) rate FROM tracks WHERE album_id IN (SELECT value FROM json_each(?))", vec![json!(discs::whole(db, a.id)?).to_string().into()]).map(|mut r| r.pop().unwrap_or_default());
        let mut list = Vec::new();
        for i in &g {
            let (mut v, q) = (all[*i].view(), quality(&all[*i])?);
            for k in ["ext", "bits", "rate"] {
                v[k] = q[k].clone();
            }
            list.push(v);
        }
        add("double", keys(&all, &g), json!({"albums": list}));
    }
    for a in order(&all).into_iter().map(|i| &all[i]).filter(|a| a.cover.is_none()) {
        add("cover", a.key.clone(), json!({"album": a.view(), "why": a.why}));
    }
    out.insert("skipped".into(), json!(hidden));
    Ok(Value::Object(out))
}

/// 忽略一項，或放回來。
pub fn skip(db: &Connection, kind: &str, key: &str, on: bool) -> Result<()> {
    if !KINDS.contains(&kind) || key.is_empty() || key.len() > 100_000 {
        return Err("不認得的項目".into());
    }
    if on {
        db.execute("INSERT OR REPLACE INTO lb_skip VALUES(?,?,?)", params![kind, key, lib::now()])
    } else {
        db.execute("DELETE FROM lb_skip WHERE kind=? AND key=?", [kind, key])
    }.map(drop).map_err(err)
}

/// 選到的專輯，以及它們實際上是哪幾張。
fn begin<'a>(db: &'a mut Connection, ids: &[i64]) -> Result<(rusqlite::Transaction<'a>, Vec<Album>, Vec<i64>)> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let mut all: HashMap<i64, Album> = whole(&tx, load(&tx).map_err(err)?).map_err(err)?.into_iter().map(|a| (a.id, a)).collect();
    let homes = discs::homes(&tx)?;
    let mut seen = HashSet::new();
    let list: Option<Vec<Album>> = ids.iter().map(|i| homes.get(i).copied().unwrap_or(*i)).filter(|i| seen.insert(*i)).map(|i| all.remove(&i)).collect();
    let every = discs::every(&tx, ids)?;
    Ok((tx, list.ok_or("找不到這張專輯")?, every))
}

/// 還沒重建索引就關掉程式時，下次開啟會接著做。
fn end(tx: rusqlite::Transaction, ids: &[i64]) -> Result<HashSet<i64>> {
    for id in ids {
        tx.execute("INSERT OR IGNORE INTO lb_todo VALUES('album',?)", [id]).map_err(err)?;
    }
    tx.commit().map_err(err)?;
    Ok(ids.iter().copied().collect())
}

/// 每一首歌的那一片，使用者取了什麼名字（存起來的樣子）；`from` 這張的順便拿掉，等一下放到新的位置。`new` 是只看合成一張之後才取的。
fn called(db: &Connection, albums: &[i64], from: &str, new: bool) -> Result<HashMap<i64, String>> {
    const NAMED: &str = "FROM tracks t JOIN albums a ON a.id=t.album_id JOIN lb_edit n ON n.kind='album' AND n.key=a.key AND n.field='part:'||COALESCE(t.disc,1)
        WHERE t.album_id IN (SELECT value FROM json_each(?1)) AND (NOT ?2 OR n.at>=(SELECT i.at FROM lb_edit i WHERE i.kind='track' AND i.key=t.path AND i.field='into'))";
    let ids = json!(albums).to_string();
    let mut q = db.prepare(&format!("SELECT t.id,n.value {NAMED}")).map_err(err)?;
    let out = q.query_map(params![ids, new], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    db.execute(&format!("DELETE FROM lb_edit WHERE kind='album' AND key=?3 AND field IN (SELECT n.field {NAMED} AND n.key=?3)"), params![ids, new, from]).map_err(err)?;
    Ok(out)
}

/// 合成一張或拆開之後，片名跟著歌到新的位置：欄位裡的數字是那張專輯裡的第幾片，不改就變成別片的名字。
fn rename(db: &Connection, called: &HashMap<i64, String>, places: &[(i64, i64, String, i64)]) -> Result<()> {
    let mut discs: BTreeMap<(&str, i64), BTreeMap<Option<&String>, usize>> = BTreeMap::new();
    for (id, _, key, disc) in places {
        *discs.entry((key, *disc)).or_default().entry(called.get(id)).or_default() += 1;
    }
    for ((key, disc), names) in discs {
        if let Some((Some(name), _)) = names.into_iter().max_by_key(|x| x.1) {
            edit::write(db, "album", key, &format!("{}{disc}", discs::PART), Some(name))?;
        }
    }
    Ok(())
}

/// 音樂資料夾；更正之後的歌在哪張專輯要看它。
fn roots(db: &Connection) -> Vec<String> {
    lib::kv_get(db, "folders").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// 幾張合成一張。第一張的更正與線上資料留著用，其他張的收著，拆開時還在；片名跟著歌走。
pub fn join(db: &mut Connection, ids: &[i64]) -> Result<HashSet<i64>> {
    if !(2..=100).contains(&ids.len()) || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        return Err("要選兩張以上的專輯".into());
    }
    let (tx, list, every) = begin(db, ids)?;
    let mut seen = BTreeSet::new();
    // tag 已經分好第幾片，或放在同一個資料夾，就照原本的
    let clear = list.iter().all(|a| a.discs().into_iter().all(|d| seen.insert(d)));
    let one = list.iter().all(|a| a.dir().is_some() && a.dir() == list[0].dir());
    let numbers: Option<Vec<i64>> = list.iter().map(|a| disc_of(a.dir()?.rsplit(S).next()?).map(|x| x.1)).collect();
    let numbers = numbers.filter(|n| n.iter().collect::<HashSet<_>>().len() == n.len());
    let called = called(&tx, &every, &list[0].key, false)?;
    let (now, mut before) = (lib::now(), 0);
    for (n, a) in list.iter().enumerate() {
        // 照選的順序接下去；本來就有好幾片的，各片還是分開
        let mine: Vec<i64> = a.discs().into_iter().collect();
        let place = |d: i64| numbers.as_ref().map_or(before + mine.iter().position(|x| *x == d).unwrap_or(0) as i64 + 1, |x| x[n]);
        for t in &a.tracks {
            let v = json!({"key": list[0].key, "disc": if clear || one { t.disc } else { place(t.disc) }});
            tx.prepare_cached("INSERT INTO lb_edit VALUES('track',?,'into',?,?) ON CONFLICT(kind,key,field) DO UPDATE SET value=excluded.value,at=excluded.at").map_err(err)?
                .execute(params![t.path, v.to_string(), now]).map_err(err)?;
        }
        before += mine.len() as i64;
    }
    if !called.is_empty() {
        rename(&tx, &called, &index::groups(&tx, &every.iter().copied().collect(), &roots(&tx))?)?;
    }
    end(tx, &every)
}

/// 把合起來的拆回原本的樣子。
pub fn part(db: &mut Connection, id: i64) -> Result<HashSet<i64>> {
    let (tx, list, every) = begin(db, &[id])?;
    let called = called(&tx, &every, &list[0].key, true)?;
    for t in list[0].tracks.iter().filter(|t| t.joined) {
        edit::put(&tx, "track", &t.path, "into", None)?;
    }
    // 拆開是使用者的決定，不能馬上又自動排成一張
    let places = index::groups(&tx, &every.iter().copied().collect(), &roots(&tx))?;
    rename(&tx, &called, &places)?;
    let keys: BTreeSet<String> = places.into_iter().map(|x| x.2).collect();
    // 名稱要相同，按「版本自動歸類」時才會一起回到自動
    let name = format!("{}{:.3}-{id}", discs::OFF, lib::now());
    for k in keys.iter().filter(|_| keys.len() > 1) {
        tx.execute("INSERT OR REPLACE INTO lb_box VALUES(?,?)", params![k, name]).map_err(err)?;
    }
    end(tx, &every)
}

/// 音樂資料夾換了位置：專輯的鍵裡有資料夾，全部跟著換。
/// 一般的專輯重新整理時也會換，但合成一張的、被併進去的、忽略的不會。
pub(crate) fn relocate(db: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    let (a, z) = (from.trim_end_matches(S).to_lowercase(), to.to_lowercase());
    // 新位置已經掃描過的，留給重新整理去接
    rekey(db, false, &|key| {
        let (dir, name) = key.split_once('|')?;
        let rest = dir.strip_prefix(a.as_str()).filter(|r| r.is_empty() || r.starts_with(S))?.trim_start_matches(S);
        Some(if rest.is_empty() { format!("{z}|{name}") } else { format!("{}{S}{rest}|{name}", z.trim_end_matches(S)) })
    })
}

/// 專輯的鍵換了，用它記的全部跟著換。`there` 是這個鍵現在的樣子，沒有換的是 None。
/// 那裡已經有一張時由重新整理去接。`join` 是兩張其實是同一張（見 `sync::renew`）：每一首都換了才併進去，各自改過的都留著，同一項留比較晚的。
pub(crate) fn rekey(db: &Connection, join: bool, there: &dyn Fn(&str) -> Option<String>) -> rusqlite::Result<()> {
    let there = |key: &str| {
        // 暫時移到旁邊的（見 `index::park`），原本的鍵在第一個 `|` 之後
        let (aside, key) = key.split_at(if key.starts_with('\u{2}') { key.find('|')? + 1 } else { 0 });
        there(key).map(|k| format!("{aside}{k}"))
    };
    let texts = |sql: &str| -> rusqlite::Result<Vec<String>> { db.prepare(sql)?.query_map([], |r| r.get(0))?.collect() };
    let mut stay = HashSet::new();
    for old in texts("SELECT key FROM albums")? {
        let Some(new) = there(&old) else { continue };
        if join {
            // 那裡的歌都合到這一張了，只剩空的紀錄：讓出位置，這張的編號才不會換
            db.prepare_cached("DELETE FROM albums WHERE key=?1 AND key<>?2 AND NOT EXISTS(SELECT 1 FROM tracks t WHERE t.album_id=albums.id) AND NOT EXISTS(SELECT 1 FROM lb_edit WHERE kind='album' AND key=?1)")?.execute([&new, &old])?;
        }
        // 使用者合進來的歌跟著這一張走，不必等它們重讀。歌都合到別張去的，更正藏在這裡，不能跑到那一張身上
        let all = "SELECT COALESCE(MIN(EXISTS(SELECT 1 FROM lb_todo d WHERE d.kind='file' AND d.id=t.id) OR EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='track' AND e.key=t.path AND e.field='into')),0) FROM albums a JOIN tracks t ON t.album_id=a.id WHERE a.key=?";
        let whole = db.prepare_cached("UPDATE OR IGNORE albums SET key=? WHERE key=?")?.execute([&new, &old])? > 0;
        if whole || join && db.prepare_cached(all)?.query_row([&old], |r| r.get(0))? {
            if !whole {
                db.prepare_cached("DELETE FROM lb_edit WHERE kind='album' AND key=?1 AND at<(SELECT o.at FROM lb_edit o WHERE o.kind='album' AND o.key=?2 AND o.field=lb_edit.field)")?.execute([&new, &old])?;
                db.prepare_cached("INSERT OR IGNORE INTO lb_todo SELECT 'album',id FROM albums WHERE key=?")?.execute([&new])?;
            }
            db.prepare_cached("UPDATE OR IGNORE lb_edit SET key=? WHERE kind='album' AND key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE OR IGNORE lb_undo SET key=? WHERE kind='album' AND key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE OR IGNORE lb_edition SET key=? WHERE key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE OR IGNORE lb_box SET key=? WHERE key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE lb_back SET key=? WHERE key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE OR IGNORE pl_tagged SET key=? WHERE kind='album' AND key=?")?.execute([&new, &old])?;
            db.prepare_cached("UPDATE OR IGNORE pl_album SET key=? WHERE key=?")?.execute([&new, &old])?;
            db.prepare_cached("INSERT INTO lb_rekey VALUES(?,?)")?.execute([&old, &new])?;
        } else if join {
            stay.insert(old);
        }
    }
    for old in texts("SELECT DISTINCT album FROM lb_gone WHERE album IS NOT NULL")? {
        if let Some(new) = there(&old) {
            db.execute("UPDATE lb_gone SET album=? WHERE album=?", [&new, &old])?;
        }
    }
    for old in texts("SELECT DISTINCT value FROM lb_edit WHERE kind='track' AND field='into'")? {
        let Ok(mut v) = serde_json::from_str::<Value>(&old) else { continue };
        // 更正還留在原處的，合進去的歌也留著
        if let Some(new) = v["key"].as_str().filter(|k| !stay.contains(*k)).and_then(there) {
            v["key"] = json!(new);
            db.execute("UPDATE lb_edit SET value=? WHERE kind='track' AND field='into' AND value=?", [&v.to_string(), &old])?;
        }
    }
    for old in texts("SELECT DISTINCT key FROM lb_skip")? {
        let mut keys: Vec<String> = old.split('\n').map(|k| there(k).unwrap_or_else(|| k.to_string())).collect();
        keys.sort_unstable();
        db.execute("UPDATE OR REPLACE lb_skip SET key=? WHERE key=?", [&keys.join("\n"), &old])?;
    }
    // 併進別張時帶過去的更正，復原時要認得原本是哪一張
    for old in texts("SELECT DISTINCT home FROM lb_undo WHERE kind='album' AND home IS NOT NULL")? {
        if let Some(new) = there(&old) {
            db.execute("UPDATE lb_undo SET home=? WHERE kind='album' AND home=?", [&new, &old])?;
        }
    }
    // 分好幾次搬的，已經搬過去幾首
    let moved: Vec<(String, String, i64)> = db.prepare("SELECT old,new,n FROM lb_moved")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    for (old, new, n) in moved {
        let (a, z) = (there(&old), there(&new));
        if a.is_some() || z.is_some() {
            db.execute("DELETE FROM lb_moved WHERE old=? AND new=?", [&old, &new])?;
            db.execute("INSERT INTO lb_moved SELECT ?1,?2,?3 WHERE ?1<>?2 ON CONFLICT(old,new) DO UPDATE SET n=n+excluded.n", params![a.unwrap_or(old), z.unwrap_or(new), n])?;
        }
    }
    Ok(())
}

/// 這張是不是使用者合起來的。
pub fn joined(db: &Connection, id: i64) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM tracks t JOIN lb_edit e ON e.kind='track' AND e.key=t.path AND e.field='into' WHERE t.album_id=?)", [id], |r| r.get(0)).map_err(err)
}

/// 曲號改成檔名上的。
pub fn number(db: &mut Connection, id: i64) -> Result<HashSet<i64>> {
    renumber(db, id).map(|x| x.0)
}

/// 同 `number`，另外回傳這是哪一次更正，用來復原。
pub fn renumber(db: &mut Connection, id: i64) -> Result<(HashSet<i64>, Option<i64>)> {
    let (tx, list, every) = begin(db, &[id])?;
    let new = numbers(&list[0]).ok_or("檔名上沒有完整的曲號")?;
    let paths: HashMap<i64, &str> = list[0].tracks.iter().map(|t| (t.id, t.path.as_str())).collect();
    let mut log = Log::start(&tx, "track")?;
    for (id, n) in new {
        log.put(&tx, "track", paths[&id], "track", Some(&json!(n)))?;
    }
    let batch = log.end(&tx)?;
    Ok((end(tx, &every)?, batch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_folders() {
        for (name, want) in [("星の歌 [Disc 2]", Some(("星の歌", 2))), ("星の歌 CD1 (FLAC)", Some(("星の歌flac", 1))), ("星の歌　ＤＩＳＣ０３", Some(("星の歌", 3))), ("Disc 1", Some(("", 1))),
            ("ACDC 12", None), ("2CD", None), ("星の歌", None), ("CD", None), ("Discovery 3", None)] {
            assert_eq!(disc_of(name), want.map(|(s, n)| (s.to_string(), n)), "{name}");
        }
    }

    #[test]
    fn numbers_in_file_names() {
        for (name, disc, want) in [("03 歌", 1, Some(3)), ("3. 歌", 1, Some(3)), ("１２　歌", 1, Some(12)), ("1-03 歌", 1, Some(3)), ("2-03 歌", 1, None), ("203 歌", 2, Some(3)), ("[05] 歌", 1, Some(5)),
            ("22/7", 1, None), ("1999年の歌", 1, None), ("7th 歌", 1, None), ("00 歌", 1, None), ("歌", 1, None), ("08", 1, Some(8))] {
            assert_eq!(number_in(&format!("/甲/{}.flac", name.replace('/', "／")), disc), want, "{name}");
        }
        assert_eq!(number_in(&cue::part("/甲/01 全.flac", 3), 1), None);
    }
}
