// 走過整個介面：每一頁、每個選單、每個對話框，走到一處叫一次 `see(名稱)`。lang.mjs 用它量各種語言的版面，same.mjs 用它比改動之前與之後。
// 按鈕用繁體中文的原文找，再由頁面換成現在的語言，所以每種語言、以前的版本走的路都一樣。
import { execFileSync, spawn } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

export const sleep = ms => new Promise(r => setTimeout(r, ms))
export const LANGS = ['zh-Hant', 'zh-Hans', 'ja', 'en'], LOOKS = ['night', 'shelf']
export const PHONE = { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1' }

/** 啟動自己的一份資料，準備好每一頁都有內容。`stop()` 收掉。 */
export async function open(tool, demo, port) {
  const PC = `http://127.0.0.1:${port}`; if (await fetch(PC).then(() => true, () => false)) throw Error(`連接埠 ${port} 已經有別的伺服器`)
  const dir = mkdtempSync(join(tmpdir(), 'rondo-tour-'))
  cpSync(demo, dir, { recursive: true, filter: f => !f.endsWith('/music') && !f.endsWith('/backups') })
  const server = spawn(resolve(tool), ['serve', '--data', dir, '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' }); server.on('exit', (code, signal) => { if (!server.killed) console.log(`伺服器中途結束（${signal || code}）；SIGKILL 通常是記憶體不夠，被系統停掉`) })
  // 伺服器被停掉時它的 mpv 不會跟著結束，要一起停；不然走幾趟就留下幾十個
  const stop = async () => { let mine = []; try { mine = execFileSync('pgrep', ['-P', String(server.pid)]).toString().split('\n').filter(Boolean) } catch { /* 已經沒有了 */ } server.kill(); for (const p of mine) try { process.kill(+p) } catch { /* 剛好結束 */ } await sleep(300); rmSync(dir, { recursive: true, force: true }) }
  const pc = async (path, body, again = 20) => {
    const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (r.ok) return r.json()
    const why = await r.text(); if (again && /locked/.test(why)) { await sleep(500); return pc(path, body, again - 1) } // 剛啟動時在整理音樂庫，寫入要排隊
    throw Error(`${path} ${r.status} ${why}`)
  }
  try {
    for (let i = 0; !await pc('/api/settings').catch(() => 0); i++) { if (i > 100) throw Error('伺服器沒有啟動'); await sleep(200) }
    // 剛啟動時會在背景找新的檔案，找到了就通知畫面重讀；先等它做完，才不會走到一半被打斷
    await new Promise((ok, no) => { const w = new WebSocket(`ws://127.0.0.1:${port}/ws`), done = () => { w.close(); ok() }, late = setTimeout(done, 12000); w.onmessage = e => { if (JSON.parse(e.data).type === 'library') { clearTimeout(late); done() } }; w.onerror = () => no(Error('連不上 /ws')) })
    const albums = await pc('/api/browse/albums'), people = await pc('/api/browse/people'), works = await pc('/api/browse/works'), songs = [1, 2, 3, 4], by = f => [...albums].sort(f)[0]
    const d = { songs, album: albums.find(a => a.n >= 12).id, wordy: by((a, b) => b.title.length - a.title.length).id, person: people[0].id, name: people[0].name, work: works[0].key, crew: '00000000-0000-4000-8000-000000000001', PC }
    await pc('/api/do/play', { ids: [...songs, ...await pc('/api/ids?album=' + d.album)] }); await pc('/api/do/volume', { to: 40 })
    for (let i = 0; !(await pc('/api/zones'))[0].playing; i++) { if (i > 100) throw Error('沒有開始播'); await sleep(100) } // 停在固定的位置，每次的畫面才會一樣
    await pc('/api/do/toggle', {}); await pc('/api/do/seek', { to: 30 })
    for (const id of songs) await pc('/api/do/like', { id, on: true })
    d.list = (await pc('/api/pl', { name: '長途', add: { ids: [1, 2, 3, 2, 1, 4] } })).id
    for (const name of ['睡前', '高解析', '運動']) await pc('/api/pl', { name, add: { ids: songs } })
    const gone = (await pc('/api/pl', { name: '不要了' })).id; await pc('/api/pl/' + gone, { delete: true })
    d.smart = (await pc('/api/pl', { name: '很久沒聽', rule: { all: true, rules: [{ f: 'title', op: 'has', v: '夢' }], sort: 'title', desc: false, limit: 50 } })).id
    d.tag = (await pc('/api/tags', { name: '合唱', kind: 'track', ids: songs })).id; await pc('/api/tags/' + d.tag, { kind: 'album', ids: [d.album], on: true })
    d.empty = (await pc('/api/pl', { name: '空的' })).id; d.folder = (await pc('/api/folder')).folders[0]?.path; d.char = (await pc('/api/albums/' + d.album)).tracks.flatMap(t => t.credits).find(c => c.char_id)?.char_id
    d.rules = (await pc('/api/pl', { name: '每一種條件', rule: { all: false, sort: 'played', desc: true, limit: null, rules: [{ f: 'person', op: 'has', role: 'lyricist', v: '光' }, { f: 'work', op: 'hasnt', v: '光' }, { f: 'title', op: 'has', v: '夢' }, { f: 'tag', op: 'not', v: d.tag }, { f: 'liked', op: 'is', v: true }, { f: 'plays', op: 'ge', v: 3 }, { f: 'played', op: 'in', v: 30 }, { f: 'played', op: 'out', v: 90 }, { f: 'added', op: 'ge', v: 1.7e9 }, { f: 'added', op: 'le', v: 1.8e9 }, { f: 'year', op: 'ge', v: 1990 }, { f: 'year', op: 'le', v: 2010 }, { f: 'dur', op: 'le', v: 600 }, { f: 'quality', op: 'not', v: 0 }, { f: 'rate', op: 'eq', v: 96000 }, { f: 'bits', op: 'ge', v: 24 }] } })).id
    const two = albums.slice(20, 22).map(a => a.id); await pc('/api/editions', { do: 'merge', ids: two }); d.edition = two[1]
    await pc('/api/edit', { kind: 'person', ids: [people[5].id], set: { merge: people[6].id } }); d.merged = people[6].id
    await pc('/api/edit', { kind: 'album', ids: [d.album], set: { year: 1999, genre: 'Pop' } }); await pc('/api/edit', { kind: 'track', ids: songs, set: { composer: [{ name: '作曲家' }] } })
    await pc('/api/eq', { save: { name: '耳機', preamp: null, bands: [{ on: true, kind: 'peak', f: 105, g: 5.5, q: .7 }, { on: true, kind: 'high', f: 8000, g: -2, q: .7 }] } }).then(r => pc('/api/eq', { use: r.id, on: true }))
    return { PC, pc, d, stop }
  } catch (e) { await stop(); throw e }
}

const T0 = 1782000000, QR = { size: 21, d: 'M0 0h7v7h-7z' }
const art = (id, title, more) => ({ id, title, artist: '東山奈央', n: 12, cover: null, folder: 'D:\\音樂\\' + title, ext: 'flac', bits: 24, rate: 96000, first: 1, ...more })
/** 只有 Windows、連得到外面或出了狀況時才有的內容；網址結尾 → 要改的部分。 */
const FAKE = {
  '/api/welcome': { first: false, pick: true }, '/api/desk': { available: true, tray: true, mini: true, hot: true, keys: true, taken: ['Ctrl Alt 空白鍵', 'Ctrl Alt ↑'] }, '/api/power': { awake: false, startup: true },
  '/api/library': { scanning: false, held: 12, away: ['E:\\音樂'], trouble: true }, '/api/loudness': { mode: 'auto', paused: false, running: true, done: 1200, total: 50000, failed: 3 },
  '/api/notices': { list: ['備份已還原，但線上資料的手動配對還沒有還原，下次開啟時會再試', '沒有還原，資料沒有變動：磁碟空間不足，沒有還原；清出空間後再還原一次'], faults: 1 },
  '/api/outputs': { rest: true, more: true, device: 'auto', devices: [{ name: 'auto', description: 'Autoselect device' }, { name: 'wasapi/{1}', description: '喇叭 (USB Audio)' }] },
  '/api/update': { type: 'update', on: true, now: '0.8.0', auto: true, channel: 'stable', phase: 'idle', version: null, notes: null, done: 0, total: 0, error: null, last: null },
  '/api/zones': [{ id: 'computer', kind: 'computer', online: true, play: true, count: 4 }, { id: 'p', kind: 'phone', name: 'iPhone', online: true, play: true, count: 3 }],
  '/api/remote/away': { on: false, busy: false, error: '等太久了，請再按一次', steps: [{ what: 'Tailscale', ok: true, text: '已連線' }, { what: '連接埠', ok: true, text: '連接埠 7010' }, { what: '轉送', ok: false, text: '轉到連接埠 7010，不是 7011', act: { run: 'tailscale serve --bg 7010' } }, { what: '主機名', ok: false, text: '沒有設定', act: { host: 'pc.tail.ts.net' } }, { what: '手機', ok: null, text: '還沒有連過' }] },
  '/api/remote/invite': { code: 'ABCD1234', seconds: 600, links: [{ kind: '區網', url: 'http://192.168.1.5:7010/#ABCD1234', qr: QR }, { kind: 'Tailscale', url: 'https://pc.tail.ts.net/#ABCD1234', qr: QR }] },
  '/api/backup': { dir: null, second: 'F:\\備份', trouble: ['找不到第二個備份位置', '備份寫入失敗：disk full'], list: ['auto', 'manual', 'before', 'upgrade'].map((kind, i) => ({ path: `C:\\b\\${i}.rondo`, size: 48e6, created: T0 - i * 86400, kind })) },
  '/api/mute': { songs: [{ id: 1, name: '夜明け', by: '東山奈央', album: 1 }], albums: [{ id: 1, name: '旅行 ドラマCD', by: 'Various Artists', ids: [1] }], people: [{ id: 1, name: '東山奈央' }] },
  '/api/backup/check': { detail: { app: '0.8.0', created: T0, tracks: 50000, albums: 5025, likes: 120, plays: 2372, dropped: ['E:\\音樂'] } },
  '/api/tidy': { reveal: true, skipped: 4, split: [{ key: 'a', albums: [art(1, '旅行'), art(2, '旅行 Disc 2')] }], double: [{ key: 'b', albums: [art(3, '月光'), art(4, '月光', { bits: 16, rate: 44100 })] }], twice: [{ key: 'c', album: art(5, '海邊'), songs: [[{ id: 1, title: '風', file: '01.flac' }, { id: 2, title: '風', file: '01 (2).flac' }]] }],
    cover: ['none', 'tag', 'lost', 'in:bad', 'in:big', 'in:link', 'in:webp', 'dir:bad', 'dir:big', 'dir:link', 'dir:tiff'].map((why, i) => ({ key: 'd' + i, album: art(6 + i, '沒有封面的' + i), why })), names: [{ key: 'e', album: art(30, '雨'), artist: [1, 2, 3], title: [4] }],
    gaps: [{ key: 'f', album: art(31, '雪'), discs: [{ disc: 1, missing: [3, 4], more: false, twice: [5], none: 2 }, { disc: 2, missing: [], more: false, twice: [], none: 1 }], fix: 12 }] },
}
/** 真的回答裡要改的地方。 */
const MEND = {
  '/api/settings': v => ({ ...v, folders: ['D:\\音樂', 'E:\\音樂'], devices: FAKE['/api/outputs'].devices }),
  '/api/remote': v => ({ ...v, on: true, port: 7011, wanted: 7010, error: '連接埠 7010 已被使用', host: '', phones: [{ id: 'p', name: 'iPhone', added: T0, seen: T0, play: true, download: true, lists: true }] }),
  '/api/phone': v => ({ ...v, secure: true, near: true }), '/api/ext': v => ({ ...v, on: true, albums: 5025, albums_done: 200, people: 1169, people_done: 260 }),
}
/** 網站上查來的資料，職務、關係、種類每一種都放一個：代號從 pages.js 的對照表拿，之後新增的也會有。 */
const pages = readFileSync(new URL('../web/pages.js', import.meta.url), 'utf8'), codes = name => [...pages.match(RegExp(`const ${name} = (?:T\\.words\\()?\\{([\\s\\S]*?)\\}`))[1].matchAll(/(?:'([^']+)'|(\w+)): '/g)].map(m => m[1] || m[2])
const RICH = {
  album: v => ({ ...v, busy: false, staff: codes('STAFF').map(role => ({ role, people: [{ name: '上坂碧' }] })), release: { first: '2017-06-07', date: '2018-01', types: codes('KIND'), formats: [['CD', 2], ['DVD', 1]], country: 'JP', barcode: '4988000000000' } }),
  person: v => ({ ...v, busy: false, begin: '1990-02-25', end: '2020', area: '東京都', aliases: ['展示的別名'], groups: [{ name: '展示團體', ended: true }], members: [{ name: '團員甲' }], others: codes('REL').map(rel => ({ name: '上坂碧', rel })), voices: [{ name: '少女甲' }], cast: [{ name: '日笠茜' }], works: [{ title: '星屑のメロディア', year: 2010 }], crew: [art(1, '旅行', { roles: ['mastering', 'executive producer'] })] }),
  crew: () => ({ name: '錄音太郎', albums: codes('STAFF').slice(0, 9).map((role, i) => art(i + 1, '旅行' + i, { roles: [role, 'instrument technician'], year: 2000 + i })) }),
  work: v => ({ ...v, busy: false, series: codes('SERIES').map(rel => ({ title: '星屑のメロディア 2', rel, year: 2012 })) }),
  options: () => ({ ref: 'a', state: 'ok', by: 'auto', on: true, list: ['Person', 'Group', 'Character', 'Orchestra', 'Choir'].map((type, i) => ({ ref: 'abcde'[i], title: '東山奈央', type, area: '東京都', date: '1990-02', tracks: 12, dur: 240, synced: true })) }),
}
export async function fake(page) {
  await counted(page)
  await page.route(u => /^\/api\/ext\/(album|person|crew|work)\/[^/]+(\/options)?$/.test(u.pathname), async r => {
    if (r.request().method() !== 'GET') return r.fulfill({ json: {} })
    const [, , , kind, , more] = new URL(r.request().url()).pathname.split('/'); r.fulfill({ json: RICH[more || kind](more || kind === 'crew' ? {} : await (await r.fetch()).json()) })
  })
  await page.route(u => u.pathname in FAKE || u.pathname in MEND, async r => {
    const at = new URL(r.request().url()).pathname, get = r.request().method() === 'GET' || at.endsWith('/check') || at.endsWith('/invite')
    if (!get) return r.fulfill({ json: {} })
    r.fulfill({ json: FAKE[at] ?? MEND[at](await (await r.fetch()).json()) })
  })
}

/** 請頁面說出現在語言的字；以前的版本沒有這個功能，就是原文。 */
const say = (page, s) => page.evaluate(s => window.T ? T(s) : s.split('|')[0], s)
const feed = (page, m) => page.evaluate(async m => (await import('/player.js')).feed(m), m)
const js = (page, f, x) => page.evaluate(f, x)
/** 清單照各種順序排：名稱與讀音會用到排序的規則，書架外觀還有索引。最後換回平常的順序。 */
const sorted = (page, name, hash, usual, orders) => { const by = async s => { await page.locator('#main .tools .choose').last().click(); await page.locator('#pop').getByText(await say(page, s), { exact: true }).click(); await quiet(page) }; return orders.map(s => [`${name}照${s.split('|')[0]}`, hash, () => by(s), () => by(usual)]) }
/** 讓頁面自己數還沒回來的請求。從外面聽的話，早就送出的、換頁時丟下的都會數錯，畫面少一段也不知道。 */
const counted = page => page.addInitScript(() => { const get = window.fetch; window.flying = 0; window.fetch = (...a) => { window.flying++; return get(...a).finally(() => { window.flying-- }) } })
/** 等資料都回來、畫面排好。 */
export async function quiet(page) {
  for (let calm = 0, end = Date.now() + 20000; calm < 120 && Date.now() < end; await sleep(20)) calm = await js(page, () => window.flying) ? 0 : calm + 20
  // 圖片與晚一點才畫的東西：連續兩次看都一樣才算好
  await js(page, async () => {
    const seen = i => { const r = i.getBoundingClientRect(); return r.width && r.right > 0 && r.bottom > 0 && r.left < innerWidth && r.top < innerHeight }
    for (let was = 0; was !== (was = document.documentElement.outerHTML.length);) { await Promise.all([...document.images].filter(seen).map(i => i.decode().catch(() => {}))); await new Promise(r => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 50)) }
  })
}

/** 0.10 以前的網頁沒有播放機的部分，`same.mjs` 拿來比的時候不走。 */
const hasFar = page => js(page, () => fetch('/far.js').then(r => r.ok, () => false))
/** 播到網路播放機時，播放列上面會說的每一種狀況；電腦與手機都一樣。 */
const PLAYER = { id: 'lumin/uuid:1', name: '客廳 U2', link: 'on', lost: 0, mine: true, why: null, guest: null, adjustable: true, mute: false, details: null, sent: null, rest: true, home: 'auto', blocked: false }
const players = (page, state) => [['連線中', { link: 'looking' }], ['找不到', { link: 'looking', lost: 60 }], ['斷線', { link: 'lost', lost: 4 }], ['連不到', { link: 'lost', lost: 90 }], ['擋住', { blocked: true }], ['別人加的', { guest: { title: '夜明け', artist: '東山奈央' } }], ['靜音', { mute: true }], ...['taken', 'source', 'standby', 'stopped', 'reboot', 'failed', 'folder'].map(why => [why, { why }])]
  .map(([n, m]) => ['播放機：' + n, '#/home', () => state({ far: { ...PLAYER, ...m }, playing: true }), () => state({ far: null, playing: false })])

/** 走一趟。`steps` 是 [名稱, 網址, 到了之後做什麼]；沒有網址就留在原處。每一步做完把選單與對話框關掉。 */
async function walk(page, steps, see, only) {
  const tidy = () => js(page, () => { document.querySelectorAll('dialog').forEach(d => d.close()); document.getElementById('pop').hidden = true; document.getElementById('toast').hidden = true })
  if (steps.some(s => s[1])) await page.waitForSelector('#main > *', { state: 'attached' })
  await quiet(page); await tidy()
  for (const [name, hash, act, end] of steps) {
    if (only && !only.split('|').some(x => name.includes(x))) continue
    try {
      if (hash) {
        await js(page, h => { document.querySelector('#main > *').old = true; if (location.hash === h) dispatchEvent(new Event('rondo:reload')); else location.hash = h }, hash)
        await page.waitForFunction(() => document.querySelector('#main > *')?.old === undefined && !!document.querySelector('#main > *')); await quiet(page)
        // 0.8 以前，書架的索引在資料晚一點回來時不會標出目前的位置，捲過才有；先當作捲過，每次才會一樣
        await js(page, () => document.getElementById('main').dispatchEvent(new Event('scroll'))); await quiet(page)
      }
      if (act) { await act(); await quiet(page) }
      await feed(page, { type: 'pos', pos: 30, dur: 240 }) // 停下來的位置每次差一點
      await see(name)
    } catch (e) { throw Error(`走到「${name}」時：${e.message}`) }
    if (end) await end()
    await tidy()
  }
}

export async function desktop(page, d, see, only) {
  const $ = s => page.locator(s), click = s => $(s).first().click(), maybe = async s => { if (await $(s).first().isVisible()) await click(s) }, right = s => $(s).first().click({ button: 'right' }), t = s => say(page, s)
  const button = async (s, box = '#main') => $(box).getByRole('button', { name: await t(s), exact: true }).first().click()
  const item = async s => $('#pop').getByText(await t(s), { exact: true }).first().click()
  const now = on => js(page, async on => { const p = await import('/player.js'); if (p.nowOpen() !== on) await p.toggleNow() }, on), queue = on => js(page, async on => { const p = await import('/player.js'); if (document.getElementById('queue').hidden === on) p.toggleQueue() }, on)
  const state = m => js(page, async m => { const p = await import('/player.js'); p.feed({ type: 'state', state: { ...p.state, ...m } }) }, m), pages = [], row = '#main .row[data-track]', dots = '#main .btn.dots'
  /** 伺服器的某個回答換一個，重讀這一頁；離開時換回來。 */
  const answer = (url, change) => [async () => { await page.route(url, async r => r.fulfill({ json: change(await (await r.fetch()).json()) })); await js(page, () => { document.querySelector('#main > *').old = true; dispatchEvent(new Event('rondo:reload')) }); await page.waitForFunction(() => !document.querySelector('#main > *')?.old) }, () => page.unroute(url)]
  const scan = m => feed(page, { type: 'scan', running: true, done: 12345, total: 50000, ...m }), signal = s => async () => { await state({ signal: s }); await click('#sig') }
  for (const [n, h] of [['首頁', 'home'], ['專輯', 'albums'], ['作品', 'works'], ['一部作品', 'work/' + encodeURIComponent(d.work)], ['資料夾', 'folders'], ['一張專輯', 'album/' + d.album], ['名稱很長的專輯', 'album/' + d.wordy], ['人物', 'people'], ['一個人', 'person/' + d.person], ['曲目', 'tracks'], ['最愛', 'liked'], ['最近播放', 'recent'], ['統計：週', 'stats/week'], ['統計：月', 'stats/month'], ['統計：年', 'stats/year'], ['統計：全部', 'stats/all'],
    ['播放清單', 'lists'], ['一份清單', 'list/' + d.list], ['一份智慧清單', 'list/' + d.smart], ['標籤', 'tag/' + d.tag], ['條件', 'rule/new'], ['改條件', 'rule/' + d.smart], ['匯入', 'import'], ['搜尋', 'search/' + encodeURIComponent('光')], ['搜尋不到', 'search/zzzzzz'], ['設定：音樂庫', 'settings/library'], ['設定：播放', 'settings/play'], ['設定：外觀', 'settings/look'], ['設定：手機', 'settings/phone'], ['設定：備份', 'backup'], ['設定：系統', 'settings/system'],
    ['一個角色', 'person/' + d.char], ['製作人員的頁面', 'crew/' + d.crew], ['一個資料夾', 'folders/' + encodeURIComponent(d.folder)], ['有兩個版本的專輯', 'album/' + d.edition], ['空的清單', 'list/' + d.empty], ['每一種條件', 'rule/' + d.rules], ['沒有聽歌的一週', 'stats/week/2001-01-01'],
        ['等化器', 'eq'], ['更正過的資料', 'edits'], ['電台不播的', 'muted'], ['資料來源', 'sources'], ['引導', 'welcome']]) pages.push([n, '#/' + h])
  await walk(page, [...pages,
    ...sorted(page, '專輯', '#/albums', '最近加入', ['常聽', '名稱|標題', '讀音', '演出者', '年份，新到舊', '年份，舊到新']), ...sorted(page, '人物', '#/people', '曲數', ['名稱', '讀音']), ...sorted(page, '作品', '#/works', '最近加入', ['名稱|標題']),
    ...['never', 'most', 'liked', 'hires', 'who'].map(k => ['條件：' + k, '#/rule/new/' + k]),
    ...['split', 'double', 'twice', 'cover', 'names', 'gaps'].map((k, i) => ['整理：' + k, '#/tidy', () => $('#main .tabs button').nth(i).click()]),
    ['引導：第二步', '#/welcome', () => click('.welcome .btn.main')], ['引導：第三步', null, () => click('.welcome .btn.main')],
    ['專輯的選單', '#/albums', () => right('#main [data-album]')], ['選好幾張專輯', '#/albums', async () => { await right('#main [data-album]'); await item('選取') }, async () => js(page, async () => (await import('/edit.js')).stopPicking())],
    ['專輯頁的選單', '#/album/' + d.album, () => click(dots)], ['曲目的選單', '#/tracks', () => right(row)], ['選好幾首歌', '#/tracks', async () => { await right(row); await item('選取') }, async () => js(page, async () => (await import('/playlist-pick.js')).clearPicks())],
    ['排序的選單', '#/tracks', () => click('#main .tools .choose')], ['人物頁的選單', '#/person/' + d.person, () => click(dots)], ['作品的選單', '#/works', () => right('#main .card')], ['作品頁的選單', '#/work/' + encodeURIComponent(d.work), () => click(dots)],
    ['清單的選單', '#/lists', () => right('#main .card')], ['清單頁的選單', '#/list/' + d.list, () => click(dots)], ['清單裡一首歌的選單', '#/list/' + d.list, () => right(row)], ['播放清單的更多', '#/lists', () => click('#main .tools .dots')], ['智慧清單的樣式', '#/lists', () => button('智慧清單')], ['標籤頁的選單', '#/tag/' + d.tag, () => click(dots)],
    ['新增播放清單', '#/lists', () => button('新增')], ['最近刪除', '#/lists', async () => { await click('#main .tools .dots'); await item('最近刪除') }], ['匯入紀錄', '#/lists', async () => { await click('#main .tools .dots'); await item('匯入紀錄') }],
    ['清單排序', '#/list/' + d.list, async () => { await click(dots); await item('排序') }], ['找出重複', '#/list/' + d.list, async () => { await click(dots); await item('找出重複') }], ['改名', '#/list/' + d.list, async () => { await click(dots); await item('改名') }],
    ['加到播放清單', '#/tracks', async () => { await right(row); await item('加到播放清單') }], ['貼標籤', '#/tracks', async () => { await right(row); await item('標籤') }], ['已經在清單裡', null, () => js(page, async id => (await import('/playlist.js')).addTo({ ids: [1, 2, 3, 9] }), 0).then(() => $('dialog .pick button').getByText('長途').click())],
    ['更正專輯', '#/album/' + d.album, async () => { await click(dots); await item('更正專輯') }], ['更正曲目', '#/album/' + d.album, async () => { await right(row); await item('更正曲目') }], ['更正人物', '#/person/' + d.person, async () => { await click(dots); await item('更正人物') }],
    ['合併到別人', '#/person/' + d.person, async () => { await click(dots); await item('更正人物'); await button('合併到別人', 'dialog') }], ['分開同名的人', '#/person/' + d.person, async () => { await click(dots); await item('更正人物'); await button('分開同名的人', 'dialog') }],
    ['合併版本', '#/album/' + d.album, async () => { await click(dots); await item('合併版本') }], ['更正線上資料', '#/album/' + d.album, async () => { await click(dots); await item('更正線上資料') }], ['一次更正很多首', null, () => js(page, async () => (await import('/edit.js')).fixMany('track', [1, 2, 3], () => {}))],
    ['有版本的專輯的選單', '#/album/' + d.edition, () => click(dots)], ['更正合併過的人', '#/person/' + d.merged, async () => { await click(dots); await item('更正人物') }], ['更正人物的線上資料', '#/person/' + d.person, async () => { await click(dots); await item('更正線上資料') }],
    ['選好幾份清單', '#/lists', async () => { await right('#main .card'); await item('選取') }, async () => js(page, async () => (await import('/playlist-pick.js')).clearPicks())],
    ['耳機用 SOFA 檔', '#/settings/play', ...answer('**/api/eq', v => ({ ...v, sofas: [{ id: 1, name: 'KU100 近場' }], sofa: 1 }))], ['找不到輸出裝置', '#/settings/play', ...answer('**/api/settings', v => ({ ...v, device: 'wasapi/{9}' }))],
    ['外出聽歌開著', '#/settings/phone', ...answer('**/api/remote/away', () => ({ on: true, busy: false, error: null, steps: [{ what: '主機名', ok: true, text: 'pc.tail1234.ts.net' }] }))], ['外出聽歌開啟中', '#/settings/phone', ...answer('**/api/remote/away', () => ({ on: false, busy: true, error: null, steps: [{ what: 'Tailscale', ok: false, text: '沒有登入', act: { open: 'https://login.tailscale.com/' } }] }))],
    ['固定音量', '#/settings/play', () => $('#main .form label:has-text("100%") input').first().click()], ['移除音樂資料夾', '#/settings/library', () => click('#main .form li button.x, #main .form li button:last-child')], ['更改資料夾位置', '#/settings/library', async () => { await page.route('**/api/folder/pick', r => r.fulfill({ json: { path: 'F:\\音樂' } })); await page.route('**/api/folders/move', r => r.fulfill({ json: { all: 1200, here: 1187 } })); await click('#main .form li .btn.small') }],
    ['配對手機', '#/settings/phone', () => button('配對手機')], ['外出聽歌的檢查', '#/settings/phone', () => click('#main .away summary')], ['還原備份', '#/backup', () => click('#main .form ul .btn')], ['鍵盤快速鍵', '#/settings/system', () => js(page, () => dispatchEvent(new Event('rondo:keys')))], ['問題報告', '#/settings/system', () => button('查看問題報告')], ['匯入等化器', '#/eq', () => button('匯入')],
    ['匯入：預覽', '#/import', async () => { const [a] = await (await fetch(d.PC + '/api/rows?ids=1')).json(); await page.setInputFiles('#main input[type=file]', { name: 'Roon.csv', mimeType: 'text/csv', buffer: Buffer.from(`Album Artist,Album,Title,Track Artist(s)\n"${a.artist}","${a.album}","${a.title}","${a.artist}"\nx,x,找不到的歌zz,x\n`) }); await page.waitForSelector('.bring-in') }], ['匯入：做什麼', null, () => click('#main .bring-in .choose')],
    ...['likes', 'plays', 'tag'].map((k, i) => ['匯入：' + k, null, async () => { await click('#main .bring-in .choose'); await $('#pop button').nth(i + 1).click() }]),
    ['指令', '#/home', () => page.keyboard.press('Control+k')], ['指令：搜尋', '#/home', async () => { await page.keyboard.press('Control+k'); await page.keyboard.type('a'); await sleep(300) }],
    ['請留意', '#/home', () => js(page, () => dispatchEvent(new Event('rondo:notice')))],
    ['佇列', '#/home', () => queue(true)], ['佇列的選單', null, () => click('#queue header .btn, #queue header button[aria-label]:nth-last-of-type(2)')], ['佇列裡一首歌的選單', null, () => right('#queue .qi')], ['佇列接電台', null, () => state({ radio: { title: '星屑のメロディア' }, undo: true }), () => state({ radio: null, undo: false })], ['切換佇列', null, () => js(page, async () => (await import('/playlist-tools.js')).switcher({ preventDefault() {}, stopPropagation() {}, target: document.querySelector('#queue header'), currentTarget: document.querySelector('#queue header') })), () => queue(false)],
    ['訊號路徑', '#/home', signal({ exact: false, why: ['level', 'eq', 'cross', 'volume', 'resample', 'channels', 'bits', 'shared'], steps: [{ kind: 'file', codec: 'flac', bits: 24, rate: 96000, channels: 2 }, { kind: 'decode', format: 's32', rate: 96000 }, { kind: 'level', db: -6.2, by: 'album', capped: true }, { kind: 'eq', name: '耳機', preamp: -5.5 }, { kind: 'cross', strength: 2, db: -3 }, { kind: 'volume', percent: 40 }, { kind: 'resample', from: 96000, to: 48000 }, { kind: 'channels', from: 'stereo', to: 'mono' }, { kind: 'mode', exclusive: false }, { kind: 'device', name: 'Autoselect device', format: 'float', rate: 48000 }] })],
    ['訊號路徑：DSD', '#/home', signal({ exact: false, why: ['dsd', 'lossy', 'compare'], steps: [{ kind: 'file', codec: 'dsd', dsd: 128, rate: 5644800, channels: 2 }, { kind: 'dsd', format: 'double', rate: 352800 }, { kind: 'broken' }, { kind: 'level', db: null }, { kind: 'level', db: -3, by: 'track', capped: true }, { kind: 'eq', off: true, db: -5.5 }, { kind: 'mute' }, { kind: 'mode', exclusive: true }] })], ['訊號路徑：原樣輸出', '#/home', signal({ exact: true, steps: [{ kind: 'mode', exclusive: true }] })], ['訊號路徑：不確定', '#/home', signal({ exact: null, why: [], missing: ['broken', 'volume', 'output', 'bits', 'format', 'depth', 'mode'], steps: [{ kind: 'mode', ao: 'pipewire' }] })], ['訊號路徑：未開啟', '#/home', signal(null)],
    ...(await hasFar(page) ? [
      ...['format', 'inside', 'long', 'cue', 'dsd'].map((why, i) => ['訊號路徑：播放機 ' + why, '#/home', signal({ exact: null, sent: i % 2 ? 'changed' : 'same', to: 'WAV', name: '客廳 U2', why: [], missing: [], differs: i % 2 ? ['rate'] : [], steps: [{ kind: 'file', codec: 'ape', bits: 16, rate: 44100, channels: 2 }, { kind: 'convert', to: 'WAV', why }, { kind: 'send', codec: 'wav', bits: 16, rate: 44100, channels: 2 }, { kind: 'got', codec: 'pcm', bits: 16, rate: 48000, kbps: 1536, differs: i % 2 ? ['rate'] : [] }] })]),
      ...players(page, state), ['播放機：防火牆', '#/home', async () => { await state({ far: { ...PLAYER, blocked: true } }); await $('#far button').first().click() }, () => state({ far: null })],
      ['播放機：睡眠定時', '#/home', async () => { await state({ far: PLAYER }); await now(true); await click('#now .sleep') }, async () => { await now(false); await state({ far: null }) }],
      ['播放機：設定', '#/settings/play', ...answer('**/api/outputs', v => ({ ...v, device: PLAYER.id, rest: true, more: true, devices: [...v.devices, { name: PLAYER.id, description: PLAYER.name, far: true, on: true }, { name: 'lumin/uuid:2', description: '書房 T3', far: true, on: false }] }))],
      ['播放機：用 IP 加入', '#/settings/play', () => button('用 IP 加入')], ['播放體檢', '#/settings/system', () => button('播放體檢')],
    ] : []),
    ['輸出裝置的選單', '#/home', () => maybe('#bar .out')], ['播放列的選單', '#/home', () => right('#bar .now')],
    ['播放畫面', '#/home', () => now(true)], ['播放畫面的選單', null, () => click('#now .flip + button')], ['睡眠定時', null, () => click('#now .sleep')], ['播放畫面與定時', null, () => state({ sleep: { mode: 'time', left: 1500 } })], ['歌詞時間', null, async () => { await click('#now .flip + button'); await item('歌詞時間'); await sleep(50) }, async () => { await state({ sleep: null }); await now(false) }],
    ...['list', 'tags', 'index', 'covers'].map(stage => ['掃描中：' + stage, '#/home', () => scan({ stage }), () => scan({ running: false })]), ['掃描完成', '#/home', async () => { await scan({ stage: 'tags' }); await scan({ running: false, result: { total: 50000, added: 1234, removed: 12, errors: 3, lost: 1 } }) }],
    ...[['下載中', { phase: 'downloading', done: 30, total: 100 }], ['可以更新', { phase: 'ready' }], ['更新中', { phase: 'installing' }], ['有新版本', { phase: 'found', notes: '修正' }], ['更新失敗', { phase: 'found', error: '更新檔的來源不符' }]].map(([n, m]) => ['更新：' + n, '#/settings/system', () => feed(page, { ...FAKE['/api/update'], version: '0.9.0', ...m })]),
    ['更新的說明', null, () => click('#update')], ['更新：退回', null, () => feed(page, { ...FAKE['/api/update'], last: { from: '0.8.0', to: '0.9.0', ok: false, back: true, error: '新版無法啟動' } })],
    ...['Rondo 有一件背景工作出錯，已經接著做其他的。詳細在問題報告裡', '路徑太長，開到這一層為止', '之後又改過，沒有復原'].map((k, i) => ['長的提示 ' + (i + 1), '#/home', async () => js(page, async k => (await import('/ui.js')).toast(k, ['OK', () => {}]), await t(k))]),
    ...[['加到佇列', () => js(page, async () => (await import('/ui.js')).queued({ ids: [1, 2] }))], ['無法播放', () => state({ error: '檔案已經不在這裡：D:\\音樂\\01.flac' })], ['還讀不到', () => state({ error: null, slow: true })], ['按了最愛', () => js(page, async () => (await import('/playlist-tools.js')).later({ ids: [1] }))]].map(([n, f]) => ['提示：' + n, '#/home', f]),
  ], see, only)
}

/** 迷你播放器。 */
export const mini = (page, d, see, only) => walk(page, [['迷你播放器', null], ['迷你播放器的選單', null, () => page.locator('#bar .now').click({ button: 'right', position: { x: 150, y: 20 } })], ['迷你播放器的訊號路徑', null, async () => { if (await page.locator('#sig').isVisible()) await page.locator('#sig').click() }]], see, only)

/** 和電腦配對，給它播放、下載與整理清單的權限。 */
export async function pair(page, { pc }, at) {
  const { code } = await pc('/api/remote/invite', {}); await page.goto(`${at}#${code}`); await page.waitForSelector('#nav')
  await pc('/api/remote/allow', { id: (await pc('/api/remote')).phones.at(-1).id, play: true, download: true, lists: true })
}
/** 還沒配對的手機看到的畫面。 */
export async function pairing(page, d, see) { await see('配對'); await page.fill('#code', 'WRONG123'); await page.click('button'); await page.waitForFunction(() => document.getElementById('wrong').textContent); await see('配對碼不對') }
export async function phone(page, d, see, only) {
  const $ = s => page.locator(s), click = s => $(s).first().click(), row = '#main .row[data-track] .more', dots = '#main .btn.dots', t = s => say(page, s), item = async s => $('#pop').getByText(await t(s), { exact: true }).first().click()
  const now = on => js(page, async on => { const p = await import('/player.js'); if (p.nowOpen() !== on) await p.toggleNow() }, on), queue = on => js(page, async on => { const p = await import('/player.js'); if (document.getElementById('queue').hidden === on) p.toggleQueue() }, on)
  const pages = [['首頁', 'home'], ['專輯', 'albums'], ['作品', 'works'], ['一部作品', 'work/' + encodeURIComponent(d.work)], ['一張專輯', 'album/' + d.album], ['人物', 'people'], ['一個人', 'person/' + d.person], ['曲目', 'tracks'], ['最愛', 'liked'], ['最近播放', 'recent'], ['統計', 'stats/all'], ['播放清單', 'lists'], ['一份清單', 'list/' + d.list], ['標籤', 'tag/' + d.tag], ['搜尋', 'search/' + encodeURIComponent('光')], ['設定', 'settings'], ['下載', 'downloads']].map(([n, h]) => ['手機：' + n, '#/' + h])
  await walk(page, [...pages, ...sorted(page, '手機：專輯', '#/albums', '最近加入', ['名稱|標題']), ...sorted(page, '手機：人物', '#/people', '曲數', ['讀音']),
    ['手機：曲目的選單', '#/tracks', () => click(row)], ['手機：專輯頁的選單', '#/album/' + d.album, () => click(dots)], ['手機：清單頁的選單', '#/list/' + d.list, () => click(dots)], ['手機：清單裡一首歌的選單', '#/list/' + d.list, () => click(row)],
    ['手機：換順序', '#/list/' + d.list, async () => { await click(dots); await item('換順序') }], ['手機：換順序的選單', null, () => click('#main .grip')],
    ['手機：下載很多首', '#/person/' + d.person, async () => { await click(dots); await item('下載'); await page.waitForSelector('dialog[open]') }], ['手機：下載這張', '#/album/1', async () => { await click(dots); await item('下載') }], ['手機：下載好的', '#/downloads', () => page.waitForFunction(() => document.querySelectorAll('#main .row').length > 3, null, { timeout: 60000 })],
    ['手機：下載的選單', null, () => click(dots)], ['手機：自動下載', null, () => click('#main .knob')], ['手機：下載的專輯', null, () => $('#main .tabs button').nth(1).click()], ['手機：下載的一張', null, () => click('#main .row a.what')],
    ['手機：加到播放清單', '#/tracks', async () => { await click(row); await item('加到播放清單') }], ['手機：貼標籤', '#/tracks', async () => { await click(row); await item('標籤') }],
    ['手機：正在播放', '#/home', () => now(true)], ['手機：正在播放的選單', null, () => click('#now .flip + button')], ['手機：播放位置', null, () => click('#now .top button:has(+ .sleep)')], ['手機：睡眠定時', null, () => click('#now .sleep')], ['手機：音質', null, async () => { await click('#now .top button:has(+ .sleep)'); await item('音質') }, () => now(false)],
    ['手機：佇列', '#/home', () => queue(true)], ['手機：佇列一首歌的選單', null, () => click('#queue .grip')], ['手機：離開佇列', null, () => queue(false)],
    ...(await hasFar(page) ? players(page, m => js(page, async m => { const p = await import('/player.js'); p.feed({ type: 'state', state: { ...p.state, ...m } }) }, m)).map(([n, ...x]) => ['手機：' + n, ...x]) : []),
    // 換成在這支手機上播：播一首下載好的，馬上暫停
    ['手機：在手機播', '#/home', async () => { await click('#bar .brief + button'); await item('這支手機'); await js(page, async () => { const { act } = await import('/ui.js'); await act('play', { ids: [1, 2] }); await act('toggle') }); await now(true) }], ['手機：在手機播的播放位置', null, () => click('#now .top button:has(+ .sleep)')], ['手機：在手機播的音質', null, () => click('#now .sent'), () => now(false)],
    ...[502, 403, 500, 0].map(status => ['手機：連不到電腦' + (status ? '：' + status : ''), '#/downloads', async () => {
      const was = await $('.lost').textContent(); await page.unroute('**/api/phone'); await page.route('**/api/phone', r => status ? r.fulfill({ status }) : r.abort())
      await js(page, () => dispatchEvent(new Event('online'))); await page.waitForFunction(was => { const l = document.querySelector('.lost'); return !l.hidden && l.textContent !== was }, was)
    }]), ['手機：連不到電腦時的專輯', '#/albums'], ['手機：連不到電腦時的曲目', '#/tracks'], ['手機：連不到電腦時的人物', '#/people'],
    ...['請在電腦的設定打開這支手機的「播放」', '連不到電腦，連上就接著播', '沒有聲音，請關掉 Rondo 再打開'].map((k, i) => ['手機：長的提示 ' + (i + 1), null, async () => js(page, async k => (await import('/ui.js')).toast(k, ['OK', () => {}]), await t(k))]),
  ], see, only)
}
