// 電腦設定頁的手機連接埠與「Tailscale」：換連接埠、一鍵開啟、逐項檢查。Tailscale 的狀態用錄好的，真的判斷與指令在 core/src/away.rs 和 core/tests/away.rs 的測試。
// 用法：node tests/away.mjs <rondo-tool> [webkit|chromium] [截圖資料夾]
import { spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import net from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

const pw = createRequire(import.meta.url)('playwright'), [tool, engine = 'webkit', shots] = process.argv.slice(2), port = 7700 + Math.floor(Math.random() * 200), PC = `http://127.0.0.1:${port}`, dir = mkdtempSync(join(tmpdir(), 'rondo-away-'))
const sleep = ms => new Promise(r => setTimeout(r, ms)), ok = (what, x) => { if (!x) throw Error('不對：' + what); console.log('通過：' + what) }
const until = async (what, f) => { for (let i = 0; i < 100; i++) { if (await f()) return console.log('通過：' + what); await sleep(100) } throw Error('等不到：' + what) }
const pc = async (path, body) => (await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })).json()
const listen = (s, n) => new Promise((ok, no) => s.once('error', no).listen(n, '0.0.0.0', ok))
const NAME = 'pc.tail1234.ts.net', done = [['連接埠', '7475'], ['Tailscale', '已連線'], ['HTTPS', NAME]].map(([what, text]) => ({ what, ok: true, text, act: null }))
const server = spawn(resolve(tool), ['serve', '--data', join(dir, 'data'), '--port', String(port), '--null-audio', '--offline'], { stdio: ['ignore', 'ignore', 'inherit'] })
let browser, state = null, told = 0; const posted = []
try {
  await until('伺服器啟動', () => pc('/api/settings').catch(() => null))
  // 沒有資料夾時會停在第一次使用的畫面
  mkdirSync(join(dir, 'music')); await pc('/api/folders', { folders: [join(dir, 'music')] })
  await pc('/api/remote', { on: true }); const busy = net.createServer()
  await listen(busy, 0); const taken = busy.address().port
  browser = await pw[engine].launch()
  for (const look of ['', 'shelf']) {
    state = null; told = 0
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 }, deviceScaleFactor: 2 }), wrong = []; page.on('pageerror', e => wrong.push(String(e)))
    await page.addInitScript(l => { if (l) localStorage.look = l }, look)
    await page.route('**/api/remote/away', r => { if (r.request().method() === 'POST') posted.push(r.request().postDataJSON()); else if (state?.on) told++; return state ? r.fulfill({ json: state }) : r.continue() })
    const shot = async n => { if (!shots) return; mkdirSync(shots, { recursive: true }); await page.locator('.away').scrollIntoViewIfNeeded(); await page.screenshot({ path: join(shots, `${look || 'night'}-${n}.png`) }) }
    await page.goto(PC + '/#/settings/phone')
    await until('真的檢查過', async () => await page.locator('.checks li').count() > 0)
    const box = page.getByRole('spinbutton', { name: '手機連接埠' }), again = page.getByRole('button', { name: '重新檢查' })
    const before = (await pc('/api/remote')).port
    await box.fill(String(taken)); await box.press('Enter')
    await until('說得出被占用', async () => (await page.locator('#toast').textContent()).includes(`連接埠 ${taken} 已被使用`)); ok('原本的不受影響', (await pc('/api/remote')).port === before)
    // 按一顆鈕：沒安裝 → 等同意 → 自己完成 → 直接出現 QR code
    const main = page.locator('.away > .btn'), next = page.locator('.away > ol.checks'), ON = [...done, { what: '轉送', ok: true, text: '連接埠 7475', act: null }, { what: '主機名', ok: true, text: NAME, act: null }, { what: '手機', ok: null, text: '還沒有連過', act: null }]
    const say = (last, more) => { state = { steps: [...done.slice(0, last?.what === 'Tailscale' ? 1 : 2), last].filter(Boolean), on: false, busy: true, error: null, ...more } }
    await until('開始時只有一顆鈕', async () => await main.textContent() === '開啟外出聽歌' && !await next.isVisible() && !await page.locator('.away code, .away input').first().isVisible())
    ok('沒有像填好的範例', !await page.locator('.away input').getAttribute('placeholder'))
    say({ what: 'Tailscale', ok: false, text: '沒有安裝', act: { open: 'https://tailscale.com/download' } }); await main.click()
    await until('沒安裝時帶去下載', async () => await next.getByRole('link', { name: '開啟網頁' }).getAttribute('href').catch(() => '') === 'https://tailscale.com/download'); ok('送出的是開啟', posted.at(-1)?.on === true); await shot('install')
    say({ what: 'HTTPS', ok: false, text: '等待同意', act: { open: 'https://login.tailscale.com/f/serve?node=abc' } })
    await until('自己走到下一步', async () => (await next.textContent()).includes('等待同意')); await shot('agree')
    const link = await next.getByRole('link').elementHandle(); await sleep(3500); ok('等的時候連結不會被換掉', await link.evaluate(e => e.isConnected)); ok('隨時可以取消', await main.isEnabled() && await main.textContent() === '取消')
    state = { steps: ON, on: true, busy: false, error: null }; await pc('/api/remote/host', { host: NAME })
    await until('完成後直接出現配對畫面', () => page.locator('dialog .invite svg').isVisible())
    ok('QR code 是 HTTPS 的', (await page.locator('dialog .url').textContent()) === 'https://' + NAME); if (shots) await page.screenshot({ path: join(shots, `${look || 'night'}-qr.png`) })
    // 完成時整頁重畫，新的按鈕查到狀態之前先寫著「開啟」：等它也查過才按
    await until('重畫後查過了', () => told > 1); await page.keyboard.press('Escape'); await until('變成關閉', async () => await main.textContent() === '關閉外出聽歌' && (await next.textContent()).includes(NAME)); await shot('on')
    state = { steps: done, on: false, busy: false, error: null }; await main.click(); await until('關得掉', async () => await main.textContent() === '開啟外出聽歌'); ok('送出的是關閉', posted.at(-1)?.on === false)
    state = { ...state, error: 'Tailscale：access denied' }; await main.click(); await until('失敗時說原因', async () => (await next.textContent()).includes('access denied'))
    // 進階：逐項檢查，指令只給人看
    await page.locator('.away summary').click(); state = { steps: [...done, { what: '轉送', ok: false, text: '沒有設定', act: { run: 'tailscale serve --bg http://127.0.0.1:7475' } }], on: false, busy: false, error: null }
    await again.click(); await until('進階看得到指令', async () => await page.locator('.away details code').textContent().catch(() => '') === state.steps[3].act.run); await shot('more')
    ok('不會左右捲', await page.evaluate(() => main.scrollWidth <= main.clientWidth + 1)); ok('沒有程式錯誤 ' + wrong.join(), !wrong.length)
    await pc('/api/remote/host', { host: '' }); await page.close()
  }
  await new Promise(r => busy.close(r)); await pc('/api/remote/port', { port: taken })
  // 重開時被占走：改用下一個，讓出來後一按就換回來
  await pc('/api/remote', { on: false }); const hog = net.createServer(); await listen(hog, taken); await pc('/api/remote', { on: true })
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } }); await page.goto(PC + '/#/settings/phone')
  await until('改用下一個時說清楚', async () => /已被使用，改用/.test(await page.locator('#main').textContent())); if (shots) await page.screenshot({ path: join(shots, 'busy.png') })
  await new Promise(r => hog.close(r)); await page.getByRole('button', { name: '再試一次' }).click(); await until('換回原本的', async () => (await pc('/api/remote')).port === taken)
  console.log('全部通過')
} catch (e) { console.error(e); process.exitCode = 1 } finally { await browser?.close(); server.kill(); await sleep(500); rmSync(dir, { recursive: true, force: true }); process.exit() }
