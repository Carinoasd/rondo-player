# 測試資料的來源

測試用的音檔、封面、假耳朵（SOFA）與音樂庫都是程式產生的，沒有放別人的音樂或圖片。下面這些是錄下來或照格式寫的查詢結果，以及題目，只給測試用，不會編進程式。

| 檔案 | 來源 | 授權 |
|---|---|---|
| `core/tests/fixtures/artist.json`、`release.json`、`release_search.json`、`writers.json` | [MusicBrainz](https://musicbrainz.org/) | CC0 1.0 |
| `core/tests/fixtures/entities.json`、`wikidata_search.json` | [Wikidata](https://www.wikidata.org/) | CC0 1.0 |
| `core/tests/fixtures/wikipedia.json` | [中文維基百科「花澤香菜」](https://zh.wikipedia.org/wiki/花澤香菜)的開頭 | CC BY-SA 4.0 |
| `core/tests/fixtures/commons.json` | [Wikimedia Commons](https://commons.wikimedia.org/) 的圖片說明，沒有圖片本身；作者與授權寫在檔案裡 | 照檔案裡寫的 |
| `core/tests/fixtures/bangumi.json` | [Bangumi 番組計畫](https://bgm.tv/)，條目與人物的文字由它的使用者提供 | CC BY-SA 3.0 |
| `core/tests/fixtures/anilist_*.json` | 照 AniList 的回應格式自己寫的，不是查詢結果。編號、製作人員、相關作品是編的；要和其他檔案對得上的作品、角色、聲優、作曲者名稱與年份是真的 | GPL-3.0-only |
| `core/tests/coverage/`、`core/tests/versions/`、`core/tests/missing/`、`core/eval/` | 歌名、演出者、年份、長度等事實，整理成題目；部分取自 MusicBrainz，來源寫在各題 | — |

CC BY-SA 的兩個檔案照原本的授權，不在 GPL-3.0 之內。
