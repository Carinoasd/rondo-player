//! 這首歌的其他版本：從 TV size 找到完整版、伴奏、翻唱、現場。只看音樂庫裡已有的標籤，不連網。
//!
//! 配錯比漏掉糟：歌名去掉版本說明後要一字不差，作曲者或線上的作品編號也一定要對得上；說不準的一律不列。
//! 電台的 `Index::same` 用途相反（寧可多避開幾首），所以另外寫。題目在 `core/tests/versions/`。
use crate::ext::{credit, local, store};
use crate::ext::judge::{self, tkey};
use crate::library::{self as lib, Result};
use crate::names;
use crate::search;
use crate::server::{self as srv, Ctx, Reply};
use axum::extract::{Path as Seg, State};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// 歌名後面寫的是哪一種版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mark {
    Short,
    Inst,
    Live,
    Remix,
    Remaster,
    /// 換了編曲、語言、年份，或「某某 ver.」
    Other,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Name {
    /// 去掉版本說明的歌名；看不懂的副標題留著，「恋 ～after～」不是「恋」
    key: String,
    /// 種類，以及說明文字（「Live at A」和「Live at B」是兩場）
    marks: BTreeSet<(Mark, String)>,
    /// 換了語言，作詞者可以不同
    lang: bool,
    /// 寫明是完整版或加長版
    full: bool,
    /// 註明出自哪部作品
    from: BTreeSet<String>,
    /// 只寫「Remix」，沒有寫是誰的
    vague: bool,
    /// 寫明是翻唱別人的
    cover: bool,
    /// 去掉後面所有說明的歌名；誰都有的歌名也留著
    core: String,
    /// 「第 3 章」「Teil 18」：有聲書與廣播劇的段落
    numbered: bool,
}

macro_rules! rule {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("內建的規則"));
    };
}

// 都是在 NFKC、小寫之後比
rule!(INST, r"\binst\b|instrumental|\boff[ -]?vocals?\b|karaoke|カラオケ(?:[ ・]?(?:ver|バージョン|ヴァージョン|トラック|版|size|サイズ).*)?$|インスト(?:[^ー]|$)|オフ[・ ]?ボーカル|vocal[ -]?less|ボーカルレス|back(?:ing)?[ -]?track|minus[ -]?one|\bwithout (?:[^ -~]|.*vocal)|伴奏版?$|^(?:純音樂|纯音乐|卡拉 ?ok)版?$");
rule!(SHORT, r"^(?:[^/]{1,12}/ ?)?(?:tv|short|(?:tv|short|movie|game|anime|ova|cm|pv|mv|radio)[ -]*(?:size|ver\.?|version|edit|cut|mix)(?: (?:long|short))?(?: ?ver\.?| ?version)?|(?:tv|ショート|テレビ|映画|劇場版|アニメ|ゲーム|ラジオ|cm)+[ -]?(?:サイズ|ver\.?|version|バージョン|ヴァージョン)(?: ?ver\.?)?)$");
rule!(FULL, r"^(?:full|long|original)(?:[ -]*(?:size|ver\.?|version|mix|chorus))?$|^フル(?:サイズ|コーラス|バージョン| ?ver\.?)?$|^(?:bonus[ -]?track|ボーナス[・ ]?トラック|explicit)$");
rule!(LIVE, r"^(?:'?\d[\d./ -]*)?live(?:[ -]*(?:ver\.?|version|mix|edit|take|音源)| ?- .+|(?: tour)? ?'?(?:\d{4}\b.*|\d[\d./ -]*)| ?[@「].*| (?:at|in|from) .*(?:[^ -~]|\d|hall|dome|arena|stadium|budokan|zepp|tokyo|osaka|nagoya|yokohama|kyoto|kobe|sapporo|fukuoka|japan|taipei|taiwan|hong kong|seoul|singapore|shanghai|beijing|london|wembley|paris|berlin|new york|los angeles|chicago|boston|san francisco|texas|amsterdam|sydney|montreux|glastonbury|bbc|studio).*)?$|^(?:live|現場|现场|演唱[會会])[ ]?版$|^(?:ライブ|ライヴ)(?: ?ver\.?|バージョン|ヴァージョン|音源)?$|\blive \d{4}$");
// 翻唱別人的；自己重唱的「self cover」不是
rule!(COVER, r"^(?:cover|カバー|カヴァー)(?: ?(?:ver\.?|version|live|バージョン|ヴァージョン))?$|^(?:covered|cover) by |^(?:を)?歌ってみた$|^翻唱版?$");
rule!(REMIX, r"remix|リミックス|混音版?$|\bmix(?: \d{4})?$");
rule!(VAGUE, r"^(?:the|official)?(?:remix|リミックス)(?:ver|version|バージョン)?$");
rule!(REMASTER, r"\bre-?master|リマスター");
rule!(LANG, r"^(?:english|japanese|chinese|korean|french|german|spanish|italian|mandarin|日本語|英語|中国語|韓国語|英詞)(?: ?(?:ver\.?|version|バージョン|lyrics?))?$|^(?:國語|国语|粵語|粤语|廣東話|广东话|台語|台语|閩南語|闽南语|英文|日文|中文|韓文|韩文|華語|华语)版$");
rule!(VER, r"(?:^|[^a-z])(?:ver\.?|version)(?: ?\d[\d.]*)?$|(?:バージョン|ヴァージョン)$|^(?:acoustic|piano|strings|orchestral?|unplugged|jazz|弾き語り|アコースティック|(?:self[ -]?)?cover|セルフ[・ ]?カバー|カバー|カヴァー)(?: ?arrange)?$|^(?:covered|cover) by |^ver\.|\bdemo\b|\bfirst take$|\bre-?arrange|^(?:re-?record(?:ing|ed)|new recording)$|^(?:鋼琴|钢琴|電影|电影|重新錄製|重新录制|不插電|不插电|木吉他|弦樂|弦乐|管弦樂|管弦乐)版$");
rule!(TIE, r"(?:主題歌|テーマ(?:ソング|曲)?|オープニング|エンディング|挿入歌|劇中歌|イメージソング|\b(?:op|ed)\d*\b)");
// 回應的歌、另一段故事：寫了 ver. 也是別的歌
rule!(ANOTHER, r"reprise|\b(?:boys?|girls?|man|woman|male|female|grande|petite|first|second|third|1st|2nd|3rd|part|pt)\b|[男女]|前[編篇]|後[編篇]|[序終]章|\banswer\b|アンサー|another|アナザー|reply|返歌|続|第");
rule!(FROM, r"「[^」]*」|『[^』]*』|アニメ|映画|ゲーム|ドラマ|劇場版");
rule!(WORK, r"[「『]([^「『」』]+)[」』]");
rule!(FEAT, r"^(?:feat|ft|featuring)\b");
// 歌名後面的一段：括號、波浪號、連字號，或直接接著的版本說明。頭尾成對的先看，「光～海～ (TV size)」才不會斷錯
rule!(WRAP, r"^(?<core>.*?)\s*(?:\((?<a>[^()]*)\)|~(?<b>[^~]+)~|-(?<c>[^-]+)-)\s*$");
rule!(TAIL, r"^(?<core>.*?)\s*(?:~(?<a>[^~]+)|(?:\s|^)-+(?<b>[^-]+)-*|\s(?<c>(?:tv|short|movie|game|full|live|acoustic)?[ -]?(?:ver\.?|version|edit)|(?:tv|short|movie|game|full)[ -]?(?:size|サイズ)(?: ver\.?)?|off[ -]?vocal(?: ver\.?)?|tvサイズ|instrumental|カラオケ|(?:feat|ft|featuring)\b.+))\s*$");
// 「TVアニメ「星」オープニングテーマ「風」」：真正的歌名在後面的引號裡
rule!(QUOTED, r"^[^「『」』]{0,16}(?:[「『](?<work>[^「『」』]+)[」』])?[^「『」』]{0,16}(?:主題歌|テーマ(?:ソング|曲)?|オープニング|エンディング|挿入歌|劇中歌|イメージソング|\b(?:op|ed)\d*)\s*[「『](?<name>[^「『」』]+)[」』](?<rest>.*)$");
// 誰都有的歌名，和沒有歌名的，都不能當線索
rule!(COMMON, r"^(?:the|main|title|opening|ending|op|ed|prologue|epilogue|intro|introduction|outro|interlude|overture|prelude|finale|theme|battle|boss|stage|staff|credits?|roll|game|over|clear|menu|bonus|hidden|medley|track|untitled|bgm|music|song|of|mc|se|m|no|jingle|eyecatch|talk|message|comment|オープニング|エンディング|プロローグ|エピローグ|テーマ|メイン|メドレー|タイトル|バトル|ボス|ステージ|スタッフ|ロール|ゲーム|オーバー|クリア|メニュー|ボーナス|トラック|アイキャッチ|ジングル|ソング|主題歌|序曲|終曲|前奏曲?|間奏曲?|予告|次回|次回予告|無題|日常|戦闘|minuet|menuet|waltz|nocturne|etude|sonata|march|aria|air|メヌエット|ワルツ|ノクターン|エチュード|ソナタ|マーチ|行進曲|アリア|挨拶|自己紹介|skit|secret|シークレット|おまけ|シーン|ナレーション|モーニングコール|movie|demo|デモ|jam|jamsession|improvisation|curtain|call|character|キャラクター|カーテンコール|encore|アンコール|fanfare|ファンファーレ|duet|solo|kyrie|gloria|credo|sanctus|benedictus|agnus|dei|requiem|ave|maria|キリエ|グローリア|サンクトゥス|レクイエム|アヴェ|マリア|合唱|斉唱|独唱|校歌|国歌|応援歌|賛美歌|讃美歌|聖歌|子守[唄歌]|集|の|曲|\d)*$|^(?:m|bgm|tr|no)\d+[a-z]*$|ドラマ|ラジオ|トーク|ボイス|メッセージ|コメント|朗読|第\d+[話幕章場回]");

// 整個歌名就是訪談
rule!(TOLD, r"^(?:entretien|interview|intervista|entrevista)|インタビュー|対談|訪談|访谈");
// 附註說是說話的：廣播劇、談話、訪談、旁白
rule!(SAID, r"(?:ドラマ|トーク.*|朗読.*)[^\p{L}\p{N}]*$|commentary|interview|インタビュー|dialogue|narration|ナレーション|spoken|^making$|making[ -]?(?:of|film|movie|clip|video)|メイキング");
rule!(NUMBERED, r"^(?:teil|kapitel|chapitre|chapter|cap[ií]tulo|capitolo|hoofdstuk|kapittel|rozdzia[łl]|part|parte|partie|side|episode|section|scene|act|track|vol|no|disc)?\d+[a-z]?$|^第?[\d一二三四五六七八九十百]+[話幕章場回部節集夜]$|^(?:epigraph|epigraph|prologue|epilogue|foreword|afterword|introduction|openingcredits|endcredits)$");
// 什麼人寫的歌都唱的：歌聲軟體、合唱團、交響樂團、卡拉 OK 的廠牌。以名字的鍵比
rule!(MANY, r"^(?:初音ミク|鏡音|巡音ルカ|meiko(?:v\d|$)|kaito(?:v\d|$)|megpoid|gumi(?:v\d|$)|がくっぽいど|神威がくぽ|ia$|結月ゆかり|可不|kafu$|v4?flower|重音テト|歌愛ユキ|miki$|洛天依|音街ウナ|紲星あかり|琴葉|東北(?:ずん子|きりたん|イタコ)|足立レイ|星界|裏命|狐子|羽累|小春六花|ずんだもん|闇音レンリ|猫村いろは|さとうささら|ciel$|hatsunemiku|kagamine|megurineluka|vocaloid|\[unknown\]|unknown|various|v\.?a\.?$)|choir|chorus|orchest|philharm|symphon|karaoke|カラオケ|合唱|オーケストラ|交響|フィル|歌っちゃ王|オルゴール");

rule!(STAGE, r"(?i)(?:^|[^a-z])live(?:[^a-z]|$)|unplugged|\b(?:concert|tour) \d{4}|\bat folsom|(?:^|[^ァ-ヿ])ライ[ブヴ](?:$|[^ァ-ヿ]|アルバム|ツアー|イン|コンサート|ベスト|コレクション|レコーディング|イベント)|実況録音|演唱[会會]|音樂會|音楽会|コンサート(?:ツアー)?(?:\s|\d|$)");
// 「ラブライブ！」是作品名；「LIVE A LIVE」是遊戲
rule!(OFFSTAGE, r"(?i)ラブライブ|love ?live|million ?live|the@ter|ライブ・?ア・?ライブ|live[ -]a[ -]live|winning live|long live|live[ -]action|live (?:and|forever|free|your|my|for)\b|\b(?:to|i|we|you|they) live\b");

// 曲名只有曲式與調性，和日文寫的古典作曲家
rule!(TONAL, r"(?:in|en)[a-h](?:flat|sharp|b|bémol|bemol|dièse)?(?:major|minor|majeur|mineur)|(?:^|[^a-z])[a-h](?:is|es|s)?(?:dur|moll)|[長短]調");
// 沒有作詞者時，只有速度、曲式的曲名和有作品號的也是
rule!(FORM, r"^(?:no?\d+|[ivx]{1,4}|\d+)?(?:allegr|adagi|andant|prest(?:o|issimo)|largh?|lent[oe]|vivac|moderato|grave|maestoso|sarabande|men?uett?|gigue|giga|courante|corrente|allemande|allemanda|gavott|bourr[eé]e|scherzo|rondo|fug(?:ue|a|e)|pr[eéä]lud|sinfonia|toccata|passacaglia|chaconne|ciaccona|recitativ|aria(?:$|\d)|アレグロ|アダージョ|アンダンテ|プレスト|ラルゴ|サラバンド|メヌエット|ジーグ|クーラント|アルマンド|ガヴォット|ブーレ|スケルツォ|ロンド|フーガ|前奏曲|プレリュード)|(?:bwv|hwv|rv|hob|woo|op)\d|第\d+楽章|第[一二三四五]樂章");
rule!(SURNAME, r"^(?:[a-z]\.?){0,4}(?:bach|mozart|beethoven|chopin|schubert|schumann|brahms|liszt|debussy|ravel|satie|tchaikovsky|rachmaninoff|rachmaninov|vivaldi|handel|händel|haydn|wagner|verdi|dvorak|dvořák|mahler|bruckner|fauré|faure|grieg|sibelius|prokofiev|shostakovich|stravinsky|paganini|mendelssohn|mussorgsky|pachelbel|puccini|rossini|bizet|elgar|holst|telemann|scarlatti|corelli|purcell|monteverdi|berlioz|saint-?saëns|saint-?saens|albinoni|couperin|rameau|gluck|clementi|bartók|bartok|respighi|smetana|janáček|janacek)$|^(?:[a-z]\.?){1,4}(?:バッハ|モーツァルト|ベートーヴェン|ショパン|シューベルト|シューマン|ブラームス|リスト|ヘンデル|ハイドン)$");
rule!(CLASSIC, r"^(?:バッハ|モーツァルト|モーツアルト|ベートーヴェン|ベートーベン|ショパン|シューベルト|シューマン|ブラームス|リスト|ドビュッシー|ラヴェル|ラベル|サティ|チャイコフスキー|ラフマニノフ|ヴィヴァルディ|ビバルディ|ヘンデル|ハイドン|ワーグナー|ヴェルディ|ドヴォルザーク|ドボルザーク|マーラー|ブルックナー|フォーレ|グリーグ|シベリウス|プロコフィエフ|ショスタコーヴィチ|ストラヴィンスキー|パガニーニ|メンデルスゾーン|ムソルグスキー|パッヘルベル|peterwarlock|hugowolf|rogerquilter|プッチーニ|ロッシーニ|ビゼー|エルガー|ホルスト)$|・(?:バッハ|モーツァルト|ベートーヴェン|ショパン|シューベルト|シューマン|ブラームス|ドビュッシー|ラヴェル|チャイコフスキー|ラフマニノフ|ヴィヴァルディ|ヘンデル|ハイドン)$|巴哈|貝多芬|蕭邦|莫札特|舒伯特");
// 作品編號相同，但只是其中一段
rule!(PIECE, r"\|(?:.*reprise|intro|outro|coda|introduction|interlude|prologue|epilogue|プロローグ|エピローグ|(?:part|pt)(?:\d+|[ivx]+|one|two|three)|.*[序終]章)(?:\||$)");

// 不是歌：廣播劇、廣播、語音
rule!(TALK, r"(?i)ドラマ[・\s]*(?:cd|ＣＤ|ディスク)|drama[\s-]*cd|ボイス|ラジオ[・\s]*(?:cd|ＣＤ)|dj[\s-]*cd|朗読|シチュエーション");

// 寫在人名欄位、但說不出是誰的，不能作證；東方的改編都掛原作者 ZUN，也看不出是哪一首。以 `people.key` 比
rule!(NOBODY, r"(?i)^(?:.*(?:不明|不詳|未詳|民謡|わらべ(?:うた|歌|唄)|唱歌|古謡|童謡|賛美歌|讃美歌|聖歌|典礼文|伝承|traditional.*|trad\.?|liturgy)|unknown.*|various.*|v\.?a\.?|なし|無し?|none|n/a|instrumental|inst\.?|インスト|オリジナル|original|bible|聖書|zun|上海アリス幻樂団)$");

fn read(title: &str) -> Name {
    let mut t: String = title.nfkc().collect::<String>().to_lowercase().chars().map(|c| match c {
        '〜' => '~',
        '–' | '—' | '−' | '‐' => '-',
        '[' | '【' | '<' | '〈' | '《' | '{' | '〔' => '(',
        ']' | '】' | '>' | '〉' | '》' | '}' | '〕' => ')',
        c => c,
    }).collect();
    let (mut out, mut subs) = (Name::default(), BTreeSet::new());
    if let Some(c) = QUOTED.captures(&t) {
        out.from.extend(c.name("work").map(|m| tkey(m.as_str())));
        t = format!("{}{}", &c["name"], &c["rest"]);
    }
    // 每拆一段都要重看整個歌名：壞掉的標籤可能有幾千個括號，那種不拆
    let mut left = if t.chars().count() > 300 { 0 } else { 8 };
    while let Some(c) = (left > 0).then(|| WRAP.captures(&t).or_else(|| TAIL.captures(&t))).flatten() {
        left -= 1;
        let core = c["core"].trim().to_string();
        let note = ["a", "b", "c"].iter().find_map(|k| c.name(k)).map_or("", |m| m.as_str()).trim().to_string();
        // 括號或引號還沒關上：後面的才是歌名，「組曲 (1997 - Remaster): 第三首」
        let open = core.matches('(').count() != core.matches(')').count() || core.matches('"').count() % 2 == 1;
        if tkey(&core).is_empty() || open {
            break;
        }
        let mark = |m| (m, tkey(&note));
        out.numbered |= SAID.is_match(&note);
        out.cover |= COVER.is_match(&note);
        if tkey(&note).is_empty() || FEAT.is_match(&note) {
            // 來賓在演出者裡看得到
        } else if ANOTHER.is_match(&note) {
            subs.insert(tkey(&note));
        } else if INST.is_match(&note) {
            // 「TV size instrumental」兩種都是
            if note.contains("tv") || note.contains("short") || note.contains("サイズ") || note.contains("size") {
                out.marks.insert((Mark::Short, String::new()));
            }
            out.marks.insert((Mark::Inst, if note.contains("without") { tkey(&note) } else { String::new() }));
        } else if SHORT.is_match(&note) {
            out.marks.insert((Mark::Short, String::new()));
        } else if FULL.is_match(&note) {
            out.full |= ["full", "long", "フル"].iter().any(|w| note.starts_with(w));
        } else if LIVE.is_match(&note) || COVER.is_match(&note) && note.ends_with("live") {
            out.marks.insert(mark(Mark::Live));
        } else if REMASTER.is_match(&note) {
            out.marks.insert(mark(Mark::Remaster));
        } else if REMIX.is_match(&note) {
            out.vague |= VAGUE.is_match(&tkey(&note));
            out.marks.insert(mark(Mark::Remix));
        } else if LANG.is_match(&note) {
            out.lang = true;
            out.marks.insert(mark(Mark::Other));
        } else if VER.is_match(&note) || COVER.is_match(&note) {
            out.marks.insert(mark(Mark::Other));
        } else if TIE.is_match(&note) && FROM.is_match(&note) || note.ends_with("より") && FROM.is_match(&note) {
            // 哪部作品的主題歌；沒有引號就整段拿去比
            let n = out.from.len();
            out.from.extend(WORK.captures_iter(&note).map(|c| tkey(&c[1])));
            if out.from.len() == n {
                out.from.insert(tkey(&note));
            }
        } else {
            subs.insert(tkey(&note));
        }
        t = core;
    }
    // 「ヒミツ」和「ヒミツ+」、「Dreamer」和「Dreamer'」是兩首；驚嘆號、刪節號與引號常常寫法不一
    let end: String = t.chars().rev().take_while(|c| !c.is_alphanumeric()).filter(|c| !" !.,~\"“”。、…・「」『』()".contains(*c)).collect();
    if !end.is_empty() {
        subs.insert(end);
    }
    out.key = tkey(&t);
    out.core = out.key.clone();
    out.numbered |= NUMBERED.is_match(&out.key) || TOLD.is_match(&out.key);
    // 「Instrumental」「オリジナル・カラオケ」：整個歌名就是版本說明，不知道是哪首歌
    let bare = t.trim_matches(|c: char| !c.is_alphanumeric());
    if COMMON.is_match(&out.key) || [&*INST, &*SHORT, &*FULL, &*LIVE, &*REMIX, &*REMASTER, &*LANG, &*VER].iter().any(|x| x.is_match(bare)) {
        out.key.clear();
    }
    if !out.key.is_empty() {
        subs.iter().for_each(|s| out.key += &format!("|{s}"));
    }
    out
}

/// 一個人的各種寫法（名字的鍵、線上的編號與別名）；有一個相同就是同一個人。
type Who = Vec<String>;

/// 一首歌知道的事。標籤有寫的照標籤，沒寫的用線上補的。
#[derive(Clone, Debug, Default)]
pub struct Song {
    id: i64,
    album: i64,
    dur: f64,
    name: Name,
    artist: Vec<Who>,
    composer: Vec<Who>,
    lyricist: Vec<Who>,
    /// 演奏的是哪些作品，線上資料的編號
    works: Vec<String>,
    /// 沒有寫演出者，或寫的是作曲的人
    own: bool,
    /// 作曲的是古典作曲家：常常替同一首詩譜好幾次曲
    classic: bool,
    /// 演出的是歌聲軟體、合唱團這類，什麼人寫的歌都唱，同名的可能是另一首
    many: bool,
    /// 收在現場專輯裡，歌名常常不寫
    stage: bool,
    /// 歌詞裡相鄰的兩個字；沒有查過的是空的
    words: HashSet<(char, char)>,
}

impl Song {
    fn has(&self, m: Mark) -> bool {
        self.name.marks.iter().any(|x| x.0 == m)
    }

    /// `at` 是曲目與專輯的編號，`who` 依序是演出、作曲、作詞；每個人給他的各種寫法（原文）。
    #[doc(hidden)]
    pub fn new(at: (i64, i64), title: &str, dur: f64, who: [Vec<Who>; 3], works: Vec<String>) -> Self {
        let ((id, album), [artist, composer, lyricist]) = (at, who);
        let classic = composer.iter().flatten().any(|n| { let k = names::key(n); judge::classic(n) || CLASSIC.is_match(&k) || SURNAME.is_match(&k) });
        let many = artist.is_empty() || artist.iter().flatten().any(|n| MANY.is_match(&names::key(n)));
        // 撇號、波浪號的寫法常常不同，只留文字的也拿來比
        let real = |l: Vec<Who>| -> Vec<Who> { l.into_iter().map(|w| w.iter().flat_map(|n| [names::key(n), search::fold(n)]).filter(|k| !k.is_empty()).collect::<Who>()).filter(|w| !w.is_empty()).filter(|w| !w.iter().any(|k| NOBODY.is_match(k))).collect() };
        let mut s = Song { id, album, dur, name: read(title), artist: real(artist), composer: real(composer), lyricist: real(lyricist), works, classic, many, ..Default::default() };
        s.own = s.artist.iter().all(|p| s.composer.iter().any(|q| one(p, q)));
        s
    }

    #[doc(hidden)]
    pub fn key(&self) -> &str {
        &self.name.key
    }

    /// 看得出是另一個版本。
    #[doc(hidden)]
    pub fn marked(&self) -> bool {
        !self.name.marks.is_empty() || self.stage
    }
}

fn one(a: &Who, b: &Who) -> bool {
    let id = |w: &Who| w.iter().find(|x| local::is_mbid(x)).cloned();
    match (id(a), id(b)) { (Some(x), Some(y)) => x == y, _ => a.iter().any(|x| b.contains(x)) }
}

/// 兩邊的一組人。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rel {
    /// 有一邊沒有寫
    Unknown,
    /// 整組相同
    Same,
    /// 有共同的人
    Some,
    /// 沒有共同的人
    None,
}

fn rel(a: &[Who], b: &[Who]) -> Rel {
    if a.is_empty() || b.is_empty() {
        return Rel::Unknown;
    }
    let (x, y) = (a.iter().filter(|p| b.iter().any(|q| one(p, q))).count(), b.iter().filter(|p| a.iter().any(|q| one(p, q))).count());
    if x == a.len() && y == b.len() { Rel::Same } else if x + y > 0 { Rel::Some } else { Rel::None }
}

fn voices(a: &Song, b: &Song) -> bool {
    rel(&a.artist, &b.artist) == Rel::Same
}

/// 歌名有多特別：假名、漢字比英文字母少見。
fn weight(key: &str) -> u32 {
    key.chars().map(|c| match c { 'a'..='z' => 3, '0'..='9' => 2, c if c.is_ascii() => 0, 'ぁ'..='ヿ' => 8, c if c < '\u{2e80}' => 3, _ => 12 }).sum()
}

/// 同一位歌手不會有兩首都叫這個名字的。
fn distinctive(name: &Name) -> bool {
    weight(&name.core) >= 56
}

/// 同一組作者替不同的人寫，也不會有兩首都叫這個名字的。看過的例外都是中文與外文的歌名，所以有假名就夠，太短的除外。
fn unique(name: &Name) -> bool {
    weight(&name.core) >= 24 && name.core.chars().any(|c| ('ぁ'..='ヿ').contains(&c))
}

/// 歌詞像不像：0 到 1；有一邊沒有歌詞時是 None。短版只有一部分，所以看短的那一邊有多少在長的裡面。
fn sung(a: &Song, b: &Song) -> Option<f64> {
    let (n, m) = (a.words.len(), b.words.len());
    (n.min(m) >= 40).then(|| a.words.intersection(&b.words).count() as f64 / n.min(m) as f64)
}

/// 有把握是同一首歌。`lone` 是沒有寫作曲者時，這個歌名在音樂庫裡看不出有第二首。
fn same(a: &Song, b: &Song, lone: bool) -> bool {
    let (x, y) = (&a.name, &b.name);
    let (comp, words) = (rel(&a.composer, &b.composer), rel(&a.lyricist, &b.lyricist));
    // 作品相同、歌名也相同時，作曲者不同是標籤打錯字或寫了別名
    let work = !a.works.is_empty() && a.works == b.works && !x.core.is_empty() && x.core == y.core;
    if comp == Rel::None && !work || a.name.numbered || b.name.numbered {
        return false;
    }
    let (one, marked) = (voices(a, b), a.marked() || b.marked());
    // 別張專輯的伴奏，長度和原曲差很多的，多半是另一首；對方是現場或別的版本時本來就不一樣長
    let far = a.dur > 0.0 && b.dur > 0.0 && (a.dur - b.dur).abs() > 10.0 && !a.has(Mark::Short) && !b.has(Mark::Short);
    let plain = |s: &Song| !s.marked() || s.name.marks.iter().all(|m| m.0 == Mark::Inst) && !s.stage;
    let apart = a.album != b.album && a.has(Mark::Inst) != b.has(Mark::Inst) && plain(a) && plain(b) && far;
    // 同一張專輯裡同名、標示也一樣的，是不同的樂章或段落
    if a.album == b.album && x.marks == y.marks {
        return false;
    }
    // 換語言唱的，線上資料當成另一首作品
    let told = one && comp == Rel::Same && !x.key.is_empty() && x.key == y.key && x.lang != y.lang;
    if !a.works.is_empty() && !b.works.is_empty() {
        return told || a.works == b.works && alike(x, y, comp);
    }
    if x.key.is_empty() || x.key != y.key || !x.from.is_empty() && !y.from.is_empty() && x.from.is_disjoint(&y.from) {
        return false;
    }
    if apart {
        return false;
    }
    // 同一首歌換語言唱，作詞者才會不同
    if words == Rel::None {
        return told;
    }
    if sung(a, b).is_some_and(|s| s < 0.2) && !x.lang && !y.lang {
        return false;
    }
    // 只寫「Remix」、沒寫是誰混的，常常是借原曲重寫的另一首
    if x.vague != y.vague {
        return false;
    }
    // 古典：曲名只有曲式與調性，同一首詩也譜過好幾次，只有作品的編號分得出來
    if a.classic || b.classic || TONAL.is_match(&x.key) || words == Rel::Unknown && FORM.is_match(&x.key) {
        return false;
    }
    // 沒有作詞者，兩邊又都是「某某 ver.」：配樂常常把不同的曲子這樣寫
    let named = |n: &Name| n.marks.iter().any(|m| matches!(m.0, Mark::Other | Mark::Remix));
    if words == Rel::Unknown && named(x) && named(y) {
        return false;
    }
    // 沒有作詞者的混音，常常取自同名的另一段音樂
    if words == Rel::Unknown && a.has(Mark::Remix) != b.has(Mark::Remix) && !(a.album == b.album && (comp == Rel::Same || lone && distinctive(x))) {
        return false;
    }
    // 同一張單曲的伴奏，長度也一樣：演出者常常一邊寫角色、一邊寫聲優，不必相同
    if a.album == b.album && lone && a.has(Mark::Inst) != b.has(Mark::Inst) && a.dur > 60.0 && (a.dur - b.dur).abs() <= 2.0 {
        return true;
    }
    // 別的專輯裡的「某某 ver.」，兩邊都沒有作詞者：配樂，掛團名的也是
    let other = |n: &Name| n.marks.iter().any(|m| m.0 == Mark::Other);
    if a.album != b.album && a.lyricist.is_empty() && b.lyricist.is_empty() && (other(x) || other(y)) {
        return false;
    }
    let inst = |s: &Song| s.has(Mark::Inst) && s.own;
    if one && !(a.many || b.many) {
        // 同一位歌手的兩首同名歌很少見，又有版本字的更少；沒有寫作曲者時要另有旁證
        let rest = |n: &Name| n.marks.iter().filter(|m| !matches!(m.0, Mark::Inst | Mark::Remaster)).cloned().collect::<Vec<_>>();
        let near = rest(x) == rest(y) && (a.has(Mark::Inst) != b.has(Mark::Inst) || a.has(Mark::Remaster) != b.has(Mark::Remaster)) && a.dur > 60.0 && (a.dur - b.dur).abs() <= 2.0;
        // 配樂：作曲家自己掛名、沒有作詞者。同一個系列的不同作品常常有同名的曲子
        let score = a.own && b.own && words == Rel::Unknown && a.album != b.album;
        // 只有專輯名稱說是現場的，作者要全部對得上
        let told = !x.marks.is_empty() || !y.marks.is_empty() || words == Rel::Same;
        // 「TV size」真的只有那麼長，歌名又夠特別
        let cut = |p: &Song, q: &Song| p.has(Mark::Short) && !q.has(Mark::Short) && p.dur > 30.0 && p.dur <= 130.0 && q.dur >= p.dur * 1.5;
        let short = cut(a, b) || cut(b, a);
        let tv = distinctive(x) && short;
        // 同一位歌手隔幾年又寫了一首同名的：看過的都是短的外文歌名。不同專輯的，要歌名夠特別，或日文歌名而作者都對得上
        let kana = ja(&x.core) && comp == Rel::Same && words == Rel::Same;
        if a.album != b.album && !distinctive(x) && !kana && !(short && comp == Rel::Same) {
            return false;
        }
        return marked && !score && (told && matches!(comp, Rel::Same | Rel::Some) || lone && x.marks != y.marks && (a.album == b.album || near || tv));
    }
    // 伴奏常常不寫演出者，或寫作曲者
    if !one && a.album == b.album && lone && (inst(a) != inst(b)) && (comp == Rel::Same || (a.dur - b.dur).abs() <= 3.0 && a.dur > 60.0) {
        return true;
    }
    if comp != Rel::Same {
        return false;
    }
    // 寫明是翻唱，唱的就是這位作曲者的這首歌；沒有作詞者也說得通
    if !one && x.cover != y.cover && words == Rel::Unknown && unique(x) {
        return true;
    }
    if words != Rel::Same {
        return false;
    }
    // 別人唱的：同一組作者也可能有兩首同名的（「LOVE SONG」），要歌名夠特別，或歌詞也相同
    one && marked || unique(x) || sung(a, b).is_some_and(|s| s >= 0.6)
}

/// 有漢字或假名。
fn ja(key: &str) -> bool {
    key.chars().any(|c| c.is_alphabetic() && c > '\u{2e7f}')
}

/// 作品相同時，歌名說不說得通：主要的歌名相同（副標題常常只有一邊寫），或一邊是日文、一邊是外文而作曲者也相同。
/// 其他的多半是把整部作品接在其中一首上，或改寫成另一首歌的同人改編。
fn alike(a: &Name, b: &Name, comp: Rel) -> bool {
    if a.key != b.key && (PIECE.is_match(&a.key) || PIECE.is_match(&b.key)) {
        return false;
    }
    !a.core.is_empty() && !b.core.is_empty() && (a.core == b.core || comp == Rel::Same && ja(&a.core) != ja(&b.core))
}

/// `a` 是剪短的。沒寫 TV size 時，和 `b` 比長度看得出來
fn brief(a: &Song, b: &Song) -> bool {
    // 「Game ver.」「Radio Edit」不一定比較短
    a.has(Mark::Short) && (a.dur <= 0.0 || b.dur <= 0.0 || a.dur < b.dur * 0.95 || a.dur <= 105.0) || a.dur > 0.0 && a.dur <= 105.0 && (b.has(Mark::Short) && a.dur < b.dur * 1.3 || b.dur >= a.dur * 1.5)
}

/// 同一份錄音收在別張專輯；結尾可能多幾秒空白
fn copy(a: &Song, b: &Song) -> bool {
    let marks = |s: &Song| s.name.marks.iter().filter(|m| m.0 != Mark::Short).cloned().collect::<Vec<_>>();
    // 同一份伴奏，一張寫了演出者、一張沒寫
    let blank = a.has(Mark::Inst) && (a.artist.is_empty() || b.artist.is_empty());
    marks(a) == marks(b) && (voices(a, b) || blank) && (a.dur - b.dur).abs() <= if a.stage == b.stage { 5.0 } else { 1.5 }
}

/// `b` 是 `a` 的哪一種版本；不是同一首、是同一份錄音的都是空的。畫面照這些代號寫字。
#[doc(hidden)]
pub fn kinds(a: &Song, b: &Song, lone: bool) -> Vec<&'static str> {
    if !same(a, b, lone) || copy(a, b) {
        return Vec::new();
    }
    let mut out = Vec::new();
    // 只有一部分人相同：多了來賓的不算換人，寫明「某某 ver.」的才算
    let who = match rel(&a.artist, &b.artist) { Rel::Same => false, Rel::Some => a.has(Mark::Other) || b.has(Mark::Other), Rel::None => true, Rel::Unknown => false };
    if who && !(a.has(Mark::Inst) && a.own) && !(b.has(Mark::Inst) && b.own) {
        out.push("cover");
    }
    for (m, k) in [(Mark::Inst, "inst"), (Mark::Live, "live"), (Mark::Remix, "remix"), (Mark::Remaster, "remaster")] {
        if b.has(m) || m == Mark::Live && b.stage && !b.has(Mark::Inst) {
            out.push(k);
        }
    }
    if brief(b, a) {
        out.push("short");
    }
    if out.is_empty() {
        out.push(if brief(a, b) || b.name.full { "full" } else if b.has(Mark::Other) || b.has(Mark::Short) { "other" } else if a.marked() { "plain" } else { "other" });
    }
    out
}

/// 讀進同名的歌，`me` 是正在找的那一首。
fn load(db: &Connection, me: i64, ids: Vec<(i64, Name)>) -> Result<Vec<Song>> {
    let err = |e: rusqlite::Error| e.to_string();
    let mut all: HashMap<i64, (Song, String)> = HashMap::new();
    let mut titles: HashMap<i64, Name> = ids.into_iter().collect();
    let list: Vec<i64> = titles.keys().copied().collect();
    let mut role: HashMap<(i64, &str), Vec<Who>> = HashMap::new();
    for part in list.chunks(900) {
        let args = || rusqlite::params_from_iter(part.iter());
        let mut q = db.prepare(&format!("SELECT t.id,t.album_id,COALESCE(t.dur,0),COALESCE(a.title,''),COALESCE(t.title,''),COALESCE(t.artist,'') FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id IN ({})", lib::marks(part.len()))).map_err(err)?;
        let mut rows = q.query(args()).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let (id, dur) = (r.get(0).map_err(err)?, r.get(2).map_err(err)?);
            let (album, title, artist): (String, String, String) = (r.get(3).map_err(err)?, r.get(4).map_err(err)?, r.get(5).map_err(err)?);
            let name = titles.remove(&id).filter(|_| !TALK.is_match(&album)).unwrap_or_default();
            all.insert(id, (Song { album: r.get(1).map_err(err)?, dur, name, stage: STAGE.is_match(&album) && !OFFSTAGE.is_match(&album), ..Default::default() }, local::song_key(&title, &artist, dur)));
        }
        // 確定是線上哪個人的，編號也拿來比
        let mut q = db.prepare(&format!("SELECT c.track_id,c.role,p.key,p.name,x.ref FROM credits c JOIN people p ON p.id=c.person_id LEFT JOIN x_item x ON x.kind='person' AND x.key=p.key AND x.state='ok'
            WHERE c.track_id IN ({}) AND c.role IN ('artist','composer','lyricist') ORDER BY c.track_id,c.pos", lib::marks(part.len()))).map_err(err)?;
        let mut rows = q.query(args()).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let kind = match r.get_ref(1).map_err(err)?.as_str().unwrap_or_default() { "artist" => "artist", "composer" => "composer", _ => "lyricist" };
            let (key, name, mbid): (String, String, Option<String>) = (r.get(2).map_err(err)?, r.get(3).map_err(err)?, r.get(4).map_err(err)?);
            let l = role.entry((r.get(0).map_err(err)?, kind)).or_default();
            if !l.iter().any(|w| w[0] == key) {
                l.push([key, name].into_iter().chain(mbid.filter(|x| !x.is_empty())).collect());
            }
        }
    }
    // 標籤沒有寫的用線上的；作品只有線上有
    let mut online: HashMap<i64, HashMap<i64, credit::Known>> = HashMap::new();
    let mut out: Vec<Song> = Vec::new();
    // 正在找的那首先做好：同名的很多時，標籤寫的作曲者已經不同的，不必再讀那張專輯的線上資料，才不會慢
    let many = all.len() > 40;
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|x| x.0 != me);
    for (id, (s, key)) in all {
        if let Some(mine) = out.first().filter(|_| many && role.contains_key(&(id, "composer"))) {
            let who = |r: &'static str| role.get(&(id, r)).cloned().unwrap_or_default();
            let bare = Song::new((id, s.album), "", s.dur, [who("artist"), who("composer"), who("lyricist")], Vec::new());
            if rel(&bare.composer, &mine.composer) == Rel::None {
                out.push(Song { name: s.name, stage: s.stage, ..bare });
                continue;
            }
        }
        if let Entry::Vacant(e) = online.entry(s.album) {
            e.insert(credit::known(db, s.album)?);
        }
        let more = online.get_mut(&s.album).and_then(|m| m.remove(&id)).unwrap_or_default();
        let mut who = |r: &'static str| role.remove(&(id, r)).or_else(|| more.by.get(r).cloned()).unwrap_or_default();
        let (artist, composer, lyricist) = (who("artist"), who("composer"), who("lyricist"));
        out.push(Song { name: s.name, stage: s.stage, words: words(db, &key)?, ..Song::new((id, s.album), "", s.dur, [artist, composer, lyricist], more.works) });
    }
    out.sort_by_key(|s| s.id);
    Ok(out)
}

/// 查過的歌詞裡相鄰的兩個字，去掉時間、標點與空白。
fn words(db: &Connection, key: &str) -> Result<HashSet<(char, char)>> {
    let Some(x) = store::get(db, "lyrics", key)?.filter(|x| x.state == "ok") else { return Ok(HashSet::new()) };
    let text = ["plain", "synced"].iter().filter_map(|k| x.data[*k].as_str()).find(|t| !t.trim().is_empty()).unwrap_or_default();
    static TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[\d:.]+\]").expect("內建的規則"));
    let all: Vec<char> = tkey(&TIME.replace_all(text, "")).chars().collect();
    Ok(all.windows(2).map(|w| (w[0], w[1])).collect())
}

/// 沒有寫作曲者時，看得出這個歌名只有一首：同一位歌手沒有別的作曲者寫的同名歌，同一張專輯也只有一首沒有版本字。
/// 每首可能的歌各兩個答案：只有一首；同一張專輯沒有兩首都沒寫版本字的。兩兩相比的只算一次。
fn lone(me: &Song, all: &[Song]) -> Vec<(bool, bool)> {
    let near: Vec<&Song> = all.iter().chain([me]).filter(|s| s.name.key == me.name.key && rel(&s.artist, &me.artist) != Rel::None).collect();
    let two = |x: &Song, y: &Song| rel(&x.composer, &y.composer) == Rel::None || !x.works.is_empty() && !y.works.is_empty() && x.works != y.works;
    // 同一個歌名太多首的，一定不是同一首
    let clash = near.len() > 60 || near.iter().enumerate().any(|(i, x)| near[i + 1..].iter().any(|y| two(x, y)));
    let mut bare: HashMap<i64, usize> = HashMap::new();
    near.iter().filter(|s| s.name.marks.is_empty()).for_each(|s| *bare.entry(s.album).or_default() += 1);
    let few = |s: &Song| bare.get(&s.album).is_none_or(|n| *n <= 1);
    all.iter().map(|s| { let few = few(me) && few(s); (few && !clash, few) }).collect()
}

/// 音樂庫裡這首歌的其他版本，以及各是哪一種。同一份錄音只列一次，同一張專輯的優先。
pub fn find(db: &Connection, id: i64) -> Result<Vec<(i64, Vec<&'static str>)>> {
    let err = |e: rusqlite::Error| e.to_string();
    let Some((title, album)) = db.query_row("SELECT COALESCE(title,''),album_id FROM tracks WHERE id=?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional().map_err(err)? else { return Ok(Vec::new()) };
    let me = read(&title);
    let mut near: HashMap<i64, Name> = HashMap::new();
    if !me.key.is_empty() {
        let parts: Vec<String> = me.key.split('|').map(str::to_string).collect();
        let mut q = db.prepare_cached("SELECT id,title,norm FROM tracks WHERE id<>?1 AND title IS NOT NULL").map_err(err)?;
        let mut rows = q.query([id]).map_err(err)?;
        let first = me.core.chars().next().unwrap_or_default();
        while let Some(r) = rows.next().map_err(err)? {
            // 先便宜地排除絕大多數的歌
            let text = r.get_ref(2).map_err(err)?.as_str().unwrap_or_default();
            if text.contains(first) && loosely(text, &parts) {
                let name = read(r.get_ref(1).map_err(err)?.as_str().unwrap_or_default());
                if name.key == me.key {
                    near.insert(r.get(0).map_err(err)?, name);
                }
            }
        }
    }
    // 每張專輯都有的歌名，看標籤說不出是哪一首
    if near.len() > MANY_NAMED {
        near.clear();
    }
    // 線上資料說是同一首作品的，歌名寫法不同也找得到
    if let Some(k) = credit::known(db, album)?.remove(&id).filter(|k| !k.works.is_empty()) {
        for (x, title) in credit::playing(db, &k.works)? {
            if x != id {
                near.entry(x).or_insert_with(|| read(&title));
            }
        }
    }
    if near.is_empty() {
        return Ok(Vec::new());
    }
    near.insert(id, me);
    let mut all = load(db, id, near.into_iter().collect())?;
    let Some(at) = all.iter().position(|s| s.id == id) else { return Ok(Vec::new()) };
    let me = all.remove(at);
    Ok(pick(&me, all))
}

/// 從可能的歌裡挑出真的是其他版本的，排好順序。
fn pick(me: &Song, mut all: Vec<Song>) -> Vec<(i64, Vec<&'static str>)> {
    all.sort_by_key(|s| (s.album != me.album, s.id));
    let mut out: Vec<(&Song, Vec<&'static str>)> = Vec::new();
    for (s, (lone, few)) in all.iter().zip(lone(me, &all)) {
        // 同一張專輯有兩首同名的，說不出這個版本是哪一首的，除非有作品的編號
        if !few && (me.works.is_empty() || s.works.is_empty()) {
            continue;
        }
        let k = kinds(me, s, lone);
        if !k.is_empty() && !out.iter().any(|(o, _)| copy(o, s)) {
            out.push((s, k));
        }
    }
    // 完整版最想找，其次照種類
    let rank = |k: &[&str]| ["full", "plain", "short", "inst", "live", "remix", "remaster", "other", "cover"].iter().position(|x| *x == k[0]);
    out.sort_by_key(|(_, k)| rank(k));
    out.into_iter().map(|(s, k)| (s.id, k)).collect()
}

/// 同名的超過這麼多首就不看標籤，只看作品的編號。
const MANY_NAMED: usize = 300;

/// 去掉標點後以歌名開頭（或歌名在引號、斜線後面），副標題也都在。
fn loosely(text: &str, parts: &[String]) -> bool {
    let bare: String = text.chars().filter(|c| c.is_alphanumeric()).collect();
    (bare.starts_with(&parts[0]) || text.contains(['「', '『', '/']) && bare.contains(&parts[0])) && parts[1..].iter().all(|p| bare.contains(&tkey(p)))
}

/// 給畫面：曲目的內容加上 `is`。
pub fn view(db: &Connection, id: i64) -> Result<Value> {
    let found = find(db, id)?;
    let mut rows = lib::tracks_by_id(db, &found.iter().map(|x| x.0).collect::<Vec<_>>())?;
    for r in &mut rows {
        if let Some((_, k)) = found.iter().find(|x| json!(x.0) == r["id"]) {
            r["is"] = json!(k);
        }
    }
    Ok(json!(rows))
}

/// 這首歌的其他版本，每首多一個 `is`：是哪一種。
pub async fn answer(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = srv::number(&id)?;
    srv::ok(app.query(move |db| view(db, id)).await.map_err(srv::internal)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_come_apart() {
        for (t, key, marks) in [("記憶～海～ (TV size)", "記憶|海", vec![Mark::Short]), ("記憶〜海〜 -Live ver.-", "記憶|海", vec![Mark::Live]), ("海へ (TV size) (off vocal)", "海へ", vec![Mark::Short, Mark::Inst]),
            ("Dear Moon (Live) -English ver.-", "dearmoon", vec![Mark::Live, Mark::Other]), ("Brand-new Day", "brandnewday", vec![]), ("A-B-C", "abc", vec![]), ("(Live)", "", vec![]), ("恋 ～after～", "恋|after", vec![]),
            ("Where We Live", "wherewelive", vec![]), ("off vocal ver.", "", vec![Mark::Other]), ("オリジナル・カラオケ", "", vec![]), ("M01A (別ver.)", "", vec![Mark::Other]), ("恋 ～Best mix 2007～", "恋", vec![Mark::Remix]), ("恋 (10 years after Ver.)", "恋", vec![Mark::Other]), ("恋 ～without you～", "恋|withoutyou", vec![]), ("Opening (TV size)", "", vec![Mark::Short]), ("海へ feat. KAI", "海へ", vec![]), ("海へ ～Long Live～", "海へ|longlive", vec![]), ("夏夜のマジック (Cover Live)", "夏夜のマジック", vec![Mark::Live]), ("オレンジ（歌ってみた）", "オレンジ", vec![Mark::Other])] {
            let n = read(t);
            assert_eq!((n.key.as_str(), n.marks.iter().map(|m| m.0).collect::<Vec<_>>()), (key, marks), "{t}");
        }
    }
}
