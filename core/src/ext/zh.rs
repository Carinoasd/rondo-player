//! 簡體中文轉成台灣的繁體字。
//!
//! 對照表是 OpenCC 1.4.2 的原檔（Apache-2.0，條文在 `app/licenses/opencc`）；只換字形，不換用語。
//! 和它的 `s2tw` 不同的有三處：一句切成最少段，不是由左到右各取最長的詞；人名照正確的寫法；
//! 改用台灣平常的字形（「台」「岩」「污」，不是「臺」「巖」「汙」）。
use flate2::read::GzDecoder;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::LazyLock;

type Table = HashMap<&'static str, &'static str>;

/// 對照表裡最長的詞有幾個字。
const LONGEST: usize = 12;
const CHARS: &str = include_str!("zh/STCharacters.txt");
/// 不在詞裡時多半是人名的字（「憂鬱」「標準」「特徵」這些詞仍照對照表），以及對照表沒有的詞。
const ALONE: [(&str, &str); 16] = [("郁", "郁"), ("准", "准"), ("征", "征"), ("岳", "岳"), ("朴", "朴"), ("凶", "凶"), ("熏", "熏"), ("淀", "淀"), ("冢", "塚"), ("范", "范"),
    ("范康", "範康"), ("范子", "範子"), ("佳范", "佳範"), ("倒斗", "倒斗"), ("自制", "自製"), ("干物", "乾物")];
/// 對照表裡用不上的詞：老地名、罕用的詞，以及常常只是碰巧湊成的（「龙一出生」「合并到」「歌手松本」「魔王后来」）。
const ODD: &str = "本里 回里 一出 家俱 回归 巨变 背负 彩女 马夫 并到 并产 并成 并为 并兼 相并 系为 球后 美后 干的 了如 作了 来了 所有制 面人 手松 松风 脏的 尽自 家私 活了 并合";
/// 切法一樣短時優先的常用詞。大多是對照表沒有、要知道它是一個詞才切得對的（「魔王后来」「文化」），與「一只」這種量詞。
const STRONG: &str = "制作 制造 制片 绘制 录制 巨头 发生 发现 发誓 发布 干净 系列 文化 解散 复苏 向往 杂志 入侵 入选 托付 恶心 僵尸 皇后 影后 皇帝 国王 魔王 电影 一个 一只 两只 这只 那只 只有 只能 \
    只知 有着 统一 之一 船只 面包 卷起 卷进 冲洗 签订 签下 签名 签发 签定 占卜 导演 重复 收获 台风 关系 固定 重新 吞并 合并 风范 头发 白发 黑发 金发 银发 红发 长发 \
    短发 重制 特制";
/// 對照表選的字形裡，台灣平常不這樣寫的。
const USUAL: [(&str, &str); 6] = [("臺", "台"), ("巖", "岩"), ("絃", "弦"), ("孃", "娘"), ("污", "污"), ("鮎", "鮎")];

fn rows(t: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
    t.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('\t'))
}

fn first(s: &str) -> char {
    s.chars().next().unwrap_or_default()
}

static TABLES: LazyLock<[Table; 2]> = LazyLock::new(|| {
    let mut words = String::new();
    GzDecoder::new(&include_bytes!("zh/STPhrases.txt.gz")[..]).read_to_string(&mut words).expect("內建的對照表");
    let table = |files: [&'static str; 2]| files.into_iter().flat_map(rows).map(|(k, v)| (k, v.split(' ').next().unwrap_or(k))).collect::<Table>();
    let (mut simple, mut variants) = (table([CHARS, words.leak()]), table([include_str!("zh/TWVariants.txt"), include_str!("zh/TWVariantsPhrases.txt")]));
    simple.extend(ALONE);
    simple.retain(|k, _| !ODD.split(' ').any(|w| w == *k));
    for w in STRONG.split(' ') {
        let plain: String = w.char_indices().map(|(i, c)| { let c = &w[i..i + c.len_utf8()]; *simple.get(c).unwrap_or(&c) }).collect();
        simple.entry(w).or_insert(plain.leak());
    }
    variants.extend(USUAL);
    [simple, variants]
});

static FIRM: LazyLock<HashSet<&str>> = LazyLock::new(|| STRONG.split(' ').collect());

/// 每個簡體字對到的繁體字。
static MANY: LazyLock<HashMap<char, &'static str>> = LazyLock::new(|| rows(CHARS).map(|(k, v)| (first(k), v)).collect());

/// 只當作簡體字用的（對到的繁體字裡沒有它自己），以及日文會不會這樣寫：「国」「学」會，「这」「优」不會。
static SIMPLE: LazyLock<HashMap<char, bool>> = LazyLock::new(|| {
    rows(CHARS).filter(|(k, v)| !v.split(' ').any(|x| x == *k)).map(|(k, _)| (first(k), !encoding_rs::SHIFT_JIS.encode(k).2)).collect()
});

/// 只有繁體才這樣寫的字。「像」「座」「覆」簡體也用，不算。
static FULL: LazyLock<HashSet<char>> = LazyLock::new(|| {
    let only = rows(CHARS).filter(|r| SIMPLE.contains_key(&first(r.0))).flat_map(|r| r.1.split(' ')).map(first).filter(|t| *t != '覆' && !MANY.contains_key(t));
    only.chain("裡為眾啟後於遊製鬥麼".chars()).collect()
});

/// 簡體、繁體、日文的新字體，同一個字的都對到同一個；比對名字用。
static BASE: LazyLock<HashMap<char, char>> = LazyLock::new(|| {
    let mut out: HashMap<char, char> = HashMap::new();
    for (k, v) in rows(CHARS).chain(rows(include_str!("zh/TWVariants.txt"))).chain(rows(include_str!("zh/JPShinjitaiCharacters.txt"))) {
        let same: Vec<char> = v.split(' ').chain([k]).map(first).collect();
        let to = same.iter().find_map(|c| out.get(c).copied()).unwrap_or(first(k));
        for c in same {
            out.entry(c).or_insert(to);
        }
    }
    out
});

/// 簡體、繁體、日文新字體收成同一個字。
pub(crate) fn base(c: char) -> char {
    BASE.get(&c).copied().unwrap_or(c)
}

/// 已經知道怎麼寫的名字：條目自己的、音樂庫裡的。一個簡體字對到好幾個字時（「里」「准」「范」）照名字選，其餘照平常的轉。
#[derive(Default)]
pub struct Names(HashMap<(char, char), Vec<Vec<char>>>);

impl Names {
    /// 只留 `text` 裡可能有的。
    pub fn new<'a>(text: &str, all: impl Iterator<Item = &'a str>) -> Self {
        let t: Vec<char> = text.chars().map(base).collect();
        let here: HashSet<(char, char)> = t.windows(2).map(|w| (w[0], w[1])).collect();
        let mut out: HashMap<(char, char), Vec<Vec<char>>> = HashMap::new();
        for name in all {
            let mut c = name.chars().filter(|c| !c.is_whitespace());
            let Some(at) = c.next().zip(c.next()).map(|(a, b)| (base(a), base(b))).filter(|p| here.contains(p)) else { continue };
            out.entry(at).or_default().push(name.chars().filter(|c| !c.is_whitespace()).collect());
        }
        Self(out)
    }

    /// 從這裡開始的最長的一個。`before` 是前一個字：「光明里」裡面的「明里」不是人。
    fn at(&self, text: &[char], before: Option<char>) -> Option<&[char]> {
        let list = self.0.get(&(base(*text.first()?), base(*text.get(1)?)))?;
        let fits = |n: &&Vec<char>| n.len() <= text.len() && n.iter().zip(text).all(|(a, b)| base(*a) == base(*b) || *a == '々');
        list.iter().filter(fits).max_by_key(|n| n.len()).filter(|n| n.len() > 2 || !before.is_some_and(|b| common(b, text[0]))).map(Vec::as_slice)
    }
}

/// 兩個字合起來是平常的詞，後面的「里」是「裡」。
fn common(a: char, b: char) -> bool {
    const WORDS: &str = "朋友光明文明透明说明现实真实";
    let mut w = WORDS.chars();
    std::iter::from_fn(|| w.next().zip(w.next())).any(|x| x == (a, b))
}

/// 名單裡沒有的名字，從前後的字看：「里」「斗」「冲」「谷」平常是「裡」「鬥」「衝」「穀」，在人名裡不是。
/// `lead` 是整段前面的那個字；沒有就是一句的開頭。
fn in_name(lead: Option<char>, all: &[char], i: usize) -> Option<char> {
    const PLACE: &str = "这那哪家心手夜城村学校中的园屋房院梦店车";
    let near = |d: isize| i.checked_add_signed(d).map_or(lead.filter(|_| i == 0), |i| all.get(i).copied());
    let has = |list: &str, c: Option<char>| c.is_some_and(|c| list.contains(c));
    let (before, after) = (near(-1), near(1));
    match all[i] {
        '里' if has("面头边侧层程外", after) => None,
        '里' if has("由优優友祐悠真麻茉绘惠恵衣依江朱杏树樹实実香梨亚安爱沙纱英若仲伊绫麿重明知绪緒夏来祈灯瑠奈彩卫野今之", before) && !near(-2).zip(before).is_some_and(|(a, b)| common(a, b)) => Some('里'),
        // 後面是名字的下半，或外國名字的下一個音（「里维」「里兰」）
        '里' if has("奈菜帆佳纱绪伽穗弥惠江香沙子克维斯塔昂亚兰安", after) && !has(PLACE, before) => Some('里'),
        '里' if before == Some('花') && has("优優由", near(-2)) => Some('里'),
        '里' if after == Some('美') && !has("丽好食味国少女景妙化术形的", near(2)) && !has(PLACE, before) => Some('里'),
        '里' if has("布切克达埃姆塔帕奇杰纳弗艾奥贝", before) && has("埃顿特卢辛卡吉奇希娜森德公·-", after) => Some('里'),
        // 一句的開頭、「·」與「和」的後面是名字；「裡番」「裡世界」不是
        '里' if before.is_none_or(|c| "·•‧与及".contains(c) || (c == '和' && !has("祥平温柔缓总共昭饱", near(-2)))) && after.is_some_and(|c| c.is_alphanumeric() && !"番界世声真的".contains(c)) => Some('里'),
        '斗' if has("真快海悠隼雄星健拓飒流蓝优雅晴翔黎宏吕", before) => Some('斗'),
        '冲' if has("田浦方野绳本", after) => Some('沖'),
        '后' if before == Some('天') && near(-2).is_some_and(|c| c.is_numeric() || "一二两三四五六七八九十百千几数当那某这每".contains(c)) => Some('後'),
        '历' if after.is_some_and(|c| c.is_ascii_digit()) && !has("经阅学资简来游病履", before) => Some('曆'),
        '只' if before.is_some_and(|c| c.is_ascii_digit() || c == '数') && !has("有能是会要限", after) => Some('隻'),
        '谷' if has("神大三水熊涩深中岸染小岛关", before) => Some('谷'),
        _ => None,
    }
}

/// `most` 是整段照表轉；不然只轉中文才用的簡體字，以及有這些字的詞。`fixed` 是已經認出來的字。
fn swap(text: &str, table: &Table, fixed: impl Fn(&[char], usize) -> Option<char>, most: bool) -> String {
    let (all, at): (Vec<char>, Vec<usize>) = text.char_indices().map(|(i, c)| (c, i)).chain([('\0', text.len())]).unzip();
    let end = all.len() - 1;
    // 人名先認，詞不能蓋過去：「神谷」「物语」之間不是「穀物」
    let fixed: Vec<Option<char>> = (0..end).map(|i| fixed(&all[..end], i)).collect();
    let word = |i: usize, j: usize| {
        let w = &text[at[i]..at[j]];
        let to = table.get(w).copied().filter(|_| fixed[i..j].iter().all(Option::is_none) && (most || chinese(w) > 0))?;
        (w != "明了" || i == 0 || !"阐声查点指申注标表失".contains(all[i - 1])).then_some(to)
    };
    // 切成最少段；一樣多時看常用詞多的、照單字平常轉法的（「北美发行」是「发行」，不是「美发」），再來是左邊的詞長的
    let odd = |i: usize, j: usize, to: &str| to.chars().zip(i..j).filter(|(c, k)| table.get(&text[at[*k]..at[k + 1]]).map_or(all[*k], |t| first(t)) != *c).count();
    let mut cuts = vec![((0, 0, 0), 0); end + 1];
    for i in (0..end).rev() {
        cuts[i] = (1..=LONGEST.min(end - i)).rev().filter_map(|n| {
            let ((parts, firm, off), j) = (cuts[i + n].0, i + n);
            let to = word(i, j);
            (n == 1 || to.is_some()).then(|| ((parts + 1, firm - i32::from(FIRM.contains(&text[at[i]..at[j]])), off + to.filter(|_| n > 1).map_or(0, |t| odd(i, j, t))), n))
        }).min_by_key(|c| c.0).unwrap_or_default();
    }
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    while i < end {
        let j = i + cuts[i].1;
        match fixed[i] { Some(c) => out.push(c), None => out.push_str(word(i, j).unwrap_or(&text[at[i]..at[j]])) }
        i = j;
    }
    out
}

fn plain(lead: Option<char>, text: &str) -> String {
    let [simple, variants] = &*TABLES;
    swap(&swap(text, simple, |all, i| in_name(lead, all, i), true), variants, |_, _| None, true)
}

/// 整段都是中文時用這個。
pub fn taiwan(text: &str, names: &Names) -> String {
    after(None, text, names)
}

fn after(lead: Option<char>, text: &str, names: &Names) -> String {
    let (all, at): (Vec<char>, Vec<usize>) = text.char_indices().map(|(i, c)| (c, i)).unzip();
    let (mut out, mut from, mut i) = (String::with_capacity(text.len()), 0, 0);
    let last = |to: usize| text[..to].chars().next_back().or(lead);
    while i < all.len() {
        let Some(name) = names.at(&all[i..], last(at[i])) else { i += 1; continue };
        out += &plain(last(from), &text[from..at[i]]);
        for (n, c) in name.iter().zip(&all[i..]) {
            // 名字用的字是這個簡體字的其中一個寫法就照它；新字體（「沢」）不是，照平常的轉
            if (n == c && !SIMPLE.contains_key(c)) || MANY.get(c).is_some_and(|v| v.contains(*n)) { out.push(*n) } else { out += &plain(Some(*c), &c.to_string()) }
        }
        i += name.len();
        from = at.get(i).copied().unwrap_or(text.len());
    }
    out + &plain(last(from), &text[from..])
}

fn kana(c: char) -> bool {
    ('\u{3041}'..='\u{30fa}').contains(&c)
}

/// 有幾個中文才用的簡體字。
fn chinese(text: &str) -> usize {
    text.chars().filter(|c| SIMPLE.get(c) == Some(&false)).count()
}

/// 日文的一行：平假名夠多。中文裡只有名字附上讀音的不算。
fn japanese(text: &str) -> bool {
    let count = |from: char, to: char| text.chars().filter(|c| (from..=to).contains(c)).count();
    let (k, h) = (count('\u{3041}', '\u{3096}'), count('\u{4e00}', '\u{9fff}'));
    k * 100 >= (k + h).max(1) * 15 && chinese(text) * 3 < k
}

/// 簡體字比繁體字多幾個。
fn weigh(text: &str) -> i64 {
    text.chars().map(|c| i64::from(SIMPLE.contains_key(&c)) - i64::from(FULL.contains(&c))).sum()
}

/// 沒有標點隔開的一段。夾著日文名稱時（「孤独のグルメ」），靠著假名的短短幾個字是名稱的一部分，不動。
fn piece(mut lead: Option<char>, text: &str, names: &Names, out: &mut String) {
    if !text.contains(kana) {
        return out.push_str(&after(lead, text, names));
    }
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let (part, tail) = rest.split_at(rest.find(|x| kana(x) != kana(c)).unwrap_or(rest.len()));
        // 有只有中文才用的字（「最后决定テルー」「アニスパ时」）就不是名稱
        if kana(c) || (part.chars().count() < 5 && chinese(part) == 0) { out.push_str(part) } else { out.push_str(&after(lead, part, names)) }
        (rest, lead) = (tail, part.chars().next_back());
    }
}

/// 給人看的介紹與它的語言。簡體中文轉成繁體；中文、日文各寫一遍的只留中文；
/// 其餘的日文、夾在中間的日文名稱、本來就是繁體的照原樣。`names` 是已經知道怎麼寫的名字。
pub fn show(text: &str, names: &Names) -> (String, &'static str) {
    /// 有這麼多字才算寫了一遍
    const ENOUGH: usize = 60;
    // 每一行是不是日文；空行跟著前一行
    let mut ja = false;
    let lines: Vec<(&str, bool)> = text.split_inclusive('\n').map(|l| {
        ja = if l.trim().is_empty() { ja } else { japanese(l) };
        (l, ja)
    }).collect();
    let size = |f: &dyn Fn(&(&str, bool)) -> bool| lines.iter().filter(|l| f(l)).map(|l| l.0.trim().chars().count()).sum::<usize>();
    // 沒有假名的一行也可能是日文的人名，要看得出是中文才算
    let told = size(&|l| !l.1 && (chinese(l.0) > 0 || l.0.contains(['這', '們', '個', '她', '你', '嗎']))) >= ENOUGH;
    let ja = !told && size(&|l| l.1) > size(&|l| !l.1);
    // 一句是簡體還是繁體看哪一種字多；看不出來的跟著那一行、整篇
    let whole: i64 = lines.iter().filter(|l| !l.1).map(|l| weigh(l.0)).sum();
    let mut out = String::with_capacity(text.len());
    for run in lines.chunk_by(|a, b| a.1 == b.1) {
        if told && run[0].1 && run.iter().map(|l| l.0.trim().chars().count()).sum::<usize>() >= ENOUGH {
            continue;
        }
        for (line, foreign) in run {
            // 有假名、沒有中文才用的字，也沒有「的」「是」這些字：漢字很多的日文
            let likely = || ja || (line.contains(kana) && !line.contains(['的', '了', '是', '在', '也']));
            if chinese(line) == 0 && (*foreign || likely()) {
                out.push_str(line);
                continue;
            }
            let row = weigh(line);
            // 前一段的最後一個字；引號、括號後面還是同一句（「《柯南》里的」），其餘的標點後面是一句的開頭
            let mut lead: Option<char> = None;
            for p in line.split_inclusive(|c: char| !c.is_alphanumeric() && c != '々') {
                // 日文很多的一行裡，看得出是中文的那幾句才轉
                let simple = if *foreign { chinese(p) > 0 } else { [weigh(p), row, whole].into_iter().find(|n| *n != 0).is_some_and(|n| n > 0) };
                // 本來就是繁體的，頂多漏了幾個簡體字
                if simple { piece(lead, p, names, &mut out) } else { out.push_str(&swap(p, &TABLES[0], |_, _| None, false)) }
                lead = p.chars().next_back().filter(|c| "》”）」』’〞〉】>)]\"'·•‧! ".contains(*c));
            }
        }
    }
    let han = text.contains(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    (out.trim().to_string(), if ja { "ja" } else if han { "zh-Hant" } else { "en" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taiwan(text: &str) -> String {
        super::taiwan(text, &Names::default())
    }

    fn show(text: &str) -> (String, &'static str) {
        super::show(text, &Names::default())
    }

    /// 一個簡體字對到好幾個繁體字的，要看詞。除了「台」，結果和 OpenCC 1.4.2 的 `s2tw` 相同。
    #[test]
    fn words_decide_the_character() {
        assert_eq!(taiwan("在这个世界里，头发、皇后、干净、面条、复习、关系、台湾、软件、为了、只有一只猫，于是她发现了里程碑。着迷，着火，看着"),
                   "在這個世界裡，頭髮、皇后、乾淨、麵條、複習、關係、台灣、軟件、為了、只有一隻貓，於是她發現了里程碑。著迷，著火，看著");
        assert_eq!(taiwan("神秘的发型师在后台干杯，心里松了一口气"), "神秘的髮型師在後台乾杯，心裡鬆了一口氣");
        // 本來就是繁體的不變
        for t in ["這個故事發生在離島的鄉里，皇后與太后", "她在鐘錶店裡，著急地看著，余先生"] {
            assert_eq!(show(t), (t.into(), "zh-Hant"));
        }
    }

    #[test]
    fn names_keep_their_characters() {
        assert_eq!(taiwan("女演员仲里依纱、茅原实里、田村由香里与水无灯里在学校里"), "女演員仲里依紗、茅原實里、田村由香里與水無燈里在學校裡");
        assert_eq!(taiwan("冲田总悟和《勇者斗恶龙》、《魔术快斗》"), "沖田總悟和《勇者鬥惡龍》、《魔術快斗》");
        // 人名先認，詞不能蓋過去：「神谷」「道場」之間不是「穀道」
        for (t, want) in [("麻枝准写了剧本", "麻枝准寫了劇本"), ("岩崎琢、岩田光央和岩手县", "岩崎琢、岩田光央和岩手縣"), ("郁子与野口郁人", "郁子與野口郁人"), ("鬼头明里和今井由里子", "鬼頭明里和今井由里子"),
                          ("神谷道场、神谷物语与大谷育江", "神谷道場、神谷物語與大谷育江"), ("朴璐美、滨田岳、高山征辉", "朴璐美、濱田岳、高山征輝"), ("上松范康、北濑佳范", "上松範康、北瀨佳範"), ("日高里菜、吉冈里帆、饭田里穗", "日高里菜、吉岡里帆、飯田里穗"), ("中村悠斗", "中村悠斗")] {
            assert_eq!(taiwan(t), want);
        }
        // 一般的詞照轉
        assert_eq!(taiwan("忧郁、标准、准备、特征、可怜、朴素、谷物、战斗、光明里、现实里、在城里见面、朋友里、笔记本里"), "憂鬱、標準、準備、特徵、可憐、樸素、穀物、戰鬥、光明裡、現實裡、在城裡見面、朋友裡、筆記本裡");
    }

    /// 詞碰巧疊在一起時切成最少段，不是左邊先取：「北美发行」不是「美发」，「并发行」不是「并发」。
    #[test]
    fn the_fewest_words_win() {
        for (t, want) in [("在北美发行并成为经典，合并到新公司", "在北美發行並成為經典，合併到新公司"), ("画集并发行单曲，并发售、并发症", "畫集並發行單曲，並發售、併發症"), ("战斗的双方为了解除诅咒", "戰鬥的雙方為了解除詛咒"),
                          ("魔王后来复仇，皇后，影后，当天后来，天后级歌手", "魔王後來復仇，皇后，影后，當天後來，天后級歌手"), ("这只猫只有一只眼，只能养42只，数只乌龟", "這隻貓只有一隻眼，只能養42隻，數隻烏龜"),
                          ("歌手松本、歌曲系列、历史干净、关系好", "歌手松本、歌曲系列、歷史乾淨、關係好"), ("宇宙历8世纪，履历3份", "宇宙曆8世紀，履歷3份"), ("把头发放下，出发，银发少女的短发。", "把頭髮放下，出發，銀髮少女的短髮。"),
                          ("他的风范，范海辛，上松范康", "他的風範，范海辛，上松範康"), ("巨头发生争执，联合制片，自制", "巨頭發生爭執，聯合製片，自製")] {
            assert_eq!(taiwan(t), want);
        }
    }

    /// 外國名字與沒有人知道的名字，從前後的字與它在一句裡的位置看。
    #[test]
    fn unknown_names_keep_their_characters() {
        for (t, want) in [("贝纳里特的科克里森林里", "貝納里特的科克里森林裡"), ("秋山优花里、岩崎弥太郎、岩井俊二和笠原郁", "秋山優花里、岩崎彌太郎、岩井俊二和笠原郁"), ("盖·里奇与里恩、加布里埃尔", "蓋·里奇與里恩、加布里埃爾"),
                          ("里花来到里世界里，里番，里面的样子", "里花來到裡世界裡，裡番，裡面的樣子"), ("祥和里渐渐忘了红魔之里", "祥和裡漸漸忘了紅魔之里"), ("真壁飒斗、檀黎斗", "真壁颯斗、檀黎斗")] {
            assert_eq!(show(t).0, want);
        }
        // 引號後面還是同一句
        assert_eq!(show("在《柯南》里登场，在“Live!”里共演，这个「里欧」是人").0, "在《柯南》裡登場，在“Live!”裡共演，這個「里歐」是人");
    }

    /// 一個簡體字對到好幾個字的名字，照條目與音樂庫裡的寫法；其餘的字照平常的轉。
    #[test]
    fn known_names_decide() {
        let taiwan = |t: &str, names: &[&str]| super::taiwan(t, &Names::new(t, names.iter().copied()));
        assert_eq!(taiwan("石黑升与小松里歌、大岛启之在屋子里见面", &["石黒 昇", "小松里歌", "大島啓之"]), "石黑昇與小松里歌、大島啓之在屋子裡見面");
        assert_eq!(taiwan("小松里歌", &[]), "小松裡歌", "不知道的照詞與前後的字猜");
        // 名字剛好是句子裡相鄰的兩個字
        assert_eq!(taiwan("在一片光明里，明里醒了", &["明里"]), "在一片光明裡，明里醒了");
    }

    /// 本來就是繁體的，夾著幾個日文字也不動；簡體的只轉簡體的那幾句。用的是台灣平常的寫法。
    #[test]
    fn traditional_text_is_left_alone() {
        for t in ["這部舞台劇由桜井監督，他發明了新的演出方式，在国立劇場上演。", "聲優內田真礼說明了舞台後台的群像，学園裡的故事。"] {
            assert_eq!(show(t), (t.into(), "zh-Hant"));
        }
        assert_eq!(taiwan("舞台、台湾、电台、后台、这里、群众、岩石、污染、心弦、姑娘"), "舞台、台灣、電台、後台、這裡、群眾、岩石、污染、心弦、姑娘");
        assert_eq!(taiwan("他阐明了理由，简单明了"), "他闡明了理由，簡單明瞭");
        assert_eq!(show("这座城市里没有朋友。她一直期待着，征集参加者。\n（天蝎座）").0, "這座城市裡沒有朋友。她一直期待著，徵集參加者。\n（天蠍座）");
        assert_eq!(show("這是她的第二部作品，舞台設在台灣。而动画的声优们还没有公布。").0, "這是她的第二部作品，舞台設在台灣。而動畫的聲優們還沒有公佈。");
        // 繁體裡漏掉的幾個簡體字照轉，旁邊的不動
        assert_eq!(show("星座是处女座，發明了對戰的計画，舞台上的她被汤婆婆拿走名字。").0, "星座是處女座，發明了對戰的計画，舞台上的她被湯婆婆拿走名字。");
        // 碰巧湊成的詞
        assert_eq!(taiwan("坂本龙一出生于东京，作家俱乐部，死亡回归"), "坂本龍一出生於東京，作家俱樂部，死亡回歸");
    }

    #[test]
    fn japanese_stays_japanese() {
        let two = |zh: &str| format!("{zh}\n春、桜が丘高校に入学した平沢唯は、軽音部に入る。");
        assert_eq!(show(&two("春天，四个女孩为了不让学校的轻音部关门，开始一起练习。")), (two("春天，四個女孩為了不讓學校的輕音部關門，開始一起練習。"), "zh-Hant"));
        // 中文、日文各寫一遍：不論誰先誰後，只留中文；短的日文名稱留著
        let (zh, long) = ("建造于这个世界某处的超巨大综合动物园，在那里，动物们接连变身成为拥有人类姿态的动物娘，她们开始与来访的人们热闹地游玩。但时间流逝，有一天出现了一个迷路的孩子。", "この世界のどこかにつくられた超巨大総合動物園「ジャパリパーク」。\n\nそこでは神秘の物質の力で、動物たちが次々とヒトの姿をした「アニマルガール」へと変身。訪れた人々と賑やかに楽しむようになりました。");
        let want = "建造於這個世界某處的超巨大綜合動物園，在那裡，動物們接連變身成為擁有人類姿態的動物娘，她們開始與來訪的人們熱鬧地遊玩。但時間流逝，有一天出現了一個迷路的孩子。";
        assert_eq!(show(&format!("{zh}\n\n{long}")), (want.into(), "zh-Hant"));
        assert_eq!(show(&format!("{long}\n\n{zh}\n代表作：\nけものフレンズ")), (format!("{want}\n代表作：\nけものフレンズ"), "zh-Hant"));
        // 日文介紹裡沒有假名的一行是人名，不是中文
        let staff = "国の学校で会った二人の物語。声優が決まる。\n監督：国府田学";
        assert_eq!(show(staff), (staff.into(), "ja"));
        assert_eq!(show("改编自《恋する天使》和孤独のグルメ，三浦あずさ和秋月律子三名偶像候补生中选择一名进行培养").0, "改編自《恋する天使》和孤独のグルメ，三浦あずさ和秋月律子三名偶像候補生中選擇一名進行培養");
        assert_eq!(show("雨宫天（あまみや そら）是日本的女性声优，北海道出身，加入プロダクション・エース演技研究所。").0, "雨宮天（あまみや そら）是日本的女性聲優，北海道出身，加入プロダクション・エース演技研究所。");
        let ja = "国の会議に出た声優が、学校の話をする。";
        assert_eq!(show(ja), (ja.into(), "ja"));
        // 中文介紹裡夾著一行漢字很多的日文，那一行不動；是中文的那一行照轉
        assert_eq!(show("待望の完全新作。映画化第三弾。\n这是全新的故事，讲述她们之后的生活。").0, "待望の完全新作。映画化第三弾。\n這是全新的故事，講述她們之後的生活。");
        assert_eq!(show("这首歌由她来唱。\n声音里的孤独感和テルー非常合拍，最后也由她来出演").0, "這首歌由她來唱。\n聲音裡的孤獨感和テルー非常合拍，最後也由她來出演");
        // 中文介紹裡假名很多的一行：看得出是中文的那幾句照轉，日文名稱不動
        assert_eq!(show("她是歌手。\n2009年在音泉上开始主持《佐藤利奈のあの空で逢えたらいいのに》，演唱《风のない海で抱きしめて》。").0, "她是歌手。\n2009年在音泉上開始主持《佐藤利奈のあの空で逢えたらいいのに》，演唱《風のない海で抱きしめて》。");
        assert_eq!(show("她是歌手。\n这是《国会図書学会のおはなしをたくさんきいてください》的主题歌。").0, "她是歌手。\n這是《国会図書学会のおはなしをたくさんきいてください》的主題歌。");
        assert_eq!(show("A story of a band.").1, "en");
        assert_eq!(show(""), (String::new(), "en"));
    }

    /// 惡意的長內容也不能卡住。
    #[test]
    fn long_text_is_quick() {
        let t = std::time::Instant::now();
        assert!(show(&"学校里的头发".repeat(3000)).0.starts_with("學校裡的頭髮"));
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }
}
