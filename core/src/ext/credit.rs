//! 每首歌的作詞、作曲、編曲：專輯對到的發行裡本來就有寫，標籤空的才拿來補。
//!
//! 整張的內容照發行的樣子存成一筆（`kind='credit'`，鍵和專輯相同），每次要看時才和音樂庫的歌對。
//! 不寫進 `credits`，也不改標籤：清掉那幾筆就完全是原來的樣子，改配對、更正之後也馬上跟著變。
use super::store::{self, Item};
use super::{fetch, judge, local, view, Ext, Fail};
use crate::library::{self as lib, Result};
use crate::{discs, edit, names, search, text};
use regex::Regex;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub const KIND: &str = "credit";
pub const ROLES: [&str; 3] = ["composer", "lyricist", "arranger"];
/// 記在 `options`：這一份問的時候會存作品的編號。沒有的是 0.10 存的，排在最後慢慢重問一次。
const RULE: &str = "rule:2";
/// 跟著專輯一起更新，自己不過期。
const FOREVER: f64 = 1e18;

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

// ---------- 從發行取出 ----------

/// 「Maeda, Jun」也寫成「Jun Maeda」「Maeda Jun」。
fn turned(sort: &str) -> impl Iterator<Item = String> + '_ {
    sort.split_once(", ").into_iter().flat_map(|(last, first)| [format!("{first} {last}"), format!("{last} {first}")])
}

/// MusicBrainz 用來表示「不知道是誰」的，不是一個人。
const NOBODY: [&str; 3] = ["[unknown]", "[anonymous]", "[no artist]"];

/// 一首歌的作者：職務 → 編號。`who` 收下每個人的名字與其他寫法。
fn makers(rec: &Value, title: &str, covers: bool, who: &mut BTreeMap<String, Value>) -> BTreeMap<&'static str, Vec<String>> {
    let mut out: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut take = |x: &Value| {
        let (a, attr) = (&x["artist"], |n: &str| judge::list(x, "attributes").any(|y| y == n));
        let Some(role) = ROLES.into_iter().find(|r| *r == s(x, "type") && s(x, "target-type") == "artist") else { return };
        // 「追加編曲」只是幫忙的人
        if !local::is_mbid(s(a, "id")) || attr("additional") || NOBODY.contains(&s(a, "name")) {
            return;
        }
        let l = out.entry(role).or_default();
        if !l.iter().any(|i| i == s(a, "id")) {
            l.push(s(a, "id").into());
        }
        // 顯示這個人自己的名字；這張專輯上印的、羅馬字的寫法與別名留著比對
        let (name, sort) = (s(a, "name"), s(a, "sort-name"));
        let w = who.entry(s(a, "id").into()).or_insert_with(|| json!([name, []]));
        let Some(also) = w[1].as_array_mut() else { return };
        for n in [s(x, "target-credit").to_string(), sort.to_string()].into_iter().chain(turned(sort)).chain(judge::other_names(a).map(str::to_string)) {
            if !n.is_empty() && n != name && !also.iter().any(|y| *y == n) && also.len() < 24 {
                also.push(json!(n));
            }
        }
    };
    judge::list(rec, "relations").for_each(&mut take);
    let played: Vec<&Value> = judge::list(rec, "relations").filter(|x| s(x, "target-type") == "work" && s(x, "type") == "performance").collect();
    // 編曲是這一次錄音的：錄音有寫就用錄音的；翻唱、混音與鋼琴版這些另外編過，不能用原曲的
    let v = versions(title);
    let cover = |x: &&Value| covers || v[1] || v[4..].contains(&true) || judge::list(x, "attributes").any(|a| a == "cover");
    let own = judge::list(rec, "relations").any(|x| s(x, "type") == "arranger");
    for p in &played {
        judge::list(&p["work"], "relations").filter(|x| s(x, "type") != "arranger" || !own && !cover(p)).for_each(&mut take);
    }
    // 伴奏沒有人唱
    if !played.is_empty() && played.iter().all(|x| judge::list(x, "attributes").any(|a| a == "instrumental" || a == "karaoke")) {
        out.remove("lyricist");
    }
    out
}

/// 這一次錄音演奏的是哪些作品（MusicBrainz 的編號，已排序）。組曲與只演一段的說不準，不記。
fn works(rec: &Value) -> Vec<String> {
    let played = || judge::list(rec, "relations").filter(|x| s(x, "target-type") == "work" && s(x, "type") == "performance");
    if played().any(|x| judge::list(x, "attributes").any(|a| a == "medley" || a == "partial")) {
        return Vec::new();
    }
    let all: std::collections::BTreeSet<String> = played().map(|x| s(&x["work"], "id")).filter(|i| local::is_mbid(i)).map(str::to_string).collect();
    all.into_iter().collect()
}

/// 一個發行裡每一首的作者；一首都沒有寫時是 None。
pub fn sheet(r: &Value) -> Option<Value> {
    // 整張都是翻唱的專輯，曲名通常不會寫。「Discover」「アンダーカバー」不算
    static COVERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z])(?:covers?|tribute)(?:[^a-z]|$)|(?:^|セルフ|[^ァ-ヺー])カ(?:バ|ヴァ)ー(?:$|アルバム|ソング|ズ|コレクション|ベスト|[^ァ-ヺー])|トリビュート").expect("內建的規則"));
    let covers = COVERS.is_match(s(r, "title"));
    let (mut who, mut any) = (BTreeMap::new(), false);
    let media: Vec<Value> = judge::list(r, "media").map(|m| {
        let tracks: Vec<Value> = judge::list(m, "tracks").map(|t| {
            let by = makers(&t["recording"], s(t, "title"), covers, &mut who);
            any |= !by.is_empty();
            let ms = t["length"].as_f64().or(t["recording"]["length"].as_f64()).unwrap_or(0.0);
            let mut one = json!({"no": t["position"], "title": s(t, "title").chars().take(300).collect::<String>(), "dur": ms / 1000.0, "by": by});
            // 找其他版本時用；0.10 存的沒有這一欄，也不認得，照樣讀得了
            let played = works(&t["recording"]);
            if !played.is_empty() {
                one["work"] = json!(played);
            }
            one
        }).collect();
        json!({"no": m["position"], "video": judge::is_video(m), "tracks": tracks})
    }).collect();
    any.then(|| json!({"who": who, "media": media}))
}

/// 存起來的樣子。`options` 放整理過的名字，搜尋時才不必解析整張。
pub fn item(id: &str, r: &Value) -> Item {
    let Some(x) = sheet(r) else { return blank(id) };
    let names: Vec<String> = x["who"].as_object().into_iter().flatten().map(|(id, w)| {
        format!("{id} {}", spelt(w).map(search::fold).collect::<Vec<_>>().join(" "))
    }).collect();
    let works: std::collections::BTreeSet<String> = judge::list(&x, "media").flat_map(|m| judge::list(m, "tracks")).flat_map(|t| judge::list(t, "work")).filter_map(Value::as_str).map(mark).collect();
    let names: Vec<String> = names.into_iter().chain(works).chain([RULE.to_string()]).collect();
    Item { due: FOREVER, options: json!(names), ..Item::ok(id, "auto", x) }
}

/// 這一份問的時候會存作品的編號；`credits_due` 用一樣的條件挑。
pub(super) fn current(x: &Item) -> bool {
    x.options.as_array().is_some_and(|l| l.iter().any(|o| o == RULE))
}

/// 一個人的每一種寫法，顯示用的在前。
fn spelt(w: &Value) -> impl Iterator<Item = &str> {
    w[0].as_str().into_iter().chain(w[1].as_array().into_iter().flatten().filter_map(Value::as_str))
}

fn blank(id: &str) -> Item {
    Item { id: id.into(), due: FOREVER, ..Item::none(Value::Null, json!([RULE])) }
}

// ---------- 和音樂庫的歌對 ----------

/// 音樂庫裡的一首歌。
#[derive(Clone, Debug, Default)]
pub struct Mine {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub disc: Option<i64>,
    pub no: Option<i64>,
    pub dur: f64,
}

/// 同一首歌的另一個版本，每一種各看有沒有標示。寫法不必相同。伴奏與混音排在最前面，見 `same`。
fn versions(title: &str) -> Vec<bool> {
    static KINDS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [r"(?i)instrumental|off[\s-]?vocal|\binst\b|カラオケ|karaoke|without|vocal[\s-]?less|ボーカルレス|ヴォーカルレス|backing|伴奏|minus", r"(?i)remix|リミックス|\bmix\b|ミックス|\bre-?edit\b",
         r"(?i)\btv\b|\bshort\b|ショート|テレビ|\bsize\b|サイズ|full|フル", r"(?i)\blive\b|ライブ|ライヴ|公演", r"(?i)acoustic|アコースティック|unplugged|piano|ピアノ|ballad|バラード|orchestra|オーケストラ|music\s?box|オルゴール|strings|jazz|ジャズ",
         r"(?i)arrange|アレンジ|\bver\b|version|バージョン|ヴァージョン|remaster|リマスター|\b(?:19|20)\d\d\b|\bnew\b|re-?rec", r"(?i)\bdemo\b|デモ|reprise|リプライズ|medley|メドレー|cover|カバー|カヴァー"].iter().map(|x| Regex::new(x).expect("內建的規則")).collect()
    });
    // 全形的也要認得
    let t: String = title.nfkc().collect();
    KINDS.iter().map(|k| k.is_match(&t)).collect()
}

fn digits(t: &str) -> Vec<String> {
    text::norm(t).split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// 去掉括號裡的註明：「(feat. …)」「[Live Version]」。
fn bare(title: &str) -> String {
    static NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[【〈<][^()\[\]【】〈〉<>]*[)\]】〉>]").expect("內建的規則"));
    let t: String = title.nfkc().collect();
    judge::tkey(&NOTE.replace_all(&NOTE.replace_all(&t, ""), ""))
}

/// 排在同一個位置的兩首，歌名與長度說不說得通。
fn same(a: &Mine, b: &Value) -> bool {
    let (title, dur) = (s(b, "title"), b["dur"].as_f64().unwrap_or(0.0));
    let (key, theirs) = (judge::tkey(&a.title), judge::tkey(title));
    let (x, y) = (versions(&a.title), versions(title));
    // 伴奏和有唱的長度一樣，混音是別人編的
    if key.is_empty() || theirs.is_empty() || x[..2] != y[..2] {
        return false;
    }
    if a.dur <= 0.0 || dur <= 0.0 {
        return key == theirs;
    }
    let far = (a.dur - dur).abs();
    // 只有一邊多寫了註明：位置、長度與歌名本身都相同，就是同一次錄音
    let noted = far <= 1.5 && (bare(&a.title) == theirs || bare(title) == key);
    noted || far <= 3.0 && (key == theirs || x == y && judge::alike(&a.title, title) >= 0.8 && digits(&a.title) == digits(title))
}

/// 每一首對到發行的哪一首。先照整張的順序（首數相同），不然照碟號與曲序；對不起來的是 None。
pub fn pair<'a>(mine: &[Mine], sheet: &'a Value) -> Vec<Option<&'a Value>> {
    let discs: Vec<&Value> = judge::list(sheet, "media").collect();
    let count = |l: &[&Value]| l.iter().map(|m| judge::list(m, "tracks").count()).sum::<usize>();
    let audio: Vec<&Value> = discs.iter().copied().filter(|m| m["video"] != true).collect();
    let used = if count(&discs) != mine.len() && count(&audio) == mine.len() { &audio } else { &discs };
    let whole = count(used) == mine.len();
    let all: Vec<(i64, &Value)> = used.iter().enumerate().flat_map(|(i, m)| judge::list(m, "tracks").map(move |t| (i as i64 + 1, t))).collect();
    mine.iter().enumerate().map(|(i, a)| {
        let hit = if whole {
            let t = all[i].1;
            // 號碼每片重新算，或整套接著算，都說得通
            a.no.is_none_or(|n| n == 0 || Some(n) == t["no"].as_i64() || n == i as i64 + 1).then_some(t)
        } else {
            let disc = a.disc.filter(|d| *d > 0).unwrap_or(1);
            let t = all.iter().find(|x| (x.0 == disc) && a.no.is_some() && x.1["no"].as_i64() == a.no).map(|x| x.1);
            // 首數不同時沒有整張的順序可以佐證，長度兩邊都要有
            t.filter(|t| a.dur > 0.0 && t["dur"].as_f64().is_some_and(|d| d > 0.0) && judge::tkey(&a.title) == judge::tkey(s(t, "title")))
        };
        hit.filter(|t| same(a, t))
    }).collect()
}

// ---------- 看得到的內容 ----------

/// 一首歌的一個職務。`mine` 是標籤寫的人；空的表示標籤沒有寫，用線上的補。
pub struct Line {
    pub track: i64,
    pub title: String,
    pub role: &'static str,
    pub mine: Vec<(i64, String)>,
    /// 編號、名字
    pub theirs: Vec<(String, String)>,
}

/// 一張專輯（一片）裡，標籤沒有寫的與寫得不同的。使用者更正過的職務不列，包括改成空白的。
pub fn lines(db: &Connection, album: i64) -> Result<Vec<Line>> {
    sheet_of(db, album)?.map_or(Ok(Vec::new()), |x| lines_of(db, album, &x))
}

/// 這一片用得到的那一份；沒有、或專輯改成配到別張了，就沒有。
fn sheet_of(db: &Connection, album: i64) -> Result<Option<Value>> {
    let Some(key) = local::album_key(db, album)? else { return Ok(None) };
    let ok = |kind| store::get(db, kind, &key).map(|x| x.filter(|x| x.state == "ok"));
    let (Some(a), Some(x)) = (ok("album")?, ok(KIND)?) else { return Ok(None) };
    Ok((a.id == x.id).then_some(x.data))
}

/// 這一片在音樂庫裡的歌，順序和專輯配對時相同。
fn mine_of(db: &Connection, album: i64) -> Result<Vec<Mine>> {
    let mut q = db.prepare_cached("SELECT id,path,COALESCE(title,''),disc,no,COALESCE(dur,0) FROM tracks WHERE album_id=? ORDER BY disc,no,title").map_err(err)?;
    let r = q.query_map([album], |r| Ok(Mine { id: r.get(0)?, path: r.get(1)?, title: r.get(2)?, disc: r.get(3)?, no: r.get(4)?, dur: r.get(5)? })).and_then(Iterator::collect).map_err(err);
    r
}

/// 線上知道的一首歌，給找其他版本用。
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// 演奏的作品
    pub works: Vec<String>,
    /// 職務 → 每個人的編號與各種寫法。使用者更正過的職務沒有
    pub by: HashMap<&'static str, Vec<Vec<String>>>,
}

/// 一片裡每首歌線上知道的事（曲目編號 → 內容）。
pub fn known(db: &Connection, album: i64) -> Result<HashMap<i64, Known>> {
    let Some(x) = sheet_of(db, album)? else { return Ok(HashMap::new()) };
    let mine = mine_of(db, album)?;
    // 同一片有兩首同名的，順序可能和線上不同，不知道哪一首是哪一個作品
    let twin = |a: &Mine| mine.iter().filter(|m| judge::tkey(&m.title) == judge::tkey(&a.title)).count() > 1;
    let texts = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    Ok(mine.iter().zip(pair(&mine, &x)).filter_map(|(a, t)| Some((a, t?))).map(|(a, t)| {
        let by = ROLES.into_iter().filter(|r| !edit::has(db, "track", &a.path, r)).map(|r| {
            (r, texts(&t["by"][r]).into_iter().map(|id| { let names: Vec<String> = spelt(&x["who"][&id]).map(str::to_string).collect(); std::iter::once(id).chain(names).collect() }).collect())
        }).collect();
        (a.id, Known { works: if twin(a) { Vec::new() } else { texts(&t["work"]) }, by })
    }).collect())
}

/// 演奏的作品和這幾首相同的歌（曲目編號、歌名）。
pub fn playing(db: &Connection, works: &[String]) -> Result<Vec<(i64, String)>> {
    let Some(one) = works.first() else { return Ok(Vec::new()) };
    let mut q = db.prepare_cached("SELECT a.id FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='credit' AND x.state='ok' AND a.n>0 AND instr(x.options,?)>0").map_err(err)?;
    let albums: Vec<i64> = q.query_map([mark(one)], |r| r.get(0)).and_then(Iterator::collect).map_err(err)?;
    let mut out = Vec::new();
    for a in albums {
        let same: HashSet<i64> = known(db, a)?.into_iter().filter(|(_, k)| k.works == works).map(|x| x.0).collect();
        out.extend(mine_of(db, a)?.into_iter().filter(|m| same.contains(&m.id)).map(|m| (m.id, m.title)));
    }
    Ok(out)
}

/// `options` 裡的作品；沒有空白，找人的時候會跳過。
fn mark(work: &str) -> String {
    format!("work:{work}")
}

fn lines_of(db: &Connection, album: i64, sheet: &Value) -> Result<Vec<Line>> {
    let mine = mine_of(db, album)?;
    type Who = (i64, String, String);
    let mut own: HashMap<(i64, String), Vec<Who>> = HashMap::new();
    let mut q = db.prepare_cached("SELECT c.track_id,c.role,p.id,p.name,p.key FROM credits c JOIN tracks t ON t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE t.album_id=? AND c.role<>'artist' ORDER BY c.track_id,c.pos").map_err(err)?;
    let mut rows = q.query([album]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        own.entry((r.get(0).map_err(err)?, r.get(1).map_err(err)?)).or_default().push((r.get(2).map_err(err)?, r.get(3).map_err(err)?, r.get(4).map_err(err)?));
    }
    let mut out = Vec::new();
    for (a, t) in mine.iter().zip(pair(&mine, sheet)) {
        let Some(t) = t else { continue };
        for role in ROLES {
            let ids: Vec<&str> = judge::list(&t["by"], role).filter_map(Value::as_str).collect();
            // 沒有人唱的不必有作詞
            if ids.is_empty() || (role == "lyricist" && fetch::no_vocal(&a.title)) || edit::has(db, "track", &a.path, role) {
                continue;
            }
            let had = own.remove(&(a.id, role.to_string())).unwrap_or_default();
            let mut theirs = Vec::new();
            let mut known = HashSet::new();
            for id in &ids {
                let w = &sheet["who"][id];
                let name = w[0].as_str().unwrap_or_default();
                // 撇號、連字號與新舊字的寫法常常不同，人還是同一個
                let all: HashSet<String> = spelt(w).flat_map(|n| [names::key(n), search::fold(n)]).filter(|k| !k.is_empty()).collect();
                let here = if had.is_empty() { None } else { local::who(db, id)?.map(|w| w.0) };
                let hit = had.iter().find(|p| all.contains(&p.2) || all.contains(&search::fold(&p.1)) || here == Some(p.0));
                hit.map(|p| known.insert(p.0));
                theirs.push((id.to_string(), name.to_string(), hit.is_some()));
            }
            // 兩邊是同一批人
            if !had.is_empty() && theirs.iter().all(|x| x.2) && had.iter().all(|p| known.contains(&p.0)) {
                continue;
            }
            out.push(Line { track: a.id, title: a.title.clone(), role, mine: had.into_iter().map(|p| (p.0, p.1)).collect(), theirs: theirs.into_iter().map(|x| (x.0, x.1)).collect() });
        }
    }
    Ok(out)
}

/// 線上的人：音樂庫裡有而且確定是他的連到人物頁，其他的用編號連。
fn people(db: &Connection, l: &[(String, String)]) -> Result<Vec<Value>> {
    l.iter().map(|(id, name)| Ok(match local::who(db, id)? {
        Some((i, n)) => json!({"id": i, "name": n}),
        None => json!({"ref": id, "name": name}),
    })).collect()
}

fn differ(db: &Connection, l: &Line) -> Result<Value> {
    Ok(json!({"id": l.track, "title": l.title, "role": l.role, "mine": l.mine.iter().map(|p| json!({"id": p.0, "name": p.1})).collect::<Vec<_>>(), "theirs": people(db, &l.theirs)?}))
}

/// 專輯頁用的：每首補上的人（曲目編號 → 職務 → 人），以及標籤和網路不同的。
pub fn of_album(db: &Connection, album: i64) -> Result<(Value, Value)> {
    let (mut fill, mut other) = (Map::new(), Vec::new());
    for id in discs::whole(db, album)? {
        for l in lines(db, id)? {
            if l.mine.is_empty() {
                let e = fill.entry(l.track.to_string()).or_insert_with(|| json!({}));
                e[l.role] = json!(people(db, &l.theirs)?);
            } else {
                other.push(differ(db, &l)?);
            }
        }
    }
    Ok((Value::Object(fill), json!(other)))
}

/// 補上的歌裡，這個編號的人寫的，照平常的順序。
pub fn songs_of(db: &Connection, id: &str) -> Result<Vec<i64>> {
    let mut q = db.prepare_cached("SELECT a.id FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='credit' AND x.state='ok' AND a.n>0 AND instr(x.options,?)>0").map_err(err)?;
    let albums: Vec<i64> = q.query_map([id], |r| r.get(0)).and_then(Iterator::collect).map_err(err)?;
    let mut hit = HashSet::new();
    for a in albums {
        hit.extend(lines(db, a)?.into_iter().filter(|l| l.mine.is_empty() && l.theirs.iter().any(|w| w.0 == id)).map(|l| l.track));
    }
    lib::ids(db, &format!("SELECT t.id FROM tracks t JOIN albums a ON a.id=t.album_id{} WHERE t.id IN (SELECT value FROM json_each(?)) ORDER BY {}", lib::DISCS, lib::ORDER), vec![json!(hit).to_string().into()])
}

/// 名字裡有這些字、音樂庫的標籤沒有寫過的人；補到的歌多的在前。
pub fn find(db: &Connection, q: &str) -> Result<Vec<Value>> {
    let words: Vec<String> = q.split(text::is_space).map(search::fold).filter(|w| w.contains(char::is_alphanumeric)).take(8).collect();
    // 一個英文字母會找到全部的人
    if words.is_empty() || words.iter().map(|w| w.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>()).sum::<usize>() < 2 {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached("SELECT x.options FROM x_item x WHERE x.kind='credit' AND x.state='ok' AND instr(x.options,?)>0 AND EXISTS(SELECT 1 FROM albums a WHERE a.key=x.key AND a.n>0)").map_err(err)?;
    let mut rows = stmt.query([&words[0]]).map_err(err)?;
    let mut count: HashMap<String, usize> = HashMap::new();
    while let Some(r) = rows.next().map_err(err)? {
        for w in serde_json::from_str::<Vec<String>>(r.get_ref(0).map_err(err)?.as_str().unwrap_or_default()).unwrap_or_default() {
            if let Some((id, _)) = w.split_once(' ').filter(|x| words.iter().all(|w| x.1.contains(w.as_str()))) {
                *count.entry(id.into()).or_default() += 1;
            }
        }
    }
    let mut all: Vec<(String, usize)> = count.into_iter().collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut out = Vec::new();
    for (id, _) in all.into_iter().take(40) {
        if out.len() >= 12 {
            break;
        }
        // 音樂庫裡有的，本來就找得到他的人物頁
        if local::who(db, &id)?.is_some() {
            continue;
        }
        let songs = songs_of(db, &id)?;
        let name: Option<String> = db.prepare_cached("SELECT json_extract(data,'$.who.\"'||?1||'\"[0]') FROM x_item WHERE kind='credit' AND state='ok' AND instr(options,?1)>0 LIMIT 1").and_then(|mut q| q.query_row([&id], |r| r.get(0))).map_err(err)?;
        let Some(name) = name.filter(|_| !songs.is_empty()) else { continue };
        // 同名的已經列在人物裡、又看不出是不同的人，就不重複
        if !view::another(db, &id, &name)? && db.prepare_cached("SELECT EXISTS(SELECT 1 FROM people WHERE key=? AND n>0)").and_then(|mut q| q.query_row([names::key(&name)], |r| r.get(0))).map_err(err)? {
            continue;
        }
        out.push(json!({"ref": id, "name": name, "n": songs.len()}));
    }
    Ok(out)
}

// ---------- 查詢與開關 ----------

/// 補過的一次全部清掉。
pub(super) fn wipe(db: &Connection) -> rusqlite::Result<()> {
    db.execute("DELETE FROM x_item WHERE kind='credit'", []).map(drop)
}

impl Ext {
    /// 這張已經配好的專輯，補問每一首是誰寫的。專輯原有的資料不動。
    pub(super) fn credit(&self, key: &str, at: u64) -> std::result::Result<(), Fail> {
        let Some(a) = self.store.get("album", key).filter(|x| x.state == "ok" && self.credits()) else { return Ok(()) };
        let r = fetch::none_if_missing(fetch::release(&self.net, &a.id))?;
        let new = match &r {
            Some(r) => item(&a.id, r),
            // 線上那張不見了：以前問到的留著，只記下已經重問過
            None => match self.store.get(KIND, key).filter(|x| x.state == "ok" && x.id == a.id) {
                Some(mut x) => {
                    let had = x.options.as_array().cloned().unwrap_or_default();
                    x.options = had.into_iter().chain([json!(RULE)]).collect();
                    Item { due: FOREVER, tries: 0, ..x }
                }
                None => blank(&a.id),
            },
        };
        self.keep(at, KIND, key, || self.store.put(KIND, key, &new))?;
        self.done(KIND, key);
        Ok(())
    }

    /// 一首歌：標籤沒有寫、從線上補的人，以及標籤和網路不同的。
    pub fn song_view(&self, id: i64) -> Result<Option<Value>> {
        let Some((album, key)) = self.db.read(|db| Ok(lib::rows(db, "SELECT a.id,a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?", vec![id.into()])?.pop()))?
            .and_then(|r| Some((r["id"].as_i64()?, s(&r, "key").to_string()))) else { return Ok(None) };
        let busy = self.ask("album", &key, "") || self.ask_credit(&key);
        self.db.read(|db| {
            let (mut fill, mut other) = (Vec::new(), Vec::new());
            for l in lines(db, album)?.iter().filter(|l| l.track == id) {
                if l.mine.is_empty() { fill.push(json!({"role": l.role, "people": people(db, &l.theirs)?})) } else { other.push(differ(db, l)?) }
            }
            Ok(Some(json!({"tag": super::tag("album", &key), "busy": busy, "fill": fill, "differ": other})))
        })
    }

    /// 專輯配好了、還沒有問過每一首的，先問；回傳是否正在等。
    pub(super) fn ask_credit(&self, key: &str) -> bool {
        self.credits() && self.store.get("album", key).is_some_and(|x| x.state == "ok") && self.ask(KIND, key, "")
    }

    /// 還沒問過、或專輯換了配對的，最愛與聽過的先。
    pub(super) fn credits_due(db: &Connection) -> Result<Vec<String>> {
        let mut q = db.prepare_cached("SELECT a.key FROM albums a JOIN x_item x ON x.kind='album' AND x.key=a.key AND x.state='ok' LEFT JOIN x_item c ON c.kind='credit' AND c.key=a.key
            WHERE a.n>0 AND (c.key IS NULL OR c.due<?1 OR (c.tries=0 AND (c.ref IS NOT x.ref OR instr(COALESCE(c.options,''),'\"rule:2\"')=0)))
            ORDER BY c.key IS NOT NULL, a.id IN (SELECT t.album_id FROM tracks t JOIN plays p ON p.path=t.path UNION SELECT t.album_id FROM tracks t JOIN likes l ON l.path=t.path) DESC, a.added DESC, a.id LIMIT 20").map_err(err)?;
        let r = q.query_map(params![lib::now()], |r| r.get(0)).and_then(Iterator::collect).map_err(err);
        r
    }

    /// 要不要補每首歌的作詞、作曲、編曲。關掉時，補過的一次全部清掉。
    pub fn set_credits(&self, on: bool) -> Result<()> {
        self.store.set_meta("credits", if on { "1" } else { "0" })?;
        {
            // 查到一半的不會在清掉之後又存進來
            let _p = super::lock(&self.picks);
            self.credits.store(on, std::sync::atomic::Ordering::SeqCst);
            if !on {
                self.store.with(wipe)?;
            }
        }
        self.nudge();
        Ok(())
    }

    pub fn credits(&self) -> bool {
        self.credits.load(std::sync::atomic::Ordering::SeqCst)
    }
}
