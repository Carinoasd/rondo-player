// 弱網路量測：所有串流共用一條固定頻寬，量播放停住幾秒。用法：node tests/weak.mjs <rondo-tool> <webkit|chromium> <kbps> [秒數]
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import http from 'node:http'
import net from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
const pw = createRequire(import.meta.url)('playwright')
const [tool, engine, rate, seconds = '60'] = process.argv.slice(2), dir = mkdtempSync(join(tmpdir(), 'rondo-weak-')), port = +process.env.PORT || 7600 + process.pid % 300, PC = `http://127.0.0.1:${port}`, sleep = ms => new Promise(r => setTimeout(r, ms))
const pc = async (path, body) => { const r = await fetch(PC + path, body && { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); if (!r.ok) throw Error(`${path} ${r.status}`); return r.json() }
mkdirSync(join(dir, 'music'))
for (const i of [1, 2, 3]) execFileSync('ffmpeg', ['-v', 'error', '-f', 'lavfi', '-i', `anoisesrc=d=240:a=.1:seed=${i}`, '-ac', '2', '-c:a', 'libmp3lame', '-b:a', '320k', '-metadata', `title=曲${i}`, '-metadata', 'album=專輯', '-metadata', `track=${i}`, join(dir, 'music', `${i}.mp3`)])
const server = spawn(resolve(tool), ['serve', '--data', join(dir, 'data'), '--port', String(port), '--null-audio', '--offline'], { stdio: 'ignore' })
let browser, free = 0; const sent = {}
try {
  for (let i = 0; ; i++) try { await pc('/api/settings'); break } catch (e) { if (i > 60) throw e; await sleep(200) }
  await pc('/api/folders', { folders: [join(dir, 'music')] }); while ((await pc('/api/tracks?limit=9')).length < 3) await sleep(200)
  await pc('/api/remote', { on: true }); const target = (await pc('/api/remote')).port
  // 只有串流排隊經過同一條窄的線；小塊輪流送，和真的網路一樣互相搶
  const link = http.createServer((q, s) => {
    const r = http.request({ host: '127.0.0.1', port: target, path: q.url, method: q.method, headers: { ...q.headers, host: `127.0.0.1:${target}`, ...(q.headers.origin && { origin: `http://127.0.0.1:${target}` }) } }, async a => {
      s.writeHead(a.statusCode, a.headers); if (!q.url.startsWith('/stream/')) return a.pipe(s)
      s.on('close', () => a.destroy())
      try { for await (const b of a) for (let i = 0; i < b.length; i += 4096) {
        const c = b.subarray(i, i + 4096), at = free = Math.max(free, Date.now()) + c.length * 8 / +rate; await sleep(at - Date.now()); if (s.destroyed) return
        sent[q.url] = (sent[q.url] || 0) + c.length; if (!s.write(c)) await new Promise(k => { s.once('drain', k); s.once('close', k) })
      } } catch { /* 對方不要了 */ } s.end()
    }); r.on('error', () => s.destroy()); q.pipe(r)
  })
  link.on('upgrade', (q, a) => { const b = net.connect(target, '127.0.0.1', () => { b.write(`GET ${q.url} HTTP/1.1\r\n` + Object.entries({ ...q.headers, host: `127.0.0.1:${target}`, origin: `http://127.0.0.1:${target}` }).map(([k, v]) => `${k}: ${v}\r\n`).join('') + '\r\n'); a.pipe(b).pipe(a) }); a.on('error', () => b.destroy()); b.on('error', () => a.destroy()) })
  await new Promise(k => link.listen(0, '127.0.0.1', k))
  browser = await pw[engine].launch(engine === 'chromium' ? { args: ['--autoplay-policy=no-user-gesture-required'] } : {})
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } }), { code } = await pc('/api/remote/invite', {})
  await page.goto(`http://127.0.0.1:${link.address().port}/#${code}`); await page.waitForSelector('#nav')
  await pc('/api/remote/allow', { id: (await pc('/api/remote')).phones[0].id, play: true }); await page.evaluate(() => localStorage.setItem('place', 'phone')); await sleep(400); await page.reload(); await page.waitForSelector('#bar .pp')
  const ids = (await pc('/api/tracks?limit=9')).sort((a, b) => a.no - b.no).map(t => t.id)
  const out = await page.evaluate(async ([ids, seconds]) => {
    const { act } = await import('/ui.js'), { player } = await import('/phone-engine.js'); await act('play', { ids })
    const from = performance.now(); while ((player.loop || player.currentTime < .2) && performance.now() - from < 20000) await new Promise(r => setTimeout(r, 50))
    const wait = performance.now() - from; let stuck = 0, times = 0, still = false, last = player.currentTime, at = performance.now()
    const end = at + seconds * 1000; let low = 1e9
    while (performance.now() < end) { await new Promise(r => setTimeout(r, 200)); const n = performance.now(), t = player.loop ? last : player.currentTime; if (t === last) { stuck += n - at; if (!still) times++; still = true } else still = false; const b = player.buffered; if (n > end - 20000) low = Math.min(low, (b.length ? b.end(b.length - 1) : 0) - t); last = t; at = n }
    return { wait, stuck, times, low, at: player.currentTime }
  }, [ids, +seconds])
  console.log(`${engine} ${rate} kbps　開始等 ${(out.wait / 1000).toFixed(1)} 秒　停住 ${out.times} 次共 ${(out.stuck / 1000).toFixed(1)} 秒　播到 ${out.at.toFixed(0)} 秒　最後 20 秒最低存量 ${out.low.toFixed(1)} 秒　各網址送出 ${Object.values(sent).map(n => (n / 1e6).toFixed(1)).join('、')} MB`)
} catch (e) { console.error(e); process.exitCode = 1 } finally { await browser?.close(); server.kill(); await sleep(200); rmSync(dir, { recursive: true, force: true }); process.exit() }
