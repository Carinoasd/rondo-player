//! 沒有標明編碼的舊文字是哪一種：CUE、MP3 的標籤、歌詞檔。
//!
//! 同一串位元組常常好幾種都解得開，只看有沒有錯分不出來。這裡替每一種算代價：解出來的字越常用越便宜，
//! 罕用字、沒有定義的字、解不開的位元組都很貴，加起來最小的最像。數字大約是「要問幾個是非題才猜得到是哪個字」。
//! 差不多的時候不換，維持原本的結果。不看系統的語系：別人做的檔案和這台電腦無關。
use encoding_rs::{Encoding, BIG5, EUC_JP, EUC_KR, GBK, SHIFT_JIS, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252};
use std::collections::HashSet;

/// 最常用的字：繁體、簡體、日文、韓文各一些，再加上標點與常見的半形片假名。
const COMMON: &str = "的一是不了在人有我他她你这這个個们們来來上中大为為和国國地到说說时時要就出会會可也对對生能而子那得于於着著下自之年过過后後作里裡道行所然家事成方多去如都同现現当當没沒动動面起看定天分还還进進好小\
心爱愛情梦夢歌夜风風花雨雪月星云雲海山水光声聲泪淚恋戀寂寞孤独獨等离離别別再见見永远遠忘记記忆憶想思念相亲親红紅白黑青蓝藍长長江河春夏秋冬东東西南北日明今飞飛走回头頭手眼开開无無新老男女儿兒真美世界命活路城街车車站门門楼樓酒空千万萬百二三四五六七八九十第号號曲乐樂章舞唱听聽语語话話名字高前\
桜戦楽君僕私本音色少朝影詞編主題劇場版物旅駅涙黒銀金使田木村川林藤井野原橋島佐伊渡辺石太郎李王张張陈陳黄黃周刘劉吴吳蔡孙孫\
이다는의가을고에하지사랑나너내그대날해아어리라마기인은를도만서한로여시자별밤눈물비봄꽃길우수노래말안없모든람오김박정\
、。，．・·…「」『』（）！？：～々☆★♪《》“”‘’–—¡¿´«»°º½ｱｲｶｷｸｺｼｽﾀﾁﾄﾅﾉﾌﾏﾗﾘﾙﾚﾛﾝｯｰﾞ";

/// 看這麼多就夠了；標籤裡可以有好幾 MB 的文字。
const ENOUGH: usize = 8 << 10;

/// 是不是在這種編碼的常用字區，看第一個位元組。簡中與韓文的第二個位元組小於 0xa1 的，是後來補的字。
fn home(e: &'static Encoding, u: &[u8]) -> bool {
    [(SHIFT_JIS, 0x88..=0x98), (GBK, 0xb0..=0xd7), (BIG5, 0xa4..=0xc6), (EUC_KR, 0xb0..=0xc8), (EUC_JP, 0xb0..=0xcf)].iter().find(|x| x.0 == e)
        .is_none_or(|x| x.1.contains(&u[0]) && (e != GBK && e != EUC_KR || u.get(1).is_some_and(|b| *b > 0xa0)))
}

/// 開頭連著的半形片假名有幾個；拼不出來的是 0：濁點、拗音、小的母音要接在對的字後面，不會用小字或長音開頭。
fn kana(b: &[u8]) -> usize {
    let n = b.iter().take_while(|c| (0xa6..=0xdf).contains(*c)).count();
    let fits = |w: &[u8]| match w[1] {
        0xde => matches!(w[0], 0xb3 | 0xb6..=0xc4 | 0xca..=0xce),
        0xdf => matches!(w[0], 0xca..=0xce),
        0xac..=0xae => matches!(w[0], 0xb7 | 0xbc | 0xc1 | 0xc6 | 0xcb | 0xd0 | 0xd8 | 0xde | 0xdf | 0xcc | 0xc3),
        0xa7..=0xab => matches!(w[0], 0xb3 | 0xb8 | 0xbc | 0xc1..=0xc4 | 0xcc | 0xde),
        0xa6 => false,
        _ => true,
    };
    if n > 0 && !matches!(b[0], 0xa6..=0xb0 | 0xde | 0xdf) && b[..n].windows(2).all(fits) { n } else { 0 }
}

/// 一段文字用這種編碼解開的代價。`japan`：多半是 Shift_JIS 的檔案，緊接著英文的全形符號不當成罕用字。
fn cost(e: &'static Encoding, b: &[u8], japan: bool) -> i32 {
    // 前一個字是什麼：0 英文、標點與西歐字母，1 中日韓文，2 罕用字與半形片假名
    let (mut sum, mut at, mut last, mut was) = (0, 0, ' ', 0);
    // 這一串拼得出來的半形片假名有幾個；西歐文字不會在英文後面連著三個有重音的大寫字母與符號
    let mut word = 0;
    while at < b.len() {
        let n = match b[at] {
            ..0x80 => 1,
            _ if e == WINDOWS_1252 => 1,
            0xa1..=0xdf if e == SHIFT_JIS => 1,
            0xe0..=0xef if e == UTF_8 => 3,
            0xf0.. if e == UTF_8 => 4,
            _ => 2,
        };
        let u = b.get(at..at + n).unwrap_or_default();
        if japan && (e == SHIFT_JIS && !matches!(last, 'ｦ'..='ﾟ') || e == WINDOWS_1252 && last.is_ascii()) {
            word = kana(&b[at..]);
        }
        let near = |i: usize| b.get(i).is_some_and(u8::is_ascii_alphanumeric);
        let c = e.decode_without_bom_handling_and_without_replacement(u).and_then(|t| t.chars().next());
        at += if c.is_some() { n } else { 1 };
        let c = c.unwrap_or('\u{fffd}');
        let (known, han) = (COMMON.contains(c), matches!(c, '\u{4e00}'..='\u{9fff}'));
        let (price, kind) = match c {
            // 「LOVE　SONG」「＜TV size＞」「STAGEⅡ」「BGM①」「STAGE１」「S･O･S」
            _ if japan && e == SHIFT_JIS && (u[0] == 0x81 || u[0] == 0x87 || matches!(c, '０'..='ｚ' | 'ⅰ'..='ⅹ')) => (9, 0),
            '､' | '･' if japan && e == SHIFT_JIS && last.is_ascii_alphanumeric() && near(at) => (9, 0),
            '｢' if japan && e == SHIFT_JIS && near(at) => (9, 0),
            '｡' | '｣' if japan && e == SHIFT_JIS && last.is_ascii_alphanumeric() && b.get(at).is_none_or(u8::is_ascii) => (9, 0),
            '\0'..=' ' => (0, 0),
            '!'..='\x7f' => (6, 0),
            // 解不開、控制字元、使用者自訂的字
            '\u{80}'..='\u{9f}' | '\u{e000}'..='\u{f8ff}' | '\u{fffd}' => (40, 2),
            // 半形片假名在 EUC-JP 裡幾乎沒有人用；「雫」「鹿」的位元組當成 EUC-JP 剛好是它
            '｡'..='ﾟ' if e != SHIFT_JIS => (22, 2),
            '｡'..='ﾟ' => (if known { 5 } else { 7 } + if matches!(last, '｡'..='ﾟ') { 0 } else { 5 }, 2),
            '\u{ac00}'..='\u{d7a3}' if home(e, u) => (if known { 7 } else { 12 }, 1),
            'ぁ'..='ヿ' => (9, 1),
            // 全形的引號緊接著英文很平常。第二個位元組是字母的才扣分：「¡Ay」也是一個全形逗號，「It¡¯s」就不會是西歐文字
            _ if known && !han && u.get(1).is_some_and(|b| (0xa1..0xc0).contains(b)) => (9, 0),
            _ if known && (!han || home(e, u)) => (9, 1),
            _ if han && home(e, u) => (13, 1),
            // 西歐的歌名幾乎不會用到這三個；它們是 Shift_JIS 的「檸」「Ａ」「①」的第一個位元組
            'Ÿ' | '‚' | '‡' if e == WINDOWS_1252 => (22, 0),
            'À'..='ſ' => (10, 0),
            // 希臘字母、俄文字母、全形英數字：整個字都是才便宜，單獨冒出一個多半是解錯
            'Α'..='ё' | '０'..='ｚ' if matches!(last, 'Α'..='ё' | '０'..='ｚ') => (9, 2),
            _ if e == WINDOWS_1252 => (14, 0),
            _ => (22, 2),
        };
        let kind = if e == WINDOWS_1252 || e == UTF_8 { 0 } else { kind };
        sum += price;
        // 英文字母緊接著中日文、中間沒有空白的不多，多半其實是「Šárka」這種字；接著罕用字或半形片假名的更不可能
        if kind > 0 && last.is_ascii_alphabetic() || was > 0 && c.is_ascii_alphabetic() {
            sum += if kind.max(was) == 2 && word < if was > 0 { 4 } else { 3 } { 30 } else { 15 };
        }
        if e == WINDOWS_1252 && word > 2 && last.is_ascii_alphabetic() && !c.is_ascii() {
            sum += 15;
        }
        // 有重音的字，小寫後面不會緊接大寫；「薔薇」當成西歐文字就是「åKåN」這種樣子
        if e == WINDOWS_1252 && last.is_lowercase() && c.is_uppercase() && !(last.is_ascii() && c.is_ascii()) {
            sum += 15;
        }
        (last, was) = (c, kind);
    }
    sum
}

/// 不是英文的每一段。
fn words(b: &[u8]) -> Vec<&[u8]> {
    let (mut seen, mut words, mut left) = (HashSet::new(), Vec::new(), ENOUGH);
    // 空白與標點隔開的每一段；這幾種編碼的第二個位元組都不會在這個範圍
    for w in b.split(|c| *c < b'0') {
        // 每首都一樣的演出者只算一次，不然一個名字就決定了整份
        if !w.is_ascii() && left > 0 && seen.insert(w) {
            let w = &w[..w.len().min(left)];
            left -= w.len();
            words.push(w);
        }
    }
    words
}

/// 整個檔案當成 Shift_JIS 都讀得通，也沒有使用者自訂的字。
fn japan(b: &[u8]) -> bool {
    let (t, _, bad) = SHIFT_JIS.decode(b);
    !bad && !t.contains(|c| matches!(c, '\u{80}'..='\u{9f}' | '\u{e000}'..='\u{f8ff}'))
}

/// 每一種編碼的代價，由小到大；`plus` 是先讓它幾分。
fn rank(b: &[u8], japan: bool, plus: impl Fn(&'static Encoding) -> i32) -> Vec<(i32, &'static Encoding)> {
    let words = words(b);
    let mut all = [SHIFT_JIS, GBK, BIG5, EUC_KR, EUC_JP, WINDOWS_1252, UTF_8].map(|e| (words.iter().map(|w| cost(e, w, japan)).sum::<i32>() - plus(e), e)).to_vec();
    all.sort_by_key(|x| x.0);
    all
}

/// 不必猜的：有 BOM、沒有 BOM 的 UTF-16（開頭是英文）、UTF-8。
fn plain(b: &[u8]) -> Option<String> {
    let e = Encoding::for_bom(b).map(|x| x.0).or(match b {
        [a, z, c, d, ..] if (*a == 0) != (*z == 0) && (a == c && *a == 0 || z == d && *z == 0) => Some(if *a == 0 { UTF_16BE } else { UTF_16LE }),
        _ => None,
    });
    e.map_or_else(|| std::str::from_utf8(b).ok().map(str::to_string), |e| Some(e.decode(b).0.into_owned()))
}

/// 沒有標明編碼的檔案，每一種解出來的文字，最像的在前面。
pub fn read(b: &[u8]) -> Vec<String> {
    if let Some(t) = plain(b) {
        return vec![t];
    }
    let whole = |e: &'static Encoding| e.decode_without_bom_handling(b).0.into_owned();
    likely(b, [SHIFT_JIS, GBK, BIG5, EUC_KR]).into_iter().map(whole).collect()
}

/// 沒有 BOM、也不是 UTF-8 的檔案是哪一種編碼，最像的在前面。
///
/// 以前是照 `was` 的順序取第一個解得開的；現在的結果要明顯比較好才換掉那一個，Shift_JIS 的門檻最高。
pub fn likely(b: &[u8], was: [&'static Encoding; 4]) -> Vec<&'static Encoding> {
    let was = was.into_iter().find(|e| !e.decode_without_bom_handling(b).1).unwrap_or(SHIFT_JIS);
    rank(b, japan(b), |e| if e != was { 0 } else if e == SHIFT_JIS { 24 } else { 11 }).into_iter().map(|x| x.1).collect()
}

/// 歌詞檔。以前不是 UTF-8 就當作 Shift_JIS，所以一樣先讓它最多分。哪一種都不像時是 None：寧可沒有，也不要亂碼。
pub fn lyrics(b: &[u8]) -> Option<String> {
    plain(b).or_else(|| {
        let (sum, e) = rank(b, japan(b), |e| if e == SHIFT_JIS { 24 } else { 0 })[0];
        // 中日韓文都不像，當成西歐文字又幾乎每個字母都有重音：是別的文字，或根本不是文字。字很少時看不出來，照樣顯示
        let n = words(b).iter().map(|w| w.len() as i32).sum::<i32>();
        let odd = e == WINDOWS_1252 && n >= 20 && sum * 10 > n * 85;
        (!odd).then(|| e.decode_without_bom_handling(b).0.into_owned())
    })
}

/// 只有零星的半形片假名、沒有別的日文：「µ-Ziq」「±0」「© ®」當成 Shift_JIS 就是這樣。
fn stray(t: &str) -> bool {
    let b = SHIFT_JIS.encode(t).0;
    t.chars().all(|c| c.is_ascii() || matches!(c, '｡'..='ﾟ')) && (0..b.len()).all(|i| kana(&b[i..]) < 2)
}

/// 標成 Latin-1 的欄位（同一個標籤的放在一起）其實是哪一種編碼。
///
/// 標準說它就是 Latin-1，所以要明顯像別的才算；兩種差不多像、解出來又不一樣時不猜。`hint` 是別的地方看出來的。
pub fn fields(list: &[Vec<u8>], hint: Option<&'static Encoding>) -> &'static Encoding {
    let texts = |e| list.iter().map(|b| text(e, b)).collect::<Vec<_>>();
    let clean = |e: &&'static Encoding| !texts(*e).iter().any(|t| t.contains('\u{fffd}'));
    let guess = || {
        let all = ranked(list);
        let west = all.iter().find(|x| x.1 == WINDOWS_1252).map_or(0, |x| x.0);
        let mut rest = all.into_iter().filter(|x| x.1 != WINDOWS_1252);
        let (best, e) = rest.next().filter(|x| x.0 + 12 <= west)?;
        if e == SHIFT_JIS && texts(e).iter().all(|t| stray(t)) {
            return None;
        }
        rest.take_while(|x| x.0 < best + 8).map(|x| x.1).filter(clean).all(|x| texts(x) == texts(e)).then_some(e)
    };
    hint.or_else(guess).filter(clean).unwrap_or(WINDOWS_1252)
}

/// 當成西歐文字存起來的，會不會其實是別的編碼。讀了檔案、或和旁邊的歌比過才算數，所以比 `fields` 寬。
pub fn doubt<'a>(list: impl Iterator<Item = &'a str>) -> bool {
    // 0.8.0 以前直接當成 Latin-1，0x80 到 0x9f 變成控制字元；現在照 Windows 的對照表
    let byte = |c: char| u8::try_from(c as u32).ok().or_else(|| Some(WINDOWS_1252.encode(c.encode_utf8(&mut [0; 4]))).filter(|x| !x.2).map(|x| x.0[0]));
    let (mut control, mut all, mut odd) = (false, Vec::new(), None);
    for s in list {
        // 0.10 把零星的符號當成半形片假名
        odd = Some(odd != Some(false) && stray(s));
        control |= s.contains(|c| ('\u{80}'..'\u{a0}').contains(&c));
        all.extend(s.chars().map(byte).collect::<Option<Vec<u8>>>());
    }
    control || odd == Some(true) || !all.is_empty() && ranked(&all).first().is_some_and(|x| x.1 != WINDOWS_1252)
}

fn ranked(list: &[Vec<u8>]) -> Vec<(i32, &'static Encoding)> {
    rank(&list.join(&b'\n'), false, |e| if e == SHIFT_JIS || e == UTF_8 { 6 } else { 0 })
}

/// 當成西歐文字的 `list`，哪一種編碼解開其中一個，會是 `known` 認得的。
pub fn matching<'a>(list: impl Iterator<Item = &'a str>, known: impl Fn(&str) -> bool) -> Option<&'static Encoding> {
    let list: Vec<Vec<u8>> = list.map(|s| WINDOWS_1252.encode(s).0.into_owned()).collect();
    [SHIFT_JIS, GBK, BIG5, EUC_KR, EUC_JP, UTF_8].into_iter().find(|e| list.iter().any(|b| known(&text(e, b))))
}

/// 一個欄位的文字。欄位長度有限、切在字中間時，最後那半個字不要。
pub fn text(e: &'static Encoding, b: &[u8]) -> String {
    e.decode_without_bom_handling(b).0.trim_end_matches('\u{fffd}').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn enc(e: &'static Encoding, s: &str) -> Vec<u8> {
        let (b, _, bad) = e.encode(s);
        assert!(!bad, "{} 沒有「{s}」", e.name());
        b.into_owned()
    }

    fn sheet(names: &[&str]) -> String {
        names.iter().enumerate().map(|(i, n)| format!("  TRACK {i:02} AUDIO\r\n    TITLE \"{n}\"\r\n    INDEX 01 00:00:00\r\n")).collect()
    }

    const ENGLISH: [&str; 5] = ["Overture", "Midnight Train", "Blue Sky", "Take Five", "Hello"];

    /// 片假名換成半形。
    fn half(s: &str) -> String {
        use unicode_normalization::UnicodeNormalization;
        let all: Vec<(String, char)> = ('｡'..='ﾝ').map(|h| (h.nfkc().collect(), h)).collect();
        let one = |c: char| all.iter().find(|x| x.0.starts_with(c)).map_or(c, |x| x.1);
        s.chars().flat_map(|c| {
            let mut parts = c.nfd();
            let base = one(parts.next().unwrap_or(c));
            let mark = match parts.next() { Some('\u{3099}') if base != c => Some('ﾞ'), Some('\u{309a}') if base != c => Some('ﾟ'), _ => None };
            [Some(if ('｡'..='ﾟ').contains(&base) { base } else { c }), mark].into_iter().flatten()
        }).collect()
    }

    /// 日文是主力：以前讀得對的 Shift_JIS 一個都不能變，不管整張、只有一首、只有半形片假名。
    #[test]
    fn shift_jis_stays() {
        let discs: Vec<Value> = serde_json::from_str(include_str!("../tests/coverage/albums.json")).unwrap();
        let mut n = 0;
        let mut check = |t: String| {
            if t.is_ascii() || SHIFT_JIS.encode(&t).2 {
                return;
            }
            let b = enc(SHIFT_JIS, &t);
            // 「驟雨」兩個字剛好也是合法的 UTF-8，以前就讀成別的
            if std::str::from_utf8(&b).is_err() {
                assert_eq!(read(&b)[0], SHIFT_JIS.decode_without_bom_handling(&b).0, "{t}");
                n += 1;
            }
        };
        for d in &discs {
            let songs: Vec<&str> = d["tracks"].as_array().unwrap().iter().flat_map(|t| [&t["title"], &t["artist"]]).filter_map(Value::as_str).filter(|s| !SHIFT_JIS.encode(s).2).collect();
            check(sheet(&songs));
            check(half(&sheet(&songs)));
            for s in songs {
                for s in [s.to_string(), half(s)] {
                    check(sheet(&[&ENGLISH[..], &[&s]].concat()));
                    check(sheet(&[&s]));
                }
            }
        }
        // 整張只有同一類的字，其他都是英文：全形英數字、圈圈數字、少見的漢字、第一個位元組是 0x8E 的、俄文、希臘文
        for list in [&["ＬＯＶＥ　ＳＯＮＧ", "ＤＲＥＡＭ", "Ｇｅｔ　Ｗｉｌｄ", "１９９９", "２０００　ＭＩＬＥＳ"][..], &["①", "②", "③", "④", "⑤", "⑥", "⑦", "⑧", "⑨", "⑩", "⑪", "⑫", "⑬", "⑭", "⑮"],
                     &["薔薇", "躑躅", "彷徨", "慟哭", "蜉蝣", "蝙蝠"], &["鬱", "檻", "櫻", "檸檬", "櫛", "欅"], &["雫", "鹿", "耳", "蛇", "芝", "縞", "自室", "実質", "時事"],
                     &["КАТЮША", "КАЛИНКА", "ТРОЙКА", "ЖУРАВЛИ", "Синий платочек"], &["ΑΝΕΜΟΣ", "ΘΑΛΑΣΣΑ", "αβγδε"]] {
            (1..=list.len()).for_each(|n| check(sheet(&list[..n])));
        }
        // 緊接著英文的全形符號、羅馬數字、圈圈數字、全形數字、半形片假名與半形標點：一首、整張都是
        for list in [&["LOVE　SONG", "Brave Shine＜TV size＞", "only my railgun【instrumental】", "X－DAY", "YES／NO", "ROCK＆ROLL", "TOKYO→OSAKA", "Best≪Remix≫", "Song［Live］"][..], &["STAGEⅠ", "STAGEⅡ", "PARTⅢ", "BGM①", "BGM②", "№1", "TYPEⅱ"],
                     &["STAGE１", "STAGE２", "PART３", "BGM０１"], &["TOKYOﾅｲﾄ", "OPﾃｰﾏ", "BOSSﾊﾞﾄﾙ", "GAMEｵｰﾊﾞｰ", "PARTYﾀｲﾑ", "DANCEﾏﾆｱ", "LOVEﾏｼｰﾝ"], &["S･O･S", "A･RA･SHI", "LOVE｢TV｣", "Hello｡", "A､B"]] {
            for n in 1..=list.len() {
                check(sheet(&[&ENGLISH[..], &list[..n]].concat()));
                check(sheet(&[&ENGLISH[..], &list[n - 1..n]].concat()));
            }
            let text = list.join("\r\n");
            assert_eq!(lyrics(&enc(SHIFT_JIS, &text)).unwrap(), text);
            assert_eq!(likely(&enc(SHIFT_JIS, &text), [SHIFT_JIS, BIG5, GBK, WINDOWS_1252])[0], SHIFT_JIS, "{text}");
        }
        assert!(n > 3000, "{n}");
    }

    const NAMES: [(&str, &[&str]); 5] = [
        ("Big5", &["印地安老斑鳩", "反方向的鐘", "愛在西元前", "開不了口", "上海一九四三", "園遊會", "止戰之殤", "突然好想你", "生存以上生活以下", "戀人未滿", "旅行的意義", "十年一刻", "執迷不悔", "似水流年", "滄海一聲笑", "忘記他是她", "望你早歸", "流浪到淡水",
                   "聖鬥士星矢", "銀河鐵道九九九", "第二樂章 慢板", "恰似你的溫柔", "往事隨風", "廣島之戀", "張惠妹", "鄧麗君", "陳奕迅", "蕭敬騰"]),
        ("GBK", &["新长征路上的摇滚", "不是我不明白", "一无所有", "蓝莲花", "那些花儿", "火车开往冬天", "雾里看花", "千万次的问", "贝加尔湖畔", "风吹麦浪", "月亮之上", "同桌的你", "青藏高原", "平凡之路", "夜空中最亮的星", "数码宝贝", "欢乐颂", "二泉映月",
                  "十面埋伏", "张靓颖", "李宇春", "刘欢", "許巍", "恋愛サーキュレーション", "残酷な天使のテーゼ", "愛情轉移"]),
        ("EUC-KR", &["다시 만난 세계", "좋은 날", "거짓말", "서른 즈음에", "벚꽃 엔딩", "사랑이 지나가면", "난 알아요", "미소 속에 비친 그대", "거위의 꿈", "돌아와요 부산항에", "비처럼 음악처럼", "여수 밤바다"]),
        ("EUC-JP", &["残酷な天使のテーゼ", "やさしさに包まれたなら", "ルージュの伝言", "川の流れのように", "津軽海峡・冬景色", "となりのトトロ", "恋愛サーキュレーション", "いつも何度でも", "君の知らない物語", "夜に駆ける"]),
        ("windows-1252", &["Hoppípolla", "Der Hölle Rache", "Non, je ne regrette rien", "Tous les garçons et les filles", "Água de beber", "Corazón partío", "Kylä vuotti uutta kuuta", "Så længe jeg lever", "¿Dónde jugarán los niños?", "Don’t Stop Believin’", "Première Gymnopédie"]),
    ];

    /// 其他的編碼：整張的，與大多是英文、只有三四首的。
    #[test]
    fn whole_sheets() {
        for (name, list) in NAMES {
            let e = Encoding::for_label(name.as_bytes()).unwrap();
            for part in [list].into_iter().chain(list.windows(4)).chain(list.windows(3)) {
                let t = sheet(&[&ENGLISH[..], part].concat());
                assert_eq!(read(&enc(e, &t))[0], t, "{name}");
            }
        }
        let t = sheet(NAMES[0].1);
        for b in [t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>(), t.encode_utf16().flat_map(u16::to_be_bytes).collect(), ["\u{feff}".as_bytes(), t.as_bytes()].concat(), t.clone().into_bytes()] {
            assert_eq!(read(&b)[0], t);
        }
    }

    /// 壞了一個位元組，不會整份認成別的。
    #[test]
    fn a_broken_byte_does_not_matter() {
        for (name, list) in NAMES.iter().copied().chain([("Shift_JIS", NAMES[3].1), ("UTF-8", NAMES[0].1)]).filter(|x| x.0 != "EUC-JP") {
            let e = Encoding::for_label(name.as_bytes()).unwrap();
            let good = enc(e, &sheet(list));
            for i in 0..200 {
                let mut b = good.clone();
                let at = fastrand::Rng::with_seed(i).usize(..b.len());
                b[at] = 0xff;
                assert_eq!(read(&b)[0], e.decode_without_bom_handling(&b).0, "{name} {at}");
            }
        }
    }

    /// 標籤：同一個檔案的欄位一起看。
    #[test]
    fn tags() {
        for (name, list) in NAMES.iter().copied().chain([("Shift_JIS", NAMES[3].1), ("UTF-8", NAMES[0].1), ("UTF-8", NAMES[4].1)]) {
            let e = Encoding::for_label(name.as_bytes()).unwrap();
            for three in list.windows(3) {
                let b: Vec<Vec<u8>> = three.iter().map(|s| enc(e, s)).collect();
                let got: Vec<String> = b.iter().map(|x| text(fields(&b, None), x)).collect();
                assert_eq!(got, three, "{name}");
            }
        }
        // UTF-8 認得出來，一個字母就夠
        for s in ["Rhône", "Île", "Über", "It’s", "Å", "Janáček", "楓", "☆"] {
            assert_eq!(fields(&[enc(UTF_8, s), b"Best of".to_vec()], None), UTF_8, "{s}");
        }
        // 英文歌名裡只有全形的引號
        for (e, s) in [(GBK, "It’s My Life"), (GBK, "“Heroes”"), (GBK, "Rock ’n’ Roll"), (SHIFT_JIS, "It’s My Life"), (SHIFT_JIS, "LOVE☆LOVE"), (SHIFT_JIS, "Best～Best")] {
            let b = [enc(e, s), b"Greatest Hits".to_vec()];
            assert_eq!(text(fields(&b, None), &b[0]), s, "{}", e.name());
        }
        // 切在字中間的，最後半個字不要
        let b = [enc(BIG5, "流浪到淡水的歌聲"), enc(BIG5, "金門王與李炳輝")];
        let cut = [b[0][..15].to_vec(), b[1].clone()];
        assert_eq!((fields(&cut, None), text(BIG5, &cut[0])), (BIG5, "流浪到淡水的歌".to_string()));
    }

    /// 只有西歐文字、或太短分不出來的，照標準當作 Latin-1，不猜。
    #[test]
    fn unsure_tags_are_left_alone() {
        for s in ["Déjà Vu", "Für Elise", "Ágætis byrjun", "It’s My Life", "Åäö", "Été", "Créée", "Óð", "À", "Ý", "¡Ay, Carmela!", "Grüße", "Canções", "½", "°", "¥€$", "«»", "×÷×", "Ñandú", "naïveté", "Häät", "Šárka", "Žížala", "Öö", "Ça va", "¡Él!", "¡Índigo", "«¡Hola!»"] {
            assert_eq!(fields(&[enc(WINDOWS_1252, s)], None), WINDOWS_1252, "{s}");
            assert_eq!(fields(&[enc(WINDOWS_1252, s), b"Best of".to_vec(), enc(WINDOWS_1252, "Björk")], None), WINDOWS_1252, "{s}");
        }
        // 零星的符號不是半形片假名；0.10 存成那樣的要重讀
        for (s, was) in [("µ-Ziq", "ｵ-Ziq"), ("±0", "ｱ0"), ("£ ¥ § ¶", "｣ ･ ｧ ｶ"), ("© ® 1999", "ｩ ｮ 1999")] {
            assert_eq!(fields(&[enc(WINDOWS_1252, s), enc(WINDOWS_1252, "±0")], None), WINDOWS_1252, "{s}");
            assert!(doubt([was].into_iter()) && !doubt([was, "夜"].into_iter()), "{s}");
        }
        assert_eq!(fields(&[enc(SHIFT_JIS, "ﾄﾞﾗｺﾞﾝ")], None), SHIFT_JIS);
        // 開頭的「Šá」「Ça」剛好也是一個漢字、一個假名，一個標籤裡有好幾個時也一樣
        for list in [["Šárka", "Šátek", "Šálek"], ["Žíla", "Šéfka", "Šílenec"], ["Ça ira", "Ça plane pour moi", "Ça va"], ["Öö", "Live", "Öö (Remastered)"], ["360°", "180°", "8½"], ["Ü", "Ä", "Ö"], ["« L’Été »", "L’Île", "L’Âme"]] {
            assert_eq!(fields(&list.map(|s| enc(WINDOWS_1252, s)), None), WINDOWS_1252, "{list:?}");
        }
        // 已經在音樂庫裡的，也不必為了這些打開檔案
        for s in ["Déjà Vu", "Für Elise", "Ágætis byrjun", "Créée", "Grüße", "Canções", "Ñandú", "naïveté", "Häät", "Señorita", "Édith Piaf", "Mötley Crüe"] {
            assert!(!doubt([s].into_iter()), "{s}");
        }
        assert!(!doubt(["It’s My Life", "七里香"].into_iter()), "本來就讀對的");
        // 以前讀的，以及現在讀了還是拿不準的
        assert!(doubt(["¤C¨½\u{ad}»", "Jay"].into_iter()) && doubt(["It\u{92}s My Life"].into_iter()) && doubt(["˜·ÅcÅ\u{ad}"].into_iter()));
        // 一個字的歌名，繁中、簡中、韓文、日文都說得通
        assert_eq!(fields(&[enc(BIG5, "楓")], None), WINDOWS_1252);
    }

    /// 很長的內容只看前面，不會拖住掃描。
    #[test]
    fn endless_text() {
        let t = std::time::Instant::now();
        let b = enc(BIG5, &"很長的歌詞".repeat(200_000));
        assert_eq!((read(&b).len(), fields(&[b], None)), (7, BIG5));
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }
}
