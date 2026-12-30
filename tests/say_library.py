"""「打一句話就放歌」測試用的假音樂庫：寫出 core/tests/fixtures/say/library.json。歌名、專輯與聆聽紀錄都是編的，不是真的資料。

一行一首：歌名|演出者（角色寫成 角色(CV:聲優)）|作曲|作詞|編曲|專輯|年|秒|作品:用途|記號。
用途 op、ed、in；記號 h 最愛、數字是聽過幾次、o 很久沒聽、n 最近加入。
"""
import json
from pathlib import Path

SONGS = """
夏の軌跡|Lia|麻枝准|麻枝准|高瀬一矢|AIR オリジナルサウンドトラック|2000|320|AIR:op|h 9
空の果て|Lia|麻枝准|麻枝准|戸越まごめ|AIR オリジナルサウンドトラック|2000|290|AIR:ed|0
潮騒の丘||麻枝准|||AIR オリジナルサウンドトラック|2000|150||0
潮騒の丘 off vocal||麻枝准|||AIR オリジナルサウンドトラック|2000|150||0
小さな足跡|eufonius|菊地創|riya|菊地創|メグメル試作集|2004|260|CLANNAD:op|h 4
だいすきな家|茶太|麻枝准|麻枝准|たくまる|CLANNAD オリジナルサウンドトラック|2004|215|CLANNAD:ed|3
渚の坂道||折戸伸治|||CLANNAD オリジナルサウンドトラック|2004|180||0
時の環|Lia|麻枝准|麻枝准|ANANT-GARDE EYES|時の環|2008|305|CLANNAD ～AFTER STORY～:op|0
灯火|Lia|麻枝准|麻枝准|高瀬一矢|時の環|2008|300|CLANNAD ～AFTER STORY～:ed|0
朝影|彩菜|OdiakeS|OdiakeS|I've|Last regrets sketch|1999|280|Kanon:op|1
雪の駅|メルセデスの夢|折戸伸治|KOTOKO|I've|Last regrets sketch|1999|270|Kanon:ed|0
Kanon in blue|Kanon|Kanon|Kanon|Kanon|Kanon First|2015|240||2
独りの駅|Kanon|佐橋俊彦|Kanon|佐橋俊彦|Kanon First|2015|250|四月は君の嘘:ed|0
鼓動の理由|Lia|麻枝准|麻枝准|光収容|鼓動の理由/花の誓い|2010|330|Angel Beats!:op|h 12
花の誓い|多田葵|麻枝准|麻枝准|ANANT-GARDE EYES|鼓動の理由/花の誓い|2010|345|Angel Beats!:ed|h 7
真夜中の歌|Girls Dead Monster|麻枝准|麻枝准|光収容|Keep The Beats Demo|2010|228|Angel Beats!:in|5
真夜中の歌 (off vocal)|Girls Dead Monster|麻枝准|麻枝准|光収容|Keep The Beats Demo|2010|228||0
校庭ライブ (Live)|Girls Dead Monster|麻枝准|麻枝准|光収容|Final Live Demo|2011|241||1
明日への橋|やなぎなぎ|麻枝准|麻枝准|MANYO|終わりの惑星の歌 試作|2012|320||0
明日への橋 (piano ver.)|やなぎなぎ|麻枝准|麻枝准|MANYO|終わりの惑星の歌 試作|2012|300||0
灰色の街|やなぎなぎ|北川勝利|やなぎなぎ|北川勝利|灰色の街|2013|255|凪のあすから:ed|2
水平線|やなぎなぎ|石川智晶|やなぎなぎ|石川智晶|水平線|2014|262||0
祈りの塔|石川智晶|石川智晶|石川智晶|西田マサラ|祈りの塔|2007|300|ぼくらの:op|o 6
迷い子|石川智晶|石川智晶|石川智晶|西田マサラ|祈りの塔|2007|310|ぼくらの:ed|0
Moonlit garden|FictionJunction YUUKA|梶浦由記|梶浦由記|梶浦由記|Destination Demo|2005|265|舞-HiME:in|0
北の海|FictionJunction YUUKA|梶浦由記|梶浦由記|梶浦由記|Destination Demo|2005|300|機動戦士ガンダムSEED DESTINY:in|1
Lacrimosa di luna|Kalafina|梶浦由記|梶浦由記|梶浦由記|Seventh Night|2009|260|黒執事:ed|4
銀色の歯車|Kalafina|梶浦由記|梶浦由記|梶浦由記|銀色の歯車|2011|330|魔法少女まどか☆マギカ:ed|h 8
光の輪|Kalafina|梶浦由記|梶浦由記|梶浦由記|光の輪|2012|290|Fate/Zero:ed|0
王の影||梶浦由記|||Fate/Zero Original Soundtrack|2012|190||0
剣の誓い|LiSA|渡辺翔|LiSA|とく|剣の誓い|2011|250|Fate/Zero:op|h 15
見えない翼|LiSA|草野華余子|LiSA|江口亮|見えない翼|2019|237|鬼滅の刃:op|h 20
竈の火|中川奈美|椎名豪|椎名豪|椎名豪|鬼滅の刃 主題歌集|2019|300|鬼滅の刃:in|0
赤い糸の果て|LiSA|梶浦由記|LiSA、梶浦由記|梶浦由記|赤い糸の果て|2020|275|鬼滅の刃:ed|n 0
夜明けの列車|LiSA|梶浦由記|梶浦由記、LiSA|梶浦由記|赤い糸の果て|2020|290||0
はじまりの剣|川井憲次|川井憲次|||Fate/stay night Original Soundtrack|2006|120||0
輝く夜明け|タイナカサチ|タイナカサチ|芳賀敬太|中村岳|輝く夜明け|2006|275|Fate/stay night:op|0
君待ち坂|Jyukai|鈴木マナツ|鈴木マナツ|鈴木マナツ|君待ち坂|2006|330|Fate/stay night:ed|0
冒険でしょう|平野綾|冨田暁子|畑亜貴|冨田暁子|冒険でしょう|2006|255|涼宮ハルヒの憂鬱:op|h 11
ハレの日ユカイ|涼宮ハルヒ(CV:平野綾)、朝比奈みくる(CV:後藤邑子)、長門有希(CV:茅原実里)|田代智一|畑亜貴|安藤高弘|ハレの日ユカイ|2006|217|涼宮ハルヒの憂鬱:ed|h 10
学園祭の歌|涼宮ハルヒ(CV:平野綾)|神前暁|畑亜貴|神前暁|学園祭の歌|2006|224|涼宮ハルヒの憂鬱:in|0
雪の無言|長門有希(CV:茅原実里)|伊藤真澄|畑亜貴|伊藤真澄|涼宮ハルヒの詰合せ 試作|2006|280||0
優しい忘れもの|茅原実里|畑亜貴|畑亜貴|伊藤真澄|優しい忘れもの|2010|310|涼宮ハルヒの消失:ed|0
純白の場所|茅原実里|菊田大介|畑亜貴|菊田大介|純白の場所|2007|270||3
もってけ制服|泉こなた(CV:平野綾)、柊かがみ(CV:加藤英美里)、柊つかさ(CV:福原香織)、高良みゆき(CV:遠藤綾)|神前暁|畑亜貴|神前暁|もってけ制服|2007|257|らき☆すた:op|6
三十路岬の宴|小神あきら(CV:今野宏美)|神前暁|畑亜貴|神前暁|らき☆すた エンディングテーマ集|2007|200|らき☆すた:ed|0
恋の循環|千石撫子(CV:花澤香菜)|神前暁|meg rock|神前暁|化物語 主題歌集|2010|253|化物語:op|h 18
星の物語|supercell|ryo|ryo|ryo|星の物語|2009|340|化物語:ed|h 14
蝸牛の道|八九寺真宵(CV:加藤英美里)|神前暁|meg rock|神前暁|化物語 主題歌集|2010|245|化物語:op|1
カノンの庭|花澤香菜|北川勝利|岩里祐穂|北川勝利|claire 試作|2013|250||0
こきゅう|花澤香菜|mito|花澤香菜|mito|claire 試作|2013|290||2
告げられない歌|supercell|ryo|ryo|ryo|Today Is A Good Day|2011|300|ギルティクラウン:ed|0
わたしのすべて|EGOIST|ryo|ryo|ryo|Extra terrestrial Demo|2011|330|ギルティクラウン:in|h 5
名のない怪獣|EGOIST|ryo|ryo|ryo|名のない怪獣|2012|258|PSYCHO-PASS サイコパス:ed|4
わたしの恋はホチキス試作|放課後ティータイム|川口進|稲葉エミ|川口進|けいおん! 挿入歌集|2009|250|けいおん!:in|h 9
ふわふわの時|放課後ティータイム|前澤寛之|山田尚子|小森茂生|けいおん! 挿入歌集|2009|230|けいおん!:in|7
頬に怠け虫|平沢唯(CV:豊崎愛生)、秋山澪(CV:日笠陽子)、田井中律(CV:佐藤聡美)、琴吹紬(CV:寿美菜子)|小森茂生|大森祥子|小森茂生|頬に怠け虫|2009|255|けいおん!:op|h 13
怠けないで|桜高軽音部|前澤寛之|大森祥子|前澤寛之|怠けないで|2009|240|けいおん!:ed|3
残酷な天使の問い|高橋洋子|佐藤英敏|及川眠子|大森俊之|残酷な天使の問い|1995|245|新世紀エヴァンゲリオン:op|h 22
月への飛行|高橋洋子|Bart Howard|Bart Howard|大森俊之|残酷な天使の問い|1995|180|新世紀エヴァンゲリオン:ed|0
夜行バス|高橋陽子|高橋陽子|高橋陽子|高橋陽子|夜行バス|2003|280||0
青い水|森川美穂|井上ヨシマサ|来生えつこ|ジョー・リノイエ|青い水|1990|240|ふしぎの海のナディア:op|o 2
はい!先生|森川美穂|井上ヨシマサ|来生えつこ|ジョー・リノイエ|青い水|1990|230|ふしぎの海のナディア:ed|0
白金の翼|坂本真綾|菅野よう子|岩里祐穂|菅野よう子|白金の翼|1999|255|カードキャプターさくら:op|h 8
指輪の約束|坂本真綾|菅野よう子|岩里祐穂|菅野よう子|指輪の約束|2000|250|カードキャプターさくら:in|0
ひとりの夜|さくら|さくら|さくら|亀田誠治|ひとりの夜|2008|280||0
Catch the day|グミ|広瀬香美|広瀬香美|本間昭光|Catch the day|1998|270|カードキャプターさくら:op|1
菅野の庭|坂本真綾|菅野よう子|坂本真綾|菅野よう子|奇跡の海 試作|1996|300|天空のエスカフローネ:op|0
Tank demo|シートベルツ|菅野よう子||菅野よう子|COWBOY BEBOP オリジナルサウンドトラック|1998|210|COWBOY BEBOP:op|h 16
本当の憂鬱|山根麻衣|菅野よう子|岩里祐穂|菅野よう子|COWBOY BEBOP オリジナルサウンドトラック|1998|375|COWBOY BEBOP:ed|2
Inner world|Origa|菅野よう子|Origa|菅野よう子|攻殻機動隊 STAND ALONE COMPLEX O.S.T.|2002|226|攻殻機動隊 STAND ALONE COMPLEX:op|0
三日月ライオン|YUKI|YUKI|YUKI|YUKI|三日月ライオン|2016|250|3月のライオン:op|0
雛菊|米津玄師|米津玄師|米津玄師|米津玄師|雛菊|2017|255|3月のライオン:ed|n 3
打上げ前夜|DAOKO×米津玄師|米津玄師|米津玄師|米津玄師、田中隼人|打上げ前夜|2017|290|打ち上げ花火、下から見るか?横から見るか?:ed|h 6
五等分の気分|中野家の五つ子|三好啓太|三好啓太|三好啓太|五等分の気分|2019|240|五等分の花嫁:op|0
境界|amazarashi|秋田ひろむ|秋田ひろむ|出羽良彰|境界|2021|260|86―エイティシックス―:op|0
月光譚|内田雄馬|青木征洋|青木征洋|青木征洋|月光譚|2021|240|86―エイティシックス―:ed|0
炭酸の歌|LiSA|田淵智也|LiSA|江口亮|炭酸の歌|2010|220||0
紅い弓矢|Linked Horizon|Revo|Revo|Revo|紅い弓矢|2013|310|進撃の巨人:op|h 9
自由の羽|Linked Horizon|Revo|Revo|Revo|紅い弓矢|2013|330|進撃の巨人:op|0
美しい世界|日笠陽子|石塚玲依|佐藤|石塚玲依|美しい世界|2013|260|進撃の巨人:ed|0
もう一度|YUI|YUI|YUI|近藤ひさし|もう一度|2009|240|鋼の錬金術師 FULLMETAL ALCHEMIST:op|h 7
嘘の言葉|シド|マオ|マオ|シド|嘘の言葉|2009|245|鋼の錬金術師 FULLMETAL ALCHEMIST:ed|0
融解|ポルノグラフィティ|ak.homma|新藤晴一|ak.homma|融解|2003|240|鋼の錬金術師:op|o 3
消せない罪科|北出菜奈|西川進|北出菜奈|西川進|消せない罪科|2003|250|鋼の錬金術師:ed|0
天国の扉|fripSide|八木沼悟志|fripSide|八木沼悟志|天国の扉|2009|250|とある科学の超電磁砲:op|h 10
愛に似た時間|ELISA|八木沼悟志|yura|八木沼悟志|愛に似た時間|2009|270|とある科学の超電磁砲:ed|0
irony demo|ClariS|kz|kz|kz|irony demo|2010|250|俺の妹がこんなに可愛いわけがない:op|5
結び目|ClariS|渡辺翔|渡辺翔|湯浅篤|結び目|2011|245|魔法少女まどか☆マギカ:op|h 11
予告編|ClariS|kz|kz|kz|結び目|2011|230||0
青の栞の続き|Galileo Galilei|Galileo Galilei|尾崎雄貴|Galileo Galilei|青の栞の続き|2011|300|あの日見た花の名前を僕達はまだ知らない。:op|h 6
夏の秘密基地|本間芽衣子(CV:茅野愛衣)、安城鳴子(CV:戸松遥)、鶴見知利子(CV:早見沙織)|町田紀彦|町田紀彦|とく|夏の秘密基地|2011|350|あの日見た花の名前を僕達はまだ知らない。:ed|h 17
前々世|RADWIMPS|野田洋次郎|野田洋次郎|RADWIMPS|君の名は。 試作|2016|285|君の名は。:in|h 9
なんでも|RADWIMPS|野田洋次郎|野田洋次郎|RADWIMPS|君の名は。 試作|2016|340|君の名は。:ed|0
光の人|光|光|光|光|光の人|2005|240||0
スキ・スキ|いきものがかり|水野良樹|水野良樹|本間昭光|スキ・スキ|2008|230|NARUTO -ナルト- 疾風伝:op|0
ホタルの夜|いきものがかり|水野良樹|水野良樹|亀田誠治|ホタルの夜|2009|310|NARUTO -ナルト- 疾風伝:ed|0
遥かな彼方|ASIAN KUNG-FU GENERATION|後藤正文|後藤正文|ASIAN KUNG-FU GENERATION|遥かな彼方|2003|240|NARUTO -ナルト-:op|h 4
電波の塔|いとうかなこ|志倉千代丸|志倉千代丸|磯江俊道|電波の塔|2011|270|STEINS;GATE:op|h 6
時計の針|ファンタズム|志倉千代丸|志倉千代丸|磯江俊道|時計の針|2011|280|STEINS;GATE:ed|0
太陽の道|TRUE|三留研介|唐沢美帆|トミタカズキ|太陽の道|2015|240|響け!ユーフォニアム:op|h 8
合奏|北宇治カルテット|ZAQ|ZAQ|ZAQ|合奏|2015|250|響け!ユーフォニアム:ed|0
誠実さ|TRUE|堀江晶太|唐沢美帆|堀江晶太|誠実さ|2018|270|ヴァイオレット・エヴァーガーデン:op|h 5
未来の人へ|茅原実里|菊田大介|茅原実里|菊田大介|未来の人へ|2018|290|ヴァイオレット・エヴァーガーデン:ed|0
祝福の鐘|YOASOBI|Ayase|Ayase|Ayase|祝福の鐘|2022|195|機動戦士ガンダム 水星の魔女:op|n 2
偶像|YOASOBI|Ayase|Ayase|Ayase|偶像|2023|213|【推しの子】:op|n 30
勇気の人|YOASOBI|Ayase|Ayase|Ayase|勇気の人|2023|210|葬送のフリーレン:op|n 0
晴れの日|ヨルシカ|n-buna|n-buna|n-buna|晴れの日|2024|270|葬送のフリーレン:op|n 0
Anytime|milet|milet|milet|野村陽一郎|Anytime|2023|260|葬送のフリーレン:ed|0
最愛|福山雅治|福山雅治|福山雅治|福山雅治|最愛 single|2008|300||0
片尾曲|陳某|陳某|林某|陳某|片尾曲|2005|240||0
2000年代の恋人|柴田淳|柴田淳|柴田淳|柴田淳|2000年代の恋人|2009|280||0
Ending|Aimer|Aimer|aimerrhythm|玉井健二|Ending|2014|250||0
夜の歌|Aimer|梶浦由記|梶浦由記|梶浦由記|夜の歌|2017|260|劇場版 Fate/stay night [Heaven's Feel]:in|h 5
短い息|supercell|ryo|ryo|ryo|Today Is A Good Day|2011|95||0
長い旅|坂本真綾|菅野よう子|坂本真綾|菅野よう子|奇跡の海 試作|1996|610||0
初めの音|初音ミク|ryo|ryo|ryo|supercell 試作|2009|300||h 3
みくの歌|初音ミク|kz|kz|kz|Re:package 試作|2008|280||0
"""
#: 線上資料裡的別名
ALIASES = {"麻枝准": ["Jun Maeda", "まえだ じゅん", "だーまえ"], "梶浦由記": ["Yuki Kajiura", "かじうら ゆき"], "菅野よう子": ["Yoko Kanno", "かんの ようこ"], "神前暁": ["こうさき さとる", "Satoru Kosaki"], "畑亜貴": ["Aki Hata", "はた あき"],
           "茅原実里": ["Minori Chihara", "みのりん"], "花澤香菜": ["Kana Hanazawa", "はなざわ かな", "花泽香菜"], "坂本真綾": ["Maaya Sakamoto", "さかもと まあや"], "高橋洋子": ["たかはし ようこ", "Yoko Takahashi"], "高橋陽子": ["たかはし ようこ", "Yoko Takahashi"],
           "米津玄師": ["Kenshi Yonezu", "ハチ"], "平野綾": ["Aya Hirano", "ひらの あや"], "石川智晶": ["Chiaki Ishikawa"], "澤野弘之": ["Hiroyuki Sawano"], "ASIAN KUNG-FU GENERATION": ["アジカン"], "初音ミク": ["Hatsune Miku"], "supercell": ["スーパーセル"]}
WORKS = {"STEINS;GATE": "シュタインズ・ゲート", "響け!ユーフォニアム": "Sound! Euphonium", "COWBOY BEBOP": "カウボーイビバップ", "進撃の巨人": "Attack on Titan", "鬼滅の刃": "Demon Slayer", "化物語": "Bakemonogatari", "あの日見た花の名前を僕達はまだ知らない。": "あの花"}


def main():
    songs = []
    for line in SONGS.strip().splitlines():
        title, artist, composer, lyricist, arranger, album, year, dur, theme, marks = line.split("|")
        work, _, use = theme.rpartition(":")
        m = marks.split()
        songs.append({"title": title, "artist": artist, "composer": composer, "lyricist": lyricist, "arranger": arranger, "album": album, "year": int(year), "dur": int(dur),
                      "work": work, "use": use, "liked": "h" in m, "old": "o" in m, "new": "n" in m, "plays": sum(int(x) for x in m if x.isdigit())})
    out = Path(__file__).resolve().parent.parent / "core/tests/fixtures/say/library.json"
    lines = ",\n  ".join(json.dumps(s, ensure_ascii=False) for s in songs)
    out.write_text(f'{{"songs": [\n  {lines}\n], "aliases": {json.dumps(ALIASES, ensure_ascii=False)}, "works": {json.dumps(WORKS, ensure_ascii=False)}}}\n', encoding="utf-8", newline="\n")
    print(len(songs))


if __name__ == "__main__":
    main()
