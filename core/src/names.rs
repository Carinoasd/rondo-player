//! 把 tag 裡的人名字串拆成一個個人物。處理的寫法見 `rondo/names.py` 開頭。
use crate::text::{is_space, norm, strip, S};
use regex::{Captures, Regex};
use std::collections::HashSet;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credit {
    pub name: String,
    /// 這個人以哪個角色的身分演出
    pub character: Option<String>,
}

fn credit(name: &str, character: Option<&str>) -> Credit {
    Credit { name: name.to_string(), character: character.map(str::to_string) }
}

const JUNK: &[&str] = &["", "-", "va", "v.a", "v.a.", "variousartists", "various", "variousartist", "unknown", "unknownartist",
                        "ヴァリアス・アーティスト", "オムニバス", "n/a", "none"];

fn re(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"[\s]", &format!("[{S}]"))).expect("內建的規則")
}

macro_rules! rule {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($pattern));
    };
}

// Python 版用一條帶前瞻的規則；這裡拆成兩條，第二條多吃的最後一個字就是前瞻的那個字
rule!(CV_SEP, r"^[\s]*(?i:c\.?[\s]?v|歌|vo|vocal)(?:(?:[\s]*[.:])+[\s]*|[\s]+)");
// 沒有分隔、直接接名字的，「CV水瀬いのり」「Vo初音ミク」才是標示；「歌愛ユキ」「Voïvod」是名字
rule!(CV_GLUED, r"^[\s]*(?:(?i:c\.?[\s]?v|vo|vocal)[^\x00-\x7fÀ-ɏ\x{0300}-\x{036f}Ḁ-ỿ]|歌[^\x00-\x7f\p{L}\p{N}])");
// 0.8.0 以前直接接什麼字都當成標示，「歌愛ユキ」變成「愛ユキ」
rule!(CV_ONCE, r"^[\s]*(?i:c\.?[\s]?v|歌|vo|vocal)[^\x00-\x7f]");
// 「Vocal Point」「C.V. Jørgensen」也是名字；「vocal nomico」「Vocal GUMI」不是
rule!(NAMED, r"^(?:Vo(?:cal)?|C\. ?V\.) +[A-ZÀ-ÖØ-ÞĀ-ɏ][^A-Z]");
/// 有 CV 標示的括號
const OPEN: &str = r"\([\s]*(?i:c\.?[\s]?v)[^A-Za-z0-9)]";
rule!(CAST, OPEN);
// 「μ's [高坂穂乃果(CV.新田恵海)、…]」「チマメ隊(チノ(CV:水瀬いのり)、…)」「くろむ【CV:東山奈央】」外面那一層
rule!(BOX, r"[\[［【]([^\[\]［］【】]*)[\]］】]|\(((?:[^()]*\([^()]*\))+[^()]*)\)");
rule!(FROM, &format!(r"({OPEN}[^()]*\))[\s]*(?i:from)[\s]+"));
rule!(STARRING, &format!(r"[\s]+(?i:starring)[\s]+([^(),、;/]*{OPEN})"));
rule!(LABEL, r"^[\s]*[^:()]{1,14}:[\s]*([^\s\x1c-\x1f])");
rule!(FEAT, r"(?i)[\s]+(?:feat|ft|featuring)\b\.?[\s]*");
rule!(FEAT_INNER, r"(?i)^(?:feat|ft)\b");
// 「A with B」。with 也是普通的字，要看前後才知道是不是兩個人，見 `withs`
rule!(WITH, r"(?i)[\s]+(?:with[\s]+|w/[\s]*)");
rule!(WITH_INNER, r"(?i)^(?:with[\s]+|w/[\s]*)");
// 後面接這些字的不是另一個人：「MAN WITH A MISSION」「Charlie Parker with Strings」
rule!(NOT_WHO, r"(?i)^(?:(?:a|an|me|my|you|your|us|our|him|his|her|them|their|it|no|all|love)(?:[^\p{L}\p{N}_'’-]|$)|(?:friends|strings|orchestra|chorus|choir|band|piano|guests)[\s]*(?:$|[,、;/&×()\x00\n]))");
rule!(FIRST_WORD, r"^\w+\.?[\s]*");
rule!(TAIL, r"^(.*?[^\s\x1c-\x1f])[\s]*\(([^()]*)\)[\s]*$");
rule!(ROLE, r"(?i)^[\s]*(?:作詞|作曲|編曲|作編曲|作詞・作曲|music|lyrics|words|arrange(?:ment)?)[\s]*:[\s]*");
rule!(WORD, r"[\p{L}\p{N}_]");
/// 名字本身就含有分隔符號的團體，不拆開。`rondo/names.py` 有同一份。
const FIXED: &[&str] = &["22/7", "ハロー、ハッピーワールド!", "Hello, Happy World!", "MYTH & ROID", "+α/あるふぁきゅん。", "ラッツ & スター",
                         "Wake Up, Girls!", "Run Girls, Run!", "Fear, and Loathing in Las Vegas", "Earth, Wind & Fire", "AC/DC",
                         "MAN WITH A MISSION", "Sleeping with Sirens", "Down with Webster", "Swimming with Dolphins", "Dances with White Girls", "Dance with the Dead", "諭吉佳作/men"];
/// 後來才加進 `FIXED` 的：以前被拆成哪一個人、現在的名字、以前拆出來的另一半。放在前一半身上的東西要跟過去；另一半（men）可能真的是別人，不動。
pub(crate) const JOINED: &[(&str, &str, &str)] = &[("諭吉佳作", "諭吉佳作/men", "men")];
/// 公司名稱的字尾：「Bank of Innovation, Inc.」是一家公司，不是兩個人。
const COMPANY: &str = r"inc|ltd|llc|l\.l\.c|corp|corporation|co|gmbh|k\.k|s\.a|plc|limited|incorporated";
// 名字裡的分隔符號先換成 Unicode 保留給私人使用的字，拆完再換回來
const SEPS: [(char, char); 5] = [(',', '\u{e000}'), ('、', '\u{e001}'), ('&', '\u{e002}'), ('/', '\u{e003}'), (' ', '\u{e004}')];
static KEEP: LazyLock<Regex> = LazyLock::new(|| {
    let names: Vec<String> = FIXED.iter().map(|n| {
        n.chars().map(|c| match c {
            ' ' => format!("[{S}]*"),
            '!' => "[!！]?".into(),
            '。' => "。?".into(),
            ',' | '&' | '、' | '/' => format!("[{S}]*{c}[{S}]*"),
            c => regex::escape(&c.to_string()),
        }).collect()
    }).collect();
    Regex::new(&format!(r"(?i)(^|[^\p{{L}}\p{{N}}_])({})($|[^\p{{L}}\p{{N}}_])", names.join("|"))).expect("內建的規則")
});
static FIRM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)([^\x00-\x20,、;/&×(]),([{S}]*(?:{COMPANY})\.?)([{S}]*(?:$|[,、;/&×()\x00\n])|[{S}]+(?:feat|ft|featuring)[^\p{{L}}\p{{N}}_])")).expect("內建的規則")
});
// 兩邊都像日文姓名（漢字開頭、三到七字、沒有英數）時，& 和 ・ 才當成分隔
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    let jp = r"[\x{4e00}-\x{9fff}々][\x{3040}-\x{30fa}\x{30fc}-\x{30ff}\x{4e00}-\x{9fff}々 ]{2,6}";
    Regex::new(&format!("^{jp}(?:[&・]{jp})+$")).expect("內建的規則")
});

/// 去掉開頭的「CV.」「歌:」等標示；沒有標示時回傳 None。
fn after_cv(s: &str) -> Option<&str> {
    after(&CV_GLUED, s)
}

fn after<'a>(glued: &Regex, s: &'a str) -> Option<&'a str> {
    if let Some(m) = CV_SEP.find(s) {
        return Some(&s[m.end()..]);
    }
    glued.find(s).and_then(|m| m.as_str().char_indices().next_back()).map(|(i, _)| &s[i..])
}

/// 這個名字在 0.8.0 以前可能是哪些鍵：「歌愛ユキ」被削成「愛ユキ」，「C.V.：東山奈央」留下冒號。
pub(crate) fn once(name: &str) -> Vec<String> {
    after(&CV_ONCE, name).map(key).into_iter().chain([format!(":{}", key(name))]).collect()
}

/// `sure` 是括號裡已經寫了標示的，不會是「Vocal Point」這種名字。
fn drop_cv(s: &str, sure: bool) -> &str {
    if !sure && NAMED.is_match(s) { s } else { strip(after_cv(s).unwrap_or(s)) }
}

fn drop_role(s: &str) -> &str {
    ROLE.find(s).map_or(s, |m| &s[m.end()..])
}

/// 同一個人的不同寫法（空格、全半形、大小寫）得到同一個鍵。
pub fn key(name: &str) -> String {
    norm(name)
}

fn guard(s: &str) -> String {
    SEPS.iter().fold(s.to_string(), |s, (a, b)| s.replace(*a, &b.to_string()))
}

fn plain(s: &str) -> String {
    SEPS.iter().fold(s.to_string(), |s, (a, b)| s.replace(*b, &a.to_string()))
}

/// 把不能拆的名字包起來。規則會用到後面那個字，所以一次換一個，從換好的地方繼續找。
fn keep(mut s: String) -> String {
    for (rule, only_comma) in [(&*KEEP, false), (&*FIRM, true)] {
        let mut at = 0;
        while let Some(m) = rule.captures_at(&s, at) {
            let (from, to) = if only_comma { let end = m[1].len(); (m.get(1).expect("有群組").start() + end, m.get(2).expect("有群組").start()) } else { let g = m.get(2).expect("有群組"); (g.start(), g.end()) };
            let new = guard(&s[from..to]);
            at = from + new.len();
            s.replace_range(from..to, &new);
        }
    }
    s
}

fn is_junk(name: &str, key: &str) -> bool {
    JUNK.contains(&key) || !WORD.is_match(name)
}

/// 把分開兩個人的 with 換成逗號；括號裡的不動。前後有一邊沒有名字的不算，例如「With Confidence」。
fn withs(s: &str) -> String {
    let count = |s: &str, x| s.chars().filter(|c| *c == x).count();
    let balanced = count(s, '(') == count(s, ')');
    let (mut out, mut at) = (String::new(), 0);
    for m in WITH.find_iter(s) {
        let (before, after) = (&s[..m.start()], &s[m.end()..]);
        let edge = |c: Option<char>| c.is_none_or(|c| ",、;/&×・\0\n".contains(c));
        if edge(before.chars().next_back()) || edge(after.chars().next()) || NOT_WHO.is_match(after) || balanced && count(before, '(') > count(before, ')') {
            continue;
        }
        out += &s[at..m.start()];
        out += " , ";
        at = m.end();
    }
    out + &s[at..]
}

fn split(s: &str) -> Vec<String> {
    let s = withs(&FEAT.replace_all(s, " , "));
    let chars: Vec<char> = s.chars().collect();
    let count = |x| chars.iter().filter(|c| **c == x).count();
    let balanced = count('(') == count(')');
    let (mut out, mut buf, mut depth) = (Vec::new(), String::new(), 0usize);
    for (i, &c) in chars.iter().enumerate() {
        if balanced && c == '(' {
            depth += 1;
        } else if balanced && c == ')' {
            depth = depth.saturating_sub(1);
        }
        let after_paren = || buf.trim_end_matches(is_space).ends_with(')');
        let cut = depth == 0
            && match c {
                ',' | '、' | ';' | '/' | '\0' | '\n' => true,
                '&' | '×' => after_paren() || (i > 0 && chars[i - 1] == ' ' && chars.get(i + 1) == Some(&' ')),
                '・' => after_paren(),
                _ => false,
            };
        if cut {
            out.push(std::mem::take(&mut buf));
        } else {
            buf.push(c);
        }
    }
    out.push(buf);
    let mut parts = Vec::new();
    for x in out {
        if PAIR.is_match(strip(&x)) {
            parts.extend(x.split(['&', '・']).map(|y| strip(y).to_string()));
        } else {
            parts.push(strip(&x).to_string());
        }
    }
    parts.retain(|x| !x.is_empty());
    parts
}

fn members(inner: &str, sure: bool) -> Vec<&str> {
    inner.split([',', '、', '/', '・', '&', ';']).map(|p| drop_cv(strip(p), sure)).filter(|p| !p.is_empty()).collect()
}

/// 外面又包一層的、「from 團名」「團名 starring」換成平常的寫法。只動有 CV 標示的：「SawanoHiroyuki[nZk]」「TK from 凛として時雨」本身就是名字。
fn usual(s: &str) -> String {
    let s = BOX.replace_all(s, |c: &Captures| {
        let inner = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
        let one = format!("({inner})");
        if CAST.is_match(inner) {
            format!(" , {inner} , ")
        } else if !inner.contains('(') && CAST.is_match(&one) {
            one
        } else {
            c[0].to_string()
        }
    });
    let s = FROM.replace_all(&s, "$1 , ");
    STARRING.replace_all(&s, " , $1").into_owned()
}

/// `singer` 為真時，括號裡的多個名字視為成員；作曲者的括號多半是所屬公司，直接略過。
pub fn parse<S: AsRef<str>>(values: &[S], singer: bool) -> Vec<Credit> {
    read(values, singer, true)
}

/// 0.8.0 以前不認得 `usual` 那些寫法時拆出來的，用來找使用者的資料原本放在哪個名字上。
pub(crate) fn before<S: AsRef<str>>(values: &[S], singer: bool) -> Vec<Credit> {
    read(values, singer, false)
}

fn read<S: AsRef<str>>(values: &[S], singer: bool, boxes: bool) -> Vec<Credit> {
    let mut out: Vec<Credit> = Vec::new();
    for value in values {
        let value: String = value.as_ref().chars().map(|c| match c {
            '（' => '(', '）' => ')', '：' => ':', '，' => ',', '；' => ';', '／' => '/', '＆' => '&', c => c,
        }).collect();
        let mut value = keep(value);
        if boxes {
            value = usual(&value);
        }
        for item in split(drop_role(&value)) {
            let item = drop_role(&item);
            let Some(m) = TAIL.captures(item) else {
                out.push(credit(drop_cv(item, false), None));
                continue;
            };
            let (base, inner) = (strip(&m[1]), strip(&m[2]));
            if after_cv(inner).is_some() {
                let base = if boxes { drop_cv(base, false) } else { base };
                out.extend(members(&withs(inner), true).into_iter().map(|v| credit(v, Some(base))));
            } else if FEAT_INNER.is_match(inner) {
                out.push(credit(base, None));
                out.extend(members(&FIRST_WORD.replace(inner, ""), false).into_iter().map(|v| credit(v, None)));
            } else if let Some(rest) = WITH_INNER.find(inner).map(|m| &inner[m.end()..]).filter(|r| !r.is_empty() && !NOT_WHO.is_match(r)) {
                out.push(credit(base, None));
                out.extend(members(&withs(rest), false).into_iter().map(|v| credit(v, None)));
            } else if let Some(label) = LABEL.captures(inner).filter(|_| singer) {
                let rest = &inner[label.get(1).expect("有群組").start()..];
                out.extend(members(rest, true).into_iter().map(|v| credit(v, Some(base))));
            } else {
                out.push(credit(base, None));
                let names = if singer { members(inner, false) } else { Vec::new() };
                if names.len() > 1 {
                    out.extend(names.into_iter().map(|v| credit(v, None)));
                }
            }
        }
    }
    for c in &mut out {
        c.name = plain(&c.name);
        c.character = c.character.take().map(|x| plain(&x));
    }
    let mut seen = HashSet::new();
    out.retain(|c| {
        let k = key(&c.name);
        let ch = c.character.as_deref().filter(|x| !x.is_empty()).map(key);
        !is_junk(&c.name, &k) && seen.insert((k, ch))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(s: &str) -> Vec<(String, Option<String>)> {
        parse(&[s], true).into_iter().map(|c| (c.name, c.character)).collect()
    }

    #[test]
    fn singers() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("イクス・エリザベッタ (CV. 本渡楓)", &[("本渡楓", "イクス・エリザベッタ")]),
            ("くろむ (CV. 東山奈央), 悪イルミ (CV. 村瀬歩)", &[("東山奈央", "くろむ"), ("村瀬歩", "悪イルミ")]),
            ("ガヴリール(CV富田美憂)、ヴィーネ(CV大西沙織)", &[("富田美憂", "ガヴリール"), ("大西沙織", "ヴィーネ")]),
            ("天乃リリサ(CV 前田佳織里)・橘 美花莉(CV 鬼頭明里)", &[("前田佳織里", "天乃リリサ"), ("鬼頭明里", "橘 美花莉")]),
            ("甘神三姉妹(CV.上坂すみれ,CV.本渡楓,CV.若山詩音)",
             &[("上坂すみれ", "甘神三姉妹"), ("本渡楓", "甘神三姉妹"), ("若山詩音", "甘神三姉妹")]),
            ("朝武芳乃（CV：遥そら）", &[("遥そら", "朝武芳乃")]),
            ("冬馬かずさ(Piano:松本あすか)", &[("松本あすか", "冬馬かずさ")]),
            ("中野家の五つ子(花澤香菜・竹達彩奈・伊藤美来)",
             &[("中野家の五つ子", ""), ("花澤香菜", ""), ("竹達彩奈", ""), ("伊藤美来", "")]),
            ("内田真礼 feat. 上坂すみれ", &[("内田真礼", ""), ("上坂すみれ", "")]),
            ("Hanon & Kotoha", &[("Hanon", ""), ("Kotoha", "")]),
            ("岸田教団&THE明星ロケッツ", &[("岸田教団&THE明星ロケッツ", "")]),
            ("手嶌 葵&平井 堅", &[("手嶌 葵", ""), ("平井 堅", "")]),
            ("青海佑樹・川井良太", &[("青海佑樹", ""), ("川井良太", "")]),
            ("エドガー・サリヴァン", &[("エドガー・サリヴァン", "")]),
            ("(K)NoW_NAME", &[("(K)NoW_NAME", "")]),
            ("SawanoHiroyuki[nZk]", &[("SawanoHiroyuki[nZk]", "")]),
            ("22/7", &[("22/7", "")]),
            ("ハロー、ハッピーワールド！", &[("ハロー、ハッピーワールド！", "")]),
            ("MYTH & ROID", &[("MYTH & ROID", "")]),
            ("+α/あるふぁきゅん。", &[("+α/あるふぁきゅん。", "")]),
            ("ラッツ＆スター , 22/7", &[("ラッツ&スター", ""), ("22/7", "")]),
            ("藍井エイル feat. MYTH & ROID / 22/7", &[("藍井エイル", ""), ("MYTH & ROID", ""), ("22/7", "")]),
            ("滝川みう(CV:西條和), 22/7", &[("西條和", "滝川みう"), ("22/7", "")]),
            ("弦巻こころ(CV.伊藤美来)、ハロー、ハッピーワールド!", &[("伊藤美来", "弦巻こころ"), ("ハロー、ハッピーワールド!", "")]),
            ("122/7", &[("122", ""), ("7", "")]),
            ("Hanon & ROID", &[("Hanon", ""), ("ROID", "")]),
            ("Aimer with chelly", &[("Aimer", ""), ("chelly", "")]),
            ("Aimer WITH chelly With 藍井エイル", &[("Aimer", ""), ("chelly", ""), ("藍井エイル", "")]),
            ("Aimer w/ chelly", &[("Aimer", ""), ("chelly", "")]),
            ("Aimer w/chelly", &[("Aimer", ""), ("chelly", "")]),
            ("Aimer (with chelly & 22/7)", &[("Aimer", ""), ("chelly", ""), ("22/7", "")]),
            ("Aimer（w/ chelly）", &[("Aimer", ""), ("chelly", "")]),
            ("くろむ (CV. 東山奈央 with 村瀬歩)", &[("東山奈央", "くろむ"), ("村瀬歩", "くろむ")]),
            ("くろむ (CV. 東山奈央) with 村瀬歩", &[("東山奈央", "くろむ"), ("村瀬歩", "")]),
            ("諭吉佳作/men", &[("諭吉佳作/men", "")]),
            ("諭吉佳作／men、甲", &[("諭吉佳作/men", ""), ("甲", "")]),
            ("甲/men", &[("甲", ""), ("men", "")]),
            ("MAN WITH A MISSION", &[("MAN WITH A MISSION", "")]),
            ("man with a mission", &[("man with a mission", "")]),
            ("milet × MAN WITH A MISSION", &[("milet", ""), ("MAN WITH A MISSION", "")]),
            ("MAN WITH A MISSION with milet", &[("MAN WITH A MISSION", ""), ("milet", "")]),
            ("milet with MAN WITH A MISSION feat. Sleeping With Sirens", &[("milet", ""), ("MAN WITH A MISSION", ""), ("Sleeping With Sirens", "")]),
            ("Dance With The Dead", &[("Dance With The Dead", "")]),
            ("Elton John with The Band", &[("Elton John", ""), ("The Band", "")]),
            ("Boy with a Coin", &[("Boy with a Coin", "")]),
            ("Aimer with A-chan", &[("Aimer", ""), ("A-chan", "")]),
            ("Charlie Parker with Strings", &[("Charlie Parker with Strings", "")]),
            ("Aimer, With Confidence", &[("Aimer", ""), ("With Confidence", "")]),
            ("Aimer feat. With Confidence", &[("Aimer", ""), ("With Confidence", "")]),
            ("Come With", &[("Come With", "")]),
            ("Withered & Bewith", &[("Withered", ""), ("Bewith", "")]),
            ("Foo (Bar with Baz)", &[("Foo", "")]),
            ("歌愛ユキ", &[("歌愛ユキ", "")]),
            ("稲葉曇 feat. 歌愛ユキ", &[("稲葉曇", ""), ("歌愛ユキ", "")]),
            ("喜矢武豊、歌広場淳", &[("喜矢武豊", ""), ("歌広場淳", "")]),
            ("VOCALOID (歌愛ユキ・初音ミク)", &[("VOCALOID", ""), ("歌愛ユキ", ""), ("初音ミク", "")]),
            ("くろむ (CV:初音ミク・歌愛ユキ)", &[("初音ミク", "くろむ"), ("歌愛ユキ", "くろむ")]),
            ("くろむ (歌唱：東山奈央)", &[("東山奈央", "くろむ")]),
            ("Voïvod", &[("Voïvod", "")]),
            ("Vo Vo Tau", &[("Vo Vo Tau", "")]),
            ("Vocal Point", &[("Vocal Point", "")]),
            ("Pentatonix (feat. Vocal Point)", &[("Pentatonix", ""), ("Vocal Point", "")]),
            ("Anne Linnet, C.V. Jørgensen", &[("Anne Linnet", ""), ("C.V. Jørgensen", "")]),
            ("歌：歌愛ユキ", &[("歌愛ユキ", "")]),
            ("歌　東山奈央", &[("東山奈央", "")]),
            ("くろむ (歌…東山奈央)", &[("…東山奈央", "くろむ")]),
            ("Vo.東山奈央 / Vo Rita", &[("東山奈央", ""), ("Vo Rita", "")]),
            ("vo東山奈央", &[("東山奈央", "")]),
            ("Vocal 東山奈央", &[("東山奈央", "")]),
            ("Vocal: Rita", &[("Rita", "")]),
            ("vocal nomico", &[("nomico", "")]),
            ("Vocal GUMI", &[("GUMI", "")]),
            ("C.V.水瀬いのり", &[("水瀬いのり", "")]),
            ("CV水瀬いのり", &[("水瀬いのり", "")]),
            ("くろむ (C.V.：東山奈央), しろむ (Vo. : 茶太)", &[("東山奈央", "くろむ"), ("茶太", "しろむ")]),
            ("C.V.：Nao Touyama", &[("Nao Touyama", "")]),
            ("μ's [高坂穂乃果(CV.新田恵海)、絢瀬絵里(CV.南條愛乃)]", &[("μ's", ""), ("新田恵海", "高坂穂乃果"), ("南條愛乃", "絢瀬絵里")]),
            ("ストレイライト【芹沢あさひ（CV:田中有紀）】 & ハロー、ハッピーワールド！［弦巻こころ(CV.伊藤美来)］",
             &[("ストレイライト", ""), ("田中有紀", "芹沢あさひ"), ("ハロー、ハッピーワールド！", ""), ("伊藤美来", "弦巻こころ")]),
            ("チマメ隊（チノ（CV：水瀬いのり）、マヤ（CV：徳井青空））", &[("チマメ隊", ""), ("水瀬いのり", "チノ"), ("徳井青空", "マヤ")]),
            ("Afterglow[Vo.美竹蘭(CV:佐倉綾音)]", &[("Afterglow", ""), ("佐倉綾音", "美竹蘭")]),
            ("くろむ【CV：東山奈央】、しろむ［CV:茶太］", &[("東山奈央", "くろむ"), ("茶太", "しろむ")]),
            ("高海千歌(CV.伊波杏樹)、桜内梨子(CV.逢田梨香子) from Aqours", &[("伊波杏樹", "高海千歌"), ("逢田梨香子", "桜内梨子"), ("Aqours", "")]),
            ("Afterglow starring 美竹蘭(CV:佐倉綾音)", &[("Afterglow", ""), ("佐倉綾音", "美竹蘭")]),
            ("SawanoHiroyuki[nZk] & [Alexandros], TK from 凛として時雨、くろむ(CV:東山奈央)",
             &[("SawanoHiroyuki[nZk]", ""), ("[Alexandros]", ""), ("TK from 凛として時雨", ""), ("東山奈央", "くろむ")]),
            ("μ's [高坂穂乃果、絢瀬絵里], シェリル・ノーム starring May'n", &[("μ's [高坂穂乃果", ""), ("絢瀬絵里]", ""), ("シェリル・ノーム starring May'n", "")]),
            ("くろむ (Vocal Rita)", &[("Rita", "くろむ")]),
            ("くろむ (C.V. Nao Touyama, C.V. Inori Minase)", &[("Nao Touyama", "くろむ"), ("Inori Minase", "くろむ")]),
            ("V.A.", &[]),
            (" ", &[]),
        ];
        for (text, want) in cases {
            let want: Vec<_> = want.iter().map(|(n, c)| (n.to_string(), (!c.is_empty()).then(|| c.to_string()))).collect();
            assert_eq!(pairs(text), want, "{text}");
        }
    }

    #[test]
    fn composers() {
        for (text, want) in [
            ("Fred Ebb / John Kander", vec!["Fred Ebb", "John Kander"]),
            ("小高光太郎,UiNA", vec!["小高光太郎", "UiNA"]),
            ("本多友紀(Arte Refact)", vec!["本多友紀"]),
            ("作曲：本間昭光", vec!["本間昭光"]),
            ("Bank of Innovation, Inc.", vec!["Bank of Innovation, Inc."]),
            ("Foo Co., Ltd. / 光田康典", vec!["Foo Co., Ltd.", "光田康典"]),
            ("Foo, Inc. feat. Bar", vec!["Foo, Inc.", "Bar"]),
            ("光田康典、土屋俊輔", vec!["光田康典", "土屋俊輔"]),
            ("持田裕輔, 佐藤良成", vec!["持田裕輔", "佐藤良成"]),
            ("Alice with Incubus", vec!["Alice", "Incubus"]),
            ("Alice, Incubus", vec!["Alice", "Incubus"]),
            ("Alice, Co Bar", vec!["Alice", "Co Bar"]),
            ("C. V. Stanford", vec!["C. V. Stanford"]),
            ("歌：東山奈央", vec!["東山奈央"]),
        ] {
            assert_eq!(parse(&[text], false).into_iter().map(|c| c.name).collect::<Vec<_>>(), want, "{text}");
        }
    }

    #[test]
    fn key_merges_spacing_and_width() {
        assert_eq!(key("手嶌 葵"), key("手嶌葵"));
        assert_eq!(key("ＣｌａｒｉＳ"), key("ClariS"));
    }
}
