# 題目的寫法

每個檔案是一個 JSON 陣列，一行一題。`q` 是使用者打的那句話，`kind` 是應該怎樣：

- `play`：看懂了，照條件播（或存成清單）。其他欄位寫條件，沒有的就不寫。
- `empty`：看懂了，音樂庫裡一首都沒有。也寫條件。
- `pick`：同一個名字可能指好幾個，而且各自都有符合的歌，要讓使用者選。`names` 列出有哪些，寫成 `"人:AIR"`、`"作品:AIR"`。
- `stuck`：看得出是一句話，但有一段看不懂。`bad` 是看不懂的那一段。
- `none`：只是平常的搜尋，不該多出一列。

條件：
| 欄位 | 內容 |
|---|---|
| `who` | `[["麻枝准","any"],["Lia","artist"]]`；身分是 `any` `artist` `composer` `lyricist` `arranger` `voice` `char`。名字寫音樂庫裡的寫法。同一個人兩種身分就寫兩筆 |
| `who_or` | 為 `true` 時其中一位有就算；沒寫就是都要有。「A和B」找不到都有的歌時，實際的結果是「或」，也寫 `true` |
| `work` | `["CLANNAD"]`，其中一部就算。寫音樂庫裡的名稱 |
| `theme` | `["op","ed","in"]`，其中一種就算 |
| `years` | `[[2000,2009]]`，其中一段就算；沒有起點或終點寫 `null` |
| `heard` | `true` 聽過、`false` 沒聽過 |
| `old` | `true` 很久沒聽 |
| `liked` | `true` 最愛 |
| `new` | `true` 最近加入 |
| `ost` | `true` 原聲帶 |
| `not` | 不要的，裡面是上面這些欄位，加上 `inst`（伴奏）、`live`、`remix`、`piano`，都寫 `true`。符合任何一項就不要；`who` 每一筆各算一項 |
| `n` | 首數 |
| `total` | 總長最多幾秒 |
| `each` | `[最短秒數, 最長秒數]`，沒有的寫 `null` |
| `order` | `random` `new`（新到舊）`old`（舊到新）`plays`（最常聽）`long`、`short` |
| `save` | `true`，有取名字時寫那個名字 |

有寫首數、沒說順序的，不用寫 `order`。現在是 2026-12-28。題目不看程式怎麼寫；規格在 `docs/SAY-AND-PLAY.md`，歌在 `library.json`。
