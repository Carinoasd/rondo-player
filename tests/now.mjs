// 電腦視窗的播放畫面：各種寬度與外觀，按鈕不能被蓋住，睡眠定時的時間不能被切掉。
// 用法：node tests/now.mjs <rondo-tool> <有音樂庫的資料夾>
import { spawn } from 'node:child_process'
import { createRequire } from 'node:module'
const { chromium } = createRequire(import.meta.url)('playwright')
const [tool, data] = process.argv.slice(2), port = 7900 + Math.floor(Math.random() * 90), PC = `http://127.0.0.1:${port}`, sleep = ms => new Promise(r => setTimeout(r, ms))
const pc = async (path, body) => (await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })).json()
const server = spawn(tool, ['serve', '--data', data, '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' })
let browser, bad = 0
try {
  for (let i = 0; i < 60 && !await pc('/api/settings').catch(() => 0); i++) await sleep(200)
  await pc('/api/do/play', { ids: (await pc('/api/tracks?limit=5')).map(t => t.id) }); await pc('/api/do/sleep', { mode: 'track' })
  browser = await chromium.launch()
  for (const look of ['night', 'shelf']) for (const [width, height] of [[1440, 900], [1230, 800], [1024, 600], [760, 640], [480, 700], [480, 420]]) {
    const page = await browser.newPage({ viewport: { width, height } }), wrong = []
    page.on('pageerror', e => wrong.push(String(e)))
    await page.addInitScript(l => localStorage.setItem('look', l), look)
    await page.route('**/api/ext/lyrics/*', r => r.fulfill({ json: { lines: Array.from({ length: 30 }, (_, i) => [i * 2, '虹をわたる風に ' + i]), from: 'lrclib', shift: 0, state: 'ok' } }))
    await page.goto(PC); await page.waitForSelector('#bar .nap:not([hidden])', { state: 'attached' }); await page.click('#bar .cover'); await page.waitForSelector('#now .words button', { state: 'attached' }); await sleep(700)
    wrong.push(...await page.evaluate(() => {
      const at = e => { const r = e.getBoundingClientRect(); return r.width && [r, document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2)] }
      const out = [...document.querySelectorAll('#now .top button')].map(e => [e, at(e)]).filter(([e, x]) => x && !e.contains(x[1])).map(([e]) => '被蓋住：' + e.getAttribute('aria-label'))
      const nap = document.querySelector('#bar .nap')
      return nap.offsetWidth && nap.scrollWidth > nap.clientWidth ? [...out, '睡眠定時被切掉'] : out
    }))
    console.log(look, `${width}×${height}`, wrong.join('、') || '正常'); bad += wrong.length; await page.close()
  }
} finally { await browser?.close(); server.kill() }
process.exit(bad ? 1 : 0)
