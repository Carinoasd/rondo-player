"""網頁檔之間的匯入都要對得上；少一個名字，整個畫面就打不開。"""
import re
from pathlib import Path

WEB = Path(__file__).parents[1] / "web"
FILES = {p.name: p.read_text("utf-8") for p in WEB.glob("*.js")}


def exports(s):
    out = set(re.findall(r"^export (?:async )?(?:function\*? |class )([\w$]+)", s, re.M))
    for line in re.findall(r"^export (?:const|let) (.+)", s, re.M):
        out.update(re.findall(r"(?:^|, )([\w$]+) =", line))
        out.update(re.findall(r"^([\w$]+)", line))
    for names in re.findall(r"^export \{([^}]*)\}", s, re.M):
        out.update(n.split(" as ")[-1].strip() for n in names.split(","))
    return out


def test_every_import_exists():
    wrong = []
    for name, s in FILES.items():
        for names, src in re.findall(r"^import \{([^}]*)\} from '\./([^']+)'", s, re.M):
            for n in filter(None, (n.split(" as ")[0].strip() for n in names.split(","))):
                if src not in FILES or n not in exports(FILES[src]):
                    wrong.append(f"{name} 從 {src} 匯入 {n}")
    assert not wrong


def test_the_page_asks_for_every_module_at_once():
    """首頁先列出全部的模組，瀏覽器才不用一層一層地找；多了少了都要改。"""
    for page in ("index.html", "remote.html"):
        text = (WEB / page).read_text("utf-8")
        todo, seen = re.findall(r'<script type="module" src="/([^"]+)"', text), set()
        while todo:
            name = todo.pop()
            if name not in seen:
                seen.add(name)
                todo += re.findall(r"from '\./([^']+)'", FILES[name])
        assert sorted(re.findall(r'<link rel="modulepreload" href="/([^"]+)">', text)) == sorted(seen), page


def test_a_phone_plays_the_same_filters_as_the_computer():
    """手機自己播時，要照畫面上選的條件，和電腦的 /api/ids 認得的一樣。"""
    here = Path(__file__).parent.parent
    server = re.search(r'for k in \[([^\]]+)\] \{\s*\n?\s*if let Some', (here / "core/src/server.rs").read_text("utf-8"))
    phone = re.search(r"for \(const k of \[([^\]]+)\]\) if \(b\[k\] != null\)", (here / "web/phone-engine.js").read_text("utf-8"))
    assert re.findall(r"[a-z]+", server[1]) == re.findall(r"[a-z]+", phone[1])
