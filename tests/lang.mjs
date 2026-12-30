// 每種語言的版面：走過每一頁、每個選單與對話框，量字有沒有被切掉、疊在一起、超出按鈕或畫面，有沒有沒翻到的；另外檢查切換、離線與載入失敗。
// 用法：node tests/lang.mjs <rondo-tool> <tests/demo.py 產生的資料夾> [只跑名稱含這幾個字的，例如「ja 手機」「切換」]；PORT 指定連接埠（用到後面八個），JOBS=1 一次只走一趟（平常兩趟），STOP 只看名稱含這幾個字的畫面（用 | 分開），SHOT 是截圖資料夾，WEB=1 直接用現在的 web/，不必重新編譯。整套約 15 分鐘
import { mkdirSync, readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { open, desktop, mini, phone, pairing, pair, fake, quiet, sleep, LANGS, LOOKS, PHONE } from './tour.mjs'
const { chromium } = createRequire(import.meta.url)('playwright')
const [tool, demo, only = ''] = process.argv.slice(2), base = +process.env.PORT || 7800 + Math.floor(Math.random() * 80), SHOT = process.env.SHOT
/** 翻譯檔的兩段，寫法和 tests/test_lang.py 的 `tables` 相同。 */
const table = lang => { const src = readFileSync(new URL(`../web/lang-${lang}.js`, import.meta.url), 'utf8'); return JSON.parse('[' + src.slice(src.indexOf('{'), src.lastIndexOf('}') + 1).split('\n').filter(l => !l.startsWith('//')).join('\n') + ']') }
/** 資料裡故意取成和介面一樣的名稱，不可以被翻譯。 */
const NAMES = ['高解析', '很久沒聽', '合唱']
const PICTURES = ['首頁', '一張專輯', '人物', '播放清單', '設定：播放', '設定：外觀', '設定：手機', '設定：系統', '曲目的選單', '訊號路徑', '播放畫面', '更正專輯', '條件', '手機：首頁', '手機：一張專輯', '手機：正在播放', '手機：正在播放的選單', '手機：設定', '手機：曲目的選單', '迷你播放器']

/** 在頁面裡量看得見的每一段字。回傳 [字, 在哪裡, 哪裡不對]，以及全部的字。 */
const measure = () => {
  const name = e => { const l = []; for (let x = e; x && x !== document.body && l.length < 3; x = x.parentElement) l.unshift(x.id ? '#' + x.id : x.localName + (x.className && typeof x.className === 'string' ? '.' + x.className.split(' ')[0] : '')); return l.join('>') }
  const layer = e => e.closest('dialog, #pop, #toast, #far, #bar, #queue, #now, #top, #picked') || e.closest('#nav') || document.getElementById('main') || document.body, all = [], bad = [], say = (t, what) => bad.push([t.s, name(t.e), what])
  const DATA = 'a[lang=ja], span[lang=ja], h1[lang=ja], h3[lang=ja], .t[lang=ja], .by[lang=ja], .nocover' // 歌名、人名等，放不下時本來就省略
  const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT)
  for (let n; n = walk.nextNode();) {
    const s = n.data.trim(), e = n.parentElement; if (!s || e.closest('svg, script, .sr, .report') || !e.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue
    const r = document.createRange(); r.selectNodeContents(n); const lines = [...r.getClientRects()].filter(r => r.width > .5 && r.height > .5); if (!lines.length) continue
    // 真的看得到的部分，算疊在一起時用
    const seen = lines.map(r => { let { left, right, top, bottom } = r; for (let a = e; a && a !== document.body; a = a.parentElement) { const s = getComputedStyle(a); if (s.overflowX === 'visible' && s.overflowY === 'visible') continue; const c = a.getBoundingClientRect(); left = Math.max(left, c.left); right = Math.min(right, c.right); top = Math.max(top, c.top); bottom = Math.min(bottom, c.bottom) } return { left, right, top, bottom, height: bottom - top } }).filter(r => r.right > r.left && r.bottom > r.top)
    all.push({ s, e, lines, seen, own: !!e.closest(DATA), layer: layer(e), size: parseFloat(getComputedStyle(e).fontSize) })
  }
  for (const t of all) {
    if (t.own) continue
    const box = t.e.closest('button, .btn, .choose, .chip, #nav a, dialog, #pop, #toast, #picked')?.getBoundingClientRect(), slack = t.size * .3, tops = new Set(t.lines.map(r => Math.round(r.top / 4)))
    for (const r of t.lines) {
      if (box && (r.left < box.left - 1 || r.right > box.right + 1 || r.top < box.top - slack || r.bottom > box.bottom + slack)) { say(t, '超出按鈕或視窗'); break }
      let cut = '', roll = false
      for (let a = t.e; a && a !== document.documentElement && !cut; a = a.parentElement) {
        const s = getComputedStyle(a), c = a.getBoundingClientRect(), wide = r.right > c.right + 1 || r.left < c.left - 1, tall = r.bottom > c.bottom + slack || r.top < c.top - slack
        if (/auto|scroll/.test(s.overflowX) && wide) { if (a.matches('.strip, .index, .board, .shelf, .years, .words, .tabs')) roll = true; else if (!roll) cut = '要左右捲才看得到' }
        if (/hidden|clip/.test(s.overflowX) && wide && !roll) cut = '左右被切掉'
        if (/hidden|clip/.test(s.overflowY) && tall && a !== document.body) cut = '上下被切掉'
        if (/auto|scroll/.test(s.overflowY)) break
      }
      if (cut) { say(t, cut); break }
      if (!roll && (r.right > innerWidth + 1 || r.left < -1) && !t.e.closest('.strip, .board, .shelf, .years, .words, .index')) { say(t, '超出畫面'); break }
    }
    if (t.e.closest('#nav a') && t.lines.some(r => r.left < box.left + 2 || r.right > box.right - 2)) say(t, '和旁邊的分頁貼在一起')
    if (tops.size > 1 && !t.e.closest('.sent, .path') && t.e.closest('button, .btn, .choose, .chip, #nav a, #pop, th, .count, .toast button')) say(t, '變成兩行')
  }
  // 英文字從中間斷開
  for (const t of all) if (!t.own && t.lines.length > 1) for (const n of t.e.childNodes) if (n.nodeType === 3) for (const w of n.data.matchAll(/[A-Za-z’]{3,}/g)) { const r = document.createRange(); r.setStart(n, w.index); r.setEnd(n, w.index + w[0].length); if (new Set([...r.getClientRects()].map(x => Math.round(x.top / 4))).size > 1) { say(t, `「${w[0]}」從中間斷開`); break } }
  for (const e of document.querySelectorAll('.acts, footer')) if (e.checkVisibility() && new Set([...e.children].filter(x => x.offsetHeight).map(x => { const r = x.getBoundingClientRect(); return Math.round((r.top + r.bottom) / 16) })).size > 1) bad.push(['', name(e), '按鈕排成兩列'])
  for (let i = 0; i < all.length; i++) for (let j = i + 1; j < all.length; j++) {
    const a = all[i], b = all[j]; if ((a.own && b.own) || a.layer !== b.layer || a.e === b.e || a.e.contains(b.e) || b.e.contains(a.e)) continue
    if (a.seen.some(p => b.seen.some(q => Math.min(p.right, q.right) - Math.max(p.left, q.left) > 2 && Math.min(p.bottom, q.bottom) - Math.max(p.top, q.top) > Math.min(p.height, q.height) * .35))) bad.push([a.s, name(a.e), `和「${b.s.slice(0, 30)}」疊在一起`, name(b.e)])
  }
  const keys = [...document.querySelectorAll('button, .btn, input, .choose, meter')].filter(b => b.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })).map(b => [b, b.getBoundingClientRect(), layer(b)]).filter(([, r]) => r.width && r.height)
  for (const t of all) for (const [b, c, l] of keys) if (l === t.layer && l.id !== 'toast' && // 提示裡的按鈕，按得到的範圍比字大
     !b.contains(t.e) && t.seen.some(r => Math.min(r.right, c.right) - Math.max(r.left, c.left) > 3 && Math.min(r.bottom, c.bottom) - Math.max(r.top, c.top) > r.height * .35)) bad.push([t.s, name(t.e), `碰到按鈕「${(b.getAttribute('aria-label') || b.textContent).slice(0, 20)}」`, name(b)])
  for (const i of document.querySelectorAll('input[placeholder]')) if (i.checkVisibility()) { const s = getComputedStyle(i), c = new OffscreenCanvas(1, 1).getContext('2d'); c.font = s.font; if (c.measureText(i.placeholder).width > i.clientWidth - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight) + 1) bad.push([i.placeholder, name(i), '提示放不下']) }
  for (const e of document.querySelectorAll('dialog, #pop')) if (e.checkVisibility()) { const r = e.getBoundingClientRect(); if (r.left < 0 || r.top < 0 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1) bad.push([e.id || 'dialog', name(e), '視窗超出畫面']) }
  const nav = document.getElementById('nav'), tail = document.querySelector('.tail'); if (nav?.checkVisibility({ checkVisibilityCSS: true }) && tail && nav.closest('#top')) { const a = nav.getBoundingClientRect(), b = tail.getBoundingClientRect(); if (a.right > b.left && a.bottom > b.top && a.top < b.bottom) bad.push(['', '#top', '選單和右邊的按鈕疊在一起']) }
  const page = document.getElementById('main') || document.documentElement; if (page.scrollWidth > page.clientWidth + 1) bad.push(['', '#main', '整頁可以左右捲'])
  const attrs = [...document.querySelectorAll('[aria-label], [title], [placeholder], [alt]')].flatMap(e => ['aria-label', 'title', 'placeholder', 'alt'].map(k => e.getAttribute(k)).filter(Boolean))
  // 歌名、人名、歌詞、介紹等自己標了語言的字，和用的字型
  const own = all.filter(t => { const e = t.e.closest('[lang]'); return e !== document.documentElement && ['ja', 'zh-Hant'].includes(e.lang) }).map(t => { const s = getComputedStyle(t.e); return [t.s, `${s.fontSize} ${s.fontFamily}`] })
  return { bad, words: all.map(t => t.s), attrs, own }
}
const HAN = /[\u3001-\u30ff\u3400-\u9fff\uff01-\uff5e]/
/** 還是原文的字：整句或樣式和翻譯表左邊相同，翻譯卻不是它。 */
function finder(lang) {
  const exact = new Set(), shapes = []
  for (const part of table(lang)) for (const [k, to] of Object.entries(part)) { const s = k.split('|')[0]; if (s === to || NAMES.includes(s)) continue; if (!s.includes('{')) exact.add(s); else if (s.replace(/\{\d\}|[^\u3400-\u9fff]/g, '').length > 1) shapes.push(RegExp('^' + s.replace(/[.*+?^$()|[\]\\]/g, '\\$&').replace(/\{\d\}/g, '([\\d.,:/ ]+|.{2,40})') + '$')) }
  for (const part of table(lang)) for (const to of Object.values(part)) exact.delete(to) // 翻譯後剛好和另一句原文同字
  const ready = new Set(table(lang).flatMap(Object.values)) // 本來就是譯文的字，剛好也像另一句的樣式：「不要匹配」和「不要{0}」
  return s => exact.has(s) || !ready.has(s) && shapes.some(r => r.test(s))
}
const chosen = name => only.split(' ').every(w => name.includes(w))
let browser; const wrong = [], plain = new Map(), report = (run, stop, what) => wrong.push([run, stop, what])
/** 開一頁，語言與外觀先選好。 */
async function visit(site, { lang = 'zh-Hant', look = 'night', size, at = '/', far, alone, more }) {
  const ctx = await browser.newContext({ reducedMotion: 'reduce', serviceWorkers: 'block', deviceScaleFactor: SHOT ? 2 : 1, ...size, ...more }), page = await ctx.newPage(); page.setDefaultTimeout(60000)
  await page.addInitScript(([l, k]) => { if (sessionStorage.ready) return; sessionStorage.ready = 1; localStorage.setItem('look', k); l === 'zh-Hant' ? localStorage.removeItem('lang') : localStorage.setItem('lang', l) }, [lang, look])
  if (far) { await site.pc('/api/remote', { on: true }); page.door = `http://127.0.0.1:${(await site.pc('/api/remote')).port}/`; if (!alone) await pair(page, site, page.door) }
  page.on('pageerror', e => report(`${lang} ${look}`, page.url(), '程式錯誤 ' + e)); page.asked = []; page.on('request', r => page.asked.push(new URL(r.url()).pathname))
  if (process.env.WEB) await page.route(u => /^\/[\w-]+\.(js|css)$/.test(u.pathname), r => { const f = new URL(r.request().url()).pathname; r.fulfill({ contentType: f.endsWith('.js') ? 'text/javascript' : 'text/css', body: readFileSync(new URL('../web' + f, import.meta.url)) }) })
  page.start = page.door || site.PC + at; return page
}
const ready = page => page.waitForSelector('#bar .heart')

async function layout(site, { lang, look, kind, size, go, at, far, alone }) {
  const run = `${lang} ${look} ${kind}`, page = await visit(site, { lang, look, size, at, far, alone }), was = plain.get(`${look} ${kind}`) || plain.set(`${look} ${kind}`, new Map()).get(`${look} ${kind}`), left = lang !== 'zh-Hant' && finder(lang)
  await fake(page); await page.goto(page.start); await (alone ? page.waitForSelector('form') : ready(page)); let n = 0
  await go(page, site.d, async stop => {
    n++; const { bad, words, attrs, own } = await page.evaluate(measure), key = b => b.slice(1).map(x => x.replace(/「.*」/, '')).join('|')
    if (SHOT && PICTURES.includes(stop)) await page.screenshot({ path: `${SHOT}/${lang}-${look}-${kind}-${stop}.png`.replace(/[： ]/g, '_') })
    for (const s of [...words, ...attrs]) if (/undefined|\[object|\{\d|NaN|\bnull\b/.test(s)) report(run, stop, `奇怪的字「${s}」`)
    if (lang === 'zh-Hant') return void was.set(stop, { words: new Set(words), bad: new Set(bad.map(key)), own })
    const first = was.get(stop); if (!first) return
    // 名稱等內容兩種語言相同，本來就會省略；只看換了字的，以及原本沒有的問題
    for (const b of bad) if (!first.bad.has(key(b)) && (!b[0] || !first.words.has(b[0]))) report(run, stop, `${b[2]}：「${b[0]}」 ${b[1]}`)
    for (const s of new Set([...words, ...attrs])) if (left(s)) report(run, stop, `沒有翻到：「${s}」`)
    // 名稱的字型不變；順序也不變，搜尋與排序不看語言
    for (const [s, font] of own) { const l = first.own.filter(x => x[0] === s); if (l.length && !l.some(x => x[1] === font)) report(run, stop, `字型和原本不同：「${s}」 ${font} ⇄ ${l[0][1]}`) }
    const [x, y] = [[first.own, own], [own, first.own]].map(([a, b]) => { const has = new Set(b.map(t => t[0])); return [...new Set(a.map(t => t[0]))].filter(t => has.has(t)) }), odd = x.findIndex((t, i) => t !== y[i]); if (odd >= 0) report(run, stop, `名稱的順序和原本不同：「${x[odd]}」⇄「${y[odd]}」`)
    if (stop === '播放清單') for (const x of NAMES) if (!words.includes(x)) report(run, stop, `清單名稱「${x}」被換掉了`)
  }, process.env.STOP).catch(e => report(run, '', e.message.slice(0, 300)))
  await page.context().close(); console.log(`${run}：${n} 處`)
}

/** 視窗從寬到窄，有沒有「有新版本」的按鈕：上方的選單可以捲，但不能蓋住右邊的按鈕，也不能把它擠出去。 */
async function narrow(site) {
  for (const look of LOOKS) for (const lang of LANGS.slice(1)) {
    const page = await visit(site, { lang, look, size: { viewport: { width: 1440, height: 800 } } }); await fake(page); await page.goto(page.start); await ready(page); await page.evaluate(() => document.querySelectorAll('dialog').forEach(d => d.close()))
    for (const phase of ['idle', 'found']) for (const width of [1321, 1241, 1240, 1100, 1024, 900, 820, 760, 701]) {
      await page.setViewportSize({ width, height: 800 }); await page.evaluate(async phase => (await import('/player.js')).feed({ type: 'update', on: true, now: '0.8.0', phase, version: '0.9.0', auto: true, channel: 'stable' }), phase); await sleep(80)
      const [a, b, c] = await page.evaluate(() => ['#nav', '.tail'].flatMap(s => { const r = document.querySelector(s).getBoundingClientRect(); return s === '#nav' ? [r.right] : [r.left, r.right] }).map(Math.round))
      if (a > b + 1 || c > width) report(`${lang} ${look}`, `${width} 寬 ${phase}`, a > b + 1 ? '選單蓋住右邊的按鈕' : '右邊的按鈕超出畫面')
    }
    await page.context().close()
  }
  console.log('窄視窗的上方選單')
}

const ok = (what, x) => { if (x) console.log('通過：' + what); else report('切換與載入', what, '不對') }
/** 看得到與念得出來的字，照順序；封面讀到了沒有、背景畫好了沒有都不算。 */
const dump = page => page.evaluate(() => { const out = [document.documentElement.lang, document.title], f = e => { for (const k of ['aria-label', 'title', 'placeholder']) if (e.getAttribute(k)) out.push(k + '=' + e.getAttribute(k)); for (const n of e.childNodes) if (n.nodeType === 3) { if (n.data.trim()) out.push(n.data.trim()) } else if (n.nodeType === 1 && !n.matches('#air, #toast, #pop, .cover, .nocover, script')) f(n) }; f(document.body); return out })
/** 換語言、離線、翻譯檔拿不到。 */
async function switching(site) {
  const wide = { viewport: { width: 1280, height: 800 } }, calm = async page => { await quiet(page); await sleep(260); await quiet(page) }, use = async (page, l) => { await page.evaluate(l => T.use(l), l); await calm(page) }, tables = page => [...new Set(page.asked.filter(p => p.startsWith('/lang')))].sort().join('、'), word = page => page.locator('#nav a').first().textContent()
  // 選了馬上換：和重新開啟時一模一樣，焦點還在，系統匣那邊也記下來
  for (const [from, to] of [['zh-Hant', 'en'], ['en', 'ja'], ['ja', 'zh-Hans'], ['zh-Hans', 'zh-Hant']]) {
    const odd = wrong.length
    const a = await visit(site, { lang: from, size: wide }), b = await visit(site, { lang: to, size: wide }); for (const p of [a, b]) { await fake(p); await p.goto(p.start); await ready(p); await sleep(300); await p.evaluate(() => document.querySelectorAll('dialog').forEach(d => d.close())) }
    await a.evaluate(async () => (await import('/player.js')).toggleQueue()); await b.evaluate(async () => (await import('/player.js')).toggleQueue())
    for (const hash of ['settings/look', 'settings/library', 'settings/play', 'settings/phone', 'settings/system', 'backup', 'home', 'albums', 'works', 'people', 'tracks', 'liked', 'recent', 'lists', 'list/' + site.d.list, 'tag/' + site.d.tag, 'rule/' + site.d.rules, 'import', 'stats/month', 'stats/week', 'eq', 'edits', 'tidy', 'folders', 'sources', 'album/' + site.d.album, 'person/' + site.d.person, 'work/' + encodeURIComponent(site.d.work)].map(p => '#/' + p)) {
      await use(a, from); for (const p of [a, b]) { await p.evaluate(h => { location.hash = h }, hash); await calm(p) } await use(a, to)
      const [x, y] = [await dump(a), await dump(b)], i = x.findIndex((c, i) => c !== y[i]); if (i >= 0 || x.length !== y.length) report('切換', `${from} → ${to} ${hash}`, `和重新開啟時不同：${x[i]} ⇄ ${y[i]}`)
    }
    if (wrong.length === odd) ok(`${from} → ${to}，和重新開啟時相同`, true); if (from !== 'zh-Hant') ok(`${from} 只載入用過的翻譯檔`, tables(a) === (to === 'zh-Hant' ? [from] : [from, to]).map(l => `/lang-${l}.js`).sort().join('、') + '、/lang.css')
    await a.context().close(); await b.context().close()
  }
  const p = await visit(site, { size: wide }); await p.goto(p.start + '#/settings/look'); await ready(p); ok('第一次使用是繁體中文，沒有載入翻譯檔', await p.evaluate(() => document.documentElement.lang + localStorage.getItem('lang')) === 'zh-Hantnull' && !tables(p))
  await p.getByRole('button', { name: '日本語' }).click(); await p.getByRole('button', { name: '日本語', pressed: true }).waitFor(); await sleep(600)
  ok('選了馬上換，焦點留在原處，電腦也記下來', await word(p) === 'ホーム' && await p.evaluate(() => document.activeElement?.textContent) === '日本語' && (await site.pc('/api/desk')).lang === 'ja')
  await p.reload(); await ready(p); ok('重新整理後還是這種語言', await word(p) === 'ホーム'); await p.context().close()
  // 電腦那邊的記錄和畫面不同時，以畫面為準
  const q = await visit(site, { lang: 'en', size: wide }); await q.goto(q.start); await ready(q); await sleep(500); ok('畫面選的語言會補記到電腦', (await site.pc('/api/desk')).lang === 'en')
  { const o = await visit(site, { size: wide }); await o.goto(o.start); await ready(o); await sleep(500); ok('沒有選過的瀏覽器不會改電腦記的語言', await word(o) === '首頁' && (await site.pc('/api/desk')).lang === 'en'); await o.context().close() }
  // 掃描到一半換語言：上方的進度不必等下一次回報
  { const o = await visit(site, { size: wide }); await o.goto(o.start); await ready(o); const said = await o.evaluate(async () => { (await import('/player.js')).feed({ type: 'scan', running: true, stage: 'covers', done: 1, total: 9 }); const s = () => document.getElementById('scan').textContent, a = s(); await T.use('en'); return [a, s()] }); ok('掃描的進度跟著換', said.join('｜') === '整理封面 1 / 9｜Preparing covers 1 / 9'); await o.context().close() }
  // 翻譯檔拿不到：開啟時照繁體中文，切換時留在原來的
  await q.route('**/lang*', r => r.abort()); await q.reload(); await ready(q); ok('翻譯檔拿不到時是繁體中文，沒有錯誤', await word(q) === '首頁' && await q.evaluate(() => document.documentElement.lang) === 'zh-Hant')
  await q.evaluate(() => { location.hash = '#/settings/look' }); await q.getByRole('button', { name: '日本語' }).click(); await q.locator('#toast').waitFor(); ok('切換時拿不到就留在原來的', await word(q) === '首頁' && await q.getByRole('button', { name: '繁體中文', pressed: true }).count() === 1)
  await q.unroute('**/lang*'); await q.getByRole('button', { name: '日本語' }).click(); await q.waitForFunction(() => document.documentElement.lang === 'ja').catch(() => {})
  ok('拿得到之後再選一次就換好，樣式也在', await word(q) === 'ホーム' && await q.evaluate(() => { const s = getComputedStyle(document.documentElement); return s.getPropertyValue('--ui') === s.getPropertyValue('--ja') })); await q.context().close(); await site.pc('/api/window', { lang: 'zh-Hant' })

  const up = p => p.waitForSelector('#bar .pp') // 手機自己的佇列一開始是空的
  // 手機：配對畫面也是選過的語言；離線時三種都在；正在這支手機播的不中斷
  const m = await visit(site, { size: PHONE, far: true, more: { serviceWorkers: 'allow' } }); await m.goto(m.start); await up(m); await m.evaluate(() => navigator.serviceWorker.ready); await m.reload(); await up(m)
  await m.evaluate(() => { localStorage.setItem('place', 'phone') }); await m.reload(); await up(m); await m.evaluate(async () => (await import('/ui.js')).act('play', { ids: [1, 2] }))
  const at = () => m.evaluate(async () => { const { state } = await import('/player.js'); return [state.playing, state.pos, state.track?.id] })
  for (let i = 0; i < 100 && !((await at())[1] > 1); i++) await sleep(200)
  const before = await at(), n = m.asked.filter(x => x.startsWith('/stream/')).length; await use(m, 'ja'); await sleep(1500); const after = await at()
  ok(`手機正在播時切換，聲音不中斷（${before[1].toFixed(1)} → ${after[1].toFixed(1)} 秒）`, before[0] && after[0] && after[2] === before[2] && after[1] > before[1] + 1 && m.asked.filter(x => x.startsWith('/stream/')).length === n)
  const kept = await m.evaluate(async () => { for (let i = 0; i < 50; i++) { const all = (await Promise.all((await caches.keys()).map(async k => (await (await caches.open(k)).keys()).map(r => new URL(r.url).pathname)))).flat(); if (all.includes('/lang-en.js')) return all; await new Promise(r => setTimeout(r, 200)) } return [] })
  ok('三個翻譯檔與樣式都存在手機裡', ['/lang-zh-Hans.js', '/lang-ja.js', '/lang-en.js', '/lang.css'].every(f => kept.includes(f)))
  await site.pc('/api/remote', { on: false }); await m.reload(); await up(m); ok('離線開啟還是選的語言', await word(m) === 'ホーム'); await use(m, 'en'); ok('離線也能換', await word(m) === 'Home'); await m.reload(); await up(m); ok('離線換了之後重開', await word(m) === 'Home'); await m.context().close(); await site.pc('/api/remote', { on: true })
  const x = await visit(site, { lang: 'en', size: PHONE }); await x.goto(m.door); await x.waitForSelector('form'); ok('配對畫面是選過的語言', await x.getByRole('button', { name: 'Pair' }).count() === 1); await x.context().close()
}

if (SHOT) mkdirSync(SHOT, { recursive: true })
try {
  browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] })
  const KINDS = [...[1440, 1024].map(w => ({ kind: String(w), go: desktop, size: { viewport: { width: w, height: 900 } } })), { kind: '手機', go: phone, size: PHONE, far: true }, { kind: '配對', go: pairing, size: PHONE, far: true, alone: true }, { kind: '迷你', go: mini, size: { viewport: { width: 400, height: 148 } }, at: '/?mini' }]
  // 每一組先走繁體中文，當作原本的樣子
  const jobs = LOOKS.flatMap(look => KINDS.map(k => LANGS.map(lang => ({ ...k, look, lang })))).map(l => l.filter(j => j.lang === 'zh-Hant' || chosen(`${j.lang} ${j.look} ${j.kind}`))).filter(l => l.length > 1)
  await Promise.all([0, 4].slice(0, +process.env.JOBS || 2).map(async p => { for (let l; l = jobs.shift();) for (const j of l) { const site = await open(tool, demo, base + p); try { await layout(site, j) } finally { await site.stop() } } }))
  if (chosen('窄視窗')) { const site = await open(tool, demo, base); try { await narrow(site) } finally { await site.stop() } }
  if (chosen('切換與載入')) { const site = await open(tool, demo, base); try { await switching(site) } catch (e) { report('切換與載入', '中途停下', e.stack.slice(0, 600)) } finally { await site.stop() } }
} finally { await browser?.close() }
const seen = new Map(); for (const [run, stop, what] of wrong) seen.set(what, [...(seen.get(what) || []), `${run} ${stop}`])
for (const [what, l] of seen) console.log(`不對：${what}\n      ${l.slice(0, 4).join('；')}${l.length > 4 ? `；共 ${l.length} 處` : ''}`)
if (wrong.length) { console.log(`${seen.size} 項不對`); process.exit(1) }
