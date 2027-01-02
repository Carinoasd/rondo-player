//! 首頁與篩選用的清單。舊有的 `/api/albums`、`/api/people` 要和 Python 版一致，新欄位都放在這裡。
use crate::{discs, editions};
use crate::library::{self as lib, Result, INSIDE};
use rusqlite::{params_from_iter, types::Value as Sql, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const DAY: f64 = 86400.0;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn pairs<A: rusqlite::types::FromSql, B: rusqlite::types::FromSql>(db: &Connection, sql: &str) -> Result<Vec<(A, B)>> {
    let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
    let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
    r.map_err(|e| e.to_string())
}

/// 一個欄位寫了好幾種曲風時拆開。
pub(crate) fn genres(s: &str) -> impl Iterator<Item = &str> {
    s.split([';', ',', '、', '\0']).map(str::trim).filter(|g| !g.is_empty() && g.chars().count() <= 40)
}

/// 每張專輯的曲風與音質，要看過每一首，由伺服器在每次掃描後算一次。
pub fn facets(db: &Connection) -> Result<HashMap<i64, Value>> {
    let mut out: HashMap<i64, (Vec<String>, u8)> = HashMap::new();
    // 曲風整份從 `pl_genre` 索引讀，算式要和它一字不差，才不必拆五萬份標籤；相同的連在一起，只留一份
    let mut names: Vec<Option<String>> = Vec::new();
    let mut of: HashMap<i64, usize> = HashMap::new();
    for (id, g) in pairs::<i64, Option<String>>(db, "SELECT id,CASE WHEN json_valid(tags,2) THEN tags->>'$.genre' END FROM files")? {
        if names.last() != Some(&g) {
            names.push(g);
        }
        of.insert(id, names.len() - 1);
    }
    // 更正過的以更正為準，先看歌、再看專輯
    let edits = |sql: &str| -> Result<HashMap<i64, Option<String>>> { Ok(pairs(db, sql)?.into_iter().collect()) };
    let song = edits("SELECT f.id,e.value->>'$' FROM lb_edit e JOIN files f ON f.path=e.key WHERE e.kind='track' AND e.field='genre' AND json_valid(e.value)")?;
    let whole = edits("SELECT a.id,e.value->>'$' FROM lb_edit e JOIN albums a ON a.key=e.key WHERE e.kind='album' AND e.field='genre' AND json_valid(e.value)")?;
    let mut last = (0, None);
    for (album, id) in pairs::<i64, i64>(db, "SELECT album_id,id FROM tracks ORDER BY album_id,id")? {
        let g = song.get(&id).and_then(Option::as_deref).or_else(|| whole.get(&album)?.as_deref()).or_else(|| names[*of.get(&id)?].as_deref());
        if std::mem::replace(&mut last, (album, g)) == (album, g) {
            continue;
        }
        let x = out.entry(album).or_default();
        for g in genres(g.unwrap_or_default()) {
            // 只差大小寫的算同一種
            if x.0.len() < 8 && !x.0.iter().any(|o| o.to_lowercase() == g.to_lowercase()) {
                x.0.push(g.into());
            }
        }
    }
    // 3 DSD、2 高解析、1 無損、0 失真壓縮
    for (id, q) in pairs::<i64, i64>(db, "SELECT album_id, MAX(CASE WHEN ext IN ('dsf','dff','iso') THEN 3 WHEN bits>16 OR (bits>0 AND rate>48000) THEN 2 WHEN bits>0 THEN 1 ELSE 0 END) FROM tracks GROUP BY album_id")? {
        out.entry(id).or_default().1 = q as u8;
    }
    Ok(out.into_iter().map(|(id, (g, q))| (id, json!({"genre": g, "q": q}))).collect())
}

/// 全部專輯，加上曲風、音質與播放次數。同一張的不同版本只列主要的那張，播放次數合計；多片套裝算一張。
pub fn albums(db: &Connection, facets: &HashMap<i64, Value>) -> Result<Vec<Value>> {
    let mut plays: HashMap<i64, i64> = pairs(db, &format!("SELECT t.album_id,SUM(k.n) FROM {} k CROSS JOIN files f ON f.path=k.path JOIN tracks t ON t.id=f.id GROUP BY t.album_id", crate::brought::times("COUNT(*)")))?.into_iter().collect();
    // 順序就是「最近加入」
    let at: HashMap<i64, usize> = newest(db, usize::MAX)?.into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    let mut all = lib::albums(db)?;
    lib::with_artists(db, &mut all)?;
    let sets = discs::sets(db)?;
    for (main, list) in &sets {
        let n: i64 = list.iter().filter_map(|id| plays.remove(id)).sum();
        plays.insert(*main, n);
    }
    // 標籤或自己更正的廠牌；多片套裝看第一片有寫的
    let labels: HashMap<i64, String> = pairs(db, "SELECT id,TRIM(label) FROM albums WHERE n>0 AND TRIM(label)<>''")?.into_iter().collect();
    let hidden = editions::hidden(db)?;
    let mut more: HashMap<i64, i64> = HashMap::new();
    for (id, main) in &hidden {
        *more.entry(*main).or_default() += 1;
        if let Some(n) = plays.remove(id) {
            *plays.entry(*main).or_default() += n;
        }
    }
    all.retain(|a| a["id"].as_i64().is_none_or(|i| !hidden.contains_key(&i)));
    all.sort_by_key(|a| a["id"].as_i64().and_then(|i| at.get(&i).copied()));
    for a in &mut all {
        let id = a["id"].as_i64().unwrap_or_default();
        let f = facets.get(&id).unwrap_or(&Value::Null);
        a["genre"] = f["genre"].clone();
        a["q"] = f["q"].clone();
        let mut label = labels.get(&id);
        if let Some(list) = sets.get(&id) {
            let mut all: Vec<&Value> = Vec::new();
            list.iter().filter_map(|i| facets.get(i)?["genre"].as_array()).flatten().for_each(|g| if !all.contains(&g) { all.push(g) });
            a["genre"] = json!(all);
            a["q"] = json!(list.iter().filter_map(|i| facets.get(i)?["q"].as_i64()).max());
            label = label.or_else(|| list.iter().find_map(|i| labels.get(i)));
        }
        if let Some(l) = label {
            a["label"] = json!(l);
        }
        a["plays"] = json!(plays.get(&id).copied().unwrap_or(0));
        if let Some(n) = more.get(&id) {
            a["editions"] = json!(n + 1);
        }
    }
    Ok(all)
}

/// 清單裡不是主要版本的專輯註明主要的是哪一張，畫面只留主要的。
pub fn mark(db: &Connection, list: &mut Value) -> Result<()> {
    let hidden = editions::hidden(db)?;
    for a in list.as_array_mut().into_iter().flatten() {
        if let Some(m) = a["id"].as_i64().and_then(|i| hidden.get(&i)) {
            a["main"] = json!(m);
        }
    }
    Ok(())
}

pub(crate) const PHOTO: &str = "(SELECT json_extract(x.data,'$.photo.cover') FROM x_item x WHERE x.kind='wiki' AND x.key=p.key AND x.state='ok') photo";

/// 每個人（或角色）的播放次數。從有播過的歌找過去，不必先展開全部的 credits；CROSS JOIN 固定這個順序。
/// `tracks` 的路徑沒有索引，`files` 有，而且兩邊編號相同。同一首歌的名單連在一起，加總在這裡做比 SQL 的 DISTINCT 快一倍以上。
fn heard(db: &Connection, n: &str, who: &str, only: &str, args: Vec<Sql>) -> Result<HashMap<i64, i64>> {
    let mut q = db.prepare_cached(&format!("SELECT f.id,c.{who},k.n FROM {} k
        CROSS JOIN files f ON f.path=k.path CROSS JOIN credits c ON c.track_id=f.id WHERE c.{who} IS NOT NULL{only}", crate::brought::times(n))).map_err(|e| e.to_string())?;
    let mut cur = q.query(params_from_iter(args)).map_err(|e| e.to_string())?;
    let (mut out, mut track, mut seen) = (HashMap::new(), None, Vec::new());
    while let Some(r) = cur.next().map_err(|e| e.to_string())? {
        let (t, who, n): (i64, i64, i64) = r.try_into().map_err(|e: rusqlite::Error| e.to_string())?;
        if track != Some(t) {
            track = Some(t);
            seen.clear();
        }
        // 同一首歌裡掛好幾個名字的人只算一次
        if !seen.contains(&who) {
            seen.push(who);
            *out.entry(who).or_default() += n;
        }
    }
    Ok(out)
}

/// 人物清單，加上播放次數與照片。
pub fn people(db: &Connection, role: Option<&str>) -> Result<Vec<Value>> {
    let mut all = lib::people(db, role)?;
    let cond = if role == Some("char") { "char_id" } else { "person_id" };
    let plays = heard(db, "COUNT(*)", cond, "", vec![])?;
    let photos: HashMap<i64, Value> = lib::rows(db, &format!("SELECT p.id,{PHOTO} FROM people p WHERE p.key IN (SELECT key FROM x_item WHERE kind='wiki' AND state='ok')"), vec![])?
        .into_iter().map(|mut r| (r["id"].as_i64().unwrap_or_default(), r["photo"].take())).collect();
    for p in &mut all {
        let id = p["id"].as_i64().unwrap_or_default();
        p["plays"] = json!(plays.get(&id).copied().unwrap_or(0));
        p["photo"] = photos.get(&id).cloned().unwrap_or_default();
    }
    Ok(all)
}

/// 少於這麼多就算播放紀錄還不夠排滿一列。
const FEW: usize = 12;

/// 不是次要版本的專輯。清單上只列這些裡面不是 `INSIDE` 的。
const LISTED: &str = "a.n>0 AND NOT EXISTS(SELECT 1 FROM lb_same e WHERE e.album_id=a.id AND e.main<>a.id)";

/// 新加入的專輯在前。一次掃進來的加入時間都相同，這時看檔案的時間。
fn newest(db: &Connection, n: usize) -> Result<Vec<i64>> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut q = db.prepare_cached(&format!("SELECT a.id,{},a.title FROM albums a WHERE {LISTED} AND NOT {INSIDE} ORDER BY a.id", lib::ADDED)).map_err(e)?;
    let mut all: Vec<(i64, Option<f64>, Option<String>)> = q.query_map([], |r| r.try_into()).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
    let later = |a: Option<f64>, b: Option<f64>| b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal);
    all.sort_by(|a, b| later(a.1, b.1));
    // 檔案的時間要翻遍每個檔案的紀錄才有，只問加入時間相同、又排得進來的
    if let Some(last) = all.get(n.min(all.len()).wrapping_sub(1)).map(|x| x.1) {
        all.truncate(all.partition_point(|x| later(x.1, last).is_le()));
    }
    let tied: Vec<i64> = all.chunk_by(|a, b| a.1 == b.1).filter(|g| g.len() > 1).flatten().map(|x| x.0).collect();
    if !tied.is_empty() {
        let since: HashMap<i64, Option<f64>> = db.prepare_cached("SELECT t.album_id,MIN(f.mtime) FROM tracks t CROSS JOIN files f ON f.id=t.id WHERE t.album_id IN (SELECT value FROM json_each(?)) GROUP BY t.album_id").map_err(e)?
            .query_map([json!(tied).to_string()], |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
        let of = |id: i64| since.get(&id).copied().flatten();
        all.sort_by(|a, b| later(a.1, b.1).then_with(|| later(of(a.0), of(b.0))).then_with(|| a.2.cmp(&b.2)));
    }
    Ok(all.into_iter().take(n).map(|x| x.0).collect())
}

fn in_order(db: &Connection, order: Vec<i64>) -> Result<Vec<Value>> {
    let mut all = lib::albums_by_id(db, &order)?;
    all.sort_by_key(|a| order.iter().position(|i| a["id"] == json!(i)));
    Ok(all)
}

/// 沒有照片時代表這個人的封面：收錄最多首的那張專輯。
pub(crate) const FACE: &str = "(SELECT a.cover FROM credits c JOIN tracks t ON t.id=c.track_id JOIN albums a ON a.id=t.album_id WHERE c.person_id=p.id AND c.role='artist' AND a.cover IS NOT NULL GROUP BY a.id ORDER BY COUNT(*) DESC,a.id LIMIT 1) cover";

/// 每張專輯最後聽到哪一首，最近的在前：專輯、曲目、什麼時候。
fn last(db: &Connection, plays: &crate::radio::Map<String, (i64, f64)>) -> Result<Vec<(i64, i64, f64)>> {
    let mut all: Vec<(&str, f64)> = plays.iter().map(|(p, x)| (p.as_str(), x.1)).collect();
    all.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    let mut q = db.prepare_cached(&format!("SELECT {},t.id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?", lib::HOME)).map_err(|e| e.to_string())?;
    let mut out: Vec<(i64, i64, f64)> = Vec::new();
    for (path, at) in all.into_iter().take(600) {
        if out.len() >= 18 && out.last().is_some_and(|l| at < l.2) {
            break;
        }
        let Some((album, id)) = q.query_row([path], |r| r.try_into()).optional().map_err(|e| e.to_string())? else { continue };
        if !out.iter().any(|x| x.0 == album) {
            out.push((album, id, at));
        }
    }
    out.sort_by(|a, b| b.2.total_cmp(&a.2).then(b.0.cmp(&a.0)));
    out.truncate(18);
    Ok(out)
}

/// 每位演出者的播放次數。同 `heard`，次數已經數好的時候用。
fn singers(db: &Connection, plays: &crate::radio::Map<String, (i64, f64)>) -> Result<HashMap<i64, i64>> {
    // 照路徑的順序找，相鄰的多半在同一頁
    let mut paths: Vec<(&String, i64)> = plays.iter().map(|(p, x)| (p, x.0)).collect();
    paths.sort_unstable();
    let mut q = db.prepare_cached("SELECT c.person_id FROM files f CROSS JOIN credits c ON c.track_id=f.id WHERE f.path=? AND c.role='artist' AND c.person_id IS NOT NULL").map_err(|e| e.to_string())?;
    let (mut out, mut seen) = (HashMap::new(), Vec::new());
    for (path, n) in paths {
        seen.clear();
        let mut cur = q.query([path]).map_err(|e| e.to_string())?;
        while let Some(r) = cur.next().map_err(|e| e.to_string())? {
            let who: i64 = r.get(0).map_err(|e| e.to_string())?;
            if !seen.contains(&who) {
                seen.push(who);
                *out.entry(who).or_default() += n;
            }
        }
    }
    Ok(out)
}

/// 同 `FACE`，一次好幾位。只讀索引，不必為了每一首歌各翻一頁；剛開機、檔案還沒讀進記憶體時差很多。
fn faces(db: &Connection, who: &[i64]) -> Result<HashMap<i64, String>> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut q = db.prepare_cached("SELECT track_id FROM credits WHERE person_id=? AND role='artist'").map_err(e)?;
    let theirs: Vec<Vec<i64>> = who.iter().map(|i| q.query_map([i], |r| r.get(0))?.collect()).collect::<rusqlite::Result<_>>().map_err(e)?;
    let mut album: HashMap<i64, i64> = theirs.iter().flatten().map(|t| (*t, 0)).collect();
    for (id, a) in pairs::<i64, i64>(db, "SELECT id,album_id FROM tracks")? {
        if let Some(x) = album.get_mut(&id) {
            *x = a;
        }
    }
    let mut cover = db.prepare_cached("SELECT cover FROM albums WHERE id=?").map_err(e)?;
    let mut out = HashMap::new();
    for (i, tracks) in who.iter().zip(theirs) {
        let mut n: HashMap<i64, usize> = HashMap::new();
        tracks.iter().for_each(|t| *n.entry(album[t]).or_default() += 1);
        let mut n: Vec<(i64, usize)> = n.into_iter().collect();
        n.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (a, _) in n {
            if let Some(c) = cover.query_row([a], |r| r.get::<_, Option<String>>(0)).optional().map_err(e)?.flatten() {
                out.insert(*i, c);
                break;
            }
        }
    }
    Ok(out)
}

/// 首頁：繼續聽、最近加入、常聽的人、隨機專輯；常聽的人不夠時加上曲數最多的人。
pub fn home(db: &Connection) -> Result<Value> {
    // 每張專輯最後聽到哪一首；整張聽完的從頭開始
    let since = lib::now() - 90.0 * DAY;
    let mut plays = crate::brought::own(db, |at| Some(if at > since { 3 } else { 1 }))?;
    let last = last(db, &plays)?;
    let ids: Vec<i64> = last.iter().map(|r| r.0).collect();
    let mut found: HashMap<i64, Value> = lib::albums_by_id(db, &ids)?.into_iter().map(|a| (a["id"].as_i64().unwrap_or_default(), a)).collect();
    let mut resume = Vec::new();
    for (album, song, _) in &last {
        let Some(mut a) = found.remove(album) else { continue };
        let tracks = lib::album_ids(db, a["id"].as_i64().unwrap_or_default())?;
        let next = tracks.iter().position(|t| t == song).and_then(|i| tracks.get(i + 1)).or(tracks.first()).copied();
        a["at"] = json!(next);
        a["next"] = lib::rows(db, "SELECT title FROM tracks WHERE id=?", vec![next.into()])?.pop().map(|mut t| t["title"].take()).unwrap_or_default();
        resume.push(a);
    }
    let added = newest(db, 36)?;
    let shown: HashSet<i64> = added.iter().copied().chain(ids).collect();
    let added = in_order(db, added)?;
    // 最近三個月的比重較高；完全沒有播放紀錄時就不列
    for (path, n) in pairs::<String, i64>(db, crate::brought::IMPORTED)? {
        plays.entry(path).or_default().0 += n;
    }
    let plays = singers(db, &plays)?;
    let mut top: Vec<(i64, i64, i64)> = pairs::<i64, i64>(db, "SELECT id,n FROM people")?.into_iter().filter_map(|(id, n)| Some((-plays.get(&id)?, -n, id))).collect();
    top.sort_unstable();
    top.truncate(24);
    let mut fav = lib::rows(db, &format!("SELECT p.id,p.name,{PHOTO} FROM people p WHERE p.id IN ({})", lib::marks(top.len())), top.iter().map(|t| t.2.into()).collect())?;
    let mut faces = faces(db, &top.iter().map(|t| t.2).collect::<Vec<_>>())?;
    for p in &mut fav {
        p["cover"] = json!(p["id"].as_i64().and_then(|i| faces.remove(&i)));
        p["plays"] = json!(p["id"].as_i64().and_then(|i| plays.get(&i)));
    }
    fav.sort_by_key(|p| top.iter().position(|t| p["id"] == t.2));
    let fav: Vec<Value> = fav.into_iter().filter(|p| !text(&p["name"]).is_empty()).collect();
    // 播放紀錄還少的時候，用曲數最多的人補足
    let have: HashSet<i64> = fav.iter().filter_map(|p| p["id"].as_i64()).collect();
    let mut most = Vec::new();
    if fav.len() < FEW {
        most = lib::rows(db, &format!("SELECT p.id,p.name,{PHOTO},{FACE} FROM (SELECT person_id,COUNT(DISTINCT track_id) n FROM credits WHERE role='artist' AND person_id IS NOT NULL GROUP BY person_id ORDER BY n DESC LIMIT 60) k
            JOIN people p ON p.id=k.person_id ORDER BY k.n DESC,p.id"), vec![])?;
        most.retain(|p| !text(&p["name"]).is_empty() && p["id"].as_i64().is_some_and(|i| !have.contains(&i)));
        most.truncate(24);
    }
    // 每天換一批
    let mut rest = lib::ids(db, &format!("SELECT a.id FROM albums a WHERE {LISTED} AND NOT {INSIDE} ORDER BY a.id"), vec![])?;
    rest.retain(|i| !shown.contains(i));
    fastrand::Rng::with_seed((lib::now() / DAY) as u64).shuffle(&mut rest);
    rest.truncate(18);
    let random = in_order(db, rest)?;
    Ok(json!({"resume": resume, "added": added, "people": fav, "most": most, "random": random}))
}

/// 第一次掃描完的見面禮：整理出多少東西，誰替最多角色唱過歌。`works` 是認出的作品。
/// 歌太少時不值得說，回傳空的。
pub fn gift(db: &Connection, works: &[Value]) -> Result<Value> {
    let e = |e: rusqlite::Error| e.to_string();
    let (songs, long): (i64, f64) = db.query_row("SELECT COUNT(*),COALESCE(SUM(dur),0) FROM tracks", [], |r| r.try_into()).map_err(e)?;
    if songs < 50 {
        return Ok(Value::Null);
    }
    let albums = db.query_row(&format!("SELECT COUNT(*) FROM albums a WHERE {LISTED} AND NOT {INSIDE}"), [], |r| r.get::<_, i64>(0)).map_err(e)?;
    let count = |kind: &str| works.iter().filter(|w| w["kind"] == kind).count();
    // 標籤寫明「角色(CV：名字)」的才算，不用猜的
    let one = |sql: &str| -> Result<Option<Value>> {
        let mut p = lib::rows(db, &format!("SELECT p.id,p.name,k.n,k.parts,{PHOTO},{FACE} FROM ({sql}) k JOIN people p ON p.id=k.person_id WHERE p.name<>'' ORDER BY k.n DESC,k.parts DESC,p.id LIMIT 1"), vec![])?;
        Ok(p.pop())
    };
    let voice = one("SELECT person_id,COUNT(DISTINCT track_id) n,COUNT(DISTINCT char_id) parts FROM credits WHERE char_id IS NOT NULL AND person_id IS NOT NULL GROUP BY person_id HAVING n>=5")?;
    let singer = if voice.is_some() { None } else { one("SELECT person_id,COUNT(DISTINCT track_id) n,0 parts FROM credits WHERE role='artist' AND person_id IS NOT NULL GROUP BY person_id HAVING n>=5")? };
    Ok(json!({"songs": songs, "hours": (long / 3600.0).round(), "albums": albums, "anime": count("anime"), "game": count("game"), "voice": voice, "singer": singer}))
}

/// 找不到檔案的最愛：歌名（知道的話）、演出者與路徑，新的在前。檔案放回原位就會恢復，這裡只列出來。
pub fn lost(db: &Connection) -> Result<Vec<Value>> {
    let mut q = db.prepare("SELECT l.path,s.title,COALESCE(s.artist,'') FROM likes l LEFT JOIN pl_song s ON s.path=l.path WHERE l.path>=char(3) AND NOT EXISTS(SELECT 1 FROM files f WHERE f.path=l.path) ORDER BY l.at DESC,l.path").map_err(|e| e.to_string())?;
    let r = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))).map_err(|e| e.to_string())?;
    r.map(|x| x.map(|(path, title, artist)| {
        let file = crate::cue::real(&path).rsplit(['/', '\\']).next().unwrap_or_default().to_string();
        json!({"title": title.filter(|t| !t.is_empty()).unwrap_or(file), "artist": artist, "path": path})
    }).map_err(|e| e.to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 首頁的「繼續聽」「最近加入」與常聽的人改在這裡算，要和原本整句 SQL 的答案相同；加入時間、播放時間相同的也一樣。
    #[test]
    fn the_front_page_matches_plain_sql() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let mut r = fastrand::Rng::with_seed(4);
        for i in 0..600 {
            let t = json!({"ok": true, "title": format!("曲{i}"), "album": format!("專輯{}", i / 4), "artist": [format!("演者{}", r.u8(..30)), format!("演者{}", r.u8(..30))], "track": i % 4 + 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,1,?,?)", rusqlite::params![format!("/{i:03}.flac"), r.u8(..40), t.to_string(), i / 100]).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        for _ in 0..3000 {
            db.execute("INSERT INTO plays VALUES(?,?)", rusqlite::params![format!("/{:03}.flac", r.u16(..700)), f64::from(r.u16(..2000))]).unwrap();
        }
        db.execute_batch("INSERT INTO pl_heard(batch,path,n) VALUES(1,'/001.flac',7),(2,'/001.flac',9),(1,'/599.flac',3); INSERT INTO pl_heard(batch,path,n,gone) VALUES(1,'/002.flac',50,1);").unwrap();
        for n in [0, 1, 5, 36, 80, 149, 150, 151, usize::MAX] {
            let old = lib::ids(&db, &format!("SELECT a.id FROM albums a LEFT JOIN (SELECT t.album_id,MIN(f.mtime) since FROM files f JOIN tracks t ON t.id=f.id GROUP BY t.album_id) s ON s.album_id=a.id
                WHERE {LISTED} AND NOT {INSIDE} ORDER BY {} DESC,s.since DESC,a.title LIMIT ?", lib::ADDED), vec![i64::try_from(n).unwrap_or(i64::MAX).into()]).unwrap();
            assert_eq!(newest(&db, n).unwrap(), old, "{n}");
        }
        let mut plays = crate::brought::own(&db, |at| Some(if at > 900.0 { 3 } else { 1 })).unwrap();
        let old = lib::rows(&db, &format!("SELECT album_id,id,MAX(at) at FROM (SELECT {} album_id,t.id,k.at FROM (SELECT path,MAX(at) at FROM plays GROUP BY path ORDER BY at DESC LIMIT 600) k
            CROSS JOIN files f ON f.path=k.path JOIN tracks t ON t.id=f.id) GROUP BY album_id ORDER BY at DESC LIMIT 18", lib::HOME), vec![]).unwrap();
        let new = last(&db, &plays).unwrap();
        assert_eq!(new.iter().map(|x| json!({"album_id": x.0, "id": x.1, "at": x.2})).collect::<Vec<_>>(), old);
        for (path, n) in pairs::<String, i64>(&db, crate::brought::IMPORTED).unwrap() {
            plays.entry(path).or_default().0 += n;
        }
        assert_eq!(singers(&db, &plays).unwrap(), heard(&db, "SUM(CASE WHEN at>900 THEN 3 ELSE 1 END)", "person_id", " AND c.role='artist'", vec![]).unwrap());
        // 封面只有一部分的專輯有
        db.execute_batch("UPDATE albums SET cover='封面'||id WHERE id%5>2").unwrap();
        let who: Vec<i64> = lib::ids(&db, "SELECT id FROM people", vec![]).unwrap();
        let mut old: HashMap<i64, Option<String>> = pairs(&db, &format!("SELECT p.id,{FACE} FROM people p")).unwrap().into_iter().collect();
        old.retain(|_, c| c.is_some());
        assert!(old.len() > 20);
        assert_eq!(faces(&db, &who).unwrap().into_iter().map(|x| (x.0, Some(x.1))).collect::<HashMap<_, _>>(), old);
    }
    /// 曲風從索引讀，更正過的以更正為準：和一首一首問的結果、先後都相同。
    #[test]
    fn genres_match_plain_sql() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let mut r = fastrand::Rng::with_seed(6);
        for i in 0..400 {
            let mut t = json!({"ok": true, "title": format!("曲{i}"), "album": format!("專輯{}", i / 8), "artist": ["甲"], "track": i % 8 + 1, "dur": 200});
            if r.u8(..5) > 0 {
                t["genre"] = json!(["Anime", "anime; Game", "J-Pop、Rock", "", "Rock"][r.usize(..5)]);
            }
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i:03}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        db.execute_batch("INSERT INTO lb_edit(kind,key,field,value) SELECT 'track',path,'genre',CASE id%3 WHEN 0 THEN '\"Jazz\"' WHEN 1 THEN '\"\"' ELSE 'null' END FROM files WHERE id%7=0;
            INSERT INTO lb_edit(kind,key,field,value) SELECT 'album',key,'genre',CASE id%2 WHEN 0 THEN '\"Drama\"' ELSE 'null' END FROM albums WHERE id%5=0;").unwrap();
        let mut old: HashMap<i64, Vec<String>> = HashMap::new();
        for (id, g) in pairs::<i64, Option<String>>(&db, "SELECT DISTINCT t.album_id, COALESCE((SELECT value->>'$' FROM lb_edit WHERE kind='track' AND key=t.path AND field='genre'),(SELECT value->>'$' FROM lb_edit WHERE kind='album' AND key=a.key AND field='genre'),
            CASE WHEN json_valid(f.tags,2) THEN f.tags->>'$.genre' END) FROM tracks t JOIN files f ON f.path=t.path JOIN albums a ON a.id=t.album_id").unwrap() {
            let x = old.entry(id).or_default();
            for g in genres(&g.unwrap_or_default()) {
                if x.len() < 8 && !x.iter().any(|o| o.to_lowercase() == g.to_lowercase()) {
                    x.push(g.into());
                }
            }
        }
        assert!(old.values().any(|g| g.contains(&"Drama".into())) && old.values().any(|g| g.contains(&"Jazz".into())));
        assert_eq!(facets(&db).unwrap().into_iter().map(|(id, f)| (id, f["genre"].clone())).collect::<HashMap<_, _>>(), old.into_iter().map(|(id, g)| (id, json!(g))).collect::<HashMap<_, _>>());
    }
}
