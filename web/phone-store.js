// 手機上存的東西：佇列、還沒送出的播放紀錄、下載的歌。不碰畫面。
const PART = 4 << 20
let opening = null
function open() {
  return opening ??= new Promise((ok, no) => {
    const r = indexedDB.open('rondo-phone', 1)
    r.onupgradeneeded = () => {
      const db = r.result
      db.createObjectStore('kv'); db.createObjectStore('plays', { keyPath: 'uid' })
      db.createObjectStore('songs', { keyPath: 'key' }); db.createObjectStore('parts')
    }
    r.onsuccess = () => { r.result.onclose = r.result.onversionchange = () => { r.result.close(); opening = null }; ok(r.result) }
    r.onerror = () => { opening = null; no(r.error) }
  })
}
const wait = r => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error) })
/** 一次交易；真的寫進去了才算完成。 */
async function run(names, mode, f) {
  let db = await open(), t
  // 系統收回資源時連線會斷，重開一次
  try { t = db.transaction(names, mode) } catch { opening = null; db = await open(); t = db.transaction(names, mode) }
  const done = new Promise((ok, no) => { t.oncomplete = ok; t.onabort = t.onerror = () => no(t.error || Error(T`無法儲存`)) })
  done.catch(() => {})
  const out = await f(...[names].flat().map(n => t.objectStore(n)))
  await done
  return out
}
export const read = k => run('kv', 'readonly', s => wait(s.get(k)))
export const write = (k, v) => run('kv', 'readwrite', s => wait(s.put(v, k)))

// ---------- 歌詞 ----------
// 另外放一個資料庫：原來的那個完全不動，這裡開不起來也只是沒有歌詞，退回舊版也照樣能用。
let second = null
const lyrics = (mode, f) => (second ??= new Promise((ok, no) => {
  const r = indexedDB.open('rondo-words', 1)
  r.onupgradeneeded = () => r.result.createObjectStore('words')
  r.onsuccess = () => { r.result.onclose = r.result.onversionchange = () => { r.result.close(); second = null }; ok(r.result) }
  r.onerror = () => { second = null; no(r.error) }
})).then(async db => {
  let t; try { t = db.transaction('words', mode) } catch (e) { second = null; throw e }
  const done = new Promise((ok, no) => { t.oncomplete = ok; t.onabort = t.onerror = () => no(t.error || Error(T`無法儲存`)) }); done.catch(() => {})
  const out = await f(t.objectStore('words')); await done; return out
})
/** 存著的歌詞，形狀和電腦的一樣；沒有就是 undefined。 */
export const words = key => lyrics('readonly', s => wait(s.get(key))).catch(() => undefined)
/** 刪不掉也沒關係，下次連上電腦時會再清。 */
const unsing = keys => { if (keys.length) lyrics('readwrite', s => { for (const k of keys) s.delete(k) }).catch(() => {}) }

// ---------- 播放紀錄 ----------
export const uid = () => [...crypto.getRandomValues(new Uint8Array(16))].map(b => b.toString(16).padStart(2, '0')).join('')
export const played = (id, key) => run('plays', 'readwrite', s => wait(s.put({ uid: uid(), id, key, at: Date.now() })))
let sending = null, more = false
/** 電腦收下了才刪；同一筆重送，電腦也只算一次。回傳有沒有全部送完。 */
export const flush = () => {
  // 正在送的那一輪可能已經讀過清單，送完再看一次
  if (sending) { more = true; return sending }
  return sending = (async () => {
    for (;;) {
      more = false
      const list = await run('plays', 'readonly', s => wait(s.getAll(null, 500)))
      if (!list.length) { if (more) continue; return true }
      const r = await fetch('/api/plays', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ plays: list.map(p => ({ uid: p.uid, id: p.id, key: p.key, ago: Math.max(0, Date.now() - p.at) / 1000 })) }), signal: AbortSignal.timeout(20000) })
      if (!r.ok) return false
      await run('plays', 'readwrite', s => { for (const p of list) s.delete(p.uid) })
    }
  })().catch(() => false).finally(() => { sending = null })
}

// ---------- 下載 ----------
/** 代號 → 一首歌：{ key, id, track, state: 'want' | 'done' | 'skip', quality, at, order, type, format, size, got, tag, auto, no }。
 *  離線時用的另外有 { album, read, wave, stamp, text, tight }：專輯、讀音、波形、電腦給的記號（有變才重拿）、歌詞的大小、放不下的歌詞要多大；0.7.0 以前下載的沒有，連上時補。
 *  `auto` 是自動下載的；'skip' 只留紀錄、沒有內容：放不下，或（`no`）自己刪掉的，不會又下載回來。 */
export const songs = new Map()
const byId = new Map()
let changed = () => {}, busy = null, stop = null, raw = false, waiting = null, max = 0
/** 自動下載的這首現在能不能抓，例如只在 Wi-Fi；由 phone.js 決定。 */
let allow = async () => true, idle = () => {}
export const rules = (a, b) => { allow = a; idle = b }
export const onChange = f => { changed = f }
export const song = id => byId.get(id)
export const local = id => { const s = byId.get(id); return s?.state === 'done' ? s : null }
export const used = () => { let n = 0; for (const s of songs.values()) n += weight(s); return n }
/** 一首歌占的空間，歌詞也算。 */
export const weight = s => (s.got || 0) + (s.text || 0)
export const left = () => [...songs.values()].filter(s => s.state === 'want').sort((a, b) => !!a.auto - !!b.auto || a.order - b.order)
export const now = () => busy
const index = () => { byId.clear(); for (const s of songs.values()) byId.set(s.id, s) }
export async function load() {
  for (const s of await run('songs', 'readonly', s => wait(s.getAll()))) songs.set(s.key, s)
  index()
}
const parts = key => IDBKeyRange.bound([key, 0], [key, Infinity])

/** 整首的內容；少了任何一段就當作沒有下載。 */
export async function blob(s) {
  const list = await run('parts', 'readonly', p => wait(p.getAll(parts(s.key)))), b = new Blob(list, { type: s.type })
  if (b.size !== s.size) throw Error(T`下載的內容不完整`)
  return b
}
export async function remove(keys) {
  // 先從清單拿掉再中斷，不然下載會馬上又從這首開始
  for (const k of keys) songs.delete(k)
  index(); unsing(keys)
  if (busy && keys.includes(busy.key)) stop?.abort()
  await run(['songs', 'parts'], 'readwrite', (a, b) => { for (const k of keys) { a.delete(k); b.delete(parts(k)) } })
  changed(); tidy()
}
/** 下載的歌用不到的封面也刪掉。 */
async function tidy() {
  try {
    const keep = new Set([...songs.values()].map(s => s.track.cover)), c = await caches.open('rondo-cover')
    for (const r of await c.keys()) if (!keep.has(new URL(r.url).pathname.slice(7, 27))) await c.delete(r)
  } catch { /* 沒有 HTTPS 時沒有這個功能 */ }
}

class Refused extends Error { constructor(status, text) { super(text); this.status = status } }
async function ask(url, body, signal) {
  const r = await fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal }), d = await r.json().catch(() => ({}))
  if (!r.ok) throw new Refused(r.status, T.said(d.error) || T`操作失敗`)
  return d
}
/** 編號換成固定代號；重建音樂庫後編號可能變成別首歌。 */
async function keysOf(ids) {
  const out = {}
  for (let i = 0; i < ids.length; i += 400) Object.assign(out, await ask('/api/keys', { ids: ids.slice(i, i + 400) }))
  return out
}
/** 編號已經是別首歌的，換成負的編號：還是可以離線聽，但不會和電腦上的混在一起。回傳接回去的：舊編號 → 新編號。 */
export async function check() {
  const moved = new Map(), all = [...songs.values()], list = all.filter(s => s.id > 0); if (!all.length) return moved
  const keys = await keysOf(list.map(s => s.id)), lost = all.filter(s => s.id < 0 || keys[s.id] !== s.key), found = {}
  // 同一首歌換了編號的，接回新的編號
  for (let i = 0; i < lost.length; i += 400) Object.assign(found, await ask('/api/keys', { keys: lost.slice(i, i + 400).map(s => s.key) }))
  let low = Math.min(0, ...all.map(s => s.id))
  const fix = lost.filter(s => songs.get(s.key) === s && (found[s.key] || s.id > 0))
  if (!fix.length) return moved
  for (const s of fix) { const to = found[s.key] || --low; if (found[s.key]) moved.set(s.id, to); s.id = to; s.track = { ...s.track, id: to } }
  await run('songs', 'readwrite', a => { for (const s of fix) if (songs.get(s.key) === s) a.put(s) })
  index(); changed()
  return moved
}
export async function add(ids, quality) {
  await check()
  // 自動下載過的改成自己要的，之後不會自動清掉
  const own = ids.map(song).filter(s => s?.auto)
  for (const s of own) { delete s.auto; delete s.no; if (s.state === 'skip') Object.assign(s, { state: 'want', quality }) }
  if (own.length) { await run('songs', 'readwrite', a => { for (const s of own) a.put({ ...s }) }); changed() }
  ids = [...new Set(ids)].filter(i => i > 0 && !byId.has(i)); if (!ids.length) return
  const keys = await keysOf(ids), fresh = []
  let order = Date.now()
  for (let i = 0; i < ids.length; i += 400) {
    const r = await fetch('/api/rows?ids=' + ids.slice(i, i + 400).join(',')); if (!r.ok) throw Error(T`讀取失敗`)
    for (const track of await r.json()) if (keys[track.id] && !songs.has(keys[track.id])) fresh.push({ key: keys[track.id], id: track.id, track, state: 'want', quality, at: Date.now(), order: order++, got: 0 })
  }
  await run('songs', 'readwrite', a => { for (const s of fresh) a.put(s) })
  for (const s of fresh) songs.set(s.key, s)
  index(); changed()
  navigator.storage?.persist?.().catch(() => {})
}
export const cancel = () => remove(left().map(s => s.key))
/** 刪掉內容但記得是自己刪的，自動下載不會再抓。 */
export async function decline(list) {
  for (const s of list) Object.assign(s, { state: 'skip', auto: true, no: true, got: 0, tag: '', text: 0, stamp: '' })
  unsing(list.map(s => s.key))
  if (list.includes(busy)) stop?.abort()
  await run(['songs', 'parts'], 'readwrite', (a, b) => { for (const s of list) { a.put({ ...s }); b.delete(parts(s.key)) } })
  changed()
}

// ---------- 自動下載 ----------
/** 還不知道大小時先估；真正的大小要開始下載才知道。 */
const guess = (t, q) => (t.dur || 240) * (q === 'low' ? 20e3 : q === 'high' || !t.bits ? 40e3 : t.rate * t.bits / 4 * .7)
/** 還沒下載的合計大約多大。 */
export async function weigh(ids, q) {
  let n = 0; ids = ids.filter(i => local(i) == null)
  for (let i = 0; i < ids.length; i += 400) {
    const r = await fetch('/api/rows?ids=' + ids.slice(i, i + 400).join(',')); if (!r.ok) throw Error(T`讀取失敗`)
    for (const t of await r.json()) n += guess(t, q)
  }
  return n
}
const autos = () => [...songs.values()].filter(s => s.auto)
/** 讓自動下載的內容和 `ids` 一致：前面的優先，放到 `room` 為止；不在裡面的清掉。
 *  `first` 先拿，最多四分之一，`ids` 都放得下時才補剩的。
 *  從電腦的音樂庫消失的（例如外接硬碟沒接）不清，`busyIds` 是正在用的。 */
export async function follow(ids, room, quality, busyIds = [], first = []) {
  max = room; await check()
  first = first.filter(i => i > 0); ids = [...first, ...new Set(ids), ...first].filter(i => i > 0)
  const all = new Set(ids), taken = new Set(), want = []; let total = 0
  plan: for (let i = 0; i < ids.length && total < room; i += 400) {
    const part = ids.slice(i, i + 400), miss = part.filter(x => !byId.has(x)), rows = new Map(); let keys = {}
    if (miss.length) {
      const r = await fetch('/api/rows?ids=' + miss.join(',')); if (!r.ok) throw Error(T`讀取失敗`)
      for (const t of await r.json()) rows.set(t.id, t)
      keys = await keysOf(miss)
    }
    for (const [k, id] of part.entries()) {
      if (taken.has(id)) continue
      const s = song(id), track = s?.track || rows.get(id), key = s?.key || keys[id]
      if (!track || !key || (s && !s.auto) || s?.no) continue
      const n = (s?.size || guess(track, quality)) + (s?.text || 0)
      if (i + k < first.length && total + n > room / 4) continue
      if (total + n > room) break plan
      total += n; taken.add(id); want.push(s || { key, id, track, state: 'skip', quality, at: Date.now(), got: 0, auto: true })
    }
  }
  const keep = new Set(want.map(s => s.key)), spare = new Set(busyIds), out = [], back = []
  for (const s of autos()) {
    if (keep.has(s.key) || s.id < 0 || spare.has(s.id)) continue
    if (!all.has(s.id)) out.push(s); else if (s.state !== 'skip') back.push(s)
  }
  for (const s of out) songs.delete(s.key)
  for (const s of back) Object.assign(s, { state: 'skip', got: 0, tag: '', text: 0, stamp: '' })
  unsing([...out, ...back].map(s => s.key))
  if (out.includes(busy) || back.includes(busy)) stop?.abort()
  const at = Date.now(), next = want.filter(s => s.state !== 'done' && (songs.get(s.key) ?? s) === s)
  next.forEach((s, i) => { if (s.state === 'skip') Object.assign(s, { state: 'want', quality, got: 0 }); s.order = at + i; songs.set(s.key, s) })
  index()
  await run(['songs', 'parts'], 'readwrite', (a, b) => {
    for (const s of out) a.delete(s.key)
    for (const s of [...out, ...back]) b.delete(parts(s.key))
    for (const s of [...back, ...next]) a.put({ ...s })
  })
  changed(); if (out.length) tidy()
}
class Full extends Error {}

const put = async (s, n, data) => {
  // 有些情況存不了 Blob，改存位元組
  const save = x => run(['songs', 'parts'], 'readwrite', (a, b) => { if (songs.get(s.key) !== s) return; b.put(x, [s.key, n]); a.put({ ...s, got: s.got + data.byteLength }) })
  if (!raw) try { await save(new Blob([data])); s.got += data.byteLength; return } catch (e) { if (e.name === 'QuotaExceededError') throw e; raw = true }
  await save(data); s.got += data.byteLength
}
async function restart(s, d, tag, size) {
  Object.assign(s, { type: d.type, format: d.format, tag, size, got: 0 })
  await run(['songs', 'parts'], 'readwrite', (a, b) => { if (songs.get(s.key) !== s) return; b.delete(parts(s.key)); a.put({ ...s }) })
}
/** 一段一段抓；中斷了下次從已經存好的地方接。 */
async function fetchSong(s, how, signal) {
  const d = await ask('/api/stream', { id: s.id, key: s.key, quality: s.quality, download: true, ...how }, signal)
  while (!s.size || s.got < s.size) {
    if (s.auto && !await allow(s)) throw new Refused(0, 'wait')
    const r = await fetch(d.url, { headers: { Range: `bytes=${s.got}-${s.got + PART - 1}` }, signal }), range = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(r.headers.get('Content-Range') || '')
    if (r.status === 503) continue // 電腦還在轉，它已經等過幾秒才回覆
    if (r.status === 416 && s.got) { await restart(s, d, '', 0); continue }
    if (r.status !== 206 || !range) throw new Refused(r.status, T`這首歌無法下載`)
    const tag = r.headers.get('ETag'), size = +range[3]
    if (s.tag !== tag || s.size !== size) {
      const room = await navigator.storage?.estimate?.().catch(() => null)
      if (room?.quota && room.quota - room.usage < size + 2 * PART) throw new DOMException(T`空間不足`, 'QuotaExceededError')
      if (s.auto && autos().reduce((n, x) => n + (x === s ? 0 : weight(x)), size) > max) {
        r.body?.cancel(); Object.assign(s, { state: 'skip', size, got: 0, tag: '' })
        await run(['songs', 'parts'], 'readwrite', (a, b) => { if (songs.get(s.key) !== s) return; b.delete(parts(s.key)); a.put({ ...s }) })
        throw new Full()
      }
      const again = s.got > 0
      await restart(s, d, tag, size)
      if (again) { r.body?.cancel(); continue }
    }
    const data = await r.arrayBuffer()
    if (data.byteLength !== range[2] - range[1] + 1 || +range[1] !== s.got) throw TypeError('不完整')
    signal.throwIfAborted()
    await put(s, s.got / PART, data); changed()
  }
  signal.throwIfAborted()
  s.state = 'done'
  await run('songs', 'readwrite', a => { if (songs.get(s.key) === s) a.put({ ...s }) })
  // 歌詞也一起存；沒拿到的下次連上時補
  await text([s], AbortSignal.timeout(15000)).catch(() => {})
  // 封面也要離線看得到
  if (s.track.cover) try { const c = await caches.open('rondo-cover'); await Promise.all(['s', 'l'].map(async z => { const u = `/cover/${s.track.cover}_${z}.jpg`; if (!await c.match(u)) await c.add(u) })) } catch { /* 少了封面不影響播放 */ }
}

// ---------- 離線時用的資料 ----------
const plain = t => JSON.stringify({ ...t, id: 0, plays: 0 })
/** 向電腦拿這幾首的曲名、專輯、讀音與歌詞，沒變的電腦不會送。回傳曲目有變的。`have` 是存著的歌詞，不見的重拿。 */
async function text(list, signal, have) {
  let total = autos().reduce((n, x) => n + weight(x), 0)
  const again = s => (s.text && have && !have.has(s.key)) || (s.tight && total + s.tight <= max)
  const got = await ask('/api/offline', { songs: list.map(s => [s.key, again(s) ? '' : s.stamp || '']) }, signal)
  const room = await navigator.storage?.estimate?.().catch(() => null)
  if (room?.quota && room.quota - room.usage < 2 * PART) throw new DOMException(T`空間不足`, 'QuotaExceededError')
  const ok = s => got[s.key] && songs.get(s.key) === s && s.state === 'done', put = [], bare = []
  for (const s of list.filter(ok)) {
    const v = got[s.key], w = v.words, n = w?.lines || w?.plain ? new TextEncoder().encode(JSON.stringify(w)).length : 0
    const next = { track: { ...v.track, id: s.id }, album: v.album, read: v.read, wave: v.wave, stamp: v.stamp }
    if (w) {
      // 放不進自動下載的上限時不存歌詞，記下要多大，之後有空間再拿；歌一首都不動
      const fits = !s.auto || !max || total + n - (s.text || 0) <= max
      if (n && fits) put.push([s.key, w]); else bare.push(s.key)
      if (s.auto) total += (fits ? n : 0) - (s.text || 0)
      next.text = fits ? n : 0; next.tight = fits ? 0 : n
    }
    got[s.key] = next
  }
  // 先存歌詞再記下記號：中途停掉，下次會再拿一次
  if (put.length || bare.length) await lyrics('readwrite', a => { for (const [k, w] of put) a.put(w, k); for (const k of bare) a.delete(k) })
  const fresh = list.filter(ok), was = fresh.map(s => ({ track: s.track, album: s.album, read: s.read, wave: s.wave, stamp: s.stamp, text: s.text, tight: s.tight }))
  for (const s of fresh) Object.assign(s, got[s.key], { track: { ...got[s.key].track, id: s.id } })
  try { if (fresh.length) await run('songs', 'readwrite', a => { for (const s of fresh) a.put({ ...s }) }) } catch (e) { fresh.forEach((s, i) => Object.assign(s, was[i])); throw e }
  return fresh.filter((s, i) => plain(s.track) !== plain(was[i].track))
}
let tending = null
/** 把下載的歌和電腦對齊：缺的補上，改過的更新，不動音檔。`calm` 說現在能不能用網路；`room` 是自動下載的上限。回傳有變的曲目，沒做完是 null。 */
export const tend = (calm, room) => tending ??= (async () => {
  const have = new Set(await lyrics('readonly', s => wait(s.getAllKeys()))), list = [...songs.values()].filter(s => s.state === 'done' && s.id > 0), out = []
  if (room) max = room
  unsing([...have].filter(k => !songs.has(k)))
  for (let i = 0; i < list.length; i += 40) {
    while (!calm()) await new Promise(ok => setTimeout(ok, 2000))
    const part = list.slice(i, i + 40).filter(s => songs.get(s.key) === s && s.state === 'done')
    if (part.length) out.push(...await text(part, AbortSignal.timeout(30000), have))
  }
  return out.map(s => s.track)
})().catch(() => null).finally(() => { tending = null })

export const wake = () => waiting?.()
/** 停下正在抓的，已經抓到的部分留著。 */
export const halt = () => { stop?.abort(); wake() }
/** 依序下載；`how` 給出手機能播的格式，`say` 顯示停下來的原因。 */
export async function work(how, say) {
  if (busy || !left().length) return wake()
  let tries = 0, s, some = false
  while ((s = left()[0])) {
    // 自己要的排在前面；輪到自動的才看網路
    if (s.auto && !await allow(s)) break
    if (songs.get(s.key) !== s || s.state !== 'want') continue
    busy = s; stop = new AbortController(); changed()
    try { await fetchSong(s, how(), stop.signal); tries = 0; some ||= !!s.auto } catch (e) {
      if (stop.signal.aborted || e instanceof Full) continue
      if (e.message === 'wait') break
      // 自動下載出錯不打擾：空間不夠就等下次，抓不到的略過
      if (s.auto && (e.name === 'QuotaExceededError' || e.status === 507)) break
      if (s.auto && (e.status === 404 || (e.status && e.status !== 401 && e.status !== 403 && ++tries >= 3))) { await decline([s]).catch(() => {}); tries = 0; continue }
      if (e.name === 'QuotaExceededError' || e.status === 507) { say(T`空間不足`); break }
      if (e.status === 401 || e.status === 403) { say(e.message); break }
      if (e.status && ++tries >= 3 || e.status === 404) { say(T`無法下載：${s.track.title}`); await remove([s.key]).catch(() => {}); tries = 0; continue }
      if (!e.status && !(e instanceof TypeError)) { say(e.message || T`無法儲存`); break }
      // 斷線：等一下再試，連回來就馬上試
      await new Promise(ok => { waiting = ok; setTimeout(ok, 15000) }); waiting = null
    }
  }
  busy = stop = null; changed()
  if (some) idle()
}
