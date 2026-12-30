// 鎖住螢幕連續聽的模擬，由 phone.mjs 的 `lock`（加速）與 `long`（正常速度）使用。
// `model` 在網頁裡扮演 iPhone；`locked` 在外面照種子出事，再對照每一秒播了什麼。
// 依據是 WebKit 的原始碼：沒有聲音 10 秒就放掉網頁（WebPageProxy.cpp 的 audibleActivityClearDelay）、
// 中斷時 play() 會被退回並發出 pause（HTMLMediaElement::playInternal）、結束後可能自己接著播（PlatformMediaSession::endInterruption）。
import { execFileSync } from 'node:child_process'
import { readdirSync, readFileSync } from 'node:fs'

/** 在網頁載入前執行。`R` 是加快幾倍：時鐘、計時器和播放速度一起快，網路與電腦的反應時間不變。 */
export function model(R) {
  const real = performance.now.bind(performance), from = real(), day = Date.now(), later = setTimeout.bind(window), every = setInterval.bind(window), stop = clearTimeout.bind(window)
  const held = [], gone = new Set()
  const M = window.M = { R, asleep: false, slow: 0, cut: null, hidden: false, seen: [], naps: [], keys: {}, lost: 0, quiet: 0 }
  const now = M.now = () => (real() - from) * R
  performance.now = () => from + now(); Date.now = () => Math.round(day + now())
  // 網頁被停掉時什麼都不動，醒來才一次補上
  const gate = f => { if (M.asleep) held.push(f); else f() }
  const pass = v => M.asleep ? new Promise(ok => held.push(() => ok(v))) : v
  M.wake = () => { if (!M.asleep) return; M.asleep = false; M.quiet = now(); for (const f of held.splice(0)) f() }
  window.setTimeout = (f, ms = 0, ...a) => { const id = later(() => gate(() => { if (!gone.delete(id)) f(...a) }), Math.max(ms, M.slow * 1000) / R); gone.delete(id); return id }
  window.clearTimeout = window.clearInterval = id => { stop(id); if (held.length) gone.add(id) }
  window.setInterval = (f, ms = 0) => { let at = 0, wait = false; return every(() => { if (wait || now() - at < M.slow * 1000) return; wait = true; gate(() => { wait = false; at = now(); f() }) }, ms / R) }
  // 還沒放掉的整首音檔
  const kept = new Map(), make = URL.createObjectURL, free = URL.revokeObjectURL
  URL.createObjectURL = b => { const u = make.call(URL, b); kept.set(u, b.size); return u }; URL.revokeObjectURL = u => { kept.delete(u); free.call(URL, u) }
  M.blobs = () => [...kept.values()].filter(n => n > 1e6).length
  AbortSignal.timeout = ms => { const c = new AbortController(); setTimeout(() => c.abort(new DOMException('太久', 'TimeoutError')), ms); return c.signal }
  const get = window.fetch
  window.fetch = (...a) => get(...a).then(pass, async e => { await pass(); throw e })
  for (const [o, k] of [[Response.prototype, 'json'], [Response.prototype, 'blob'], [ReadableStreamDefaultReader.prototype, 'read']]) { const f = o[k]; o[k] = function () { return f.call(this).then(pass, async e => { await pass(); throw e }) } }
  const W = window.WebSocket
  window.WebSocket = class extends W {}
  for (const k of ['open', 'message', 'close']) Object.defineProperty(window.WebSocket.prototype, 'on' + k, { set(f) { this.addEventListener(k, e => gate(() => f.call(this, e))) } })
  Object.defineProperty(document, 'hidden', { get: () => M.hidden })
  M.lock = on => { M.hidden = on; if (!on) M.wake(); M.quiet = now(); document.dispatchEvent(new Event('visibilitychange', { bubbles: true })) }

  // ---------- 聲音 ----------
  const P = HTMLMediaElement.prototype, A = window.Audio
  let el = null, heard = false
  window.Audio = function () {
    const a = new A(), on = a.addEventListener.bind(a)
    a.defaultPlaybackRate = a.playbackRate = R; a.preservesPitch = false
    a.addEventListener = (k, f) => on(k, e => gate(() => f(e)))
    on('playing', () => { heard = true })
    a.play = () => {
      if (!M.cut || a !== el) return P.play.call(a)
      // 中斷時不准出聲：新的 iOS 退回並通知，舊的什麼都不說
      M.cut.want = true
      if (M.cut.old) return new Promise(() => {})
      a.dispatchEvent(new Event('pause')); return Promise.reject(new DOMException('中斷', 'AbortError'))
    }
    a.pause = () => { if (M.cut && a === el) M.cut.want = false; P.pause.call(a) }
    return a
  }
  M.use = e => { M.e = e; el = e.player }
  M.interrupt = old => { M.cut = { old, want: !el.paused }; P.pause.call(el) }
  M.release = resume => { const c = M.cut; M.cut = null; if (resume && c.want && !el.ended) { M.wake(); P.play.call(el) } }
  // iPhone 還沒有聲音時登記的按鍵會被丟掉
  navigator.mediaSession.setActionHandler = (k, f) => { if (heard) M.keys[k] = f }
  M.press = (action, more) => { if (M.asleep && M.e.q.playing) M.lost++; M.wake(); M.keys[action]({ action, ...more }) }

  // ---------- 記錄 ----------
  const sound = () => !el.paused && !el.ended && el.readyState >= 3 && !M.cut
  M.waits = () => { try { return M.e.state().wait || '' } catch { return '' } }
  let tick = 0, was = 0
  every(() => {
    if (!el) return
    // 加速後瀏覽器的 timeupdate 太稀，補到和 iPhone 差不多密
    if (R > 1 && !el.paused && !el.ended && !M.asleep) el.dispatchEvent(new Event('timeupdate'))
    // 自己被卡住的那段不知道有沒有聲音，不算
    const t = now(); if (sound() || !M.hidden || t - was > 500 * R) M.quiet = t
    was = t
    if (!M.asleep && t - M.quiet > 10000 + 400 * R) { M.asleep = true; M.naps.push([t, M.e.q.playing, !!M.cut]) }
    if (R === 1 && ++tick % 8) return
    const q = M.e.q, live = !el.loop && el.duration > 5 && el.readyState >= 1 && !el.paused
    M.seen.push([Math.round(t), q.index, live ? el.currentTime : null, q.playing, M.asleep ? '' : M.waits(), M.asleep, !!M.cut, q.counted])
  }, 30)
}

/** 固定種子的亂數；同一個種子每次都一樣。 */
const dice = s => () => { s = s + 0x6D2B79F5 | 0; let t = Math.imul(s ^ s >>> 15, 1 | s); t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) / 4294967296 }
const clock = ms => { const s = Math.round(ms / 1000); return `${Math.floor(s / 3600)}:${String(Math.floor(s / 60) % 60).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}` }

/** `net` 控制網路：line(通不通)、wedge(新的連線也不通)、server(幾毫秒後才開回來)。 */
export async function locked({ page, pc, phone, songs, net, R, minutes, seed, calm, stats }) {
  const roll = dice(seed), between = (a, b) => a + (b - a) * roll(), pick = l => l[Math.floor(roll() * l.length)]
  const wrong = [], did = [], moves = [], excuse = []
  const get = (f, a) => page.evaluate(f, a), now = () => get(() => M.now())
  const wait = s => new Promise(ok => setTimeout(ok, s * 1000 / R))
  const bad = (at, text) => { wrong.push([at, text]); console.log(`　不對 ${clock(at)}　${text}`) }
  // 同一首不連著出現，才分得出是哪一次
  const ids = []; while (ids.length < Math.ceil(minutes / 3) + 25) { const x = pick(songs); if (x.id !== ids.at(-1)) ids.push(x.id) }
  const dur = ids.map(i => songs.find(s => s.id === i).dur)
  await get(async () => M.use(await import('/phone-engine.js')))
  await get(async ids => (await import('/ui.js')).act('play', { ids }), ids)
  await page.waitForFunction(() => !M.e.player.loop && M.e.player.duration > 5 && M.e.player.currentTime > 1)
  await get(() => M.lock(true))
  const start = await now(), end = start + minutes * 60e3
  const look = () => get(() => ({ at: M.now(), index: M.e.q.index, pos: M.e.q.pos, dur: M.e.q.dur, playing: M.e.q.playing, wait: M.waits(), asleep: M.asleep, cut: !!M.cut, live: !M.e.player.loop && M.e.player.duration > 5 && !M.e.player.paused, t: M.e.player.currentTime }))
  const press = async (key, more) => { const a = await look(); await get(([k, m]) => M.press(k, m), [key, more]); moves.push({ at: a.at, key, to: more?.seekTime, index: a.index, pos: a.pos }) }
  const lines = l => l.map(([t, x]) => `　　　${clock(Math.max(0, t))} ${x}`).join('\n')
  /** 手機紀錄：已經送到電腦的，加上還在手機裡的。 */
  const trail = async () => { const zero = await get(() => Date.now() - M.now()), sent = (await pc('/api/report')).text.split('\n').map(l => /^(\d+-\d+ [\d:]+) 手機 \d+：(.*)/.exec(l)).filter(Boolean).map(m => [Date.parse(`${new Date(zero).getFullYear()}-${m[1]}Z`) + new Date(zero).getTimezoneOffset() * 60e3 - zero, m[2]]), kept = await get(() => { try { return JSON.parse(localStorage.phoneLog) } catch { return [] } }); return [...sent, ...kept.map(x => [x[0] - zero, x[1] + ' ' + x[2]])] }
  /** 真的有往前播才算。 */
  const going = async () => { const a = await look(); if (!a.playing || !a.live) return false; await wait(1.5); const b = await look(); return b.playing && b.live && (b.index !== a.index || b.t > a.t) }
  async function recover(what, seconds = 120) {
    const from = await now()
    while (await now() < from + seconds * 1000) { if (await going()) return true; await wait(2) }
    const s = await look(); bad(s.at, `${what}之後沒有接回：第 ${s.index + 1} 首 ${s.pos.toFixed(0)} 秒，顯示${s.playing ? '在播' : '暫停'}${s.asleep ? '，網頁被停掉' : ''}`)
    console.log(lines((await trail()).slice(-25)))
    // 打開畫面，讓後面的還能繼續測
    await get(() => { M.lock(false) }); await wait(20); if (!await going()) { if (!(await look()).playing) await press('play'); else await get(i => M.e.acts.goto({ index: i }), s.index) ; await wait(20) }
    const l = await look(); moves.push({ at: from, till: l.at, key: 'rescue' }); await get(() => M.lock(true))
    return false
  }
  const during = async (f) => { const from = await now(); await f(); excuse.push([from, await now()]) }
  const secs = (a, b) => Math.round(between(a, b))
  const events = {
    短斷線: async () => { const s = secs(3, 20); await during(async () => { net.line(false); await wait(s); net.line(true) }); return s + ' 秒' },
    長斷線: async () => { const s = secs(200, 900); await during(async () => { net.line(false); await wait(s); net.line(true) }); return s + ' 秒' },
    換網路: async () => { const s = pick([0, secs(10, 90)]); await during(async () => { net.wedge(s > 0); await wait(s); net.wedge(false, true) }); return s ? `${s} 秒都不回應` : '只有舊的連線卡住' },
    斷線時下一首: async () => { const s = secs(20, 90); await during(async () => { pick([() => net.line(false), () => net.wedge(true)])(); await wait(2); await press('nexttrack'); await wait(s); net.line(true); net.wedge(false, true) }); return s + ' 秒' },
    電腦重開: async () => { const s = secs(5, 120); await during(() => net.server(s * 1000 / R)); return s + ' 秒後打開' },
    電腦重開時下一首: async () => { const s = secs(20, 90); await during(async () => { const back = net.server(s * 1000 / R); await wait(4); await press('nexttrack'); await wait(5); await press('nexttrack'); await back }); return s + ' 秒後打開' },
    來電: async () => {
      const s = secs(4, 120), old = roll() < .5, back = roll() < .5
      await during(async () => { await get(o => M.interrupt(o), old); await wait(s); await get(b => M.release(b), back); await wait(2) })
      const l = await look(); if (back) return `${s} 秒，自己接回${old ? '（舊的 iOS）' : ''}`
      if (l.playing && !l.live) bad(l.at, '來電後沒有聲音，卻顯示在播')
      if (!l.live || !l.playing) await press('play'); return `${s} 秒，按播放接回${old ? '（舊的 iOS）' : ''}`
    },
    換歌時來電: async () => {
      const l = await look(); await press('seekto', { seekTime: dur[l.index] - 4 }); await wait(between(1, 6)); const s = secs(15, 90), old = roll() < .5
      await during(async () => { await get(o => M.interrupt(o), old); await wait(s); await get(() => M.release(true)); await wait(2) }); return s + ' 秒' + (old ? '（舊的 iOS）' : '')
    },
    放不出聲音: async () => {
      // iOS 26 的主畫面網頁有時 play() 成功卻沒有聲音，也不前進（WebKit 295518）
      const a = await look(); await get(() => { M.e.player.defaultPlaybackRate = M.e.player.playbackRate = 0 })
      await during(async () => { for (let i = 0; i < 60 && (await look()).playing; i++) await wait(3) }); const b = await look()
      if (b.playing) bad(b.at, '沒有聲音，卻一直顯示在播'); if (b.index !== a.index && b.index !== a.index + 1) bad(b.at, `沒有聲音，卻從第 ${a.index + 1} 首跳到第 ${b.index + 1} 首`)
      await get(() => { M.e.player.defaultPlaybackRate = M.e.player.playbackRate = M.R }); await press('play'); return '停下來並說明'
    },
    網頁停住: async () => { const s = secs(20, 60); await during(() => get(ms => { const f = performance.now(), e = f + ms; while (performance.now() < e); }, s * 1000)); return s + ' 秒' },
    計時器變慢: async () => { const s = secs(60, 200), n = secs(5, 30); await get(n => { M.slow = n }, n); await wait(s); await get(() => { M.slow = 0 }); return `${s} 秒內每 ${n} 秒才動一次` },
    下一首: async () => { await press('nexttrack') },
    連按下一首: async () => { for (let i = 0; i < 3; i++) { await press('nexttrack'); await wait(between(.3, 3)) } },
    上一首: async () => { await press('previoustrack') },
    暫停再播: async () => { const s = secs(3, 90); await press('pause'); await wait(1); const l = await look(); if (l.playing || l.live) bad(l.at, '按了暫停沒有停'); await during(() => wait(s)); await press('play'); return s + ' 秒' },
    拖動: async () => { const l = await look(), to = Math.round(dur[l.index] * pick([between(.05, .4), between(.6, .9)])); await press('seekto', { seekTime: to }); return `到 ${to} 秒` },
    打開螢幕: async () => { await get(() => M.lock(false)); await wait(secs(3, 30)); await get(() => M.lock(true)) },
  }
  const deck = () => Object.keys(events).map(k => [roll(), k]).sort((a, b) => a[0] - b[0]).map(x => x[1])
  let bag = [], meter = 0
  while (await now() < end) {
    const quiet = calm ? 600 : between(30, 130), till = await now() + quiet * 1000
    while (await now() < Math.min(till, end)) { await wait(Math.min(5, quiet)); if (stats && await now() - meter > (R > 1 ? 300e3 : 60e3)) { meter = await now(); await stats(await look()) } }
    if (await now() >= end) break
    if (!bag.length) bag = calm ? ['換網路', '電腦重開', '來電', '短斷線', '下一首'] : deck()
    // 快到底了就從頭再來會混淆，佇列本來就排得夠長
    const name = bag.shift(), at = await now(), l = await look(), how = await events[name]()
    did.push(name); console.log(`${clock(at - start)}　第 ${l.index + 1} 首 ${l.pos.toFixed(0)} 秒　${name}${how ? '　' + how : ''}`)
    await recover(name)
  }
  net.line(true); net.wedge(false, true); await recover('最後', 60); await wait(30)
  const done = await look(), seen = await get(() => M.seen), naps = await get(() => M.naps), lost = await get(() => M.lost)
  await get(() => { M.lock(false); M.e.q.playing && M.e.acts.toggle() }); moves.push({ at: done.at, key: 'pause' }); await wait(20)

  // ---------- 對照 ----------
  // 每首歌一次「播放」：從換到它，到換到下一首
  const acted = (a, b, ...keys) => moves.find(m => (!keys.length || keys.includes(m.key) || m.key === 'rescue') && m.at <= b + 300 * R && (m.till || m.at) >= a - 100 * R), LAG = 3 + R / 8
  const heard = new Map(); let v = null, still = null, played = 0, before = 0
  const close = (s, next) => {
    const d = dur[v.index], half = v.high >= Math.min(d / 2, 240) || !!v.done
    if (half !== v.counted) bad(v.at, `第 ${v.index + 1} 首聽到 ${v.high.toFixed(0)} 秒（共 ${d.toFixed(0)} 秒），${v.counted ? '卻' : '沒有'}算一次播放`)
    if (half) heard.set(ids[v.index], (heard.get(ids[v.index]) || 0) + 1)
    if (!next || acted(v.at, s[0], 'nexttrack', 'previoustrack')) return
    if (next !== v.index + 1) bad(s[0], `第 ${v.index + 1} 首之後跳到第 ${next + 1} 首`)
    if (v.last + v.blind < d - Math.max(3, d * .03) - LAG) bad(s[0], `第 ${v.index + 1} 首只播到 ${v.last.toFixed(0)} 秒（共 ${d.toFixed(0)} 秒）就換歌`)
  }
  for (const s of seen) {
    const [t, index, pos, playing, why, asleep, cut, counted] = s; if (t > done.at) break
    // 網頁整個卡住時量不到，那段照經過的時間算
    const passed = (t - before) / 1000; before = t; if (v && passed > 10) v.blind = passed
    if (!v || v.index !== index) { if (v) { if (index === v.index + 1 && v.last + v.blind > dur[v.index] - Math.max(3, dur[v.index] * .03) - LAG && !acted(v.at, t, 'nexttrack')) v.done = true; close(s, index) } v = { index, at: t, last: 0, high: 0, blind: 0, first: true, counted: false } }
    v.counted ||= counted
    if (pos !== null) {
      const step = pos - v.last
      if (v.first ? pos > passed + LAG && !acted(v.at, t) : Math.abs(step) > LAG && step > passed + LAG && !acted(v.at, t, 'seekto', 'previoustrack')) bad(t, `第 ${index + 1} 首漏掉 ${v.last.toFixed(0)}–${pos.toFixed(0)} 秒`)
      if (!v.first && step < -LAG && !acted(v.at, t, 'seekto', 'previoustrack')) bad(t, `第 ${index + 1} 首重播 ${pos.toFixed(0)}–${v.last.toFixed(0)} 秒`)
      if (step > 0 && step < 2 + R / 4) played += step
      const moved = v.first || pos !== v.last
      Object.assign(v, { blind: 0, last: pos, high: Math.max(v.high, pos), at: t, first: false }); if (moved) still = null
    }
    // 顯示在播卻沒有前進：網路不通時要說原因，通了要在 90 秒內接回
    if (!playing) { still = null; continue }
    if (pos === null || still) {
      still ||= { t, why: false }; still.why ||= !!why
      const free = excuse.filter(([a, b]) => a <= t && b >= still.t).reduce((n, [, b]) => Math.max(n, b), still.t)
      if (!still.told && t - free > 90e3) { still.told = true; bad(still.t, `第 ${index + 1} 首停住${asleep ? '（網頁被停掉）' : ''}，卻顯示在播`) }
      if (!still.told && t - still.t > 60e3 && !still.why && !cut && !asleep) { still.told = true; bad(still.t, `第 ${index + 1} 首停住，沒有說原因`) }
    } else still = { t, why: false }
  }
  if (v) close([done.at], null)
  for (const [t, playing, cut] of naps) if (playing && !cut) bad(t, '還在播的時候網頁被停掉')
  if (lost) bad(done.at, `${lost} 次按鍵時網頁已經被停掉`)
  const zone = (await pc('/api/zones')).find(z => z.id === phone), after = await look()
  if (zone.index !== after.index || zone.track?.id !== ids[after.index]) bad(after.at, `電腦記的是第 ${zone.index + 1} 首，手機是第 ${after.index + 1} 首`)
  const rows = await pc('/api/tracks?limit=100'), plays = new Map(rows.map(t => [t.id, t.plays || 0]))
  for (const s of songs) if ((heard.get(s.id) || 0) !== plays.get(s.id)) bad(done.at, `${s.title} 播了 ${heard.get(s.id) || 0} 次，記成 ${plays.get(s.id)} 次`)
  const log = await trail(); if (log.length > 1000 || log.some(x => /長|歌手|鎖住|http|\/|stream\w{6}/.test(x[1]))) bad(done.at, '手機紀錄太大，或有不該記的內容')
  // 出錯前後手機記下的
  for (const [at, text] of wrong.slice(0, 5)) console.log(`${clock(at)} ${text}\n${lines(log.filter(([t]) => t > at - 60e3 && t < at + 120e3).slice(0, 60))}`)
  return { wrong, did, log, span: done.at - start, played, songs: done.index + 1, plays: [...plays.values()].reduce((a, b) => a + b, 0), naps: naps.length }
}

/** 用掉的記憶體（MB，`parts` 照行程的種類分），和開著的連線。只看 Linux 的 /proc。 */
export function usage(root, port) {
  const all = readdirSync('/proc').filter(x => /^\d+$/.test(x)).map(p => { try { const s = readFileSync(`/proc/${p}/stat`, 'utf8'); return { p: +p, up: +s.slice(s.lastIndexOf(')') + 2).split(' ')[1] } } catch { return null } }).filter(Boolean)
  const mine = new Set([root]); for (let n = 0; n !== mine.size;) { n = mine.size; for (const x of all) if (mine.has(x.up)) mine.add(x.p) }
  let kb = 0; const parts = {}
  for (const p of mine) try { const n = +/^Pss:\s+(\d+)/m.exec(readFileSync(`/proc/${p}/smaps_rollup`, 'utf8'))?.[1] || 0, line = readFileSync(`/proc/${p}/cmdline`, 'utf8'), kind = /--type=(\S+?)[\0 ]/.exec(line)?.[1] || (/chrom|headless/.test(line) ? 'browser' : p === root ? 'test' : 'other'); kb += n; parts[kind] = Math.round((parts[kind] || 0) + n / 1024) } catch { /* 剛結束 */ }
  const links = execFileSync('sh', ['-c', `cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | awk '$4=="01"{print $2}' | grep -c ':${port.toString(16).toUpperCase().padStart(4, '0')}$' || true`], { encoding: 'utf8' })
  return { mb: Math.round(kb / 1024), parts, links: +links }
}
