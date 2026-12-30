// 給有 LUMIN 播放機的人用的小檢查，用瀏覽器按一遍：開始、選播放機、放音、停止、存報告、關掉網頁後程式自己結束。
// 用法：node tests/check.mjs <rondo-check> <fake-lumin> [截圖資料夾]
// 模擬的播放機用真的多播，所以要有區域網路的位址；時間照實走，約一分半鐘。
import { createRequire } from 'node:module'
import { spawn } from 'node:child_process'
import { networkInterfaces } from 'node:os'
import { readFileSync } from 'node:fs'
import assert from 'node:assert/strict'

const { chromium } = createRequire(import.meta.url)('playwright')
const [, , tool, fake, shots] = process.argv
const ip = Object.values(networkInterfaces()).flat().find(a => a.family === 'IPv4' && !a.internal)?.address
if (!ip) { console.log('沒有網路位址，略過'); process.exit(0) }
const name = '小明的客廳' + process.pid

const player = spawn(fake, ['--name', name, '--ip', ip], { stdio: ['pipe', 'pipe', 'inherit'] })
let said = ''
player.stdout.on('data', d => { said += d })
const now = async () => { said = ''; player.stdin.write('now\n'); await new Promise(r => setTimeout(r, 300)); return said }

const tools = []
function start() {
  const p = spawn(tool, ['--no-open', '--from', ip])
  tools.push(p)
  let out = ''
  p.stdout.on('data', d => { out += d })
  const done = new Promise(r => p.on('exit', code => r(code)))
  const url = (async () => { for (;;) { const m = out.match(/http:\/\/127\S+/); if (m) return m[0]; await new Promise(r => setTimeout(r, 50)) } })()
  return { p, done, url }
}

const browser = await chromium.launch()
const errors = []
async function open(url, opt = {}) {
  const page = await (await browser.newContext({ viewport: { width: 1000, height: 820 }, deviceScaleFactor: 2, locale: 'zh-TW', acceptDownloads: true, ...opt })).newPage()
  page.on('pageerror', e => errors.push(String(e)))
  page.on('console', m => m.type() === 'error' && errors.push(m.text()))
  await page.goto(url)
  return page
}
let n = 0
const shot = async (page, what) => shots && page.screenshot({ path: `${shots}/${++n}-${what}.png` })
const press = (page, key) => page.locator(`#buttons [data-key="${key}"]`).click({ timeout: 60_000 })
// 別人的播放機也可能在同一個網路上
const find = async page => {
  await page.waitForFunction(n => [...document.querySelectorAll('#buttons button')].some(b => b.textContent.includes(n) || b.dataset.key === 'yes'), name, { timeout: 60_000 })
  const mine = page.locator('#buttons button', { hasText: name })
  if (await mine.count()) await mine.click()
}

try {
  await new Promise(r => setTimeout(r, 500))
  const a = start()
  const page = await open(await a.url)
  await page.waitForSelector('#buttons button')
  await shot(page, 'start')
  assert.match(await page.textContent('#say'), /不會自己動音量/)
  await page.click('#lang')
  assert.match(await page.textContent('#say'), /never changes the volume/)
  await shot(page, 'english')
  await page.click('#lang')
  await press(page, 'go')
  await find(page)
  await page.waitForFunction(() => document.querySelector('#text').textContent.includes('可以開始放了嗎'), null, { timeout: 60_000 })
  await shot(page, 'agree')
  // 重新整理不會停掉
  await page.reload()
  await press(page, 'yes')
  await press(page, 'all')
  await page.waitForFunction(() => document.querySelector('#say').textContent.includes('交界'), null, { timeout: 60_000 })
  await shot(page, 'join')
  assert.match(await now(), /Playing|Buffering/)
  await page.click('#stop')
  await page.waitForSelector('#end:not([hidden])', { timeout: 60_000 })
  await shot(page, 'report')
  const text = await page.textContent('#report')
  assert.match(text, /提早停止：是/)
  assert.match(text, /自己接到下一首：會/)
  assert.ok(!text.includes('小明') && !text.includes(ip), '報告有個資')
  const [file] = await Promise.all([page.waitForEvent('download'), page.click('#save')])
  assert.equal(file.suggestedFilename(), 'Rondo-check-report.txt')
  assert.equal(readFileSync(await file.path(), 'utf8'), '\ufeff' + text)
  let s = await now()
  assert.match(s, /Stopped/)
  assert.match(s, /ids: \[\]/)
  assert.match(s, /volume: 50/)
  await page.click('#quit')
  assert.equal(await a.done, 0)
  await page.waitForFunction(() => document.querySelector('#say').textContent.includes('已經結束'))

  // 手機大小、深色；放到一半把網頁關掉，程式自己還原再結束
  const b = start()
  const small = await open(await b.url, { viewport: { width: 390, height: 800 }, colorScheme: 'dark' })
  await press(small, 'go')
  await find(small)
  await press(small, 'yes')
  await small.waitForFunction(() => document.querySelector('#say').textContent.includes('六段'), null, { timeout: 60_000 })
  await shot(small, 'small')
  const wide = await small.evaluate(() => document.documentElement.scrollWidth <= innerWidth)
  assert.ok(wide, '手機上超出畫面')
  await new Promise(r => setTimeout(r, 3000))
  assert.match(await now(), /Playing/)
  await small.close({ runBeforeUnload: false })
  const t = Date.now()
  assert.equal(await b.done, 0)
  console.log(`關掉網頁後 ${((Date.now() - t) / 1000).toFixed(0)} 秒結束`)
  assert.match(await now(), /ids: \[\]/)

  // 終端機關掉
  const c = start()
  const page3 = await open(await c.url)
  await press(page3, 'go')
  await find(page3)
  await press(page3, 'yes')
  await page3.waitForFunction(() => document.querySelector('#say').textContent.includes('六段'), null, { timeout: 60_000 })
  await new Promise(r => setTimeout(r, 2000))
  c.p.stdout.destroy()
  c.p.kill('SIGHUP')
  assert.equal(await c.done, 0)
  assert.match(await now(), /ids: \[\]/)
  assert.deepEqual(errors.filter(e => !/ERR_CONNECTION_REFUSED|Failed to load/.test(e)), [])
  console.log('好了')
} finally {
  player.kill()
  tools.forEach(p => p.exitCode === null && p.kill())
  await browser.close()
}
