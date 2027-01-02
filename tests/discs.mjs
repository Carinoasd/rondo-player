// 多片套裝在畫面上：一張專輯、跳到某一片、播放整套、切換多片與版本、復原、直排標題、手機。音樂是自己做的小檔案。
// 用法：node tests/discs.mjs <rondo-tool> [chromium|webkit] [截圖資料夾]；LOOK=shelf 換成書架外觀
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
const pw = createRequire(import.meta.url)('playwright')
const [tool, engine = 'chromium', shots] = process.argv.slice(2), port = +process.env.PORT || 7300 + Math.floor(Math.random() * 100), PC = `http://127.0.0.1:${port}`, SHELF = process.env.LOOK === 'shelf'
const dir = mkdtempSync(join(tmpdir(), 'rondo-discs-')), music = join(dir, 'music'), sleep = ms => new Promise(r => setTimeout(r, ms))
const same = (what, got, want) => { if (JSON.stringify(got) !== JSON.stringify(want)) throw Error(`${what}：是 ${JSON.stringify(got)}，應該是 ${JSON.stringify(want)}`); console.log('通過：' + what) }
const ok = (what, x) => { if (!x) throw Error('不對：' + what); console.log('通過：' + what) }
const until = async (what, f, seconds = 10) => { const end = Date.now() + seconds * 1000; for (;;) { const x = await f(); if (x) return x; if (Date.now() > end) throw Error('等不到：' + what); await sleep(60) } }
const pc = async (path, body) => { const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (!r.ok) throw Error(`${path} ${r.status} ${await r.text()}`); return r.json() }

/** 很小的 WAV：8 kHz 8 bit，標籤放在 id3 區塊，和 core/tests/common 的一樣。 */
function wav(path, seconds, tags) {
  const size = n => Buffer.from([n >> 21 & 127, n >> 14 & 127, n >> 7 & 127, n & 127]), u32 = n => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b }
  const frames = Buffer.concat(Object.entries(tags).filter(x => x[1]).map(([k, v]) => { const b = Buffer.concat([Buffer.from([3]), Buffer.from(k === 'TXXX' ? 'CATALOGNUMBER\0' + v : String(v))]); return Buffer.concat([Buffer.from(k), size(b.length), Buffer.from([0, 0]), b]) }))
  const fmt = Buffer.alloc(16); fmt.writeUInt16LE(1, 0); fmt.writeUInt16LE(1, 2); fmt.writeUInt32LE(8000, 4); fmt.writeUInt32LE(8000, 8); fmt.writeUInt16LE(1, 12); fmt.writeUInt16LE(8, 14)
  const data = Buffer.alloc(Math.floor(seconds * 4000) * 2, tags.TIT2.length), id3 = Buffer.concat([Buffer.from([73, 68, 51, 4, 0, 0]), size(frames.length), frames])
  const body = Buffer.concat([Buffer.from('WAVE'), ...[['fmt ', fmt], ['data', data], ['id3 ', id3]].flatMap(([k, b]) => [Buffer.from(k), u32(b.length), b, Buffer.alloc(b.length % 2)])])
  mkdirSync(dirname(path), { recursive: true }); writeFileSync(path, Buffer.concat([Buffer.from('RIFF'), u32(body.length), body]))
}
const BOX = 'TVアニメ/データカードダス『ホシカツ!』COMPLETE CD-BOX', SIZE = [9, 11, 16, 8, 10, 9, 12, 10, 9, 8, 14, 4], ALL = SIZE.reduce((a, b) => a + b), KANA = '星夜朝海空森風花月雪虹光'
const LONG = 'わかな・ふうか・すなお・りすこ・もな・えいみ・ゆな・みほ from ホシ☆アニス'
const album = (folder, name, n, who, more) => { for (let i = 1; i <= n; i++) wav(join(music, folder, `${String(i).padStart(2, '0')}.wav`), .3 + n / 90 + i / 40, { TIT2: `${folder.split('/').pop().slice(-2)}の歌${'あいうえおかきくけこさしすせそた'[i - 1]}`, TALB: name, TPE1: i % 3 ? who : LONG, TPE2: who, TRCK: i, ...more }) }
SIZE.forEach((n, i) => album(`ホシカツ/${KANA[i]}`, BOX + (i === 11 ? ' Disc 12 特典CD' : ''), n, 'ホシ☆アニス', { TPOS: i + 1, TDRC: 2017, TXXX: `LACA-${39500 + i}` }))
album('海へ/海へ mora', '海へ', 6, '水瀬さくら', { TDRC: 2023 }); album('海へ/海へ アニメイト特典CD', '海へ', 2, '水瀬さくら', { TDRC: 2023 })
album('普通', '一片的專輯', 3, '別人')
const NAME = 'オリジナル・サウンドトラック 第一部「星降る夜の物語」 -Extended Edition- ＋ボーナス・トラック'
for (let i = 1; i <= 30; i++) album(`大全集/大全集 CD${i}`, `大全集 Disc ${i}${i === 3 ? ' ' + NAME : ''}`, 5, '大勢', { TPOS: i, TDRC: 2010 })
execFileSync(resolve(tool), ['scan', '--data', join(dir, 'data'), music], { stdio: 'ignore' })
// 自成一組，結束時連它開的 mpv 一起停掉
const server = spawn(resolve(tool), ['serve', '--data', join(dir, 'data'), '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore', detached: true })
let browser
try {
  await until('伺服器啟動', () => pc('/api/settings').catch(() => null), 20)
  const list = () => pc('/api/browse/albums'), find = async t => (await list()).filter(a => a.title === t), box = (await find(BOX))[0]
  same('12 片是一張專輯', [(await find(BOX)).length, box.n, (await list()).length], [1, ALL, 5])
  browser = await pw[engine].launch()
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: shots ? 2 : 1 })).newPage(), wrong = []
  page.setDefaultTimeout(8000); page.on('pageerror', e => { if (!/ResizeObserver loop/.test(String(e))) wrong.push(String(e)) })
  if (SHELF) await page.addInitScript(() => localStorage.setItem('look', 'shelf'))
  const shot = async name => { if (shots) { mkdirSync(shots, { recursive: true }); await page.screenshot({ path: join(shots, `${SHELF ? 'shelf' : 'night'}-${name}.png`) }) } }
  const open = async id => { await page.goto(`${PC}/#/album/${id}`); await page.locator('.album .row').first().waitFor(); await sleep(300) }
  const text = (p, s) => p.locator(s).allTextContents(), top = (p, s, n = 0) => p.locator(s).nth(n).evaluate(e => Math.round(e.getBoundingClientRect().top))
  const now = p => p.locator('.discs [aria-current]').textContent(), menu = async (name, p = page) => { await p.locator('.album .dots').click(); await p.locator('#pop').getByText(name, { exact: true }).click() }, items = async (p = page) => { await p.locator('.album .dots').click(); const l = await text(p, '#pop button'); await p.keyboard.press('Escape'); return l }

  await open(box.id); await shot('套裝')
  same('分段與每一片自己的名字', await text(page, '.disc'), [...Array(11)].map((_, i) => `Disc ${i + 1}`).concat('Disc 12　特典CD'))
  same('上方一排 1 到 12', await text(page, '.discs button'), [...Array(12)].map((_, i) => String(i + 1)))
  ok('那排數字只佔一行', await page.locator('.discs').evaluate(e => e.offsetHeight < 60 && new Set([...e.children].map(b => b.offsetTop)).size === 1))
  ok('連號的品番寫成一段', (await text(page, '.sub span')).includes('LACA-39500～39511'))
  ok('總首數是整套的', (await text(page, '.sub span')).includes(`${ALL} 首`))
  const first = await top(page, '.album .row'); ok(`第一首歌在畫面上半部（${first} / 900）`, first < 450)
  const cut = page.locator('.album .row .what .who').nth(2); same('長的歌手名，滑鼠移上去看得到全部', await cut.getAttribute('title'), await cut.textContent())
  // 每一片自己的品番：電腦的書架外觀看得到
  same('每一片的標題寫自己的品番', await page.locator('.dh .code').evaluateAll(l => [l.length, l[0].textContent, l[4].textContent, l[0].getBoundingClientRect().height > 0]), [12, 'LACA-39500', 'LACA-39504', SHELF])
  // 跳到某一片：標題就在那排數字下面
  for (const n of [5, 11, 2]) {
    await page.locator('.discs button').nth(n - 1).click(); await sleep(150)
    const gap = await top(page, '.disc', n - 1) - await page.locator('.discs').evaluate(e => e.getBoundingClientRect().bottom)
    ok(`跳到第 ${n} 片`, gap >= 0 && gap < 40 && await now(page) === String(n)); if (n === 5) await shot('第五片')
  }
  await page.locator('.discs button').last().click(); await sleep(150); same('最後一片很短，標的還是它', await now(page), '12')
  await page.evaluate(() => { document.getElementById('main').scrollTop = 0 }); await sleep(150); same('捲回最上面', await now(page), '1')
  if (SHELF) ok('直排標題的「!」沒有自己掉到下一行', await page.evaluate(() => {
    const up = document.querySelector('.obi h1 .up').getBoundingClientRect(), t = document.querySelector('.obi h1').firstChild, r = document.createRange(); r.setStart(t, t.data.length - 1); r.setEnd(t, t.data.length); const b = r.getBoundingClientRect()
    return Math.abs(up.x + up.width / 2 - b.x - b.width / 2) < 6 && up.top > b.top
  }))
  const songs = await page.locator('.album .row').evaluateAll(l => l.map(e => +e.dataset.track))
  await page.locator('.acts .btn.main').click(); same('播放從第一片接到最後', await until('佇列', async () => { const q = (await pc('/api/queue?limit=500')).tracks.map(t => t.id); return q.length > 100 && q }), songs.slice(0, 500))
  await pc('/api/do/toggle', {})

  // 判斷錯的可以換，換得回來
  await menu('改成版本'); await page.locator('.versions a').first().waitFor()
  same('改成版本：分頁看得出是第幾片', await text(page, '.versions a'), [...Array(11)].map((_, i) => `Disc ${i + 1}`).concat('特典')); await shot('版本')
  same('清單上還是一張', (await find(BOX)).length, 1); await page.locator('#toast button').click()
  await page.locator('.discs').waitFor(); same('按復原就回來', (await find(BOX))[0].n, ALL)
  await menu('拆回各片'); await until('拆開', async () => (await list()).length === 16); await page.locator('.discs').waitFor({ state: 'detached' })
  await menu('版本自動歸類'); await page.locator('.discs').waitFor(); same('回到自動', [(await find(BOX))[0].n, (await list()).length], [ALL, 5])

  // 三十片：一行放不下，滾輪捲得到最後；往上選歌時不會躲到那排數字後面；音樂庫更新後標的還是原本那片
  await open((await find('大全集'))[0].id); same('很長的片名看得到', (await text(page, '.disc'))[2], 'Disc 3　' + NAME.normalize('NFKC'))
  const inside = () => page.locator('.discs').evaluate(e => { const b = e.getBoundingClientRect(), r = e.lastChild.getBoundingClientRect(); return r.right <= b.right + 1 }), scroll = () => page.evaluate(() => document.getElementById('main').scrollTop)
  ok('三十片還是一行', await page.locator('.discs').evaluate(e => e.offsetHeight < 60 && e.children.length === 30)); if (!await inside()) { await page.locator('.discs').hover(); await page.mouse.wheel(0, 2000); await sleep(150); ok('滾輪左右捲到最後一片，頁面沒有動', await inside() && await scroll() === 0) } else throw Error('這個寬度放得下三十片，沒有測到捲動')
  await page.locator('.discs button').nth(14).click(); await sleep(200); await shot('三十片')
  const label = 'x' + Date.now(); await pc('/api/edit', { kind: 'album', ids: [(await find('一片的專輯'))[0].id], set: { label } }); await sleep(1200); same('更新之後還在第 15 片', await now(page), '15')
  await page.evaluate(() => [...document.querySelectorAll('.album .row .num, .album .row [data-focus]')].find(e => e.matches('[data-focus]') && e.getBoundingClientRect().top > 400).focus({ preventScroll: true }))
  for (let i = 0; i < 20; i++) { await page.keyboard.press('ArrowUp'); await sleep(30); const over = await page.evaluate(() => document.querySelector('.discs').getBoundingClientRect().bottom - document.activeElement.closest('.row').getBoundingClientRect().top); if (over > 0) throw Error(`往上第 ${i + 1} 次，選到的歌被那排數字蓋住 ${over}`) } ok('往上選歌都看得到', true)

  // 所有光碟：完整的片名、幾首、多久；鍵盤可以選，Esc 關掉後焦點回來
  const all = page.locator('.jump > button'), shown = () => page.locator('#pop .dlist').isVisible(), focus = () => page.evaluate(() => document.activeElement.textContent)
  for (const [w, h] of [[1440, 900], [1024, 768], [768, 1024]]) {
    await page.setViewportSize({ width: w, height: h }); await sleep(200); await page.locator('.discs button').nth(2).click(); await sleep(200); await all.click()
    same(`所有光碟（${w}）`, await page.locator('.dlist button').evaluateAll(l => [l.length, ...[...l[2].children].map(e => e.textContent), l.findIndex(e => e.hasAttribute('aria-current')), l.indexOf(document.activeElement)]), [30, '3', NAME.normalize('NFKC'), '5 首・0 分鐘', 2, 2])
    ok(`片名沒有被切掉，也沒有超出畫面（${w}）`, await page.locator('.dlist').evaluate(e => { const p = document.getElementById('pop').getBoundingClientRect(); return p.left >= 0 && p.right <= innerWidth && p.bottom <= innerHeight && p.top >= 0 && [...e.querySelectorAll('span')].every(s => s.scrollWidth <= s.clientWidth + 1 && getComputedStyle(s).textOverflow !== 'ellipsis') }))
    ok(`不蓋住那個按鈕（${w}）`, await page.evaluate(() => { const p = document.getElementById('pop').getBoundingClientRect(), b = document.querySelector('.jump > button').getBoundingClientRect(); return p.top >= b.bottom || p.bottom <= b.top })); await sleep(200); same(`打開時頁面沒有動（${w}）`, await now(page), '3'); await shot(`所有光碟-${w}`)
    await page.keyboard.press('Escape'); same(`Esc 關掉，焦點回來（${w}）`, [await shown(), await focus()], [false, '所有光碟'])
  }
  await page.setViewportSize({ width: 1440, height: 900 }); await sleep(200); const no = async () => parseInt(await page.evaluate(() => document.activeElement.firstChild.textContent)); await page.keyboard.press('Enter'); const from = await no(); await page.keyboard.press('ArrowDown'); same('方向鍵選下一片', await no(), from + 1); await page.keyboard.press('End'); await page.keyboard.press('Enter'); await sleep(200)
  same('Enter 跳過去', [await now(page), await shown(), await focus()], ['30', false, '所有光碟']); await all.click(); await all.click(); same('再按一次收起來', await shown(), false)
  same('數字上面停著看得到片名', await page.locator('.discs button').nth(2).getAttribute('title'), 'Disc 3　' + NAME.normalize('NFKC'))

  // 每片的標題列：幾首、多久，只播那一片
  const head = n => page.locator('.dh').nth(n - 1), set = (await find('大全集'))[0].id; await open(set); same('標題列寫幾首與多久', await head(2).locator('small').textContent(), '5 首・0 分鐘')
  const third = await page.locator('.album .row').evaluateAll(l => l.slice(10, 15).map(e => +e.dataset.track))
  await head(3).getByRole('button', { name: /^播放 Disc 3/ }).click(); same('只播那一片', await until('佇列', async () => { const q = (await pc('/api/queue')).tracks.map(t => t.id); return q.length === 5 && q }), third)
  await until('播完就停在那裡', async () => page.evaluate(async () => { const { state } = await import('/player.js'); return !state.playing && state.count === 5 }), 20)

  // 自己取片名：只改那一片，復原、清空都回到檔案寫的
  const names = () => text(page, '.disc'), pen = n => head(n).getByRole('button', { name: `更正 Disc ${n} 的片名` }), input = page.locator('dialog input'), change = async (n, v) => { await pen(n).click(); await input.fill(v); await input.press('Enter'); await page.locator('dialog').waitFor({ state: 'detached' }) }
  await change(2, '自己取的名字'); await until('換好', async () => (await names())[1] === 'Disc 2　自己取的名字'); same('別片沒有動', (await names()).filter((x, i) => i !== 1), [...Array(30)].map((_, i) => `Disc ${i + 1}` + (i === 2 ? '　' + NAME.normalize('NFKC') : '')).filter((_, i) => i !== 1)); await shot('改片名')
  same('數字與所有光碟也換了', await page.locator('.discs button').nth(1).getAttribute('title'), 'Disc 2　自己取的名字'); await page.locator('.jump > button').click(); same('清單裡也是', await page.locator('.dlist button').nth(1).locator('span').last().textContent(), '自己取的名字'); await page.keyboard.press('Escape')
  await page.locator('#toast button').click(); await until('復原', async () => (await names())[1] === 'Disc 2')
  await change(3, '第三片'); await until('換好', async () => (await names())[2] === 'Disc 3　第三片'); await page.goto(PC + '/#/edits'); await page.locator('.edits > div').first().waitFor()
  same('更正過的資料看得到', (await page.locator('.edits').last().locator(':scope > div').filter({ hasText: '第三片' }).locator('small').allTextContents()), ['專輯', '片名']); await open(set)
  await pen(3).click(); await page.locator('dialog').getByRole('button', { name: /^還原成/ }).waitFor(); await input.fill(''); await input.press('Enter'); await until('清空就回到檔案寫的', async () => (await names())[2] === 'Disc 3　' + NAME.normalize('NFKC'))
  await open(box.id); await change(12, '特別篇'); await until('各片一個資料夾的也可以', async () => (await names())[11] === 'Disc 12　特別篇'); same('同一套的其他片沒有動', (await names())[0], 'Disc 1'); await page.locator('#toast button').click(); await until('復原', async () => (await names())[11] === 'Disc 12　特典CD')

  // 下載版加上特典，自己合成版本的
  const two = await find('海へ'); same('沒有合過的時候各是一張', two.length, 2)
  await pc('/api/editions', { do: 'merge', ids: two.map(a => a.id) }); await open((await find('海へ'))[0].id); await shot('特典')
  same('特典看得出來', await text(page, '.versions a'), ['主要版本WAV 8/8', '特典WAV 8/8']); same('沒有自己變成多片', await page.locator('.discs').count(), 0)
  await menu('改成多片'); await page.locator('.discs').waitFor(); same('自己可以排成多片', await text(page, '.disc'), ['Disc 1', 'Disc 2　アニメイト特典CD'])
  await menu('改成版本'); await page.locator('.versions a').first().waitFor(); same('再改回版本', (await text(page, '.versions a')).length, 2)
  await open((await find('一片的專輯'))[0].id); same('一般的專輯沒有多的東西', [await page.locator('.discs, .disc, .versions a').count(), (await items()).filter(x => /多片|版本$|各片/.test(x))], [0, ['合併版本']])

  // 品番與分頁名稱的各種情形
  same('連號的品番', await page.evaluate(async l => { const { codes } = await import('/ui.js'); return l.map(codes) }, ['LACA-39500, LACA-39501, LACA-39502', 'LACA-9500/LACA-9501', 'LACA-1001, LACA-1003', 'LACA-39509, LACA-39510, LACZ-10001', 'ABC-099, ABC-100', 'LACA-39500~39511', 'LACA-39500', 'XX 1, XX 2', null]),
    ['LACA-39500～39502', 'LACA-9500～9501', 'LACA-1001, LACA-1003', 'LACA-39509～39510, LACZ-10001', 'ABC-099～100', 'LACA-39500~39511', 'LACA-39500', 'XX 1, XX 2', null])
  const tabs = (by, ...list) => page.evaluate(async ([by, list]) => (await import('/edit.js')).versions({ by, list: list.map((x, i) => ({ id: i, title: '海', label: '', main: !i, same: true, extra: null, no: 1, ext: 'wav', bits: 16, rate: 44100, ...x })) }, 0).map(e => e.textContent), [by, list])
  same('分頁：看得出第幾片', await tabs('user', { no: 3 }, { no: 1 }, { no: 2 }), ['Disc 1', 'Disc 2', 'Disc 3'])
  same('分頁：自動歸在一起的不是不同片', await tabs('auto', { no: 1 }, { no: 2, rate: 96000, bits: 24, ext: 'flac' }), ['主要版本WAV 16/44.1', 'FLAC 24/96'])
  same('分頁：兩種特典', await tabs('user', {}, { extra: 'アニメイト特典CD' }, { extra: 'ゲーマーズ特典CD' }), ['主要版本WAV 16/44.1', 'アニメイト特典CDWAV 16/44.1', 'ゲーマーズ特典CDWAV 16/44.1'])
  same('分頁：品番只寫在資料夾，標籤寫的是整串', await tabs('user', { catalog: 'LACA-1, LACA-2', code: 'LACA-1' }, { catalog: 'LACA-1, LACA-2', code: 'LACA-2' }), ['主要版本WAV 16/44.1', 'LACA-2WAV 16/44.1'])
  same('分頁：品番、年份、都沒有', [await tabs('user', { catalog: 'LACA-1' }, { catalog: 'LACA-2' }), await tabs('user', { year: 2010 }, { year: 2020 }), await tabs('user', {}, {}, {})], [['主要版本WAV 16/44.1', 'LACA-2WAV 16/44.1'], ['主要版本WAV 16/44.1', '2020WAV 16/44.1'], ['主要版本WAV 16/44.1', '版本 2WAV 16/44.1', '版本 3WAV 16/44.1']])
  same('分頁：本來就分得出來的不變', await tabs('auto', { label: '初回限定盤' }, { title: '海 -another-', same: false }), ['初回限定盤WAV 16/44.1', '海 -another-WAV 16/44.1'])

  // 手機直放
  await pc('/api/remote', { on: true }); const at = `http://127.0.0.1:${(await pc('/api/remote')).port}`, { code } = await pc('/api/remote/invite', {})
  const phone = await (await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, deviceScaleFactor: 2 })).newPage(); phone.setDefaultTimeout(8000); phone.on('pageerror', e => { if (!/ResizeObserver loop/.test(String(e))) wrong.push('手機 ' + e) })
  if (SHELF) await phone.addInitScript(() => localStorage.setItem('look', 'shelf'))
  await phone.goto(`${at}/#${code}`); await phone.waitForSelector('#nav'); await phone.evaluate(id => { location.hash = '#/album/' + id }, box.id); await phone.locator('.album .row').first().waitFor(); await sleep(500)
  if (shots) await phone.screenshot({ path: join(shots, `${SHELF ? 'shelf' : 'night'}-手機.png`) })
  ok('手機：一行，左右捲得到，按鈕夠大', await phone.locator('.discs').evaluate(e => e.offsetHeight < 70 && e.scrollWidth > e.clientWidth && [...e.children].every(b => b.offsetWidth >= 44 && b.offsetHeight >= 44) && document.getElementById('main').scrollWidth <= innerWidth))
  await phone.locator('.discs button').nth(4).tap(); await sleep(200); same('手機：跳到第五片', await now(phone), '5'); ok('手機：標題看得到', await phone.locator('.disc').nth(4).evaluate(e => { const r = e.getBoundingClientRect(), b = document.querySelector('.discs').getBoundingClientRect(); return r.top >= b.bottom && r.top < innerHeight / 2 }))
  if (shots) await phone.screenshot({ path: join(shots, `${SHELF ? 'shelf' : 'night'}-手機第五片.png`) })
  await phone.locator('.jump > button').tap(); await sleep(150); same('手機：所有光碟', [await phone.locator('.dlist button').count(), await phone.locator('.dlist').evaluate(e => e.getBoundingClientRect().right <= innerWidth && [...e.children].every(b => b.offsetHeight >= 44))], [12, true]); if (shots) await phone.screenshot({ path: join(shots, `${SHELF ? 'shelf' : 'night'}-手機所有光碟.png`) })
  await phone.locator('.dlist button').nth(7).tap(); await sleep(200); same('手機：點了跳過去', await now(phone), '8'); same('手機：可以播那一片，不能改片名', [await phone.locator('.dh').first().locator('button').count(), await phone.locator('.dh').first().locator('button').getAttribute('aria-label')], [1, '播放 Disc 1'])
  same('手機上不能改', (await items(phone)).filter(x => /版本|多片|各片/.test(x)), [])
  same('頁面沒有錯誤', wrong, [])
} finally { await browser?.close(); try { process.kill(-server.pid) } catch {} await sleep(300); rmSync(dir, { recursive: true, force: true }) }
