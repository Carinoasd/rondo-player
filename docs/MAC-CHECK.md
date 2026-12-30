# Rondo 小檢查：使用說明

這個小工具會請 LUMIN 播放機（以下以 U2 為例） 放幾段很小聲的測試音，問你幾個「聽得到嗎」的問題，**大約 10 分鐘**。做完會有一份報告，要不要給別人看由你決定。

## 它會做什麼、不會做什麼
- **不會自己動音量。** 有一題是試音量，會先問你；你說可以，才往小調兩格，三秒後調回來。
- **不會清掉你的播放清單。** 測試音加在清單最後面，做完就拿掉。
- 正在播的音樂會停下來。做完後要自己再點一次本來聽的那首（它會告訴你是第幾首）。
- 會問你能不能試待機，U2 會暗掉再亮起來幾次。不想試就按「不要」。
- 不會改你的音樂檔，也不會看你的硬碟裡有什麼。
- 不會上傳任何東西。
- **隨時可以按「停止並還原」。**

## 需要什麼
- Apple 晶片（M1、M2、M3……）的 Mac。看法：左上角  →「關於這台 Mac」→「晶片」。
- Mac 和 U2 接在同一個分享器（訪客用的 Wi‑Fi 不行）。
- U2、擴大機（或耳機）打開，音量放在平常偏小的位置。
- 有開 VPN 的話先關掉。

## 第一步：打開它
1. 把編好的 `Rondo-check-mac.zip` 放到桌面，按兩下解開，會出現「Rondo 小檢查」資料夾。
2. 打開資料夾，按兩下「**打開小檢查.command**」。
3. **第一次會被擋下來**，說 Apple 無法檢查它有沒有惡意軟體。這是正常的：我們沒有付費向 Apple 登記。請按「**完成**」（不要按「丟到垃圾桶」）。
4. 打開「**系統設定 → 隱私權與安全性**」，往下捲到「安全性」，會看到「打開小檢查.command」被擋下來，按旁邊的「**強制打開**」。
   - 這個按鈕只會出現大約一小時。沒看到的話，再按兩下那個檔案一次，然後回來看。
5. 再按一次「強制打開」，輸入 Mac 的密碼或按指紋。
6. 會跳出一個有黑字或白字的視窗（「終端機」），接著瀏覽器自己打開「Rondo 小檢查」的網頁。

**終端機那個視窗先不要關**，做完再關。

### 還是打不開？
1. 按 ⌘＋空白鍵，輸入「終端機」，按 Return。
2. 打 `bash`，再打一個空白，**先不要按 Return**。
3. 把「打開小檢查.command」從資料夾拖進那個視窗，再按 Return。

## 第二步：照網頁做
按「開始」，之後照畫面上的問題按就好。聽不清楚的可以按「再聽一次」。不確定就選「聽不出來」，照實說最有用。

中間 Mac 可能會問你：

| 跳出來的視窗 | 怎麼按 |
|---|---|
| 「終端機」想要尋找並連接區域網路上的裝置 | **允許**。不然找不到 U2 |
| 要不要接受傳入的網路連線 | **允許**。不然 U2 拿不到測試音 |

### 說找不到 U2
- 先看 LUMIN 的 App 找不找得到它。
- 畫面說「Mac 不讓這個工具連到家裡的網路」：到「系統設定 → 隱私權與安全性 → **區域網路**」，把「終端機」打開，回網頁按「再找一次」。已經是開的，就關掉再打開一次。
- 還是不行：在 LUMIN App 的設定裡看 U2 的 IP 位址（像 192.168.1.20），打在網頁的格子裡，按「用這個位址找」。

### 說 U2 沒有來拿測試音
多半是 Mac 的防火牆。到「系統設定 → 網路 → 防火牆」先關掉，回網頁按「再試一次」。**做完記得再打開。**

## 第三步：報告
1. 最後網頁會把報告的內容全部列出來，請先看過。裡面沒有歌名、檔名、網路位址、序號，也沒有你的名字。
2. 可以的話按「**存下報告**」，會存到「下載」資料夾，檔名是「Rondo-check-report.txt」。
3. 願意分享的話，到 GitHub 開一個 issue 貼上內容。貼上去就是公開的，所以請先看過。
4. 回網頁按「結束」，關掉終端機，整個「Rondo 小檢查」資料夾可以丟掉。

## 中途想停
- 按網頁下面的「停止並還原」，等它說做完。直接關掉網頁或終端機也會還原，但請先等十幾秒再關 U2。
- 萬一清單最後面還留著叫「Rondo 測試音」的歌：在 LUMIN App 裡刪掉，或再打開小檢查一次按「開始」，它會先清掉上次留下的。

---

## English
A 10‑minute check for the LUMIN U2. It plays a few quiet test tones and asks what you hear.

- It never changes the volume by itself; it asks before turning it down two steps and back. Your queue is kept: tones are added at the end and removed afterwards. Nothing is uploaded.
- You need a Mac with Apple silicon on the same network as the U2.

1. Unzip, open the folder and double‑click `打開小檢查.command`. macOS blocks it the first time: press **Done**, then go to **System Settings → Privacy & Security**, scroll down to Security and press **Open Anyway**, and confirm.
2. A Terminal window and a web page open. Keep the Terminal window open. Press Start and answer the questions (there is an English button at the top right).
3. If macOS asks about devices on your local network or incoming connections, choose **Allow**.
4. Read the report and save it. If you want to share it, open an issue on GitHub; anything posted there is public. You can press **Stop and restore** at any time.
