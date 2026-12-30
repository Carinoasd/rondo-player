// 別台電腦的瀏覽器（Mac 的 Safari、Chrome）連回來聽歌：版面、滑鼠、鍵盤、媒體鍵、權限、撤銷。
// 用法：node tests/desk.mjs <rondo-tool> <webkit|chromium> [截圖資料夾]
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { lumin } from './lumin.mjs'
const pw = createRequire(import.meta.url)('playwright')
const [tool, engine, shots] = process.argv.slice(2), port = +process.env.PORT || (engine === 'webkit' ? 7494 : 7496), dir = mkdtempSync(join(tmpdir(), 'rondo-desk-')), PC = `http://127.0.0.1:${port}`
const sleep = ms => new Promise(r => setTimeout(r, ms)), pass = what => console.log('通過：' + what)
const ok = (what, x) => { if (!x) throw Error('不對：' + what); pass(what) }
async function until(what, f, seconds = 15) { const end = Date.now() + seconds * 1000; for (;;) { const x = await f(); if (x) { pass(what); return x } if (Date.now() > end) throw Error('等不到：' + what); await sleep(120) } }
const pc = async (path, body) => { const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (!r.ok) throw Error(`${path} ${r.status} ${await r.text()}`); return r.json() }
mkdirSync(join(dir, 'music'))
for (const i of [1, 2, 3]) execFileSync('ffmpeg', ['-v', 'error', '-f', 'lavfi', '-i', `sine=f=${220 * i}:d=60`, '-metadata', `title=曲${i}`, '-metadata', 'album=測試專輯', '-metadata', 'artist=歌手', '-metadata', `track=${i}`, join(dir, 'music', `${i}.flac`)])
writeFileSync(join(dir, 'music', '1.lrc'), '[00:01.00]第一行\n[00:20.00]第二行\n[00:40.00]最後')
const serve = () => spawn(resolve(tool), ['serve', '--data', join(dir, 'data'), '--port', String(port), '--null-audio', '--offline'], { stdio: ['ignore', 'ignore', 'inherit'] })
let server = serve()
const AGENT = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ' + (engine === 'webkit' ? 'AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15' : 'AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36')
let browser
try {
  await until('伺服器啟動', () => pc('/api/settings').catch(() => null))
  await pc('/api/folders', { folders: [join(dir, 'music')] }); await until('掃描完成', async () => (await pc('/api/tracks?limit=9')).length === 3)
  // 自己的連接埠：同時跑別的測試時，電腦重開之後才拿得回同一個
  await pc('/api/remote/port', { port: port + 60 }); await pc('/api/remote', { on: true }); const at = `http://127.0.0.1:${(await pc('/api/remote')).port}`
  browser = await pw[engine].launch()
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, userAgent: AGENT }), page = await ctx.newPage(), wrong = []
  page.setDefaultTimeout(10000); page.on('pageerror', e => wrong.push(String(e)))
  // 記下頁面交給系統的媒體鍵，等一下直接按；假裝是 Mac，快速鍵才會用 Mac 的那一組
  await page.addInitScript(() => { Object.defineProperty(navigator, 'platform', { get: () => 'MacIntel' }); window.mediaKeys = {}; const ms = navigator.mediaSession, set = ms.setActionHandler.bind(ms); ms.setActionHandler = (k, f) => { window.mediaKeys[k] = f; set(k, f) } })
  const { code } = await pc('/api/remote/invite', {}); await page.goto(`${at}/#${code}`); await page.waitForSelector('#nav')
  const me = (await pc('/api/remote')).phones.at(-1)
  ok('配對後的名稱分得出是哪一種瀏覽器', me.name === (engine === 'webkit' ? 'Mac Safari' : 'Mac Chrome'))
  ok('還沒開權限時不能在這裡聽', await page.evaluate(async () => (await fetch('/api/stream', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"id":1,"quality":"original","can":["flac"],"rate":96000}' })).status) === 403)
  await pc('/api/remote/allow', { id: me.id, play: true }); await page.waitForTimeout(500)
  await page.locator('#bar').getByRole('button', { name: '播放位置' }).click(); await page.locator('#pop').getByText('這個瀏覽器', { exact: true }).click()
  ok('分頁在上面，和電腦版一樣', await page.evaluate(() => { const n = document.getElementById('nav').getBoundingClientRect(), b = document.getElementById('bar').getBoundingClientRect(); return n.top < 40 && b.height < 90 && b.width <= 1080 }))
  await page.locator('#nav').getByText('曲目').click(); const row = page.locator('.row', { hasText: '曲1' }); await row.waitFor(); await row.locator('.num').click()
  const state = () => page.evaluate(async () => { const { q, player, track } = await import('/phone-engine.js'); return { ...q, at: player.currentTime, paused: player.paused, title: track()?.title } })
  await until('在這個瀏覽器播出聲音', async () => { const s = await state(); return s.playing && s.at > .5 && s.title === '曲1' })
  ok('送的是原檔', (await state()).format.name === 'FLAC' || !(await state()).format.converted)
  const act = (n, b) => page.evaluate(async ([n, b]) => (await import('/ui.js')).act(n, b), [n, b])
  const key = k => page.keyboard.press(k)
  await page.locator('#main').focus()
  await key(' '); await until('空白鍵暫停', async () => (await state()).paused); await key(' '); await until('空白鍵繼續', async () => !(await state()).paused)
  await key('Shift+ArrowRight'); await until('Shift → 下一首', async () => (await state()).title === '曲2')
  await until('換歌後有聲音', async () => (await state()).at > .3)
  const was = (await state()).at; await key('ArrowRight'); await until('→ 快轉', async () => (await state()).at > was + 4)
  // 電腦自己的畫面也能把正在聽的拿過去、再送回來
  const home = await browser.newPage({ viewport: { width: 1280, height: 800 } }); home.setDefaultTimeout(8000); home.on('pageerror', e => wrong.push(String(e))); await home.goto(PC); await home.waitForSelector('#bar .pp')
  const move = async name => { await home.locator('#queue').getByRole('button', { name: '播放位置' }).click(); await home.getByRole('menuitem', { name }).click() }
  await home.getByRole('button', { name: '播放佇列' }).click(); const heard = (await state()).at; await move(`從 ${me.name} 移來`)
  await until('從電腦的畫面移過來', async () => { const z = await pc('/api/zones'); return z[0].playing && z[0].track?.title === '曲2' && z[0].pos >= heard - 1 && !z[1].count })
  if (shots) { mkdirSync(shots, { recursive: true }); await sleep(500); await home.screenshot({ path: join(shots, 'home-queue.png') }) }
  await move(`移到 ${me.name}`); await until('再移回瀏覽器', async () => (await state()).ids.length === 3 && !(await pc('/api/zones'))[0].count)
  await sleep(300); if (!await page.evaluate(async () => (await import('/phone-engine.js')).q.playing)) await act('toggle'); await until('接著播', async () => !(await state()).paused && (await state()).title === '曲2');
  // 電腦的畫面：把別台正在聽的直接移到還沒選的播放機，再送回去
  const far = await lumin(tool, '客廳 U2')
  if (far) {
    const { name: device } = await pc('/api/outputs/at', { at: far.url }), at = (await state()).at; await move(`從 ${me.name} 移到 ${far.name}`)
    await until('移到播放機', async () => { const n = await far.now(), z = await pc('/api/zones'); return n.playing && n.seconds >= Math.floor(at) && z[0].far === far.name && !z[1].count }); ok('輸出換成播放機', (await pc('/api/outputs')).device === device)
    await move(`移到 ${me.name}`); await until('從播放機送回瀏覽器', async () => (await state()).ids.length === 3 && !(await far.now()).playing)
    await sleep(300); if (!await page.evaluate(async () => (await import('/phone-engine.js')).q.playing)) await act('toggle'); await until('又在瀏覽器播', async () => !(await state()).paused && (await state()).title === '曲2'); await pc('/api/do/output', { device: 'auto' }); far.stop()
  }
  await home.close()
  const loud = (await state()).volume; await key('Shift+ArrowDown'); await until('Shift ↓ 降低音量', async () => (await state()).volume < loud)
  const same = page.url(), song = (await state()).title; await key('Control+ArrowRight'); await page.waitForTimeout(400); ok('Ctrl → 留給 macOS 切換桌面', (await state()).title === song && page.url() === same)
  await key('/'); ok('/ 到搜尋', await page.evaluate(() => document.activeElement.id === 'search')); await key('Escape')
  await page.evaluate(() => document.activeElement.blur())
  const press = (k, v) => page.evaluate(([k, v]) => window.mediaKeys[k](v), [k, v])
  await press('nexttrack'); await until('媒體鍵下一首', async () => (await state()).title === '曲3')
  await press('previoustrack'); await until('媒體鍵上一首', async () => (await state()).title !== '曲3' || (await state()).at < 1)
  await press('pause'); await until('媒體鍵暫停', async () => (await state()).paused); await press('play'); await until('媒體鍵播放', async () => !(await state()).paused)
  ok('系統看得到曲名', await page.evaluate(() => navigator.mediaSession.metadata?.title?.startsWith('曲')))
  await page.locator('#bar').getByRole('slider', { name: '音量' }).fill('40'); await until('音量列', async () => (await state()).volume === 40)
  await key('f'); await page.waitForSelector('#now:not([hidden])'); if (shots) { mkdirSync(shots, { recursive: true }); await page.screenshot({ path: join(shots, `desk-${engine}-now.png`) }) }
  await key('Escape'); await until('Esc 關閉播放畫面', () => page.evaluate(() => document.getElementById('now').hidden))
  // 視窗縮到很窄再放大：音量列要跟著換位置，聲音不能斷
  const where = () => page.evaluate(() => { const v = document.querySelector('#bar input[aria-label=音量]'); return v.parentElement.className })
  ok('寬的時候音量在右邊', await where() === 'vol'); await page.setViewportSize({ width: 420, height: 800 }); await until('窄的時候音量在播放畫面', async () => await where() === 'loud')
  await page.setViewportSize({ width: 1280, height: 720 }); await until('放大後回到右邊', async () => await where() === 'vol'); ok('縮放時聲音沒有斷', !(await state()).paused)
  await page.reload(); await page.waitForSelector('#bar .pp'); await until('重新整理後佇列還在', async () => (await state()).ids.length === 3)
  if (shots) await page.screenshot({ path: join(shots, `desk-${engine}.png`) })
  await pc('/api/remote/revoke', { id: me.id }); await until('撤銷後回到配對畫面', async () => !(await page.locator('#nav').count()))
  ok('沒有把原本那一頁當成配對碼送出去', await page.locator('#code').inputValue() === '' && await page.locator('#wrong').textContent() === '')
  ok('撤銷後什麼都拿不到', await page.evaluate(async () => (await fetch('/api/albums')).status) === 401)
  await screen(at, wrong)
  ok('沒有程式錯誤', !wrong.length || (console.log(wrong), false))
} catch (e) { console.error(e); process.exitCode = 1 } finally { await browser?.close(); server.kill(); await sleep(300); rmSync(dir, { recursive: true, force: true }) }

/** 只顯示正在播的螢幕：從電腦配對，跟著電腦換歌、捲歌詞；電腦重開後自己接回；不能操作；改成手機、撤銷都馬上生效。 */
async function screen(at, wrong) {
  const home = await browser.newPage({ viewport: { width: 1280, height: 900 } }), pad = await browser.newContext({ viewport: { width: 1180, height: 820 }, hasTouch: true, userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6 Safari/605.1.15' }), page = await pad.newPage()
  for (const p of [home, page]) { p.setDefaultTimeout(10000); p.on('pageerror', e => wrong.push(String(e))) }
  await page.addInitScript(() => Object.defineProperty(navigator, 'maxTouchPoints', { get: () => 5 }))
  const ids = Object.fromEntries((await pc('/api/tracks?limit=9')).map(t => [t.title, t.id])), box = home.getByRole('checkbox', { name: 'iPad 只顯示正在播' })
  const title = () => page.locator('.scene.in h1').textContent({ timeout: 1000 }).catch(() => ''), line = () => page.locator('.scene.in .on').textContent({ timeout: 1000 }).catch(() => ''), clock = () => page.locator('.scene.in .clock').isVisible()
  await pc('/api/remote/host', { host: 'pc.test.ts.net' }) // 雲端的電腦不一定有區網位址；有這個就有配對碼
  await home.goto(PC + '/#/settings/phone'); await home.getByRole('button', { name: '配對螢幕' }).click(); const code = (await home.locator('.invite .code').textContent()).replace(' ', '')
  await page.goto(`${at}/#${code}`); await until('配對後就是大螢幕；沒有在播時顯示時間', clock)
  await until('電腦上看得到它是 iPad，只顯示正在播', () => box.isChecked().catch(() => false)); ok('不列其他權限', !await home.getByRole('checkbox', { name: 'iPad 在手機播放' }).count())
  await pc('/api/do/play', { ids: [ids.曲1, ids.曲2] }); await until('電腦播歌，螢幕跟著顯示', async () => await title() === '曲1' && !await clock()); await until('歌詞跟著唱到的那一行', async () => await line() === '第一行')
  await pc('/api/do/seek', { to: 21 }); await until('電腦拉進度，歌詞跟著走', async () => await line() === '第二行')
  await pc('/api/do/next', {}); await until('換歌', async () => await title() === '曲2'); await until('舊的畫面拿掉', async () => await page.locator('.scene').count() === 1); ok('沒有歌詞就不留位置', await page.locator('.scene.silent').count() === 1)
  ok('沒有任何操作的路', await page.evaluate(async () => { const s = []; for (const a of ['toggle', 'next', 'volume', 'clear']) s.push((await fetch('/api/do/' + a, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"to":1}' })).status); s.push((await fetch('/api/stream', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"id":1}' })).status, (await fetch('/api/queue')).status); return s.every(x => x === 401) }))
  // 點一下出現的只有這台自己的外觀
  await page.locator('#stage').click({ position: { x: 300, y: 300 } }); await page.getByRole('combobox', { name: '風格' }).selectOption('shelf'); ok('換外觀', await page.evaluate(() => document.documentElement.dataset.look) === 'shelf')
  await page.getByRole('combobox', { name: '語言' }).selectOption('en'); await until('換語言', async () => await page.getByRole('combobox', { name: 'Language' }).count() === 1); ok('音樂沒有被動到', (await pc('/api/zones'))[0].index === 1)
  for (let i = 0; i < 30; i++) await pc('/api/do/' + (i % 2 ? 'next' : 'prev'), {}); await until('連續換三十次，停在最後那首', async () => await title() === '曲2'); await until('沒有留下舊的畫面', async () => await page.locator('.scene').count() === 1)
  await sleep(1500); ok('停穩了還是最後那首', await title() === '曲2' && await page.locator('.scene').count() === 1) // 換的途中也會有「曲2」，最後一次還沒到就關伺服器會看到上一首
  const dead = new Promise(r => server.once('exit', r)); server.kill(); await dead; await sleep(3000); ok('剛斷線時留著原來的畫面', await title() === '曲2'); await until('斷線久了改成時間', clock, 40)
  server = serve(); await until('伺服器重開', () => pc('/api/settings').catch(() => null)); await pc('/api/do/play', { ids: [ids.曲3] }); await until('自動接回，不必碰它', async () => await title() === '曲3', 30)
  await home.reload(); await box.uncheck(); await until('改回手機，畫面自己換成遙控', () => page.locator('#nav').isVisible()); ok('這時才能操作', await page.evaluate(async () => (await fetch('/api/do/volume', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"to":50}' })).status) === 200)
  await box.check(); await until('再改成螢幕，遙控的畫面自己收掉', async () => await title() === '曲3')
  await home.getByRole('button', { name: '解除配對 iPad' }).click(); await home.locator('dialog').getByRole('button', { name: 'Unpair' }).or(home.locator('dialog').getByRole('button', { name: '解除配對' })).click(); await until('撤銷後回到配對畫面', () => page.locator('#code').isVisible())
}
