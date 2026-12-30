//! 智慧清單的條件：檢查、換成 SQL、列出可以選的值。
//!
//! 內容不存起來，每次打開都重新查，所以永遠是最新的。人物與作品記的是鍵，重新掃描後編號變了也找得到。
use crate::browse::genres;
use crate::ext::{judge, songs, view};
use crate::library::{self as lib, Result};
use crate::text::norm;
use crate::{edit, names, playlist, works};
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

const DAY: f64 = 86400.0;
/// 條件最多幾條、每個值最多幾個字。
const MOST: usize = 40;
const LONG: usize = 200;
const ROLES: [&str; 7] = ["any", "artist", "composer", "lyricist", "arranger", "voice", "char"];
const SORTS: [&str; 9] = ["title", "artist", "album", "year", "added", "played", "plays", "dur", "random"];
/// 和 `browse::facets` 的分法相同：3 DSD、2 高解析、1 無損、0 失真壓縮。
const QUALITY: &str = "(CASE WHEN t.ext IN ('dsf','dff','iso') THEN 3 WHEN t.bits>16 OR (t.bits>0 AND t.rate>48000) THEN 2 WHEN t.bits>0 THEN 1 ELSE 0 END)";

#[derive(Clone, Debug, PartialEq)]
struct Cond {
    f: String,
    role: String,
    op: String,
    v: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    all: bool,
    conds: Vec<Cond>,
    sort: String,
    desc: bool,
    limit: Option<i64>,
}

/// 每個欄位可以用的比法。
fn ops(f: &str) -> &'static [&'static str] {
    match f {
        "person" | "work" | "genre" | "album" => &["is", "not", "has", "hasnt"],
        "title" => &["has", "hasnt"],
        "tag" | "ext" | "quality" => &["is", "not"],
        "liked" => &["is"],
        "year" | "rate" | "bits" | "plays" | "dur" => &["eq", "ge", "le"],
        "played" => &["in", "out"],
        "added" => &["in", "out", "ge", "le"],
        _ => &[],
    }
}

impl Cond {
    fn parse(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let mut c = Self { f: text("f"), role: String::new(), op: text("op"), v: v["v"].clone() };
        if !ops(&c.f).contains(&c.op.as_str()) {
            return None;
        }
        let ok = match c.f.as_str() {
            "liked" => c.v.is_boolean(),
            "tag" | "quality" => c.v.as_i64().is_some_and(|n| n >= 0),
            "year" | "rate" | "bits" | "plays" | "dur" | "played" | "added" => c.v.as_f64().is_some_and(|n| (0.0..1e12).contains(&n)),
            _ => c.v.as_str().is_some_and(|s| !norm(s).is_empty() && s.chars().count() <= LONG),
        };
        if c.f == "person" {
            c.role = Some(text("role")).filter(|r| !r.is_empty()).unwrap_or("any".into());
            if !ROLES.contains(&c.role.as_str()) {
                return None;
            }
        }
        ok.then_some(c)
    }

    fn json(&self) -> Value {
        let mut v = json!({"f": self.f, "op": self.op, "v": self.v});
        if !self.role.is_empty() {
            v["role"] = json!(self.role);
        }
        v
    }

    fn text(&self) -> &str {
        self.v.as_str().unwrap_or_default()
    }

    fn number(&self) -> Sql {
        // 天數、秒數可以有小數，其他的不會大到失真
        self.v.as_i64().map(Sql::Integer).unwrap_or(Sql::Real(self.v.as_f64().unwrap_or_default()))
    }

    /// 這個條件的 SQL，與要填進去的值。
    fn sql(&self, db: &Connection, args: &mut Vec<Sql>) -> Result<String> {
        let list = |ids: Vec<i64>, args: &mut Vec<Sql>| args.push(Sql::Text(json!(ids).to_string()));
        let compare = match self.op.as_str() { "ge" => ">=", "le" => "<=", _ => "=" };
        let since = || Sql::Real(lib::now() - self.v.as_f64().unwrap_or_default() * DAY);
        let yes = match self.f.as_str() {
            "person" => {
                // 拆成好幾個人的，要每個人都在才是原本說的那個人
                let all: Vec<Vec<i64>> = if matches!(self.op.as_str(), "is" | "not") {
                    let key = names::key(self.text());
                    let all: Vec<Vec<i64>> = edit::parts(db, &key)?.into_iter().map(|k| lib::ids(db, "SELECT id FROM people WHERE key=? AND n>0", vec![k.into()])).collect::<Result<_>>()?;
                    // 自己打的名字可能是更正過的，鍵還是原本的：沒有這個鍵才看現在顯示的名稱
                    if all.iter().all(Vec::is_empty) {
                        let near = pairs_with(db, r"SELECT id,name FROM people WHERE n>0 AND norm LIKE ? ESCAPE '\'", &like(self.text()))?;
                        vec![near.into_iter().filter(|x| names::key(&x.1) == key).map(|x| x.0).collect()]
                    } else {
                        all
                    }
                } else {
                    vec![lib::ids(db, r"SELECT id FROM people WHERE n>0 AND norm LIKE ? ESCAPE '\'", vec![like(self.text()).into()])?]
                };
                let one = "IN (SELECT value FROM json_each(?))";
                let conds: Vec<String> = all.into_iter().map(|who| {
                    list(who.clone(), args);
                    let cond = match self.role.as_str() {
                        "any" => {
                            list(who, args);
                            return format!("t.id IN (SELECT track_id FROM credits WHERE person_id {one} UNION SELECT track_id FROM credits WHERE char_id {one})");
                        }
                        "char" => format!("char_id {one}"),
                        "voice" => format!("person_id {one} AND char_id IS NOT NULL"),
                        r => format!("person_id {one} AND role='{r}'"),
                    };
                    format!("t.id IN (SELECT track_id FROM credits WHERE {cond})")
                }).collect();
                format!("({})", conds.join(" AND "))
            }
            "album" => {
                let (want, whole) = (norm(self.text()), matches!(self.op.as_str(), "is" | "not"));
                let hit = |sql: &str| pairs(db, sql).map(|l| l.into_iter().filter(|(_, t)| if whole { norm(t) == want } else { norm(t).contains(&want) }).map(|x| x.0).collect::<Vec<_>>());
                // 多片套裝的一片，自己的名稱或整套的名稱符合都算；但是「是」「不是」有專輯剛好就叫這個名稱時，說的是那張
                let mut all = hit("SELECT id,title FROM albums WHERE n>0")?;
                if !whole || all.is_empty() {
                    all.extend(hit("SELECT album_id,title FROM lb_disc")?);
                }
                list(all, args);
                "t.album_id IN (SELECT value FROM json_each(?))".into()
            }
            "work" => {
                let (want, whole) = (judge::tkey(self.text()), matches!(self.op.as_str(), "is" | "not"));
                let hit = |k: &str| if whole { k == want } else { k.contains(&want) };
                list(view::works_ever(db, &want)?.into_iter().filter(|w| hit(&w.0)).map(|w| w.2).collect(), args);
                // 和作品頁一樣，曲名自己寫明是哪一部的也算
                let named = works::named(db)?.into_iter().map(|x| (x.0, x.2));
                list(songs::themes(db, "1", &[])?.into_iter().map(|t| (t.key, t.id)).chain(named).filter(|x| hit(&x.0)).map(|x| x.1).collect(), args);
                "(t.album_id IN (SELECT value FROM json_each(?)) OR t.id IN (SELECT value FROM json_each(?)))".into()
            }
            "genre" => {
                let (want, whole) = (norm(self.text()), matches!(self.op.as_str(), "is" | "not"));
                // 五萬首也只有幾百種寫法，每種只判斷一次
                let mut known: HashMap<String, bool> = HashMap::new();
                let mut hit = Vec::new();
                for (id, g) in track_genres(db)? {
                    let ok = match known.get(&g) {
                        Some(ok) => *ok,
                        None => {
                            let ok = genres(&g).any(|g| if whole { norm(g) == want } else { norm(g).contains(&want) });
                            known.insert(g, ok);
                            ok
                        }
                    };
                    if ok { hit.push(id) }
                }
                list(hit, args);
                "t.id IN (SELECT value FROM json_each(?))".into()
            }
            "title" => {
                // norm 欄位連演出者也在裡面，先用它縮小範圍
                let want = norm(self.text());
                let hit = pairs_with(db, r"SELECT id,title FROM tracks WHERE norm LIKE ? ESCAPE '\'", &like(self.text()))?;
                list(hit.into_iter().filter(|(_, t)| norm(t).contains(&want)).map(|x| x.0).collect(), args);
                "t.id IN (SELECT value FROM json_each(?))".into()
            }
            "tag" => {
                let id = self.v.as_i64().unwrap_or_default();
                list(playlist::tag_tracks(db, id)?.unwrap_or_default(), args);
                "t.id IN (SELECT value FROM json_each(?))".into()
            }
            "liked" => return Ok(format!("t.path {} (SELECT path FROM likes)", if self.v == true { "IN" } else { "NOT IN" })),
            "ext" => {
                args.push(Sql::Text(self.text().to_lowercase()));
                "t.ext=?".into()
            }
            "quality" => {
                args.push(self.number());
                format!("{QUALITY}=?")
            }
            "played" => {
                args.push(since());
                // 只有搬來的次數：不知道什麼時候聽的，「最近」和「很久沒聽」都不算
                return Ok(format!("(({}) AND (k.last IS NOT NULL OR k.n IS NULL))", self.sign("COALESCE(k.last,0)>=?".into())));
            }
            "added" if matches!(self.op.as_str(), "in" | "out") => {
                args.push(since());
                "t.added>=?".into()
            }
            f => {
                args.push(self.number());
                // 沒有年份的不算「1990 年以前」
                let (col, more) = match f { "year" => ("a.year", " AND a.year>0"), "rate" => ("t.rate", ""), "bits" => ("t.bits", ""), "plays" => ("COALESCE(k.n,0)", ""), "added" => ("t.added", ""), _ => ("t.dur", "") };
                format!("({col}{compare}?{more})")
            }
        };
        Ok(self.sign(yes))
    }

    fn sign(&self, yes: String) -> String {
        if matches!(self.op.as_str(), "not" | "hasnt" | "out") { format!("NOT COALESCE({yes},0)") } else { yes }
    }
}

fn like(s: &str) -> String {
    format!("%{}%", norm(s).replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_"))
}

fn pairs(db: &Connection, sql: &str) -> Result<Vec<(i64, String)>> {
    fetch(db, sql, vec![])
}

fn pairs_with(db: &Connection, sql: &str, arg: &str) -> Result<Vec<(i64, String)>> {
    fetch(db, sql, vec![Sql::Text(arg.into())])
}

fn fetch(db: &Connection, sql: &str, args: Vec<Sql>) -> Result<Vec<(i64, String)>> {
    let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
    let r = q.query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
    r.map_err(|e| e.to_string())
}

/// 曲風只在原始標籤裡，沒有自己的欄位；算式要和 `playlist::SCHEMA` 的 `pl_genre` 索引一字不差，才不必拆五萬份標籤。
/// 更正過的以更正為準，先看歌、再看專輯，和 `browse::facets` 相同。
fn track_genres(db: &Connection) -> Result<Vec<(i64, String)>> {
    let mut own: HashMap<i64, String> = HashMap::new();
    for sql in ["SELECT t.id,e.value->>'$' FROM lb_edit e JOIN albums a ON a.key=e.key JOIN tracks t ON t.album_id=a.id WHERE e.kind='album' AND e.field='genre' AND json_valid(e.value)",
                "SELECT t.id,e.value->>'$' FROM lb_edit e JOIN tracks t ON t.path=e.key WHERE e.kind='track' AND e.field='genre' AND json_valid(e.value)"] {
        own.extend(pairs(db, sql)?);
    }
    let mut out = pairs(db, "SELECT id,CASE WHEN json_valid(tags,2) THEN tags->>'$.genre' END FROM files WHERE CASE WHEN json_valid(tags,2) THEN tags->>'$.genre' END>''")?;
    if !own.is_empty() {
        out.retain(|x| !own.contains_key(&x.0));
        out.extend(own.into_iter().filter(|x| !x.1.is_empty()));
    }
    Ok(out)
}

impl Rule {
    pub fn parse(v: &Value) -> Result<Self> {
        let bad = || "條件不正確".to_string();
        let list = v["rules"].as_array().filter(|l| l.len() <= MOST).ok_or_else(bad)?;
        let conds = list.iter().map(Cond::parse).collect::<Option<Vec<_>>>().ok_or_else(bad)?;
        let sort = v["sort"].as_str().unwrap_or("album").to_string();
        if !SORTS.contains(&sort.as_str()) {
            return Err(bad());
        }
        let limit = match &v["limit"] {
            Value::Null => None,
            n => Some(n.as_i64().filter(|n| (1..=1_000_000).contains(n)).ok_or_else(bad)?),
        };
        Ok(Self { all: v["all"].as_bool().unwrap_or(true), conds, sort, desc: v["desc"].as_bool().unwrap_or(false), limit })
    }

    pub fn json(&self) -> Value {
        json!({"all": self.all, "rules": self.conds.iter().map(Cond::json).collect::<Vec<_>>(), "sort": self.sort, "desc": self.desc, "limit": self.limit})
    }

    /// 給介面看的：人物與標籤附上目前的名稱。
    pub fn shown(&self, db: &Connection) -> Result<Value> {
        let mut v = self.json();
        for (c, o) in self.conds.iter().zip(v["rules"].as_array_mut().into_iter().flatten()) {
            let is = matches!(c.op.as_str(), "is" | "not");
            o["name"] = match c.f.as_str() {
                "person" if is => json!(db.query_row("SELECT name FROM people WHERE key=?", [edit::current(db, &names::key(c.text()))?], |r| r.get::<_, String>(0)).optional().map_err(|e| e.to_string())?.unwrap_or(c.text().into())),
                "work" if is => json!(view::works_ever(db, &judge::tkey(c.text()))?.into_iter().find(|w| w.0 == judge::tkey(c.text())).map_or(c.text().to_string(), |w| w.1)),
                "tag" => json!(playlist::tag_name(db, c.v.as_i64().unwrap_or_default())?),
                _ => continue,
            };
        }
        Ok(v)
    }
}

/// 符合條件的曲目。`salt` 讓每份清單的隨機順序不同；同一天內不變，播到一半回來看順序還在。
pub fn run(db: &Connection, r: &Rule, salt: i64) -> Result<Vec<i64>> {
    let mut args = Vec::new();
    let conds = r.conds.iter().map(|c| c.sql(db, &mut args)).collect::<Result<Vec<_>>>()?;
    let cond = if conds.is_empty() { "1".to_string() } else { conds.join(if r.all { " AND " } else { " OR " }) };
    let mut order = format!("{},{LAST}", by(&r.sort, r.desc));
    let mut from = format!("FROM tracks t JOIN albums a ON a.id=t.album_id{}", lib::DISCS);
    from += &joins(&order, &cond);
    let random = r.sort == "random";
    let limit = r.limit.filter(|_| !random).unwrap_or(-1);
    if limit >= 0 {
        // 只取前幾首時，取到哪些歌和多片套裝沒有排在一起時相同；取好了再排
        order = order.replace("COALESCE(s.title,a.title)", "a.title").replace("COALESCE(s.no,t.disc)", "t.disc");
    }
    // 條件的組合太多種，不放進快取
    let mut q = db.prepare(&format!("SELECT t.id {from} WHERE {cond} ORDER BY {order} LIMIT {limit}")).map_err(|e| e.to_string())?;
    let mut ids: Vec<i64> = q.query_map(params_from_iter(args), |r| r.get(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
    if random {
        fastrand::Rng::with_seed((lib::now() / DAY) as u64 ^ (salt as u64) << 32).shuffle(&mut ids);
        ids.truncate(r.limit.map_or(usize::MAX, |n| n as usize));
    }
    Ok(if limit < 0 { ids } else { sorted(db, &ids, &r.sort, r.desc)?.unwrap_or(ids) })
}

/// 條件相同時的先後。
const LAST: &str = "COALESCE(s.title,a.title),COALESCE(s.no,t.disc),t.disc,t.no,t.title,t.id";

/// 把這些曲目依 `sort` 排好；不認得的排法是 `None`。
pub fn sorted(db: &Connection, ids: &[i64], sort: &str, desc: bool) -> Result<Option<Vec<i64>>> {
    arranged(db, Some(ids), sort, desc)
}

/// 同上；沒有給 `ids` 就是整個音樂庫，不必一首一首對。
pub fn arranged(db: &Connection, ids: Option<&[i64]>, sort: &str, desc: bool) -> Result<Option<Vec<i64>>> {
    if !SORTS.contains(&sort) || sort == "random" {
        return Ok(None);
    }
    let order = by(sort, desc);
    let sql = format!("SELECT t.id FROM tracks t JOIN albums a ON a.id=t.album_id{}{}{} ORDER BY {order},{LAST}", lib::DISCS, joins(&order, ""), if ids.is_some() { " WHERE t.id IN (SELECT value FROM json_each(?))" } else { "" });
    lib::ids(db, &sql, ids.map(|l| json!(l).to_string().into()).into_iter().collect()).map(Some)
}

fn joins(order: &str, cond: &str) -> String {
    let mut from = String::new();
    if order.contains("k.") || cond.contains("k.") {
        // 先換成編號再接：五萬首各用路徑找一次很慢
        let last = order.contains("k.last") || cond.contains("k.last");
        let k = if last { crate::brought::counts("COUNT(*)") } else { crate::brought::times("COUNT(*)") };
        from += &format!(" LEFT JOIN (SELECT f.id,k.n{} FROM {k} k CROSS JOIN files f ON f.path=k.path) k ON k.id=t.id", if last { ",k.last" } else { "" });
    }
    if order.contains("f.") {
        from += " JOIN files f ON f.id=t.id";
    }
    from
}

fn by(sort: &str, desc: bool) -> String {
    let d = if desc { " DESC" } else { "" };
    match sort {
        "title" => format!("t.title{d}"),
        "artist" => format!("t.artist{d}"),
        "album" => format!("COALESCE(s.title,a.title){d}"),
        "year" => format!("a.year{d}"),
        // 同一次掃描加入的時間都相同，再看檔案的時間
        "added" => format!("t.added{d},f.mtime{d}"),
        "played" => format!("k.last{d}"),
        "plays" => format!("COALESCE(k.n,0){d}"),
        "dur" => format!("t.dur{d}"),
        _ => "t.id".into(),
    }
}

/// 編輯條件時可以選的值：存起來的值、名稱、首數。
pub fn options(db: &Connection, f: &str, q: &str) -> Result<Vec<Value>> {
    let q = norm(q);
    let most = |n: HashMap<String, (String, i64)>, top: usize| {
        let mut l: Vec<(String, i64)> = n.into_values().filter(|x| norm(&x.0).contains(&q)).collect();
        l.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        l.truncate(top);
        l
    };
    match f {
        "person" => lib::rows(db, r"SELECT key v,name,n FROM people WHERE n>0 AND norm LIKE ? ESCAPE '\' ORDER BY norm<>?,n DESC,name LIMIT 30", vec![like(&q).into(), q.into()]),
        // 每一片自己的名稱，和多片套裝整套的名稱；整套的名稱和別張相同時，選了是那張（見上面的條件）
        "album" => lib::rows(db, r"SELECT v,v name,SUM(n) n FROM (SELECT id,title v,n,norm FROM albums WHERE n>0 UNION SELECT a.id,s.title,a.n,m.norm FROM lb_disc s JOIN albums a ON a.id=s.album_id JOIN albums m ON m.id=s.main WHERE s.title NOT IN (SELECT title FROM albums WHERE n>0 AND title IS NOT NULL))
            WHERE norm LIKE ? ESCAPE '\' GROUP BY v ORDER BY SUM(n) DESC,v LIMIT 30", vec![like(&q).into()]),
        "ext" => lib::rows(db, "SELECT ext v,UPPER(ext) name,COUNT(*) n FROM tracks WHERE ext<>'' GROUP BY ext ORDER BY n DESC", vec![]),
        "tag" => lib::rows(db, "SELECT id v,name FROM pl_tag WHERE gone IS NULL ORDER BY name COLLATE NOCASE", vec![]),
        "genre" => {
            let mut n: HashMap<String, (String, i64)> = HashMap::new();
            let mut raw: HashMap<String, i64> = HashMap::new();
            track_genres(db)?.into_iter().for_each(|(_, g)| *raw.entry(g).or_default() += 1);
            for (g, c) in raw {
                genres(&g).for_each(|g| n.entry(norm(g)).or_insert_with(|| (g.into(), 0)).1 += c);
            }
            Ok(most(n, 100).into_iter().map(|(g, n)| json!({"v": g, "name": g, "n": n})).collect())
        }
        "work" => {
            let size: HashMap<i64, i64> = lib::rows(db, "SELECT id,n FROM albums WHERE n>0", vec![])?.iter().filter_map(|r| Some((r["id"].as_i64()?, r["n"].as_i64()?))).collect();
            let mut n: HashMap<String, (String, i64)> = HashMap::new();
            let mut own = std::collections::HashSet::new();
            for (k, name, album) in view::works(db)? {
                own.insert((k.clone(), album));
                n.entry(k).or_insert((name, 0)).1 += size.get(&album).copied().unwrap_or(0);
            }
            let mut seen = std::collections::HashSet::new();
            for (k, name, id, album) in works::named(db)?.into_iter().chain(songs::themes(db, "1", &[])?.into_iter().map(|t| (t.key, t.name, t.id, t.album))) {
                if !own.contains(&(k.clone(), album)) && seen.insert((k.clone(), id)) {
                    n.entry(k).or_insert((name, 0)).1 += 1;
                }
            }
            Ok(most(n, 30).into_iter().map(|(w, n)| json!({"v": w, "name": w, "n": n})).collect())
        }
        _ => Ok(vec![]),
    }
}
