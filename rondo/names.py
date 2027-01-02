"""把 tag 裡的人名字串拆成一個個人物。

處理的寫法包括：
  くろむ (CV. 東山奈央), 悪イルミ (CV. 村瀬歩)
  甘神三姉妹(CV.上坂すみれ,CV.本渡楓,CV.若山詩音)
  冬馬かずさ(Piano:松本あすか)
  Fred Ebb / John Kander
"""
import re
import unicodedata
from dataclasses import dataclass

JUNK = {"", "-", "va", "v.a", "v.a.", "variousartists", "various", "variousartist", "unknown", "unknownartist",
        "ヴァリアス・アーティスト", "オムニバス", "n/a", "none"}
_TRANS = str.maketrans("（）：，；／＆", "():,;/&")
# 沒有分隔、直接接名字的，「CV水瀬いのり」「Vo初音ミク」才是標示；「歌愛ユキ」「Voïvod」是名字
_CV = re.compile(r"^\s*(?:(?i:c\.?\s?v|歌|vo|vocal)(?:(?:\s*[.:])+\s*|\s+)|(?i:c\.?\s?v|vo|vocal)(?=[^\x00-\x7fÀ-ɏ\u0300-\u036fḀ-ỿ])|歌(?=[^\x00-\x7f])(?!\w))")
# 「Vocal Point」「C.V. Jørgensen」也是名字；「vocal nomico」「Vocal GUMI」不是
_NAMED = re.compile(r"(?:Vo(?:cal)?|C\. ?V\.) +[A-ZÀ-ÖØ-ÞĀ-ɏ][^A-Z]")
# 有 CV 標示的括號
_OPEN = r"\(\s*(?i:c\.?\s?v)[^A-Za-z0-9)]"
_CAST = re.compile(_OPEN)
# 「μ's [高坂穂乃果(CV.新田恵海)、…]」「チマメ隊(チノ(CV:水瀬いのり)、…)」「くろむ【CV:東山奈央】」外面那一層
_BOX = re.compile(r"[\[［【]([^\[\]［］【】]*)[\]］】]|\(((?:[^()]*\([^()]*\))+[^()]*)\)")
_FROM = re.compile(rf"({_OPEN}[^()]*\))\s*(?i:from)\s+")
_STARRING = re.compile(rf"\s+(?i:starring)\s+([^(),、;/]*{_OPEN})")
_LABEL = re.compile(r"^\s*[^:()]{1,14}:\s*(?=\S)")
_FEAT = re.compile(r"\s+(?:feat|ft|featuring)\b\.?\s*", re.I)
# 「A with B」。with 也是普通的字，要看前後才知道是不是兩個人，見 _withs
_WITH = re.compile(r"\s+(?:with\s+|w/\s*)", re.I)
_WITH_INNER = re.compile(r"(?:with\s+|w/\s*)", re.I)
# 後面接這些字的不是另一個人：「MAN WITH A MISSION」「Charlie Parker with Strings」
_NOT_WHO = re.compile(r"(?:(?:a|an|me|my|you|your|us|our|him|his|her|them|their|it|no|all|love)(?:[^\w'’-]|$)"
                      r"|(?:friends|strings|orchestra|chorus|choir|band|piano|guests)\s*(?:$|[,、;/&×()\x00\n]))", re.I)
_TAIL = re.compile(r"^(.*?\S)\s*\(([^()]*)\)\s*$")
_ROLE = re.compile(r"^\s*(?:作詞|作曲|編曲|作編曲|作詞・作曲|music|lyrics|words|arrange(?:ment)?)\s*:\s*", re.I)
# 兩邊都像日文姓名（漢字開頭、三到七字、沒有英數）時，& 和 ・ 才當成分隔
_JP = r"[\u4e00-\u9fff々][\u3040-\u30fa\u30fc-\u30ff\u4e00-\u9fff々 ]{2,6}"
_PAIR = re.compile(rf"^{_JP}(?:[&・]{_JP})+$")
# 名字本身就含有分隔符號的團體，不拆開。core/src/names.rs 有同一份
FIXED = ["22/7", "ハロー、ハッピーワールド!", "Hello, Happy World!", "MYTH & ROID", "+α/あるふぁきゅん。", "ラッツ & スター",
         "Wake Up, Girls!", "Run Girls, Run!", "Fear, and Loathing in Las Vegas", "Earth, Wind & Fire", "AC/DC",
         "MAN WITH A MISSION", "Sleeping with Sirens", "Down with Webster", "Swimming with Dolphins", "Dances with White Girls", "Dance with the Dead", "諭吉佳作/men"]
_LOOSE = {" ": r"\s*", "!": "[!！]?", "。": "。?", ",": r"\s*,\s*", "&": r"\s*&\s*", "、": r"\s*、\s*", "/": r"\s*/\s*"}
_KEEP = re.compile(r"(^|\W)(%s)($|\W)" % "|".join("".join(_LOOSE.get(c) or re.escape(c) for c in n) for n in FIXED), re.I)
# 公司名稱的字尾：「Bank of Innovation, Inc.」是一家公司，不是兩個人
_FIRM = re.compile(r"([^\x00-\x20,、;/&×(]),(\s*(?:inc|ltd|llc|l\.l\.c|corp|corporation|co|gmbh|k\.k|s\.a|plc|limited|incorporated)\.?)"
                   r"(\s*(?:$|[,、;/&×()\x00\n])|\s+(?:feat|ft|featuring)\W)", re.I)
_GUARD = str.maketrans(",、&/ ", "\ue000\ue001\ue002\ue003\ue004")
_PLAIN = str.maketrans("\ue000\ue001\ue002\ue003\ue004", ",、&/ ")


def _keep(s: str) -> str:
    """把不能拆的名字裡的分隔符號先換掉，拆完再換回來。"""
    for rule in (_KEEP, _FIRM):
        at = 0
        while m := rule.search(s, at):
            a, b = m.span(2) if rule is _KEEP else (m.end(1), m.start(2))
            s = s[:a] + s[a:b].translate(_GUARD) + s[b:]
            at = b
    return s


def _usual(s: str) -> str:
    """外面又包一層的、「from 團名」「團名 starring」換成平常的寫法。只動有 CV 標示的：「SawanoHiroyuki[nZk]」「TK from 凛として時雨」本身就是名字。"""
    def box(m):
        inner = m[1] or m[2] or ""
        if _CAST.search(inner):
            return f" , {inner} , "
        return f"({inner})" if "(" not in inner and _CAST.match(f"({inner})") else m[0]
    return _STARRING.sub(r" , \1", _FROM.sub(r"\1 , ", _BOX.sub(box, s)))


@dataclass(frozen=True)
class Credit:
    name: str
    character: str | None = None  # 這個人以哪個角色的身分演出


def key(name: str) -> str:
    """同一個人的不同寫法（空格、全半形、大小寫）得到同一個鍵。"""
    return re.sub(r"\s+", "", unicodedata.normalize("NFKC", name)).casefold()


def is_junk(name: str) -> bool:
    return key(name) in JUNK or not re.search(r"\w", name)


def _withs(s: str) -> str:
    """把分開兩個人的 with 換成逗號；括號裡的不動。前後有一邊沒有名字的不算，例如「With Confidence」。"""
    balanced, edge = s.count("(") == s.count(")"), ",、;/&×・\0\n"

    def swap(m):
        a, b = s[:m.start()], s[m.end():]
        keep = not a or not b or a[-1] in edge or b[0] in edge or _NOT_WHO.match(b) or balanced and a.count("(") > a.count(")")
        return m[0] if keep else " , "
    return _WITH.sub(swap, s)


def _split(s: str) -> list[str]:
    s = _withs(_FEAT.sub(" , ", s))
    balanced = s.count("(") == s.count(")")
    out, buf, depth = [], "", 0
    for i, c in enumerate(s):
        if balanced and c == "(":
            depth += 1
        elif balanced and c == ")":
            depth = max(0, depth - 1)
        cut = False
        if depth == 0:
            after_paren = buf.rstrip().endswith(")")
            if c in ",、;/\0\n":
                cut = True
            elif c in "&×":
                cut = after_paren or (s[i - 1:i] == " " and s[i + 1:i + 2] == " ")
            elif c == "・":
                cut = after_paren
        if cut:
            out.append(buf)
            buf = ""
        else:
            buf += c
    out.append(buf)
    out = [y for x in out for y in (re.split("[&・]", x) if _PAIR.match(x.strip()) else [x])]
    return [x.strip() for x in out if x.strip()]


def _drop(s: str, sure: bool = False) -> str:
    """去掉開頭的「CV.」「歌:」等標示。`sure` 是括號裡已經寫了標示的，不會是「Vocal Point」這種名字。"""
    return s if not sure and _NAMED.match(s) else _CV.sub("", s).strip()


def _members(inner: str, sure: bool = False) -> list[str]:
    parts = [_drop(p.strip(), sure) for p in re.split(r"[,、/・&;]", inner)]
    return [p for p in parts if p]


def parse(values, singer: bool = False) -> list[Credit]:
    """singer=True 時，括號裡的多個名字視為成員；作曲者的括號多半是所屬公司，直接略過。"""
    if isinstance(values, str):
        values = [values]
    out: list[Credit] = []
    for value in values:
        for item in _split(_ROLE.sub("", _usual(_keep(value.translate(_TRANS))))):
            item = _ROLE.sub("", item)
            m = _TAIL.match(item)
            if not m:
                out.append(Credit(_drop(item)))
                continue
            base, inner = m[1].strip(), m[2].strip()
            if _CV.match(inner):
                out += [Credit(v, _drop(base)) for v in _members(_withs(inner), True)]
            elif re.match(r"(?:feat|ft)\b", inner, re.I):
                out.append(Credit(base))
                out += [Credit(v) for v in _members(re.sub(r"^\w+\.?\s*", "", inner))]
            elif (w := _WITH_INNER.match(inner)) and inner[w.end():] and not _NOT_WHO.match(inner[w.end():]):
                out.append(Credit(base))
                out += [Credit(v) for v in _members(_withs(inner[w.end():]))]
            elif singer and _LABEL.match(inner):
                out += [Credit(v, base) for v in _members(_LABEL.sub("", inner), True)]
            else:
                out.append(Credit(base))
                if singer:
                    names = _members(inner)
                    if len(names) > 1:
                        out += [Credit(v) for v in names]
    seen, uniq = set(), []
    for c in out:
        c = Credit(c.name.translate(_PLAIN), c.character and c.character.translate(_PLAIN))
        k = (key(c.name), key(c.character) if c.character else None)
        if not is_junk(c.name) and k not in seen:
            seen.add(k)
            uniq.append(c)
    return uniq
