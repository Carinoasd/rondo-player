// 各種螢幕大小的版面檢查：截圖、量按鈕大小、超出邊界、被瀏海或橫條遮住、大量專輯時的捲動。
// 用法：node tests/look.mjs <rondo-tool> <有音樂庫的資料夾> <截圖資料夾> [chromium|webkit] [只跑哪一種螢幕]；LOOK=shelf 換成書架外觀
import { spawn } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
const pw = createRequire(import.meta.url)('playwright')
const [tool, data, out, engine = 'chromium', only] = process.argv.slice(2), port = 7600 + Math.floor(Math.random() * 300), PC = `http://127.0.0.1:${port}`
const sleep = ms => new Promise(r => setTimeout(r, ms))
const pc = async (path, body) => { const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (!r.ok) throw Error(`${path} ${r.status}`); return r.json() }
const phone = { hasTouch: true, isMobile: true, deviceScaleFactor: 2, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1' }
const mac = { deviceScaleFactor: 1, userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15' }
// 大小、四邊不能放東西的寬度（瀏海、下方橫條）
const SCREENS = {
  phone: { ...phone, viewport: { width: 390, height: 844 }, safe: [47, 0, 34, 0] },
  small: { ...phone, viewport: { width: 375, height: 667 }, safe: [20, 0, 0, 0] },
  side: { ...phone, viewport: { width: 844, height: 390 }, safe: [0, 47, 21, 47] },
  mac: { ...mac, viewport: { width: 1440, height: 900 }, wide: true },
  window: { ...mac, viewport: { width: 1024, height: 700 }, wide: true },
  narrow: { ...mac, viewport: { width: 760, height: 640 }, wide: true },
}
mkdirSync(out, { recursive: true })
const server = spawn(tool, ['serve', '--data', data, '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' })
const found = {}; let browser
/** 在頁面裡量：看得見的按鈕、連結、輸入框。 */
const measure = ([safe, wide]) => {
  const seen = e => { const r = e.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2; if (!r.width || !r.height || x < 0 || y < 0 || x > innerWidth || y > innerHeight) return null; const t = document.elementFromPoint(x, y); return t && (e === t || e.contains(t) || t.contains(e)) ? r : null }
  const name = e => (e.getAttribute('aria-label') || e.textContent || e.tagName).trim().slice(0, 24) + ` <${e.closest('[id],[class]')?.id || e.className || e.parentElement.className}>`
  const bad = new Set(), [top, right, bottom, left] = safe
  for (const e of document.querySelectorAll('button, a, input, [role=menuitem]')) {
    const r = seen(e); if (!r || r.height > 300) continue
    const text = e.matches('.who a, .names a, .title, .spine, .slip .name, .hero h1 a, .human, .works a, .sub a, .staff a, .t, .from')
    if (!wide && !text && (r.width < 43.5 || r.height < 43.5) && !e.matches('input[type=checkbox], input[type=range]')) bad.add(`太小 ${Math.round(r.width)}×${Math.round(r.height)}　${name(e)}`)
    if (r.right > innerWidth + 1 && !e.closest('.strip, .who')) bad.add(`超出右邊　${name(e)}`)
    const fixed = e.closest('#bar, #nav, #top, #queue, #pop, dialog') || e.closest('#now .top')
    if (fixed && (r.top < top - 1 || r.bottom > innerHeight - bottom + 1 || r.left < left - 1 || r.right > innerWidth - right + 1)) bad.add(`被瀏海或橫條遮住　${name(e)}`)
    if (!fixed && !e.closest('.strip, .who') && (r.left < left - 1 || r.right > innerWidth - right + 1)) bad.add(`內容進到瀏海旁　${name(e)}`)
  }
  if (main.scrollWidth > main.clientWidth + 1) bad.add('內容可以左右捲')
  const bars = [...document.querySelectorAll('#top, #bar, #nav')].filter(e => getComputedStyle(e).display !== 'none').map(e => e.getBoundingClientRect()).filter((r, i, l) => !l.some((o, k) => k !== i && o.top <= r.top && o.bottom >= r.bottom && (o.height > r.height || k < i)))
  if (!document.body.classList.contains('playing')) { const used = bars.reduce((n, r) => n + r.height, 0) / innerHeight; if (used > .45) bad.add(`固定的列占畫面 ${Math.round(used * 100)}%`) }
  return [...bad]
}
try {
  for (let i = 0; ; i++) try { await pc('/api/settings'); break } catch (e) { if (i > 100) throw e; await sleep(200) }
  await pc('/api/remote', { on: true })
  const at = `http://127.0.0.1:${(await pc('/api/remote')).port}`
  browser = await pw[engine].launch(engine === 'chromium' ? { args: ['--autoplay-policy=no-user-gesture-required'] } : {})
  for (const [id, s] of Object.entries(SCREENS).filter(x => !only || only.split(',').includes(x[0]))) {
    const { safe = [0, 0, 0, 0], wide, ...opt } = s, ctx = await browser.newContext(opt), page = await ctx.newPage(), list = found[id] = {}
    page.setDefaultTimeout(8000); page.on('pageerror', e => (list['程式錯誤'] ??= []).push(String(e)))
    const cdp = engine === 'chromium' && await ctx.newCDPSession(page)
    if (cdp) await cdp.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: safe[0], right: safe[1], bottom: safe[2], left: safe[3] } })
    const { code } = await pc('/api/remote/invite', {}); if (process.env.LOOK) await page.addInitScript(l => localStorage.setItem('look', l), process.env.LOOK); await page.goto(`${at}/#${code}`); await page.waitForSelector('#nav')
    const me = (await pc('/api/remote')).phones.at(-1).id; await pc('/api/remote/allow', { id: me, play: true, download: true })
    await page.evaluate(() => localStorage.setItem('place', 'phone')); await page.waitForTimeout(400); await page.reload(); await page.waitForSelector('#bar .pp')
    const look = async name => { await page.waitForTimeout(450); await page.screenshot({ path: `${out}/${id}-${name}.png` }); const l = await page.evaluate(measure, [cdp ? safe : [0, 0, 0, 0], !!wide]); if (l.length) list[name] = l }
    const to = async hash => { await page.evaluate(h => { location.hash = h }, hash); await page.waitForTimeout(500) }
    const act = (n, b) => page.evaluate(async ([n, b]) => (await import('/ui.js')).act(n, b), [n, b])
    await to('#/tracks'); const first = await page.evaluate(async () => (await (await fetch('/api/tracks?limit=1&q=' + encodeURIComponent('とても長い'))).json())[0] || (await (await fetch('/api/tracks?limit=1')).json())[0])
    await act('play', { album: first.album_id }); await page.waitForTimeout(700)
    for (const [n, hash] of [['home', '#/home'], ['albums', '#/albums'], ['album', '#/album/' + first.album_id], ['tracks', '#/tracks'], ['people', '#/people'], ['search', '#/search/' + encodeURIComponent('東山')]]) { await to(hash); await look(n) }
    await to('#/album/' + first.album_id)
    const more = page.locator('.row .more').first(); if (await more.count()) { if (wide) await more.locator('xpath=../..').hover().catch(() => {}); await more.click({ force: true }); await look('menu'); await page.keyboard.press('Escape') }
    await page.locator('#bar').getByRole('button', { name: '播放佇列' }).click(); await look('queue'); await page.locator('#bar').getByRole('button', { name: '播放佇列' }).click({ force: true })
    await page.evaluate(() => { document.getElementById('queue').hidden = true; document.body.classList.remove('queued') })
    await page.getByRole('button', { name: '播放畫面' }).click(); await look('now')
    await page.locator('#now .sent').click(); await look('quality'); await page.keyboard.press('Escape'); await page.keyboard.press('Escape'); await page.waitForTimeout(200)
    // 大量專輯：用力往下甩
    await to('#/albums'); if (cdp) await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 })
    list['捲動'] = [await page.evaluate(async () => {
      const m = document.getElementById('main'), gaps = [], blank = []; let last = performance.now()
      for (let i = 0; i < 150; i++) {
        await new Promise(r => requestAnimationFrame(r)); const n = performance.now(); gaps.push(n - last); last = n; m.scrollTop += 260
        if (i % 5 === 0) { const e = document.elementFromPoint(innerWidth / 3, innerHeight / 2); blank.push(e?.closest('.card, .grid, .book, .board') ? 0 : 1) }
      }
      gaps.sort((a, b) => a - b)
      return `每格中位 ${gaps[75].toFixed(0)} ms、最慢一成 ${gaps[135].toFixed(0)} ms、最慢 ${gaps[149].toFixed(0)} ms、空白 ${blank.reduce((a, b) => a + b)}/${blank.length}、元素 ${document.querySelectorAll('*').length}`
    })]
    await ctx.close()
  }
} catch (e) { console.error(e); process.exitCode = 1 } finally {
  await browser?.close(); server.kill()
  const text = Object.entries(found).map(([id, l]) => `## ${id}\n` + Object.entries(l).map(([n, x]) => `${n}\n` + x.map(t => '  ' + t).join('\n')).join('\n')).join('\n\n')
  writeFileSync(`${out}/${engine}.txt`, text + '\n'); console.log(text)
}
