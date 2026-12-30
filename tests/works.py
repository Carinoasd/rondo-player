"""用 MusicBrainz 整包資料量「其他版本」配錯多少。用法：python tests/works.py <暫存資料夾> [--get]，之後照印出來的指令跑 `mass`。

`--get` 會下載約 8 GB（CC0 的核心資料），一邊拆一邊只留用得到的欄位，約需 15 GB 空間與 duckdb 套件。
結果是每份錄音一行：錄音、發行、秒數、種類、作品、演出、作曲、作詞的編號與歌名。有接到作品的約 750 萬份。
"""
import subprocess
import sys
import tarfile
import urllib.request
from pathlib import Path

HOST = "https://data.metabrainz.org/pub/musicbrainz/data/fullexport"
INT = "BIGINT"
# 表：(原本第幾欄, 名稱, 型別)
TABLES = {
    "recording": [(0, "id", INT), (2, "name", "VARCHAR"), (3, "ac", INT), (4, "len", INT)],
    "track": [(2, "rec", INT), (3, "medium", INT)],
    "medium": [(0, "id", INT), (1, "release", INT)],
    "l_recording_work": [(1, "link", INT), (2, "rec", INT), (3, "work", INT)],
    "l_artist_work": [(1, "link", INT), (2, "artist", INT), (3, "work", INT)],
    "link": [(0, "id", INT), (1, "type", INT)],
    "link_attribute": [(0, "link", INT), (1, "attr", INT)],
    "link_attribute_type": [(0, "id", INT), (5, "name", "VARCHAR")],
    "link_type": [(0, "id", INT), (6, "name", "VARCHAR")],
    "artist": [(0, "id", INT), (2, "name", "VARCHAR")],
    "artist_credit_name": [(0, "ac", INT), (1, "pos", INT), (2, "artist", INT)],
}


def get(to: Path) -> None:
    latest = urllib.request.urlopen(f"{HOST}/LATEST", timeout=60).read().decode().strip()
    curl = subprocess.Popen(["curl", "-sfL", "--retry", "5", f"{HOST}/{latest}/mbdump.tar.bz2"], stdout=subprocess.PIPE)
    with tarfile.open(fileobj=curl.stdout, mode="r|bz2") as t:
        for m in t:
            name = m.name.rsplit("/", 1)[-1]
            if name not in TABLES:
                continue
            print(name, flush=True)
            cols = [c[0] for c in TABLES[name]]
            with open(to / f"{name}.tsv", "wb") as out:
                for line in t.extractfile(m):
                    x = line.rstrip(b"\n").split(b"\t")
                    out.write(b"\t".join(x[i] for i in cols) + b"\n")
    if curl.wait():
        sys.exit("下載沒有完成")


def build(to: Path) -> None:
    import duckdb

    db = duckdb.connect()
    db.execute(f"SET memory_limit='8GB'; SET temp_directory='{to}/tmp'; SET preserve_insertion_order=false")
    for name, cols in TABLES.items():
        types = ",".join(f"'{c[1]}':'{c[2]}'" for c in cols)
        db.execute(f"CREATE TABLE {name} AS SELECT * FROM read_csv('{to / name}.tsv',delim='\t',quote='',escape='',nullstr='\\N',header=false,columns={{{types}}},max_line_size=10000000)")
    copy = "(DELIMITER '\t', HEADER false, QUOTE '', ESCAPE '')"
    db.execute(f"""
        CREATE TABLE how AS SELECT link, list(name) names FROM link_attribute JOIN link_attribute_type t ON t.id=attr GROUP BY link;
        -- 組曲與只演一段的不算
        CREATE TABLE rw AS SELECT rec, list_sort(list_distinct(list(work))) works, bool_or(coalesce(list_has_any(names,['medley','partial']),false)) odd
            FROM l_recording_work l JOIN link k ON k.id=l.link JOIN link_type y ON y.id=k.type LEFT JOIN how h ON h.link=l.link WHERE y.name='performance' GROUP BY rec;
        -- 分不出作詞作曲的 writer 兩邊都算
        CREATE TABLE wa AS SELECT work, list(artist) FILTER (y.name<>'lyricist') c, list(artist) FILTER (y.name<>'composer') l
            FROM l_artist_work l JOIN link k ON k.id=l.link JOIN link_type y ON y.id=k.type WHERE y.name IN ('composer','lyricist','writer') GROUP BY work;
        CREATE TABLE ac AS SELECT ac, list(artist ORDER BY pos) who FROM artist_credit_name GROUP BY ac;
        CREATE TABLE r AS SELECT r.id, r.name, r.ac, coalesce(round(r.len/1000.0),0)::int dur, works FROM recording r JOIN rw ON rec=r.id WHERE NOT odd;
        CREATE TABLE alb AS SELECT rec, min(release) rel FROM track JOIN medium m ON m.id=medium WHERE rec IN (SELECT id FROM r) GROUP BY rec;
        CREATE TABLE bw AS SELECT id, list_sort(list_distinct(flatten(list(coalesce(c,[]))))) c, list_sort(list_distinct(flatten(list(coalesce(l,[]))))) l FROM (SELECT id, unnest(works) work FROM r) JOIN wa USING(work) GROUP BY id;
        COPY (SELECT r.id, coalesce(rel,0), dur, 0, array_to_string(works,','), array_to_string(who,','), coalesce(array_to_string(c,','),''), coalesce(array_to_string(l,','),''), replace(name,chr(9),' ')
            FROM r LEFT JOIN alb ON rec=r.id LEFT JOIN ac USING(ac) LEFT JOIN bw ON bw.id=r.id) TO '{to}/facts.tsv' {copy};
        COPY (SELECT id, replace(name,chr(9),' ') FROM artist WHERE id IN (SELECT unnest(who) FROM ac) OR id IN (SELECT artist FROM l_artist_work)) TO '{to}/artists.tsv' {copy}""")


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    folder.mkdir(parents=True, exist_ok=True)
    if "--get" in sys.argv:
        get(folder)
    build(folder)
    print(f"JA=1 MASS={folder}/facts.tsv WHO={folder}/artists.tsv OUT={folder}/wrong.tsv cargo test --release -p rondo-core --test versions mass -- --ignored --nocapture")
