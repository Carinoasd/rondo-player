// 電腦介面照使用者的順序操作：最愛、佇列、清單、人物、上一頁、快速連按、鍵盤、選單、縮放、記憶體。
// 用法：node tests/flow.mjs <rondo-tool> <tests/demo.py 產生的資料夾> [chromium|webkit] [只跑名稱含這幾個字的]；LOOK=shelf 換成書架外觀
import { spawn } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { lumin } from './lumin.mjs'
const pw = createRequire(import.meta.url)('playwright')
const [tool, demo, engine = 'chromium', only = ''] = process.argv.slice(2), port = 7100 + Math.floor(Math.random() * 300), PC = `http://127.0.0.1:${port}`, SHELF = process.env.LOOK === 'shelf'
const dir = mkdtempSync(join(tmpdir(), 'rondo-flow-')), sleep = ms => new Promise(r => setTimeout(r, ms))
cpSync(demo, dir, { recursive: true, filter: f => !f.endsWith('/music') && !f.endsWith('/backups') })
const pc = async (path, body) => { const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (!r.ok) throw Error(`${path} ${r.status} ${await r.text()}`); return r.json() }
const same = (got, want) => { if (JSON.stringify(got) !== JSON.stringify(want)) throw Error(`是 ${JSON.stringify(got)}，應該是 ${JSON.stringify(want)}`) }
const until = async (f, what, seconds = 6) => { const end = Date.now() + seconds * 1000; for (;;) { const x = await f(); if (x) return x; if (Date.now() > end) throw Error('等不到：' + what); await sleep(60) } }
const server = spawn(resolve(tool), ['serve', '--data', dir, '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' })
let browser, page, wrong = [], bad = 0
const size = (width, height) => page.setViewportSize({ width, height })
/** 換到這一頁，等內容出現。 */
const open = async (hash, wait = '#main > *') => { await page.evaluate(h => { if (location.hash === h) dispatchEvent(new Event('rondo:reload')); else document.body.append(Object.assign(document.createElement('a'), { href: h, id: 'jump' })), document.getElementById('jump').click(), document.getElementById('jump').remove() }, hash); await page.waitForFunction(h => location.hash === h, hash); await sleep(350); await page.locator(wait).first().waitFor() }
/** 這個操作慢一點才有回應，像忙碌的電腦。 */
const slowly = async (url, ms, f) => { await page.route(url, async r => { await sleep(ms); await r.continue().catch(() => {}) }); try { return await f() } finally { await page.unroute(url) } }
const state = () => page.evaluate(async () => (await import('/player.js')).state)
const queue = async () => (await pc('/api/queue')).tracks.map(t => t.id)
const liked = async id => (await pc('/api/ids?kind=liked')).includes(id)
const top = () => page.evaluate(() => Math.round(document.getElementById('main').scrollTop))
const scroll = async y => { await page.evaluate(y => { document.getElementById('main').scrollTop = y }, y); await sleep(200); return top() }
const near = (a, b) => { if (Math.abs(a - b) > 4) throw Error(`在 ${a}，應該在 ${b}`) }
const press = async (key, n) => { for (let i = 0; i < n; i++) { await page.keyboard.press(key); await sleep(30) } }

/** 訊號路徑：真的裝置在這裡沒有，照後端回報的樣子送進畫面。 */
const EXACT = { exact: true, why: [], missing: [], steps: [{ kind: 'file', codec: 'flac', bits: 24, rate: 96000, channels: 2 }, { kind: 'decode', format: 's32', rate: 96000 }, { kind: 'mode', ao: 'wasapi', exclusive: true }, { kind: 'device', name: 'USB DAC', format: 's24', rate: 96000 }] }
const MANY = { exact: false, why: ['lossy', 'level', 'eq', 'cross', 'volume', 'resample', 'channels', 'bits', 'shared'], missing: [], steps: [{ kind: 'file', codec: 'mp3', rate: 96000, channels: 2 }, { kind: 'decode', format: 'float', rate: 96000 }, { kind: 'level', db: -6.2, by: 'album' }, { kind: 'eq', name: '耳機', preamp: -5.5 }, { kind: 'cross', strength: 2, db: -3 }, { kind: 'volume', percent: 40 }, { kind: 'resample', from: 96000, to: 48000 }, { kind: 'channels', from: 'stereo', to: 'mono' }, { kind: 'mode', ao: 'wasapi', exclusive: false }, { kind: 'device', name: 'Autoselect device', format: 's16', rate: 48000 }] }
const signal = s => page.evaluate(async s => { const p = await import('/player.js'); p.feed({ type: 'state', state: { ...p.state, signal: s } }) }, s)
const shot = async name => process.env.SHOT && page.screenshot({ path: `${process.env.SHOT}-${name}.png` })
/** 每一列：名稱、內容、說明。 */
const path = () => page.locator('.path .step').evaluateAll(l => l.map(e => [e.children[0].textContent, e.querySelector('b').textContent, e.querySelector('small').textContent]))
/** 焦點在設定的哪一列。 */
const at = () => page.evaluate(() => { let e = document.activeElement.closest('.form > *'); while (e && e.tagName !== 'B') e = e.previousElementSibling; return e?.textContent })

const TESTS = {
  async '注音還在選字時不搜尋，選好後搜尋一次'() {
    await open('#/home'); let sent = 0; const count = r => { if (/\/api\/search\?/.test(r.url())) sent++ }; page.on('request', count)
    await page.evaluate(() => { const i = document.getElementById('search'); i.focus(); const type = (v, on) => { i.value = v; i.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: on })) }
      i.dispatchEvent(new CompositionEvent('compositionstart')); for (const v of ['ㄕ', 'ㄕㄨ', 'ㄕㄨㄟ']) type(v, true) })
    await sleep(500); same([sent, await page.evaluate(() => location.hash)], [0, '#/home'])
    await page.evaluate(() => { const i = document.getElementById('search'); i.value = '水'; i.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true })); i.dispatchEvent(new CompositionEvent('compositionend', { data: '水' })) })
    await until(() => page.evaluate(() => location.hash.startsWith('#/search/')), '搜尋'); await sleep(400); same(sent, 1); page.off('request', count)
  },
  async '作品：從專輯頁切換，播的就是頁面列的，搜尋得到'() {
    await open('#/albums', '.tabs'); await page.locator('.tabs').getByText('作品', { exact: true }).click(); await until(() => page.evaluate(() => location.hash === '#/works'), '作品')
    const all = await pc('/api/browse/works'), w = all.filter(x => all.filter(y => y.title === x.title).length === 1).sort((a, b) => a.n - b.n)[0], src = '/api/ids?work=' + encodeURIComponent(w.key), ids = await pc(src)
    await page.getByText(w.title, { exact: true }).first().click(); await page.locator('.work .acts .btn.main').first().waitFor(); same(ids.length > 0, true)
    await page.locator('.work .acts .btn.main').first().click(); await until(async () => (await state()).count === ids.length, '開始播'); { const q = await queue(); same(q, ids.slice(0, q.length)) }
    const found = await pc('/api/search?q=' + encodeURIComponent(w.title)); same(found.works.some(x => x.key === w.key), true); await pc('/api/do/play', { ids: songs })
  },
  async '專輯頁：沒有主題歌的那幾列，歌名和曲號在同一條中線'() {
    const id = (await pc('/api/rows?ids=' + songs[0]))[0].album_id; await size(1440, 900); await open('#/album/' + id, '.album .row .what')
    const off = await page.locator('.album .row').evaluateAll(all => all.filter(r => !r.querySelector('.uses')?.childElementCount).map(r => { const mid = (...q) => { const b = q.map(x => r.querySelector(x).getBoundingClientRect()).filter(x => x.height); return (Math.min(...b.map(x => x.top)) + Math.max(...b.map(x => x.bottom))) / 2 }; return Math.abs(mid('.what > .t', '.what > .who') - mid('.num')) }))
    same(off.length > 0, true); same(off.filter(x => x > 3), [])
  },
  async '作詞、作曲、編曲：線上補的點得進去，和標籤不同的按一下採用、可以復原'() {
    const id = (await pc('/api/rows?ids=' + songs[0]))[0].album_id, a = await pc('/api/albums/' + id), t = a.tracks[0], ref = '00000000-0000-4000-9000-000000000001', who = [{ ref, name: '畑亜貴' }], adopted = async () => (await pc(`/api/edit/track/${t.id}`)).fields.find(f => f.field === 'composer')
    const mine = (await adopted()).value.map(p => p.name), differ = [{ id: t.id, title: t.title, role: 'composer', mine: mine.map(name => ({ name })), theirs: who }]
    const say = (url, more) => page.route(url, async r => { const v = await (await r.fetch()).json(); await r.fulfill({ json: { ...v, ...more } }).catch(() => {}) })
    await say(`**/api/ext/album/${id}`, { made: {}, differ, staff: [{ role: 'lyricist', people: who }] }); await say(`**/api/ext/song/${t.id}`, { fill: [], differ })
    try {
      await open('#/album/' + id, '.apart .btn'); same(await page.locator('.staff dd a', { hasText: '畑亜貴' }).getAttribute('href'), '#/crew/' + ref)
      const jobs = await page.locator('.staff dt').allTextContents(); same(jobs.length, new Set(jobs).size)
      await page.locator('.apart .btn').click(); await page.locator('.differ .btn').click(); await until(async () => (await adopted()).value[0].name === '畑亜貴', '採用'); await page.keyboard.press('Escape')
      await page.locator('#toast button').click(); await until(async () => !(await adopted()).edited, '復原'); await page.locator('#toast', { hasText: '已復原 1 項' }).waitFor(); same((await adopted()).value.map(p => p.name), mine)
    } finally { await page.unrouteAll({ behavior: 'wait' }) }
  },
  async '「復原」還在的時候，掃描完成的通知等它收起來才出現'() {
    await open('#/home', '#main'); await until(async () => await page.locator('#scan').isHidden(), '開場的掃描先結束', 30); await sleep(300)
    await page.evaluate(async () => { const { toast } = await import('/ui.js'), t = document.getElementById('toast'); window.said = []; new MutationObserver(() => window.said.push(t.textContent)).observe(t, { childList: true }); const s = document.getElementById('scan'); new MutationObserver(() => { if (s.hidden) window.scanned = true }).observe(s, { attributes: true, attributeFilter: ['hidden'] }); toast('改好了', ['復原', () => toast('復原好了')]) })
    await pc('/api/scan', {}); await until(() => page.evaluate(() => window.scanned), '掃完', 30); await sleep(200); const said = () => page.evaluate(() => window.said)
    same(await said(), ['改好了復原']); await page.locator('#toast button').click(); await until(async () => (await said()).length === 3, '通知補上來', 12); const l = await said(); same([l[1], l[2].startsWith('掃描完成')], ['復原好了', true])
  },
  async '視窗窄的時候，設定裡最長的字會換行，不會切掉'() {
    const size = page.viewportSize(); await page.setViewportSize({ width: 800, height: 800 })
    try { await open('#/settings', '.form label'); await page.evaluate(() => T.use('en')); await page.locator('label', { hasText: 'Fill in lyricists' }).waitFor(); same(await page.locator('.form label').evaluateAll(l => l.filter(e => e.getBoundingClientRect().right > innerWidth).length), 0) }
    finally { await page.evaluate(() => T.use('zh-Hant')); await page.setViewportSize(size) }
  },
  async '聲優的頁面：每個角色列出有歌的專輯，點得過去'() {
    let p; for (const x of (await pc('/api/browse/people?role=artist')).slice(0, 40)) { p = await pc('/api/people/' + x.id); if (p.characters.length) break }
    const r = (await pc('/api/ext/person/' + p.id)).roles; same(r.map(x => x.char.id).sort(), p.characters.map(x => x.id).sort()); same(r.every(x => x.n > 0 && x.albums.length > 0), true)
    await open('#/person/' + p.id, '.person .cast'); const rows = page.locator('.person .cast'); same(await rows.locator('dt a').allTextContents(), r.slice(0, 24).map(x => x.char.name))
    // 名稱很長時專輯不會被擠掉，也不會空一大片
    await rows.locator('dt a').first().evaluate(e => { e.textContent = 'ルイズ・フランソワーズ・ル・ブラン・ド・ラ・ヴァリエール' })
    for (const w of [390, 1024, 1440]) { await size(w, 900); const [dt, dd, all] = await rows.evaluate(e => ['dt', 'dd'].map(x => e.querySelector(x).offsetWidth).concat(e.offsetWidth)); if (dd < all * .6 || w > 700 && dt > 240) throw Error(`${w} 寬：角色 ${dt}，專輯 ${dd}，全部 ${all}`) }
    await size(1280, 800)
    await rows.locator('dd a').first().click(); await until(() => page.evaluate(id => location.hash === '#/album/' + id, r[0].albums[0].id), '專輯頁')
  },
  async '有「有新版本」的按鈕時，上方選單不壓到它，右邊的按鈕都在畫面裡'() {
    const update = phase => page.evaluate(async phase => (await import('/player.js')).feed({ type: 'update', on: true, now: '0.9.0', auto: true, channel: 'stable', phase, version: '0.10.0', notes: null, done: 0, total: 0, error: null, last: null }), phase), out = []
    await open('#/home'); await update('ready')
    for (const w of [768, 900, 1024, 1100, 1440]) { await size(w, 700); await sleep(100); const [over, right] = await page.evaluate(() => { const box = s => document.querySelector(s).getBoundingClientRect(), t = box('#top .tail'); return [box('#nav').right - t.left, t.right - innerWidth].map(Math.round) }); if (over > 0 || right > 0) out.push(`${w} 寬：壓到 ${over}，超出 ${right}`) }
    await update('idle'); same(out, [])
  },
  async '一部作品：索引一開始就標出位置，角色的名稱很長也看得到聲優'() {
    const key = (await pc('/api/browse/works'))[0].key, albums = (await pc('/api/browse/albums')).slice(0, 90), cast = [{ char: { name: 'ルイズ・フランソワーズ・ル・ブラン・ド・ラ・ヴァリエール' }, cv: [{ name: '東山奈央' }] }, { char: { name: '少女' }, cv: [{ name: '早見沙織' }] }]
    // 專輯比曲目早到，索引會先做好才放到畫面上
    // 收掉假回應時，還在路上的由瀏覽器自己接手，這裡再回一次會出錯，讓它過去
    await page.route('**/api/ext/work/*', async r => { const v = await (await r.fetch()).json(); await r.fulfill({ json: { ...v, albums, cast } }).catch(() => {}) })
    try {
      await slowly('**/api/ids?work=*', 300, () => open('#/work/' + encodeURIComponent(key), '.work .cast')); if (SHELF) { await sleep(200); same(await page.locator('.index [aria-current]').count(), 1) }
      for (const w of [390, 1024, 1440]) { await size(w, 900); const [dd, all, wide] = await page.locator('.work .cast').evaluate(e => [e.querySelector('dd').offsetWidth, e.offsetWidth, e.scrollWidth]); if (dd < 80 || wide > all) throw Error(`${w} 寬：聲優 ${dd}，全部 ${all}，內容 ${wide}`) }
    } finally { await page.unrouteAll({ behavior: 'wait' }); await size(1280, 800) }
  },
  async '其他版本：有才出現，照種類分組，播放與接著播；沒有、太慢、連不上時選單照舊'() {
    const [one, two, three] = songs, list = (await pc(`/api/rows?ids=${two},${three}`)).map((t, i) => ({ ...t, is: [['full'], ['cover', 'inst']][i] })), item = page.locator('#pop').getByText('其他版本', { exact: true }), row = page.locator(`.row[data-track="${one}"]`), names = () => page.locator('#pop button').allTextContents()
    let give = async r => r.fulfill({ json: list }); await page.route('**/api/versions/*', r => give(r))
    const fresh = async () => { await page.reload(); await page.waitForSelector('#bar .heart'); await open('#/album/' + (await pc('/api/rows?ids=' + one))[0].album_id, '.row') }, more = async () => { await page.keyboard.press('Escape'); await row.locator('.more').click({ force: true }) }
    try {
      await fresh(); await more(); await item.waitFor(); const l = await names(); same(l.at(-1), '其他版本'); same(await page.evaluate(() => document.activeElement.textContent), '播放')
      const box = await page.locator('#pop').boundingBox(); same(box.y >= 0 && box.y + box.height <= 800, true)
      await item.click(); const d = page.locator('dialog[open]'); await d.waitFor(); await sleep(300); await shot('versions'); same(await d.locator('h3').allTextContents(), ['完整版', '不同演出者']); same((await d.locator('section').nth(1).locator('small').nth(1).textContent()).startsWith('伴奏　'), true); same(await d.locator('small').first().textContent(), [list[0].artist, list[0].album].filter(Boolean).join('　'))
      await page.keyboard.press('Tab'); await page.keyboard.press('Tab'); await page.keyboard.press('Enter'); await until(async () => (await state()).track?.id === three, '播選的那一首'); same([await queue(), await d.count()], [[two, three], 0])
      await page.evaluate(async () => { const p = await import('/player.js'); if (!p.nowOpen()) p.toggleNow() }); await page.locator('#now .flip + button').click(); await item.click(); await d.locator('.pick').first().getByRole('button', { name: '下一首播放' }).click(); await until(async () => (await queue()).length === 3, '接著播'); same(await queue(), [two, three, two]); await page.evaluate(async () => (await import('/player.js')).toggleNow())
      for (const [what, f] of [['沒有', async r => r.fulfill({ json: [] })], ['連不上', r => r.abort()], ['太慢', async r => { await sleep(600); await r.fulfill({ json: list }).catch(() => {}) }]]) {
        give = f; await fresh(); await more(); const was = await names(), at = JSON.stringify(await page.locator('#pop button').first().boundingBox()); await sleep(900)
        // 晚到的接在最後，前面的不動
        const now = (await names()).filter(x => x !== '其他版本'); same([what, now, was.includes('其他版本'), JSON.stringify(await page.locator('#pop button').first().boundingBox())], [what, was, false, at])
      }
      await until(async () => { await more(); await sleep(400); return item.isVisible() }, '晚到的答案留著，再開就有')
    } finally { await page.keyboard.press('Escape'); await page.unroute('**/api/versions/*'); await pc('/api/do/play', { ids: songs }) }
  },
  async '匯入播放次數與最愛，整批復原'() {
    const [one, two] = (await pc('/api/tracks?limit=2')), had = await liked(one.id), row = x => `"${x.artist}","${x.album}","${x.title.replaceAll('"', '""')}","${x.artist}"\n`, csv = 'Album Artist,Album,Title,Track Artist(s)\n' + row(one).repeat(7) + row(two).repeat(3) + 'x,x,找不到的歌zz,x\n'
    const bring = async to => {
      await open('#/import', '.tools .btn.main'); await page.setInputFiles('input[type=file]', { name: 'Roon.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) }); await page.locator('.bring-in').waitFor()
      await page.getByRole('button', { name: /匯入成/ }).or(page.locator('[aria-label^="匯入成"]')).first().click(); await page.locator('#pop').getByText(to, { exact: true }).click()
      if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}-${to}.png` })
      await page.locator('.head .btn.main').click(); await until(() => page.evaluate(() => location.hash === '#/lists'), '匯入完成', 20)
    }
    const n = async id => (await pc('/api/rows?ids=' + id))[0].plays, before = [await n(one.id), await n(two.id)]
    await bring('播放次數'); const now = [await n(one.id), await n(two.id)]
    if (now[0] + now[1] - before[0] - before[1] < 3) throw Error(`次數沒有變：${before} → ${now}`)
    await bring('播放次數'); same([await n(one.id), await n(two.id)], now); await bring('最愛')
    for (const b of (await pc('/api/pl')).batches) await pc('/api/pl/batch/' + b.id, { undo: true })
    same([await n(one.id), await n(two.id), await liked(one.id)], [...before, had])
  },
  async '固定 100% 要先按確定，之後音量不能動'() {
    await pc('/api/do/volume', { to: 40 }); await open('#/settings/play', '[aria-label="這個裝置固定在 100%"]'); const box = page.getByLabel('這個裝置固定在 100%').first()
    await box.click(); await page.locator('dialog').waitFor(); same((await state()).volume, 40); await page.getByRole('button', { name: '固定在 100%' }).click()
    await until(async () => (await state()).volume === 100, '100%'); await until(() => page.evaluate(() => document.querySelector('#player input[type=range][aria-label=音量]')?.disabled ?? [...document.querySelectorAll('input[type=range]')].some(x => x.disabled)), '滑桿停用')
    await open('#/settings/play', '[aria-label="這個裝置固定在 100%"]'); await page.getByLabel('這個裝置固定在 100%').first().click(); await until(async () => (await state()).volume === 40, '回到 40')
  },
  async '最愛可以篩選與排序，播放的順序和畫面相同'() {
    const all = await pc('/api/ids?kind=all'), rows = await pc('/api/rows?ids=' + all.slice(0, 40).join(',')), word = rows.find(t => t.credits.some(c => c.role === 'composer')).credits.find(c => c.role === 'composer').name
    await open('#/tracks', '.row'); await page.locator('.tools input[type=search]').fill(word); await until(async () => +(await page.locator('.head .count').textContent()).replace(/\D/g, '') < all.length, '篩選')
    await page.locator('.tools').getByText('名稱', { exact: true }).first().click(); await page.locator('#pop').getByText('專輯', { exact: true }).click(); await sleep(500)
    const want = await pc('/api/ids?' + new URLSearchParams({ kind: 'all', q: word, sort: 'album' })); if (!want.length) throw Error('沒有結果')
    await page.locator('.acts .btn.main, #main .btn.main').first().click(); await until(async () => (await queue())[0] === want[0], '開始播'); const got = (await pc('/api/queue')).tracks.map(t => t.id); same(got, want.slice(0, got.length))
    const n = await page.locator('.head .count').textContent(); await open('#/home'); await page.goBack(); await page.locator('.row').first().waitFor(); same(await page.locator('.head .count').textContent(), n)
    await page.locator('.tools input[type=search]').fill(''); await page.locator('.tools').getByText('專輯', { exact: true }).first().click(); await page.locator('#pop').getByText('名稱', { exact: true }).click(); await sleep(300); await pc('/api/do/play', { ids: songs })
  },
  async '選好幾張專輯一次加到佇列，復原全部拿掉'() {
    if (SHELF) return
    const some = songs.slice(0, 3); await pc('/api/do/play', { ids: some }); await open('#/albums', '[data-album]'); const cards = page.locator('#main [data-album]')
    await cards.nth(0).click({ button: 'right' }); await page.locator('#pop').getByText('選取', { exact: true }).click(); await cards.nth(1).click(); await cards.nth(2).click()
    const ids = await page.evaluate(() => [...document.querySelectorAll('#main [data-album]')].slice(0, 3).map(e => +e.dataset.album)), want = []; for (const id of ids) want.push(...await pc('/api/ids?album=' + id))
    await page.locator('#picked').getByText('加到佇列').click(); await until(async () => (await state()).count === 3 + want.length, '加到佇列'); same((await pc('/api/queue')).tracks.map(t => t.id).slice(0, 40), [...some, ...want].slice(0, 40))
    await page.locator('#toast button').click(); await until(async () => (await state()).count === 3, '復原'); await pc('/api/do/play', { ids: songs })
  },
  async '佇列與專輯卡的人名點得進去，點旁邊還是播放'() {
    await pc('/api/do/play', { ids: songs.slice(0, 6) }); await open('#/albums', '[data-album]'); await page.evaluate(async () => { const p = await import('/player.js'); if (document.getElementById('queue').hidden) p.toggleQueue() })
    const row = page.locator('#queue .qi').nth(3); await row.waitFor(); if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT + '-queue.png' })
    const box = await row.boundingBox(); await page.mouse.click(box.x + box.width - 60, box.y + box.height - 12); await until(async () => (await state()).index === 3, '點旁邊播那首')
    await page.locator('#queue .qi').nth(4).locator('.by a').first().click(); await until(() => page.evaluate(() => location.hash.startsWith('#/person/')), '人物頁'); same((await state()).index, 3)
    if (!SHELF) { await open('#/albums', '[data-album]'); await page.locator('#main .card .by a').first().click(); await until(() => page.evaluate(() => location.hash.startsWith('#/person/')), '人物頁') }
    await page.evaluate(async () => (await import('/player.js')).toggleQueue()); await pc('/api/do/play', { ids: songs })
  },
  async '照讀音排：有讀音的在前，沒有的在後'() {
    await open('#/people', '.human'); await page.locator('.tools').getByText('曲數', { exact: true }).click(); await page.locator('#pop').getByText('讀音', { exact: true }).click(); await sleep(500)
    const y = (await pc('/api/browse/yomi')).people, ids = await page.evaluate(() => [...document.querySelectorAll('#main .human')].map(e => +e.hash.split('/').pop())), has = ids.map(i => !!y[i]); same(has, [...has].sort((a, b) => b - a))
    await page.locator('.tools').getByText('讀音', { exact: true }).click(); await page.locator('#pop').getByText('曲數', { exact: true }).click()
  },
  async '按返回一層一層回去，位置還在'() {
    await open('#/albums', '[data-album]'); const y = await scroll(300); await page.evaluate(() => { location.hash = '#/album/1' }); await page.locator('.row').first().waitFor(); await page.evaluate(() => { location.hash = '#/people' }); await page.locator('h1').first().waitFor()
    await page.locator('.back').click(); await until(() => page.evaluate(() => location.hash === '#/album/1'), '回到專輯'); await page.locator('.back').click(); await until(() => page.evaluate(() => location.hash === '#/albums'), '回到專輯列表'); await sleep(300); near(await top(), y)
  },
  async '從播放列換輸出裝置'() {
    await page.locator('#bar .out').click(); await until(() => page.locator('#pop button').count(), '裝置選單'); await page.keyboard.press('Escape')
  },
  async '首頁的最近加入照加入時間排，不改平常選的排序'() {
    await page.evaluate(() => localStorage.setItem('albumSort', 'title')); await open('#/albums/added', '[data-album]')
    const said = () => page.locator('.tools [aria-label="排序"]').first().evaluate(e => e.value ?? e.textContent); same(/added|最近加入/.test(await said()), true)
    await open('#/albums', '[data-album]'); same(/title|名稱/.test(await said()), true); await page.evaluate(() => localStorage.removeItem('albumSort'))
  },
  async '在播放列加最愛，清單裡的愛心再按一次要能拿掉'() {
    const id = songs[0]; await page.locator('#bar .heart').click(); await until(() => liked(id), '加到最愛')
    await open('#/album/1', '.row'); await page.locator('#bar .heart').click(); await until(async () => !await liked(id), '拿掉')
    await page.locator(`.row[data-track="${id}"] .heart`).click(); await until(() => liked(id), '從清單加')
    await page.locator('#bar .heart').click(); await until(async () => !await liked(id), '從播放列拿掉')
  },
  async '別台裝置按了最愛，播放列跟著變'() {
    const id = songs[0], on = () => page.locator('#bar .heart').getAttribute('aria-pressed'); await pc('/api/do/play', { ids: songs }); await until(async () => (await state()).track?.id === id, '開始播')
    await pc('/api/do/like', { id, on: true }); await until(async () => await on() === 'true', '加上'); await pc('/api/do/like', { id, on: false }); await until(async () => await on() === 'false', '拿掉')
    // 自己剛按過，別台馬上又改：兩次通知可能合成一次
    for (let i = 0; i < 6; i++) { await page.locator('#bar .heart').click(); await until(() => liked(id), '自己加上'); await pc('/api/do/like', { id, on: false }); await until(async () => await on() === 'false', '別台拿掉') }
  },
  async '按下連結時先問的，音樂庫有變動就要重問'() {
    const { id } = (await pc('/api/browse/albums'))[0], url = `**/api/albums/${id}`; let title = '改之前', given = 0
    await page.route(url, async r => { const now = title; await r.fulfill({ json: { ...await (await r.fetch()).json(), title: now } }); given++ })
    try {
      await open('#/album/' + id, '#main h1')
      const was = given
      // 連到這一頁自己的連結：網址不變，先問的沒有人拿走
      await page.evaluate(id => { const a = Object.assign(document.createElement('a'), { href: '#/album/' + id }); document.body.append(a); a.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 })); a.remove() }, id)
      await until(() => given > was, '先問的'); await sleep(100); title = '改之後'; await page.evaluate(async () => (await import('/player.js')).feed({ type: 'library' }))
      await until(async () => (await page.locator('#main h1').first().textContent()) === title, '新的名稱', 2)
    } finally { await page.unroute(url) }
  },
  async '長清單捲到哪裡就停在哪裡，上面多了東西也不跳'() {
    for (const hash of ['#/tracks', '#/albums', '#/people', '#/lists']) {
      await open(hash); const most = await scroll(1e7); if (most < 400) continue
      for (const y of [most / 2, 100, most - 100].map(Math.round)) same(await scroll(y), y)
      await scroll(Math.round(most / 2)); await page.evaluate(() => document.getElementById('main').prepend(Object.assign(document.createElement('div'), { style: 'height: 100px' }))); await sleep(200); if (engine === 'chromium') near(await top(), Math.round(most / 2) + 100)
    }
  },
  async '捲走再捲回來，愛心還是對的'() {
    await open('#/tracks', '.row .heart'); const row = page.locator('#main .row .heart').nth(1), id = +await row.getAttribute('data-id')
    await pc('/api/do/play', { ids: [id] }); await until(async () => (await state()).track?.id === id, '換歌'); await page.locator('#bar .heart').click(); await until(() => liked(id), '加到最愛')
    await scroll(60000); await scroll(0); await page.locator(`.row .heart[data-id="${id}"]`).waitFor(); same(await page.locator(`.row .heart[data-id="${id}"]`).getAttribute('aria-pressed'), 'true')
    await pc('/api/do/like', { id, on: false })
  },
  async '愛心連按兩下等於沒按'() {
    await open('#/album/2', '.row'); const b = page.locator('.row .heart').first(), id = +await b.getAttribute('data-id')
    await slowly('**/api/do/like', 120, async () => { let sent = 0; const count = r => { if (r.url().endsWith('/do/like')) sent++ }; page.on('response', count); await b.click(); await b.click(); await until(() => sent === 2, '兩次都送完'); page.off('response', count) }); same(await liked(id), false); same(await b.getAttribute('aria-pressed'), 'false')
  },
  async '佇列裡連續移除兩首，移除的是按到的那兩首'() {
    await pc('/api/do/play', { ids: songs }); await page.evaluate(async () => { const p = await import('/player.js'); if (document.getElementById('queue').hidden) p.toggleQueue() }); await page.locator('#queue .qi').nth(9).waitFor()
    await slowly('**/api/do/remove', 150, async () => { await page.evaluate(() => { for (const n of [3, 5]) document.querySelector(`#queue .qi[data-n="${n}"] .x`).click() }); await sleep(700) })
    same(await queue(), songs.filter((_, i) => i !== 3 && i !== 5)); await page.evaluate(async () => (await import('/player.js')).toggleQueue())
  },
  async '剛移除一首就點下面的歌，播的是點到的那首'() {
    await pc('/api/do/play', { ids: songs }); await page.evaluate(async () => { const p = await import('/player.js'); if (document.getElementById('queue').hidden) p.toggleQueue() }); await page.locator('#queue .qi').nth(9).waitFor(); await sleep(200)
    await slowly('**/api/do/*', 150, async () => { await page.evaluate(() => { document.querySelector('#queue .qi[data-n="1"] .x').click(); document.querySelector('#queue .qi[data-n="3"] .body').click() }); await sleep(900) }); same((await state()).track.id, songs[3]); await page.evaluate(async () => (await import('/player.js')).toggleQueue())
  },
  async '緊湊的清單拖曳，放在看到的位置'() {
    const { id } = await pc('/api/pl', { name: '拖曳', add: { ids: songs } }); await page.evaluate(() => { document.documentElement.dataset.rows = 'tight' })
    try {
      await open('#/list/' + id, '.row .t'); const row = n => page.locator(`#main [data-i="${n}"]`), a = await row(1).locator('.what').boundingBox(), b = await row(8).boundingBox()
      await page.mouse.move(a.x + 200, a.y + 10); await page.mouse.down(); await page.mouse.move(a.x + 200, a.y + 60, { steps: 4 }); await page.mouse.move(a.x + 200, b.y + b.height - 6, { steps: 6 }); await page.mouse.up(); await sleep(500)
      const want = songs.filter((_, i) => i !== 1); want.splice(8, 0, songs[1]); same((await pc('/api/pl/' + id)).ids, want)
    } finally { await page.evaluate(() => { delete document.documentElement.dataset.rows }) }
  },
  async '新增清單時連按 Enter 只新增一份'() {
    await open('#/lists', '.head'); await page.getByRole('button', { name: '新增', exact: true }).click(); await page.locator('dialog input').fill('只要一份')
    await slowly('**/api/pl', 200, async () => { await page.keyboard.press('Enter'); await page.keyboard.press('Enter'); await sleep(900) }); same((await pc('/api/pl')).lists.filter(l => l.name === '只要一份').length, 1)
  },
  async '儲存智慧清單時連按 Enter 只新增一份'() {
    await open('#/rule/new/never', '.rule'); await page.getByLabel('名稱').fill('智慧一份'); await slowly('**/api/pl', 200, async () => { await page.keyboard.press('Enter'); await page.keyboard.press('Enter'); await sleep(900) }); same((await pc('/api/pl')).lists.filter(l => l.name === '智慧一份').length, 1)
  },
  async '新增等化器時連點兩下只新增一組'() {
    await open('#/eq', '.eq .head'); const n = (await pc('/api/eq')).sets.length; await slowly('**/api/eq', 150, async () => { await page.getByRole('button', { name: '新增', exact: true }).dblclick(); await sleep(900) }); same((await pc('/api/eq')).sets.length, n + 1)
  },
  async '很快切換人物的分類，留下最後選的'() {
    const p = (await pc('/api/browse/people?role=composer'))[0]; await open('#/person/' + p.id, '.head.tracks'); const tabs = page.locator('.head.tracks .tabs button'), n = await tabs.count(); if (n < 3) throw Error('這個人沒有兩種身分')
    const ids = await pc(`/api/ids?person=${p.id}`)
    await slowly(/api\/ids\?person=\d+&role/, 500, async () => { await tabs.nth(1).click(); await tabs.nth(0).click(); await sleep(1600) })
    same(await page.evaluate(() => parseFloat(document.querySelector('.person .virtual:last-child, #main .virtual')?.style.height)) > 0, true)
    same(await page.evaluate(() => { const v = [...document.querySelectorAll('#main .virtual')].at(-1); return Math.round(parseFloat(v.style.height) / 60) }), ids.length)
  },
  async '用選單前往專輯，從最上面開始'() {
    const big = await pc('/api/albums/' + long); await open('#/album/' + long, '.row'); const y = await scroll(400); if (y < 100) throw Error('專輯不夠長')
    await open('#/search/' + encodeURIComponent(big.tracks[3].title), '.row'); await page.locator(`.row[data-track="${big.tracks[3].id}"] .more`).click(); await page.getByRole('menuitem', { name: '前往專輯' }).click(); await page.locator('.album').waitFor(); await sleep(300); near(await top(), 0)
  },
  async '展開全部專輯，進去再回來停在原處'() {
    const p = (await pc('/api/browse/people')).find(p => p.n > 400) || (await pc('/api/browse/people'))[0]; await open('#/person/' + p.id, '.cap'); const all = page.locator('.cap .all').first(); await all.waitFor(); await all.click(); await sleep(300)
    const y = await scroll(1500), at = await page.evaluate(() => { const r = document.getElementById('main').getBoundingClientRect(); return document.elementFromPoint(r.left + 300, r.top + 300)?.closest('[data-album]')?.dataset.album })
    await open('#/album/2', '.row'); await page.goBack(); await sleep(900); near(await top(), y); same(await page.evaluate(() => { const r = document.getElementById('main').getBoundingClientRect(); return document.elementFromPoint(r.left + 300, r.top + 300)?.closest('[data-album]')?.dataset.album }), at)
  },
  async '選了人物的分類，進去再回來還在'() {
    const p = (await pc('/api/browse/people?role=composer'))[0]; await open('#/person/' + p.id, '.head.tracks'); const b = page.locator('.head.tracks .tabs button').nth(1), name = await b.textContent(); await b.click(); await sleep(400); const y = await scroll(9000)
    await open('#/album/2', '.row'); await page.goBack(); await sleep(900); same(await page.locator('.head.tracks .tabs [aria-pressed=true]').textContent(), name); near(await top(), y)
  },
  async '曲目捲到中間，進去再回來停在原處'() { await open('#/tracks', '.row'); const y = await scroll(1.2e6); await open('#/album/2', '.row'); await page.goBack(); await sleep(700); near(await top(), y) },
  async '專輯捲到中間，連開兩層再回來'() { await open('#/albums', SHELF ? '.board' : '.card'); const y = await scroll(9000); await open('#/album/2', '.row'); await open('#/people', '.human'); await page.goBack(); await sleep(400); await page.goBack(); await sleep(700); near(await top(), y) },
  async '音量按住不放，每一下都算'() {
    await pc('/api/do/volume', { to: 40 }); await until(async () => (await state()).volume === 40, '音量'); await page.locator('#main').focus()
    await slowly('**/api/do/volume', 100, async () => { await press('Control+ArrowUp', 5); await sleep(600) }); same((await state()).volume, 65)
  },
  async '快轉連按，每一下都算'() {
    await pc('/api/do/play', { ids: songs }); await until(async () => { const s = await state(); return s.playing && s.track?.id === songs[0] && s.pos > .5 && s.pos < 3 && s.dur > 100 }, '開始播'); await page.locator('#main').focus(); const from = (await state()).pos
    await slowly('**/api/do/seek', 100, async () => { await press('ArrowRight', 5); await sleep(900) }); const d = (await state()).pos - from; if (d < 24 || d > 29) throw Error(`前進 ${d.toFixed(1)} 秒，應該是 25`)
  },
  async '重複連按兩下是重複這首'() {
    await pc('/api/do/repeat', { mode: 'off' }); await until(async () => (await state()).repeat === 'off', '不重複'); const b = page.locator('#bar .btns button').last(); await slowly('**/api/do/repeat', 100, async () => { await b.click(); await b.click(); await sleep(500) }); same((await state()).repeat, 'one'); await pc('/api/do/repeat', { mode: 'off' })
  },
  async '點過進度條之後，空白鍵還是播放暫停'() {
    await pc('/api/do/play', { ids: songs }); await until(async () => (await state()).playing, '開始播'); await page.locator('#bar .seek input').click(); await sleep(300); await page.keyboard.press(' '); await until(async () => !(await state()).playing, '暫停', 2)
  },
  async '進度條是整首歌的波形：點哪裡跳到哪裡、鍵盤照舊、版面不動'() {
    const box = s => page.locator(s).evaluate(e => { const r = e.getBoundingClientRect(); return [r.x, r.y, r.width, r.height].map(Math.round) }), shape = () => page.evaluate(() => document.querySelector('.wave path').getAttribute('d') || ''), has = () => page.locator('.track.has').count()
    await page.route('**/api/wave/*', r => r.fulfill({ json: { wait: true } })); await pc('/api/do/play', { ids: songs.slice(0, 4) }); await page.reload(); await page.waitForSelector('#bar .heart'); await until(async () => (await state()).playing && (await state()).pos > .5, '開始播'); await pc('/api/do/toggle', {})
    await sleep(300); same([await has(), await shape()], [0, '']); const plain = [await box('#bar'), await box('.track'), await box('#bar .btns')]
    // 算好的通知來了，自己出現
    const before = await page.evaluate(() => performance.now()); await page.unroute('**/api/wave/*'); await page.evaluate(() => dispatchEvent(new Event('rondo:back'))); await until(has, '波形', 20); console.log('       波形出現', Math.round(await page.evaluate(() => performance.now()) - before), '毫秒')
    same([await box('#bar'), await box('.track'), await box('#bar .btns')], plain)
    const slider = page.getByRole('slider', { name: '播放位置' }), [x, y, w, h] = await box('.track')
    for (const at of [.25, .8, 0]) { await page.mouse.click(x + w * at + (at ? 0 : 1), y + h / 2); await until(async () => { const s = await state(); return Math.abs(s.pos / s.dur - at) < .01 }, `點 ${at}`) }
    await page.mouse.move(x + 10, y + h / 2); await page.mouse.down(); await page.mouse.move(x + w / 2, y + h / 2, { steps: 5 }); await page.mouse.up(); await until(async () => { const s = await state(); return Math.abs(s.pos / s.dur - .5) < .01 }, '拖到一半')
    const past = await page.evaluate(() => { const s = document.querySelector('.wave svg + svg'), cut = +/(?:0(?:px)? )(?:calc\()?([\d.]+)%/.exec(getComputedStyle(s).clipPath)?.[1]; return Math.abs(cut - 50) < 2 }); same(past, true)
    await slider.focus(); const was = (await state()).pos; await page.keyboard.press('ArrowRight'); await until(async () => (await state()).pos > was, '方向鍵')
    // 換寬度重畫；換歌的當下就收掉，不會閃到上一首的
    const wide = await shape(); await size(900, 800); await until(async () => { const d = await shape(); return d && d !== wide }, '重畫'); await size(1280, 800); await until(async () => await shape() === wide, '畫回來')
    await page.evaluate(() => { window.flash = []; const p = document.querySelector('.wave path'), t = document.querySelector('.now'); window.old = p.getAttribute('d'); new MutationObserver(() => window.flash.push(p.getAttribute('d') === window.old)).observe(t, { childList: true }) })
    await slowly('**/api/wave/*', 400, async () => { await pc('/api/do/next', {}); await until(() => page.evaluate(() => window.flash.length > 0), '換歌'); same([await page.evaluate(() => window.flash.some(Boolean)), await has()], [false, 0]); await until(has, '下一首的波形', 20) })
  },
  async '選單都在畫面裡'() {
    for (const [w, h] of [[1280, 800], [760, 480], [1024, 400]]) { await size(w, h); await open('#/album/1', '.row'); await sleep(200)
      for (const b of [page.locator('.album .dots'), page.locator('.row .more').first()]) { await b.evaluate(e => e.scrollIntoView({ block: 'center' })); await sleep(150); await b.click(); await page.locator('#pop').waitFor(); const r = await page.locator('#pop').boundingBox(); if (!r || r.x < 0 || r.y < 0 || r.x + r.width > w || r.y + r.height > h) throw Error(`${w}×${h} 的選單在 ${JSON.stringify(r)}`); await page.keyboard.press('Escape') } }
  },
  async '選單不蓋住按鈕，再按一次就收起來'() {
    for (const h of [800, 480]) { await size(1000, h); await open('#/album/1', '.row'); for (const b of [page.locator('.album .dots'), page.locator('.row .more').nth(1)]) { await b.evaluate(e => e.scrollIntoView({ block: 'center' })); await sleep(150); await b.click(); await page.locator('#pop').waitFor(); await b.click(); await sleep(100); same(await page.locator('#pop').isHidden(), true) } }
  },
  async '對話框開著時，提示看得到也按得到'() {
    await open('#/lists', '.head'); await page.getByRole('button', { name: '新增', exact: true }).click(); await page.evaluate(async () => { (await import('/ui.js')).toast('測試', ['復原', () => { window.undone = true }]) }); await page.locator('#toast button').click({ timeout: 2000 }); same(await page.evaluate(() => window.undone), true)
    await page.keyboard.press('Escape'); await page.locator('dialog').waitFor({ state: 'detached' }); same(await page.evaluate(() => document.getElementById('toast')?.parentNode === document.body), true)
  },
  async '設定沒有存成，開關變回來'() {
    await open('#/settings/play', '#main input[type=checkbox]'); await page.route('**/api/{do/*,loudness}', r => r.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"沒有存成"}' })); const out = []
    try { for (const n of ['重新取樣', '輸出模式', '音量平衡']) { const g = page.getByRole('group', { name: n, exact: true }), on = g.locator('[aria-pressed=true]'), was = await on.textContent(); await g.locator('[aria-pressed=false]').first().click(); await sleep(200); if (await on.textContent() !== was) out.push(n) }
      for (const n of ['佇列播完後自動接電台']) { const e = page.getByRole('checkbox', { name: n, exact: true }), was = await e.isChecked(); await e.click(); await sleep(200); if (await e.isChecked() !== was) out.push(n) } } finally { await page.unroute('**/api/{do/*,loudness}') } same(out, [])
  },
  async '刪掉等化器可以復原，原本用它的裝置還是用它'() {
    const { id } = await pc('/api/eq', { save: { name: '要刪的', preamp: -3, bands: [{ on: true, kind: 'peak', f: 1000, g: 2, q: 1 }] } }); await pc('/api/eq', { use: id, on: true })
    const read = async () => { const e = await pc('/api/eq'), s = e.sets.find(s => s.name === '要刪的'); return s ? [s.preamp, s.bands, e.devices[e.device]?.set === s.id, e.devices[e.device]?.on] : null }, was = await read()
    await open('#/eq', '.eq .set'); await page.locator('.eq .set').getByRole('button', { name: '刪除', exact: true }).click(); await until(async () => !await read(), '刪除')
    await page.locator('#toast').getByRole('button', { name: '復原' }).click(); await until(async () => JSON.stringify(await read()) === JSON.stringify(was), '復原')
  },
  async '整批更正按復原，回到之前改的，不是標籤的'() {
    const ids = await pc('/api/ids?album=' + long), some = ids.slice(0, 3), toast = page.locator('#toast'), shot = async n => { if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}-${n}.png` }) }
    await pc('/api/edit', { kind: 'track', ids: some.slice(0, 1), set: { artist: [{ name: '手動改對的' }] } })
    const who = async () => (await pc('/api/rows?ids=' + some.join(','))).map(t => t.artist), was = await who(), one = i => page.locator(`#main .row[data-track="${some[i]}"]`)
    const wrong = async name => { await open('#/album/' + long, '.row'); await one(0).click({ button: 'right' }); await page.locator('#pop').getByText('選取', { exact: true }).click(); for (const i of [1, 2]) await one(i).click()
      await page.locator('#picked').getByText('更正', { exact: true }).click(); await page.locator('dialog').getByLabel('演出', { exact: true }).fill(name); await page.locator('dialog').getByRole('button', { name: '儲存' }).click(); await until(async () => (await who()).every(x => x === name), '更正') }
    await wrong('錯的人'); await until(async () => (await toast.textContent()).includes('已更正 3 首'), '提示'); await shot('undo-toast')
    await toast.getByRole('button', { name: '復原' }).click(); await until(async () => JSON.stringify(await who()) === JSON.stringify(was), '復原'); await until(async () => /^已復原 3 項$/.test(await toast.textContent()), '說有幾項')
    // 之後又改過一首，從更正過的資料復原
    await wrong('又錯'); await pc('/api/edit', { kind: 'track', ids: some.slice(2), set: { artist: [{ name: '後來的' }] } })
    const more = (await pc('/api/browse/albums')).slice(0, 5).map(a => a.id); for (const id of more) await pc('/api/edit', { kind: 'album', ids: [id], set: { year: 1990, genre: '類型' } })
    await open('#/edits', '.edits'); await shot('undo-page'); same(await page.getByRole('button', { name: '復原 3 首', exact: true }).count(), 0)
    await page.getByRole('button', { name: '更多', exact: true }).click(); await page.getByRole('button', { name: '復原 2 首', exact: true }).click()
    await until(async () => (await toast.textContent()) === '已復原 2 項，1 項之後又改過，沒有動', '跳過'); same(await who(), [was[0], was[1], '後來的'])
    await pc('/api/edit', { kind: 'track', ids: some, set: { artist: null } }); await pc('/api/edit', { kind: 'album', ids: more, set: { year: null, genre: null } })
  },
  async '會拿掉東西的設定先問，關掉對話框就什麼都沒做'() {
    const sent = [], keep = r => { if (r.request().method() !== 'POST') return r.continue(); sent.push(r.request().url()); return r.fulfill({ status: 200, contentType: 'application/json', body: '{}' }) }
    await page.route('**/api/{folders,scan}', keep)
    try { await open('#/settings/library', '.form li'); const x = page.locator('.form li').first().getByRole('button', { name: /^移除/ })
      await x.click(); await page.locator('dialog').getByRole('button', { name: '關閉' }).click(); await sleep(200); same(sent.length, 0)
      await x.click(); await page.locator('dialog').getByRole('button', { name: '移除', exact: true }).click(); await sleep(200); same(sent.length, 1) } finally { await page.unroute('**/api/{folders,scan}') }
    sent.length = 0; await page.route('**/api/ext', keep); let asked = 0; const count = r => { if (/\/api\/browse\/albums$/.test(r.url())) asked++ }; page.on('request', count)
    try { await open('#/albums', '.wall, .shelf, .card'); await open('#/home'); asked = 0; await open('#/albums', '.wall, .shelf, .card'); await sleep(200); same(asked, 0)
      await open('#/settings/library', '.form li'); const box = page.getByRole('checkbox', { name: /Bangumi/ }); same(await box.isChecked(), true)
      await box.click(); await page.locator('dialog').getByRole('button', { name: '關閉' }).click(); await sleep(200); same([sent.length, await box.isChecked()], [0, true])
      await box.click(); await page.locator('dialog').getByRole('button', { name: '清掉', exact: true }).click(); await sleep(200); same(sent.length, 1)
      // 清掉之後，記在記憶體的清單要重讀
      await open('#/albums', '.wall, .shelf, .card'); await until(() => asked, '重讀專輯') } finally { page.off('request', count); await page.unroute('**/api/ext') }
  },
  async '作品的介紹：長的先收著，按全文展開；沒有介紹就不佔位置'() {
    const w = (await pc('/api/browse/works'))[0], url = '**/api/ext/work/*', box = page.locator('.work .bio'), tall = () => box.evaluate(e => e.offsetHeight), show = () => open('#/work/' + encodeURIComponent(w.key), '.work .acts')
    let intro = { text: '介紹的一句話。'.repeat(80), lang: 'zh-Hant' }, reads = 0, tag
    await page.route(url, async r => { const v = await (await r.fetch()).json(); reads++; tag = v.tag; await r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ...v, intro }) }).catch(() => {}) })
    try { await show(); const more = box.getByRole('button', { name: '全文' }); await more.waitFor(); const before = await tall()
      const less = box.getByRole('button', { name: '收合' }), news = async () => { const n = reads; await page.evaluate(async t => (await import('/player.js')).feed({ type: 'ext', tag: t }), tag); await until(() => reads > n, '重讀'); await sleep(200) }
      await more.click(); const full = await until(async () => { const y = await tall(); return y > before && y }, '展開')
      // 別的資料回來、整頁重畫：展開的還是展開，收得起來；內容換了就重新收著
      await news(); await less.waitFor(); near(await tall(), full)
      const n = reads; await page.evaluate(async () => (await import('/player.js')).feed({ type: 'library' })); await until(() => reads > n, '整頁重讀'); await sleep(300); await less.waitFor(); near(await tall(), full); await less.click(); near(await tall(), before)
      await more.click(); intro = { text: '換了一段話。'.repeat(90), lang: 'zh-Hant' }; await news(); same([await more.isVisible(), await less.count()], [true, 0]); if (await tall() >= full) throw Error('沒有收著')
      intro = { text: '很短的介紹。', lang: 'zh-Hant' }; await open('#/home'); await show(); await box.getByText('很短的介紹。').waitFor(); await sleep(200); same(await more.isVisible(), false)
      intro = null; await open('#/home'); await show(); await sleep(200); same(await tall(), 0) } finally { await page.unroute(url) }
  },
  async '每日備份的第二個位置，選好資料夾就存了'() {
    const sent = [], json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) })
    await page.route('**/api/welcome', r => r.fulfill(json({ first: false, pick: true }))); await page.route('**/api/folder/pick', r => r.fulfill(json({ path: 'F:\\備份' }))); await page.route('**/api/backup/second', r => { sent.push(r.request().postDataJSON()); return r.fulfill(json({})) })
    try { await open('#/backup', '.form form'); await page.getByRole('button', { name: /^每日備份也存到.*選擇資料夾/ }).click(); await sleep(300); same(sent, [{ dir: 'F:\\備份' }]) } finally { for (const u of ['welcome', 'folder/pick', 'backup/second']) await page.unroute('**/api/' + u) }
  },
  async '專輯「沒聽過」：和別的篩選、排序一起用，返回時記住，聽過之後要重讀'() {
    const shot = async name => process.env.SHOT && page.screenshot({ path: `${process.env.SHOT}-${name}.png` })
    const all = await pc('/api/browse/albums'), none = all.filter(a => !a.plays), n = async () => Number((await page.locator('#main .count').textContent()).replaceAll(',', '')), on = page.getByRole('button', { name: '沒聽過', exact: true })
    same([none.length > 0, none.length < all.length], [true, true])
    await open('#/albums', '[data-album]'); same([await n(), await on.getAttribute('aria-pressed')], [all.length, 'false']); await on.focus(); await page.keyboard.press('Enter'); same([await n(), await on.getAttribute('aria-pressed')], [none.length, 'true']); await shot('unheard')
    const decade = Math.floor(none.find(a => a.year).year / 10) * 10, pick = async (label, text) => { await page.locator('#main .tools').getByRole('combobox', { name: label }).click(); await page.locator('#pop').getByText(text, { exact: true }).click(); await sleep(150) }
    await pick('年代', decade + ' 年代'); const both = none.filter(a => Math.floor(a.year / 10) * 10 === decade); same(await n(), both.length); const word = both[0].title.slice(0, 2)
    await page.locator('#main .tools input').fill(word); await until(async () => { const left = await n(); return left > 0 && left < both.length }, '篩選文字'); await page.locator('#main .tools input').fill(''); await until(async () => await n() === both.length, '清掉文字')
    await pick('排序', '名稱'); const want = [...both].sort((a, b) => new Intl.Collator('ja').compare(a.title, b.title))[0].title; await until(async () => (await page.locator('#main [data-album]').first().textContent()).includes(want), '照名稱排')
    const y = await scroll(900); await page.evaluate(() => { location.hash = '#/people' }); await sleep(400); await page.goBack(); await sleep(500); same([await n(), await on.getAttribute('aria-pressed')], [both.length, 'true']); near(await top(), y)
    // 播放途中才記一次：之後再來要重讀，不能還說沒聽過
    if ((await state()).playing) await pc('/api/do/toggle', {}); await until(async () => !(await state()).playing, '停下來') // 換歌也會重讀
    let asked = 0; const count = r => { if (/\/api\/browse\/albums$/.test(r.url())) asked++ }; page.on('request', count)
    const again = async () => { await open('#/home'); asked = 0; await open('#/albums', '[data-album]'); return asked }
    await until(async () => await again() === 0, '沒有變就不重讀', 20); await page.evaluate(async () => (await import('/player.js')).feed({ type: 'played' })); same(await again(), 1); page.off('request', count)
    await pick('年代', '所有年代'); await pick('排序', '最近加入'); await on.click(); same(await n(), all.length); await pc('/api/do/play', { ids: songs })
  },
  async '電台別播：歌、專輯、人物都能設，看得到也取消得掉'() {
    const shot = async name => process.env.SHOT && page.screenshot({ path: `${process.env.SHOT}-${name}.png` })
    const off = () => pc('/api/mute'), toast = page.locator('#toast'), item = name => page.locator('#pop').getByRole('menuitem', { name, exact: true }), dots = () => page.locator('#main .btn.dots').first().click(), count = async () => { const r = await off(); return [r.songs.length, r.albums.length, r.people.length] }
    const t = (await pc('/api/rows?ids=' + songs[0]))[0], a = await pc('/api/albums/' + t.album_id), p = t.credits.find(c => c.role === 'artist')
    await open('#/album/' + a.id, '.row'); await dots(); await shot('mute-menu'); await item('電台別播這張').click(); await toast.getByText(`電台不再播「${a.title}」`).waitFor(); same(await count(), [0, 1, 0]); await shot('mute-toast')
    await dots(); same([await item('電台別播這張').count(), await item('電台可以播這張').count()], [0, 1]); await page.keyboard.press('Escape')
    await toast.getByRole('button', { name: '復原' }).click(); await until(async () => !(await off()).albums.length, '復原'); await dots(); await item('電台別播這張').click(); await until(async () => (await off()).albums.length, '再設')
    // 用鍵盤開曲目的選單
    await page.locator(`#main .row[data-track="${t.id}"] .more`).focus(); await page.keyboard.press('Enter'); await item('電台別播這首').focus(); await page.keyboard.press('Enter'); await until(async () => (await off()).songs.length, '一首')
    await open('#/person/' + p.id, '.person .acts'); await dots(); await item('電台別播這個人').click(); await until(async () => (await off()).people.length, '一個人'); same(await count(), [1, 1, 1])
    // 佇列裡的一首：這首與整張都能說
    await page.evaluate(async () => { const m = await import('/player.js'); if (document.getElementById('queue').hidden) m.toggleQueue() }); await page.locator(`#queue .qi[data-id="${t.id}"]`).first().click({ button: 'right' }); same([await item('電台可以播這首').count(), await item('電台可以播這張').count()], [1, 1]); await page.keyboard.press('Escape'); await page.evaluate(async () => (await import('/player.js')).toggleQueue())
    await open('#/settings/play', '.form'); await page.getByRole('link', { name: '查看電台不播的' }).click(); await page.locator('.edits > div').nth(2).waitFor(); same(await page.locator('.edits a').allTextContents(), [a.title, p.name, t.title]); await shot('muted')
    await page.getByRole('button', { name: `讓電台播 ${a.title}`, exact: true }).focus(); await page.keyboard.press('Enter'); await until(async () => await page.locator('.edits > div').count() === 2, '少一列'); same(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), `讓電台播 ${p.name}`)
    await toast.getByRole('button', { name: '復原' }).click(); await until(async () => await page.locator('.edits > div').count() === 3, '放回來')
    for (let i = 3; i--;) { await page.locator('.edits button').first().click(); await until(async () => await page.locator('.edits > div').count() === i, '取消') } same(await count(), [0, 0, 0]); await page.getByText('沒有電台不播的').waitFor()
  },
  async '還缺的歌：作品頁一小塊、總覽分頁、點進去再回來在原位'() {
    const json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) }), song = (title, state, more = {}) => ({ title, state, uses: [0], artist: '歌手', disc: null, year: 2010, near: state === 'none' ? null : { id: 1, album: 1, title: '音樂庫的那首' }, ...more })
    const key = await page.evaluate(async () => (await (await fetch('/api/browse/works')).json())[0].key), works = Array.from({ length: 130 }, (_, i) => ({ key: i === 90 ? key : 'x' + i, title: `作品${i}`, year: 2020 - i % 30, songs: [song('有的歌', 'have'), song('缺的歌', 'none', { uses: [1], disc: '別張單曲' }), ...i > 100 ? [song('再一首', 'none')] : []] }))
    works.push({ key: 'y', title: '說不準的', year: 2000, songs: [song('有的歌', 'have'), song('像的歌', 'maybe')] })
    let asked = 0
    await page.route('**/api/missing*', r => { const q = new URL(r.request().url()).searchParams; if (q.has('peek')) return r.fulfill(json({ on: true })); const w = q.get('work'); return r.fulfill(json({ on: true, done: w ? true : ++asked > 1, works: w ? works.filter(x => x.key === w) : asked > 1 ? works : [] })) })
    try {
      await open('#/works', '.card'); await page.getByRole('link', { name: '還缺的歌' }).click(); await page.locator('.gap').first().waitFor(); same(asked, 2) // 第一次說還沒算好，隔一會再問
      same(await page.locator('.tabs button').allInnerTexts().then(l => l.map(x => x.replace(/\s+/g, ' '))), ['差 1 首101', '差 2 首29', '不確定1']); same(await page.locator('#nav [aria-current]').innerText(), '專輯')
      same(await page.locator('.gap').first().locator('li').count(), 1) // 只列還沒有的
      for (let i = 0; i < 12 && !await page.locator(`.gap a[href$="${encodeURIComponent(key)}"]`).count(); i++) { await page.locator('.gap').last().scrollIntoViewIfNeeded(); await sleep(120) }
      const link = page.locator(`.gap a[href$="${encodeURIComponent(key)}"]`); await link.scrollIntoViewIfNeeded(); const top = await page.evaluate(() => document.getElementById('main').scrollTop); await link.click()
      await page.locator('.gapbox li.none').waitFor(); same(await page.locator('.gapbox .none .song b').innerText(), '缺的歌'); if (!(await page.locator('.gapbox .none .by').innerText()).includes('別張單曲')) throw Error('沒有寫收在哪一張')
      await page.goBack(); await page.locator('.gap').first().waitFor(); await sleep(300); const now = await page.evaluate(() => document.getElementById('main').scrollTop); if (Math.abs(now - top) > 30) throw Error(`沒有回到原位：${top} → ${now}`)
      await page.getByRole('button', { name: /不確定/ }).click(); same(await page.locator('.gap .near a').innerText(), '音樂庫的那首')
    } finally { await page.unroute('**/api/missing*'); await page.evaluate(() => sessionStorage.removeItem('gapT')) }
  },
  async '還缺的歌：還在算的時候說正在比對、一頁只留一圈、不是動畫的寫明、很多首先收起來'() {
    const json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) }), song = (title, state) => ({ title, state, uses: [2], artist: '歌手', disc: null, year: 2010, near: null })
    const key = await page.evaluate(async () => (await (await fetch('/api/browse/works')).json())[0].key); let done = false, asked = 0
    const works = [{ key, title: '同名的動畫', year: 2007, songs: Array.from({ length: 30 }, (_, i) => song('歌' + i, i > 24 ? 'none' : 'have')) }, { key: 'z', title: '都沒買的', year: 2001, songs: [song('沒有的', 'none')] }]
    await page.route('**/api/missing*', r => { const q = new URL(r.request().url()).searchParams; if (q.has('peek')) return r.fulfill(json({ on: true })); asked++; const w = q.get('work'); return r.fulfill(json({ on: true, done, short: true, works: done ? works.filter(x => !w || x.key === w) : [] })) })
    const kind = async k => page.route('**/api/ext/work/**', async r => { const x = await r.fetch(), v = await x.json(); return r.fulfill(json({ ...v, kind: k })) })
    try {
      await open('#/albums', '[data-album]'); await page.evaluate(() => { location.hash = '#/missing' }); await page.getByText('正在比對…').waitFor(); same(await page.locator('h1').innerText(), '還缺的歌')
      for (let i = 0; i < 4; i++) { await page.evaluate(() => dispatchEvent(new Event('rondo:reload'))); await sleep(150) }
      asked = 0; await sleep(3200); if (asked > 5) throw Error(`三秒問了 ${asked} 次`)
      done = true; await page.getByRole('button', { name: /一首都沒有/ }).click(); same(await page.locator('.gap').count(), 1); same(await page.getByRole('link', { name: '補上歌名與歌手' }).getAttribute('href'), '#/settings/library')
      await kind('game'); await page.evaluate(k => { location.hash = '#/work/' + encodeURIComponent(k) }, key); await page.locator('.gapbox li').first().waitFor(); if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT + '-gap.png' })
      same((await page.locator('.gapbox h3').innerText()).replace(/\s+/g, ' '), '同名的動畫動畫 2007'); same(await page.locator('.gapbox li').count(), 12); same(await page.locator('.gapbox li').first().getAttribute('class'), 'none')
      await page.locator('.gapbox').getByRole('button', { name: '全部 30 首' }).click(); same(await page.locator('.gapbox li').count(), 30); await page.locator('.gapbox').getByRole('button', { name: '收合' }).click(); same(await page.locator('.gapbox li').count(), 12)
    } finally { await page.unroute('**/api/missing*'); await page.unroute('**/api/ext/work/**'); await page.evaluate(() => sessionStorage.removeItem('gapT')) }
  },
  async '專輯頁：緊湊清單有主題歌註記的列跟著長高，標籤和上面隔開'() {
    const json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) }), id = await page.evaluate(async () => (await (await fetch('/api/browse/albums')).json()).find(a => a.n >= 4).id), size = page.viewportSize(), was = await page.evaluate(() => document.documentElement.dataset.rows)
    const first = await page.evaluate(async id => (await (await fetch('/api/albums/' + id)).json()).tracks[0].id, id)
    await page.route('**/api/ext/album/' + id, async r => { const v = await (await r.fetch()).json(); return r.fulfill(json({ ...v, songs: [{ id: first, key: 'k', title: '自製的作品', uses: [0], year: 2014 }] })) })
    await page.route('**/api/tags?kind=album*', r => r.fulfill(json([{ id: 1, name: '自製標籤', on: true, n: 1 }])))
    try {
      await open('#/albums', '[data-album]'); await page.evaluate(id => { document.documentElement.dataset.rows = 'tight'; location.hash = '#/album/' + id }, id); await page.locator('.album .use').first().waitFor(); await page.locator('.album .chips a').first().waitFor()
      for (const w of [1440, 1000, 390]) {
        await page.setViewportSize({ width: w, height: 800 }); await sleep(100)
        const [over, gap] = await page.evaluate(() => { const R = e => e.getBoundingClientRect(), c = document.querySelector('.album .chips'); let e = c.previousElementSibling; while (!R(e).height) e = e.previousElementSibling
          return [[...document.querySelectorAll('.album .row')].filter(r => [...r.querySelectorAll('.what > *')].some(x => x.textContent && R(x).height && (R(x).top < R(r).top + 2 || R(x).bottom > R(r).bottom - 2))).length, R(c).top - R(e).bottom] })
        same([w, over, Math.round(gap)], [w, 0, 14])
      }
    } finally { await page.setViewportSize(size); await page.evaluate(v => { v ? document.documentElement.dataset.rows = v : delete document.documentElement.dataset.rows }, was); await page.unroute('**/api/ext/album/' + id); await page.unroute('**/api/tags?kind=album*') }
  },
  async '書架的專輯頁：點歌名打開歌手、作曲與動畫，鍵盤也可以；點兩下是播放，其他外觀沒有'() {
    const json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) }), id = (await pc('/api/browse/albums')).findLast(a => a.n >= 4).id, a = await pc('/api/albums/' + id), [one, two] = a.tracks.filter(t => ['artist', 'composer'].every(r => t.credits.some(c => c.role === r)))
    await page.route('**/api/ext/album/' + id, async r => { const v = await (await r.fetch()).json(); return r.fulfill(json({ ...v, songs: [{ id: one.id, key: 'k', title: '自製的作品', uses: [0], year: 2014 }] })) })
    const row = t => page.locator(`.album .row[data-track="${t.id}"]`), name = t => row(t).locator('.t > span'), fold = t => row(t).locator('.fold-out'), links = page.locator('.album .links')
    try {
      await size(1440, 900); await open('#/albums', '[data-album]'); await open('#/album/' + id, '.album .row'); await row(one).locator('.use').waitFor()
      if (!SHELF) { same(await fold(one).isVisible(), false); await name(one).click(); await sleep(100); same(await links.count(), 0); return }
      same([await row(one).locator('.comp').isVisible(), await row(one).locator('.src').isVisible(), await fold(one).getAttribute('aria-expanded')], [false, false, 'false'])
      await name(one).click(); await links.waitFor(); same([await links.count(), await fold(one).getAttribute('aria-expanded'), await row(one).locator('.uses').isVisible()], [1, 'true', false])
      same(await links.locator('dt').allTextContents(), ['歌手', '作曲', '動畫']); same(await links.locator('dd').last().locator('a').getAttribute('href'), '#/work/k'); same((await links.locator('dd').last().textContent()), '自製的作品片頭曲')
      same((await links.locator('dd').first().locator('a').first().getAttribute('href')).startsWith('#/person/'), true); same(await fold(one).getAttribute('aria-controls'), await links.getAttribute('id'))
      await name(one).click(); same(await links.count(), 0)
      await fold(two).focus(); await page.keyboard.press('Enter'); await links.waitFor(); same(await fold(two).evaluate(e => e === document.activeElement && getComputedStyle(e).opacity), '1'); await page.keyboard.press('Space'); same(await links.count(), 0)
      const sent = page.waitForRequest(r => r.url().endsWith('/api/do/play')); await name(two).dblclick(); { const b = (await sent).postDataJSON(); same([b.album, b.start], [id, two.id]) } same(await links.count(), 0)
      // 按著 Ctrl 是選取，不打開
      await name(one).click({ modifiers: ['Control'] }); same(await links.count(), 0); await page.keyboard.press('Escape')
      // 長歌名整個看得到，不切成「…」
      for (const t of [one, two]) await name(t).evaluate(e => { e.textContent = '長い歌名'.repeat(20) + 'Supercalifragilistic'.repeat(4) })
      for (const w of [1440, 1100, 760]) { await size(w, 800); await sleep(120); same(await page.evaluate(ids => ids.map(i => { const r = document.querySelector(`.album .row[data-track="${i}"]`), e = r.querySelector('.t > span'), q = e.getBoundingClientRect(), b = r.getBoundingClientRect(), h = r.querySelector('.heart').getBoundingClientRect(); return e.scrollWidth <= e.clientWidth + 1 && q.top >= b.top && q.bottom <= b.bottom && q.right <= h.left && q.height > 40 && Math.abs(h.top + h.bottom - b.top - b.bottom) < 4 }), [one.id, two.id]), [true, true]) }
      for (const w of [1100, 760]) { await size(w, 800); await sleep(120); same(await page.evaluate(() => [document.documentElement.scrollWidth - innerWidth, [...document.querySelectorAll('.album .row')].filter(r => r.scrollWidth > r.clientWidth + 1).length]), [0, 0]) }
    } finally { await size(1440, 900); await page.unroute('**/api/ext/album/' + id) }
  },
  async '開啟檔案位置：視窗裡才有，專輯分在兩處時讓人選'() {
    const sent = [], json = v => ({ status: 200, contentType: 'application/json', body: JSON.stringify(v) }), item = () => page.getByRole('menuitem', { name: '開啟檔案位置' })
    await open('#/albums', '[data-album]'); await page.locator('[data-album]').first().click({ button: 'right' }); await until(() => page.locator('#pop [role=menuitem]').count(), '選單'); same(await item().count(), 0); await page.keyboard.press('Escape')
    await page.route('**/api/welcome', r => r.fulfill(json({ first: false, pick: true }))); await page.route('**/api/reveal', r => { const b = r.request().postDataJSON(); sent.push(Object.keys(b)[0]); return r.fulfill(json(b.album ? { choose: [{ track: 1, folder: 'D:\\甲' }, { track: 2, folder: 'E:\\乙' }] } : { opened: true, short: false })) })
    try { await page.reload(); await open('#/albums', '[data-album]'); await sleep(300); await page.locator('[data-album]').first().click({ button: 'right' }); await item().click(); await page.locator('dialog').getByRole('button', { name: 'E:\\乙' }).click(); await sleep(200); same(sent, ['album', 'track'])
      await open('#/tracks', '.row'); await page.locator('.row').first().click({ button: 'right' }); await item().click(); await sleep(200); same(sent, ['album', 'track', 'track']); same(await page.locator('dialog').count(), 0)
      const why = '找不到資料夾，磁碟或網路位置可能沒有連上：E:\\音樂'; await page.unroute('**/api/reveal'); await page.route('**/api/reveal', r => r.fulfill({ ...json({ error: why }), status: 404 }))
      await page.locator('.row').first().click({ button: 'right' }); await item().click(); await page.getByText(why).first().waitFor({ timeout: 3000 })
    } finally { await page.unroute('**/api/welcome'); await page.unroute('**/api/reveal'); await page.reload() }
  },
  async '每一頁、每種寬度都不會左右捲，也沒有東西超出'() {
    const p = (await pc('/api/browse/people'))[0].id, list = (await pc('/api/pl', { name: '長'.repeat(80), add: { ids: songs } })).id, out = []
    for (const [w, h] of [[1440, 900], [1100, 700], [800, 600], [640, 460]]) { await size(w, h)
      for (const hash of ['#/home', '#/albums', '#/album/' + wordy, '#/people', '#/person/' + p, '#/tracks', '#/liked', '#/recent', '#/stats/all', '#/lists', '#/list/' + list, '#/rule/new', '#/import', '#/settings', '#/settings/play', '#/settings/look', '#/settings/phone', '#/settings/system', '#/eq', '#/edits', '#/muted', '#/backup', '#/sources', '#/search/' + encodeURIComponent('夢')]) {
        await open(hash); const x = await page.evaluate(() => { const m = document.getElementById('main'), r = m.getBoundingClientRect(), l = []; if (m.scrollWidth > m.clientWidth + 1) l.push(`可以左右捲 ${m.scrollWidth - m.clientWidth}`)
          for (const e of m.querySelectorAll('button, input, .choose, h1')) { const b = e.getBoundingClientRect(); if (b.width && b.right > r.right + 1 && !e.closest('.strip, .index')) l.push('超出右邊 ' + (e.getAttribute('aria-label') || e.textContent).slice(0, 20)) }; return [...new Set(l)].slice(0, 4) })
        if (x.length) out.push(`${w} ${hash} ${x.join('、')}`) } }
    if (out.length) throw Error(out.join('\n      '))
  },
  async '標題很長的專輯，窄視窗也看得到曲名'() {
    const out = []; for (const [w, h] of [[640, 460], [701, 600], [760, 480], [900, 600], [1000, 700]]) { await size(w, h); await open('#/album/' + wordy, '.row'); const n = await page.evaluate(() => Math.round(document.querySelector('.album .row .what > .t').getBoundingClientRect().width)); if (n < 140) out.push(`${w}×${h} 只剩 ${n} px`) }
    same(out, [])
  },
  async '縮放視窗之後首頁沒有空格'() {
    if (SHELF) return
    await size(1440, 900); await open('#/home', '.home'); const gaps = () => page.evaluate(() => { const m = document.querySelector('.mosaic'); if (!m) return null; const c = getComputedStyle(m).gridTemplateColumns.split(' ').length, n = [...m.children].filter(e => e.offsetHeight).length; return (n + 3) % c })
    const all = []; for (const w of [1440, 1100, 950, 1440]) { await size(w, 900); await sleep(300); all.push(await gaps()) }
    for (let i = 0; i < 2; i++) { await page.evaluate(async () => (await import('/player.js')).toggleQueue()); await sleep(300); all.push(await gaps()) }
    if (all.some(x => x)) throw Error('最後一列多出 ' + JSON.stringify(all))
  },
  async '訊號路徑：結論在最上面，說得出缺什麼，看不出來時不說原樣輸出'() {
    await signal(EXACT); await page.locator('#sig').click(); same((await path())[0], ['結果', '原樣輸出', ''])
    await signal({ ...MANY }); const all = await path(); same(all[0].slice(0, 2), ['結果', '有調整：有損檔案、音量平衡、等化器、耳機模擬喇叭、音量、重新取樣、聲道、取樣格式、Windows 混音器'])
    same(all.slice(1).map(x => [x[0], !!x[2]]), [['檔案', true], ['解碼', false], ['音量平衡', true], ['等化器', true], ['耳機模擬喇叭', true], ['音量', true], ['重新取樣', true], ['聲道', true], ['輸出模式', true], ['裝置', true]])
    same(all.find(x => x[0] === '輸出模式')[2], '聲音會經過 Windows 混音器，可能被改動'); same(await page.evaluate(() => { const p = document.getElementById('pop').getBoundingClientRect(); return p.top >= 0 && p.bottom <= document.getElementById('sig').getBoundingClientRect().top }), true); await shot('路徑：很多')
    for (const [missing, says] of [[['depth'], '不確定：不知道裝置實際用了幾位元'], [['bits', 'mode'], '不確定：不知道檔案的位元數、是獨占還是共用']]) { await signal({ ...EXACT, exact: null, missing }); same((await path())[0][1], says) }
    // 只列有動到聲音的
    await signal(EXACT); same((await path()).map(x => x[0]), ['結果', '檔案', '解碼', '輸出模式', '裝置']); same((await path())[3][2], '直接送到裝置，不經過 Windows 混音器')
    await page.keyboard.press('Escape'); same([await page.locator('#pop').isHidden(), await page.evaluate(() => document.activeElement.id)], [true, 'sig'])
  },
  async 'Mac：訊號路徑、快速鍵、設定的字換成 Mac 的，多選時 ⌘A 全選，其他系統沒有'() {
    const mode = (ao, exclusive) => ({ ...EXACT, exact: exclusive, why: exclusive ? [] : ['mac'], steps: EXACT.steps.map(s => s.kind === 'mode' ? { ...s, ao, exclusive } : s) })
    await signal(mode('coreaudio', false)); await page.locator('#sig').click(); same([(await path())[0], (await path())[3]], [['結果', '有調整：Mac 混音器', ''], ['輸出模式', '共用', '聲音會經過 Mac 混音器；取樣率和裝置不同時由系統換算']])
    await signal(mode('coreaudio_exclusive', true)); same((await path())[3], ['輸出模式', '獨占', '直接送到裝置，不經過 Mac 混音器']); await page.keyboard.press('Escape')
    const mac = await browser.newContext({ locale: 'zh-TW', viewport: { width: 1280, height: 860 } }), p = await mac.newPage(); await mac.addInitScript(() => Object.defineProperty(navigator, 'platform', { value: 'MacIntel' }))
    let exclusive = false; const errors = []; p.on('pageerror', e => errors.push(e.message))
    await p.route('**/api/settings', async r => { const v = await (await r.fetch()).json(); await r.fulfill({ json: { ...v, exclusive } }).catch(() => {}) }); await p.route('**/api/do/output', r => { exclusive = r.request().postDataJSON().exclusive; return r.fulfill({ json: { ok: true } }) })
    await p.route('**/api/desk', async r => { const v = await (await r.fetch()).json(); await r.fulfill({ json: { ...v, available: true } }).catch(() => {}) })
    const rows = q => q.locator('.form > b').allTextContents(), has = async (q, t) => (await rows(q)).includes(t)
    try {
      await p.goto(PC + '/#/settings/play'); await p.locator('.form').waitFor(); same(await has(p, '重新取樣'), false)
      await p.getByRole('button', { name: '獨占', exact: true }).click(); await until(() => has(p, '重新取樣'), '獨占時有重新取樣')
      await p.goto(PC + '/#/settings/system'); await until(() => has(p, '關閉視窗後繼續播放'), 'Mac 的說法'); same(await has(p, '關閉視窗後留在系統匣'), false)
      await p.evaluate(() => dispatchEvent(new Event('rondo:keys'))); await p.locator('.keys dt').first().waitFor(); same((await p.locator('.keys dt').allTextContents()).filter(t => /[⌘⌥]|Ctrl|Alt/.test(t)), ['⌘ K', '⌥ ↑　⌥ ↓', '⌘ ←']); await p.keyboard.press('Escape')
      await p.goto(PC + '/#/tracks'); await p.locator('.row').first().waitFor(); await p.locator('.row').first().click({ modifiers: ['Meta'], position: { x: 4, y: 4 } }); await p.locator('body.picking').waitFor(); await p.keyboard.press('Meta+a')
      await until(() => p.evaluate(() => document.querySelectorAll('.row.sel').length > 5), '全選'); same(errors, [])
    } finally { await mac.close() }
    await open('#/settings/play', '.form'); same(await has(page, '重新取樣'), true); await open('#/settings/system', '.form'); same(await has(page, '關閉視窗後繼續播放'), false)
  },
  async '訊號路徑：播放中更新時，有焦點的、正要按的都不會被換掉'() {
    await signal({ ...MANY }); await page.locator('#sig').click(); const eq = page.locator('.path [data-kind=eq] button'); await eq.focus(); await eq.evaluate(e => { window.mine = e })
    const still = () => page.evaluate(() => [window.mine.isConnected, document.activeElement === window.mine, window.mine.innerText.split('\n').filter(Boolean).join('|')])
    await signal({ ...MANY, steps: MANY.steps.map(s => s.kind === 'eq' ? { ...s, preamp: -9 } : s) }); same(await still(), [true, true, '等化器|耳機　前級 -9.0 dB|照你的設定調整高低音'])
    await signal({ ...MANY, steps: MANY.steps.filter(s => s.kind !== 'level') }); same((await still()).slice(0, 2), [true, true]); same((await path()).some(x => x[0] === '音量平衡'), false)
    await signal(MANY); same([(await path()).map(x => x[0])[3], (await still())[1]], ['音量平衡', true])
    // 按下之後、放開之前列數變了，放開還是按到原本那一個
    const b = await eq.boundingBox(); await page.mouse.move(b.x + 20, b.y + 10); await page.mouse.down(); await signal({ ...MANY, steps: MANY.steps.filter(s => !['level', 'eq'].includes(s.kind)) }); same((await still())[0], true); await page.mouse.up()
    await until(() => page.evaluate(() => location.hash === '#/settings/play'), '到設定'); await until(async () => (await at()) === '等化器', '等化器那一列')
    // 有焦點的那一列沒有了：焦點還在這裡面
    await signal(MANY); await page.locator('#sig').click(); await page.locator('.path [data-kind=cross] button').focus(); await signal(EXACT); same(await page.evaluate(() => !!document.activeElement.closest('.path')), true); await page.keyboard.press('Escape')
  },
  async '訊號路徑：點一下到設定的那一列'() {
    for (const [kind, name] of [['level', '音量平衡'], ['eq', '等化器'], ['cross', '耳機模擬喇叭'], ['volume', '固定音量'], ['resample', '重新取樣'], ['mode', '輸出模式'], ['device', '輸出裝置']]) for (const from of ['#/home', '#/settings/play']) {
      if (await page.evaluate(() => location.hash) !== from) await open(from); await scroll(0); await signal(MANY); await page.locator('#sig').click(); const b = page.locator(`.path [data-kind=${kind}] button`); await b.focus(); await page.keyboard.press('Enter')
      await until(async () => await at() === name, `${from} 到「${name}」`)
      const seen = await page.evaluate(() => { const r = document.activeElement.getBoundingClientRect(), bar = document.getElementById('bar').getBoundingClientRect(), top = document.getElementById('top').getBoundingClientRect(); return r.top >= top.bottom && r.bottom <= bar.top && getComputedStyle(document.activeElement).outlineStyle !== 'none' }); same([kind, seen], [kind, true])
    }
    await shot('路徑：到設定'); await signal(MANY); await page.locator('#sig').click(); same(await page.locator('.path button').evaluateAll(l => l.map(e => e.parentNode.dataset.kind)), ['level', 'eq', 'cross', 'volume', 'resample', 'mode', 'device']); await page.keyboard.press('Escape')
    // 播放畫面開著時也到得了；迷你播放器沒有設定，不能按
    await open('#/settings/play', '.form'); await page.evaluate(async () => (await import('/player.js')).toggleNow()); await signal(MANY); if (await page.locator('#sig').isVisible()) { await page.locator('#sig').click(); await page.locator('.path [data-kind=mode] button').click(); await until(async () => await at() === '輸出模式', '從播放畫面') } else await page.evaluate(async () => (await import('/player.js')).toggleNow())
    const mini = await page.context().newPage(); await mini.goto(PC + '/?mini'); await mini.waitForSelector('#bar .now .t'); await mini.evaluate(async s => { const p = await import('/player.js'); p.feed({ type: 'state', state: { ...p.state, signal: s } }); document.getElementById('sig').click() }, MANY); same([await mini.locator('.path li').count() > 5, await mini.locator('.path button').count()], [true, 0]); await mini.close()
  },
  async '播到網路播放機：選得到、換歌、看得出哪些設定沒有作用、切回電腦照舊'() {
    if (!far) return
    await pc('/api/do/output', { device: 'auto' }); await pc('/api/do/volume', { to: 40 }); await pc('/api/do/play', { ids: songs.slice(0, 4) }); await open('#/home')
    // 背景找到之後，開著的選單自己多出它
    const out = page.locator('#bar .out'); await out.click(); const item = page.locator('#pop').getByRole('menuitem', { name: far.name }); await until(() => item.count(), '找到播放機', 15); { const all = await page.locator('#pop').getByRole('menuitem').allTextContents(); same([all[0], all.at(-1), all.includes(far.name)], ['● 系統預設', '用 IP 加入播放機', true]) } await shot('播放機：選單')
    await item.click(); await until(async () => (await state()).far?.link === 'on', '連上', 15); await until(async () => (await far.now()).playing, '接著在播放機播'); same(await page.locator('#far').isVisible(), false)
    await page.evaluate(async () => (await import('/ui.js')).act('next')); await until(async () => { const s = await state(), n = await far.now(); return s.index === 1 && s.playing && n.playing && n.uri.includes(`/${songs[1]}.`) }, '換歌')
    // 音量是播放機的，拉了才送
    same((await state()).volume, 50); await page.locator('#bar .vol input').fill('30'); await until(async () => (await far.now()).volume === 30, '音量送過去')
    await until(async () => (await state()).signal?.steps.some(x => x.kind === 'got'), '它說收到什麼'); await page.locator('#sig').click(); same((await path()).map(x => x[0]), ['結果', '檔案', '送出', '播放機收到']); same((await path())[0][1], '原檔直送'); same(await page.locator('#sig').evaluate(e => e.classList.contains('pure')), false); await shot('播放機：訊號路徑'); await page.keyboard.press('Escape')
    // 對播放機沒有作用的，看得到原本的值，按不到
    await open('#/settings/play', '.idle'); const off = await page.locator('.form > .off').evaluateAll(l => l.map(e => [e.previousElementSibling.textContent, e.inert])); same(off, ['輸出模式', '重新取樣', '記住音量', '固定音量', '音量平衡', '等化器', '耳機模擬喇叭'].map(x => [x, true])); same(await page.locator('.idle').textContent(), `播到 ${far.name} 時，下面這幾項沒有作用`); await shot('播放機：設定')
    const rest = page.getByLabel('睡眠定時到了，讓播放機待機').first(); same(await rest.isChecked(), true); await rest.click(); await until(async () => (await state()).far.rest === false, '關掉待機'); await rest.click(); await until(async () => (await state()).far.rest, '打開待機')
    // 從設定切回電腦
    await page.getByRole('combobox', { name: '輸出裝置' }).click(); await page.locator('#pop').getByText('系統預設', { exact: true }).click(); await until(async () => !(await state()).far, '回到電腦'); await until(async () => !(await far.now()).playing, '播放機停下來')
    await page.locator('.idle').waitFor({ state: 'detached' }); same([(await state()).volume, (await state()).index, await page.locator('.form > .off').count()], [40, 1, 0]); await until(async () => (await state()).playing, '電腦接著播')
    // 拖著音量時（例如手機上）換到播放機：手還沒放開，不能把電腦的大小聲送過去
    const id = (await pc('/api/outputs')).devices.find(d => d.description === far.name).name, bar = await page.locator('#bar .vol input').boundingBox(), y = bar.y + bar.height / 2
    await page.mouse.move(bar.x + bar.width * .4, y); await page.mouse.down(); await pc('/api/do/output', { device: id }); await until(async () => (await state()).far?.link === 'on', '再連上', 15); await until(() => page.evaluate(() => document.querySelector('#bar .vol input').value === '30'), '滑桿換成它的音量')
    await page.mouse.move(bar.x + bar.width * .95, y, { steps: 5 }); await sleep(300); same([(await far.now()).volume, await page.locator('#bar .vol input').inputValue()], [30, '30']); await page.mouse.up()
    await pc('/api/do/output', { device: 'auto' }); await until(async () => !(await state()).far, '又回到電腦'); same((await state()).volume, 40)
  },
  async '播放機斷線、被別人停掉：說得出怎麼了，按一下就回來'() {
    if (!far) return
    await pc('/api/do/output', { device: (await pc('/api/outputs/at', { at: far.url })).name }); await pc('/api/do/play', { ids: songs.slice(0, 4) }); await until(async () => (await state()).pos > 1 && (await state()).playing, '在播', 12)
    const strip = page.locator('#far'), says = async (text, seconds = 20) => until(async () => await strip.isVisible() && (await strip.locator('span').textContent()) === text, text, seconds)
    far.say('refuse 8'); await says(`${far.name} 斷線了，正在接回`); same(await page.locator('#bar .vol input').isDisabled(), true); await shot('播放機：斷線')
    await until(async () => !await strip.isVisible() && (await state()).far.link === 'on', '自己接回來', 25); same([(await state()).playing, (await state()).index, await page.locator('#bar .vol input').isDisabled()], [true, 0, false])
    await sleep(3000); far.say('clear'); await until(async () => !(await state()).playing, '被別人停掉', 12); await until(() => strip.isVisible(), '說一聲'); await shot('播放機：被拿走'); await strip.locator('button').first().click(); await until(async () => (await state()).playing && (await far.now()).playing, '拿回來'); await until(async () => !await strip.isVisible(), '收起來')
    // 收起來的不再出現，換了原因才又說
    const feed = far => page.evaluate(async far => { const p = await import('/player.js'); p.feed({ type: 'state', state: { ...p.state, playing: false, far: { ...p.state.far, ...far } } }) }, far)
    await feed({ why: 'standby' }); await says(`${far.name} 待機中`); same(await strip.locator('button').first().textContent(), '叫醒並播放'); await strip.getByRole('button', { name: '關閉' }).click(); same(await strip.isVisible(), false); await feed({ why: 'standby' }); same(await strip.isVisible(), false); await feed({ why: 'source' }); await says(`${far.name} 切到別的來源了`)
    for (const [w, t] of [['taken', `${far.name} 的播放清單被別的 App 換掉了`], ['reboot', `${far.name} 重新開過機，停在這裡`], ['folder', '連不到音樂資料夾，接回來會自己繼續'], ['failed', '連續好幾首播不了，先停下來']]) { await feed({ why: w }); await says(t) }
    await feed({ why: null, guest: { title: '夜に駆ける' } }); await says(`${far.name} 正在播別的 App 加的「夜に駆ける」`)
    // 防火牆：說得出怎麼處理
    await feed({ why: null, guest: null, blocked: true }); await says(`${far.name} 連不到這台電腦拿檔案`); await strip.getByRole('button', { name: '怎麼處理' }).click(); same(await page.locator('dialog .steps li').count(), 4); await shot('播放機：防火牆'); await page.keyboard.press('Escape')
    // 播放機自己固定輸出：這裡不能調
    await feed({ why: null, guest: null, blocked: false, adjustable: false }); same([await page.locator('#bar .vol input').isDisabled(), await page.locator('#bar .vol input').getAttribute('title')], [true, `${far.name} 的音量要在播放機上調`])
    // 睡眠定時的選單
    await page.evaluate(async () => { const { act } = await import('/ui.js'); await act('sleep', { mode: 'time', minutes: 30 }) }); await page.locator('#bar .nap').click(); same(await page.locator('#pop').getByRole('menuitem', { name: `到時讓 ${far.name} 待機` }).textContent(), `● 到時讓 ${far.name} 待機`); await page.keyboard.press('Escape'); await pc('/api/do/sleep', { mode: 'off' })
    await pc('/api/do/output', { device: 'auto' }); await until(async () => !await strip.isVisible(), '切回電腦就沒有了'); await pc('/api/do/play', { ids: songs }); await until(async () => (await state()).playing && (await state()).pos > 1, '電腦又在播'); await sleep(500)
  },
  async '拉過音量之後，在播放機上調的看得到；換到別台又換回來，按方向鍵不會變大聲'() {
    if (!far) return
    const id = (await pc('/api/outputs/at', { at: far.url })).name, bar = page.locator('#bar .vol input'), shows = async (v, what) => until(async () => await bar.inputValue() === String(v), what, 12)
    // 別的 App 或機器上的旋鈕
    const knob = async v => { const x = await (await fetch(far.url)).text(), c = new URL(/<controlURL>([^<]*Volume[^<]*)</.exec(x)[1], far.url), kind = 'urn:av-openhome-org:service:Volume:1'; same((await fetch(c, { method: 'POST', headers: { SOAPACTION: `"${kind}#SetVolume"` }, body: `<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:SetVolume xmlns:u="${kind}"><Value>${v}</Value></u:SetVolume></s:Body></s:Envelope>` })).status, 200) }
    await pc('/api/do/output', { device: 'auto' }); await pc('/api/do/volume', { to: 90 }); await pc('/api/do/output', { device: id }); await until(async () => (await state()).far?.link === 'on', '連上', 15)
    const { x, y, width, height } = await bar.boundingBox(); await page.mouse.click(x + width * .2, y + height / 2); const mine = +await bar.inputValue(); await until(async () => (await far.now()).volume === mine, '點了就調'); same(await page.evaluate(() => document.activeElement.type), 'range')
    await sleep(2500); await knob(12); await shows(12, '滑桿還有焦點，也跟上')
    await page.keyboard.press('ArrowRight'); await until(async () => (await far.now()).volume === 13, '方向鍵從現在的大小算')
    await pc('/api/do/output', { device: 'auto' }); await shows(90, '電腦的音量'); await pc('/api/do/output', { device: id }); await shows(13, '換回來是它的音量'); await until(async () => (await state()).far?.link === 'on', '再連上', 15)
    await page.keyboard.press('ArrowRight'); await until(async () => (await far.now()).volume !== 13, '又按一下'); same((await far.now()).volume, 14)
    // 停在設定頁，從別的地方換輸出：那一頁說的跟著變
    await open('#/settings/play', '.idle'); await pc('/api/do/output', { device: 'auto' }); await page.locator('.idle').waitFor({ state: 'detached' }); await pc('/api/do/output', { device: id }); await page.locator('.idle').waitFor()
    await pc('/api/do/output', { device: 'auto' }); await pc('/api/do/volume', { to: 40 }); await until(async () => !(await state()).far, '回到電腦')
  },
  async '刪掉的標籤在「最近刪除」拿得回來'() {
    const name = '要刪的標籤', t = await pc('/api/tags', { name, kind: 'track', ids: songs.slice(0, 2) }), id = (await pc('/api/pl')).tags.find(x => x.name === name).id
    await open('#/tag/' + id, '.acts'); await page.locator('.acts .dots').first().click(); await page.locator('#pop').getByText('刪除', { exact: true }).click(); await until(async () => !(await pc('/api/pl')).tags.some(x => x.id === id), '刪掉')
    await open('#/lists', '.head .dots'); await page.locator('.head .dots').click(); await page.locator('#pop').getByText('最近刪除').click(); const row = page.locator('dialog .undo > div', { hasText: name }); same((await row.locator('small').textContent()).startsWith('標籤'), true)
    await row.getByRole('button', { name: '復原' }).click(); await until(async () => (await pc('/api/pl')).tags.find(x => x.id === id)?.tracks === 2, '拿回來'); await page.keyboard.press('Escape'); await pc('/api/tags/' + id, { delete: true })
  },
  async '合併、設為主要、拆開版本：說一聲，按復原就回來'() {
    const all = (await pc('/api/browse/albums')).filter(a => a.title.length < 30); let two = []; for (const a of all) { if (two.some(x => x.title === a.title) || (await pc('/api/editions/' + a.id)).list.length > 1 || all.filter(x => x.title === a.title).length > 1) continue; two.push(a); if (two.length === 2) break }
    const [a, b] = two, list = async id => (await pc('/api/editions/' + id)).list.map(x => x.id).sort(), toast = page.locator('#toast'), more = async (id, name) => { await open('#/album/' + id, '.album .dots'); await page.locator('.album .dots').first().click(); await page.locator('#pop').getByRole('menuitem', { name, exact: true }).click() }
    // 電腦回答之後畫面會再重畫一次，重畫時會收起選單：等那一次畫好再按下一個
    const redrawn = async f => {
      await page.evaluate(() => { document.body.dataset.wait = ''; addEventListener('rondo:changed', () => { delete document.body.dataset.wait; document.getElementById('main').firstElementChild.dataset.old = '' }, { once: true, capture: true }) })
      await f(); await until(async () => !await page.locator('body[data-wait], #main > [data-old]').count(), '重畫')
    }
    const both = [a.id, b.id].sort(), undo = async (id, want) => { await redrawn(() => toast.getByRole('button', { name: '復原' }).click()); await until(async () => JSON.stringify(await list(id)) === JSON.stringify(want), '復原') }
    const merge = async () => { await more(a.id, '合併版本'); await page.locator('dialog input').fill(b.title); await page.keyboard.press('Enter'); await redrawn(() => page.locator('dialog button', { hasText: b.title }).first().click()); await until(async () => (await list(a.id)).length === 2, '合併') }
    await merge(); await until(async () => (await toast.textContent()).startsWith(`已把「${b.title}」併入「${a.title}」`), '說一聲'); await undo(a.id, [a.id]); await until(async () => !await page.locator('dialog').count(), '關掉')
    await merge(); const other = (await pc('/api/editions/' + a.id)).list.find(x => !x.main).id; await more(other, '設為主要版本'); await until(async () => /已設為主要版本/.test(await toast.textContent()), '說設好了'); same((await pc('/api/editions/' + other)).list[0].id, other); await redrawn(() => toast.getByRole('button', { name: '復原' }).click()); await until(async () => (await pc('/api/editions/' + other)).list[0].id !== other, '復原主要')
    await more(other, '拆開這個版本'); await until(async () => /已拆開/.test(await toast.textContent()), '說拆開了'); same(await list(a.id), [a.id]); await undo(a.id, both); await pc('/api/editions', { do: 'auto', ids: both })
  },
  async '合併版本的搜尋：先找的晚回來，不會蓋掉後找的'() {
    const [a, b] = (await pc('/api/browse/albums')).filter(a => a.title.length < 30), slow = r => r.request().url().includes(encodeURIComponent(a.title)); let late = 0
    await page.route('**/api/search*', async r => { if (!slow(r)) return r.continue(); const v = await r.fetch(); await sleep(800); await r.fulfill({ response: v }); late++ })
    try {
      await open('#/album/' + a.id, '.album .dots'); await page.locator('.album .dots').first().click(); await page.locator('#pop').getByRole('menuitem', { name: '合併版本', exact: true }).click()
      const list = page.locator('dialog .picks'); await page.locator('dialog input').fill(b.title); await page.keyboard.press('Enter'); await list.locator('button', { hasText: b.title }).first().waitFor(); const was = await list.innerText()
      await until(() => late, '先找的回來'); await sleep(200); same(await list.innerText(), was)
    } finally { await page.unroute('**/api/search*'); await page.evaluate(() => document.querySelector('dialog')?.close()) }
  },
  async '專輯筆記：寫了看得到、分行、搜得到，清空就沒有'() {
    const id = (await pc('/api/rows?ids=' + songs[0]))[0].album_id, menu = async what => { await page.locator('.album .dots').first().click(); await page.locator('#pop').getByText(what, { exact: true }).click(); await page.locator('dialog textarea').waitFor() }, box = page.getByLabel('筆記', { exact: true }), store = () => page.locator('dialog .btn.main').click()
    await open('#/album/' + id, '.album .dots'); same(await page.locator('.jot').count(), 0)
    await menu('寫筆記'); same(await box.evaluate(e => e === document.activeElement), true); await box.fill('C86 會場買的\n有簽名'); await store(); await page.locator('.jot p').waitFor(); same(await page.locator('.jot p').innerText(), 'C86 會場買的\n有簽名'); await shot('note')
    await open('#/search/' + encodeURIComponent('簽名'), '#main h2'); await until(() => page.locator(`#main a[href="#/album/${id}"]`).first().isVisible(), '搜得到')
    await open('#/album/' + id, '.jot'); await menu('改筆記'); same(await box.inputValue(), 'C86 會場買的\n有簽名'); await box.fill(''); await store(); await until(async () => !await page.locator('.jot').count(), '清空就沒有')
    await page.locator('#toast').getByRole('button', { name: '復原' }).click(); await page.locator('.jot p').waitFor(); await pc('/api/edit', { kind: 'album', ids: [id], set: { note: null } })
  },
  async '專輯「廠牌」：只差大小寫的算同一家，選了只剩那一家，返回時記住'() {
    const some = (await pc('/api/browse/albums')).slice(0, 4).map(a => a.id), set = async (ids, label) => pc('/api/edit', { kind: 'album', ids, set: { label } }), n = async () => Number((await page.locator('#main .count').textContent()).replaceAll(',', ''))
    const same3 = async () => (await pc('/api/browse/albums')).filter(a => /^測試唱片x$/i.test(a.label)).length
    await set(some.slice(0, 2), '測試唱片X'); await set([some[2]], '測試唱片x'); await set([some[3]], '另一家')
    try {
      await until(async () => await same3() === 3, '廠牌改好'); await open('#/home'); await open('#/albums', '[data-album]'); const all = await n(), pick = async text => { await page.locator('#main .tools').getByRole('combobox', { name: '廠牌' }).click(); await page.locator('#pop').getByText(text, { exact: true }).click(); await sleep(150) }
      await pick('測試唱片X'); same(await n(), 3); await shot('label'); await page.evaluate(() => { location.hash = '#/people' }); await sleep(400); await page.goBack(); await until(async () => await n() === 3, '返回還記得'); await pick('所有廠牌'); same(await n(), all)
    } finally { await set(some, null) }
  },
  async '見面禮：說整理出多少，收起來之後不再出現'() {
    const g = await pc('/api/gift'), card = page.locator('.gift'); same([g.songs >= 50, g.albums > 0], [true, true]); await open('#/home', '.gift'); same((await card.locator('h2').textContent()).includes(g.songs.toLocaleString()), true)
    const who = g.voice || g.singer; if (who) same(await card.getByRole('link', { name: who.name }).first().getAttribute('href'), '#/person/' + who.id); await shot('gift')
    for (const w of [1280, 500]) { await size(w, 800); same(await page.evaluate(() => { const m = document.getElementById('main'); return m.scrollWidth <= m.clientWidth }), true) }; await size(1280, 800)
    await card.getByRole('button', { name: '收起來' }).click(); await until(async () => !await card.count(), '收起來'); same(await pc('/api/gift'), null); await open('#/albums', '[data-album]'); await open('#/home', '.home'); await sleep(400); same(await card.count(), 0)
  },
  async '盒子貼紙：從專輯加進去，印得出來，掃了開那張；沒有的說找不到'() {
    const row = (await pc('/api/rows?ids=' + songs[0]))[0], id = row.album_id, was = await pc('/api/remote'); if (!was.on) await pc('/api/remote', { on: true }); await pc('/api/remote/host', { host: 'rondo.example.ts.net' })
    try {
      await open('#/stickers', '#main .empty'); await open('#/album/' + id, '.album .dots'); await page.locator('.album .dots').first().click(); await page.locator('#pop').getByText('加到盒子貼紙', { exact: true }).click()
      await page.locator('.sticker > svg').waitFor(); same([await page.locator('.sticker').count(), (await page.locator('.sticker b').textContent()).length > 0], [1, true]); await shot('sticker')
      const { list } = await pc('/api/stickers', { ids: [id] }); same([list.length, list[0].code.length, list[0].qr.size > 20], [1, 8, true])
      await page.emulateMedia({ media: 'print' }); same(await page.evaluate(() => { const r = document.querySelector('.sticker').getBoundingClientRect(), seen = e => e && getComputedStyle(e).display !== 'none'; return [Math.round(r.width / 96 * 25.4), Math.round(r.height / 96 * 25.4), r.top < 60, seen(document.getElementById('top')), seen(document.getElementById('bar')), seen(document.querySelector('.sticker button'))] }), [62, 30, true, false, false, false]); await shot('sticker-print'); await page.emulateMedia({ media: null })
      await open('#/cd/' + list[0].code, '.album .dots'); await until(async () => await page.evaluate(() => location.hash) === '#/album/' + list[0].id, '開那張')
      await open('#/cd/ZZZZZZZZ', '#main .empty'); same((await page.locator('#main .empty').textContent()).startsWith('找不到'), true)
      await open('#/stickers', '.sticker'); await page.locator('.sticker button').click(); await until(async () => !await page.locator('.sticker').count(), '拿掉')
    } finally { await page.emulateMedia({ media: null }); await pc('/api/remote/host', { host: was.host || '' }); if (!was.on) await pc('/api/remote', { on: false }) }
  },
  async '前奏猜謎：四選一、說對錯、最後有成績，不動清單也不算播放次數'() {
    const all = (await pc('/api/browse/works')).slice(0, 4), before = (await pc('/api/stats')).plays, queue = (await state()).queue?.length, two = [0, 1].map(i => ({ id: songs[i], title: '曲' + i, artist: '甲', choices: [0, 1, 2, 3].map(n => ({ key: 'k' + n, title: '作品' + n, ...(n === i && { right: true }) })) }))
    await page.route('**/api/quiz', r => r.fulfill({ json: { seconds: 10, list: two } })); same(all.length >= 0, true)
    try {
      await open('#/quiz', '.quiz'); await page.getByRole('button', { name: '開始', exact: true }).click(); await page.locator('.choices button').first().waitFor(); await until(async () => !(await state()).playing, '先暫停')
      await page.locator('.choices button').nth(0).click(); same([(await page.locator('.quiz .after p').textContent()).startsWith('答對了'), await page.locator('.choices .yes').count()], [true, 1]); await shot('quiz')
      await page.getByRole('button', { name: '下一題' }).click(); await page.locator('.choices button').nth(3).click(); same([(await page.locator('.quiz .after p').textContent()).startsWith('答錯了'), await page.locator('.choices .no').count()], [true, 1])
      await page.getByRole('button', { name: '看成績' }).click(); same(await page.locator('.score').textContent(), '答對 1 題，共 2 題'); same([(await pc('/api/stats')).plays, (await state()).queue?.length], [before, queue])
    } finally { await page.unroute('**/api/quiz'); await open('#/home') }
  },
  async '點歌：客人掃了能搜尋、加到最後面，不能做別的；收回就回到配對畫面'() {
    const was = await pc('/api/remote'); if (!was.on) await pc('/api/remote', { on: true }); await pc('/api/remote/host', { host: 'rondo.example.ts.net' }); await pc('/api/do/play', { ids: songs.slice(0, 2) })
    const [t] = await pc('/api/rows?ids=' + songs[4]), phone = await browser.newContext({ viewport: { width: 390, height: 760 } }), g = await phone.newPage()
    try {
      await open('#/settings/phone', '.form label'); await page.getByRole('button', { name: '開始點歌', exact: true }).click(); await page.locator('dialog .code').waitFor(); await shot('party'); const code = (await page.locator('dialog .code').textContent()).replace(' ', '')
      const at = `http://127.0.0.1:${(await pc('/api/remote')).port}/`; await g.goto(at + '#' + code); const box = g.getByRole('searchbox'); await box.waitFor(); await g.locator('.now b').waitFor(); same(new URL(g.url()).hash, '')
      await page.keyboard.press('Escape'); await page.getByText('開放中，1 人加入', { exact: true }).waitFor()
      await box.fill(t.title); const row = g.locator('.song', { hasText: t.title }).filter({ has: g.getByRole('button') }).first(); await row.getByRole('button', { name: '點這首' }).click(); await until(async () => (await queue()).length === 3, '加到最後面'); await g.getByRole('button', { name: '排隊中' }).first().waitFor()
      same([(await g.evaluate(() => document.documentElement.scrollWidth <= innerWidth)), await g.evaluate(async () => (await fetch('/api/do/next', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' })).status)], [true, 401]); if (process.env.SHOT) await g.screenshot({ path: `${process.env.SHOT}-guest.png` })
      await page.getByRole('button', { name: '全部收回', exact: true }).click(); await page.getByRole('button', { name: '開始點歌', exact: true }).waitFor(); await until(() => g.locator('#code').isVisible(), '回到配對畫面', 12)
    } finally { await phone.close(); await pc('/api/remote/party', { on: false }); await pc('/api/remote/host', { host: was.host || '' }); if (!was.on) await pc('/api/remote', { on: false }); await pc('/api/do/play', { ids: songs }) }
  },
  async '早上自動放歌：設好時間、星期、音量，試一次會小聲放起來，時間到就停'() {
    const was = await pc('/api/alarm'), before = (await state()).volume, { id } = await pc('/api/pl', { name: '早上放的', add: { ids: songs.slice(0, 4) } }) // 每日推薦抽到的歌，這裡不一定有檔案
    try {
      await open('#/settings/play', '.alarm'); const box = page.locator('.alarm'), on = box.getByRole('checkbox', { name: '早上自動放歌' }); same(await box.locator('.one').count(), 0); await on.check(); await box.getByRole('button', { name: '現在試一次' }).waitFor()
      await box.getByLabel('幾點開始放').fill('06:45'); await until(async () => (await pc('/api/alarm')).at === 405, '時間'); await box.getByRole('button', { name: '星期日' }).click(); await until(async () => !(await pc('/api/alarm')).days[0], '星期日不響'); same((await pc('/api/alarm')).days, [false, true, true, true, true, true, true])
      await box.getByRole('slider', { name: '音量' }).fill('12'); await until(async () => (await pc('/api/alarm')).volume === 12, '音量'); await box.getByRole('combobox', { name: '放什麼' }).click(); await page.locator('#pop').getByText('早上放的', { exact: true }).click(); await until(async () => (await pc('/api/alarm')).list === id, '選清單'); await shot('alarm')
      await box.getByRole('button', { name: '現在試一次' }).click(); await until(async () => { const s = await state(); return s.playing && s.volume === 12 && s.sleep?.mode === 'time' }, '小聲放起來'); same((await queue()).sort(), songs.slice(0, 4).sort())
      for (const w of [1280, 500]) { await size(w, 800); same(await page.evaluate(() => { const m = document.getElementById('main'); return m.scrollWidth <= m.clientWidth }), true) }
    } finally { await size(1280, 800); const { loudest, last, ...set } = was; await pc('/api/alarm', set); await pc('/api/pl/' + id, { delete: true }); await pc('/api/do/sleep', { mode: 'off' }); await pc('/api/do/volume', { to: before }); await pc('/api/do/play', { ids: songs }) }
  },
  async '那一季的歌：換季、換年，播的就是那幾首；沒有開播日期時說怎麼補'() {
    const work = (await pc('/api/browse/works'))[0], one = (year, q, ids) => ({ year, q, works: [{ key: work.key, title: work.title, songs: ids.map((id, i) => [id, i]) }] })
    let give = { ready: true, list: [one(2011, 1, [songs[4]]), one(2010, 2, songs.slice(0, 2)), one(2010, 1, [songs[3]])] }; await page.route('**/api/seasons', r => r.fulfill({ json: give }))
    try {
      await open('#/works', '.card'); await page.getByRole('link', { name: '那一季的歌' }).click(); await page.locator('.season .row').first().waitFor(); same(await page.locator('.season .row').count(), 1)
      await page.locator('#main .tools').getByRole('combobox', { name: '年份' }).click(); await page.locator('#pop').getByText('2010 年', { exact: true }).click(); await until(() => page.evaluate(() => location.hash === '#/season/2010-1'), '換年')
      await page.locator('#main .tabs').getByRole('button', { name: '春' }).click(); await until(async () => await page.locator('.season .row').count() === 2, '換季'); same(await page.locator('.season .row .time').allTextContents(), ['片頭曲', '片尾曲']); await shot('season')
      await page.getByRole('button', { name: '播放', exact: true }).first().click(); await until(async () => JSON.stringify(await queue()) === JSON.stringify(songs.slice(0, 2)), '播那幾首')
      give = { ready: false, list: [] }; await open('#/home'); await open('#/season', '#main .empty'); same((await page.locator('#main .empty').textContent()).startsWith('要有動畫的開播日期'), true)
    } finally { await page.unroute('**/api/seasons'); await pc('/api/do/play', { ids: songs }) }
  },
  async '翻掃圖：有掃圖才有按鈕，方向鍵、按鈕、滑都能翻，點一下放大'() {
    const id = (await pc('/api/rows?ids=' + songs[0]))[0].album_id, seen = new Set(), num = page.locator('.scans .count'), at = n => until(async () => await num.textContent() === n, n)
    const pic = w => `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="1600"><rect width="100%" height="100%" fill="#456"/></svg>`
    await open('#/album/' + id, '.album .dots'); await sleep(300); same(await page.getByRole('button', { name: /翻掃圖/ }).count(), 0)
    await page.route('**/api/scans/**', r => { const n = r.request().url().split('/api/scans/')[1].split('/')[1]; if (n == null) return r.fulfill({ json: { n: 12 } }); seen.add(+n); return r.fulfill({ contentType: 'image/svg+xml', body: pic(2400) }) })
    try {
      await open('#/album/' + id, '.album .dots'); await page.getByRole('button', { name: '翻掃圖　12 頁' }).click(); await at('1 / 12'); await until(() => seen.has(1), '先載入下一頁'); same([...seen].sort(), [0, 1]); await shot('scans')
      await page.keyboard.press('ArrowRight'); await at('2 / 12'); await page.getByRole('button', { name: '下一頁' }).click(); await at('3 / 12'); await page.keyboard.press('End'); await at('12 / 12'); same(await page.getByRole('button', { name: '下一頁' }).isDisabled(), true); await page.keyboard.press('Home'); await at('1 / 12')
      await page.locator('.leaves').evaluate(e => e.scrollTo({ left: e.clientWidth * 4, behavior: 'instant' })); await at('5 / 12'); same(await page.locator('.leaves img[src]').count() <= 7, true)
      const img = page.locator('.leaves figure').nth(4).locator('img'); await until(() => img.evaluate(e => e.complete && e.naturalWidth > 0), '載入'); same(await img.evaluate(e => { const a = e.getBoundingClientRect(), b = e.parentNode.getBoundingClientRect(); return [a.height <= b.height + 1, a.width <= b.width + 1, Math.abs(a.width / a.height - 1.5) < .02] }), [true, true, true]); const w = () => img.evaluate(e => e.clientWidth), small = await w(); await img.click(); same(await w() > small, true); await img.click(); same(await w(), small)
      await size(500, 700); await at('5 / 12'); await sleep(200); same(await page.locator('.leaves').evaluate(e => Math.round(e.scrollLeft / e.clientWidth)), 4); await page.keyboard.press('Escape'); await until(async () => !await page.locator('dialog').count(), '關掉')
    } finally { await page.unroute('**/api/scans/**'); await size(1280, 800) }
  },
  async '找不到檔案的最愛：有才出現，列得出是哪幾首'() {
    await open('#/settings/library', '.form label'); same(await page.getByText('找不到檔案的最愛', { exact: true }).count(), 0)
    await page.route('**/api/likes/lost', r => r.fulfill({ json: [{ title: '不見的歌', artist: '甲', path: 'D:\\音樂\\不見.flac' }] }))
    try { await open('#/home'); await open('#/settings/library', '.form label'); await page.getByRole('button', { name: '查看找不到檔案的最愛' }).click(); same((await page.locator('dialog .gone').innerText()).split('\n'), ['不見的歌', '甲　D:\\音樂\\不見.flac']); await page.keyboard.press('Escape') } finally { await page.unroute('**/api/likes/lost') }
  },
  async '歌曲接龍：選另一首，看得到中間是誰，存成清單；接不起來的說接不起來'() {
    const [a, b] = await pc('/api/rows?ids=' + songs.slice(0, 2)), who = '接龍測試的人', n = (await pc('/api/pl')).lists.length
    await pc('/api/edit', { kind: 'track', ids: [a.id, b.id], set: { lyricist: [{ name: who }] } })
    try {
      await until(async () => (await pc(`/api/chain?from=${a.id}&to=${b.id}&more=0&seed=1`)).length > 1, '接得起來')
      await open('#/album/' + a.album_id, `.row[data-track="${a.id}"]`); await page.locator(`.row[data-track="${a.id}"] .more`).click(); await page.locator('#pop').getByText('接龍到另一首', { exact: true }).click()
      const box = page.locator('dialog input[type=search]'); await box.fill(b.title); await box.press('Enter'); await page.locator('dialog .pick button').first().click(); await until(() => page.evaluate(x => location.hash.startsWith(x), `#/chain/${a.id}/`), '選好就走'); await until(async () => !await page.locator('dialog').count(), '選歌框關掉'); await page.evaluate(h => { location.hash = h }, `#/chain/${a.id}/${b.id}`)
      await until(async () => await page.locator(`.chain .row[data-track="${b.id}"]`).count() && await page.locator('.chain .row').count() === 2, '換到指定的那一條'); same(await page.locator('.chain .via').count(), 1); await shot('chain')
      await page.getByRole('button', { name: '多放很多', exact: true }).click(); await until(async () => await page.locator('.chain .row').count() >= 2, '多放'); await page.getByRole('button', { name: '換一條', exact: true }).click(); await sleep(300)
      await page.getByRole('button', { name: '存成播放清單', exact: true }).click(); await page.locator('dialog .btn.main').click(); await until(async () => (await pc('/api/pl')).lists.length === n + 1, '存成清單')
      await open(`#/chain/${a.id}/99999999`, '#main .empty'); same((await page.locator('#main .empty').textContent()).startsWith('這兩首接不起來'), true)
    } finally { await pc('/api/edit', { kind: 'track', ids: [a.id, b.id], set: { lyricist: null } }); for (const l of (await pc('/api/pl')).lists.slice(n)) if (l.name.includes(' → ')) await pc('/api/pl/' + l.id, { delete: true }) }
  },
  async '年份清空再存：再打開是空的，不是 0；很長的英數名稱換行，不會切掉'() {
    const row = (await pc('/api/rows?ids=' + songs[0]))[0], id = row.album_id, word = 'Pneumono'.repeat(25)
    await open('#/album/' + id, '.album .dots'); const fix = async () => { await page.locator('.album .dots').first().click(); await page.locator('#pop').getByText('更正專輯', { exact: true }).click(); await page.locator('dialog .fix').waitFor() }, year = page.getByLabel('年份', { exact: true })
    await fix(); same(+await year.inputValue() > 0, true); await year.fill(''); await page.locator('dialog .btn.main').click(); await until(async () => !await page.locator('dialog').count(), '存好')
    await fix(); same(await year.inputValue(), ''); await page.keyboard.press('Escape'); await open('#/edits', '.edits > div'); same((await page.locator('.edits > div').allTextContents()).some(t => /年份0/.test(t)), false)
    await pc('/api/edit', { kind: 'album', ids: [id], set: { year: null, artist: [{ name: word }] } })
    try { for (const [w, h] of [[1280, 800], [500, 700]]) { await size(w, h); await open('#/album/' + id, '.album .sub'); await until(async () => (await page.locator('.album .who').first().textContent()).includes(word), '換了名稱'); same(await page.evaluate(() => { const m = document.getElementById('main'), e = document.querySelector('.album .sub .who').getBoundingClientRect(); return [m.scrollWidth <= m.clientWidth, e.right <= innerWidth] }), [true, true]) } } finally { await pc('/api/edit', { kind: 'album', ids: [id], set: { artist: null } }) }
  },
  async '訊號路徑：送給播放機的三種結論分得清，它說的不同也看得到'() {
    const from = { kind: 'file', codec: 'ape', bits: 16, rate: 44100, channels: 2 }, sent = { kind: 'send', name: 'U2', codec: 'wav', bits: 16, rate: 44100, channels: 2 }, got = { kind: 'got', name: 'U2', bits: 16, rate: 44100, differs: [] }, base = { exact: null, why: [], missing: [], name: 'U2', to: 'WAV', differs: [] }
    // 電腦在播的話，換歌時真的狀態會蓋掉放進去的
    if ((await state()).playing) await pc('/api/do/toggle', {}); await until(async () => !(await state()).playing, '先停下來'); await sleep(300)
    await signal({ ...base, sent: 'same', steps: [from, { kind: 'convert', to: 'WAV', why: 'format', exact: true }, sent, got] }); await page.locator('#sig').click(); same((await path()).map(x => x.slice(0, 2)), [['結果', '換成 WAV，每個取樣都相同'], ['檔案', 'APE　16 bit　44.1 kHz　2 聲道'], ['轉換', 'WAV'], ['送出', 'WAV　16 bit　44.1 kHz　2 聲道'], ['播放機收到', '16 bit　44.1 kHz']]); same((await path())[2][2], '播放機不一定認得原本的格式')
    await signal({ ...base, sent: 'changed', steps: [from, { kind: 'convert', to: 'WAV', why: 'inside' }, sent] }); same((await path())[0][1], '換成 WAV，和原檔不同')
    await signal({ ...base, sent: 'raw', differs: ['rate'], steps: [from, sent, { ...got, rate: 48000, differs: ['rate'] }] }); same([(await path())[0][1], (await path())[3]], ['原檔直送，但播放機說收到的不一樣', ['播放機收到', '16 bit　48 kHz', '和送出的不同']]); await shot('播放機：說的不同'); await page.keyboard.press('Escape')
  },
  async '加播放機：位址不對說找不到，留著可以改；播放體檢看到的就是存下的'() {
    if (!far) return
    await open('#/settings/play', '.form'); await page.getByRole('button', { name: '用 IP 加入' }).first().click(); const box = page.locator('dialog input'); await box.fill('127.0.0.9'); await page.locator('dialog .btn.main').click(); await until(async () => /這個位址沒有找到播放機/.test(await page.locator('#toast').textContent()), '說找不到', 12); same(await box.inputValue(), '127.0.0.9')
    await box.fill(far.url); await page.locator('dialog .btn.main').click(); await until(async () => (await state()).far?.link === 'on', '加好就選它', 15); await until(async () => !await page.locator('dialog').count(), '收起來'); await pc('/api/do/output', { device: 'auto' })
    await open('#/settings/system', '.form'); await page.getByRole('button', { name: '播放體檢' }).click(); const text = await page.locator('dialog .report').textContent(); if (!/^Rondo 播放體檢\n[\s\S]*秒沒有回應，自己接回來了/.test(text) || text.includes(far.name) || /\d+\.\d+\.\d+\.\d+/.test(text)) throw Error(text); await shot('播放機：體檢'); await page.locator('dialog .btn.main').click(); await until(async () => /已儲存/.test(await page.locator('#toast').textContent()), '存檔')
    const kept = readdirSync(join(dir, 'reports')).filter(f => f.startsWith('Rondo-播放體檢-')); same([kept.length, readFileSync(join(dir, 'reports', kept[0]), 'utf8') === text], [1, true])
  },
  async '聽歌統計：作品、第一次聽到的人，和前一段同期的比較'() {
    const day = (y, m, d, h = 0) => new Date(y, m - 1, d, h).getTime(), past = (kind, a, b, now) => page.evaluate(async x => { const { past } = await import('/stats.js'); return past(x[0], [new Date(x[1]), new Date(x[2])], new Date(x[3])).map(Number) }, [kind, a, b, now])
    same(await past('year', day(2026, 1, 1), day(2027, 1, 1), day(2026, 3, 1)), [day(2025, 1, 1), day(2025, 3, 1)])
    same(await past('year', day(2025, 1, 1), day(2026, 1, 1), day(2026, 3, 1)), [day(2024, 1, 1), day(2025, 1, 1)])
    // 三月三十日時，二月已經整個過完
    same(await past('month', day(2026, 3, 1), day(2026, 4, 1), day(2026, 3, 30)), [day(2026, 2, 1), day(2026, 3, 1)])
    const [p] = await pc('/api/browse/people'), asked = []; let old = 812
    await page.route('**/api/stats?*', async r => { asked.push(new URL(r.request().url()).searchParams); await r.fulfill({ json: { n: 1034, songs: 3, dur: 9000, first: 1, last: 2, before: old, tracks: [], albums: [], composers: [], people: [{ ...p, hits: 9 }], fresh: [{ ...p, hits: 4 }], works: [{ key: 'x', title: '星の庭', kind: 'anime', year: 2022, n: 2, cover: null, hits: 7 }] } }) })
    try {
      await open('#/stats/year', '.stats .strip'); const text = await page.locator('#main').innerText()
      for (const x of ['1,034 次', '前一年同期 812 次', '第一次聽到', '作品', '星の庭', '7 次']) if (!text.includes(x)) throw Error(`沒有「${x}」：${text}`)
      same([asked[0].has('since'), +asked[0].get('until') <= +asked[0].get('from')], [true, true]); await shot('統計')
      old = null; await open('#/stats/year/2020-01-01', '.stats .strip'); same((await page.locator('#main').innerText()).includes('前一年'), false)
    } finally { await page.unrouteAll({ behavior: 'wait' }) }
  },
  async '很快換頁，最後停在最後按的那頁'() {
    for (let i = 0; i < 3; i++) for (const h of ['albums', 'people', 'tracks', 'lists', 'home', 'people']) { await page.evaluate(h => { location.hash = '#/' + h }, h); await sleep(15) }
    await sleep(900); same(await page.locator('#main h1').first().textContent(), '人物'); same(await page.locator('#nav [aria-current]').textContent(), '人物')
  },
  async '來回換頁 40 次，記憶體不會一直增加'() {
    if (engine !== 'chromium') return
    const cdp = await page.context().newCDPSession(page); await cdp.send('Performance.enable'); const p = (await pc('/api/browse/people'))[0].id
    const round = async n => { for (let i = 0; i < n; i++) for (const h of ['#/home', '#/albums', '#/album/' + (i + 1), '#/people', '#/person/' + p, '#/tracks', '#/stats/all', '#/settings', '#/eq', '#/rule/new', '#/search/a']) { await page.evaluate(h => { location.hash = h }, h); await sleep(110) } await open('#/lists', '.head'); await sleep(500) }
    const use = async () => { for (let i = 0; i < 3; i++) { await cdp.send('HeapProfiler.collectGarbage'); await sleep(100) } const m = Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(x => [x.name, x.value])); return { nodes: m.Nodes, on: m.JSEventListeners, mb: +(m.JSHeapUsedSize / 1e6).toFixed(1) } }
    await round(6); const a = await use(); await round(17); const b = await use(); await round(17); const c = await use(); console.log('      ', JSON.stringify([a, b, c]))
    if (c.nodes > a.nodes * 1.3 + 300 || c.on > a.on * 1.3 + 100 || c.mb > a.mb + 6) throw Error('一直增加')
  },
}
let songs, long, wordy, far
try {
  await until(() => pc('/api/settings').catch(() => null), '伺服器啟動', 20)
  const albums = await pc('/api/browse/albums'); long = albums.find(a => a.n >= 24).id; wordy = [...albums].sort((a, b) => b.title.length - a.title.length)[0].id
  songs = (await pc('/api/tracks?limit=14')).map(t => t.id).sort((a, b) => a - b); if (songs[0] !== 1) songs = Array.from({ length: 14 }, (_, i) => i + 1) // 前四首有真的檔案
  browser = await pw[engine].launch(engine === 'chromium' ? { args: ['--autoplay-policy=no-user-gesture-required'] } : {})
  page = await (await browser.newContext({ viewport: { width: 1280, height: 800 } })).newPage(); page.setDefaultTimeout(6000); page.on('pageerror', e => { if (!/^(Error: )?ResizeObserver loop/.test(String(e))) wrong.push(String(e)) }) // 瀏覽器說大小改到下一格再量，不是錯誤
  if (SHELF) await page.addInitScript(() => localStorage.setItem('look', 'shelf'))
  await pc('/api/do/like', { id: songs[0], on: false }) // 剛啟動時在整理音樂庫，寫入要排隊
  await pc('/api/do/play', { ids: songs }); await pc('/api/do/volume', { to: 40 }); await page.goto(PC); await page.waitForSelector('#bar .heart')
  far = await lumin(tool, '客廳 U2')
  for (const [name, f] of Object.entries(TESTS)) {
    if (!name.includes(only)) continue
    wrong = []
    try { await size(1280, 800); await f(); if (wrong.length) throw Error(wrong.join('；')); console.log('通過：' + name) } catch (e) { bad++; console.log('不對：' + name + '\n      ' + String(e.message).split('\n').slice(0, 14).join('\n      ')); await page.unrouteAll?.(); await page.keyboard.press('Escape').catch(() => {}); await page.evaluate(() => document.querySelectorAll('dialog').forEach(d => d.close())).catch(() => {}) }
  }
} finally { await browser?.close(); far?.stop(); server.kill(); rmSync(dir, { recursive: true, force: true }) }
if (bad) { console.log(`${bad} 項不對`); process.exit(1) }
