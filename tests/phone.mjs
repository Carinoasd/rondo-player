// 用真的 WebKit 走一遍手機播放：播放、換曲、移轉、斷線接回、下載、離線、撤銷。
// 用法：node tests/phone.mjs <rondo-tool> [play|save|auto|offline|sort|lock|long] [截圖資料夾]。各部分互不相干，可以同時跑。需要 ffmpeg、openssl、mpv 與 Playwright 的 WebKit。
// `lock` 是鎖住螢幕連續聽兩小時的模擬，加快 16 倍，約 9 分鐘；SEED 指定種子、MINUTES 模擬幾分鐘、RATE 加快幾倍、WEB=<提交> 改用以前的網頁。`long` 是正常速度，量記憶體與連線。只能用 Chromium。
// 中間的伺服器模仿 `tailscale serve`：HTTPS 收下來，帶著原本的主機名轉給本機。
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import http from 'node:http'
import https from 'node:https'
import net from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { Transform } from 'node:stream'
import { locked, model, usage } from './lock.mjs'
import { lumin } from './lumin.mjs'

const webkit = createRequire(import.meta.url)('playwright')[process.env.ENGINE || 'webkit'] // 沒有 WebKit 的電腦可以設 ENGINE=chromium
const [tool, part, shots] = process.argv.slice(2), started = Date.now(), PORT = +process.env.PORT || ({ save: 7486, auto: 7488, offline: 7490, sort: 7492, lock: 7494, long: 7496 }[part] ?? 7484), HOST = 'rondo.test.ts.net', dir = mkdtempSync(join(tmpdir(), 'rondo-phone-')), PC = `http://127.0.0.1:${PORT}`
const sleep = ms => new Promise(r => setTimeout(r, ms))
const pass = what => console.log(`通過 ${((Date.now() - started) / 1000).toFixed(0).padStart(3)} 秒：${what}`)
const ok = (what, x) => { if (!x) throw Error('不對：' + what); pass(what) }
async function until(what, f, seconds = 25) {
  const end = Date.now() + seconds * 1000
  for (;;) { const x = await f(); if (x) { pass(what); return x } if (Date.now() > end) throw Error('等不到：' + what); await sleep(150) }
}
const pc = async (path, body) => {
  const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
  if (!r.ok) throw Error(`${path} ${r.status} ${await r.text()}`)
  return r.json()
}

// ---------- 音樂 ----------
const song = (name, args, ...tags) => { mkdirSync(join(dir, 'music'), { recursive: true }); execFileSync('ffmpeg', ['-v', 'error', '-y', '-f', 'lavfi', '-i', ...args, ...tags.flatMap(t => ['-metadata', t]), join(dir, 'music', name)]) }
for (const i of [1, 2, 3]) song(`${i}.flac`, [`sine=f=${220 * i}:d=40`], `title=曲${i}`, 'album=測試專輯', 'artist=歌手', `track=${i}`)
song('4.m4a', ['sine=f=880:d=40', '-c:a', 'alac'], 'title=曲4', 'album=測試專輯', 'artist=歌手', 'track=4')
song('long.wav', ['anoisesrc=d=400:a=0.1', ...(part === 'auto' ? ['-ac', '2'] : [])], 'title=長曲', 'album=長的', 'artist=歌手')
if (part === 'offline') {
  song('5.flac', ['sine=f=500:d=40'], 'title=サーチライト', 'album=Ｂ面 Ｃollection', 'artist=澤城 遙', 'composer=作曲家', 'track=1')
  song('6.flac', ['sine=f=600:d=40'], 'title=夜の Étude', 'album=Ｂ面 Ｃollection', 'artist=澤城 遙', 'composer=別の人', 'track=2')
  writeFileSync(join(dir, 'music', '1.lrc'), '[00:01.00]第一行\n[00:03.00]第二行\n[00:06.00]第三行\n[00:30.00]最後')
}
const LOCK = part === 'lock' || part === 'long', RATE = part === 'long' ? 1 : +process.env.RATE || 16
/** 長短不一的十二首，三首要電腦轉檔。雜音才壓不小，大小和真的歌差不多。 */
if (LOCK) for (let i = 1; i <= 12; i++) song(`l${i}.${i % 4 ? 'mp3' : 'flac'}`, [`anoisesrc=d=${150 + i * 37 % 12 * 14}:a=.1:seed=${i}`, '-ac', '2', '-ar', '44100', ...(i % 4 ? ['-c:a', 'libmp3lame', '-b:a', '320k'] : [])], `title=長${i}`, 'album=鎖住', 'artist=歌手', `track=${i}`)
const COUNT = LOCK ? 17 : part === 'offline' ? 7 : 5
/** 0.7.0 的網頁：先用它下載，再換成現在的。 */
const OLD = 'f7de620dcc92bb1fb72edbf2475c0428db24584b', before = new Map()
function was(f) {
  if (!before.has(f)) before.set(f, (() => { try { return execFileSync('git', ['show', `${OLD}:web${f}`], { stdio: ['ignore', 'pipe', 'ignore'] }) } catch { return null } })())
  return before.get(f)
}
// 只抓了最新一筆的工作目錄沒有舊版，向 GitHub 補
if (part === 'offline' && !was('/phone.js')) { execFileSync('git', ['fetch', '--depth', '1', 'origin', OLD]); before.clear(); if (!was('/phone.js')) throw Error('找不到 0.7.0 的網頁') }
execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=' + HOST, '-keyout', join(dir, 'k'), '-out', join(dir, 'c')], { stdio: 'ignore' })

// ---------- 模仿 tailscale serve ----------
let late = false, old = false, up = true, slow = 0, target = 0, near = false, lost = false, dead = false, mute = false, batch = null
const wires = new Set(), asked = []
/** 換網路：舊的連線不再有任何回應，也不報錯。`stuck` 是新的連線也一樣。 */
let stuck = false, queued = []
const freeze = a => { a.unpipe(); a.to?.unpipe(); a.pause(); a.to?.pause() }
const wedge = (on, only) => { stuck = on; if (on || only) for (const w of wires) freeze(w); if (!on) for (const f of queued.splice(0)) f() }
const pace = () => new Transform({ transform(b, _, cb) { if (slow) setTimeout(() => cb(null, b), b.length / slow * 1000); else cb(null, b) } })
const forward = h => ({ ...h, 'x-forwarded-for': '100.90.1.2', 'x-forwarded-host': HOST, 'x-forwarded-proto': 'https' })
const tls = https.createServer({ key: readFileSync(join(dir, 'k')), cert: readFileSync(join(dir, 'c')) }, (q, s) => {
  asked.push(q.url)
  // Tailscale 找不到後面的程式時這樣回
  if (dead) { s.writeHead(502); return s.end() }
  // 電腦卡住：接得起來，但首頁要的一直不回
  if (mute && /^\/api\/(home|daily)$/.test(q.url)) return
  // 改了網頁不必重新編譯；WEB 指定以前的
  if (LOCK && /^\/[\w-]+\.(js|css)$/.test(q.url)) { let f; try { f = process.env.WEB ? execFileSync('git', ['show', `${process.env.WEB}:web${q.url}`], { stdio: ['ignore', 'pipe', 'ignore'] }) : readFileSync('web' + q.url) } catch { /* 沒有這個檔案 */ } s.writeHead(f ? 200 : 404, { 'content-type': q.url.endsWith('.js') ? 'text/javascript' : 'text/css' }); return s.end(f || '') }
  // 舊版的網頁；沒有的檔案就是沒有
  if (old && q.url === '/') { s.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }); return s.end(was('/remote.html')) }
  if (old && /^\/[\w-]+\.(js|css)$/.test(q.url)) { const f = was(q.url); s.writeHead(f ? 200 : 404, { 'content-type': q.url.endsWith('.js') ? 'text/javascript' : 'text/css' }); return s.end(f || '') }
  // 假裝介面多了一個檔案：離線時也要在
  if (part === 'save' && q.url === '/added.js') { s.writeHead(200, { 'content-type': 'text/javascript' }); return s.end('export const added = 1') }
  if (part === 'save' && q.url === '/match.js') { s.writeHead(200, { 'content-type': 'text/javascript' }); return s.end("import { added } from './added.js'\n" + readFileSync('web/match.js', 'utf8')) }
  // 電腦暫時讀不到播放清單與每日推薦
  if (lost && /^\/api\/(pl|daily)/.test(q.url)) { s.writeHead(500, { 'content-type': 'application/json' }); return s.end('{}') }
  const { 'accept-encoding': _, ...plain } = q.headers, r = http.request({ host: '127.0.0.1', port: target, path: q.url, method: q.method, headers: forward((near && q.url === '/api/phone') || (batch && q.url === '/api/daily') ? plain : q.headers) }, a => {
    // 在不在同一個網路是電腦問 Tailscale 的，這裡沒有，直接改它的回答
    if (near && q.url === '/api/phone' && a.statusCode === 200) { a.setEncoding('utf8'); let t = ''; a.on('data', x => t += x).on('end', () => { s.writeHead(200, { 'content-type': 'application/json' }); s.end(JSON.stringify({ ...JSON.parse(t), near: true })) }); return }
    // 測試不能等到隔天：電腦真的答了才換掉裡面那一批
    if (batch && q.url === '/api/daily' && a.statusCode === 200) { a.setEncoding('utf8'); let t = ''; a.on('data', x => t += x).on('end', () => { s.writeHead(200, { 'content-type': 'application/json' }); s.end(JSON.stringify({ ...JSON.parse(t), new: batch })) }); return }
    // 電腦答完了，路上慢
    if (late && q.url === '/api/offline') { setTimeout(() => { s.writeHead(a.statusCode, a.headers); a.pipe(s) }, 3000); return }
    s.writeHead(a.statusCode, a.headers); q.url.startsWith('/stream/') ? a.pipe(pace()).pipe(s) : a.pipe(s); s.on('close', () => a.destroy()); a.on('error', () => s.destroy()) })
  r.on('error', () => s.destroy()); q.pipe(r)
})
tls.on('upgrade', (q, a) => {
  // 後面的程式沒開時，即時連線一樣接不通，手機才會越等越久再試
  if (dead) return void a.end('HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
  const b = net.connect(target, '127.0.0.1', () => { b.write(`GET ${q.url} HTTP/1.1\r\n` + Object.entries(forward(q.headers)).map(([k, v]) => `${k}: ${v}\r\n`).join('') + '\r\n'); a.pipe(b).pipe(a) })
  for (const [x, y] of [[a, b], [b, a]]) { x.on('error', () => y.destroy()); x.on('close', () => y.destroy()) }
})
await new Promise(r => tls.listen(0, '127.0.0.1', r))
// 瀏覽器的代理：不管要去哪裡都接到上面那個
const proxy = http.createServer((_, s) => { s.writeHead(502); s.end() })
proxy.on('connect', (_, a) => {
  if (!up) return a.destroy()
  // 網路不通時才開始連的，通了會自己連上
  if (stuck) { a.on('error', () => {}); return void queued.push(() => { if (!a.destroyed) proxy.emit('connect', _, a) }) }
  const b = net.connect(tls.address().port, '127.0.0.1', () => { a.write('HTTP/1.1 200 OK\r\n\r\n'); a.pipe(b).pipe(a) })
  a.to = b; wires.add(a); a.on('close', () => { wires.delete(a); b.destroy() }); a.on('error', () => b.destroy()); b.on('error', () => a.destroy())
})
await new Promise(r => proxy.listen(0, '127.0.0.1', r))
const line = on => { up = on; if (!on) for (const w of wires) w.destroy() }

// ---------- 開始 ----------
const serve = () => spawn(resolve(tool), ['serve', '--data', join(dir, 'data'), '--port', String(PORT), '--null-audio', '--offline'], { stdio: ['ignore', 'ignore', 'inherit'] })
let server = serve()
let browser
try {
  await until('伺服器啟動', () => pc('/api/settings').catch(() => null))
  await pc('/api/folders', { folders: [join(dir, 'music')] })
  await until('掃描完成', async () => (await pc('/api/tracks?limit=100')).length === COUNT)
  await pc('/api/remote', { on: true })
  await pc('/api/remote/host', { host: HOST })
  target = (await pc('/api/remote')).port
  const { code } = await pc('/api/remote/invite', {})

  // 要存得住下載的歌，用平常的設定檔而不是無痕視窗
  browser = await webkit.launchPersistentContext(join(dir, 'profile'), { ...(process.env.ENGINE === 'chromium' && { args: ['--ignore-certificate-errors', '--autoplay-policy=no-user-gesture-required'] }), proxy: { server: `http://127.0.0.1:${proxy.address().port}` }, ignoreHTTPSErrors: true, viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1' })
  const page = browser.pages()[0] || await browser.newPage(), wrong = []
  page.on('pageerror', e => wrong.push(String(e)))
  if (LOCK) await page.addInitScript(model, RATE)
  // 模仿 iPhone：還沒有聲音時登記的鎖定畫面按鍵會被丟掉
  else await page.addInitScript(() => {
    let heard = false; const A = window.Audio; window.keys = {}
    window.Audio = function () { const a = new A(); a.addEventListener('playing', () => { heard = true }); return a }
    navigator.mediaSession.setActionHandler = (k, f) => { if (heard) window.keys[k] = f }
  })
  page.setDefaultTimeout(10000)
  const shot = async n => { if (shots) { mkdirSync(shots, { recursive: true }); await page.screenshot({ path: join(shots, n + '.png') }) } }
  const q = () => page.evaluate(async () => { const e = await import('/phone-engine.js'); return { ...e.q, now: e.player.loop ? e.q.pos : e.player.currentTime, // 等網路時放的是無聲的，不是這首歌
       silent: e.player.paused, title: e.track()?.title } })
  const act = (name, b) => page.evaluate(async ([n, b]) => (await import('/ui.js')).act(n, b), [name, b])
  // 剛換歌、還沒載入時，瀏覽器說的還是上一首的位置；兩個都到了才算
  const running = async (title, from = 0) => { const s = await q(); return s.title === title && s.playing && !s.silent && s.now > from && s.pos > from ? s : null }
  const zone = async () => (await pc('/api/zones')).find(z => z.kind === 'phone')
  const pick = async name => { await page.getByRole('button', { name: '播放位置' }).click(); await page.getByRole('menuitem', { name }).click() }

  await page.goto(`https://${HOST}/#${code}`)
  await page.waitForSelector('#nav a[href="#/home"]')
  const phone = (await pc('/api/remote')).phones[0].id
  // 選單要等電腦回應；慢的時候連按兩下，不能一出來就收掉
  const out = page.getByRole('button', { name: '播放位置' }), shown = () => page.locator('#pop').isVisible()
  let reply; const both = new Promise(r => { reply = r })
  await page.route('**/api/outputs', async r => { await both; await sleep(300); await r.continue().catch(() => {}) }); await out.click(); await out.click(); reply(); await until('選單出來', shown); await sleep(600)
  ok('選單慢一點出來時連按兩下，還是會打開', await shown()); await out.click(); await sleep(600); ok('再按一次就收起來', !await shown()); await page.unroute('**/api/outputs')
  await out.click(); await page.getByRole('menuitem', { name: '電腦' }).first().waitFor()
  await page.getByRole('menuitem', { name: '這支手機' }).click()
  await until('沒有開放時不能選這支手機，並說要去哪裡開', async () => (await page.locator('#toast').textContent()).includes('請在電腦的設定打開') && !await page.evaluate(() => document.documentElement.classList.contains('here')))
  await pc('/api/remote/allow', { id: phone, play: true, download: true })
  await until('權限馬上生效', async () => await page.locator('#nav a[href="#/downloads"]').isVisible())

  await pick('這支手機')
  await page.evaluate(async () => (await import('/ui.js')).act('toggle')); await until('佇列是空的時候按播放會說', async () => (await page.locator('#toast').textContent()).includes('佇列是空的'))
  const LONG_ = (await pc('/api/tracks?limit=10')).find(t => t.dur > 300), long = LONG_.id, LONG = LONG_.title
  if (!part || part === 'play') await playing()
  if (!part || part === 'save') await saving()
  if (!part || part === 'auto') await following()
  if (part === 'offline') await away()
  if (!part || part === 'save') {
    mute = true; await page.goto('about:blank'); await page.goto(`https://${HOST}/#/home`) // 只換 # 再重新整理，忙的時候會整理到換之前的那一頁
    await until('電腦不回話時，首頁不會一直等下去', () => page.locator('#main [role=alert]', { hasText: '連不到電腦' }).isVisible(), 45)
    mute = false; await page.getByRole('button', { name: '重試' }).click(); await until('按重試就好了', () => page.locator('#main .home').isVisible())
  }
  if (!part || part === 'sort') await sorting()
  if (LOCK) await lock()

  // 撤銷
  await act('play', { ids: [long] })
  await until('撤銷前在播', () => running(LONG, 1))
  await pc('/api/remote/revoke', { id: phone })
  await until('撤銷後回到配對畫面', () => page.locator('#code').isVisible().catch(() => false))
  // 剛斷線又撤銷時首頁可能是存著的，它要的檔案也得拿得到，才走得到配對畫面
  ok('撤銷後存著的畫面檔案還完整', await page.evaluate(async () => (await fetch('/app.js')).status) === 200)
  ok('沒有程式錯誤 ' + wrong.join('；'), !wrong.length)
  console.log('全部通過')

  /** 鎖住螢幕連續聽，中間照種子出事；最後對照每首歌有沒有漏、重複、停住。 */
  async function lock() {
  const seed = +process.env.SEED || (part === 'long' ? 1 : 20261224), minutes = +process.env.MINUTES || (part === 'long' ? 50 : 125), t = Date.now()
  const songs = (await pc('/api/tracks?limit=100')).filter(x => /^長\d/.test(x.title)), cdp = await browser.newCDPSession(page)
  console.log(`種子 ${seed}，模擬 ${minutes} 分鐘，加快 ${RATE} 倍`)
  const restart = async ms => { dead = true; const old = server; const over = new Promise(r => old.on('exit', r)); old.kill('SIGKILL'); await over; await sleep(ms); server = serve(); await until('電腦開回來', () => pc('/api/settings').catch(() => null)); for (let n = 0; n < 100 && !(target = (await pc('/api/remote')).port); n++) await sleep(50); dead = false }
  const stats = async l => { await cdp.send('HeapProfiler.collectGarbage'); const heap = (await cdp.send('Runtime.getHeapUsage')).usedSize / 1e6, web = usage(process.pid, target), pcs = usage(server.pid, target), b = await page.evaluate(() => { const b = M.e.player.buffered; let n = 0; for (let i = 0; i < b.length; i++) n += b.end(i) - b.start(i); return n }); console.log(`量測 ${((Date.now() - t) / 60e3).toFixed(0).padStart(3)} 分　第 ${l.index + 1} 首　網頁 ${heap.toFixed(1)} MB　網頁行程 ${web.parts.renderer} MB　瀏覽器 ${web.parts.browser} MB　測試程式 ${web.parts.test} MB　留著的音檔 ${await page.evaluate(() => M.blobs())} 首　電腦端 ${pcs.mb} MB　連線 ${web.links}　緩衝 ${b.toFixed(0)} 秒`) }
  const r = await locked({ page, pc, phone, songs, net: { line, wedge, server: restart }, R: RATE, minutes, seed, calm: part === 'long', stats: (part === 'long' || process.env.STATS) && stats })
  const n = {}; for (const x of r.did) n[x] = (n[x] || 0) + 1
  console.log(`模擬 ${(r.span / 60e3).toFixed(0)} 分鐘（實際 ${((Date.now() - t) / 60e3).toFixed(1)} 分），真的播出 ${(r.played / 60).toFixed(0)} 分鐘，到第 ${r.songs} 首，記了 ${r.plays} 次播放，手機紀錄 ${r.log.length} 筆\n中斷 ${r.did.length} 次：` + Object.entries(n).map(([k, v]) => `${k} ${v}`).join('、'))
  if (r.wrong.length) throw Error(`${r.wrong.length} 處不對。重跑：SEED=${seed} MINUTES=${minutes} RATE=${RATE} node tests/phone.mjs <rondo-tool> ${part}`)
  pass('沒有漏歌、沒有重播、沒有停住')
  }

  async function playing() {
  await page.goto(`https://${HOST}/#/albums`)
  await page.locator('a.title', { hasText: '測試專輯' }).click()
  await page.locator('.side .btn.main').click()
  await until('手機開始播放', () => running('曲1', 1.5))
  ok('外出時自動送高音質', (await q()).format.kbps === 320)
  ok('鎖定畫面有上一首和下一首，沒有快轉 10 秒', await page.evaluate(() => !!keys.nexttrack && !!keys.previoustrack && !!keys.seekto && !keys.seekbackward && !keys.seekforward))
  await page.evaluate(() => keys.nexttrack({ action: 'nexttrack' })); await until('從鎖定畫面到下一首', () => running('曲2', .5))
  await page.evaluate(() => keys.previoustrack({ action: 'previoustrack' })); await until('從鎖定畫面回上一首', () => running('曲1', 1.5))
  await until('電腦看得到手機在播', async () => { const z = await zone(); return z.online && z.playing && z.track?.title === '曲1' })
  ok('電腦自己沒有在播', !(await pc('/api/zones'))[0].playing)
  // 換語言只換畫面上的字，聲音不停
  const home = () => page.locator('#nav a').first().textContent()
  { const at = await page.evaluate(async () => (await import('/player.js')).state.pos); await page.evaluate(() => T.use('ja')); ok('播放中換成日文', await home() === 'ホーム'); await until('換語言後繼續播', () => running('曲1', at + 1)); await page.evaluate(() => T.use('zh-Hant')); ok('換回繁體中文', await home() === '首頁') }
  await shot('album')
  await page.getByRole('button', { name: '播放畫面' }).click(); await sleep(500)
  ok('畫面顯示送出的格式', /MP3.*320 kbps/.test(await page.locator('.sent').textContent()))
  // 手機自己的睡眠定時，不會動到電腦的
  await page.getByRole('button', { name: '睡眠定時' }).click(); await page.getByRole('menuitem', { name: '15 分鐘' }).click()
  await until('手機自己的睡眠定時', async () => /^(15:00|14:)/.test(await page.locator('.sleep').textContent())); ok('電腦沒有跟著定時', !(await pc('/api/zones'))[0].sleep)
  await page.evaluate(() => { const f = Date.now; Date.now = () => f() + 16 * 60e3; setTimeout(() => { Date.now = f }, 2500) })
  await until('時間到就暫停', async () => { const s = await q(); return !s.playing && s.silent && s.title === '曲1' }); await sleep(2500)
  ok('定時用完就拿掉', await page.locator('.sleep').textContent() === '')
  await act('toggle'); await until('可以接著播', () => running('曲1', 1))
  await act('sleep', { mode: 'track' }); await act('seek', { to: 38 })
  await until('播完這首就停，停在下一首開頭', async () => { const s = await q(); return !s.playing && s.silent && s.title === '曲2' && s.pos === 0 }); await sleep(1500)
  ok('沒有又自己播起來', !(await q()).playing)
  await act('goto', { index: 0 }); await until('重新開始', () => running('曲1', .5))
  await shot('now')
  await page.locator('.sent').click(); await sleep(300); await shot('quality'); await page.keyboard.press('Escape')
  await page.getByRole('button', { name: '關閉播放畫面' }).click()

  // 手機自己在播時按愛心：不會跳回去，換歌再回來也還在
  const love = () => page.locator('#bar .heart').first(), id = +await love().getAttribute('data-id'), red = () => love().getAttribute('aria-pressed'), fav = async () => (await pc('/api/ids?kind=liked')).includes(id)
  await love().evaluate(e => e.click()); await sleep(1500); ok('按了愛心不會跳回去', await red() === 'true' && await fav())
  await act('next'); await sleep(1200); await act('goto', { index: 0 }); await sleep(1200); ok('換歌再回來，愛心還在', +await love().getAttribute('data-id') === id && await red() === 'true')
  await love().evaluate(e => e.click()); await sleep(600); ok('再按一次就拿掉', await red() === 'false' && !await fav())
  // 換曲
  await until('下一首先準備好', () => page.evaluate(() => performance.getEntriesByType('resource').filter(r => r.name.includes('/stream/')).length >= 2))
  await act('seek', { to: 38 })
  await until('播完自動接下一首', () => running('曲2', .5))
  await page.locator('#bar').getByRole('button', { name: '下一首' }).click()
  await until('按下一首', () => running('曲3', .5))
  await page.locator('#bar').getByRole('button', { name: '上一首' }).click()
  await until('按上一首', () => running('曲2', .5))
  await act('goto', { index: 3 })
  await until('手機不能播的格式由電腦轉檔', () => running('曲4', .5))
  await act('seek', { to: 25 })
  await until('轉檔中跳轉', () => running('曲4', 25.5))
  await page.locator('#bar').getByRole('button', { name: '暫停' }).click()
  await until('暫停', async () => { const s = await q(); return !s.playing && s.silent })
  { // 波形還沒好時是一條細線：從時間的右邊到線的開頭應該只有底色
    const clip = await page.evaluate(() => { const t = document.querySelector('.track'), r = document.createRange(), b = t.getBoundingClientRect(); t.classList.remove('has'); r.selectNodeContents(t.previousSibling); const x = Math.ceil(r.getBoundingClientRect().right) + 1; return { x, y: b.y + b.height / 2 - 6, width: Math.floor(b.x) - x, height: 12 } }), png = (await page.screenshot({ clip })).toString('base64')
    ok('波形還沒好時，進度條不壓到時間', clip.width > 3 && await page.evaluate(async b => { const i = await createImageBitmap(new Blob([Uint8Array.from(atob(b), c => c.charCodeAt(0))])), c = new OffscreenCanvas(i.width, i.height).getContext('2d'); c.drawImage(i, 0, 0); const d = new Uint32Array(c.getImageData(0, 0, i.width, i.height).data.buffer); return d.every(x => x === d[0]) }, png))
    await page.evaluate(() => dispatchEvent(new Event('resize')))
  }
  await page.locator('#bar').getByRole('button', { name: '播放', exact: true }).click()
  await until('繼續', () => running('曲4', 25.5))
  await page.locator('#bar').getByRole('button', { name: '播放佇列' }).click(); await sleep(400)
  ok('佇列顯示手機的歌', await page.locator('#queue .qi').count() === 4)
  await shot('queue'); await page.locator('#queue').getByRole('button', { name: '關閉' }).click()

  // 播放清單與標籤
  const ids = (await pc('/api/tracks?limit=10')).filter(t => t.dur < 300).sort((x, y) => x.no - y.no).map(t => t.id)
  const list = (await pc('/api/pl', { name: '清單', add: { ids: [ids[2], ids[1], ids[2], ids[0]] } })).id
  await pc('/api/tags', { name: '標籤', kind: 'track', ids: [ids[1]] })
  const tag = (await pc('/api/pl')).tags[0].id, press = async (at, name) => { await page.goto(`https://${HOST}/#${at}`); await page.locator('#main h1', { hasText: at.startsWith('/tag/') ? '標籤' : '清單' }).waitFor(); await page.locator('#main .acts').first().getByText(name, { exact: true }).click() }
  await press('/list/' + list, '播放')
  await until('播放清單', async () => await running('曲3', .3) && (await q()).ids.length === 4)
  await page.locator('#main .row .num').nth(2).click()
  await until('清單裡重複的歌從點的那一次開始', async () => await running('曲3', .3) && (await q()).index === 2)
  await press('/tag/' + tag, '播放')
  await until('播放標籤', () => running('曲2', .3))
  await press('/list/' + list, '電台')
  await until('清單開始電台', async () => (await q()).radio)
  // 電腦上按少播：手機的電台排好的那首拿掉，按復原回得來；正在播的、自己加的不動
  const less = (id, v) => pc('/api/do/taste', { id, v }), later = async id => { const s = await q(); return s.ids.slice(s.index + 1).includes(id) }
  const [now, one, two] = (await until('電台排了歌', async () => { const s = await q(); return s.ids.length > 3 && s })).ids
  await less(one, -1); await until('手機的電台也拿掉', async () => !await later(one))
  await act('undo'); ok('復原少播拿掉的', await later(one))
  await act('add', { ids: [two] }); for (const id of [now, two, one]) await less(id, -1)
  await until('再按一次也拿掉', async () => !await later(one)); ok('正在播的、自己加的不動', await later(two) && (await q()).ids[0] === now)
  for (const id of [now, one, two]) await less(id, 0)
  await act('radio_off')
  await act('play', { album: (await pc('/api/tracks?limit=10')).find(t => t.dur < 300).album_id }); await act('goto', { index: 3 }); await until('換回專輯', () => running('曲4', .3)); await act('seek', { to: 25 }); await until('跳到後面', () => running('曲4', 25.2))

  // 移轉
  await pick('移到電腦')
  const there = await until('移到電腦後接著播', async () => { const z = (await pc('/api/zones'))[0]; return z.playing && z.track?.title === '曲4' && z.count === 4 && z.pos > 24 ? z : null })
  ok('位置接得上', there.pos < 40)
  await page.getByRole('button', { name: '播放畫面' }).click()
  await page.getByRole('button', { name: '睡眠定時' }).click(); await page.getByRole('menuitem', { name: '30 分鐘' }).click()
  await until('手機設定電腦的睡眠定時', async () => /^(30:00|29:)/.test(await page.locator('.sleep').textContent()))
  await page.getByRole('button', { name: '關閉播放畫面' }).click()
  await until('手機停下來', async () => { const s = await q(); return s.silent && !s.ids.length })
  await pc('/api/do/goto', { index: 1 }); await until('電腦換了一首', async () => { const z = (await pc('/api/zones'))[0]; return z.index === 1 && z.pos > .3 && z.dur > 30 }); await pc('/api/do/seek', { to: 12 })
  await pick('移到這支手機')
  await until('移回手機後接著播', () => running('曲2', 12.2))
  await until('電腦的佇列清空', async () => (await pc('/api/zones'))[0].count === 0)

  // 網路播放機：還沒選也能一次移過去，從同一秒接著播；手機斷線重連後看到的還是它；再移回來
  const far = await lumin(tool, '客廳 U2')
  if (far) {
    const { name: device } = await pc('/api/outputs/at', { at: far.url }), shows = () => page.evaluate(async () => { const { state: s } = await import('/player.js'); return { far: s.far?.link, title: s.track?.title, index: s.index, pos: s.pos, playing: s.playing } })
    const times = async () => (await pc('/api/rows?ids=' + ids.join(','))).map(t => t.plays).join(), before = await times(), left = (await q()).now
    ok('還沒選播放機', (await pc('/api/outputs')).device !== device); await pick(`移到 ${far.name}`)
    await until('移到播放機後接著播', async () => { const n = await far.now(), z = (await pc('/api/zones'))[0]; return n.playing && n.seconds >= Math.floor(left) && n.seconds < left + 12 && z.far === far.name && z.track?.title === '曲2' && z.playing })
    await until('手機停下來', async () => { const s = await q(); return s.silent && !s.ids.length }); await until('手機上看得到播放機在播', async () => { const s = await shows(); return s.far === 'on' && s.title === '曲2' && s.playing && s.pos >= left - 1 }); await shot('player')
    ok('次數沒有多算', await times() === before)
    line(false); await sleep(2500); await pc('/api/do/next', {}); line(true); await until('手機重連後畫面跟上', async () => { const s = await shows(); return s.far === 'on' && s.title === '曲3' && s.playing }, 45)
    await page.getByRole('button', { name: '播放位置' }).click(); await page.getByRole('menuitem', { name: `● ${far.name}` }).waitFor(); ok('選單說現在在哪裡', !(await page.getByRole('menuitem').allTextContents()).some(t => t === '● 電腦' || t.startsWith('● 電腦'))); await page.keyboard.press('Escape'); await page.evaluate(() => document.getElementById('pop').hidden = true)
    far.say('refuse 6'); await until('手機上說播放機斷線了', async () => await page.locator('#far').isVisible() && (await page.locator('#far').textContent()).includes(`${far.name} 斷線了`), 15); await shot('player-lost'); await until('接回來就收起來', async () => !await page.locator('#far').isVisible(), 30)
    await act('goto', { index: 1 }); await until('從手機換歌', async () => { const n = await far.now(); return n.playing && n.uri.includes(`/${ids[1]}.`) }); await act('volume', { to: 30 }); await until('從手機調音量', async () => (await far.now()).volume === 30)
    await act('seek', { to: 13 }); await until('從手機拉進度', async () => { const n = await far.now(); return n.seconds >= 13 && n.seconds < 25 })
    await pick('移到這支手機'); await until('從播放機移回手機', () => running('曲2', 13)); await until('播放機停下來', async () => !(await far.now()).playing); ok('輸出還是播放機，電腦沒有出聲', (await pc('/api/zones'))[0].count === 0 && (await pc('/api/outputs')).device === device)
    await pc('/api/do/output', { device: 'auto' }); far.stop()
  }

  // 上一首「開始播了」的通知，在換歌之後才到
  await act('goto', { index: 0 }); await until('先播一首', () => running('曲1', .3))
  await page.evaluate(async () => { const { act } = await import('/ui.js'), e = await import('/phone-engine.js'), stop = e.player.pause; e.player.pause = function () { stop.call(this); e.player.pause = stop; this.dispatchEvent(new Event('playing')) }; await act('goto', { index: 2 }) })
  await until('連續換歌不會停住', () => running('曲3', .3), 8)

  // 改錯佇列時復原；電腦的佇列不能被動到
  const pcq = () => pc('/api/queue'), theirs = JSON.stringify(await pcq()), size = async () => (await q()).ids.length, was = await size()
  await act('add', { ids: [ids[0]] }); const mid = (await q()).now
  await act('undo'); await until('復原加入，不打斷正在播的', async () => { const s = await running('曲3', mid); return s && s.ids.length === was }, 5)
  await act('seek', { to: 12 }); await until('先跳到中間', () => running('曲3', 12.3))
  await page.evaluate(async () => (await import('/player.js')).clearQueue()); await until('清空', async () => await size() === 0)
  await page.locator('#toast').getByRole('button', { name: '復原' }).click()
  await until('清空後復原，從原來的地方接著播', async () => { const s = await running('曲3', 12); return s && s.now < 20 && s.ids.length === was })
  ok('不認識的動作不會送給電腦', await act('switch', { id: 1 }) === false)
  await act('undo'); await act('undo'); ok('電腦的佇列沒有變', JSON.stringify(await pcq()) === theirs)

  // 斷線
  await page.evaluate(async () => { const e = await import('/phone-engine.js'); e.prefs.cell = 'original' })
  slow = 150e3
  await act('play', { ids: [long] })
  await until('播長的', () => running(LONG, 2), 40)
  ok('選原始就送原檔', !(await q()).format.converted)
  line(false)
  const stuck = await until('斷線後放完緩衝就停住', async () => { const a = await q(); await sleep(1200); const b = await q(); return b.playing && Math.abs(a.now - b.now) < .05 ? b : null }, 90)
  line(true); slow = 0
  const again = await until('連回來從原位置接回', () => running(LONG, stuck.pos + 1), 60)
  ok('沒有跳過也沒有重頭', again.now < stuck.pos + 8)

  // 背景回來：定時器停過，畫面照聲音的位置
  await page.evaluate(() => dispatchEvent(new Event('visibilitychange'))); await sleep(500)
  const back = await q(); ok('回到前景後位置一致', Math.abs(back.pos - back.now) < 1.5)

  }

  async function following() {
  const list = await pc('/api/tracks?limit=10'), id = n => list.find(t => t.title === n).id, like = (n, on = true) => pc('/api/do/like', { id: id(n), on })
  const has = () => page.evaluate(async () => { const s = await import('/phone-store.js'); return { done: [...s.songs.values()].filter(x => x.state === 'done').map(x => x.track.title).sort().join(), auto: [...s.songs.values()].filter(x => x.auto && x.state === 'done').length, used: s.used(), all: s.songs.size } })
  const again = () => page.evaluate(() => dispatchEvent(new Event('visibilitychange')))
  const only = (what, want, s = 30) => until(what, async () => (await has()).done === want, s)
  await until('Service Worker 就緒', () => page.evaluate(async () => !!(await navigator.serviceWorker?.getRegistration())?.active))
  await page.evaluate(() => import('/phone-engine.js').then(e => { e.prefs.save = 'high' }))
  await like('曲1'); await like('曲2'); await again(); await sleep(2500)
  ok('預設不會自動下載', (await has()).all === 0)
  await page.locator('#nav a[href="#/downloads"]').click()
  const mix = (await pc('/api/pl', { name: '通勤', add: { ids: [id('曲2'), id('曲3')] } })).id
  const refill = async (...names) => { await pc('/api/pl/' + mix, { remove: (await pc('/api/pl/' + mix)).items }); await pc('/api/pl/' + mix, { add: { ids: names.map(id) }, dup: 'all' }) }
  await page.getByRole('button', { name: '自動下載' }).click()
  await page.getByRole('checkbox', { name: '最愛' }).check(); await page.getByRole('checkbox', { name: '通勤' }).waitFor(); await shot('auto')
  await sleep(4000); ok('在外面不下載', (await has()).done === '' && !asked.some(u => u.startsWith('/stream/')))
  near = true; await page.getByRole('dialog').getByRole('button', { name: '關閉' }).click(); await sleep(200)
  await page.evaluate(() => { Date.now = (f => () => f() + 60000)(Date.now) }); await again()
  await only('回到同一個網路就下載最愛', '曲1,曲2')
  await page.getByRole('button', { name: '自動下載' }).click(); await page.getByRole('checkbox', { name: '通勤' }).check(); await page.getByRole('dialog').getByRole('button', { name: '關閉' }).click()
  await only('加上播放清單', '曲1,曲2,曲3')
  await like('曲1', false); await again(); await only('取消最愛後清掉', '曲2,曲3')
  await refill('曲2', '曲4'); await again(); await only('清單換了歌跟著換', '曲2,曲4')

  // 自己下載的不歸自動管；自己刪掉的不會再回來
  await page.evaluate(async i => { const s = await import('/phone-store.js'), e = await import('/phone-engine.js'); await s.add(i, 'high'); s.work(e.able, () => {}) }, [id('曲1'), id('曲4')])
  await only('另外手動下載', '曲1,曲2,曲4')
  await refill('曲2', '曲3'); await again(); await only('手動下載的不會被清掉', '曲1,曲2,曲3,曲4')
  await page.evaluate(() => { location.hash = '#/tracks' }); await page.locator('.row', { hasText: '曲3' }).getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '刪除下載' }).click()
  await only('自己刪掉一首', '曲1,曲2,曲4'); await again(); await sleep(3000); ok('刪掉的不會自動回來', (await has()).done === '曲1,曲2,曲4')

  // 空間：曲2 約 1.6 MB，長曲要 16 MB
  await like(LONG); await page.evaluate(() => { const a = JSON.parse(localStorage.phoneAuto); a.room = .005; localStorage.phoneAuto = JSON.stringify(a) }); await page.reload(); await page.waitForSelector('#bar .pp')
  await page.evaluate(() => import('/phone-engine.js').then(e => { e.prefs.save = 'high' })); await sleep(5000)
  const tight = await has(); ok('放不下的不下載', !tight.done.includes(LONG) && tight.used < 7e6)
  const gone = await page.evaluate(async () => { const s = await import('/phone-store.js'); return s.left().length }); ok('不會一直重試', gone === 0)
  // 估 49 MB、實際 70 MB：開始下載才知道放不下
  await page.evaluate(() => { const a = JSON.parse(localStorage.phoneAuto); a.room = .06; localStorage.phoneAuto = JSON.stringify(a); localStorage.phoneSound = JSON.stringify({ save: 'original' }) }); const m = asked.length
  await page.reload(); await page.waitForSelector('#bar .pp')
  const big = () => page.evaluate(async i => { const x = (await import('/phone-store.js')).song(i); return x?.state === 'skip' && x.size > 6e7 && !x.got }, long)
  await until('實際太大就不存', big); await again(); await sleep(3000); await again(); await sleep(2500)
  ok('記得大小，不會反覆下載', await big() && asked.slice(m).filter(u => u.startsWith('/stream/')).length <= 2)

  // 網路換到外面：抓到一半要停，回來從原處接
  await page.evaluate(() => { const a = JSON.parse(localStorage.phoneAuto); a.room = 1; localStorage.phoneAuto = JSON.stringify(a); localStorage.phoneSound = '{}' }); slow = 4e6
  await page.reload(); await page.waitForSelector('#bar .pp')
  const part = () => page.evaluate(async i => { const x = (await import('/phone-store.js')).song(i); return x ? { state: x.state, got: x.got, size: x.size } : null }, long)
  await until('空間夠了就下載', async () => (await part())?.got > 0, 40); near = false
  await page.evaluate(() => { Date.now = (f => () => f() + 60000)(Date.now) })
  const stopped = await until('離開 Wi-Fi 就停', async () => { const a = await part(); await sleep(2500); const b = await part(); return a.state === 'want' && b.got === a.got ? b : null }, 40)
  ok('停在中間', stopped.got < stopped.size); slow = 0; near = true
  await page.evaluate(() => { Date.now = (f => () => f() + 60000)(Date.now) }); const n = asked.length; await again()
  await until('回來從原處接完', async () => (await part())?.state === 'done', 40); ok('沒有重頭抓', asked.slice(n).filter(u => u.startsWith('/stream/')).length <= Math.ceil((stopped.size - stopped.got) / (4 << 20)) + 2)

  // 智慧清單打開之後可能變了，點到的那首已經不在裡面，仍然要播
  await act('play', { list: mix, start: id('曲4') }); await until('點到的歌不在清單裡了也會播', async () => { const s = await running('曲4'); return s && s.ids.length === 3 && s.index === 0 }); await act('clear')
  // 電腦暫時拿不到清單時什麼都不刪
  const full = (await has()).done; lost = true; await again(); await sleep(3000); ok('讀不到清單時不清理', (await has()).done === full)
  lost = false; await pc('/api/pl/' + mix, { delete: true }); await like(LONG, false); await like('曲2', false); await again(); await only('清單刪除後只剩手動的', '曲1,曲4')

  // 每日推薦
  const day = async (...names) => { batch = names.length ? await pc('/api/rows?ids=' + names.map(id)) : [] }, picks = page.locator('.row.pack', { hasText: '每日推薦' })
  const later = () => page.evaluate(() => { Date.now = (f => () => f() + 60000)(Date.now) }), done = async () => (await has()).done
  const turn = async on => { await page.getByRole('button', { name: '自動下載' }).click(); const c = page.getByRole('checkbox', { name: '每日推薦' }); ok(`每日推薦原本是${on ? '關' : '開'}的`, await c.isChecked() !== on); await c.setChecked(on); if (on) { await sleep(400); await shot('auto-daily') }; await page.getByRole('dialog').getByRole('button', { name: '關閉' }).click() }
  await day('曲3', '曲2', '曲4'); await again(); await sleep(3000); ok('沒有打開就不抓每日推薦', await done() === '曲1,曲4')
  await page.evaluate(() => { location.hash = '#/downloads' }); await turn(true); await only('打開後抓到今天的', '曲1,曲2,曲3,曲4')
  await page.getByRole('button', { name: '播放清單', exact: true }).last().click(); await picks.waitFor()
  // 離線：整批播得出來；日期換了也留著
  line(false); await page.reload(); await picks.waitFor({ timeout: 30000 }); await shot('daily-offline'); await picks.locator('a').click()
  await until('離線打得開今天這一批，順序一樣', async () => (await page.locator('#main .row .t').allTextContents()).join() === '曲3,曲2,曲4'); await shot('daily-songs')
  await page.locator('#main .acts').getByRole('button', { name: '播放', exact: true }).click(); await until('離線整批播放', async () => { const s = await running('曲3', .5); return s?.ids.length === 3 && s.format.saved })
  await day('曲1'); await later(); await again(); await sleep(3000); ok('連不上時昨天的留著', await done() === '曲1,曲2,曲3,曲4')
  // 連上了但不能下載：換掉就什麼都沒得聽
  near = false; line(true); await page.goto(`https://${HOST}/#/downloads`); await until('連回來', () => page.locator('.lost').isHidden()); await later(); await again(); await sleep(4000)
  ok('在外面抓不了今天的，昨天的留著', await done() === '曲1,曲2,曲3,曲4' && await picks.count() === 1)
  near = true; lost = true; await later(); await again(); await sleep(3500); ok('讀不到每日推薦時不清理', await done() === '曲1,曲2,曲3,曲4')
  lost = false; await day(); await again(); await sleep(3500); ok('今天沒有推薦時昨天的留著', await done() === '曲1,曲2,曲3,曲4')
  // 換一批：曲3 正在播，曲4 是手動下載的，曲1 今天也有
  await day('曲1'); await again(); await only('換日後昨天的清掉，正在播的與手動的留著', '曲1,曲3,曲4')
  await act('clear'); await again(); await only('播完才清', '曲1,曲4')
  await day('曲2', '曲3'); await again(); await only('隔天的也抓', '曲1,曲2,曲3,曲4'); await like('曲2'); await day('曲1'); await again(); await only('最愛的不跟著清', '曲1,曲2,曲4')
  await until('清單裡是今天的', async () => /1 首/.test(await picks.textContent()))
  // 空間不夠：每日推薦先拿四分之一，再來是最愛，有剩才補其他的
  await like('曲2', false); await day(); batch = null; await turn(false); await only('關掉後清掉', '曲1,曲4'); await until('關掉後清單也不見', async () => await picks.count() === 0, 5)
  const fit = (room, ids, first) => page.evaluate(async ([room, ids, first]) => { const s = await import('/phone-store.js'); await s.follow(ids, room, 'high', [], first); const l = s.left().map(x => x.track.title); s.halt(); await s.follow([], room, 'high'); return l.join() }, [room, ids.map(id), first.map(id)])
  ok('最愛很多時，每日推薦還是有四分之一', await fit(6.5e6, ['曲2', LONG], ['曲3']) === '曲3,曲2'); ok('每日推薦最多先拿四分之一', await fit(4e6, ['曲2'], ['曲3', LONG]) === '曲2,曲3')
  }

  /** 0.7.0 下載的歌換成新版後都還在；斷線時找得到歌、看得到歌詞；改過的會更新。 */
  async function away() {
  const get = f => page.evaluate(f), id = async n => (await pc('/api/tracks?limit=10')).find(t => t.title === n).id
  const all = () => get(async () => { const s = await import('/phone-store.js'); return [...s.songs.values()].sort((a, b) => a.key < b.key ? -1 : 1).map(x => ({ key: x.key, id: x.id, title: x.track.title, state: x.state, got: x.got, size: x.size, stamp: x.stamp, text: x.text })) })
  const same = l => l.map(x => [x.key, x.id, x.title, x.state, x.got, x.size].join()).join('\n')
  const bases = () => get(async () => (await indexedDB.databases()).map(d => d.name + d.version).sort().join())
  const open = async (at, sel) => { await page.evaluate(h => { for (const x of document.getElementById('main').children) x.dataset.old = 1; location.hash = h }, at); await page.waitForFunction(sel => document.querySelector(sel) && !document.querySelector('#main > [data-old]'), sel) }
  const titles = () => page.locator('#main .row .t').allTextContents()
  const seek = async (q, ...want) => { await page.locator('#search').fill(q); await until(`搜尋「${q}」`, async () => { const t = [...await titles(), ...await page.locator('#main .card .title').allTextContents(), ...await page.locator('#main .bust span').allTextContents()]; return want.every(w => t.includes(w)) && (await get(() => decodeURIComponent(location.hash))) === '#/search/' + q }, 8) }

  // 用 0.7.0 的網頁下載六首
  old = true; await page.reload(); await page.waitForSelector('#bar .pp'); await until('Service Worker 就緒', () => page.evaluate(async () => !!(await navigator.serviceWorker?.getRegistration())?.active))
  ok('現在是 0.7.0 的網頁', await get(async () => !('tend' in await import('/phone-store.js'))))
  const six = [], NAMES = ['曲1', '曲2', '曲3', '曲4', 'サーチライト', '夜の Étude']; for (const n of NAMES) six.push(await id(n))
  await page.evaluate(async i => { const s = await import('/phone-store.js'), e = await import('/phone-engine.js'); await s.add(i, 'high'); s.work(e.able, () => {}) }, six)
  await until('舊版下載六首', async () => (await all()).filter(x => x.state === 'done').length === 6, 90)
  const had = await all(); ok('舊版只有一個資料庫', await bases() === 'rondo-phone1' && had.every(x => !x.stamp))

  // 換成新版，但新的資料庫開不起來
  await page.addInitScript(() => { const f = IDBFactory.prototype.open; IDBFactory.prototype.open = function (n, v) { if (n === 'rondo-words' && localStorage.broken) throw new DOMException('開不起來', 'UnknownError'); return f.call(this, n, v) } })
  await get(() => localStorage.setItem('broken', '1')); old = false; const n = asked.length
  const reload = async () => { await page.reload(); await page.waitForSelector('#bar .pp'); await until('準備好', () => get(async () => (await import('/phone-store.js')).songs.size > 0)) }
  /** 重開並等它自己對完一輪，之後手動對的才不會混在一起。 */
  const settled = async () => { const m = asked.length; await reload(); await until('對完一輪', () => asked.slice(m).includes('/api/offline')); await get(async () => { await (await import('/phone-store.js')).tend(() => true) }) }
  await reload(); ok('換成新版', await get(async () => 'tend' in await import('/phone-store.js')))
  await sleep(3000); ok('補資料失敗時，下載的一首不少', same(await all()) === same(had) && await bases() === 'rondo-phone1')
  await act('play', { ids: [six[1]] }); await until('舊的下載照樣能播', async () => (await running('曲2', .5))?.format.saved); await act('clear')
  // 補到一半斷掉
  await get(() => localStorage.removeItem('broken')); let cut = 0; await page.route('**/api/offline', r => { cut++; return r.abort() })
  await reload(); await until('補到一半斷線', () => cut > 0); await sleep(500); ok('斷掉也一首不少', same(await all()) === same(had)); await page.unroute('**/api/offline')
  await reload(); await until('連上後在背景補齊', async () => (await all()).every(x => x.stamp) && (await all()).find(x => x.title === '曲1').text > 0)
  ok('一首不少，音檔沒有重抓', same(await all()) === same(had) && !asked.slice(n).some(u => u.startsWith('/stream/')) && await bases() === 'rondo-phone1,rondo-words1')
  ok('歌詞算進占用的空間', await get(async () => { const s = await import('/phone-store.js'), l = [...s.songs.values()]; return s.used() === l.reduce((n, x) => n + x.got + (x.text || 0), 0) && l.some(x => x.text) }))
  const quiet = asked.length; await get(() => dispatchEvent(new Event('visibilitychange'))); await sleep(2500); ok('沒有變就不一直問', asked.slice(quiet).filter(u => u === '/api/offline').length === 0)

  // 播放中頻寬不夠時先讓開
  ok('播放卡住時不補資料', await get(async () => { const s = await import('/phone-store.js'); let ok = false; s.tend(() => ok).then(() => { window.tended = true }); await new Promise(r => setTimeout(r, 1500)); const was = !window.tended; ok = true; return was })); await until('讓出來後接著補', () => get(() => window.tended))

  // 電腦上改了曲名與歌詞
  await pc('/api/edit', { kind: 'track', ids: [six[2]], set: { title: '改名後' } }); writeFileSync(join(dir, 'music', '1.lrc'), '[00:01.00]新的第一行\n[00:03.00]新的第二行\n[00:06.00]第三行\n[00:30.00]最後')
  await until('改了曲名，手機跟著改', async () => (await all()).some(x => x.title === '改名後'))
  late = true; const p = asked.length; await pc('/api/edit', { kind: 'track', ids: [six[3]], set: { title: '改一次' } }); await until('正在對', () => asked.slice(p).includes('/api/offline')); await sleep(1000)
  await pc('/api/edit', { kind: 'track', ids: [six[3]], set: { title: '改兩次' } }); await until('對到一半又改，最後還是對的', async () => (await all()).some(x => x.title === '改兩次')); late = false; await reload()
  await until('改了歌詞，手機跟著改', () => get(async () => { const s = await import('/phone-store.js'), k = [...s.songs.values()].find(x => x.track.title === '曲1').key; return (await s.words(k))?.lines[0][1] === '新的第一行' }))

  // 電腦重建資料庫後編號會變：照代號對回來，不當成別的歌
  await get(() => new Promise(ok => { const r = indexedDB.open('rondo-phone'); r.onsuccess = () => { const t = r.result.transaction('songs', 'readwrite'), s = t.objectStore('songs'); s.getAll().onsuccess = e => e.target.result.forEach((x, i) => s.put({ ...x, id: 900 + i, track: { ...x.track, id: 900 + i } })); t.oncomplete = ok } }))
  await reload(); await until('編號變了也對得上', async () => { const l = await all(); return l.length === 6 && l.every(x => six.includes(x.id) && x.stamp && x.state === 'done') }); ok('曲目的編號也跟著改', await get(async () => [...(await import('/phone-store.js')).songs.values()].every(x => x.track.id === x.id)))

  await settled()
  // 空間不足：歌一首都不動
  await page.evaluate(() => { navigator.storage.estimate = async () => ({ quota: 1e6, usage: 1e6 }) }); const full = await all()
  ok('空間不足時不存，也不弄丟', await get(async () => { const s = await import('/phone-store.js'); for (const x of s.songs.values()) x.stamp = ''; return await s.tend(() => true) === null }) && same(await all()) === same(full)); await settled()
  await page.evaluate(() => { const f = IDBObjectStore.prototype.put; IDBObjectStore.prototype.put = function (...a) { if (this.name === 'words') throw new DOMException('滿了', 'QuotaExceededError'); return f.apply(this, a) } })
  ok('寫到一半滿了也一樣', await get(async () => { const s = await import('/phone-store.js'); for (const x of s.songs.values()) x.stamp = ''; return await s.tend(() => true) === null }) && same(await all()) === same(full)); await settled()
  // 自動下載的上限：放不下的歌詞不存，不會因此清掉歌
  const tight = await get(async () => { const s = await import('/phone-store.js'), l = [...s.songs.values()]; for (const x of l) { x.auto = true; x.stamp = ''; x.text = 0 } const room = l.reduce((n, x) => n + x.got, 0) + 10; await s.tend(() => true, room); const a = [s.used() <= room, l.every(x => x.state === 'done'), l.some(x => x.tight)]; await s.tend(() => true, 1e9); return [...a, l.some(x => x.text), !l.some(x => x.tight)].join() })
  ok('歌詞不會超過上限，有空間再補 ' + tight, tight === 'true,true,true,true,true')
  // 改回手動下載的，不然沒有開自動下載時，過一下就會照規則清掉
  await get(async () => { const s = await import('/phone-store.js'); for (const x of s.songs.values()) { x.auto = false; x.stamp = '' } await s.tend(() => true) }); await settled(); ok('都還在', (await all()).length === 6)

  // 電腦算好的波形跟著下載；斷線時也看得到
  for (const i of six) await until('電腦算好波形', async () => (await pc('/api/wave/' + i)).wave, 20)
  await settled(); ok('下載的歌帶著波形', await get(async () => [...(await import('/phone-store.js')).songs.values()].every(x => x.wave?.length > 1000)))

  // 斷線：開著的頁面自己換成手機裡的
  await open('#/albums', '#main .card, #main .book'); const cards = () => page.locator('#main .card .title').allTextContents(); await until('連著時是電腦的清單', async () => (await cards()).length === 3 && (await cards()).includes('music'))
  await until('離線要用的檔案都存好', () => get(async () => !!await (await caches.open('rondo-shell')).match('/phone-library.js') && !!await (await caches.open('rondo-shell')).match('/phone-find.js')))
  line(false)
  await until('斷線後專輯頁只剩下載的', async () => (await cards()).length === 2 && !(await cards()).includes('music'), 30); await shot('offline-albums')
  await page.locator('#main a.title', { hasText: '測試專輯' }).click(); await until('專輯點得進去', async () => (await titles()).join() === '曲1,曲2,改名後,改兩次'); await shot('offline-album')
  await page.locator('.side .btn.main').click(); await until('離線播整張', async () => await running('曲1', 1.2) && (await q()).ids.length === 4)
  await page.getByRole('button', { name: '播放畫面' }).click(); await until('離線有波形', () => page.locator('.track.has').count())
  await until('離線看得到歌詞', async () => (await page.locator('#now .words button').allTextContents()).join() === '新的第一行,新的第二行,第三行,最後'); await page.getByRole('button', { name: '歌詞', exact: true }).click(); await until('歌詞畫面打得開', () => page.locator('#now .words button').first().isVisible()); await shot('offline-words')
  await until('歌詞跟著播放', async () => await page.locator('#now .words .on').textContent().catch(() => '') === '新的第二行'); await act('seek', { to: 31 }); await until('跳轉也跟上', async () => await page.locator('#now .words .on').textContent() === '最後')
  await page.getByRole('button', { name: '關閉播放畫面' }).click(); await act('toggle')
  await seek('ｻｰﾁﾗｲﾄ', 'サーチライト'); await shot('offline-search')
  await page.evaluate(() => { location.hash = '#/works' }); await sleep(1500); ok('斷線時打開作品頁，不會列出別的東西', !await page.locator('#main .cards > *, #main .grid > *, #main .bust').count())
  await seek('さーちらいと', 'サーチライト'); await seek('sachiraito', 'サーチライト'); await seek('ETUDE', '夜の Étude'); await seek('b面c', 'Ｂ面 Ｃollection'); await seek('沢城遙', '澤城 遙', 'サーチライト', '夜の Étude'); await seek('サーチ 沢城', 'サーチライト'); await seek('改名後', '改名後'); await seek('サーチナイト', 'サーチライト')
  await page.locator('#search').fill('長曲'); await until('沒有下載的找不到', async () => (await page.locator('#main .empty').textContent().catch(() => '')).includes('找不到「長曲」'))
  await page.locator('#search').fill('澤城'); await page.locator('#main .bust').first().click(); await until('人物點得進去', async () => (await titles()).join() === 'サーチライト,夜の Étude'); await shot('offline-person')
  await page.locator('.person .btn.main').click(); await until('離線播這個人的歌', async () => await running('サーチライト', .3) && (await q()).ids.length === 2); await act('toggle')
  await open('#/people', '#main .human'); await page.locator('.tabs button', { hasText: '作曲' }).click(); await until('人物照角色分', async () => (await page.locator('#main .human .name').allTextContents()).sort().join() === ['作曲家', '別の人'].sort().join())
  await open('#/tracks', '#main .row'); await until('曲目只有下載的', async () => (await titles()).length === 6)
  // 其他大小的螢幕
  for (const [w, h, name] of [[844, 390, 'wide'], [1440, 900, 'desk']]) {
    await page.setViewportSize({ width: w, height: h })
    for (const at of ['albums', 'people', 'search/' + encodeURIComponent('曲')]) { await open('#/' + at, '#main :is(.card, .human, .row)'); await sleep(200); ok(`${w}×${h} 沒有超出畫面：${decodeURIComponent(at)}`, await get(() => document.documentElement.scrollWidth <= innerWidth)); await shot(`offline-${name}-${at.split('/')[0]}`) }
  }
  await page.setViewportSize({ width: 390, height: 844 }); await open('#/albums', '#main .card')
  line(true); await until('恢復後自動換回電腦的清單', async () => (await cards()).length === 3, 45)
  await open('#/home', '#main .card'); const home = await page.locator('#main').innerText()
  line(false); await sleep(4000); ok('斷線時正在看的首頁還在', await page.locator('#main').innerText() === home)
  await open('#/albums', '#main .card'); ok('離開首頁後是手機裡的', (await cards()).length === 2); line(true); await until('再恢復一次', async () => (await cards()).length === 3, 45)
  ok('全程沒有重新下載', !asked.slice(n).some(u => u.startsWith('/stream/')))

  // 新下載的當下就有歌詞；刪掉的一起清掉
  await page.evaluate(async i => { const s = await import('/phone-store.js'), k = s.song(i).key; await s.remove([k]); window.gone = k }, six[0]); await until('刪掉時歌詞也刪掉', () => get(async () => await (await import('/phone-store.js')).words(window.gone) === undefined))
  await page.evaluate(async i => { const s = await import('/phone-store.js'), e = await import('/phone-engine.js'); await s.add([i], 'high'); s.work(e.able, () => {}) }, six[0]); await until('下載時一起存歌詞', async () => (await all()).find(x => x.title === '曲1')?.text > 0, 40)
  line(false); await page.reload(); await until('離線打開', async () => (await titles()).length === 6, 30); await seek('ｻｰﾁﾗｲﾄ', 'サーチライト')
  // 語言：沒有用過的也已經存在手機裡；離線重開還是選的那一種，搜尋照舊
  { const first = () => page.locator('#nav a').first().textContent(); for (const [lang, word] of [['en', 'Home'], ['ja', 'ホーム']]) { await page.evaluate(l => T.use(l), lang); ok(`離線換成 ${lang}`, await first() === word) } await page.reload(); await until('離線重開還是日文', async () => await first() === 'ホーム' && (await titles()).length > 0, 30); await seek('ｻｰﾁﾗｲﾄ', 'サーチライト'); await page.evaluate(() => T.use('zh-Hant')); ok('離線換回繁體中文', await first() === '首頁') }
  await many(); line(true)
  }
  /** 自製的兩千首直接放進手機的資料庫，量離線搜尋。 */
  async function many() {
  const get = f => page.evaluate(f)
  await page.evaluate(async () => {
    const db = await new Promise(ok => { const r = indexedDB.open('rondo-phone'); r.onsuccess = () => ok(r.result) }), t = db.transaction('songs', 'readwrite'), s = t.objectStore('songs')
    const A = ['夜空', '星屑', 'サクラ', '恋する', 'Midnight', '約束の', 'きらめき', '永遠', 'ヴァイオレット', '東京'], B = ['メロディ', 'ロード', '物語', 'Dreamer', 'の歌', 'シンフォニー', '戦記', 'ラブレター'], P = i => ({ id: 1000 + i, name: `${['澤城', '佐藤', '高橋', 'Yuki ', '水瀬'][i % 5]}${['遙', '花子', 'みゆき', 'Kaji', '一郎'][i % 7 % 5]}${i}` })
    for (let i = 0; i < 2000; i++) {
      const al = i / 12 | 0, p = P(al % 90), c = P(90 + i % 160), id = 1e6 + i, title = `${A[i % 10]}${B[i % 8]} ${i}`, album = `${A[al % 10]}コレクション Vol.${al}`
      const track = { id, title, artist: p.name, disc: 1, no: i % 12 + 1, dur: 240, rate: 44100, bits: 16, ext: 'flac', album_id: 5000 + al, album, cover: null, liked: i % 9 ? 0 : 1, plays: i % 5, credits: [{ role: 'artist', ...p, char_id: null, char: null }, { role: 'composer', ...c, char_id: null, char: null }, { role: 'lyricist', ...P(250 + i % 60), char_id: null, char: null }] }
      s.put({ key: 'x' + i, id, track, state: 'done', quality: 'high', at: 1e12 + i, order: 1e12 + i, got: 9e6, size: 9e6, stamp: 'a.b', text: 0, read: { t: ['yozorameroday' + i], a: [], p: { [p.id]: ['sawasiroharuka' + al] } } })
    }
    await new Promise(ok => { t.oncomplete = ok })
  })
  await page.reload(); await until('兩千首離線打開', () => get(async () => (await import('/phone-store.js')).songs.size > 2000), 30); await page.locator('#main .row').first().waitFor()
  const m = await get(async () => {
    const lib = await import('/phone-library.js'), out = [], draw = [], ui = await import('/ui.js'), { pages } = await import('/pages.js'), main = document.getElementById('main')
    let t = performance.now(); lib.stale(); lib.ready(); const build = performance.now() - t
    for (const word of ['ヴァイオレット物語', '澤城', 'midnight dreamer', 'yozora', '東京 佐藤', 'まったくない言葉', 'さくら', 'vol.12', '星屑ロオド']) for (let i = 1; i <= word.length; i++) {
      const u = word.slice(0, i); t = performance.now(); await ui.get('/api/search?q=' + encodeURIComponent(u)); out.push([performance.now() - t, u])
      t = performance.now(); main.replaceChildren(...(await pages.search(encodeURIComponent(u))).flat(9).filter(Boolean)); main.getBoundingClientRect(); draw.push([performance.now() - t, u])
    }
    const top = l => { l.sort((a, b) => a[0] - b[0]); return { mid: +l[l.length >> 1][0].toFixed(1), most: +l.at(-1)[0].toFixed(1), at: l.at(-1)[1] } }
    const { songs } = await import('/phone-store.js'), row = [...songs.values()].reduce((n, x) => n + new Blob([JSON.stringify(x)]).size, 0) / songs.size | 0
    return { row, build: +build.toFixed(1), n: out.length, find: top(out), page: top(draw) }
  })
  console.log('兩千首離線搜尋（毫秒；row 是每首的資料有幾位元組）', JSON.stringify(m)); ok('兩千首時每次輸入 100 毫秒內', m.page.most < 100 && m.find.most < 100)
  await page.locator('#search').fill('ヴァイオレット物語'); await until('找得到', async () => (await page.locator('#main .row .t').first().textContent().catch(() => '')) === await get(async () => (await (await import('/ui.js')).get('/api/search?q=ヴァイオレット物語')).tracks[0].title))
  }

  /** 整理清單與佇列：改名、拖曳、貼標籤。手指用 Chromium 的觸控模擬；WebKit 沒有，只送指標事件，不測捲動。 */
  async function sorting() {
  const cdp = process.env.ENGINE === 'chromium' ? await browser.newCDPSession(page) : null
  const finger = async (kind, x, y) => cdp ? cdp.send('Input.dispatchTouchEvent', { type: { down: 'touchStart', move: 'touchMove', up: 'touchEnd', cancel: 'touchCancel' }[kind], touchPoints: kind === 'down' || kind === 'move' ? [{ x, y }] : [] })
    : page.evaluate(([k, x, y]) => { const at = k === 'down' ? document.elementFromPoint(x, y) : window; at.dispatchEvent(new PointerEvent('pointer' + k, { pointerId: 9, isPrimary: true, pointerType: 'touch', clientX: x, clientY: y, bubbles: true, cancelable: true })) }, [kind, x, y])
  /** 按住、慢慢移過去；`hold` 是放開前要做的事。 */
  const slide = async ([x, y], [X, Y], hold, end = 'up') => { await finger('down', x, y); for (let i = 1; i <= 8; i++) { await finger('move', x + (X - x) * i / 8, y + (Y - y) * i / 8); await sleep(16) } await hold?.(); await finger(end, X, Y); await sleep(60) }
  const mid = async l => { const b = await l.boundingBox(); return [b.x + b.width / 2, b.y + b.height / 2] }
  const box = async l => { const b = await l.boundingBox(); return b.width >= 44 && b.height >= 44 }, inside = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth && document.getElementById('main').scrollWidth <= document.getElementById('main').clientWidth + 1)
  const all = (await pc('/api/tracks?limit=10')).filter(t => t.dur < 300).sort((a, b) => a.no - b.no).map(t => t.id)
  const list = (await pc('/api/pl', { name: '長清單', add: { ids: Array.from({ length: 60 }, (_, i) => all[i % 4]) } })).id, at = '/api/pl/' + list, view = () => pc(at), items = async () => (await view()).items, same = async want => (await items()).join() === want.join()
  const tag = (await pc('/api/tags', { name: '夜晚' })).id, first = await items(), shift = (l, i, to) => { const x = [...l], [it] = x.splice(i, 1); x.splice(to > i ? to - 1 : to, 0, it); return x }
  const open = async () => { await page.goto('about:blank'); await page.goto(`https://${HOST}/#/list/${list}`); await page.locator('#main .row .t').first().waitFor() }, more = () => page.locator('#main .acts').getByRole('button', { name: '更多' }).click(), item = name => page.getByRole('menuitem', { name, exact: true })
  const row = i => page.locator(`#main [data-i="${i}"]`), grip = i => row(i).locator('.grip'), back = () => page.locator('#toast').getByRole('button', { name: '復原' }).click(), top = sel => page.evaluate(s => document.querySelector(s).scrollTop, sel), said = t => until(`畫面說「${t}」`, async () => (await page.locator('#toast').textContent()).includes(t))
  const settled = () => sleep(500)

  await open(); await more(); ok('沒有開放時不能改名、換順序', await item('改名').count() === 0 && await item('換順序').count() === 0); await page.keyboard.press('Escape')
  await pc('/api/remote/allow', { id: phone, lists: true }); await until('清單權限馬上生效', () => page.evaluate(async () => (await import('/ui.js')).hook.lists())); await settled()
  await more(); ok('有權限也沒有刪除、條件與匯出', await item('刪除').count() + await item('條件').count() + await item('匯出 M3U8').count() === 0)
  await item('改名').click(); ok('改名的格子和按鈕夠大', await box(page.locator('dialog input')) && await box(page.locator('dialog').getByRole('button', { name: '儲存' }))); await page.locator('dialog input').fill('上班路上'); await page.locator('dialog').getByRole('button', { name: '儲存' }).click()
  await until('改名', async () => (await view()).name === '上班路上' && await page.locator('#main h1').textContent() === '上班路上'); await back(); await until('改名可以復原', async () => (await view()).name === '長清單')

  // 拖曳
  await more(); await item('換順序').click(); await grip(0).waitFor(); await settled(); await shot('sort')
  ok('把手至少 44 px，沒有超出畫面', await box(grip(0)) && await inside())
  let now = first
  await slide(await mid(grip(1)), [340, (await row(3).boundingBox()).y + 50], async () => { ok('拖曳時不會捲動', await top('#main') === 0); await shot('sort-drag') })
  now = shift(now, 1, 4); await until('拖到第四首後面', () => same(now)); ok('重複的歌移的是按住的那一項', now[3] === first[1]); await said('已換順序'); ok('復原夠大', await box(page.locator('#toast').getByRole('button', { name: '復原' }))); await back(); now = first; await until('換順序可以復原', () => same(now)); await settled()
  if (cdp) { await slide([150, 600], [150, 250]); await sleep(500); ok('在歌名上滑動只會捲', await top('#main') > 150 && await same(now)); await page.evaluate(() => { document.getElementById('main').scrollTop = 0 }); await sleep(300) }
  await slide(await mid(grip(2)), [340, (await row(4).boundingBox()).y + 50], null, 'cancel'); await settled(); ok('被系統打斷就不動', await same(now)); ok('線和浮起來的那一列都收掉', await page.locator('div.here:visible, .ghost').count() === 0)
  const y = (await page.locator('#bar').boundingBox()).y
  await slide(await mid(grip(0)), [340, y - 12], () => until('拖到邊緣自己捲到底', () => page.evaluate(() => { const m = document.getElementById('main'); return m.scrollTop + m.clientHeight >= m.scrollHeight - 2 })))
  await until('一次拖到很後面', async () => (await items()).indexOf(first[0]) > 50); now = await items(); ok('六十首一首不少', now.length === 60 && new Set(now).size === 60 && first.every(i => now.includes(i)))
  ok('其他的順序不變', now.filter(i => i !== first[0]).join() === first.slice(1).join()); await back(); await until('拖很遠也能復原', () => same(first)); now = first
  await page.evaluate(() => { document.getElementById('main').scrollTop = 0 }); await settled()

  // 不用拖的
  const tap = async (i, name) => { await grip(i).click(); await item(name).click() }
  await tap(1, '移到最前面'); now = shift(now, 1, 0); await until('移到最前面', () => same(now)); await settled()
  await tap(0, '下移'); now = shift(now, 0, 2); await until('下移', () => same(now)); await settled(); await tap(2, '上移'); now = shift(now, 2, 1); await until('上移', () => same(now)); await settled()
  await tap(0, '移到最後面'); now = shift(now, 0, 60); await until('移到最後面', () => same(now)); await settled()

  // 拖到一半電腦也改了同一份
  const here = await items(), song = here[1], next = here[4]
  await slide(await mid(grip(1)), [340, (await row(3).boundingBox()).y + 50], async () => { await pc(at, { remove: [here[0], here[2]] }); await pc(at, { add: { ids: [all[0]] }, dup: 'all' }); await pc(at, { move: [here[9]], before: here[5] }); await sleep(600) })
  await until('一首不丟，放在看到的那一首前面', async () => { const l = await items(); return l.length === 59 && new Set(l).size === 59 && l.indexOf(song) === l.indexOf(next) - 1 && l.indexOf(here[9]) === l.indexOf(here[5]) - 1 }); await settled()
  await until('放開後畫面換成新的', async () => (await page.locator('#main .count').first().textContent()).startsWith('59 首')); now = await items()
  await sleep(2500) // 拖曳時擋下來的重畫，最晚兩秒後才做

  // 離線：不動、不排隊
  line(false); await sleep(1500); await slide(await mid(grip(1)), [340, (await row(3).boundingBox()).y + 50]); await said('連不到電腦')
  await page.locator('#main .acts').getByRole('button', { name: '更多' }).click(); await item('改名').click(); await page.locator('dialog input').fill('離線改的'); await page.locator('dialog').getByRole('button', { name: '儲存' }).click(); await said('連不到電腦'); await page.keyboard.press('Escape')
  line(true); await until('重新連上', () => page.evaluate(async () => !(await import('/ui.js')).hook.why()), 45); await sleep(1500); ok('離線時按的不會之後才送', await same(now) && (await view()).name === '長清單')

  // 其他大小
  for (const [w, h, name] of [[844, 390, 'wide'], [320, 568, 'small'], [390, 844, 'tall']]) { await page.setViewportSize({ width: w, height: h }); await settled(); await page.evaluate(() => { document.getElementById('main').scrollTop = 0 }); ok(`${w}×${h} 沒有破版`, await inside() && await box(grip(0))); await shot('sort-' + name)
    if (w === 844) { await page.evaluate(() => { document.getElementById('main').scrollTop = 200 }); await sleep(300); const i = await page.evaluate(() => +[...document.querySelectorAll('#main [data-i]')].find(r => r.getBoundingClientRect().top > 90).dataset.i), was = await items(), p = await mid(grip(i)); await slide(p, [p[0], p[1] + 62]); await until('橫放也能拖', () => same(shift(was, i, i + 2))); await back(); await until('復原', () => same(was)); await settled() } }
  await page.getByRole('button', { name: '完成' }).click(); await until('排好之後把手收起來', async () => await page.locator('#main .grip').count() === 0)
  await row(0).getByRole('button', { name: '更多' }).click(); await item('移到最後面').click(); now = shift(now, 0, 59); await until('平常的選單也能移', () => same(now)); await settled()

  // 標籤
  const on = async () => { const t = await pc('/api/tags/' + tag); return [t.ids.length, t.albums.length, t.people.length].join() }, press = () => page.locator('dialog .pick button', { hasText: '夜晚' }).click(), close = () => page.locator('dialog').getByRole('button', { name: '關閉' }).click()
  await row(0).getByRole('button', { name: '更多' }).click(); await item('標籤').click(); await page.locator('dialog .pick').waitFor(); ok('標籤夠大', await box(page.locator('dialog .pick button').first())); ok('手機不能新增標籤', await page.locator('dialog').getByRole('button', { name: '新增' }).count() === 0); await shot('tag')
  await press(); await until('替歌貼標籤', async () => await on() === '1,0,0'); await back(); await until('貼標籤可以復原', async () => await on() === '0,0,0' && await page.locator('dialog .pick.on').count() === 0); await press(); await until('再貼一次', async () => await on() === '1,0,0'); await close()
  const t = (await pc('/api/rows?ids=' + all[0]))[0]
  await page.goto(`https://${HOST}/#/album/${t.album_id}`); await page.locator('.side').getByRole('button', { name: '更多' }).click(); await item('標籤').click(); await press(); await until('替專輯貼標籤', async () => await on() === '1,1,0'); await close(); await until('專輯頁看得到', () => page.locator('#main .chip', { hasText: '夜晚' }).isVisible())
  await page.goto(`https://${HOST}/#/person/${t.credits[0].id}`); await page.locator('.person .acts').getByRole('button', { name: '更多' }).click(); await item('標籤').click(); await press(); await until('替人物貼標籤', async () => await on() === '1,1,1'); await press(); await until('撕掉', async () => await on() === '1,1,0'); await close()
  await page.goto(`https://${HOST}/#/tag/${tag}`); await page.locator('#main .acts').first().getByRole('button', { name: '更多' }).click(); ok('標籤本身不能改名、刪除', await item('改名').count() + await item('刪除').count() === 0); await page.keyboard.press('Escape')
  await page.locator('#main .row').first().getByRole('button', { name: '更多' }).click(); await item('拿掉標籤').click(); await until('從標籤頁拿掉', async () => await on() === '0,1,0'); await back(); await until('也能復原', async () => await on() === '1,1,0')

  // 佇列：遙控電腦、在手機上播
  const show = async on => { if (await page.locator('#queue').isVisible() !== on) await page.locator('#bar').getByRole('button', { name: '播放佇列' }).click(); await sleep(400) }, qi = n => page.locator(`#queue .qi[data-n="${n}"]`), hold = n => qi(n).locator('.grip')
  const theirs = async () => (await pc('/api/queue')).tracks.map(t => t.id), mine = async () => (await q()).ids, six = [0, 1, 2, 3, 0, 1].map(i => all[i])
  for (const [where, ids] of [['電腦', theirs], ['手機', mine]]) {
    await page.locator('#bar').getByRole('button', { name: '播放位置' }).click(); await page.getByRole('menuitem', { name: where === '電腦' ? /^(● )?電腦$/ : /^(● )?這支手機$/ }).click(); const other = where === '電腦' ? mine : theirs, quiet = (await other()).join()
    await act('play', { ids: six }); await until(where + '：開始播', async () => (await ids()).join() === six.join()); await show(true); await qi(5).waitFor(); ok('佇列的按鈕夠大', await box(hold(2)) && await box(qi(2).locator('.x')) && await inside()); await shot('sort-queue')
    let want = shift(six, 4, 1); await slide(await mid(hold(4)), [320, (await qi(1).boundingBox()).y + 8]); await until(where + '：拖曳換順序', async () => (await ids()).join() === want.join()); await settled()
    await page.locator('#queue').getByRole('button', { name: '復原' }).click(); await until(where + '：可以復原', async () => (await ids()).join() === six.join()); await settled()
    await hold(3).click(); await item('下一首播放').click(); want = shift(six, 3, 1); await until(where + '：移到下一首', async () => (await ids()).join() === want.join()); await settled()
    await hold(0).click(); await item('移到最後面').click(); want = shift(want, 0, 6); await until(where + '：移到最後面', async () => (await ids()).join() === want.join()); await settled()
    ok(where + '：正在播的跟著走', await qi(5).evaluate(e => e.classList.contains('on')) && await page.evaluate(async () => (await import('/player.js')).state.index) === 5); ok('另一邊沒有動', (await other()).join() === quiet)
    // 長的：捲動不會拖到，拖到邊緣自己捲
    const long = Array.from({ length: 50 }, (_, i) => all[i % 4]); await act('play', { ids: long }); await until(where + '：長的佇列', async () => (await ids()).length === 50); await settled(); await show(true); await qi(10).waitFor(); await page.evaluate(() => { document.getElementById('queue').scrollTop = 0 })
    if (cdp) { await slide([150, 420], [150, 200]); await sleep(500); ok(where + '：滑動只會捲', await top('#queue') > 80 && (await ids()).join() === long.join()); await page.evaluate(() => { document.getElementById('queue').scrollTop = 0 }); await sleep(300) }
    const r = await page.locator('#queue').boundingBox(); await slide(await mid(hold(1)), [320, r.y + r.height - 8], () => until(where + '：自己捲到底', () => page.evaluate(() => { const m = document.getElementById('queue'); return m.scrollTop + m.clientHeight >= m.scrollHeight - 2 })))
    want = shift(long, 1, 50); await until(where + '：拖到最後', async () => (await ids()).join() === want.join()); await settled()
    if (where === '電腦') { line(false); await sleep(1200); await hold(40).scrollIntoViewIfNeeded(); await hold(40).click(); await item('上移').click(); await said('連不到電腦'); line(true); await until('重新連上', () => page.evaluate(async () => !(await import('/ui.js')).hook.why()), 45); await sleep(1500); ok('佇列也不會之後才送', (await ids()).join() === want.join()) }
    await page.setViewportSize({ width: 844, height: 390 }); await settled(); ok('橫放的佇列沒有破版', await inside() && await box(hold(30).or(hold(0)).first())); await shot('sort-queue-wide'); await page.setViewportSize({ width: 390, height: 844 }); await settled()
    await show(false)
  }
  await act('clear')
  // 收回之後
  await page.goto(`https://${HOST}/#/list/${list}`); await row(0).waitFor(); await more(); await item('換順序').click(); await grip(0).waitFor(); await pc('/api/remote/allow', { id: phone, lists: false }); await until('收回後把手馬上不見', async () => await page.locator('#main .grip').count() === 0)
  }

  async function saving() {
  await until('Service Worker 就緒', () => page.evaluate(async () => !!(await navigator.serviceWorker?.getRegistration())?.active))
  await page.evaluate(() => { location.hash = '#/albums' }); await page.locator('a.title', { hasText: '測試專輯' }).click()
  await page.locator('.side').getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '下載' }).click()
  const files = () => page.evaluate(async () => { const s = await import('/phone-store.js'); return { done: [...s.songs.values()].filter(x => x.state === 'done').length, want: s.left().length, used: s.used() } })
  await until('下載整張專輯', async () => (await files()).done === 4, 60)
  // 下載到一半取消：不能又從同一首重新開始
  slow = 2e6
  await page.evaluate(async id => { const s = await import('/phone-store.js'), e = await import('/phone-engine.js'); await s.add([id], 'original'); s.work(e.able, () => {}) }, long)
  await until('長曲下載到一半', () => page.evaluate(async id => { const s = await import('/phone-store.js'); return s.now()?.id === id && s.now().got > 0 }, long), 60)
  await page.evaluate(async () => (await import('/phone-store.js')).cancel())
  slow = 0; const asks = asked.length; await sleep(1500)
  ok('取消後馬上停', !asked.slice(asks).some(u => u.startsWith('/stream/')) && await page.evaluate(async id => { const s = await import('/phone-store.js'); return !s.now() && !s.song(id) }, long))
  await page.locator('#nav a[href="#/downloads"]').click(); await sleep(500)
  ok('列出下載的歌與占用空間', await page.locator('.row').count() === 4 && /MB/.test(await page.locator('.head .count').textContent()))
  await shot('downloads')
  // 依專輯看，離線也打得開
  await page.getByRole('button', { name: '專輯', exact: true }).last().click()
  await until('依專輯分組', async () => await page.locator('.row.pack').count() === 1 && /MB/.test(await page.locator('.row.pack .time').textContent())); await shot('downloads-albums')
  // 整份播放清單
  const at = n => page.evaluate(async n => [...(await import('/phone-store.js')).songs.values()].find(s => s.track.title === n)?.id, n), [n1, n2, n3] = [await at('曲1'), await at('曲2'), await at('曲3')]
  const mix = (await pc('/api/pl', { name: '通勤', add: { ids: [n3, n1, n3] } })).id, other = (await pc('/api/pl', { name: '另一份', add: { ids: [n1, n2] } })).id
  for (const l of [mix, other]) { await page.goto(`https://${HOST}/#/list/${l}`); await page.locator('#main .acts').getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '下載', exact: true }).click(); await sleep(800) }
  await page.locator('#nav a[href="#/downloads"]').click(); await page.getByRole('button', { name: '播放清單', exact: true }).last().click()
  await until('下載過的清單', async () => await page.locator('.row.pack').count() === 2); await shot('downloads-lists')
  await page.locator('.row.pack', { hasText: '通勤' }).locator('a').click()
  await until('照清單的順序，重複的也在', async () => (await page.locator('.row .t').allTextContents()).join() === '曲3,曲1,曲3')
  await page.locator('#nav a[href="#/downloads"]').click(); await page.locator('.row.pack', { hasText: '通勤' }).getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '刪除下載' }).click()
  await until('刪掉一份，別份也有的歌留著', async () => await page.evaluate(async () => [...(await import('/phone-store.js')).songs.values()].filter(s => s.state === 'done').map(s => s.track.title).sort().join()) === '曲1,曲2,曲4')
  // 清單的權限
  await page.goto(`https://${HOST}/#/list/${other}`); await page.locator('.row').first().getByRole('button', { name: '更多' }).click()
  ok('沒有開放時不能改清單', await page.getByRole('menuitem', { name: '從清單移除' }).count() === 0 && await page.getByRole('menuitem', { name: '加到播放清單' }).count() === 0); await page.keyboard.press('Escape')
  await pc('/api/remote/allow', { id: phone, lists: true }); await until('清單權限馬上生效', () => page.evaluate(async () => (await import('/ui.js')).hook.lists()))
  await page.locator('.row').nth(1).getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '從清單移除' }).click()
  await until('從手機拿掉一首', async () => (await pc('/api/pl/' + other)).ids.join() === String(n1))
  await page.locator('#toast').getByRole('button', { name: '復原' }).click(); await until('可以復原', async () => (await pc('/api/pl/' + other)).ids.length === 2)
  await page.locator('.row').first().getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '加到播放清單' }).click(); await page.getByRole('dialog').getByRole('button', { name: '通勤' }).click()
  await until('從手機加歌，重複的會先問', async () => /已經在/.test(await page.getByRole('dialog').textContent().catch(() => ''))); await page.getByRole('dialog').getByRole('button', { name: '取消' }).click()
  // 把刪掉的補回來，後面要用四首
  await page.evaluate(async i => { const s = await import('/phone-store.js'), e = await import('/phone-engine.js'); await s.add([i], e.prefs.save); s.work(e.able, () => {}) }, n3); await until('補回四首', async () => (await files()).done === 4, 40)
  await page.locator('#nav a[href="#/downloads"]').click(); await page.getByRole('button', { name: '曲目', exact: true }).last().click(); await until('換回曲目', async () => await page.locator('.row').count() === 4)
  await act('clear'); await sleep(1200)
  const plays = async () => { const t = await pc('/api/tracks?limit=10'); return Object.fromEntries(t.map(x => [x.title, x.plays])) }, before = await plays()
  await until('離線要用的檔案都存好', () => page.evaluate(async () => { const c = await caches.open('rondo-shell'); return !!await c.match('/') && !!await c.match('/phone-store.js') }))
  line(false)
  await page.reload()
  await until('離線打開直接看到下載的歌', async () => await page.locator('.row').count() === 4, 30)
  await until('說得出為什麼連不上', async () => /Tailscale 沒連線/.test(await page.locator('.lost').textContent())); await shot('lost')
  await page.getByRole('button', { name: '播放清單', exact: true }).last().click(); await page.locator('.row.pack', { hasText: '另一份' }).locator('a').click()
  await until('離線打得開下載過的清單', async () => (await page.locator('.row .t').allTextContents()).join() === '曲1,曲2')
  await page.locator('#nav a[href="#/downloads"]').click(); await page.getByRole('button', { name: '曲目', exact: true }).last().click()
  // 轉送還在，Rondo 沒開
  dead = true; line(true); await page.getByRole('button', { name: '重新檢查' }).click()
  await until('分得出是 Rondo 沒開', async () => /Rondo 或手機遙控沒有開啟/.test(await page.locator('.lost').textContent()))
  // 剛才那一下會問兩次，都問完再讓它活過來，不然它自己先連上，就沒有按鈕可以按
  await sleep(1500)
  dead = false; await page.getByRole('button', { name: '重新檢查' }).click(); await until('重新檢查後連上', () => page.locator('.lost').isHidden()); line(false); await sleep(1500)
  // 播放位置還在電腦：點已下載的歌，改由手機播
  await page.getByRole('button', { name: '播放位置' }).first().click(); await page.getByRole('menuitem', { name: '電腦', exact: true }).or(page.locator('#pop').getByText('電腦', { exact: true })).first().click()
  ok('換到電腦', await page.evaluate(() => !document.documentElement.classList.contains('here')))
  await page.locator('.row').first().getByRole('button', { name: /^播放/ }).click()
  await until('離線播放', () => running('曲1', 1))
  ok('改由手機播', await page.evaluate(() => document.documentElement.classList.contains('here')))
  await shot('offline')
  await act('seek', { to: 38 })
  await until('離線接下一首', () => running('曲2', .5))
  await act('toggle')
  const kept = () => page.evaluate(async () => new Promise(r => { indexedDB.open('rondo-phone').onsuccess = e => { e.target.result.transaction('plays').objectStore('plays').count().onsuccess = x => r(x.target.result) } }))
  ok('離線紀錄先留在手機', await kept() === 1)
  line(true)
  await until('連回後補上紀錄', async () => await kept() === 0, 45)
  await page.reload(); await sleep(2500)
  const after = await plays()
  if (before['曲1'] != null) ok('只補一次', after['曲1'] === before['曲1'] + 1)
  const told = await (await fetch(PC + '/api/report')).text(), part2 = told.split('手機播放事件')[1]?.split('[記錄]')[0] || ''
  ok('斷線時的事件進了問題報告，沒有歌名', /lost/.test(part2) && /playing/.test(part2) && /place phone/.test(part2) && !/曲1/.test(part2))
  await page.goto(`https://${HOST}/#/downloads`)
  await page.locator('.acts').getByRole('button', { name: '更多' }).click(); await page.getByRole('menuitem', { name: '全部刪除' }).click(); ok('先問', (await files()).used > 0); await page.locator('dialog').getByRole('button', { name: '刪除', exact: true }).click()
  await until('刪除後不占空間', async () => (await files()).used === 0)
  }
} catch (e) {
  console.error(e)
  if (browser) { const p = browser.pages?.()[0]; if (p) { await p.screenshot({ path: join(shots || dir, 'failed.png') }).catch(() => {}); console.error(await Promise.race([sleep(10000).then(() => '頁面卡住，問不到'), p.evaluate(async () => { const e = await import('/phone-engine.js'); return JSON.stringify({ ...e.q, ids: e.q.ids.length, src: e.player.src, err: e.player.error?.message, code: e.player.error?.code, t: e.player.currentTime, ready: e.player.readyState, toast: document.getElementById('toast')?.textContent }) }).catch(String)])) } }
  console.error(asked.slice(-15)); process.exitCode = 1
} finally {
  await Promise.race([browser?.close().catch(() => {}), sleep(15000)]); server.kill(); line(false); proxy.close(); tls.close()
  await sleep(500); try { rmSync(dir, { recursive: true, force: true }) } catch { /* 還有檔案沒放掉 */ }
  process.exit()
}
