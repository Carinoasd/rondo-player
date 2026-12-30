//! Bangumi 番組計畫：別處沒有的才用它補，有作品與人物的介紹、作品的種類與年份、缺的封面。
//!
//! 只送出作品、人物、專輯的名稱。名稱相同還不夠：作品要種類合，年份或演出者也對得上；人物要生日相同，
//! 或有共同的專輯、歌、角色、作品；專輯要演出者或品番相同。分不出是哪一個就留白。
use super::fetch::{none_if_missing, plain_title, Found};
use super::judge::{self, list, tkey, Album, Person};
use super::net::{Fail, Net};
use crate::names;
use crate::text::norm;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

type R<T> = Result<T, Fail>;

const API: &str = "https://api.bgm.tv/v0";

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn search(net: &Net, what: &str, body: Value) -> R<Vec<Value>> {
    let r = none_if_missing(net.post(&format!("{API}/search/{what}?limit=20"), &body))?.unwrap_or_default();
    Ok(list(&r, "data").cloned().collect())
}

/// 資料欄：欄名與內容，一欄可以有好幾個值。
fn facts(x: &Value) -> impl Iterator<Item = (&str, &str)> {
    list(x, "infobox").flat_map(|i| {
        let many = i["value"].as_array().into_iter().flatten().filter_map(|v| v["v"].as_str());
        i["value"].as_str().into_iter().chain(many).map(|v| (s(i, "key"), v))
    })
}

/// 名稱、中文名與別名。「近藤奈々 (こんどう なな)」這種，`cut` 看括號後面的內容決定前面的算不算。
fn called(x: &Value, cut: impl Fn(&str) -> bool) -> impl Iterator<Item = &str> {
    let also = facts(x).filter(|f| matches!(f.0, "别名" | "中文名" | "简体中文名")).map(|f| f.1);
    [s(x, "name"), s(x, "name_cn")].into_iter().chain(also).flat_map(move |n| [Some(n), n.split_once(['(', '（']).filter(|x| cut(x.1)).map(|x| x.0)]).flatten().map(str::trim).filter(|n| !n.is_empty())
}

/// 資料欄裡出現的每一個人，比對用的鍵。`music` 只看音樂與主題歌那幾欄。
fn people(x: &Value, music: bool) -> HashSet<String> {
    let mut out = HashSet::new();
    for (_, v) in facts(x).filter(|f| !music || ["音乐", "主题", "插入", "片头", "片尾"].iter().any(|k| f.0.contains(k))) {
        for a in v.split(['、', ',', '，', '/', '／', ';', '；', '(', ')', '（', '）', '[', ']', '［', '］', '【', '】', '「', '」', '『', '』', ':', '：', '\n', '\r']) {
            out.insert(names::key(a));
            out.extend(a.split(['・', '&', '＆', '×', '+', '＋']).map(names::key));
        }
    }
    out
}

fn credited(x: &Value, who: &HashSet<String>, music: bool) -> bool {
    let all = people(x, music);
    who.iter().any(|w| w.chars().count() >= 2 && all.contains(w))
}

fn year(x: &Value) -> Option<i64> {
    s(x, "date").get(..4)?.parse().ok().filter(|y| *y > 1900)
}

/// `&#39;` 這類寫法還原成字，只還原一次。
fn unescape(t: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(amp|lt|gt|quot|apos|nbsp|#\d{1,7}|#[xX][0-9a-fA-F]{1,6});").expect("內建的規則"));
    ENTITY.replace_all(t, |c: &regex::Captures| {
        let n = match &c[1] {
            "amp" => Some(38),
            "lt" => Some(60),
            "gt" => Some(62),
            "quot" => Some(34),
            "apos" => Some(39),
            "nbsp" => Some(32),
            n => n.strip_prefix("#x").or(n.strip_prefix("#X")).map_or_else(|| n[1..].parse().ok(), |h| u32::from_str_radix(h, 16).ok()),
        };
        n.and_then(char::from_u32).map_or_else(|| c[0].to_string(), String::from)
    }).into_owned()
}

/// 介紹：去掉論壇的標記與刻意遮住的劇情，收掉多的空白與空行。太短的沒有用。
fn words(x: &Value, most: usize) -> Option<String> {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)\[(?:mask|img)[^\]]{0,300}\].*?\[/(?:mask|img)\]").expect("內建的規則"));
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[/?(?:b|i|u|s|url|size|color|font|quote|code|left|right|center|list|user|mask|img|\*)(?:=[^\]]{0,300})?\]").expect("內建的規則"));
    let text: String = unescape(s(x, "summary")).chars().filter(|c| !c.is_control() || *c == '\n').take(most * 4).collect();
    let text = MARK.replace_all(&HIDDEN.replace_all(&text, ""), "").into_owned();
    let mut out = String::new();
    for line in text.lines().map(str::trim) {
        if !line.is_empty() || !(out.is_empty() || out.ends_with("\n\n")) {
            out.push_str(line);
            out.push('\n');
        }
    }
    let out: String = out.trim_end().chars().take(most).collect();
    (out.chars().count() >= 10).then_some(out)
}

// ---------- 作品 ----------

/// 從提到這部作品的專輯看得出來的線索。
#[derive(Clone, Debug, Default)]
pub struct Clue {
    pub kind: Option<&'static str>,
    /// 每一張都寫明是電影
    pub film: bool,
    pub years: Vec<i64>,
    /// 專輯上所有人的鍵
    pub people: HashSet<String>,
    /// 別處已經認出的種類與年份
    pub known: Option<(String, i64)>,
    /// 別處查到同名、但分不出是哪一部的
    pub others: Vec<(String, i64)>,
}

impl Clue {
    /// `albums` 是專輯的名稱與年份。都是舞台劇、廣播劇、小說這些的時候，說的不是動畫、遊戲或影視，不必查。
    pub fn of(name: &str, albums: &[(&str, Option<i64>)], people: HashSet<String>, known: Option<(String, i64)>) -> Option<Self> {
        static STAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"舞台|ミュージカル|朗読|歌劇|スペクタクル|プラネタリウム|ラジオ|ドラマ(?:CD|ＣＤ)|(?:^|[^ビ])小説|絵本|漫画|コミック").expect("內建的規則"));
        static SCREEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)アニメ|映画|劇場|ゲーム|anime|OVA").expect("內建的規則"));
        static FILM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)映画|劇場(?:版|アニメ|公開|作品)|the movie|モーション[・\s]*ピクチャー|motion picture").expect("內建的規則"));
        static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"イメージ[・\s]*アルバム").expect("內建的規則"));
        // 作品名稱前面寫的是哪一種，認得的才查：舞台劇、歌舞伎、輕小說……列不完，所以反過來列
        static BEFORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?ix)^(?:
            TVA?|テレビ|Web|アニメ(?:ーション)?|OVA|OAD|DVD|Blu-ray|(?:3D)?CG|劇場[版用]?|映画|実写版?|特撮|長編|短編|ショート|オリジナル|新作?|第|期|シリーズ|The|サウンド[・\s]*トラック|
            ゲーム|ソフト|アプリ|RPG|アクション|アドベンチャー|シミュレーション|ロールプレイング|恋愛|美少女|乙女|オンライン|ブラウザ|アーケード|スマートフォン|スマホ|向け|PC|PS\d?|PSP|PlayStation|Nintendo|ニンテンドー|Switch|DS|Wii|Xbox|
            ドラマW?|連続|大河|連続テレビ小説|朝ドラ|日曜劇場|スペシャル|ナイト|深夜|よる|夜|時|[月火水木金土日]曜?|系列?|NHK|BS|フジテレビ|TBS|日本テレビ|日テレ|読売テレビ|関西テレビ|カンテレ|テレビ朝日|テレ朝|テレビ東京|テレ東|WOWOW|MBS|毎日放送|ABC|朝日放送|東海テレビ|Netflix|Hulu|ABEMA|
            \d|[・\s])*$").expect("內建的規則"));
        let known_form = |t: &str| {
            let before = t.split_once(name).map_or("", |x| x.0).trim_end_matches(|c: char| !c.is_alphanumeric());
            // 「歌名(TVアニメ「…」」只看最後一段
            BEFORE.is_match(before.rsplit(|c: char| !(c.is_alphanumeric() || c.is_whitespace() || "・-".contains(c))).next().unwrap_or(before))
        };
        let mine: Vec<(String, Option<i64>)> = albums.iter().filter(|a| known_form(a.0)).map(|a| (a.0.replacen(name, "", 1), a.1)).filter(|a| !STAGE.is_match(&a.0) || SCREEN.is_match(&a.0)).collect();
        let mut kinds: Vec<&str> = albums.iter().filter_map(|a| judge::work_kind(a.0)).collect();
        kinds.dedup();
        (!mine.is_empty()).then(|| Self {
            kind: if kinds.len() == 1 { kinds.pop() } else { None },
            film: mine.iter().all(|a| FILM.is_match(&a.0)),
            // 印象專輯常常比動畫早好幾年，年份不能當佐證
            years: mine.iter().filter(|a| !IMAGE.is_match(&a.0)).filter_map(|a| a.1).filter(|y| *y > 1900).collect(),
            people, known, others: Vec::new(),
        })
    }
}

/// 種類，以及是不是在戲院上映。舞台演出、桌遊這些不用。
fn kind_of(x: &Value) -> Option<(&'static str, bool)> {
    Some(match (x["type"].as_i64()?, s(x, "platform")) {
        (2, p) => ("anime", p == "剧场版"),
        (4, "游戏" | "扩展包" | "") => ("game", false),
        (6, "日剧" | "欧美剧" | "华语剧" | "电视剧") => ("tv", false),
        (6, "电影") => ("film", true),
        _ => return None,
    })
}

struct Hit<'a> {
    x: &'a Value,
    kind: &'static str,
    cinema: bool,
    year: i64,
    /// 專輯比作品晚幾年；比作品早、或晚太多的是 None
    gap: Option<i64>,
    /// 除了年份還有別的佐證：專輯上的人就在製作名單裡
    sure: bool,
}

/// 同名、種類也合的，要年份和專輯差不多，或專輯上的人就在製作名單裡；另一部也說得通時留白。
fn pick<'a>(name: &str, clue: &Clue, all: &'a [Value]) -> Option<Hit<'a>> {
    let key = tkey(name);
    // 作品名稱已經去掉「劇場版」，對方的名稱還有
    let bare = |n: &str| { let n = tkey(n); ["劇場版", "映画"].iter().find_map(|h| n.strip_prefix(h).map(str::to_string)).filter(|_| clue.film).unwrap_or(n) };
    let mut good: Vec<Hit> = all.iter().filter(|x| called(x, |_| true).any(|n| tkey(n) == key || bare(n) == key)).filter_map(|x| {
        let ((kind, cinema), year) = (kind_of(x)?, year(x)?);
        let gap = clue.years.iter().map(|y| y - year).filter(|n| (0..=2).contains(n)).min();
        let sure = clue.years.iter().min().is_none_or(|y| year <= *y) && credited(x, &clue.people, false);
        (clue.kind.is_none_or(|k| k == kind) && (cinema || !clue.film)).then_some(Hit { x, kind, cinema, year, gap, sure })
    }).collect();
    let stated = clue.kind.is_some() || clue.film;
    // 專輯比作品早一年，多半是別部的（遊戲的原聲帶，後來才做成動畫）。名稱寫明種類而且同名的只有這一部，或音樂、主題歌的人對得上才算
    let sole = stated && good.len() == 1;
    for h in good.iter_mut().filter(|h| clue.years.contains(&(h.year - 1))) {
        h.sure |= sole || credited(h.x, &clue.people, true);
    }
    if let Some((kind, year)) = &clue.known {
        // 和已經認出的那一部要是同一部。另一部有共同的人，或只看年份也說得通：至少有一邊不對
        let (mut mine, other): (Vec<Hit>, Vec<Hit>) = good.into_iter().partition(|h| (h.kind == kind || (h.cinema && kind == "film")) && (h.year - year).abs() <= 1);
        let undated = clue.years.is_empty();
        mine.retain(|m| (undated || m.gap.is_some() || m.sure) && {
            let firm = m.sure && (undated || m.gap.is_some());
            !other.iter().any(|h| h.sure || (!firm && (undated || h.gap.is_some())))
        });
        good = mine;
    } else {
        // 名稱沒有寫種類，別處又列出同名的另一種、年份也一樣近：分不出來
        let rival = |h: &Hit| !stated && clue.others.iter().any(|(k, y)| k != h.kind && clue.years.iter().any(|a| (0..=h.gap.unwrap_or(0)).contains(&(a - y))));
        good.retain(|h| h.sure || (h.gap.is_some() && !rival(h)));
    }
    // 還有好幾部：看標點也相同的（「けいおん!」「けいおん!!」）、有共同的人、本來就叫這個名稱的
    let exact = norm(name);
    let twins = |good: &[Hit]| good.iter().any(|h| good.iter().filter(|o| o.year == h.year).count() > 1);
    let rules: [&dyn Fn(&Hit) -> bool; 3] = [&|h| called(h.x, |_| true).any(|n| norm(n) == exact), &|h| h.sure, &|h| norm(s(h.x, "name")) == exact];
    for (i, rule) in rules.iter().enumerate() {
        // 同一年就有兩部時，叫什麼名稱分不出是哪一部
        if good.len() > 1 && good.iter().any(rule) && (i < 2 || !twins(&good)) {
            good.retain(rule);
        }
    }
    if good.len() == 1 { good.pop() } else { None }
}

pub fn work(net: &Net, name: &str, clue: &Clue) -> R<Found> {
    let all = search(net, "subjects", json!({"keyword": name, "filter": {"type": [2, 4, 6]}}))?;
    Ok(match pick(name, clue, &all) {
        Some(h) => Found::Yes(Box::new(json!({"id": h.x["id"], "title": s(h.x, "name"), "kind": h.kind, "cinema": h.cinema, "year": h.year, "sure": credited(h.x, &clue.people, false), "url": format!("https://bgm.tv/subject/{}", h.x["id"]), "intro": words(h.x, 2000)})), true),
        None => Found::No(json!([])),
    })
}

// ---------- 人物 ----------

/// 完整的生日；只有月日的不算。
fn born(x: &Value) -> Option<String> {
    let n = |k: &str| x[k].as_i64().filter(|n| *n > 0);
    Some(format!("{:04}-{:02}-{:02}", n("birth_year").filter(|y| *y > 1800)?, n("birth_mon")?, n("birth_day")?))
}

/// 別處已經知道的：其他寫法的鍵、查詢用的名字、生日。
#[derive(Clone, Debug, Default)]
pub struct Known {
    pub names: HashSet<String>,
    pub name: String,
    pub born: String,
}

impl Known {
    /// 從已經配到的人物資料。
    pub fn of(person: &Value) -> Self {
        let name = s(person, "name");
        let names = std::iter::once(name).chain(list(person, "aliases").filter_map(Value::as_str)).map(names::key).filter(|k| !k.is_empty()).collect();
        Self { names, name: name.into(), born: s(person, "begin").into() }
    }
}

/// 這個人參與過的條目裡，和音樂庫相同的專輯、歌或作品。
fn shared(p: &Person, subjects: &Value, works: &HashSet<String>, sole: bool) -> bool {
    let all = || subjects.as_array().into_iter().flatten();
    let music = || all().filter(|x| x["type"] == 3);
    let titles: Vec<Value> = music().flat_map(|x| [s(x, "name"), s(x, "name_cn")]).map(|t| json!({"title": t})).collect();
    if judge::shared_albums(p, titles.iter()) {
        return true;
    }
    // 單曲的名稱就是歌名，雙主打會寫成「A / B」
    let singles: HashSet<String> = music().flat_map(|x| s(x, "name").split(['/', '／']).map(|t| tkey(crate::radio::plain(t))).chain([tkey(s(x, "name"))])).collect();
    let mine: Vec<(String, String, Vec<f64>)> = [true, false].into_iter().flat_map(|made| judge::telling(p, made)).collect();
    let hits: BTreeMap<String, bool> = mine.iter().filter(|x| singles.contains(&x.0)).map(|x| (x.0.clone(), false)).collect();
    if judge::convincing(&hits, mine.len(), sole) {
        return true;
    }
    const JOBS: [&str; 6] = ["音乐", "主题歌", "插入歌", "作曲", "编曲", "作词"];
    all().filter(|x| x["type"] != 3 && JOBS.iter().any(|j| s(x, "staff").contains(j))).any(|x| [s(x, "name"), s(x, "name_cn")].iter().any(|n| works.contains(&tkey(n))))
}

pub fn person(net: &Net, p: &Person, known: &Known) -> R<Found> {
    // 他掛名的專輯所屬的作品
    let works: HashSet<String> = p.titles.iter().flat_map(|t| judge::works(t)).map(|w| tkey(&w)).collect();
    let same = |x: &Value| called(x, |_| true).any(|n| { let k = names::key(n); k == p.key || known.names.contains(&k) });
    let mut all: Vec<Value> = Vec::new();
    for q in [known.name.as_str(), &p.name] {
        if !q.is_empty() && !all.iter().any(same) {
            // 「立山 秋航」：對方的日文名字中間沒有空格
            let q = if q.is_ascii() { q.to_string() } else { q.replace([' ', '\u{3000}'], "") };
            all = search(net, "persons", json!({"keyword": q}))?;
        }
    }
    all.retain(|x| same(x));
    let mut good = Vec::new();
    for x in all.iter().take(5) {
        // 同名又同一天出生就是他。生日不同的不排除：兩邊常常差一兩天，再看有沒有共同的歌
        let sure = born(x).is_some_and(|b| b == known.born);
        let ask = |what: &str| Ok::<_, Fail>(none_if_missing(net.json(&format!("{API}/persons/{}/{what}", x["id"])))?.unwrap_or_default());
        let voiced = |r: Value| r.as_array().into_iter().flatten().any(|c| p.cast.contains(&names::key(s(c, "name"))));
        if sure || shared(p, &ask("subjects")?, &works, all.len() == 1) || (!p.cast.is_empty() && voiced(ask("characters")?)) {
            good.push(x);
        }
    }
    let [x] = good[..] else { return Ok(Found::No(json!([]))) };
    Ok(Found::Yes(Box::new(json!({"id": x["id"], "name": s(x, "name"), "url": format!("https://bgm.tv/person/{}", x["id"]), "begin": born(x), "bio": words(x, 4000)})), true))
}

// ---------- 封面 ----------

/// 找到的封面：圖檔與來源頁面。
pub struct Jacket {
    pub id: String,
    pub image: String,
    pub page: String,
}

pub fn jacket(net: &Net, a: &Album) -> R<Option<Jacket>> {
    if !a.named {
        return Ok(None);
    }
    let title = plain_title(&a.title);
    let all = search(net, "subjects", json!({"keyword": title, "filter": {"type": [3]}}))?;
    Ok(same_album(a, &all).and_then(|x| {
        let image = Some(s(&x["images"], "large")).filter(|u| u.starts_with("https://") && !u.contains("no_icon"))?;
        Some(Jacket { id: x["id"].to_string(), image: image.into(), page: format!("https://bgm.tv/subject/{}", x["id"]) })
    }))
}

/// 名稱相同，而且品番相同，或演出者與年份都合。
fn same_album<'a>(a: &Album, all: &'a [Value]) -> Option<&'a Value> {
    const CATALOG: [&str; 5] = ["品番", "编号", "商品编号", "目录编号", "规格品番"];
    // 「SEED(初回限定盤)(DVD付)」後面是版本才去掉；「迷星叫(Anime ver.)」是另一首
    const EDITION: [&str; 6] = ["盤", "限定", "通常", "初回", "Edition", "edition"];
    let titles = |x: &'a Value| called(x, |rest| EDITION.iter().any(|w| rest.contains(w))).any(|n| tkey(&plain_title(n)) == tkey(&plain_title(&a.title)));
    let named: Vec<&Value> = all.iter().filter(|x| titles(x)).collect();
    if let Some(x) = named.iter().find(|x| !a.catalog.is_empty() && facts(x).any(|f| CATALOG.contains(&f.0) && judge::catalog(f.1) == a.catalog)) {
        return Some(x);
    }
    // 單曲常常有同名的專輯，圖不一樣：本機是單曲時，對方不能是專輯，有標明單曲的先用
    let small = a.tracks.len() <= 6 && a.last <= 6 && a.discs <= 1 && a.tracks.iter().map(|t| t.1).sum::<f64>() < 1800.0;
    let form = |x: &Value, words: &[&str]| facts(x).any(|f| f.0 == "版本特性" && words.iter().any(|w| f.1.contains(w)));
    let single = |x: &Value| form(x, &["Single", "single", "Maxi", "单曲", "EP"]);
    let album = |x: &Value| !single(x) && (form(x, &["Album", "album", "专辑"]) || facts(x).any(|f| f.0 == "播放时长" && minutes(f.1).is_some_and(|m| m >= 35)));
    let near = |x: &Value| a.year.zip(year(x)).is_none_or(|(p, q)| (p - q).abs() <= 1);
    let good: Vec<&Value> = named.into_iter().filter(|x| near(x) && credited(x, &a.names, false) && !(small && album(x))).collect();
    good.iter().find(|x| small && single(x)).or(good.first()).copied()
}

/// 「43 m」「54:11」「1:31:36」「62 分」是幾分鐘。
fn minutes(t: &str) -> Option<i64> {
    static TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(?:(\d+):(\d+):\d+|(\d+):\d+|(?:(\d+)\s*(?:h|小时|時間)\D*)?(\d+)\s*(?:m|分))").expect("內建的規則"));
    let c = TIME.captures(t)?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
    Some((n(1) + n(4)) * 60 + n(2) + n(3) + n(5))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 種類、上映與否、年份、名稱、製作名單。
    fn one(id: i64, kind: &str, date: &str, name: &str, staff: &str) -> Value {
        let (t, p) = match kind { "anime" => (2, "TV"), "movie" => (2, "剧场版"), "game" => (4, "游戏"), "tv" => (6, "日剧"), "film" => (6, "电影"), _ => (6, "演出") };
        json!({"id": id, "type": t, "platform": p, "date": date, "name": name, "name_cn": "", "infobox": [{"key": "音乐", "value": staff}]})
    }

    fn chosen(album: &str, year: Option<i64>, who: &str, known: Option<(&str, i64)>, all: &[Value]) -> i64 {
        let name = judge::works(album).pop().unwrap();
        let known = known.map(|k| (k.0.to_string(), k.1));
        Clue::of(&name, &[(album, year)], [names::key(who)].into(), known).and_then(|c| pick(&name, &c, all).map(|h| h.x["id"].as_i64().unwrap())).unwrap_or(0)
    }

    #[test]
    fn same_name_needs_kind_and_year_or_people() {
        let kanon = [one(1, "game", "1999-06-04", "Kanon", "折戸伸治"), one(2, "anime", "2002-01-30", "Kanon", ""), one(3, "anime", "2006-10-05", "Kanon", "")];
        assert_eq!(chosen("Kanon ORIGINAL SOUNDTRACK", Some(1999), "", None, &kanon), 1);
        assert_eq!(chosen("TVアニメ「Kanon」オリジナルサウンドトラック", Some(2007), "", None, &kanon), 3);
        // 年份差很多：專輯上的人就在製作名單裡才算
        assert_eq!(chosen("Kanon ORIGINAL SOUNDTRACK", Some(2015), "別人", None, &kanon), 0);
        assert_eq!(chosen("Kanon ORIGINAL SOUNDTRACK", Some(2015), "折戸 伸治", None, &kanon), 1);
        // 專輯比作品早
        assert_eq!(chosen("TVアニメ「Kanon」サウンドトラック", Some(1999), "", None, &kanon), 0);
        // 標點不同的續作
        let k_on = [one(1, "anime", "2009-04-02", "けいおん！", ""), one(2, "anime", "2010-04-06", "けいおん！！", "")];
        assert_eq!(chosen("TVアニメ「けいおん!」オリジナルサウンドトラック", Some(2009), "", None, &k_on), 1);
        assert_eq!(chosen("TVアニメ「けいおん!!」オリジナルサウンドトラック", Some(2010), "", None, &k_on), 2);
        // 同年的動畫與遊戲分不出來；別處認成動畫也不能當佐證（它看的也是名稱與年份），要有共同的人
        let bebop = [one(1, "anime", "1998-04-03", "COWBOY BEBOP", "シートベルツ"), one(2, "game", "1998-05-14", "COWBOY BEBOP", "")];
        assert_eq!(chosen("COWBOY BEBOP ORIGINAL SOUNDTRACK", Some(1998), "", None, &bebop), 0);
        assert_eq!(chosen("COWBOY BEBOP ORIGINAL SOUNDTRACK", Some(1998), "", Some(("anime", 1998)), &bebop), 0);
        assert_eq!(chosen("COWBOY BEBOP ORIGINAL SOUNDTRACK", Some(1998), "シートベルツ", Some(("anime", 1998)), &bebop), 1);
        // 專輯沒寫年份：別處認出的和它相同，也沒有別部同名才算
        assert_eq!(chosen("Kanon サウンドトラック", None, "", None, &kanon[..1]), 0);
        assert_eq!(chosen("Kanon サウンドトラック", None, "", Some(("game", 1999)), &kanon[..1]), 1);
        assert_eq!(chosen("Kanon サウンドトラック", None, "", Some(("game", 1999)), &kanon), 0);
    }

    #[test]
    fn films_and_stage_plays_are_not_the_anime() {
        let both = [one(1, "anime", "2014-10-09", "四月は君の嘘", ""), one(2, "film", "2016-09-10", "四月は君の嘘", "吉俣良")];
        assert_eq!(chosen("映画「四月は君の嘘」オリジナル・サウンドトラック", Some(2016), "吉俣良", None, &both), 2);
        // 別處認成動畫，這裡年份更合的是真人版：至少有一個不對，留白
        assert_eq!(chosen("映画「四月は君の嘘」オリジナル・サウンドトラック", Some(2016), "", Some(("anime", 2014)), &both), 0);
        assert_eq!(chosen("映画「四月は君の嘘」オリジナル・サウンドトラック", Some(2015), "", None, &both[..1]), 0, "電視動畫不是電影");
        let near = [one(1, "movie", "2018-09-01", "君の膵臓をたべたい", ""), one(2, "film", "2017-07-28", "君の膵臓をたべたい", "")];
        assert_eq!(chosen("映画「君の膵臓をたべたい」オリジナル・サウンドトラック", Some(2017), "", Some(("anime", 2018)), &near), 0);
        // 作品名稱去掉了「劇場版」，對方的名稱還有
        assert_eq!(chosen("『劇場版 呪術廻戦 0』オリジナル・サウンドトラック", Some(2021), "", None, &[one(1, "stage", "2021-07-01", "呪術廻戦 0", ""), one(2, "movie", "2021-12-24", "劇場版 呪術廻戦 0", "")]), 2);
        let pedal = [one(1, "anime", "2013-10-07", "弱虫ペダル", "")];
        for t in ["舞台「弱虫ペダル」オリジナルサウンドトラック", "ミュージカル「弱虫ペダル」サウンドトラック"] {
            assert_eq!(chosen(t, Some(2014), "", None, &pedal), 0, "{t}");
        }
        assert_eq!(chosen("TVアニメ「弱虫ペダル」キャラクターソングアルバム", Some(2014), "", None, &pedal), 1);
        // 漫畫的印象專輯：年份剛好也不算，有共同的人才算
        assert_eq!(chosen("弱虫ペダル イメージアルバム", Some(2013), "別人", None, &pedal), 0);
        // 「連続テレビ小説」不是小說
        assert_eq!(chosen("NHK連続テレビ小説「あまちゃん」オリジナル・サウンドトラック", Some(2013), "", None, &[one(1, "tv", "2013-04-01", "あまちゃん", "")]), 1);
    }

    /// 專輯比作品早一年，多半是遊戲的原聲帶、後來才做成動畫的。
    #[test]
    fn an_album_before_the_work_needs_more_proof() {
        let sora = [one(1, "anime", "2012-01-08", "星の庭", "空野歌")];
        let song = "TVアニメ「星の庭」オープニングテーマ「風」";
        assert_eq!(chosen("星の庭 オリジナル・サウンドトラック", Some(2011), "ある会社", None, &sora), 0);
        assert_eq!(chosen("星の庭 オリジナル・サウンドトラック", Some(2011), "ある会社", Some(("anime", 2012)), &sora), 0, "別處認出的也不能當佐證");
        // 十二月先出的主題曲單曲：名稱寫明是電視動畫，同名的也只有這一部
        assert_eq!(chosen(song, Some(2011), "", Some(("anime", 2012)), &sora), 1);
        assert_eq!(chosen(song, Some(2010), "", None, &sora), 0, "早兩年不算");
        let two = [sora[0].clone(), one(2, "anime", "1999-04-01", "星の庭", "")];
        assert_eq!((chosen(song, Some(2011), "別人", None, &two), chosen(song, Some(2011), "空野 歌", None, &two)), (0, 1), "還有舊版時，要主題歌的人對得上");
        // 原作寫的是同一家公司，不算音樂的人
        let mut x = sora[0].clone();
        x["infobox"][0]["key"] = json!("原作");
        assert_eq!(chosen("星の庭 オリジナル・サウンドトラック", Some(2011), "空野歌", None, &[x]), 0);
    }

    /// 另一部也說得通，就不知道是哪一部。
    #[test]
    fn a_rival_leaves_it_blank() {
        let note = |a: &str, b: &str| [one(1, "anime", "2006-10-04", "DEATH NOTE", a), one(2, "film", "2006-06-17", "DEATH NOTE", b)];
        let ost = "DEATH NOTE オリジナル・サウンドトラック";
        let known = Some(("anime", 2006));
        assert_eq!(chosen(ost, Some(2006), "川井憲次", known, &note("", "川井憲次")), 0, "另一部有共同的人");
        let mut early = note("", "川井憲次");
        early[1]["date"] = json!("2001-06-17");
        assert_eq!(chosen(ost, Some(2006), "川井憲次", known, &early), 0, "年份差很多也一樣");
        assert_eq!(chosen(ost, Some(2006), "別人", known, &note("", "")), 0, "同一年有兩部");
        assert_eq!(chosen(ost, Some(2006), "平野義久", known, &note("平野義久", "")), 1, "這一部有共同的人");
        assert_eq!(chosen("TVアニメ「DEATH NOTE」オリジナル・サウンドトラック", Some(2006), "別人", known, &note("", "")), 1, "名稱寫明是動畫");
        // 遊戲早一年、動畫同一年，都說得通
        let heart = [one(1, "game", "2004-12-28", "ToHeart2", ""), one(2, "anime", "2005-10-03", "ToHeart2", "")];
        assert_eq!(chosen("ToHeart2 ORIGINAL SOUNDTRACK", Some(2005), "", Some(("anime", 2005)), &heart), 0);
        // 同一年的兩部，只有一部本來就叫這個名稱，也不能只看名稱
        let mut also = one(2, "film", "2016-09-10", "別的名稱", "");
        also["name_cn"] = json!("星の庭");
        assert_eq!(chosen("星の庭 オリジナル・サウンドトラック", Some(2016), "", None, &[one(1, "anime", "2016-04-01", "星の庭", ""), also.clone()]), 0);
        also["date"] = json!("2015-09-10");
        assert_eq!(chosen("星の庭 オリジナル・サウンドトラック", Some(2016), "", None, &[one(1, "anime", "2016-04-01", "星の庭", ""), also]), 1);
    }

    /// 專輯沒寫年份、別部又同名：要有共同的人。
    #[test]
    fn without_a_year_the_name_must_be_the_only_one() {
        let dororo = [one(1, "anime", "1969-04-06", "どろろ", "冨田勲"), one(2, "anime", "2019-01-07", "どろろ", "池頼広")];
        let ost = "どろろ オリジナル・サウンドトラック";
        assert_eq!(chosen(ost, None, "別人", Some(("anime", 2019)), &dororo), 0);
        assert_eq!(chosen(ost, None, "冨田勲", Some(("anime", 2019)), &dororo), 0);
        assert_eq!((chosen(ost, None, "池頼広", Some(("anime", 2019)), &dororo), chosen(ost, None, "別人", Some(("anime", 2019)), &dororo[1..])), (2, 2));
        // 印象專輯的年份不能當佐證
        assert_eq!(chosen("どろろ イメージアルバム", Some(2019), "別人", Some(("anime", 2019)), &dororo), 0);
    }

    /// 作品名稱前面的字認得才查：舞台、歌舞伎、輕小說列不完。
    #[test]
    fn unknown_forms_are_not_asked() {
        let ask = |t: &str| { let w = judge::works(t).pop().unwrap_or_else(|| panic!("{t}")); Clue::of(&w, &[(t, Some(2016))], HashSet::new(), None).is_some() };
        for t in ["ハイパープロジェクション演劇「星の庭」オリジナル・サウンドトラック", "LIVE STAGE「星の庭」オリジナル・サウンドトラック", "MANKAI STAGE『星の庭』オリジナル・サウンドトラック", "新作歌舞伎「星の庭」オリジナル・サウンドトラック",
                  "超体感ステージ「星の庭」オリジナル・サウンドトラック", "ライトノベル「星の庭」イメージアルバム", "オーディオドラマ「星の庭」オリジナル・サウンドトラック", "展覧会「星の庭」オリジナル・サウンドトラック", "TVアニメ『星の庭』ドラマCD「月の庭」"] {
            assert!(!ask(t), "{t}");
        }
        for t in ["TVアニメ「星の庭」オリジナル・サウンドトラック", "星の庭 オリジナル・サウンドトラック", "劇場版 星の庭 オリジナル・サウンドトラック", "「星の庭」オリジナル・サウンドトラック", "フジテレビ系ドラマ「星の庭」オリジナル・サウンドトラック", "TBS系 日曜劇場「星の庭」オリジナル・サウンドトラック",
                  "NHK大河ドラマ オリジナル・サウンドトラック「星の庭」", "NHK連続テレビ小説「星の庭」オリジナル・サウンドトラック", "TBS系金曜よる9時ドラマ「星の庭」オリジナル・サウンドトラック", "連続ドラマW「星の庭」オリジナル・サウンドトラック", "PS4ゲーム「星の庭」オリジナル・サウンドトラック",
                  "Calling my Twilight(TVアニメ「星の庭」エンディングテーマ)", "劇場用実写映画「星の庭」オリジナル・サウンドトラック", "オリジナルDVDアニメ 『星の庭』オリジナル・サウンドトラック"] {
            assert!(ask(t), "{t}");
        }
    }

    /// 只看年份時，別處列出同名的另一種也一樣近，就不收。
    #[test]
    fn another_kind_elsewhere_leaves_it_blank() {
        let bio = [one(1, "game", "2002-03-22", "バイオハザード", ""), one(2, "game", "1996-03-22", "バイオハザード", "")];
        let pick = |t: &str, others: &[(&str, i64)]| {
            let c = Clue::of("バイオハザード", &[(t, Some(2002))], HashSet::new(), None).unwrap();
            super::pick("バイオハザード", &Clue { others: others.iter().map(|o| (o.0.to_string(), o.1)).collect(), ..c }, &bio).map(|h| h.x["id"].as_i64().unwrap())
        };
        let ost = "バイオハザード オリジナル・サウンドトラック";
        assert_eq!((pick(ost, &[("film", 2002), ("game", 1996)]), pick(ost, &[("film", 2001)]), pick(ost, &[("game", 2002), ("film", 1998), ("film", 2004)])), (None, Some(1), Some(1)));
        assert_eq!(pick("ゲーム「バイオハザード」オリジナル・サウンドトラック", &[("film", 2002)]), Some(1), "名稱寫明是遊戲");
    }

    #[test]
    fn introductions_are_plain_text() {
        let x = |t: &str| words(&json!({"summary": t}), 40);
        assert_eq!(x("[b]简介[/b]\r\n　　[url=https://bgm.tv/person/1]某人[/url]的故事，从这里开始。\r\n\r\n\r\n[mask]凶手是他[/mask]完"), Some("简介\n某人的故事，从这里开始。\n\n完".into()));
        assert_eq!(x(&"字".repeat(500)).unwrap().chars().count(), 40);
        assert_eq!((x("歌手。"), x("")), (None, None));
        assert_eq!(x("[TV] 放送開始は四月から。"), Some("[TV] 放送開始は四月から。".into()));
        // 只還原一次；仍然只是文字
        assert_eq!(x("I&#39;ve 与 R&amp;B，S&#x30FB;A&nbsp;&quot;新作&quot; OP&ED"), Some("I've 与 R&B，S・A \"新作\" OP&ED".into()));
        assert_eq!(x("&amp;lt;b&amp;gt; &lt;script&gt; &#0;&#1114112;&foo; 介绍"), Some("&lt;b&gt; <script> &#1114112;&foo; 介绍".into()));
    }

    #[test]
    fn covers_need_the_artist_or_the_number() {
        let x = |name: &str, date: &str, who: &str, no: &str| json!({"id": 1, "name": name, "date": date, "infobox": [{"key": "艺术家", "value": who}, {"key": "品番", "value": [{"v": no}]}]});
        let a = Album { title: "claire [初回限定盤]".into(), named: true, names: [names::key("花澤 香菜")].into(), year: Some(2013), catalog: judge::catalog("SVWC-7920"), ..Default::default() };
        let ok = |v: Value| same_album(&a, &[v]).is_some();
        assert!(ok(x("claire", "2013-02-20", "花澤香菜 / 北川勝利", "")) && ok(x("claire", "1999-01-01", "", "SVWC 7920")));
        assert!(ok(x("claire", "2013-02-20", "某角色(CV:花澤香菜)", "")));
        assert!(!ok(x("claire", "2013-02-20", "別人", "")) && !ok(x("claire", "2018-02-20", "花澤香菜", "")) && !ok(x("clair", "2013-02-20", "花澤香菜", "")));
    }

    /// 單曲不能拿同名專輯的圖；有標明是單曲的先用。括號裡是版本才去掉。
    #[test]
    fn singles_do_not_take_the_album_cover() {
        let x = |id: i64, name: &str, form: &str, time: &str| json!({"id": id, "name": name, "date": "1999-03-10", "infobox": [{"key": "艺术家", "value": "宇多田ヒカル"}, {"key": "版本特性", "value": form}, {"key": "播放时长", "value": time}]});
        let have = |title: &str, n: usize, last: i64| Album { title: title.into(), named: true, names: [names::key("宇多田ヒカル")].into(), year: Some(1999), tracks: vec![("曲".into(), 250.0); n], discs: 1, last, ..Default::default() };
        let got = |a: &Album, all: &[Value]| same_album(a, all).map_or(0, |x| x["id"].as_i64().unwrap());
        let (single, album) = (have("First Love", 4, 4), have("First Love", 12, 12));
        let all = [x(1, "First Love", "CD", "54:11"), x(2, "First Love", "EP", "17 m")];
        assert_eq!((got(&single, &all), got(&single, &all[..1]), got(&album, &all)), (2, 0, 1));
        for (form, time, want) in [("Album, CD", "", 0), ("", "35 分", 0), ("", "1:31:36", 0), ("", "34 m", 3), ("Single / CD+DVD", "62 分", 3), ("", "", 3)] {
            assert_eq!(got(&single, &[x(3, "First Love", form, time)]), want, "{form} {time}");
        }
        assert_eq!(got(&have("First Love", 2, 9), &all), 1, "只有其中幾首的專輯");
        assert_eq!(got(&single, &[x(1, "First Love", "CD", ""), x(2, "First Love", "Single", "")]), 2, "有標明單曲的先用");
        for (name, want) in [("First Love(初回限定盤)(DVD付)", 4), ("First Love (通常盤)", 4), ("First Love (Anime ver.) / 別の歌", 0)] {
            assert_eq!(got(&single, &[x(4, name, "", "")]), want, "{name}");
        }
    }

    #[test]
    fn people_share_albums_songs_or_works() {
        let p = Person { key: names::key("立山秋航"), albums: [tkey("星の庭の音楽集")].into(), songs: vec![judge::Song { title: "シュガーソングとビターステップ".into(), dur: 0.0, made: true }], ..Default::default() };
        let did = |t: i64, staff: &str, name: &str| shared(&p, &json!([{"type": t, "staff": staff, "name": name, "name_cn": ""}]), &[tkey("けものフレンズ")].into(), true);
        assert!(did(3, "艺术家", "星の庭の音楽集") && did(3, "作曲", "シュガーソングとビターステップ / 別の歌") && did(2, "音乐", "けものフレンズ"));
        assert!(!did(2, "原画", "けものフレンズ") && !did(2, "音乐", "別のアニメ") && !did(3, "作曲", "別の歌") && !did(1, "作者", "星の庭の音楽集"));
        let b = |y, m, d| born(&json!({"birth_year": y, "birth_mon": m, "birth_day": d}));
        assert_eq!((b(1989, 2, 25).as_deref(), b(0, 2, 25), b(1989, 0, 0)), (Some("1989-02-25"), None, None));
    }
}
