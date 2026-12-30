import pytest

from rondo.names import key, parse


def pairs(s, singer=True):
    return [(c.name, c.character) for c in parse(s, singer)]


@pytest.mark.parametrize("text,want", [
    ("イクス・エリザベッタ (CV. 本渡楓)", [("本渡楓", "イクス・エリザベッタ")]),
    ("くろむ (CV. 東山奈央), 悪イルミ (CV. 村瀬歩)", [("東山奈央", "くろむ"), ("村瀬歩", "悪イルミ")]),
    ("ガヴリール(CV富田美憂)、ヴィーネ(CV大西沙織)", [("富田美憂", "ガヴリール"), ("大西沙織", "ヴィーネ")]),
    ("天乃リリサ(CV 前田佳織里)・橘 美花莉(CV 鬼頭明里)", [("前田佳織里", "天乃リリサ"), ("鬼頭明里", "橘 美花莉")]),
    ("甘神三姉妹(CV.上坂すみれ,CV.本渡楓,CV.若山詩音)",
     [("上坂すみれ", "甘神三姉妹"), ("本渡楓", "甘神三姉妹"), ("若山詩音", "甘神三姉妹")]),
    ("朝武芳乃（CV：遥そら）", [("遥そら", "朝武芳乃")]),
    ("冬馬かずさ(Piano:松本あすか)", [("松本あすか", "冬馬かずさ")]),
    ("中野家の五つ子(花澤香菜・竹達彩奈・伊藤美来)",
     [("中野家の五つ子", None), ("花澤香菜", None), ("竹達彩奈", None), ("伊藤美来", None)]),
    ("内田真礼 feat. 上坂すみれ", [("内田真礼", None), ("上坂すみれ", None)]),
    ("Hanon & Kotoha", [("Hanon", None), ("Kotoha", None)]),
    ("岸田教団&THE明星ロケッツ", [("岸田教団&THE明星ロケッツ", None)]),
    ("手嶌 葵&平井 堅", [("手嶌 葵", None), ("平井 堅", None)]),
    ("青海佑樹・川井良太", [("青海佑樹", None), ("川井良太", None)]),
    ("エドガー・サリヴァン", [("エドガー・サリヴァン", None)]),
    ("(K)NoW_NAME", [("(K)NoW_NAME", None)]),
    ("SawanoHiroyuki[nZk]", [("SawanoHiroyuki[nZk]", None)]),
    ("22/7", [("22/7", None)]),
    ("ハロー、ハッピーワールド！", [("ハロー、ハッピーワールド！", None)]),
    ("MYTH & ROID", [("MYTH & ROID", None)]),
    ("+α/あるふぁきゅん。", [("+α/あるふぁきゅん。", None)]),
    ("ラッツ＆スター , 22/7", [("ラッツ&スター", None), ("22/7", None)]),
    ("藍井エイル feat. MYTH & ROID / 22/7", [("藍井エイル", None), ("MYTH & ROID", None), ("22/7", None)]),
    ("122/7", [("122", None), ("7", None)]),
    ("Bank of Innovation, Inc.", [("Bank of Innovation, Inc.", None)]),
    ("Foo Co., Ltd. / 光田康典", [("Foo Co., Ltd.", None), ("光田康典", None)]),
    ("光田康典、土屋俊輔", [("光田康典", None), ("土屋俊輔", None)]),
    ("Alice, Co Bar", [("Alice", None), ("Co Bar", None)]),
    ("Aimer WITH chelly w/ 藍井エイル", [("Aimer", None), ("chelly", None), ("藍井エイル", None)]),
    ("Aimer (with chelly & 22/7)", [("Aimer", None), ("chelly", None), ("22/7", None)]),
    ("milet with MAN WITH A MISSION", [("milet", None), ("MAN WITH A MISSION", None)]),
    ("Sleeping With Sirens", [("Sleeping With Sirens", None)]),
    ("Charlie Parker with Strings", [("Charlie Parker with Strings", None)]),
    ("Aimer, With Confidence", [("Aimer", None), ("With Confidence", None)]),
    ("稲葉曇 feat. 歌愛ユキ", [("稲葉曇", None), ("歌愛ユキ", None)]),
    ("VOCALOID (歌愛ユキ・初音ミク)", [("VOCALOID", None), ("歌愛ユキ", None), ("初音ミク", None)]),
    ("くろむ (歌：歌愛ユキ)", [("歌愛ユキ", "くろむ")]),
    ("Voïvod, Vo Vo Tau, C.V. Jørgensen", [("Voïvod", None), ("Vo Vo Tau", None), ("C.V. Jørgensen", None)]),
    ("Pentatonix (feat. Vocal Point)", [("Pentatonix", None), ("Vocal Point", None)]),
    ("Vo東山奈央, vocal nomico, Vocal GUMI, CV水瀬いのり, C.V.村瀬歩", [("東山奈央", None), ("nomico", None), ("GUMI", None), ("水瀬いのり", None), ("村瀬歩", None)]),
    ("くろむ (C.V.：東山奈央), しろむ (Vo. : 茶太)", [("東山奈央", "くろむ"), ("茶太", "しろむ")]),
    ("くろむ (C.V. Nao Touyama, C.V. Inori Minase)", [("Nao Touyama", "くろむ"), ("Inori Minase", "くろむ")]),
    ("μ's [高坂穂乃果(CV.新田恵海)、絢瀬絵里(CV.南條愛乃)]", [("μ's", None), ("新田恵海", "高坂穂乃果"), ("南條愛乃", "絢瀬絵里")]),
    ("チマメ隊（チノ（CV：水瀬いのり）、マヤ（CV：徳井青空））", [("チマメ隊", None), ("水瀬いのり", "チノ"), ("徳井青空", "マヤ")]),
    ("Afterglow[Vo.美竹蘭(CV:佐倉綾音)]", [("Afterglow", None), ("佐倉綾音", "美竹蘭")]),
    ("くろむ【CV：東山奈央】、しろむ［CV:茶太］", [("東山奈央", "くろむ"), ("茶太", "しろむ")]),
    ("高海千歌(CV.伊波杏樹)、桜内梨子(CV.逢田梨香子) from Aqours", [("伊波杏樹", "高海千歌"), ("逢田梨香子", "桜内梨子"), ("Aqours", None)]),
    ("Afterglow starring 美竹蘭(CV:佐倉綾音), シェリル・ノーム starring May'n", [("Afterglow", None), ("佐倉綾音", "美竹蘭"), ("シェリル・ノーム starring May'n", None)]),
    ("SawanoHiroyuki[nZk] & [Alexandros], TK from 凛として時雨、くろむ(CV:東山奈央)",
     [("SawanoHiroyuki[nZk]", None), ("[Alexandros]", None), ("TK from 凛として時雨", None), ("東山奈央", "くろむ")]),
    ("V.A.", []),
    (" ", []),
])
def test_singers(text, want):
    assert pairs(text) == want


@pytest.mark.parametrize("text,want", [
    ("Fred Ebb / John Kander", ["Fred Ebb", "John Kander"]),
    ("小高光太郎,UiNA", ["小高光太郎", "UiNA"]),
    ("本多友紀(Arte Refact)", ["本多友紀"]),
    ("作曲：本間昭光", ["本間昭光"]),
    ("C. V. Stanford", ["C. V. Stanford"]),
])
def test_composers(text, want):
    assert [c.name for c in parse(text)] == want


def test_key_merges_spacing_and_width():
    assert key("手嶌 葵") == key("手嶌葵")
    assert key("ＣｌａｒｉＳ") == key("ClariS")
