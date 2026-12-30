// 手機自己的播放：佇列、接續下一首、斷線接回、鎖定畫面。不碰畫面，狀態由 `tell` 送出去。
import * as store from './phone-store.js'
import { note } from './phone-log.js'

const BLOB = 40e6 // 下一首在這個大小以內就先整首抓好
const STUCK = 7 // 幾秒沒有前進就當作斷線；iPhone 鎖住後約 10 秒沒有聲音就會停掉網頁，要在那之前處理
const GIVE_UP = 30 * 60 // 連不到電腦時等幾秒才停下來
const audio = new Audio()
audio.preload = 'auto'
export const player = audio

/** 這支手機的播放狀態；`ids` 可能很長，改了要換新的陣列。 */
export const q = { ids: [], index: -1, pos: 0, dur: 0, volume: 100, repeat: 'off', format: null, rev: null, phone: null, radio: null, playing: false, counted: false }
let own = () => null, tell = () => {}, say = () => {}, me = () => ({}), net = () => 'wifi', cutOff = () => {}
const songs = new Map() // 編號 → 曲目資料
/** 換網路後，舊的連線可能不回應也不報錯，所以每個請求都有期限。`more` 是有收到東西，重新計時。 */
async function ask(name, run, signal, seconds = 20) {
  const c = new AbortController(), from = performance.now(), stop = () => c.abort(); let late = false, timer = 0
  const more = () => { clearTimeout(timer); timer = setTimeout(() => { late = true; c.abort() }, seconds * 1000) }
  more(); if (signal?.aborted) stop(); signal?.addEventListener('abort', stop)
  try { return await run(c.signal, more) } catch (e) {
    if (!signal?.aborted && e.status !== 409) note('net', `${name} ${late ? 'late' : e.status || 'fail'} ${Math.round((performance.now() - from) / 1000)}`)
    throw late ? TypeError('太久') : e
  } finally { clearTimeout(timer); signal?.removeEventListener('abort', stop) }
}
const json = (url, body, signal) => ask(/^\/api\/(\w+)/.exec(url)[1], async signal => {
  const r = await fetch(url, body === undefined ? { signal } : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal }), d = await r.json().catch(e => { if (signal.aborted) throw e; return {} })
  if (r.status === 401) location.reload()
  if (!r.ok) throw Object.assign(Error(T.said(d.error) || T`操作失敗`), { status: r.status, data: d })
  return d
}, signal, url === '/api/stream' ? 12 : 20)
/** 連不到電腦，而不是電腦說不行；Tailscale 找不到 Rondo 時回 502。 */
const away = e => !e?.status || (e.status >= 502 && e.status <= 504)
const WAIT = () => T`連不到電腦，連上就接著播`
let later = ''
/** 螢幕關著時說了也看不到，打開再說。 */
const speak = text => { if (document.hidden) later = text; else say(text) }

// ---------- 音質 ----------
const type = { mp3: 'audio/mpeg', aac: 'audio/mp4; codecs="mp4a.40.2"', alac: 'audio/mp4; codecs="alac"', flac: 'audio/flac', wav: 'audio/wav', aiff: 'audio/aiff' }
/** 這支手機放得出來的格式；其他的由電腦轉好再送。 */
export const able = () => ({ can: Object.keys(type).filter(k => audio.canPlayType(type[k])), rate: /iPhone|iPad|Android/.test(navigator.userAgent) || navigator.maxTouchPoints > 1 ? 96000 : 192000 })
export const prefs = { wifi: 'auto', cell: 'auto', save: 'original' }
let speed = 0, slowUntil = 0
/** 自動：在家送原檔，外出送高音質；量到的速度不夠，或剛卡住過，就再降。 */
function quality(t) {
  const at = net(), want = prefs[at]
  if (want !== 'auto') return want
  const kbps = t?.bits ? (t.rate || 48000) * t.bits * 2 / 1000 : 1000, bps = speed * 8 / 1000, slow = Date.now() < slowUntil
  if (at === 'wifi' && !slow && (!speed || bps > kbps * 1.3)) return 'original'
  return (slow && at !== 'wifi') || (speed && bps < 500) ? 'low' : 'high'
}

// ---------- 曲目資料 ----------
export function know(list) { for (const t of list) songs.set(t.id, t); return list }
/** 依編號取得曲目；連不到電腦時用下載時存下來的。 */
export async function rows(ids) {
  const miss = ids.filter(i => !songs.has(i))
  for (const i of miss) { const s = store.song(i); if (s) songs.set(i, s.track) }
  const lack = miss.filter(i => i > 0 && !songs.has(i))
  for (let i = 0; i < lack.length; i += 400) know(await json('/api/rows?ids=' + lack.slice(i, i + 400).join(',')))
  return ids.map(i => songs.get(i)).filter(Boolean)
}
export const renew = () => drop()
export const loved = (id, on) => { const t = songs.get(id); if (t) t.liked = on }
export const forget = () => { const now = songs.get(current()); songs.clear(); if (now) songs.set(now.id, now) }
/** 下載的歌接回新的編號後，佇列也跟著換。 */
export function swap(m) {
  if (!m?.size || !q.ids.some(i => m.has(i))) return
  for (const [a, b] of m) { const s = store.song(b); if (s && !songs.has(b)) songs.set(b, s.track); else if (songs.has(a) && !songs.has(b)) songs.set(b, songs.get(a)) }
  past = past.map(p => ({ ...p, ids: p.ids.map(i => m.get(i) ?? i) }))
  q.ids = q.ids.map(i => m.get(i) ?? i); drop(); show(true); push(true)
}
const current = () => q.ids[q.index]
export const track = () => songs.get(current())

// ---------- 狀態 ----------
let nap = null // 睡眠定時：{ mode: 'time' | 'track' | 'album', at }
let past = [] // 改動之前的佇列，復原用
export const state = () => ({ track: track() || null, index: q.index, count: q.ids.length, pos: q.pos, dur: q.dur || track()?.dur || 0, playing: q.playing, idle: !q.ids.length, out: null, error: null, wait: waiting(), repeat: q.repeat, volume: q.volume, exclusive: false, auto: false, eq: null, radio: q.radio && { title: q.radio.title }, undo: past.length > 0, sleep: nap && { mode: nap.mode, left: nap.at ? Math.max(0, (nap.at - Date.now()) / 1000) : 0 } })
/** 該有聲音卻還沒有的原因；剛斷的不算。 */
export const waiting = () => !q.playing || open ? '' : lost && tries > 1 ? T`連不到電腦` : performance.now() - muted > 10000 ? T`準備中` : ''
let shown = 0
export function show(queue) {
  shown = performance.now(); tell({ type: 'state', state: state(), queue: !!queue }); session()
}
export async function queue() {
  const lo = Math.max(0, q.index - 20), tracks = await rows(q.ids.slice(lo, lo + 320)).catch(() => q.ids.slice(lo, lo + 320).map(i => songs.get(i) || { id: i, title: '' }))
  return { start: lo, tracks: tracks.map(t => q.radio?.why?.[t.id] ? { ...t, why: q.radio.why[t.id] } : t) }
}
const small = () => ({ index: q.index, id: current(), pos: q.pos, dur: q.dur, volume: q.volume, repeat: q.repeat, rev: q.rev, phone: q.phone, radio: q.radio, counted: q.counted })
/** 小的狀態同步寫進 localStorage，切到背景時才來得及；佇列另外存。 */
function save(list) {
  try { localStorage.setItem('phoneState', JSON.stringify(small())) } catch { /* 無痕視窗 */ }
  if (list) store.write('queue', q.ids).catch(() => {})
}
export async function restore() {
  const ids = await store.read('queue').catch(() => null); let s = null
  try { s = JSON.parse(localStorage.getItem('phoneState')) } catch { /* 無痕視窗 */ }
  if (q.ids.length || !Array.isArray(ids) || !s) return
  Object.assign(q, { pos: s.pos || 0, dur: s.dur || 0, volume: s.volume ?? 100, repeat: s.repeat || 'off', rev: s.rev ?? null, phone: s.phone ?? null, radio: s.radio || null, counted: !!s.counted, ids })
  q.index = ids[s.index] === s.id ? s.index : ids.indexOf(s.id)
  if (q.index < 0 && ids.length) { q.index = 0; q.pos = 0 }
  audio.volume = q.volume / 100
}

// ---------- 和電腦對齊 ----------
let pushTimer = 0, due = Infinity, pushing = Promise.resolve(), dirty = false, pushed = 0
export function push(list, soon = 600) {
  dirty ||= !!list; save(list)
  // 已經排好的不往後延，電腦看到的才不會是上一首
  const at = performance.now() + soon; if (at >= due) return
  due = at; clearTimeout(pushTimer); pushTimer = setTimeout(sync, soon)
}
/** 把現在的狀態交給電腦。電腦那邊先改過的話，改用電腦的。 */
export function sync() {
  clearTimeout(pushTimer); due = Infinity
  return pushing = pushing.then(async () => {
    const m = me(); if (!m.id || !(m.play || m.download)) return false
    if (q.phone !== m.id || q.rev == null) {
      // 重新配對過：電腦上的是空的，以手機的為準；第一次用就拿電腦的
      const z = await json('/api/zone'), mine = q.ids.length > 0
      q.phone = m.id; q.rev = z.rev
      if (!mine) { take(z); return true }
      dirty = true
    }
    const list = dirty, ids = q.ids; dirty = false
    try {
      await json('/api/zone', { rev: q.rev, index: q.index, pos: q.pos, dur: q.dur, playing: q.playing, volume: q.volume, repeat: q.repeat, format: q.format, counted: q.counted, ...(list && { ids: ids.filter(i => i > 0).length === ids.length ? ids : ids.map(i => Math.max(i, 0)) }) })
      pushed = Date.now(); save(); if (unsent) send(); return true
    } catch (e) {
      dirty ||= list
      if (e.status === 409 && e.data.zone) { dirty = false; adopt(e.data.zone); return true }
      if (away(e)) cutOff()
      return false
    }
  }).catch(() => false)
}
let onAdopt = () => {}
/** 電腦改了這支手機的佇列，例如移過來或移走。 */
export function adopt(z) {
  if (z.rev === q.rev && q.phone === me().id) return
  q.rev = z.rev; q.phone = me().id; dirty = false; clearTimeout(pushTimer); due = Infinity
  take(z); onAdopt(z.ids.length > 0)
}
function take(z) {
  past = []
  Object.assign(q, { ids: z.ids, index: z.index, pos: z.pos, dur: z.dur, volume: z.volume, repeat: z.repeat, counted: !!z.counted, radio: null, format: null })
  audio.volume = q.volume / 100
  save(true)
  if (z.ids.length && z.playing) start(z.index, z.pos); else { halt(); rows(z.ids.slice(Math.max(0, z.index), z.index + 1)).catch(() => {}).then(() => show(true)) }
}

// ---------- 播放 ----------
let turn = 0, loading = false, fails = 0, skips = 0, retry = 0, url = null, ready = null, moved = 0, last = 0, heard = 0, key = null, open = false, once = false, tries = 0, fresh = 0, cut = -9
let stalls = 0, dumb = 0, lost = 0, againAt = 0, off = false, asking = null, seenAt = 0, muted = 0
/** 無聲的十秒：iPhone 要在點擊的當下播過一次，之後換歌才不必再點；還沒有聲音可放時也用它墊著。 */
const hush = URL.createObjectURL(new Blob([(() => { const b = new DataView(new ArrayBuffer(160044)), s = (o, t) => [...t].forEach((c, i) => b.setUint8(o + i, c.charCodeAt(0))); s(0, 'RIFF'); b.setUint32(4, 160036, true); s(8, 'WAVEfmt '); b.setUint32(16, 16, true); b.setUint16(20, 1, true); b.setUint16(22, 1, true); b.setUint32(24, 8000, true); b.setUint32(28, 16000, true); b.setUint16(32, 2, true); b.setUint16(34, 16, true); s(36, 'data'); b.setUint32(40, 160000, true); return b })()], { type: 'audio/wav' }))
export function unlock() {
  off = false; if (once || q.playing) return
  loading = true; put(hush); open = false
  audio.play().then(() => { once = true }, () => {})
}
function put(src, own, loop) {
  if (url) URL.revokeObjectURL(url)
  url = own ? src : null; audio.src = src; audio.loop = !!loop
}
/** 等網路的時候放無聲的：iPhone 鎖住後，安靜約 10 秒網頁就整個停掉，之後沒有人能接回來。 */
function mute() {
  const was = !open && audio.loop && !audio.paused; if (!was) note('mute'); open = false; loading = true
  if (was) return
  muted = performance.now()
  put(hush, false, true); audio.play().catch(() => {})
}
/** 來電、Siri 或拔掉耳機：由系統暫停。之後系統自己接著播的話，`playing` 會改回來。 */
function halted() {
  if (open && !loading) q.pos = audio.currentTime
  off = true; q.playing = false; clearTimeout(retry); retry = 0; show(); push(false, 50)
}
function halt() { turn++; off = false; asking?.abort(); clearTimeout(retry); retry = 0; q.playing = false; loading = true; audio.pause(); drop(); if (open) { put(hush); open = false } }
function drop() { ready?.stop.abort(); ready?.pull.abort(); if (ready?.url) URL.revokeObjectURL(ready.url); ready = null }

/** 準備一首歌的來源：下載過的直接用，沒有才向電腦要網址。 */
async function source(id, signal, heard = () => {}) {
  const s = store.local(id)
  if (s) try { return { src: URL.createObjectURL(await store.blob(s)), own: true, key: s.key, dur: s.track.dur, format: { ...s.format, saved: true } } } catch { /* 內容被系統清掉了，改用串流 */ }
  if (id < 0) throw Object.assign(Error(T`下載的內容不完整`), { status: 404 })
  if (!me().play) throw Object.assign(Error(T`電腦沒有開放這個權限`), { status: 403 })
  const t = songs.get(id), d = await json('/api/stream', { id, quality: quality(t), ...able() }, signal)
  // 不知道多長的，要等電腦整首轉完；還在轉和播不了是兩回事
  let size = d.size
  while (size == null) {
    const r = await ask('size', signal => fetch(d.url, { headers: { Range: 'bytes=0-0' }, signal }), signal); heard()
    if (r.status === 503) continue
    if (!r.ok) throw Object.assign(Error(T`操作失敗`), { status: r.status })
    size = +/\/(\d+)$/.exec(r.headers.get('Content-Range') || '')?.[1] || 0; r.body?.cancel()
  }
  return { src: d.url, key: d.key, dur: d.dur, format: d.format, size }
}
/** 從佇列的第 `i` 首、`pos` 秒開始。 */
export async function start(i, pos = 0, again) {
  const id = q.ids[i], now = ++turn; if (id == null) return
  clearTimeout(retry); retry = 0; off = false; asking?.abort(); const mine = asking = new AbortController()
  if (!again) { fails = stalls = dumb = tries = lost = 0; heard = 0; cut = -9; q.counted = pos > 0 && i === q.index && !!q.counted; q.dur = 0; q.format = null }
  q.index = i; q.pos = pos; q.playing = true; loading = true; moved = performance.now(); last = pos
  let s = null
  if (ready?.id === id && ready.src && !again) { s = ready; if (s.url) { s.src = s.url; s.own = true; s.url = null } else { s.stop.abort(); s.pull.abort() } ready = null } else if (!again || ready?.id === id) drop()
  if (s) { run(s, pos); show(true) } else {
    mute(); show(true)
    try {
      s = await source(id, mine.signal, () => { tries = lost = 0 })
      if (now !== turn) { if (s.own) URL.revokeObjectURL(s.src); return }
      run(s, pos)
    } catch (e) { if (now === turn) failed(e) }
  }
  push(false, 50)
  if (!songs.has(id)) rows([id]).then(() => { if (now === turn) show() }, () => {})
}
function run(s, pos) {
  if (later === WAIT()) later = ''
  put(s.src, s.own); open = true; key = s.key; q.dur = s.dur || q.dur; q.format = s.format
  audio.volume = q.volume / 100
  // 還沒讀到長度時設定的位置，載入後會自己跳過去
  if (pos > 0) audio.currentTime = pos
  moved = performance.now(); last = pos; fresh = 0
  if (q.playing) go()
  show()
}
function go() {
  const now = turn
  audio.play().then(() => { once = true; if (now === turn && open) loading = false }, e => {
    if (now !== turn || !q.playing) return
    note('refused', e.name)
    // 沒有點過畫面時瀏覽器不讓播，停在這裡等人按
    if (e.name === 'NotAllowedError') { q.playing = false; loading = false; show(); push(false) }
  })
}
/** 接不起來時的處理：連不上就一直試，連得上卻播不了才換下一首。 */
function failed(e) {
  if (!q.playing) return
  mute()
  if (e?.status === 403 || e?.status === 507 || e?.status === 413) { note('stop', e.status); speak(e.message || T`電腦不接受這個網址`); halt(); return show() }
  if (away(e)) {
    lost ||= performance.now()
    if (performance.now() - lost > GIVE_UP * 1000) { note('stop', 'lost'); speak(T`連不到電腦，先停在這裡`); halt(); show(); return push(false) }
  } else { lost = 0; fails += e.status === 404 ? 9 : e.soft ? .34 : 1 }
  if (fails >= 3) {
    note('skip', e.status); speak(track()?.title ? T`無法播放：${track().title}` : T`無法播放這首`)
    const to = after(false)
    if (++skips >= Math.min(5, q.ids.length) || to == null) { skips = 0; halt(); return show() }
    return void start(to)
  }
  const ms = away(e) ? Math.min(15000, 1000 * 2 ** Math.min(4, tries++)) : 700
  clearTimeout(retry); againAt = performance.now() + ms; retry = setTimeout(resume, ms)
  if (away(e) && tries === 2) { speak(WAIT()); show() }
}
/** 換一個新網址，從剛才的位置接回去。 */
export function resume() {
  if (!q.playing || (!loading && performance.now() - moved < 2500)) return
  clearTimeout(retry); retry = 0; note('again', Math.round(q.pos)); start(q.index, q.pos, true)
}
/** 停住了或出錯。`end` 是說播完了、其實還沒到底的位置。 */
async function broken(end) {
  if (!q.playing || !open || retry) return
  const now = turn, soft = end == null && audio.error?.code !== 3 && audio.error?.code !== 4
  retry = -1; slowUntil = Date.now() + 5 * 60e3; mute()
  // 分清楚是連不上，還是這首歌有問題；網路造成的不能太快算在歌的頭上
  let e = null
  try {
    const r = await ask('alive', signal => fetch('/api/phone', { signal }), undefined, 6); if (r.status === 401) return location.reload()
    e = r.ok ? { status: 415, soft } : { status: r.status }; if (r.ok && end != null) cut = end
  } catch { /* 連不上 */ }
  if (now === turn) { retry = 0; if (store.local(current())) e = { status: 415 }; failed(e) }
}
/** 該有聲音卻沒有前進。 */
function stuck() {
  note('stuck', `${loading ? 'load' : 'play'} ${audio.readyState} ${audio.networkState} ${audio.paused ? 'paused' : ''}`); moved = performance.now(); stalls++
  // 系統不讓播（例如通話中），不是歌的問題
  if (audio.paused) return stalls > 1 ? halted() : go()
  if (audio.readyState >= 3 && ++dumb > 2) { note('stop', 'dumb'); speak(T`沒有聲音，請關掉 Rondo 再打開`); halt(); show(); return push(false) }
  broken()
}
/** 時間到了就暫停；早就停了的話，只把定時拿掉。 */
function doze() {
  if (nap?.mode !== 'time' || Date.now() < nap.at) return
  nap = null; if (q.playing) acts.toggle(); else show()
}
/** 這首播完就該停：播完這首，或下一首已經不是同一張專輯。 */
function last_one(to) {
  if (nap?.mode === 'track') return true
  return nap?.mode === 'album' && (to == null || to <= q.index || songs.get(q.ids[to])?.album_id !== track()?.album_id)
}
function after(auto) {
  if (auto && q.repeat === 'one') return q.index
  if (q.index + 1 < q.ids.length) return q.index + 1
  return q.repeat === 'all' && q.ids.length ? 0 : null
}
/** 播放紀錄沒送成的，下次回報成功時再送。 */
let unsent = false
const send = () => store.flush().then(ok => { unsent = !ok })
function count(ended) {
  if (q.counted || !key || !(ended || (q.dur > 5 && q.pos >= Math.min(q.dur / 2, 240)))) return
  q.counted = true; push(false); store.played(current(), key).then(send).catch(() => {})
}
/** 目前這首已經抓好、還沒播到的秒數；整首都有了就是 Infinity。 */
function ahead() {
  const b = audio.buffered, t = audio.currentTime
  for (let i = 0; i < b.length; i++) if (b.start(i) <= t + .5 && b.end(i) >= t) return b.end(i) >= q.dur - 1 ? Infinity : b.end(i) - t
  return 0
}
/** 有沒有多的頻寬給別的事：沒在播、播的是存在手機裡的，或已經抓夠了。 */
export const calm = () => !q.playing || (open && !loading && (!!url || ahead() >= 20))
/** 下一首先準備好：網址先拿，小的整首先抓，鎖住螢幕時才接得上。
 *  整首抓會搶頻寬，所以目前這首夠用（`full`）才抓；不夠就只拿網址。 */
async function prepare(full) {
  const to = after(true), id = q.ids[to]
  if (id == null || (to === q.index && open)) return
  if (ready?.id === id) { if (full && ready.src && !ready.url && !ready.got) pull(ready); return }
  drop()
  const mine = ready = { id, stop: new AbortController(), pull: new AbortController() }
  rows([id]).catch(() => {})
  try {
    Object.assign(mine, await source(id, mine.stop.signal))
    if (mine.own) { mine.url = mine.src; mine.own = false; if (ready !== mine) URL.revokeObjectURL(mine.url); return }
    if (full && ready === mine) await pull(mine)
  } catch { if (ready === mine && !mine.src) { ready = null; quiet = performance.now() + 5000 } }
}
/** 目前這首快不夠了：下一首先停，頻寬全給它。 */
function yieldTo() {
  if (!ready?.got || ready.url) return
  ready.pull.abort(); ready.pull = new AbortController(); ready.got = false; hold = performance.now() + 30000
}
async function pull(mine) {
  if (!mine.size || mine.size > BLOB || performance.now() < hold) return
  mine.got = true
  const stop = mine.pull.signal
  try {
    const from = performance.now(), b = await ask('next', async (signal, more) => {
      const r = await fetch(mine.src, { signal }); if (!r.ok) throw Object.assign(Error(), { status: r.status })
      const all = []; let some = [], n = 0; const body = r.body.getReader()
      for (;;) {
        const x = await body.read(); if (x.done) return new Blob([...all, ...some], { type: r.headers.get('Content-Type') || '' })
        // 每 4 MB 交給瀏覽器收著，不全部堆在網頁裡
        more(); some.push(x.value); if ((n += x.value.length) > 4e6) { all.push(new Blob(some)); some = []; n = 0 }
      }
    }, stop), t = (performance.now() - from) / 1000
    if (ready !== mine) return
    if (b.size !== mine.size) throw Error()
    if (!mine.format.converted && b.size > 1e6) speed = speed ? speed * .5 + b.size / t * .5 : b.size / t
    mine.url = URL.createObjectURL(b)
  } catch (e) {
    // 斷過一次就再抓；網址已經失效（電腦重開過）的整個重來
    if (stop.aborted || ready !== mine) return
    mine.got = false; hold = performance.now() + 8000; if (e.status) drop()
  }
}
let quiet = 0, hold = 0
audio.addEventListener('waiting', () => { if (!open) return; note('waiting', audio.readyState); if (!loading) yieldTo() })
// 還在收就不算停住
audio.addEventListener('progress', () => { if (open && !stalls) moved = performance.now() })

// 通知會晚到：換歌時已經換掉上一首，這時的不是新的那首
audio.addEventListener('playing', () => {
  if (open) note('playing'); keys(); if (audio.paused) return
  if (!open) { if (off) { q.playing = true; start(q.index, q.pos, true) } return }
  off = false; loading = false; moved = performance.now(); if (!q.playing) { q.playing = true; show() }
})
audio.addEventListener('pause', () => {
  note('pause', audio.ended ? 'ended' : q.playing ? open ? 'system' : 'system mute' : 'user')
  // 自己停的都先改掉 `playing`；換歌時的通知晚到，聲音已經在播了
  if (audio.ended || !audio.paused || !q.playing) return
  halted()
})
/** 照聲音的實際位置更新。 */
function follow() {
  const t = audio.currentTime, now = performance.now()
  if (t !== last) {
    // 鎖住時通知會變得很稀，照隔了多久來認是不是連著播的
    if (t > last && t - last < 2 + (now - seenAt) / 1000) { heard += t - last; fresh += t - last }
    last = t; moved = now; if (fresh > 5) fails = skips = tries = stalls = dumb = lost = 0
  }
  seenAt = now; q.pos = t; count(false)
}
audio.addEventListener('timeupdate', () => {
  tick(); if (!open || loading) return
  follow()
  if (performance.now() - shown > 1000) { shown = performance.now(); tell({ type: 'pos', pos: q.pos, dur: q.dur }); place() }
})
audio.addEventListener('durationchange', () => { if (open && !q.dur && Number.isFinite(audio.duration)) { q.dur = audio.duration; show() } })
audio.addEventListener('error', () => { note('error', `${audio.error?.code ?? ''} ${audio.networkState}`); if (open) broken() })
audio.addEventListener('ended', () => { note('ended'); if (performance.now() - closed > 3000) finish() })
function finish() {
  if (!open) return
  // 網路斷掉時有的瀏覽器也會說播完了
  const t = audio.currentTime, end = Number.isFinite(audio.duration) ? Math.min(audio.duration, q.dur) : q.dur
  // 音樂庫記的長度可能不準；接回去後又在同一個地方結束，就是真的播完
  if (q.dur > 5 && t < end - Math.max(3, end * .03) && Math.abs(t - cut) > 1 && !store.local(current())) return broken(t)
  q.pos = q.dur; count(true)
  const to = after(true)
  if (last_one(after(false))) {
    nap = null; q.playing = false; open = false; q.pos = 0; q.counted = false
    if (to != null && to !== q.index) { q.index = to; q.dur = 0; q.format = null; rows([q.ids[to]]).catch(() => {}).then(() => show()) }
    show(); return push(false, 50)
  }
  if (to === q.index) { heard = fresh = q.pos = last = 0; cut = -9; q.counted = false; audio.currentTime = 0; go(); return show() }
  if (to != null) return void start(to)
  q.playing = false; q.pos = 0; q.counted = false; open = false; show(); push(false, 50)
}
/** 每秒看一次。鎖住時計時器可能變慢，所以聲音前進的通知也會叫它。 */
let beat = performance.now(), doubt = false, closed = -9e3
function tick() {
  const now = performance.now(), gap = now - beat; if (gap < 900) return
  beat = now; doze(); if (!q.playing) return
  if (gap > 5000) note('frozen', Math.round(gap / 1000))
  if (open && !loading) { follow(); if (audio.ended) { closed = now; return finish() } }
  // 網頁剛醒來，聲音和網路的消息可能還沒到，下一次再判斷
  doubt = gap > 5000 && !doubt
  // 網路慢的多等一下；已經有內容卻不動的，等再久也一樣
  if (!doubt && open && !retry && now - moved > (audio.readyState >= 3 ? STUCK : Math.min(30, STUCK * (1 + stalls))) * 1000) stuck()
  if (retry > 0 && now > againAt + 500) resume()
  if (!open) { if (waiting() !== told) show(); else place() }
  if (open && !loading && now > quiet) {
    // 瀏覽器通常只先抓一段，抓夠了就停；存量有 20 秒而且播了一陣子，就當作網路夠快
    const a = ahead(), full = a === Infinity || (a >= 20 && heard > 20)
    if (a < 8) yieldTo()
    if (full || q.dur - q.pos < 60) prepare(full)
  }
  if (Date.now() - pushed > 9000 && Date.now() - tried > 9000) { tried = Date.now(); save(); sync() }
  tune()
}
setInterval(tick, 1000)
let tried = 0

// ---------- 電台 ----------
let tuning = false
async function tune() {
  const r = q.radio; if (!r || tuning || q.ids.length - q.index > 6) return
  tuning = true
  try { const d = await json('/api/radio', { ...r.seed, queue: q.ids, gone: r.gone }); if (q.radio === r && d.ids.length) { q.ids = [...q.ids, ...d.ids]; Object.assign(r.why, d.why); show(true); push(true) } } catch { /* 下次再補 */ }
  setTimeout(() => { tuning = false }, 5000)
}

// ---------- 操作 ----------
const shuffled = l => { l = [...l]; for (let i = l.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); [l[i], l[j]] = [l[j], l[i]] } return l }
async function idsOf(b) {
  if (b.ids) return b.ids
  const p = new URLSearchParams(); for (const k of ['kind', 'role', 'person', 'with', 'album', 'list', 'tag', 'work', 'q', 'sort', 'desc']) if (b[k] != null) p.set(k, b[k] === true ? '1' : b[k])
  try { return await json('/api/ids?' + p) } catch (e) {
    // 離線時有下載的還是能播
    const l = own(b); if (l?.length) return l
    throw e
  }
}
function list(ids) { q.ids = ids; drop(); push(true) }
/** 按下去之前佇列可能已經變動：從原來的位置找最近的同一首。 */
const near = (i, id) => id == null ? i : q.ids.reduce((a, x, k) => x === id && (a < 0 || Math.abs(k - i) < Math.abs(a - i)) ? k : a, -1)
export const acts = {
  async play(b) {
    unlock()
    let ids = await idsOf(b)
    // 智慧清單打開之後可能變了，點到的那首仍然要播
    if (b.list != null && b.start != null && !ids.includes(b.start)) ids = [b.start, ...ids]
    if (!ids.length) return
    if (b.shuffle) ids = shuffled(ids)
    // 清單裡同一首可以有好幾次，`nth` 是第幾次出現
    let at = ids.indexOf(b.start)
    for (let n = b.nth || 0; n > 0 && at >= 0; n--) { const to = ids.indexOf(b.start, at + 1); if (to < 0) break; at = to }
    q.radio = null; list(ids); await start(b.shuffle ? 0 : Math.max(0, at))
  },
  async add(b) {
    if (!q.ids.length) return acts.play({ ...b, next: null })
    const ids = await idsOf(b), at = b.next ? q.index + 1 : q.ids.length
    // 電台也排了、自己又加的，電腦上按少播時不能拿掉
    if (q.radio) q.radio = { ...q.radio, why: Object.fromEntries(Object.entries(q.radio.why).filter(([i]) => !ids.includes(+i))) }
    list([...q.ids.slice(0, at), ...ids, ...q.ids.slice(at)]); show(true)
  },
  toggle() {
    if (!q.ids.length) return say(T`佇列是空的`)
    if (q.playing) { q.playing = off = false; clearTimeout(retry); retry = 0; if (open) q.pos = loading ? q.pos : audio.currentTime; else { turn++; asking?.abort() } audio.pause(); show(); push(false, 50) }
    else if (open && !loading && !audio.error) { off = false; q.playing = true; moved = performance.now(); go(); show(); push(false) }
    else { unlock(); start(Math.max(0, q.index), q.pos) }
  },
  next() { const to = after(false); if (to != null) { unlock(); start(to) } },
  prev() { if (q.pos > 4 || q.index <= 0) return acts.seek({ to: 0 }); unlock(); start(q.index - 1) },
  seek({ to }) {
    if (!q.ids.length) return
    q.pos = Math.max(0, Math.min(to, q.dur ? q.dur - .5 : to)); last = q.pos; moved = performance.now()
    if (open && !loading) audio.currentTime = q.pos; else if (q.playing) start(q.index, q.pos, true)
    show(); push(false)
  },
  goto({ index, id }) { const i = near(index, id); if (q.ids[i] != null) { unlock(); start(i) } },
  remove({ index, id }) {
    const i = near(index, id)
    if (q.ids[i] == null) return
    const here = i === q.index, was = q.playing
    if (q.radio) q.radio.gone.push(q.ids[i])
    list(q.ids.filter((_, k) => k !== i))
    if (i < q.index) q.index--
    if (here) { if (!q.ids[q.index]) q.index = q.ids.length - 1; q.pos = 0; if (was && i < q.ids.length) return start(q.index); halt(); q.dur = 0 }
    rows(q.ids.slice(q.index, q.index + 1)).catch(() => {}).then(() => show(true))
  },
  /** 移到第 `to` 首之前；帶了目標那首的編號（空的是最後面）就認歌，電台剛接上幾首也不會放錯。 */
  move({ index, id, to, before }) {
    const i = near(index, id), at = before === null ? q.ids.length : near(to, before)
    if (q.ids[i] == null || at < 0) throw Error(T`佇列已經變動，請再試一次`)
    const k = at > i ? at - 1 : at; if (k === i) return
    const ids = q.ids.filter((_, n) => n !== i); ids.splice(k, 0, q.ids[i])
    const x = q.index; q.index = x === i ? k : x > i && x <= k ? x - 1 : x < i && x >= k ? x + 1 : x
    list(ids); show(true)
  },
  clear() { halt(); q.radio = null; q.index = -1; q.pos = q.dur = 0; q.format = null; list([]); show(true) },
  shuffle() { list([...q.ids.slice(0, q.index + 1), ...shuffled(q.ids.slice(q.index + 1))]); show(true) },
  sleep({ mode, minutes }) { nap = mode === 'off' ? null : { mode, at: mode === 'time' ? Date.now() + minutes * 60e3 : 0 }; show() },
  repeat({ mode }) { q.repeat = mode; drop(); show(); push(false) },
  volume({ to }) { q.volume = to; audio.volume = to / 100; show(); push(false) },
  async radio(b) {
    unlock()
    const d = await json('/api/radio', { track: b.track, album: b.album, person: b.person, list: b.list, tag: b.tag, work: b.work, queue: [], gone: [] })
    const keep = q.playing && d.ids[0] === current()
    q.radio = { seed: d.seed, title: d.title, why: d.why, gone: [] }
    if (keep) { q.index = 0; list(d.ids); show(true) } else { list(d.ids); await start(0) }
  },
  radio_off() { q.radio = null; show(true); push(false) },
  /** 電腦上按了少播：電台排好、還沒播到的拿掉。 */
  less({ ids }) {
    if (!q.radio) return
    q.radio = { ...q.radio } // 正在選的那一批還不知道，不要
    const kept = q.ids.filter((id, i) => i <= q.index || !(id in q.radio.why) || !ids.includes(id))
    if (kept.length < q.ids.length) { list(kept); show(true) }
  },
  /** 回到上一次改動之前。正在播的歌還在裡面時不中斷。 */
  undo() {
    const p = past.pop(); if (!p) return
    const back = p.ids.reduce((a, id, i) => id === current() && (a < 0 || Math.abs(i - p.index) < Math.abs(a - p.index)) ? i : a, -1)
    q.radio = p.radio
    if (q.playing && back >= 0 && (p.edit || back === p.index)) { q.index = back; list(p.ids); return show(true) }
    halt(); if (p.playing) unlock()
    Object.assign(q, { index: p.index, pos: p.pos, dur: p.dur, counted: p.counted, format: null }); list(p.ids)
    if (p.playing) return start(p.index, p.pos)
    show(true)
  },
}
// 改動佇列之前先記下來；`true` 是只動了幾首，不是整份換掉
for (const [name, edit] of Object.entries({ play: false, radio: false, clear: false, add: true, move: true, remove: true, shuffle: true, less: true })) {
  const f = acts[name]
  acts[name] = b => {
    const p = { edit, ids: q.ids, index: q.index, pos: q.pos, dur: q.dur, playing: q.playing, counted: q.counted, radio: q.radio && { ...q.radio, gone: [...q.radio.gone] } }
    const done = () => { if (p.ids.length && (p.index !== q.index || p.ids.length !== q.ids.length || p.ids.some((x, i) => x !== q.ids[i]))) { past = [...past.slice(-19), p]; show() } }
    // 不能先等別的事：iPhone 只准在點擊的當下開始播
    const r = f(b); return r?.then ? r.then(done) : done()
  }
}

// ---------- 鎖定畫面與耳機 ----------
const ms = navigator.mediaSession
let labelled = null, told = ''
function session() {
  if (!ms) return
  const t = track(), wait = waiting()
  if (t !== labelled || wait !== told) {
    labelled = t; told = wait
    // 鎖定畫面上只有這裡能說為什麼沒有聲音
    ms.metadata = t ? new MediaMetadata({ title: t.title, artist: wait || t.artist, album: t.album, artwork: t.cover ? [{ src: `/cover/${t.cover}_l.jpg`, sizes: '640x640', type: 'image/jpeg' }] : [{ src: '/icon.png', sizes: '512x512', type: 'image/png' }] }) : null
  }
  ms.playbackState = q.playing ? 'playing' : q.ids.length ? 'paused' : 'none'; place()
}
function place() { if (q.dur > 0) try { ms?.setPositionState?.({ duration: q.dur, playbackRate: 1, position: Math.min(q.pos, q.dur) }) } catch { /* 舊的瀏覽器沒有 */ } }

/** 鎖定畫面的按鍵。iPhone 還沒有聲音時登記的會被丟掉，所以每次開始播都再登記一次；
 *  只要有快轉和倒轉 10 秒，它就不顯示上一首和下一首，所以明白地拿掉。 */
const KEYS = {
  play: () => { if (!q.playing) acts.toggle(); else if (open && !loading) { if (audio.paused) go() } else resume() },
  pause: () => { if (q.playing) acts.toggle(); else audio.pause() },
  nexttrack: () => acts.next(), previoustrack: () => acts.prev(), seekto: e => { if (e.seekTime != null) acts.seek({ to: e.seekTime }) }, seekbackward: null, seekforward: null,
}
const HEARD = Object.fromEntries(Object.entries(KEYS).map(([k, f]) => [k, f && (e => { note('key', k); f(e) })]))
function keys() { for (const k in HEARD) try { ms?.setActionHandler(k, HEARD[k]) } catch { /* 不支援這個按鍵 */ } }

/** 從背景回來：畫面照聲音的實際位置更新，斷掉的馬上接。 */
export function back() {
  if (open && !loading) { q.pos = audio.currentTime; if (q.playing && audio.paused && !audio.ended) halted() }
  if (later) { say(later); later = '' }
  resume(); show(true); sync()
}
export function setup(o) {
  ({ tell, say, me, net, onAdopt, own, cutOff } = o)
  keys()
  addEventListener('online', resume)
  addEventListener('pagehide', () => { if (open && !loading) q.pos = audio.currentTime; save() })
}
