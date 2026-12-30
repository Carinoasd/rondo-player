// 五萬首時，按下去到畫好要多久。資料用 speed.py make／run 做好的。用法：node tests/speed.mjs <資料夾> <rondo-tool>... ；ROUNDS=5。LOOK=shelf 換成書架，SLOW=4 把網頁的 CPU 降速 4 倍。
// 捲動量兩種：一格 120 點是用滾輪，700 點是一直往下甩。每個版本輪流量，取中位數。「畫好」是內容出現、而且之後 100 毫秒內版面不再變，扣掉那 100 毫秒；「忙」是主執行緒做事的時間。
import { spawn } from 'node:child_process'
import { existsSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { basename, join, resolve } from 'node:path'

const { chromium } = createRequire(import.meta.url)('playwright')
const [root, ...tools] = process.argv.slice(2), rounds = +process.env.ROUNDS || 5, sleep = ms => new Promise(r => setTimeout(r, ms)), mid = l => [...l].sort((a, b) => a - b)[l.length >> 1]
const out = tools.map(() => new Map())

async function once(n, tool) {
  const port = 7850 + n, base = `http://127.0.0.1:${port}`, data = readdirSync(root).filter(x => x.startsWith('data-') && existsSync(join(root, x, 'library.db')))
  const home = join(root, data.find(x => x === `data-${n}-${basename(tool)}`) || data[0]), put = (k, v) => { if (!out[n].has(k)) out[n].set(k, []); out[n].get(k).push(v) }
  const server = spawn(resolve(tool), ['serve', '--data', home, '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' })
  const browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] })
  try {
    for (;;) { try { await fetch(base + '/api/settings'); break } catch { await sleep(5) } }
    await sleep(3000)
    const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage(), cdp = await page.context().newCDPSession(page); await cdp.send('Performance.enable')
    const busy = async () => Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(m => [m.name, m.value])).TaskDuration * 1000
    await page.addInitScript(() => {
      // 動到畫面的最後一次；播放列的時間一直在走，不算
      window.quiet = go => new Promise(ok => {
        const from = performance.now(), main = document.getElementById('main'); let last = from, seen = false
        const o = new MutationObserver(() => { last = performance.now(); seen = true }); o.observe(main, { childList: true, subtree: true, attributes: true, attributeFilter: ['src'] })
        go(); const look = () => { const now = performance.now(); if (seen && now - last > 100) { o.disconnect(); requestAnimationFrame(() => ok(last - from)) } else setTimeout(look, 5) }; look()
      })
    })
    if (process.env.LOOK) await page.addInitScript(l => localStorage.setItem('look', l), process.env.LOOK)
    if (process.env.SLOW) await cdp.send('Emulation.setCPUThrottlingRate', { rate: +process.env.SLOW })
    let t = performance.now(), b
    await page.goto(base); await page.waitForSelector('#main .card, #main .book, #main .hero'); put('開啟畫面到首頁出現', performance.now() - t); await sleep(1500)
    const albums = await (await fetch(base + '/api/browse/albums')).json(), people = await (await fetch(base + '/api/browse/people')).json(), lists = (await (await fetch(base + '/api/pl')).json()).lists
    const go = async (name, hash) => { b = await busy(); const ms = await page.evaluate(h => window.quiet(() => { location.hash = h }), hash); put(name, ms); put(name + '　忙', await busy() - b); await sleep(150) }
    for (let i = 0; i < 2; i++) {
      const k = i ? '（再次）' : ''
      await go('專輯頁' + k, '#/albums'); await go('一張專輯' + k, '#/album/' + albums[40 + i].id); await go('人物頁' + k, '#/people'); await go('一位人物' + k, '#/person/' + people[2 + i].id); await go('曲目' + k, '#/tracks'); await go('一份播放清單' + k, '#/list/' + lists[i].id); await go('首頁' + k, '#/home')
    }
    for (const q of ['水', 'love', 'きせき']) {
      b = await busy(); const ms = await page.evaluate(q => window.quiet(() => { const i = document.getElementById('search'); i.focus(); i.value = q; i.dispatchEvent(new InputEvent('input', { bubbles: true })) }), q); put('打字搜尋「' + q + '」', ms); put('打字搜尋「' + q + '」　忙', await busy() - b); await sleep(150)
    }
    const roll = async (name, hash) => {
      await page.evaluate(h => { location.hash = h }, hash); await sleep(700)
      for (const step of [120, 700]) {
        b = await busy()
        const l = await page.evaluate(step => new Promise(ok => { const m = document.getElementById('main'), l = []; let p = performance.now(), n = 0; const f = () => { const t = performance.now(); l.push(t - p); p = t; m.scrollTop += step; if (++n < 120) requestAnimationFrame(f); else ok(l) }; requestAnimationFrame(f) }), step)
        l.sort((a, b) => a - b); put(`${name} ${step}　一般`, mid(l)); put(`${name} ${step}　最慢的 5%`, l[Math.floor(l.length * .95)]); put(`${name} ${step}　忙`, (await busy() - b) / l.length); await sleep(400)
      }
    }
    await roll('專輯捲動', '#/albums'); await roll('曲目捲動', '#/tracks')
    await cdp.send('HeapProfiler.collectGarbage'); put('網頁記憶體 MB', Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(m => [m.name, m.value])).JSHeapUsedSize / 1048576)
  } finally { await browser.close(); server.kill(); await sleep(300) }
}

for (let r = 0; r < rounds; r++) for (let i = 0; i < tools.length; i++) { const n = r % 2 ? tools.length - 1 - i : i; await once(n, tools[n]) }
for (const k of out[0].keys()) { const m = out.map(o => mid(o.get(k))); console.log(k.padEnd(20, '　') + m.map(x => x.toFixed(1).padStart(9)).join('') + (m.length > 1 ? `${((m.at(-1) / m[0] - 1) * 100).toFixed(0).padStart(7)}%` : '') + `   ${Math.min(...out[0].get(k)).toFixed(0)}–${Math.max(...out[0].get(k)).toFixed(0)}`) }
