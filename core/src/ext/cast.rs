//! 誰配哪個角色：標籤自己寫的為準，其次是 AniList 的角色表，都沒有才看下載過的離線資料（`offline.rs`）。只讀已經查到的，不查網路，也不另外存。
//! 寧可留白：舞台、真人與廣播劇的角色是別人演的，重製版會換人，所以專輯和動畫要說得上是同一部。
use super::offline::{Offline, Work};
use super::{judge, store, view};
use crate::library::{self as lib, Result};
use crate::{discs, editions, names};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// 一部動畫、它的角色表，以及音樂庫裡說得上是這一部的專輯。
struct Show {
    work: Value,
    /// 角色的名稱、日文聲優，以及是不是從離線資料補的（或照它改了姓名的順序）
    cast: Vec<(String, Vec<String>, bool)>,
    albums: HashSet<i64>,
    /// 其中寫明是動畫的；只寫作品名稱的可能是別種演出，不能用來認角色
    clear: HashSet<i64>,
}

/// 這張專輯說的是不是這一部動畫：在播出前後一年內，而且不是舞台、真人、遊戲或廣播劇。
/// 別種演出列不完，所以反過來，作品名稱緊接在前面的字要認得；沒有字的（「けいおん! サウンドトラック」）回傳 `Some(false)`，可能是別種演出。
fn fits(title: &str, name: &str, year: Option<i64>, show: &Value) -> Option<bool> {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)舞台|ステージ|\bstage\b|演劇|ミュージカル|musical|歌劇|歌舞伎|スペクタクル|劇団|実写|live[\s\-]*action|ライ[ブヴ][・\s]*アクション|朗読|ドラマ|次元").expect("內建的規則"));
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:TV|テレビ|アニメ(?:ーション)?|劇場版?|映画|OVA|OAD|anime|animation|オリジナル|シリーズ|[・「『(（【\[])*$").expect("內建的規則"));
    static ANIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)アニメ|anime|animation|劇場版|OVA|OAD").expect("內建的規則"));
    let parts: Vec<&str> = title.split(name).collect(); // 作品自己的名稱裡可以有這些字
    let rest = parts.join(" ");
    let (last, before) = parts.split_last()?;
    let led = before.iter().all(|x| KNOWN.is_match(x.trim_end().rsplit(|c: char| c.is_whitespace() || "」』)）】]/／|:：".contains(c)).next().unwrap_or("")));
    let cinema = rest.contains("映画") || rest.contains("劇場版");
    let anime = ANIME.is_match(&rest);
    let ok = !before.is_empty() && led && !OTHER.is_match(&rest) && !last.contains(['「', '『']) && judge::kind_fits(judge::work_kind(&rest), "anime")
        // 真人電影也寫「映画」，而且常常和動畫電影差一年
        && (!cinema || (anime && s(show, "format") == "MOVIE"))
        && year.zip(show["year"].as_i64()).is_some_and(|(album, show)| (show - 1..=show + 1).contains(&album));
    ok.then_some(anime)
}

/// 離線資料裡，這張專輯說得上是哪幾部。同名的（重製版、電影版）看年份；分不出來的一起算，配音不同的角色就留白。
fn offline(title: &str, name: &str, year: Option<i64>, all: &[Work]) -> Option<(Vec<i64>, Show)> {
    // 舊動畫的復刻盤寫的是現在的年份，會剛好碰上重製版
    static AGAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)復刻|再発|再販|リマスター|remaster|reissue|リイシュー|アンコール|周年|anniversary|memorial|メモリアル|complete|コンプリート|box|ベスト|best|全史|全集|全曲|大全|完全版|名曲|名作|懐か|昭和|平成|旧作|復活|秘蔵|アーカイ[ブヴ]|archive|ヒストリー|history|ゴールデン|golden|廉価|新装|animex|hqcd|shm-cd|blu-spec|アナログ|カセット|\bLP|シングル[・\s]*コレクション").expect("內建的規則"));
    // 寫了更早的年份，例如「2001年版」
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").expect("內建的規則"));
    let mut clear = true;
    let mut mine: Vec<&Work> = all.iter().filter(|w| fits(title, name, year, &json!({"year": w.year, "format": w.format})).inspect(|c| clear &= c).is_some()).collect();
    // 寫明是 TV 的，不看同一兩年的劇場版與 OVA
    static TV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"TV|テレビ").expect("內建的規則"));
    if TV.is_match(&title.replace(name, "")) && mine.iter().any(|w| w.format == "TV") {
        mine.retain(|w| w.format == "TV");
    }
    let first = mine.first()?;
    let rest = title.replace(name, "");
    let old = |r: &str| YEAR.find_iter(r).any(|m| m.len() == 4 && m.as_str().parse().is_ok_and(|y: i64| (1960..first.year - 1).contains(&y)));
    if all.iter().any(|w| w.year < first.year - 1) && (AGAIN.is_match(&rest) || old(&rest)) {
        return None;
    }
    let mut cast: Vec<(String, Vec<String>, bool)> = Vec::new();
    // 長篇有上千個角色，所以記著位置，不要一個一個找
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut lost = HashSet::new();
    for (name, cv) in mine.iter().flat_map(|w| &w.cast) {
        match at.entry(names::key(name)) {
            // 同一部裡有兩個同名的，或另一部是別人配的
            Entry::Occupied(i) => if cast[*i.get()].1 != *cv { lost.insert(*i.get()); },
            Entry::Vacant(i) => { i.insert(cast.len()); cast.push((name.clone(), cv.clone(), true)) }
        }
    }
    lost.into_iter().for_each(|i| cast[i].1.clear());
    let work = json!({"key": judge::tkey(name), "title": first.title, "year": first.year});
    Some((mine.iter().map(|w| w.id).collect(), Show { work, cast, albums: HashSet::new(), clear: HashSet::from_iter(clear.then_some(0)) }))
}

/// 使用者說不要配對，或自己選了另一部的，角色表不能用。
fn chosen(db: &Connection, key: &str, show: &Value) -> Result<bool> {
    let Some(x) = store::get(db, "work", key)?.filter(|x| x.by == "user") else { return Ok(true) };
    Ok(x.state == "ok" && matches!(s(&x.data, "kind"), "anime" | "film") && x.data["year"].as_i64().zip(show["year"].as_i64()).is_some_and(|(a, b)| (a - b).abs() <= 1))
}

/// 角色表裡有這個名字（比對鍵）的動畫。先找字再解析，查過很多部時人物頁才不會變慢。
fn shows(db: &Connection, off: &Offline, who: &str) -> Result<Vec<Show>> {
    let mut q = db.prepare_cached("SELECT key,data FROM x_item WHERE kind='anime' AND state='ok' AND instr(replace(replace(lower(data),' ',''),'＝','='),?)>0").map_err(err)?;
    let known: HashMap<String, Value> = q.query_map([who], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default()))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let mine = off.with(who);
    if known.is_empty() && mine.is_empty() {
        return Ok(Vec::new());
    }
    let mut out: HashMap<String, Show> = HashMap::new();
    let mut spare = Vec::new();
    let mut album = db.prepare_cached("SELECT title,year FROM albums WHERE id=?").map_err(err)?;
    for (key, name, id) in view::works(db)? {
        let show = known.get(&key);
        if show.is_none() && !mine.contains(&key) {
            continue;
        }
        let (title, year): (String, Option<i64>) = album.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        if mine.contains(&key) {
            spare.push((key.clone(), name.clone(), id, title.clone(), year));
        }
        let Some(show) = show else { continue };
        let Some(clear) = fits(&title, &name, year, show) else { continue };
        if !chosen(db, &key, show)? {
            continue;
        }
        let x = out.entry(key).or_insert_with_key(|key| Show {
            work: json!({"key": key, "title": show["title"], "year": show["year"]}),
            cast: judge::list(show, "cast").map(|c| (s(c, "name").to_string(), judge::list(c, "cv").filter_map(Value::as_str).map(str::to_string).collect(), false)).collect(),
            albums: HashSet::new(), clear: HashSet::new(),
        });
        x.albums.insert(id);
        if clear {
            x.clear.insert(id);
        }
    }
    fill(db, off, spare, &mut out)?;
    let mut out: Vec<Show> = out.into_values().collect();
    out.sort_by_key(|x| (x.work["year"].as_i64(), s(&x.work, "key").to_string()));
    Ok(out)
}

/// 用到哪些字，不看順序。
fn letters(x: &str) -> Vec<char> {
    let mut l: Vec<char> = judge::tkey(x).chars().collect();
    l.sort_unstable();
    l
}

/// 用離線資料補：AniList 認得這張專輯是哪一部時，只加它沒有的角色；認不得的自己成一部。
fn fill(db: &Connection, off: &Offline, albums: Vec<(String, String, i64, String, Option<i64>)>, out: &mut HashMap<String, Show>) -> Result<()> {
    let mut all: HashMap<String, Vec<Work>> = HashMap::new();
    for (key, name, id, title, year) in albums {
        if !all.contains_key(&key) {
            all.insert(key.clone(), off.works(&key));
        }
        let Some((ids, new)) = offline(&title, &name, year, &all[&key]) else { continue };
        if !chosen(db, &key, &new.work)? {
            continue;
        }
        if let Some(x) = out.get_mut(&key).filter(|x| x.albums.contains(&id)) {
            // AniList 常把日文的姓名寫反（「ルキア朽木」「美紀藤谷」）：字完全一樣的照 Bangumi 的順序
            let swap = |a: &mut String, b: &String| {
                let new = names::key(a) != names::key(b) && letters(a) == letters(b);
                if new { a.clone_from(b) }
                new
            };
            let mut same: HashMap<Vec<char>, usize> = HashMap::new();
            new.cast.iter().enumerate().for_each(|(i, n)| { same.entry(letters(&n.0)).or_insert(i); });
            // 「恵理」「理恵」都有的是兩個人，不是寫反
            let mut alike: HashMap<Vec<char>, HashSet<String>> = HashMap::new();
            new.cast.iter().for_each(|n| { alike.entry(letters(&n.0)).or_default().insert(names::key(&n.0)); });
            let mut twins: HashMap<Vec<char>, HashSet<String>> = HashMap::new();
            x.cast.iter().filter(|c| !c.2).for_each(|c| { twins.entry(letters(&c.0)).or_default().insert(names::key(&c.0)); });
            same.retain(|k, _| alike[k].len() == 1 && twins.get(k).is_none_or(|t| t.len() == 1));
            // 前一張專輯加進來的本來就是 Bangumi 的寫法
            for c in x.cast.iter_mut().filter(|c| !c.2) {
                if let Some(n) = same.get(&letters(&c.0)).map(|i| &new.cast[*i]) {
                    // 換成 Bangumi 的寫法，也算從它來的
                    c.2 = swap(&mut c.0, &n.0);
                    if let ([a], [b]) = (&mut c.1[..], &n.1[..]) {
                        c.2 |= swap(a, b);
                    }
                }
            }
            // 寫法不同的可能是同一個角色，所以同一位聲優已經有角色的也不加
            let (has, voices): (HashSet<String>, HashSet<String>) = (x.cast.iter().map(|c| names::key(&c.0)).collect(), x.cast.iter().flat_map(|c| &c.1).map(|v| names::key(v)).collect());
            x.cast.extend(new.cast.into_iter().filter(|c| !has.contains(&names::key(&c.0)) && !c.1.iter().any(|v| voices.contains(&names::key(v)))));
            continue;
        }
        let clear = !new.clear.is_empty();
        let x = out.entry(format!("{key} {ids:?}")).or_insert(Show { clear: HashSet::new(), ..new });
        x.albums.insert(id);
        if clear {
            x.clear.insert(id);
        }
    }
    Ok(())
}

/// 他（或這個角色）演出的歌：每張專輯幾首。
fn sung(db: &Connection, id: i64) -> Result<HashMap<i64, i64>> {
    let mut q = db.prepare_cached("SELECT t.album_id,COUNT(DISTINCT t.id) FROM credits c JOIN tracks t ON t.id=c.track_id WHERE c.role='artist' AND (c.person_id=?1 OR c.char_id=?1) GROUP BY t.album_id").map_err(err)?;
    let r = q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 音樂庫裡叫這個名字的人。
fn named(db: &Connection, name: &str) -> Result<Option<i64>> {
    let mut q = db.prepare_cached("SELECT id FROM people WHERE key=? AND n>0").map_err(err)?;
    let mut rows = q.query([names::key(name)]).map_err(err)?;
    rows.next().map_err(err)?.map(|r| r.get(0)).transpose().map_err(err)
}

/// 標籤只寫了角色、沒寫是誰配的：從那部動畫的角色表找。回傳聲優、確定是音樂庫裡這個人時的編號，以及作品。
pub fn voices(db: &Connection, off: &Offline, id: i64, key: &str, name: &str) -> Result<Vec<Voice>> {
    voiced(db, &shows(db, off, key)?, id, key, name)
}

/// 作品或角色；從離線資料來的寫明是 Bangumi。
fn marked(what: &Value, spare: bool) -> Value {
    let mut w = what.clone();
    if spare {
        w["from"] = json!("Bangumi");
    }
    w
}

/// 聲優的名稱、編號與作品。
type Voice = (String, Option<i64>, Value);

fn voiced(db: &Connection, shows: &[Show], id: i64, key: &str, name: &str) -> Result<Vec<Voice>> {
    // 短的、只有英文的名稱常常是歌手（ユイ、Lia）；作過曲、查得到本人的也不是角色
    if name.is_ascii() || key.chars().count() < 4 && !name.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return Ok(Vec::new());
    }
    let real: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM credits WHERE person_id=?1 AND (role<>'artist' OR char_id IS NOT NULL)) OR EXISTS(SELECT 1 FROM credits WHERE char_id=?1)
        OR EXISTS(SELECT 1 FROM x_item WHERE kind='person' AND key=?2 AND state IN ('ok','off'))", (id, key), |r| r.get(0)).map_err(err)?;
    if real || young(db, id)? {
        return Ok(Vec::new());
    }
    let mine = sung(db, id)?;
    let mut out = Vec::new();
    for x in shows.iter().filter(|x| x.clear.iter().any(|a| mine.contains_key(a))) {
        // 有兩位時分不出這首歌是誰
        let mut same = x.cast.iter().filter(|c| names::key(&c.0) == key);
        let (Some((_, cv, spare)), None) = (same.next(), same.next()) else { continue };
        let [actor] = &cv[..] else { continue };
        let k = names::key(actor);
        let who = named(db, actor)?.map(|v| Ok::<_, String>((v, voices_in(db, v)? || on(db, v, x)? || written(db, id, &k)?))).transpose()?;
        out.push((actor.clone(), who.filter(|w| w.1).map(|w| w.0), marked(&x.work, *spare)));
    }
    Ok(out)
}

/// 標籤說過他替角色配音。
fn voices_in(db: &Connection, id: i64) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM credits WHERE person_id=? AND char_id IS NOT NULL)", [id], |r| r.get(0)).map_err(err)
}

/// 他掛名在這部動畫的專輯上。
fn on(db: &Connection, id: i64, show: &Show) -> Result<bool> {
    Ok(sung(db, id)?.keys().any(|a| show.albums.contains(a)))
}

/// 角色的歌，演出者那一欄照原本的寫法（比對鍵）。
fn credited(db: &Connection, char: i64) -> Result<Vec<String>> {
    let mut q = db.prepare_cached("SELECT DISTINCT t.artist FROM credits c JOIN tracks t ON t.id=c.track_id WHERE c.person_id=? AND c.role='artist'").map_err(err)?;
    let all: Vec<Option<String>> = q.query_map([char], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    Ok(all.into_iter().flatten().map(|x| names::key(&x)).collect())
}

/// 也寫了這個聲優，例如「泉こなた(平野綾)」。
fn written(db: &Connection, char: i64, actor: &str) -> Result<bool> {
    Ok(credited(db, char)?.iter().any(|x| x.contains(actor)))
}

/// 唱的是小時候的他，例如「衛宮切嗣(少年時代)」：常常是另一位配的，角色表只有長大的。
fn young(db: &Connection, char: i64) -> Result<bool> {
    static YOUNG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[](?:[^()\[\]]*)(?:幼|時代|少年期|少女期|子ども|子供|こども|child|young)").expect("內建的規則"));
    Ok(credited(db, char)?.iter().any(|x| YOUNG.is_match(x)))
}

/// 他配過的角色：標籤寫的，加上音樂庫裡有的動畫。各有哪些專輯、屬於哪些作品；有歌的在前。
pub fn roles(db: &Connection, who: &Offline, id: i64, key: &str) -> Result<Vec<Value>> {
    struct Role { name: String, id: Option<i64>, songs: HashMap<i64, i64>, works: Vec<Value>, spare: bool }
    let mut out: Vec<(String, Role)> = Vec::new();
    let mut q = db.prepare_cached("SELECT p.key,p.name,p.id,t.album_id,COUNT(DISTINCT t.id) FROM credits c JOIN people p ON p.id=c.char_id JOIN tracks t ON t.id=c.track_id WHERE c.person_id=? GROUP BY p.id,t.album_id ORDER BY p.id").map_err(err)?;
    let mut rows = q.query([id]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (k, name, char, album, n): (String, String, i64, i64, i64) = r.try_into().map_err(err)?;
        if out.last().is_none_or(|x| x.0 != k) {
            out.push((k, Role { name, id: Some(char), songs: HashMap::new(), works: Vec::new(), spare: false }));
        }
        out.last_mut().expect("剛放進去").1.songs.insert(album, n);
    }
    let off = store::get(db, "person", key)?.is_some_and(|x| x.state == "off");
    let shows = if off { Vec::new() } else { shows(db, who, key)? };
    // 他在每一部配的角色；標籤只寫了角色的歌也算他的。角色和聲優同名的是本人客串
    let mut found = Vec::new();
    let mut actor = !out.is_empty();
    for x in &shows {
        for (name, _, spare) in x.cast.iter().filter(|c| names::key(&c.0) != key && c.1.iter().any(|v| names::key(v) == key)) {
            let k = names::key(name);
            let char = match named(db, name)? {
                Some(i) => voiced(db, std::slice::from_ref(x), i, &k, name)?.into_iter().find(|v| names::key(&v.0) == key).map(|v| (i, v.1)),
                None => None,
            };
            actor |= char.is_some_and(|c| c.1 == Some(id));
            found.push((x, k, name, char.map(|c| c.0), *spare));
        }
    }
    // 這一部的專輯上標籤只寫了一個角色、角色表也只多出一個：是同一個，寫法不同（「高木さん」和「高木」）
    let alone: HashMap<&str, Option<usize>> = shows.iter().map(|x| {
        let here = |k: &str| found.iter().any(|f| f.0.work["key"] == x.work["key"] && f.1 == k);
        let mine: Vec<usize> = (0..out.len()).filter(|i| !here(&out[*i].0) && out[*i].1.songs.keys().any(|a| x.albums.contains(a))).collect();
        let more = found.iter().filter(|f| f.0.work["key"] == x.work["key"] && !out.iter().any(|r| r.0 == f.1)).count();
        (s(&x.work, "key"), mine.first().copied().filter(|_| mine.len() == 1 && more == 1))
    }).collect();
    // 同名的人很多：標籤說過他是聲優，或他就在那部動畫的專輯上才算
    for (x, k, name, char, spare) in found {
        if !actor && !on(db, id, x)? {
            continue;
        }
        let at = match out.iter().position(|r| r.0 == k) {
            Some(at) => at,
            None => match alone.get(s(&x.work, "key")).copied().flatten() {
                Some(at) => at,
                None => {
                    let songs = char.map(|i| sung(db, i)).transpose()?.unwrap_or_default().into_iter().filter(|a| x.clear.contains(&a.0)).collect();
                    out.push((k, Role { name: name.clone(), id: char, songs, works: Vec::new(), spare }));
                    out.len() - 1
                }
            },
        };
        // 標籤寫過，或 AniList 也有的，不算補的
        out[at].1.spare &= spare;
        out[at].1.works.push(marked(&x.work, spare));
    }
    let (homes, hidden) = (discs::homes(db)?, editions::hidden(db)?);
    let shown = |r: &Role| r.songs.keys().map(|a| { let a = homes.get(a).unwrap_or(a); *hidden.get(a).unwrap_or(a) }).collect::<HashSet<i64>>();
    // 多片套裝的名稱與年份是整套的
    let every: HashSet<i64> = out.iter().flat_map(|x| shown(&x.1)).collect();
    let every: HashMap<i64, Value> = lib::albums_by_id(db, &every.into_iter().collect::<Vec<_>>())?.into_iter().filter_map(|a| Some((a["id"].as_i64()?, a))).collect();
    let mut list = Vec::new();
    for (_, r) in out {
        let mut albums: Vec<(i64, String, Value)> = shown(&r).iter().filter_map(|id| every.get(id))
            .map(|a| (a["year"].as_i64().unwrap_or(9999), s(a, "title").to_string(), json!({"id": a["id"], "title": a["title"], "year": a["year"]}))).collect();
        albums.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        list.push(marked(&json!({"char": {"id": r.id, "name": r.name}, "n": r.songs.values().sum::<i64>(), "albums": albums.into_iter().map(|a| a.2).collect::<Vec<_>>(), "works": r.works}), r.spare));
    }
    list.sort_by_key(|r| std::cmp::Reverse(r["n"].as_i64()));
    Ok(list)
}

/// 他掛名的專輯提到、還沒查過 AniList 的作品：鍵與名稱。`wanted` 決定哪些要。
pub fn unseen(db: &Connection, id: i64, most: usize, wanted: impl Fn(&str) -> bool) -> Result<Vec<(String, String)>> {
    let mut q = db.prepare_cached("SELECT title FROM albums WHERE id=?").map_err(err)?;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut mine: Vec<i64> = sung(db, id)?.into_keys().collect();
    mine.sort_unstable_by(|a, b| b.cmp(a));
    for album in mine {
        for name in judge::works(&q.query_row([album], |r| r.get::<_, String>(0)).map_err(err)?) {
            let key = judge::tkey(&name);
            if out.len() < most && wanted(&key) && !out.iter().any(|x| x.0 == key) && store::get(db, "anime", &key)?.is_none() && store::get(db, "work", &key)?.is_none_or(|x| x.state != "off") {
                out.push((key, name));
            }
        }
    }
    Ok(out)
}
