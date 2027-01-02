//! 各來源的查詢與整理。只送出名稱、曲長與編號；只留下介面用得到的欄位。
use super::judge::{self, alike, list, tkey, Album, Person};
use super::local::Song;
use super::net::{enc, Fail, Net};
use crate::names;
use serde_json::{json, Map, Value};
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;
use std::path::Path;

type R<T> = Result<T, Fail>;

const MB: &str = "https://musicbrainz.org/ws/2";
const WD: &str = "https://www.wikidata.org/w/api.php?format=json&formatversion=2";
const COMMONS: &str = "https://commons.wikimedia.org/w/api.php?format=json&formatversion=2";
pub(super) const IMAGE: u64 = 12 << 20;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// 外部文字的長度上限，免得異常的回應塞爆介面。
fn cut(x: &str, n: usize) -> String {
    x.chars().filter(|c| !c.is_control() || *c == '\n').take(n).collect()
}

fn text(v: &Value, k: &str, n: usize) -> Value {
    match s(v, k).trim() {
        "" => Value::Null,
        x => json!(cut(x, n)),
    }
}

fn quote(x: &str) -> String {
    format!("\"{}\"", x.replace('\\', r"\\").replace('"', "\\\""))
}

pub fn none_if_missing<T>(r: R<T>) -> R<Option<T>> {
    match r {
        Ok(x) => Ok(Some(x)),
        Err(Fail::Missing) => Ok(None),
        Err(e) => Err(e),
    }
}

// ---------- MusicBrainz：發行 ----------

/// 用編號拿的，回來的要真的是一筆資料；空的當作沒有查成，已經有的才不會被蓋掉。
fn real(r: Value) -> R<Value> {
    if r["id"].is_string() || r["id"].is_number() { Ok(r) } else { Err(Fail::Bad("沒有內容".into())) }
}

pub fn release(net: &Net, id: &str) -> R<Value> {
    real(net.json(&format!("{MB}/release/{id}?fmt=json&inc=artist-credits+labels+recordings+release-groups+aliases+artist-rels+recording-level-rels+work-rels+work-level-rels"))?)
}

fn search_release(net: &Net, q: &str, limit: usize) -> R<Vec<Value>> {
    let r = net.json(&format!("{MB}/release/?fmt=json&limit={limit}&query={}", enc(q)))?;
    Ok(list(&r, "releases").cloned().collect())
}

/// 搜尋時去掉「初回限定盤」這類版本標示。
pub(super) fn plain_title(t: &str) -> String {
    let mut out = t.to_string();
    for (a, b) in [('[', ']'), ('【', '】'), ('(', ')'), ('（', '）')] {
        while let Some((i, j)) = out.rfind(a).and_then(|i| out[i..].find(b).map(|j| (i, i + j + b.len_utf8()))) {
            let inner = &out[i..j];
            if !["盤", "限定", "ハイレゾ", "Hi-Res", "Disc", "DISC", "Edition", "edition", "特典", "Remaster"].iter().any(|x| inner.contains(x)) {
                break;
            }
            out.replace_range(i..j, "");
        }
    }
    let out = out.trim();
    if out.is_empty() { t.to_string() } else { out.to_string() }
}

pub fn release_options(list: &[Value]) -> Value {
    Value::Array(list.iter().map(|r| {
        let label = &r["label-info"][0];
        json!({"ref": s(r, "id"), "title": text(r, "title", 200), "artist": cut(&judge::list(r, "artist-credit").map(|c| s(c, "name")).collect::<Vec<_>>().join("、"), 200),
               "date": text(r, "date", 10), "tracks": judge::track_count(r), "catalog": text(label, "catalog-number", 60), "country": text(r, "country", 4)})
    }).collect())
}

pub enum Found {
    /// 對應到的發行、是否確定是這個版本
    Yes(Box<Value>, bool),
    No(Value),
}

/// 品番的查詢；資料庫裡的品番多半有連字號。
fn by_catalog(a: &Album) -> Option<String> {
    let i = a.catalog.find(|c: char| c.is_ascii_digit()).unwrap_or(0);
    (!a.catalog.is_empty()).then(|| format!("catno:{} OR catno:{}", quote(&format!("{}-{}", &a.catalog[..i], &a.catalog[i..])), quote(&a.catalog)))
}

/// 名稱與曲數的查詢；曲數也看單一片光碟，附 DVD 的版本才找得到。資料夾名不送出去。
fn by_title(a: &Album) -> Option<String> {
    let n = a.tracks.len();
    a.named.then(|| format!("release:{} AND (tracks:{n} OR tracksmedium:{n})", quote(&plain_title(&a.title))))
}

/// 名稱找不到時再查一次：去掉副標題與括號的名稱，或同一位演出者曲數相同的。
/// 好幾片的另外只用名稱找：對方搜尋的 `tracks` 把曲數相同的光碟只算一次（13＋13 首是 13），附的 DVD 也算進去。
fn by_rest(a: &Album) -> Option<String> {
    let n = a.tracks.len();
    let short = crate::radio::base(&a.title);
    let mut any = Vec::new();
    if a.named && tkey(short) != tkey(&plain_title(&a.title)) && tkey(short).chars().count() >= 3 {
        any.push(format!("release:{}", quote(short)));
    }
    if n >= 8 && !a.artist.is_empty() && a.names.contains(&names::key(&a.artist)) {
        any.push(format!("artist:{0} OR creditname:{0}", quote(&a.artist)));
    }
    let rest = (!any.is_empty()).then(|| format!("({}) AND (tracks:{n} OR tracksmedium:{n})", any.join(" OR ")));
    let set = (a.named && a.discs > 1).then(|| format!("release:{} AND mediums:[2 TO 99]", quote(&plain_title(&a.title))));
    match (rest, set) {
        (Some(x), Some(y)) => Some(format!("({x}) OR ({y})")),
        (x, y) => x.or(y),
    }
}

/// 前面都沒有配到時的最後一次查詢，以及值得比對的。
pub fn last_try(a: &Album, get: impl Fn(&str) -> R<Value>) -> R<Vec<Value>> {
    let Some(q) = by_rest(a) else { return Ok(Vec::new()) };
    let r = get(&format!("{MB}/release/?fmt=json&limit=100&query={}", enc(&q)))?;
    let all: Vec<Value> = list(&r, "releases").filter(|r| judge::worth(a, r) > 0.0 || judge::maybe(a, r)).cloned().collect();
    let mut hits = worthy(a, &all);
    hits.extend(all.iter().filter(|r| judge::worth(a, r) == 0.0).take(3).cloned());
    hits.truncate(4);
    Ok(hits)
}

fn by_name(name: &str) -> String {
    format!("artist:{0} OR alias:{0}", quote(name))
}

#[derive(Clone, Copy, PartialEq)]
pub enum By {
    Catalog,
    Title,
}

impl By {
    pub fn query(self, a: &Album) -> Option<String> {
        if self == By::Catalog { by_catalog(a) } else { by_title(a) }
    }
}

/// 把好幾個查詢併成一次；太長或太多就分開。回傳每一次包含哪幾個。
pub fn pack(list: Vec<(usize, String)>, most: usize) -> Vec<(Vec<usize>, String)> {
    let mut out: Vec<(Vec<usize>, String)> = Vec::new();
    for (i, q) in list {
        match out.last_mut().filter(|x| x.0.len() < most && enc(&x.1).len() + enc(&q).len() < 5000) {
            Some(x) => {
                x.0.push(i);
                x.1 += &format!(" OR ({q})");
            }
            None => out.push((vec![i], format!("({q})"))),
        }
    }
    out
}

/// 合併查詢的結果，以及是不是全部都拿到了（一次最多 100 筆）。
pub fn many_releases(net: &Net, q: &str) -> R<(Vec<Value>, bool)> {
    let r = net.json(&format!("{MB}/release/?fmt=json&limit=100&query={}", enc(q)))?;
    let all: Vec<Value> = list(&r, "releases").cloned().collect();
    let whole = r["count"].as_u64().unwrap_or(0) <= all.len() as u64;
    Ok((all, whole))
}

/// 一位演出者的發行，內容和逐張查詢相同；一次可以拿到幾十張。
pub fn releases_of(net: &Net, artist: &str, offset: usize) -> R<Value> {
    net.json(&format!("{MB}/release?fmt=json&limit=100&offset={offset}&artist={artist}&inc=aliases+artist-credits+labels+recordings+release-groups+media+artist-rels+recording-level-rels+work-rels+work-level-rels"))
}

/// 最像的那一個；差不多像的分屬不同專輯時不選。
pub fn choose(mut good: Vec<(judge::Verdict, Value)>) -> Option<(Value, bool)> {
    good.sort_by(|x, y| y.0.score.total_cmp(&x.0.score));
    let group = |r: &Value| s(&r["release-group"], "id").to_string();
    let clash = good.len() > 1 && good.iter().skip(1).any(|g| good[0].0.score - g.0.score < 0.15 && group(&g.1) != group(&good[0].1));
    good.into_iter().next().filter(|_| !clash).map(|(v, r)| (r, v.edition))
}

/// 值得查完整內容的，最像的在前。
pub fn worthy(a: &Album, list: &[Value]) -> Vec<Value> {
    let mut all: Vec<(f64, &Value)> = list.iter().map(|r| (judge::worth(a, r), r)).filter(|x| x.0 > 0.0).collect();
    all.sort_by(|x, y| y.0.total_cmp(&x.0));
    all.into_iter().take(3).map(|x| x.1.clone()).collect()
}

/// 找出最像的發行。
pub fn find_release(net: &Net, a: &Album) -> R<Found> {
    let (mut seen, mut all): (HashSet<String>, Vec<Value>) = Default::default();
    let mut good: Vec<(judge::Verdict, Value)> = Vec::new();
    for q in [by_catalog(a), by_title(a)].into_iter().flatten() {
        let list: Vec<Value> = search_release(net, &q, 12)?.into_iter().filter(|r| seen.insert(s(r, "id").to_string())).collect();
        all.extend(list.iter().cloned());
        for r in worthy(a, &list) {
            let Some(full) = none_if_missing(release(net, s(&r, "id")))? else { continue };
            let v = judge::album(a, &full);
            if v.ok {
                let done = v.edition;
                good.push((v, full));
                if done {
                    break;
                }
            }
        }
        if good.iter().any(|g| g.0.edition) {
            break;
        }
    }
    if good.is_empty() {
        for r in last_try(a, |url| net.json(url))?.into_iter().filter(|r| !seen.contains(s(r, "id"))) {
            let Some(full) = none_if_missing(release(net, s(&r, "id")))? else { continue };
            let v = judge::album(a, &full);
            all.push(r);
            if v.ok {
                good.push((v, full));
            }
        }
    }
    all.truncate(12);
    Ok(match choose(good) {
        Some((r, edition)) => Found::Yes(Box::new(r), edition),
        None => Found::No(release_options(&all)),
    })
}

/// 使用者自己輸入關鍵字時的候選。
pub fn release_search(net: &Net, q: &str) -> R<Value> {
    Ok(release_options(&search_release(net, &format!("release:{0} OR artist:{0} OR catno:{0}", quote(q)), 20)?))
}

/// 整理成介面要的樣子。不確定版本時，只留同一張專輯各版本都相同的資訊。
pub fn release_data(r: &Value, edition: bool) -> Value {
    let group = &r["release-group"];
    let label = &r["label-info"][0];
    let mut kinds: Vec<&str> = list(group, "secondary-types").filter_map(Value::as_str).collect();
    kinds.insert(0, s(group, "primary-type"));
    let mut formats: Vec<(String, usize)> = Vec::new();
    for m in list(r, "media") {
        let f = cut(s(m, "format"), 40);
        match formats.iter_mut().find(|x| x.0 == f) {
            Some(x) => x.1 += 1,
            None => formats.push((f, 1)),
        }
    }
    let staff: Vec<Value> = judge::staff(r).into_iter().take(400).map(|x| json!({"role": cut(&x.role, 80), "name": cut(&x.name, 120), "ref": x.id})).collect();
    let mut out = json!({"title": text(r, "title", 300), "group": s(group, "id"), "first": text(group, "first-release-date", 10),
                         "types": kinds.into_iter().filter(|k| !k.is_empty()).collect::<Vec<_>>(), "staff": staff, "edition": edition,
                         "front": r["cover-art-archive"]["front"] == true});
    if edition {
        let extra = json!({"date": text(r, "date", 10), "country": text(r, "country", 4), "barcode": text(r, "barcode", 20), "label": text(&label["label"], "name", 120),
                           "catalog": text(label, "catalog-number", 60), "formats": formats.iter().filter(|x| !x.0.is_empty()).map(|x| json!([x.0, x.1])).collect::<Vec<_>>()});
        if let (Value::Object(o), Value::Object(e)) = (&mut out, extra) {
            o.extend(e);
        }
    }
    out
}

/// 發行裡能和本機人名對上的人。同一個名字對到兩個編號時不算。
pub fn hints(a: &Album, r: &Value) -> Vec<(String, String)> {
    let mut at: HashMap<&String, HashSet<String>> = HashMap::new();
    let all = judge::credited(r);
    for (id, keys) in &all {
        for k in keys.iter().filter(|k| a.names.contains(*k)) {
            at.entry(k).or_default().insert(id.clone());
        }
    }
    let mut out: Vec<_> = at.into_iter().filter(|x| x.1.len() == 1).filter_map(|(k, v)| Some((k.clone(), v.into_iter().next()?))).collect();
    out.sort();
    out
}

/// 補封面：先看這個版本，再看同一張專輯的其他版本。回傳縮圖代號與來源頁面。
pub fn front(net: &Net, id: &str, data: &Value, cache: &Path) -> R<Option<(String, String)>> {
    let group = s(data, "group");
    let mut from = Vec::new();
    if data["front"] == true {
        from.push(("release", id));
    }
    if !group.is_empty() {
        from.push(("release-group", group));
    }
    for (kind, id) in from {
        if let Some(b) = none_if_missing(net.fetch(&format!("https://coverartarchive.org/{kind}/{id}/front-1200"), None, IMAGE))? {
            if let Some(h) = crate::tags::outside_image(&b, cache) {
                return Ok(Some((h, format!("https://musicbrainz.org/{kind}/{id}/cover-art"))));
            }
        }
    }
    Ok(None)
}

// ---------- MusicBrainz：人物 ----------

fn artist_url(id: &str) -> String {
    format!("{MB}/artist/{id}?fmt=json&inc=aliases+url-rels+artist-rels+release-groups")
}

pub fn artist(net: &Net, id: &str) -> R<Value> {
    real(net.json(&artist_url(id))?)
}

fn search_artist(net: &Net, q: &str) -> R<Vec<Value>> {
    let r = net.json(&format!("{MB}/artist/?fmt=json&limit=12&query={}", enc(q)))?;
    Ok(list(&r, "artists").cloned().collect())
}

pub fn artist_options(all: &[Value]) -> Value {
    Value::Array(all.iter().map(|a| json!({"ref": s(a, "id"), "title": text(a, "name", 200), "note": text(a, "disambiguation", 200), "type": text(a, "type", 20),
        "area": text(&a["area"], "name", 60), "date": text(&a["life-span"], "begin", 10)})).collect())
}

pub fn artist_search(net: &Net, q: &str) -> R<Value> {
    Ok(artist_options(&search_artist(net, &format!("artist:{0} OR alias:{0}", quote(q)))?))
}

/// 同名的人要有佐證才採用；佐證指向兩個人時也不採用。
pub fn find_artist(net: &Net, p: &Person) -> R<Found> {
    prove(p, &search_artist(net, &by_name(&p.name))?, |url| net.json(url))
}

/// `get` 送出一個查詢並拿回 JSON。
pub fn prove(p: &Person, all: &[Value], get: impl Fn(&str) -> R<Value>) -> R<Found> {
    let mut good = Vec::new();
    let same: Vec<&str> = all.iter().filter(|a| judge::same_name(p, a) && (s(a, "type") == "Character") == p.is_char).map(|a| s(a, "id")).filter(|id| super::local::is_mbid(id)).collect();
    let mut more = false;
    for id in same.iter().take(4) {
        if let Some(full) = none_if_missing(get(&artist_url(id)))? {
            // 一次只給 25 張，可能還有
            more |= list(&full, "release-groups").count() >= 25;
            if judge::person(p, &full) {
                good.push(full);
            }
        }
    }
    if good.is_empty() && !same.is_empty() && !p.is_char {
        if let Some(id) = by_songs(p, &same, more, &get)? {
            good.extend(none_if_missing(get(&artist_url(&id)))?.filter(|a| judge::same_name(p, a)));
        }
    }
    Ok(match (good.len(), good.pop()) {
        (1, Some(a)) => Found::Yes(Box::new(a), true),
        _ => Found::No(artist_options(all)),
    })
}

/// 用掛名的歌分辨是同名的哪一位：作曲、作詞的人多半沒有自己的專輯，但作品登記在他名下。
/// 一次問完所有同名的人；兩位以上都說得通時不採用。
fn by_songs(p: &Person, ids: &[&str], more: bool, get: &impl Fn(&str) -> R<Value>) -> R<Option<String>> {
    let ids = &ids[..ids.len().min(12)];
    let who = format!("arid:({})", ids.join(" OR "));
    let any = |field: &str, titles: &mut dyn Iterator<Item = &String>| titles.map(|t| format!("{field}:{}", quote(t))).collect::<Vec<_>>().join(" OR ");
    let ask = |kind: &str, words: String| Ok::<_, Fail>(none_if_missing(get(&format!("{MB}/{kind}/?fmt=json&limit=100&query={}", enc(&format!("{who} AND ({words})")))))?.unwrap_or_default());
    let mut hits: HashMap<String, BTreeMap<String, bool>> = HashMap::new();
    let mut asked = 0;
    let settle = |hits: &HashMap<String, BTreeMap<String, bool>>, asked: usize| {
        let good: Vec<&String> = hits.iter().filter(|h| judge::convincing(h.1, asked, ids.len() == 1)).map(|h| h.0).collect();
        // 只有一位說得通，而且別人連一首都沒有碰到
        (good.len() == 1 && hits.len() == 1).then(|| good[0].clone())
    };
    for made in [true, false] {
        let songs = judge::telling(p, made);
        if songs.is_empty() {
            continue;
        }
        asked += songs.len();
        let (kind, field) = if made { ("work", "work") } else { ("recording", "recording") };
        let r = ask(kind, any(field, &mut songs.iter().map(|x| &x.1)))?;
        for w in list(&r, if made { "works" } else { "recordings" }) {
            let names: HashSet<String> = [s(w, "title")].into_iter().chain(list(w, "aliases").map(|a| s(a, "name"))).map(|t| tkey(crate::radio::plain(t))).collect();
            let Some((key, _, durs)) = songs.iter().find(|x| names.contains(&x.0)) else { continue };
            let len = w["length"].as_f64().unwrap_or(0.0) / 1000.0;
            let same = len > 0.0 && durs.iter().any(|d| *d > 0.0 && (d - len).abs() <= 3.0);
            let people: HashSet<&str> = if made { list(w, "relations").map(|r| s(&r["artist"], "id")).collect() } else { list(w, "artist-credit").map(|c| s(&c["artist"], "id")).collect() };
            for id in people.into_iter().filter(|id| ids.contains(id)) {
                *hits.entry(id.to_string()).or_default().entry(key.clone()).or_default() |= same;
            }
        }
        if let Some(id) = settle(&hits, asked) {
            return Ok(Some(id));
        }
    }
    if more && !p.titles.is_empty() {
        let mut titles: Vec<&String> = p.titles.iter().collect();
        titles.sort_by_key(|t| std::cmp::Reverse(t.chars().count().min(30)));
        titles.truncate(12);
        let r = ask("release-group", any("releasegroup", &mut titles.into_iter()))?;
        let good: Vec<&&str> = ids.iter().filter(|id| judge::shared_albums(p, list(&r, "release-groups").filter(|g| list(g, "artist-credit").any(|c| s(&c["artist"], "id") == **id)))).collect();
        if let [id] = good[..] {
            return Ok(Some(id.to_string()));
        }
    }
    Ok(None)
}

fn many_artists(net: &Net, q: &str) -> R<(Vec<Value>, bool)> {
    let r = net.json(&format!("{MB}/artist/?fmt=json&limit=100&query={}", enc(q)))?;
    let all: Vec<Value> = list(&r, "artists").cloned().collect();
    let whole = r["count"].as_u64().unwrap_or(0) <= all.len() as u64;
    Ok((all, whole))
}

/// 已知編號的一批人；有名稱、別名、生日，沒有團體關係與連結。
pub fn artists_by_id(net: &Net, ids: &[String]) -> R<Vec<Value>> {
    Ok(many_artists(net, &format!("arid:({})", ids.join(" OR ")))?.0)
}

/// 一次查好幾個名字。
pub fn artists_by_name(net: &Net, q: &str) -> R<(Vec<Value>, bool)> {
    many_artists(net, q)
}

pub fn name_query(p: &Person) -> String {
    by_name(&p.name)
}

pub fn artist_data(a: &Value) -> Value {
    let own = names::key(s(a, "name"));
    let mut seen = HashSet::from([own]);
    let proper: HashSet<&str> = judge::other_names(a).collect();
    let aliases: Vec<String> = list(a, "aliases").filter(|x| s(x, "type") != "Search hint").map(|x| s(x, "name")).filter(|x| proper.contains(x)).map(|x| cut(x, 120))
        .filter(|x| !x.is_empty() && seen.insert(names::key(x))).take(30).collect();
    let mut seen = HashSet::new();
    let rels: Vec<Value> = list(a, "relations").filter(|r| s(r, "target-type") == "artist")
        .filter(|r| seen.insert((s(r, "type").to_string(), s(&r["artist"], "id").to_string()))).take(600)
        .map(|r| json!({"type": cut(s(r, "type"), 60), "back": s(r, "direction") == "backward", "ref": s(&r["artist"], "id"), "name": cut(s(&r["artist"], "name"), 120), "ended": r["ended"] == true}))
        .collect();
    let life = &a["life-span"];
    json!({"name": text(a, "name", 200), "sort": text(a, "sort-name", 200), "type": text(a, "type", 20), "begin": text(life, "begin", 10), "end": text(life, "end", 10), "ended": life["ended"] == true,
           "area": text(&a["area"], "name", 60), "aliases": aliases, "rels": rels})
}

/// MusicBrainz 指到的 Wikidata 編號。
pub fn qid(a: &Value) -> Option<String> {
    let mut all = list(a, "relations").filter(|r| s(r, "type") == "wikidata").filter_map(|r| s(&r["url"], "resource").rsplit('/').next()).filter(|q| is_qid(q));
    all.next().map(str::to_string)
}

pub fn is_qid(q: &str) -> bool {
    q.len() > 1 && q.len() < 16 && q.starts_with('Q') && q[1..].bytes().all(|b| b.is_ascii_digit())
}

// ---------- Wikidata、Wikipedia、Commons ----------

/// Wikidata 上登記了這些 MusicBrainz 編號的項目，一次可以查一百個；查詢服務不通時改用搜尋。
pub fn wikidata_ids(net: &Net, mbids: &[String]) -> R<HashMap<String, String>> {
    let mbids: Vec<String> = mbids.iter().filter(|m| super::local::is_mbid(m)).cloned().collect();
    let mut out = HashMap::new();
    for part in mbids.chunks(100) {
        let q = format!("SELECT ?m ?i WHERE {{ VALUES ?m {{ {} }} ?i wdt:P434 ?m }}", part.iter().map(|m| format!("\"{m}\"")).collect::<Vec<_>>().join(" "));
        match net.json(&format!("https://query.wikidata.org/sparql?format=json&query={}", enc(&q))) {
            Ok(r) => {
                for b in list(&r["results"], "bindings") {
                    let q = s(&b["i"], "value").rsplit('/').next().unwrap_or_default();
                    if is_qid(q) && part.iter().any(|m| m == s(&b["m"], "value")) {
                        out.entry(s(&b["m"], "value").to_string()).or_insert(q.to_string());
                    }
                }
            }
            Err(Fail::Stopped) => return Err(Fail::Stopped),
            Err(_) => {
                for few in part.chunks(6) {
                    out.extend(search_ids(net, few)?);
                }
            }
        }
    }
    Ok(out)
}

/// 一次最多 6 個（查詢長度有上限）。
fn search_ids(net: &Net, mbids: &[String]) -> R<HashMap<String, String>> {
    let q = format!("haswbstatement:{}", mbids.iter().map(|m| format!("P434={m}")).collect::<Vec<_>>().join("|"));
    let r = net.json(&format!("{WD}&action=query&list=search&srlimit=20&srsearch={}", enc(&q)))?;
    let found: Vec<String> = list(&r["query"], "search").map(|x| s(x, "title").to_string()).filter(|q| is_qid(q)).collect();
    if found.is_empty() {
        return Ok(HashMap::new());
    }
    let all = entities(net, &found, "claims")?;
    let mut out = HashMap::new();
    for (q, e) in &all {
        for v in values(e, "P434") {
            if let Some(m) = v.as_str().filter(|m| mbids.iter().any(|x| x == m)) {
                out.insert(m.to_string(), q.clone());
            }
        }
    }
    Ok(out)
}

fn entities(net: &Net, ids: &[String], props: &str) -> R<HashMap<String, Value>> {
    let mut out = HashMap::new();
    for part in ids.chunks(50) {
        let r = net.json(&format!("{WD}&action=wbgetentities&props={}&languages=zh-tw%7Czh-hant%7Czh%7Cja%7Cen&sitefilter=zhwiki%7Cjawiki%7Cenwiki&ids={}", enc(props), enc(&part.join("|"))))?;
        for (k, v) in r["entities"].as_object().into_iter().flatten() {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(out)
}

fn values<'a>(e: &'a Value, p: &str) -> impl Iterator<Item = &'a Value> {
    list(&e["claims"], p).filter(|c| s(c, "rank") != "deprecated").map(|c| &c["mainsnak"]["datavalue"]["value"])
}

/// 一次處理一批人：簡介依序找繁中、日文、英文，照片只用 Commons 上的。
pub fn wiki(net: &Net, qids: &[String], cache: &Path) -> R<HashMap<String, Value>> {
    let all = entities(net, qids, "claims|sitelinks")?;
    let mut out: HashMap<String, Map<String, Value>> = qids.iter().map(|q| (q.clone(), Map::from_iter([("qid".to_string(), json!(q))]))).collect();
    for (site, lang, tag) in [("zhwiki", "zh", "zh-Hant"), ("jawiki", "ja", "ja"), ("enwiki", "en", "en")] {
        let want: Vec<(&String, &str)> = qids.iter().filter(|q| !out[*q].contains_key("bio"))
            .filter_map(|q| Some((q, all.get(q)?["sitelinks"][site]["title"].as_str()?))).collect();
        for part in want.chunks(20) {
            let titles = part.iter().map(|x| x.1).collect::<Vec<_>>().join("|");
            let zh = if lang == "zh" { "&variant=zh-tw&converttitles=1" } else { "" };
            let r = net.json(&format!("https://{lang}.wikipedia.org/w/api.php?format=json&formatversion=2&action=query&prop=extracts%7Cpageprops%7Cinfo&inprop=url&ppprop=wikibase_item&exintro=1&explaintext=1&exlimit=20&redirects=1{zh}&titles={}", enc(&titles)))?;
            for p in list(&r["query"], "pages") {
                let (q, words) = (s(&p["pageprops"], "wikibase_item"), s(p, "extract").trim());
                if let Some(o) = out.get_mut(q).filter(|_| !words.is_empty()) {
                    o.insert("bio".into(), json!({"text": cut(words, 4000), "lang": tag, "title": text(p, "title", 200), "url": s(p, "fullurl")}));
                }
            }
        }
    }
    let photos: Vec<(String, String)> = qids.iter().filter_map(|q| Some((q.clone(), values(all.get(q)?, "P18").next()?.as_str()?.to_string()))).collect();
    for part in photos.chunks(30) {
        let files = part.iter().map(|x| format!("File:{}", x.1)).collect::<Vec<_>>().join("|");
        let r = net.json(&format!("{COMMONS}&action=query&prop=imageinfo&iiprop=url%7Cextmetadata%7Cmime&iiurlwidth=960&iiextmetadatafilter=Artist%7CLicenseShortName%7CLicenseUrl%7CAttribution&titles={}", enc(&files)))?;
        // 回覆的檔名可能換過寫法
        let renamed: HashMap<&str, &str> = list(&r["query"], "normalized").map(|n| (s(n, "from"), s(n, "to"))).collect();
        for (q, file) in part {
            let name = format!("File:{file}");
            let name = renamed.get(name.as_str()).copied().unwrap_or(&name);
            let Some(info) = list(&r["query"], "pages").find(|p| s(p, "title") == name).map(|p| &p["imageinfo"][0]) else { continue };
            let meta = |k: &str| cut(&strip_html(s(&info["extmetadata"][k], "value")), 300);
            let license = meta("LicenseShortName");
            // 沒有授權資訊的圖不用
            if license.is_empty() || !matches!(s(info, "mime"), "image/jpeg" | "image/png" | "image/webp" | "image/gif" | "image/tiff") {
                continue;
            }
            let Some(b) = (match net.fetch(s(info, "thumburl"), None, IMAGE) {
                Ok(b) => Some(b),
                Err(Fail::Stopped) => return Err(Fail::Stopped),
                Err(Fail::Bad(_) | Fail::Missing) => None,
                // 照片抓不到不能擋住同一批人的簡介
                Err(_) => {
                    out.entry(q.clone()).or_default().insert("later".into(), json!(true));
                    None
                }
            }) else { continue };
            if let Some(h) = crate::tags::outside_image(&b, cache) {
                let author = Some(meta("Artist")).filter(|a| !a.is_empty()).unwrap_or_else(|| meta("Attribution"));
                let p = json!({"cover": h, "file": cut(file, 300), "page": s(info, "descriptionurl"), "author": author, "license": license, "license_url": meta("LicenseUrl")});
                out.entry(q.clone()).or_default().insert("photo".into(), p);
            }
        }
    }
    Ok(out.into_iter().map(|(k, v)| (k, Value::Object(v))).collect())
}

/// Commons 的作者欄位是 HTML；只留文字。顯示時一樣當成純文字。
pub fn strip_html(x: &str) -> String {
    let (mut out, mut inside) = (String::new(), false);
    for c in x.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    for (a, b) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&#160;", " "), ("&nbsp;", " "), ("&amp;", "&")] {
        out = out.replace(a, b);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Wikidata 裡算作動畫、遊戲、影視的類別。
const KINDS: [(&str, &str); 14] = [
    ("Q7889", "game"), ("Q689445", "game"), ("Q865493", "game"), ("Q848991", "game"), ("Q63952888", "anime"), ("Q1107", "anime"), ("Q20650540", "anime"), ("Q581714", "anime"),
    ("Q202866", "anime"), ("Q220898", "anime"), ("Q113687694", "anime"), ("Q11424", "film"), ("Q5398426", "tv"), ("Q229390", "film"),
];

/// 「映画ドラえもん …」連著寫的，有的網站登記時沒有前面的「映画」：照原樣找不到，再去掉找一次。
pub fn with_or_without<'a>(name: &'a str, find: impl Fn(&'a str) -> R<Found>) -> R<Found> {
    let first = find(name)?;
    match name.strip_prefix("映画").filter(|x| matches!(first, Found::No(_)) && tkey(x).chars().count() >= 2) {
        Some(rest) => find(rest),
        None => Ok(first),
    }
}

/// 名稱完全相同、又確定是動畫、遊戲或影視的項目只有一個時才採用。
pub fn wikidata_work(net: &Net, name: &str, hint: judge::Hint) -> R<Found> {
    let r = net.json(&format!("{WD}&action=wbsearchentities&type=item&limit=15&language=ja&uselang=ja&search={}", enc(name)))?;
    let key = tkey(name);
    let ids: Vec<String> = list(&r, "search").filter(|x| tkey(s(&x["match"], "text")) == key || tkey(s(x, "label")) == key).map(|x| s(x, "id").to_string()).filter(|q| is_qid(q)).collect();
    if ids.is_empty() {
        return Ok(Found::No(json!([])));
    }
    let all = entities(net, &ids, "claims|labels|sitelinks")?;
    let mut good = Vec::new();
    for q in &ids {
        let Some(e) = all.get(q) else { continue };
        let Some(kind) = values(e, "P31").filter_map(|v| KINDS.iter().find(|k| k.0 == s(v, "id"))).map(|k| k.1).next() else { continue };
        let label = ["zh-tw", "zh-hant", "ja", "zh", "en"].iter().find_map(|l| e["labels"][l]["value"].as_str()).unwrap_or(name);
        let year = values(e, "P580").chain(values(e, "P577")).filter_map(|v| s(v, "time").get(1..5)?.parse::<i64>().ok()).min();
        good.push(json!({"id": q, "title": e["labels"]["ja"]["value"].as_str().unwrap_or(label), "kind": kind, "year": year, "url": format!("https://www.wikidata.org/wiki/{q}")}));
    }
    // 同名的動畫和遊戲都有時，看專輯名稱寫的是哪一種
    good.retain(|g| hint.in_time(g["year"].as_i64()));
    if let Some(h) = hint.kind.filter(|h| good.len() > 1 && good.iter().any(|g| g["kind"] == **h)) {
        good.retain(|g| g["kind"] == *h);
    }
    Ok(if good.len() == 1 && judge::kind_fits(hint.kind, s(&good[0], "kind")) { Found::Yes(Box::new(good.remove(0)), true) } else { Found::No(Value::Array(good)) })
}

// ---------- AniList ----------

const ANILIST: &str = "https://graphql.anilist.co";
const MEDIA: &str = "query($s:String){Page(perPage:10){media(search:$s,type:ANIME){id type format title{native romaji english} synonyms siteUrl startDate{year} \
    relations{edges{relationType(version:2) node{type title{native romaji} siteUrl startDate{year}}}} \
    characters(perPage:25,sort:[ROLE,RELEVANCE]){edges{role node{id name{native full}} voiceActors(language:JAPANESE){id name{native full}}}} \
    staff(perPage:25){edges{role node{id name{native full}}}}}}}";
const CHARACTER: &str = "query($s:String){Page(perPage:15){characters(search:$s){id name{native full alternative} siteUrl \
    media(perPage:12,sort:POPULARITY_DESC){edges{node{id type format title{native romaji} siteUrl startDate{year}} voiceActors(language:JAPANESE){id name{native full}}}}}}}";

/// GraphQL 的網站出錯時也可以回 200，只是沒有內容：不是查不到，過一陣子再問。
fn page<'a>(r: &'a Value, what: &str) -> R<Vec<&'a Value>> {
    r["data"]["Page"][what].as_array().map(|l| l.iter().collect()).ok_or_else(|| Fail::Bad("沒有內容".into()))
}

fn shown(n: &Value) -> Value {
    let native = text(n, "native", 120);
    if native.is_null() { text(n, "full", 120) } else { native }
}

/// 同一系列的動畫：前作、續作、外傳等，依年份排。
fn series(m: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = list(&m["relations"], "edges").filter(|e| s(&e["node"], "type") == "ANIME" && ["PREQUEL", "SEQUEL", "PARENT", "SIDE_STORY", "SPIN_OFF", "ALTERNATIVE", "SUMMARY", "COMPILATION"].contains(&s(e, "relationType")))
        .map(|e| json!({"title": shown(&e["node"]["title"]), "rel": s(e, "relationType"), "year": e["node"]["startDate"]["year"].as_i64(), "url": s(&e["node"], "siteUrl")})).filter(|x| !x["title"].is_null()).collect();
    out.sort_by_key(|x| x["year"].as_i64().unwrap_or(9999));
    out.truncate(24);
    out
}

/// 名稱只多了年份或「1st season」的是重製版：HUNTER×HUNTER (2011)、フルーツバスケット 1st season。續集與外傳不是。
fn remake(old: &Value, new: &Value) -> bool {
    let year = new["startDate"]["year"].as_i64();
    ["native", "romaji", "english"].iter().any(|l| {
        let (a, b) = (tkey(s(&old["title"], l)), tkey(s(&new["title"], l)));
        !a.is_empty() && b.strip_prefix(&a).is_some_and(|more| judge::remade(more, year))
    })
}

/// 名稱要完全相同；同名的有好幾部時，用專輯上的人確認是哪一部。
pub fn anime(net: &Net, name: &str, people: &HashSet<String>, hint: judge::Hint) -> R<Found> {
    // 專輯寫明是遊戲、連續劇或外國的影片：同名的動畫不是它
    if !judge::kind_fits(hint.kind, "anime") {
        return Ok(Found::No(json!([])));
    }
    let r = net.post(ANILIST, &json!({"query": MEDIA, "variables": {"s": name}}))?;
    let key = tkey(name);
    let all = page(&r, "media")?;
    let named: Vec<&Value> = all.iter().copied().filter(|m| {
        let t = &m["title"];
        [s(t, "native"), s(t, "romaji"), s(t, "english")].into_iter().chain(list(m, "synonyms").filter_map(Value::as_str)).any(|x| tkey(x) == key)
    }).filter(|m| hint.in_time(m["startDate"]["year"].as_i64())).collect();
    let involved = |m: &Value| {
        let cast = list(&m["characters"], "edges").flat_map(|e| list(e, "voiceActors").chain([&e["node"]]));
        cast.chain(list(&m["staff"], "edges").map(|e| &e["node"])).any(|x| people.contains(&names::key(s(&x["name"], "native"))))
    };
    let mut sure: Vec<&Value> = if named.len() == 1 { named.clone() } else { named.iter().copied().filter(|m| involved(m)).collect() };
    // 只有一部同名，上面卻沒有專輯上的人。名單只有前 25 筆，沒看到不一定就不是，所以看得出是別的才改
    if let Some(one) = named.first().copied().filter(|m| named.len() == 1 && !involved(m)) {
        // 完全同名的是舊版，專輯上的人在重製版裡：是重製版
        let mut again: Vec<&Value> = all.iter().copied().filter(|m| remake(one, m) && hint.in_time(m["startDate"]["year"].as_i64()) && involved(m)).collect();
        // 人都沒有對上：專輯離舊版好幾年，重製版剛好在這一兩年
        let since = |m: &Value| hint.year.zip(m["startDate"]["year"].as_i64()).map(|(album, work)| album - work);
        if again.is_empty() && since(one).is_some_and(|n| n > 2) {
            again = all.iter().copied().filter(|m| remake(one, m) && since(m).is_some_and(|n| (0..=2).contains(&n))).collect();
        }
        // 專輯寫「映画」，同名的卻是電視動畫，那時候也沒有這部作品的動畫電影：是真人電影
        let movie = |m: &Value| s(m, "format") == "MOVIE";
        let near = |m: &&Value| movie(m) && ["native", "romaji", "english"].iter().any(|l| tkey(s(&m["title"], l)).split_once(&key).is_some_and(|x| ["", "劇場版", "映画"].contains(&x.0)))
            && hint.year.zip(m["startDate"]["year"].as_i64()).is_none_or(|(album, work)| (album - 2..=album + 1).contains(&work));
        if again.len() == 1 {
            sure = again;
        } else if hint.kind == Some("映画") && !movie(one) && !all.iter().any(near) {
            sure.clear();
        }
    }
    let data = |m: &Value| {
        let cast: Vec<Value> = list(&m["characters"], "edges").map(|e| json!({"name": shown(&e["node"]["name"]), "cv": list(e, "voiceActors").take(3).map(|v| shown(&v["name"])).collect::<Vec<_>>()})).collect();
        json!({"id": m["id"], "title": shown(&m["title"]), "kind": "anime", "format": text(m, "format", 20), "year": m["startDate"]["year"], "url": s(m, "siteUrl"), "cast": cast, "series": series(m), "sure": involved(m)})
    };
    Ok(match sure[..] {
        [m] => Found::Yes(Box::new(data(m)), true),
        _ => Found::No(Value::Array(all.into_iter().map(|m| json!({"id": m["id"], "title": shown(&m["title"]), "kind": "anime", "year": m["startDate"]["year"]})).collect())),
    })
}

/// 角色：名稱相同，而且配音的人和本機 tag 一致。
/// 短的名稱，同一位聲優可能在別部也配過（戸松遥 的「アスナ」），專輯要提到其中一部作品才算。
pub fn character(net: &Net, p: &Person) -> R<Found> {
    let r = net.post(ANILIST, &json!({"query": CHARACTER, "variables": {"s": p.name}}))?;
    let short = p.key.chars().count() <= if han(&p.key) { 2 } else { 3 };
    let mut good = Vec::new();
    for c in page(&r, "characters")? {
        let n = &c["name"];
        let named = [s(n, "native"), s(n, "full")].into_iter().chain(list(n, "alternative").filter_map(Value::as_str)).any(|x| names::key(x) == p.key);
        let voiced = list(&c["media"], "edges").flat_map(|e| list(e, "voiceActors")).any(|v| p.cast.contains(&names::key(s(&v["name"], "native"))));
        let mentioned = || list(&c["media"], "edges").map(|e| tkey(s(&e["node"]["title"], "native"))).any(|t| t.chars().count() > 1 && p.albums.iter().any(|a| a.contains(&t)));
        if named && voiced && (!short || mentioned()) {
            let works: Vec<Value> = list(&c["media"], "edges").map(|e| &e["node"]).filter(|m| s(m, "type") == "ANIME")
                .map(|m| json!({"title": shown(&m["title"]), "year": m["startDate"]["year"], "url": s(m, "siteUrl")})).collect();
            good.push(json!({"id": c["id"], "name": shown(n), "url": s(c, "siteUrl"), "works": works}));
        }
    }
    Ok(if good.len() == 1 { Found::Yes(Box::new(good.remove(0)), true) } else { Found::No(Value::Array(good)) })
}

// ---------- LRCLIB ----------

fn lyrics_data(r: &Value) -> Value {
    json!({"id": r["id"], "title": text(r, "trackName", 200), "artist": text(r, "artistName", 200), "synced": text(r, "syncedLyrics", 60_000), "plain": text(r, "plainLyrics", 40_000),
           "instrumental": r["instrumental"] == true})
}

fn has_words(r: &Value) -> bool {
    !s(r, "syncedLyrics").trim().is_empty() || !s(r, "plainLyrics").trim().is_empty()
}

/// 演奏版沒有歌詞，不必問。
pub fn no_vocal(title: &str) -> bool {
    let t = crate::text::norm(title);
    ["instrumental", "offvocal", "カラオケ", "karaoke", "inst.", "(inst", "withoutvocal", "ボーカルレス", "backtrack"].iter().any(|x| t.contains(x))
}

/// 演唱者寫的是已經查到的其他寫法，例如羅馬字。要剛好是其中一位，只是名字裡有的不算。
fn known_as(song: &Song, r: &Value) -> bool {
    !song.also.is_empty() && names::parse(&[s(r, "artistName")], true).iter().any(|c| song.also.contains(&names::key(&c.name)))
}

fn same_song(song: &Song, r: &Value) -> bool {
    tkey(s(r, "trackName")) == tkey(&song.title) && r["duration"].as_f64().is_some_and(|d| (d - song.dur).abs() <= 3.0)
}

/// `had` 是以前配到的那一份：名字沾得上邊就好。
fn fits(song: &Song, r: &Value, had: bool) -> bool {
    let (who, album) = (s(r, "artistName"), tkey(&song.album));
    // 只是別人名字的一部分時不算；連專輯名稱也一樣的，就是同一首
    let same = !album.is_empty() && tkey(s(r, "albumName")) == album;
    let singer = song.names.iter().filter(|n| n.chars().count() >= 2).any(|n| judge::alone(n, who) || (same || had) && crate::text::norm(who).contains(n.as_str())) || (!song.artist.is_empty() && alike(&song.artist, who) > 0.8);
    singer && same_song(song, r)
}

/// 曲名、演唱者、曲長都要對得上；有同步歌詞的優先。曲名只是檔名時不查。`old` 是以前配到的那一份。
pub fn lyrics(net: &Net, song: &Song, old: Option<&str>) -> R<Found> {
    if !song.named || no_vocal(&song.title) || !(1.0..3600.0).contains(&song.dur) {
        return Ok(Found::No(json!([])));
    }
    let all = song_search(net, &song.title)?;
    let mut good: Vec<(&Value, bool)> = all.iter().filter(|r| has_words(r)).map(|r| (r, fits(song, r, false))).filter(|(r, plain)| *plain || same_song(song, r) && known_as(song, r)).collect();
    // 有時間的優先；日文歌有原文也有羅馬字的時候要原文，再來才是標籤怎麼寫就怎麼寫的
    let kana = |r: &Value| ["syncedLyrics", "plainLyrics"].iter().any(|k| kana(s(r, k)));
    good.sort_by_key(|(r, plain)| (s(r, "syncedLyrics").trim().is_empty(), !kana(r), !plain, ((r["duration"].as_f64().unwrap_or(0.0) - song.dur).abs() * 10.0) as i64));
    if let Some((r, _)) = good.first() {
        return Ok(Found::Yes(Box::new(lyrics_data(r)), true));
    }
    if !song.artist.is_empty() {
        let url = format!("https://lrclib.net/api/get?track_name={}&artist_name={}&album_name={}&duration={:.0}", enc(&song.title), enc(&song.artist), enc(&song.album), song.dur);
        if let Some(r) = none_if_missing(net.json(&url))?.filter(|r| has_words(r) && alike(s(r, "trackName"), &song.title) > 0.8) {
            return Ok(Found::Yes(Box::new(lyrics_data(&r)), true));
        }
    }
    // 「王菲」和「那英 王菲」、「PUFFY」和「Puffy AmiYumi」從名字分不出是不是別人：找不到更好的就留著，原本有的不能不見
    let had = old.map(|id| none_if_missing(lyrics_raw(net, id))).transpose()?.flatten().filter(|r| has_words(r) && fits(song, r, true));
    Ok(had.map_or_else(|| Found::No(json!([])), |r| Found::Yes(Box::new(lyrics_data(&r)), true)))
}

fn song_search(net: &Net, title: &str) -> R<Vec<Value>> {
    let r = none_if_missing(net.json(&format!("https://lrclib.net/api/search?track_name={}", enc(title))))?;
    Ok(r.and_then(|r| r.as_array().cloned()).unwrap_or_default())
}

pub fn lyrics_search(net: &Net, q: &str) -> R<Value> {
    let r = none_if_missing(net.json(&format!("https://lrclib.net/api/search?q={}", enc(q))))?.unwrap_or(Value::Null);
    Ok(Value::Array(r.as_array().into_iter().flatten().filter(|r| has_words(r)).take(20).map(|r| json!({"ref": r["id"].to_string(), "title": text(r, "trackName", 200),
        "artist": text(r, "artistName", 200), "note": text(r, "albumName", 200), "dur": r["duration"], "synced": !s(r, "syncedLyrics").trim().is_empty()})).collect()))
}

fn lyrics_raw(net: &Net, id: &str) -> R<Value> {
    real(net.json(&format!("https://lrclib.net/api/get/{}", enc(id)))?)
}

pub fn lyrics_by_id(net: &Net, id: &str) -> R<Value> {
    Ok(lyrics_data(&lyrics_raw(net, id)?))
}

/// `[01:02.34]歌詞` 轉成 [秒, 歌詞]；同一行可以有好幾個時間。
pub fn lrc(text: &str) -> Vec<(f64, String)> {
    const LINES: usize = 5000;
    let mut out = Vec::new();
    let mut shift = 0.0;
    for line in text.lines().take(LINES) {
        let (mut rest, mut at) = (line.trim(), Vec::new());
        while let Some((tag, tail)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let time = tag.split_once(':').and_then(|(m, x)| Some(m.trim().parse::<u32>().ok()? as f64 * 60.0 + x.trim().replace(':', ".").parse::<f64>().ok().filter(|x| (0.0..100.0).contains(x))?));
            match time {
                Some(t) => at.push(t),
                None if at.is_empty() => {
                    if let Some(ms) = tag.strip_prefix("offset:").and_then(|x| x.trim().parse::<f64>().ok()).filter(|x| x.is_finite()) {
                        shift = ms / 1000.0;
                    }
                }
                None => break,
            }
            rest = tail.trim_start();
        }
        // 逐字時間 <00:12.34> 去掉
        let words: String = strip_words(rest).chars().take(1000).collect();
        let room = LINES - out.len();
        out.extend(at.into_iter().map(|t| ((t - shift).max(0.0), words.clone())).take(room));
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// 同一個時間有好幾行時，是原文加上翻譯或讀音：合成一行，原文在前。
pub fn verses(lines: Vec<(f64, String)>) -> Vec<(f64, Vec<String>)> {
    let mut out: Vec<(f64, Vec<String>)> = Vec::new();
    for (at, words) in lines {
        match out.last_mut().filter(|x| at - x.0 < 0.011) {
            Some(last) => last.1.push(words),
            None => out.push((at, vec![words])),
        }
    }
    // 習慣上原文在第一行；只有第一行整份都是讀音時，才改用有漢字的那一行
    let column = |i: usize| out.iter().filter(|x| x.1.len() > 1).filter_map(|x| x.1.get(i)).filter(|x| !x.is_empty()).collect::<Vec<_>>();
    let most = |l: &[&String], f: &dyn Fn(&str) -> bool| !l.is_empty() && l.iter().filter(|x| f(x)).count() * 5 >= l.len() * 4;
    let first = column(0);
    let main = if most(&first, &|x| reading(x)) { (1..4).find(|i| { let c = column(*i); c.iter().any(|x| kana(x) && han(x)) && !most(&c, &|x| reading(x)) }) } else { None };
    for (_, x) in &mut out {
        if let Some(i) = main.filter(|i| *i < x.len()) {
            x[..=i].rotate_right(1);
        }
        let mut seen = HashSet::new();
        x.retain(|w| !w.is_empty() && seen.insert(w.clone()));
        x.truncate(4);
        if x.is_empty() {
            x.push(String::new());
        }
    }
    out
}

fn kana(x: &str) -> bool {
    x.chars().any(|c| ('\u{3041}'..='\u{30ff}').contains(&c) && c != '・')
}

fn han(x: &str) -> bool {
    x.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// 整行都是讀音：只有假名，或是羅馬拼音。
fn reading(x: &str) -> bool {
    static ROMAJI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[kgsztdnhbpmyrwfjcv]{0,3}[aeiouāīūēōâîûêô]+|n)+$").expect("內建的規則"));
    if !x.is_ascii() && kana(x) {
        return !han(x);
    }
    let x = x.to_lowercase();
    let words: Vec<&str> = x.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
    !words.is_empty() && words.iter().filter(|w| ROMAJI.is_match(w)).count() * 5 >= words.len() * 4
}

fn strip_words(x: &str) -> String {
    let (mut out, mut rest) = (String::new(), x);
    while let Some((a, b)) = rest.split_once('<') {
        out.push_str(a);
        let n = b.bytes().take_while(|c| c.is_ascii_digit() || matches!(c, b':' | b'.')).count();
        match b[n..].strip_prefix('>') {
            Some(tail) if n > 0 => rest = tail,
            _ => {
                out.push('<');
                rest = b;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc() {
        let t = "[ti:x]\n[offset:500]\n[00:01.50]あ\n[00:10.00][01:00.5] い <00:10.10>う<3\n壞掉的行\n[99999:xx]x\n[00:05]";
        assert_eq!(lrc(t), [(1.0, "あ".into()), (4.5, "".into()), (9.5, "い う<3".into()), (60.0, "い う<3".into())]);
        assert!(lrc("只有文字\n沒有時間").is_empty());
    }

    /// 1 MB 的歌詞檔：同一行重複十萬個時間，會把後面的長文字也抄十萬次；滿是「<」時每一個都找到檔尾。
    #[test]
    fn hostile_lrc_stays_small_and_quick() {
        let t = std::time::Instant::now();
        let all = lrc(&format!("{}{}", "[0:1]".repeat(20_000), "あ".repeat(10_000)));
        assert!(!all.is_empty() && all.len() <= 5000 && all.iter().map(|x| x.1.len()).sum::<usize>() < 40 << 20);
        assert_eq!(strip_words(&"<".repeat(1 << 20)).len(), 1 << 20);
        assert_eq!(strip_words("<00:01.2>a<1<00:2>b<>c<x>"), "a<1b<>c<x>");
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }

    #[test]
    fn lines_at_the_same_time_belong_together() {
        let see = |t: &str| verses(lrc(t)).into_iter().map(|x| x.1.join("|")).collect::<Vec<_>>();
        assert_eq!(see("[00:01.00]夜の街\n[00:05.00]走る\n[00:01.00]夜晚的街\n[00:05.00]奔跑"), ["夜の街|夜晚的街", "走る|奔跑"]);
        // 讀音排在前面時，原文仍然放第一
        assert_eq!(see("[00:01.00]yoru no machi\n[00:01.00]夜の街\n[00:01.00]夜晚的街\n[00:05.00]hashiru\n[00:05.00]走る\n[00:05.00]奔跑"), ["夜の街|yoru no machi|夜晚的街", "走る|hashiru|奔跑"]);
        assert_eq!(see("[00:01.00]よるのまち\n[00:01.00]夜の街"), ["夜の街|よるのまち"]);
        // 英文歌的日文翻譯不會變成原文
        assert_eq!(see("[00:01.00]The night is still young\n[00:01.00]夜はまだ若い"), ["The night is still young|夜はまだ若い"]);
        assert_eq!(see("[00:01.00]同じ\n[00:01.00]同じ\n[00:03.00]\n[00:04.00]次"), ["同じ", "", "次"]);
    }

    #[test]
    fn cleans_text() {
        assert_eq!(strip_html(r#"<a href="//x" onclick="alert(1)">山田 &amp; <b>花子</b></a><script>"#), "山田 & 花子");
        assert_eq!(plain_title("星の庭 [初回限定盤] (CD+DVD盤)"), "星の庭");
        assert_eq!(plain_title("Song (feat. X)"), "Song (feat. X)");
        assert!(no_vocal("恋 (Instrumental)") && no_vocal("恋 -off vocal ver.-") && !no_vocal("恋"));
    }

    /// 名字只是別人名字的一部分時不是同一個人；分隔、括號、另一種文字隔開的才是。
    #[test]
    fn a_name_inside_another_name_is_someone_else() {
        let song = |tag: &str| Song { key: String::new(), title: "歌".into(), artist: tag.into(), album: "集".into(), dur: 200.0, path: String::new(), named: true,
                                      names: names::parse(&[tag], true).into_iter().flat_map(|c| [Some(c.name), c.character]).flatten().map(|n| names::key(&n)).collect(), also: Vec::new() };
        let r = |who: &str, album: &str| json!({"trackName": "歌", "artistName": who, "albumName": album, "duration": 200.0});
        for (tag, who) in [("MIKA", "Mika Nakashima"), ("YUI", "Yui Horie"), ("AI", "Aimer"), ("nano", "nano.RIPE"), ("Jay", "Jay-Z"), ("angela", "Angela Aki"), ("TRUE", "DREAMS COME TRUE"), ("美嘉", "中島 美嘉"), ("ナノ", "ナノウ"), ("スミス", "サム・スミス"), ("サム", "サム・スミス"), ("Revolution", "The T.M.Revolution Band"), ("與志子", "中島與志子"), ("那須", "那須與一"), ("斉藤", "斉藤和義"), ("中島", "中島とも子"), ("Eagles", "Eagles of Death Metal"), ("Boston", "Boston Pops Orchestra")] {
            assert!(!fits(&song(tag), &r(who, ""), false), "{tag} {who}");
            // 專輯名稱也一樣，就是同一首
            assert!(fits(&song(tag), &r(who, "集"), false), "{tag} {who}");
        }
        for (tag, who) in [
            ("MIKA", "Mika"), ("MIKA", "MIKA feat. Pharrell Williams"), ("MIKA", "Mika & Ariana Grande"), ("中島美嘉", "Mika Nakashima 中島美嘉"), ("中島美嘉", "中島 美嘉 (Mika Nakashima)"), ("中島美嘉", "中島美嘉×加藤ミリヤ"),
            ("花澤香菜", "千石撫子(CV:花澤香菜)"), ("花澤香菜", "千石撫子 CV花澤香菜"), ("千石撫子 (CV. 花澤香菜)", "Kana Hanazawa (花澤香菜)"), ("花澤香菜", "花澤香菜・戸松遥"), ("戸松遥", "花澤香菜 戸松遥"), ("中島愛", "ランカ・リー＝中島愛"),
            ("豊崎愛生", "放課後ティータイム [平沢唯・秋山澪(CV:豊崎愛生、日笠陽子)]"), ("SawanoHiroyuki[nZk]", "SawanoHiroyuki[nZk]:Aimer"), ("Aimer", "SawanoHiroyuki[nZk]:Aimer"), ("Official髭男dism", "Official髭男dism"),
            ("Foxes", "Zedd ft Foxes"), ("Zedd", "Zedd w/ Foxes"), ("DAOKO", "DAOKO x Kenshi Yonezu"), ("X JAPAN", "X JAPAN feat. HYDE"), ("Jay-Z", "Jay-Z/Linkin Park"), ("Beatles", "The Beatles"), ("Prince", "Prince and the Revolution"),
            ("MAN WITH A MISSION", "MAN WITH A MISSION feat. Patrick Stump"), ("HoneyWorks", "HoneyWorks meets TrySail"), ("Foxes", "Zedd Feat.Foxes"), ("王菲", "陳奕迅 王菲"), ("椎名林檎", "椎名林檎とトータス松本"),
            // 「・」後面是另一個人；CV 直接接英文名；「と」「與」
            ("鏡音リン・鏡音レン", "鏡音リン・レン"), ("鏡音リン", "鏡音リン・レン"), ("サディスティック・ミカ・バンド", "サディスティック・ミカ・バンド・木村カエラ"), ("Pile", "西木野真姫(CV.Pile)"), ("Pile", "西木野真姫 (CV Pile)"), ("Machico", "伊吹翼(C.V.Machico)"),
            ("椎名林檎", "椎名林檎とAI"), ("陶喆", "陶喆與蔡依林"), ("蔡依林", "陶喆與蔡依林"), ("陶喆", "陶喆 與 蔡依林"), ("周杰倫", "周杰倫与费玉清"), ("費玉清", "周杰倫和費玉清"),
            ("椎名林檎", "椎名林檎とのっち"), ("のっち", "椎名林檎とのっち"), ("ビートルズ", "THE BEATLES (ザ・ビートルズ)"), ("AKB48", "AKB48 Team A"), ("LiSA", "LiSA Official"), ("May'n", "シェリル・ノームstarring May'n"), ("Jane Birkin", "Serge Gainsbourg et Jane Birkin"), ("태연", "소녀시대-태연"), ("大橋のぞみ", "藤岡藤巻と大橋のぞみ"), ("サム・スミス", "Sam Smith (サム・スミス)"), ("IU", "아이유 (IU)"), ("μ's", "μ's [高坂穂乃果(CV.新田恵海)]"),
        ] {
            assert!(fits(&song(tag), &r(who, ""), false), "{tag} {who}");
        }
    }

    #[test]
    fn lyrics_must_match_singer_and_length() {
        let song = Song { key: String::new(), title: "恋愛サーキュレーション".into(), artist: "千石撫子 (CV. 花澤香菜)".into(), album: String::new(), dur: 254.0, path: String::new(), named: true, names: vec!["花澤香菜".into(), "千石撫子".into()], also: Vec::new() };
        let r = |who: &str, d: f64| json!({"trackName": "恋愛サーキュレーション", "artistName": who, "duration": d});
        assert!(fits(&song, &r("花澤 香菜", 255.2), false));
        assert!(!fits(&song, &r("花澤 香菜", 90.0), false));
        assert!(!fits(&song, &r("別人", 254.0), false));
        // 已經查到的其他寫法：剛好是其中一位才算
        assert!(!known_as(&song, &r("Kana Hanazawa", 254.0)));
        let song = Song { also: vec!["kanahanazawa".into(), "jin".into()], ..song };
        assert!(known_as(&song, &r("Kana Hanazawa", 254.0)) && known_as(&song, &r("Someone & Kana Hanazawa", 254.0)) && known_as(&song, &r("Jin feat. Maria", 254.0)) && !known_as(&song, &r("Jinjer", 254.0)));
    }
}
