// 繁體中文的畫面有沒有變：同一份資料、同樣的回答，網頁一次用以前的提交、一次用現在的檔案，每一頁、每個選單與對話框逐字、逐點比較。
// 用法：node tests/same.mjs <rondo-tool> <tests/demo.py 產生的資料夾> <以前的提交，「.」是現在的檔案，用來確認比法本身穩定> [只跑名稱含這幾個字的]；PORT 指定連接埠，SHOT 是存下不同處的資料夾
import { execFileSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { open, desktop, mini, phone, pairing, pair, fake, LOOKS, PHONE } from './tour.mjs'
const { chromium } = createRequire(import.meta.url)('playwright')
const [tool, demo, rev, only] = process.argv.slice(2), port = +process.env.PORT || 7700 + Math.floor(Math.random() * 90)
const files = new Map(), now = f => { try { return readFileSync(new URL('../web' + f, import.meta.url)) } catch { return null } }
const was = f => { if (rev === '.') return now(f); if (!files.has(f)) files.set(f, (() => { try { return execFileSync('git', ['show', `${rev}:web${f}`], { stdio: ['ignore', 'pipe', 'ignore'] }) } catch { return null } })()); return files.get(f) }

/** 網頁檔換成 `from` 給的；讀資料的回答第一次記下來，之後照樣給，隨機推薦與時間才會相同。 */
async function dress(page, from, kept, home) {
  const seen = new Map()
  await page.route(u => /^\/([\w-]+\.(js|css))?$/.test(u.pathname), async r => { const f = new URL(r.request().url()).pathname, body = from(f === '/' ? home : f); if (!body) return r.fulfill({ status: 404, body: '' }); r.fulfill({ response: await r.fetch({ url: new URL(f === '/' ? '/' : '/look.js', r.request().url()).href }), contentType: f === '/' ? 'text/html; charset=utf-8' : f.endsWith('.js') ? 'text/javascript' : 'text/css', body }) })
  await page.route(u => u.pathname.startsWith('/api/'), async r => {
    if (r.request().method() !== 'GET') return r.continue()
    const at = r.request().url(), n = seen.get(at) ?? 0, list = kept.get(at) ?? kept.set(at, []).get(at); seen.set(at, n + 1)
    if (!list[n]) { const a = await r.fetch().catch(() => null); if (!a) return r.abort().catch(() => {}); list[n] = { status: a.status(), contentType: a.headers()['content-type'], body: await a.body() } }
    r.fulfill(list[n]).catch(() => {})
  })
  await fake(page)
  // 波形與書背的顏色在背後算，好的時間每次不同；下載到手機的歌，波形在 /api/offline 裡
  await page.route('**/api/offline', async r => { const v = await (await r.fetch()).json(); for (const x of Object.values(v)) if (x) delete x.wave; r.fulfill({ json: v }) }); await page.route('**/api/wave/*', r => r.fulfill({ json: { wait: true } })); await page.route(u => u.pathname === '/api/tints', r => r.fulfill({ json: { tints: {}, done: true } }))
}
/** 連續兩張一樣才算數：圖片剛出現時先畫粗略的，下一刻才畫細的。 */
async function steady(page) { const snap = () => page.screenshot({ animations: 'disabled', caret: 'hide' }); for (let a = await snap(), n = 0; ; n++) { await page.waitForTimeout(80); const b = await snap(); if (a.equals(b) || n > 8) return b; a = b } }
/** 畫面上每個元素與文字。新加的「語言」那一列與標記不算。 */
const read = () => {
  for (const b of document.querySelectorAll('#main .form > b')) if (b.textContent === '語言') { b.nextSibling.remove(); b.remove() }
  const out = [], walk = (e, deep) => {
    out.push(' '.repeat(deep) + e.tagName + [...e.attributes].filter(a => a.name !== 'data-t').map(a => ` ${a.name}="${a.value}"`).sort().join('') + (e.matches('input, textarea') ? ` =${e.value} ${e.checked}` : ''))
    for (const c of e.childNodes) if (c.nodeType === 3) { if (c.data.trim()) out.push(' '.repeat(deep + 1) + JSON.stringify(c.data)) } else if (c.nodeType === 1) walk(c, deep + 1)
  }
  walk(document.body, 0); out.push(document.title, document.documentElement.lang); return out
}
let browser, site, stops = 0; const bad = []
try {
  // 網頁由測試給的時候，Chromium 平常不讓它連本機的 WebSocket
  browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required', '--disable-features=LocalNetworkAccessChecks', '--disable-partial-raster', '--disable-low-res-tiling', '--disable-checker-imaging'] }); const eye = await browser.newPage()
  // 同一個網頁重畫一次，圖示的邊緣會差到 5／255，縮小的封面 17，框線的邊緣 33；超過 40 才算不同。提示框半透明的邊緣偶爾會留著前一次畫的兩三點，所以四點以內不算。字動一點或差一筆都遠超過
  const spots = (a, b) => eye.evaluate(async l => { const [x, y] = await Promise.all(l.map(async s => { const i = await createImageBitmap(await (await fetch('data:image/png;base64,' + s)).blob()), c = new OffscreenCanvas(i.width, i.height).getContext('2d'); c.drawImage(i, 0, 0); return c.getImageData(0, 0, i.width, i.height) })); if (x.width !== y.width || x.height !== y.height) return '大小不同'; let n = 0, box = [1e9, 1e9, 0, 0]; for (let i = 0; i < x.data.length; i += 4) if ([0, 1, 2].some(c => Math.abs(x.data[i + c] - y.data[i + c]) > 40)) { n++; const p = i / 4, u = p % x.width, v = Math.floor(p / x.width); box = [Math.min(box[0], u), Math.min(box[1], v), Math.max(box[2], u), Math.max(box[3], v)] } return n > 4 && `${n} 點，在 ${box}` }, [a, b].map(x => x.toString('base64')))
  const RUNS = [...LOOKS.flatMap(look => [1440, 1024].map(width => ({ name: `${look} ${width}`, look, go: desktop, size: { viewport: { width, height: 900 } }, at: '/', home: '/index.html' }))),
    { name: '迷你', look: 'night', go: mini, size: { viewport: { width: 400, height: 148 } }, at: '/?mini', home: '/index.html' }, ...LOOKS.map(look => ({ name: `${look} 手機`, look, go: phone, size: PHONE, home: '/remote.html' })), { name: '配對', look: 'night', go: pairing, size: PHONE, home: '/pair.html' }]
  for (const run of RUNS) {
    if (only && !run.name.includes(only)) continue
    const kept = new Map(), first = new Map()
    // 每次用一份剛開始的資料，走的時候改過的東西才不會帶到下一次。先走一趟只記回答，後面兩次拿到的時間才一樣快：有些樣子看資料多快回來
    for (const [when, from] of [['記回答', was], ['以前', was], ['現在', now]]) {
      site = await open(tool, demo, port)
      const ctx = await browser.newContext({ ...run.size, serviceWorkers: 'block', reducedMotion: 'reduce' }), page = await ctx.newPage(); let at = site.PC + run.at
      page.on('pageerror', e => bad.push(`${run.name}　${when}　程式錯誤 ${e}`)); await page.addInitScript(l => { localStorage.setItem('look', l); Math.random = () => .5 }, run.look) // 背景的雜點每次不同
      if (!run.at) { await site.pc('/api/remote', { on: true }); at = `http://127.0.0.1:${(await site.pc('/api/remote')).port}/`; if (run.go === phone) await pair(page, site, at) }
      await dress(page, from, kept, run.home); await page.goto(at); await page.waitForSelector(run.home === '/pair.html' ? 'form' : '#bar .heart'); await page.waitForTimeout(400)
      await run.go(page, site.d, async name => {
        if (when === '記回答') return
        const text = await page.evaluate(read), shot = await steady(page)
        if (when === '以前') return void first.set(name, { text, shot })
        const a = first.get(name), i = a.text.findIndex((x, i) => x !== text[i]); stops++
        if (i >= 0 || a.text.length !== text.length) bad.push(`${run.name}　${name}　文字或屬性：${a.text[i]?.trim().slice(0, 200)} → ${text[i]?.trim().slice(0, 200)}`)
        if (!a.shot.equals(shot)) { const p = await spots(a.shot, shot); if (p) { bad.push(`${run.name}　${name}　畫面：${p}`); if (process.env.SHOT) { mkdirSync(process.env.SHOT, { recursive: true }); for (const [w, s] of [['old', a.shot], ['new', shot]]) writeFileSync(`${process.env.SHOT}/${run.name}-${name}-${w}.png`.replace(/[：？]/g, '_'), s) } } }
      })
      await ctx.close(); await site.stop(); site = null
    }
    console.log(`${run.name}：${first.size} 處`)
  }
} finally { await browser?.close(); await site?.stop() }
console.log(bad.length ? `${bad.length} 處不同\n${bad.join('\n')}` : `${stops} 處都相同`); process.exit(bad.length ? 1 : 0)
