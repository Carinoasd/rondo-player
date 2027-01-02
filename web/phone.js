// 手機當作播放位置：在這支手機上聽、和電腦互相移、下載。只有手機的頁面會載入。
import { $, h, ibtn, get, load, menu, shut, toast, failure, pref, keep, choose, dialog, virtual, hook, act, SLIM } from './ui.js'
import * as log from './phone-log.js'
import * as engine from './phone-engine.js'
import * as store from './phone-store.js'
import * as library from './phone-library.js'
import { feed } from './player.js'
import { moving, queueGrip, rowGrip } from './phone-drag.js'
import { pages, stale } from './pages.js'
import { trackRow, playBtns, empty, tabs, cover } from './items.js'
import * as far from './far.js'

const read = (k, d) => { try { return JSON.parse(pref(k, '')) ?? d } catch { return d } }
let me = read('phoneMe', {}), here = pref('place') === 'phone', reached = false, last = null, ws = null
const root = document.documentElement
const may = () => !!(me.play || me.download)
const size = n => n >= 1e9 ? (n / 1e9).toFixed(1) + ' GB' : Math.round(n / 1e6) + ' MB'
const reload = () => { if (location.hash.startsWith('#/downloads')) dispatchEvent(new Event('rondo:reload')) }

// ---------- 播放位置 ----------
function go(phone) {
  if (here === phone) return
  log.note('place', phone ? 'phone' : 'computer')
  here = phone; keep('place', phone ? 'phone' : 'computer'); mark()
  draw()
}
/** 播放列建好之前不能畫；建好時會自己補畫。 */
let built = false
function draw() { const s = here ? engine.state() : last; if (built && s) feed({ type: 'state', state: s, queue: true }) }
function mark() {
  // iPhone 的音量只能用機身按鍵調
  root.classList.toggle('here', here); root.classList.toggle('fixed', here && fixed)
  $('nav').querySelector('[href="#/downloads"]').hidden = !(me.download && me.secure) && !store.songs.size
  root.classList.toggle('six', !$('nav').querySelector('[href="#/downloads"]').hidden)
  badge.disabled = !here; badge.textContent = here ? engine.waiting() || (SLIM.matches ? label(engine.q.format) || SELF() : SELF() + '　' + label(engine.q.format)) : ''; brief.textContent = here ? engine.waiting() || label(engine.q.format) : ''
}
const HAND = /iPhone|Android/.test(navigator.userAgent), PAD = navigator.maxTouchPoints > 1 && /Mac/.test(navigator.platform)
/** 這台裝置的稱呼；`mid` 是放在句子中間。 */
const SELF = mid => HAND ? mid ? T`這支手機|句中` : T`這支手機` : PAD ? mid ? T`這台 iPad|句中` : T`這台 iPad` : mid ? T`這個瀏覽器|句中` : T`這個瀏覽器`
const fixed = (() => { const a = new Audio(); a.volume = .5; return a.volume !== .5 })()
const badge = h('button', { type: 'button', class: 'sent', 'aria-label': () => T`音質`, onclick: () => sound() }), brief = h('button', { type: 'button', class: 'brief', title: () => T`音質`, onclick: () => sound() })
function label(f) {
  if (!f) return ''
  const rate = f.rate ? (f.rate / 1000).toFixed(1).replace(/\.0$/, '') : ''
  return [String(f.codec || '').toUpperCase(), f.kbps && !f.bits ? `${f.kbps} kbps` : [f.bits, rate].filter(Boolean).join('/'), f.converted && T`轉檔`, f.saved && T`已下載`].filter(Boolean).join('　')
}
/** `output` 是還沒選的播放機：電腦先換過去再放歌，電腦的喇叭不會出聲。 */
async function move(to, output) {
  if (to) engine.unlock()
  if (!await engine.sync()) return toast(T`連不到電腦`)
  try {
    const r = await fetch('/api/zones/move', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(to ? { from: 'computer', to: me.id } : { from: me.id, to: 'computer', output }) })
    if (!r.ok) throw Error((await r.json().catch(() => ({}))).error || T`操作失敗`)
    go(to); engine.adopt(await get('/api/zone'))
  } catch (e) { toast(failure(e)) }
}
async function outputs(at) {
  // 在手機聽的時候只是要知道有沒有播放機可以移過去，連不到就不等
  const r = here && (why || !me.play) ? null : await Promise.race([get('/api/outputs').catch(() => null), new Promise(ok => setTimeout(ok, here ? 1500 : 30000, null))])
  const now = last?.far, players = r?.devices.filter(d => d.far && d.name !== r.device) || [], speakers = r?.devices.filter(d => !d.far) || []
  menu(at, [
    [(here ? '' : '● ') + (now ? now.name : T`電腦`), () => go(false)],
    [(here ? '● ' : '') + SELF(), () => may() ? go(true) : toast(T`請在電腦的設定打開這支手機的「播放」`)],
    me.play && (here ? engine.q.ids.length > 0 : last?.count > 0) && [here ? now ? T`移到 ${now.name}` : T`移到電腦` : T`移到${SELF(true)}`, () => move(!here)],
    ...(me.play && here && engine.q.ids.length > 0 ? players.map(d => [T`移到 ${d.description}`, () => move(false, d.name)]) : []),
    ...(!here || me.play && engine.q.ids.length > 0 ? far.first(r) : []),
    may() && [T`音質`, () => sound()],
    ...(!here && r?.devices.length > 1 ? [...speakers.map(d => far.item(d, r, T`電腦：${d.name === 'auto' ? T`系統預設` : d.description}`)), ...players.map(d => far.item(d, r, d.description))] : [])])
  far.listing(at.target, () => outputs(at))
}
const LEVEL = T.words([['auto', '自動'], ['original', '原始'], ['high', '高'], ['low', '省流量']])
function sound() {
  const row = (k, t, opts) => { const c = choose(t, opts, engine.prefs[k], () => { engine.prefs[k] = c.value; keep('phoneSound', JSON.stringify(engine.prefs)); engine.renew() }); return [h('b', {}, t), c] }
  const d = dialog(T`音質`, h('div', { class: 'form' }, row('wifi', HAND ? 'Wi-Fi' : T`同一個網路`, LEVEL), row('cell', HAND ? T`行動網路` : T`外面`, LEVEL), me.download && me.secure && row('save', T`下載|頁面`, LEVEL.slice(1)),
    here && engine.q.format && [h('b', {}, T`目前`), h('div', { class: 'line' }, label(engine.q.format))]))
  // 選單要疊在對話框上面
  const pop = $('pop'); d.append(pop); d.addEventListener('close', () => document.body.append(pop))
}

// ---------- 接到共用的畫面 ----------
const ACTS = engine.acts
/** 手機自己在播時也交給電腦的動作。 */
const COMPUTER = ['like', 'output']
hook.act = (name, b) => {
  // 連不到電腦時，整張專輯、整個人的歌是手機裡的那幾首
  if (why && b && !b.ids && (name === 'play' || name === 'add')) { const ids = library.ids(b); if (ids?.length) b = { ...b, ids } }
  if (name === 'like' && b.id < 0) return Promise.resolve(false)
  if (name === 'like') soon(3000)
  if (!here && name === 'play' && may()) { const ids = saved(b); if (ids.length) return either(b, ids) }
  if (!here || COMPUTER.includes(name)) return null
  // 手機自己在播時，不認識的動作不能送去改電腦的佇列
  if (!Object.hasOwn(ACTS, name)) return Promise.resolve(false)
  return run(name, b).then(() => true, e => { toast(failure(e)); return false })
}
/** 要播的已經下載好了：先請電腦播，連不到就改由手機播。剛斷線時還不知道，要送過才曉得。`or_here`：電腦太晚才做好時不要出聲。 */
async function either(b, ids) {
  if (!why) {
    // 等一下可能要由手機播，現在先取得准許
    engine.unlock()
    try {
      const r = await fetch('/api/do/play', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ ...b, or_here: true }), signal: AbortSignal.timeout(5000) })
      if (r.ok) return true
      if (r.status < 502 || r.status > 504) { toast(T.said((await r.json().catch(() => ({}))).error) || T`操作失敗`); return false }
    } catch { /* 連不到 */ }
  }
  go(true); toast(T`連不到電腦，改由${SELF(true)}播放`)
  return run('play', { ...b, ids }).then(() => true, e => { toast(failure(e)); return false })
}
/** 這次要播的裡面已經下載好的；點的那首沒有下載就不算。 */
function saved(b) {
  const done = i => store.song(i)?.state === 'done'
  const ids = b.ids ? b.ids.filter(done) : b.album != null ? library.ids(b) || [] : b.start != null && done(b.start) ? [b.start] : []
  return b.start == null || ids.includes(b.start) ? ids : []
}
// 要在點擊的當下就開始，iPhone 才准播
const run = (name, b) => { try { return Promise.resolve(ACTS[name](b)) } catch (e) { return Promise.reject(e) } }
hook.loved = engine.loved
hook.get = url => {
  if (here && url === '/api/queue') return engine.queue()
  const words = /^\/api\/ext\/lyrics\/(-?\d+)$/.exec(url); if (words) return lyrics(store.local(+words[1]), url)
  const wave = /^\/api\/wave\/(-?\d+)$/.exec(url); if (wave) { const s = store.local(+wave[1]); return s?.wave ? { wave: s.wave } : why || wave[1] < 0 ? {} : null }
  if (!why || !drawn) return null
  const v = library.get(url); if (v === null || /^\/api\/ext\//.test(url)) throw TypeError('離線')
  return v
}
/** 連得上照電腦的；連不上，或等太久（訊號很差時不會馬上斷），改用存在手機裡的。 */
function lyrics(s, url) {
  const kept = async () => { const v = s?.text && await store.words(s.key); return v?.lines || v?.plain ? v : null }
  // `busy`：過一會再問一次，連回來就有
  if (why) return kept().then(v => v || { busy: true })
  if (!s?.text) return null
  return Promise.race([load(url).catch(async e => await kept() || Promise.reject(e)), new Promise(ok => setTimeout(() => kept().then(v => v && ok(v)), 2500))])
}
hook.hear = m => {
  if (m.type === 'state') last = m.state
  else if (m.type === 'pos' && last) Object.assign(last, { pos: m.pos, dur: m.dur })
  return here && (m.type === 'state' || m.type === 'pos')
}
hook.gone = () => here
hook.badge = () => badge
hook.right = () => { queueMicrotask(() => { built = true; if (here) draw() }); return [brief, ibtn('out', T`播放位置`, e => { e.stopPropagation(); shut(e.currentTarget) || outputs(e) })] }
hook.outputs = outputs
hook.why = () => why
hook.lists = () => me.lists
hook.moving = moving
hook.grip = queueGrip
hook.row = rowGrip
/** 一次抓很多首之前先問的首數。 */
const MANY = 200
hook.more = src => {
  if (src.person || src.list || src.tag || src.work) {
    const k = src.list && kept.find(k => k.id === src.list)
    return [me.download && me.secure && [T`下載`, () => save(src)], k && songsOf(k).length > 0 && [T`刪除下載`, () => dropList(k)]].filter(Boolean)
  }
  const own = (src.album ? [...store.songs.values()].filter(s => s.track.album_id === src.album) : (src.ids || []).map(store.song)).filter(s => s && s.state !== 'skip')
  return [me.download && me.secure && (src.album || !own.length) && [T`下載`, () => save(src)], own.length > 0 && [T`刪除下載`, () => drop(own)]].filter(Boolean)
}
hook.queue = () => here && me.download && me.secure && engine.q.ids.length > 0 && h('button', { type: 'button', onclick: () => save({ ids: engine.q.ids }) }, T`下載`)

// ---------- 下載 ----------
const net = () => { const c = navigator.connection?.type; return c === 'cellular' ? 'cell' : c === 'wifi' || c === 'ethernet' ? 'wifi' : me.near ? 'wifi' : 'cell' }
async function save(src) {
  try {
    const l = src.list && await get('/api/pl/' + src.list), ids = l?.ids || src.ids || await get('/api/ids?' + new URLSearchParams(src))
    if (ids.length > MANY && !await sure(ids)) return
    await store.add(ids, engine.prefs.save)
    if (l) { remember(l); await keepLists() }
    store.work(engine.able, toast)
  } catch (e) { toast(failure(e)) }
}
const sure = async ids => { const n = await store.weigh(ids, engine.prefs.save); return new Promise(ok => {
  const d = dialog(T`下載 ${ids.length.toLocaleString(T.lang)} 首`, h('div', { class: 'line' }, T`約 ${size(n)}`), h('div', { class: 'answers' }, h('button', { class: 'btn main', type: 'button', onclick: () => { ok(true); d.close() } }, T`下載`), h('button', { class: 'btn', type: 'button', onclick: () => d.close() }, T`取消`)))
  d.addEventListener('close', () => ok(false))
}) }

// ---------- 下載過的播放清單 ----------
/** 離線時也看得到的清單：{ id, name, keys, auto }。記歌的代號，編號換了也對得回來。 */
let kept = []
const keepLists = () => store.write('lists', kept)
const songsOf = l => l.keys.map(k => store.songs.get(k)).filter(s => s?.state === 'done')
function remember(l, own) {
  const keys = l.ids.map(i => store.song(i)?.key).filter(Boolean), old = kept.find(k => k.id === l.id)
  kept = [...kept.filter(k => k !== old), ...(keys.length ? [{ id: l.id, name: l.name, keys, auto: !!own && (!old || !!old.auto) }] : [])]
}
/** 刪掉一份清單的下載；別份清單也有的歌留著。 */
async function dropList(l) {
  const other = new Set(kept.filter(k => k !== l).flatMap(k => k.keys)), list = [...new Set(songsOf(l))].filter(s => !other.has(s.key))
  if (l.id === DAILY) { auto.daily = false; keep('phoneAuto', JSON.stringify(auto)) }
  if (auto.lists.includes(l.id)) { auto.lists = auto.lists.filter(x => x !== l.id); keep('phoneAuto', JSON.stringify(auto)) }
  kept = kept.filter(k => k !== l)
  await keepLists().catch(e => toast(e.message)); await drop(list); reload()
}
const drop = list => (following() ? store.decline(list) : store.remove(list.map(s => s.key))).catch(e => toast(e.message))

// ---------- 自動下載 ----------
/** `lists` 是播放清單的編號；`daily` 是每日推薦；`room` 是自動下載最多占用的 GB。 */
const auto = { liked: false, daily: false, lists: [], wifi: true, room: 5, ...read('phoneAuto', {}) }
const following = () => auto.liked || auto.daily || auto.lists.length > 0
/** 按了取消：這次先不抓，下次打開再繼續。 */
let held = false
/** `hourly`：每日推薦打開時每小時看一次，一直開著時過了半夜也會換。 */
let asked = 0, lining = null, later = 0, hourly = 0
/** 只在 Wi-Fi：瀏覽器不說是哪種網路時（iPhone），看是不是和電腦在同一個網路。換了網路連線不一定會斷，所以下載中也要一直問。 */
async function allowed() {
  if (held) return false
  if (!auto.wifi) return true
  if (!navigator.connection?.type && Date.now() - asked > 20000) {
    asked = Date.now()
    try { const r = await fetch('/api/phone', { signal: AbortSignal.timeout(8000) }); if (r.ok) me = await r.json() } catch { return false }
  }
  return net() === 'wifi'
}
/** 每日推薦記成一份清單，用這個當編號。 */
const DAILY = 'daily'
/** 今天的推薦。還不能下載，或今天沒有推薦時，先留著手機裡的那一批，不然換掉就沒得聽。 */
async function today() {
  const ids = (await get('/api/daily')).new.map(t => t.id), stop = !ids.length || !await allowed()
  if (stop) await store.check()
  const old = kept.find(k => k.id === DAILY)
  return stop && old && songsOf(old).length ? old.keys.map(k => store.songs.get(k)?.id).filter(Boolean) : ids
}
/** 向電腦要現在的最愛、每日推薦與清單，下載缺的、清掉不要的。問不到就什麼都不動。 */
const line_up = () => lining ??= (async () => {
  if (!me.download || !me.secure || !(following() || [...store.songs.values()].some(s => s.auto))) return
  const ids = auto.liked ? await get('/api/ids?kind=liked') : [], picks = auto.daily ? await today() : [], mine = auto.daily ? [{ id: DAILY, name: T`每日推薦`, ids: picks }] : []
  for (const id of [...auto.lists]) {
    const r = await fetch('/api/pl/' + id), list = r.ok && await r.json(); if (r.status !== 404 && !Array.isArray(list.ids)) return
    if (list) { ids.push(...list.ids); mine.push(list) } else { auto.lists = auto.lists.filter(x => x !== id); keep('phoneAuto', JSON.stringify(auto)) }
  }
  await store.follow(ids, auto.room * 1e9, engine.prefs.save, here ? [engine.q.ids[engine.q.index]] : [], picks)
  const was = JSON.stringify(kept); for (const l of mine) remember(l, true)
  kept = kept.filter(k => !k.auto || (k.id === DAILY ? auto.daily : auto.lists.includes(k.id))); await keepLists(); if (JSON.stringify(kept) !== was) reload()
  store.work(engine.able, toast)
})().catch(() => {}).finally(() => { lining = null; clearTimeout(hourly); if (auto.daily) hourly = setTimeout(line_up, 3600e3) })
const soon = ms => { clearTimeout(later); later = setTimeout(line_up, ms) }
store.rules(allowed, () => soon(500))
async function autoSheet() {
  const lists = await fetch('/api/pl').then(r => r.ok ? r.json() : null).then(x => x?.lists || [], () => [])
  const set = f => { f(); held = false; keep('phoneAuto', JSON.stringify(auto)); soon(1500) }
  const tick = (t, on, f) => h('label', {}, h('input', { type: 'checkbox', checked: on, 'aria-label': t, onchange: e => set(() => f(e.target.checked)) }))
  const room = choose(T`空間上限`, [1, 2, 5, 10, 20, 50].map(n => [n, n + ' GB']), auto.room, () => set(() => { auto.room = room.value }))
  const d = dialog(T`自動下載`, h('div', { class: 'form auto' }, h('b', {}, T`最愛`), tick(T`最愛`, auto.liked, on => { auto.liked = on }), h('b', {}, T`每日推薦`), tick(T`每日推薦`, auto.daily, on => { auto.daily = on }),
    lists.map(l => [h('b', { lang: 'ja' }, l.name), tick(l.name, auto.lists.includes(l.id), on => { auto.lists = on ? [...auto.lists, l.id] : auto.lists.filter(x => x !== l.id) })]),
    h('b', {}, HAND ? T`只用 Wi-Fi` : T`只在同一個網路`), tick(T`只用 Wi-Fi`, auto.wifi, on => { auto.wifi = on }), h('b', {}, T`空間上限`), room))
  const pop = $('pop'); d.append(pop); d.addEventListener('close', () => document.body.append(pop))
}
const line = h('div', { class: 'getting' })
let drawn = 0
store.onChange(() => { library.stale(); mark(); progress(); const n = [...store.songs.values()].filter(s => s.state === 'done').length; if (n !== drawn) { drawn = n; reload() } })
const total = h('span', { class: 'count' })
function progress() {
  // 自動的還在等 Wi-Fi 時不顯示
  const s = store.now(), want = store.left().filter(x => !x.auto || (s && !held))
  total.textContent = size(store.used())
  line.hidden = !want.length
  line.replaceChildren(...(want.length ? [h('span', { lang: 'ja' }, want[0].track.title), h('span', {}, T`${want.length} 首`), h('button', { type: 'button', onclick: () => { held = true; store.halt(); store.remove(want.filter(s => !s.auto).map(s => s.key)).catch(e => toast(e.message)) } }, T`取消`), h('meter', { min: 0, max: s?.size || 1, value: s?.got || 0, 'aria-label': T`下載進度` })] : []))
}
const knob = () => me.download && me.secure && ibtn('set', T`自動下載`, autoSheet, { class: 'btn dots knob' })
/** 沒連上時的原因，和馬上再試一次。 */
const lost = h('div', { class: 'getting lost', hidden: true }, h('span', { role: 'status' }), h('button', { type: 'button', onclick: async e => { const b = e.currentTarget; b.disabled = true; wait = 1000; connect(); await meet(); b.disabled = false }, textContent: () => T`重新檢查` }))
const bytes = l => size(l.reduce((n, s) => n + store.weight(s), 0))
/** 下載的歌依專輯分開，最近下載的在前面。 */
function albums() {
  const all = new Map()
  for (const s of store.songs.values()) if (s.state === 'done') all.set(s.track.album_id, [...(all.get(s.track.album_id) || []), s])
  return [...all].map(([id, l]) => ({ at: 'a' + id, name: l[0].track.album, by: l[0].track.artist, cover: l[0].track, list: l.sort((a, b) => (a.track.disc || 0) - (b.track.disc || 0) || (a.track.no || 0) - (b.track.no || 0)), drop: () => drop(l) })).sort((a, b) => Math.max(...b.list.map(s => s.at)) - Math.max(...a.list.map(s => s.at)))
}
const lists = () => kept.map(k => ({ at: 'l' + k.id, name: k.id === DAILY ? T`每日推薦` : k.name, list: songsOf(k), drop: () => dropList(k) })).filter(g => g.list.length).map(g => ({ ...g, by: T`${g.list.length} 首`, cover: g.list[0].track }))
const groupMenu = (g, done = () => {}) => [[T`下一首播放`, () => act('add', { ids: g.list.map(s => s.id), next: true })], [T`加到佇列`, () => act('add', { ids: g.list.map(s => s.id) })], [T`刪除下載`, () => { g.drop(); done() }]]
const groupRow = g => h('div', { class: 'row cov pack', oncontextmenu: e => menu(e, groupMenu(g)) },
  h('button', { class: 'num', type: 'button', 'aria-label': T`播放 ${g.name}`, onclick: () => act('play', { ids: g.list.map(s => s.id) }) }, cover(g.cover)),
  h('a', { class: 'what', href: '#/downloads/' + g.at }, h('div', { class: 't', lang: 'ja' }, g.name), h('div', { class: 'who', lang: 'ja' }, g.by)), h('span', { class: 'time' }, bytes(g.list)), ibtn('more', T`更多`, e => menu(e, groupMenu(g)), { class: 'more' }))
const songRows = (list, src) => virtual(list.length, () => ({ cols: 1, height: 60 }), i => trackRow(list[i].track, src, true, { nth: () => src.ids.slice(0, i).filter(x => x === list[i].id).length }), 'rows').box
function part(at) {
  const g = [...albums(), ...lists()].find(g => g.at === at); if (!g) return [h('div', { class: 'head' }, h('h1', {}, T`下載|頁面`)), empty(T`還沒有下載`)]
  const src = { ids: g.list.map(s => s.id) }; engine.know(g.list.map(s => s.track))
  return [h('div', { class: 'head' }, h('h1', { lang: 'ja' }, g.name), h('span', { class: 'count' }, bytes(g.list))), playBtns(src, ibtn('more', T`更多`, e => menu(e, groupMenu(g, () => { location.hash = '#/downloads' })), { class: 'btn dots' })), songRows(g.list, src)]
}
/** 這支手機下載過的全部不要，也不再自動下載。 */
const wipe = () => { Object.assign(auto, { liked: false, daily: false, lists: [] }); keep('phoneAuto', JSON.stringify(auto)); kept = []; keepLists().catch(() => {}); drop([...store.songs.values()]) }
pages.downloads = async what => {
  await loaded
  if (what) return part(what)
  const list = [...store.songs.values()].filter(s => s.state === 'done').sort((a, b) => a.order - b.order), src = { ids: list.map(s => s.id) }
  engine.know(list.map(s => s.track)); progress()
  if (!list.length) return [h('div', { class: 'head' }, h('h1', {}, T`下載|頁面`), knob()), lost, line, line.hidden && empty(T`還沒有下載`)]
  const own = lists(), kinds = [['', T`曲目`], ['albums', T`專輯`], ...(own.length ? [['lists', T`播放清單`]] : [])], by = kinds.find(k => k[0] === pref('downloadsBy', ''))?.[0] || '', groups = by === 'albums' ? albums() : by === 'lists' ? own : null
  return [h('div', { class: 'head' }, h('h1', {}, T`下載|頁面`), total, knob()), lost, line,
    playBtns(src, ibtn('more', T`更多`, e => menu(e, [[T`全部刪除`, () => { const d = dialog(T`全部刪除`, h('p', { class: 'line' }, `${T`${list.length.toLocaleString(T.lang)} 首`}　${bytes(list)}`), h('footer', {}, h('button', { class: 'btn main', type: 'button', onclick: () => { d.close(); wipe() } }, T`刪除`))) }]]), { class: 'btn dots' })),
    tabs(kinds, by, v => { keep('downloadsBy', v); reload() }), groups ? virtual(groups.length, () => ({ cols: 1, height: 60 }), i => groupRow(groups[i]), 'rows').box : songRows(list, src)]
}

// ---------- 連線 ----------
let why = '', cause
/** 為什麼連不上。網頁只分得出這幾種；電腦沒開和 Tailscale 沒連，在這裡看起來一樣。 */
function reason(status) {
  if (status === 502 || status === 503 || status === 504) return T`電腦上的 Rondo 或手機遙控沒有開啟`
  if (status === 403) return T`電腦不接受這個網址`
  if (status) return T`電腦沒有正常回應`
  if (!navigator.onLine) return T`${SELF()}沒有網路`
  return /\.ts\.net$|^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(location.hostname) ? T`連不到電腦，電腦沒開或 Tailscale 沒連線` : T`連不到電腦，電腦沒開或不在同一個網路`
}
const told = text => { const turn = !why !== !text; if (turn) log.note(text ? 'lost' : 'found'); why = text; lost.hidden = !text; lost.firstChild.textContent = text; if (turn && drawn) swap() }
/** 斷線與恢復時，清單換成手機裡的或電腦的。手機答不出來的頁面，正在看的就留著。 */
function swap() {
  tended = 0; if (why) { library.stale(); library.ready() }
  const [, page, id] = /^#\/(\w*)\/?(.*)/.exec(location.hash) || []
  if (!/^(albums?|people|person|tracks|liked|search)$/.test(page) || (why && /^(album|person)$/.test(page) && !library.has(page, +id))) stale(); else feed({ type: 'library' })
}
async function meet() {
  try {
    const r = await fetch('/api/phone', { signal: AbortSignal.timeout(8000) })
    if (r.status === 401) return location.reload()
    if (!r.ok) throw Object.assign(Error(), { status: r.status })
    const had = me.lists; me = await r.json(); reached = true; told('')
    // 畫面上的選單照新的權限重做
    if (!had !== !me.lists) dispatchEvent(new Event('rondo:reload'))
    keep('phoneMe', JSON.stringify(me))
  } catch (e) {
    reached = false; cause = e.status; told(reason(cause))
    // 換網路後，舊的連線看起來還開著，其實已經不通
    if (ws?.readyState === 1) { const old = ws; ws = null; old.close(); setTimeout(connect, wait); wait = Math.min(30000, wait * 2) }
    return false
  }
  if (here && !may()) go(false)
  mark(); store.flush(); engine.sync(); log.flush()
  relink().then(() => tend()); store.work(engine.able, toast); soon(1500)
  return true
}
const relink = () => store.check().then(engine.swap, () => {})
let tended = 0, busy = false, behind = false
/** 下載的歌在背景補上離線要用的，電腦上改過的跟著改。剛做完就不必再問。 */
async function tend(changed) {
  if (busy) { behind ||= !!changed; return }
  if (!me.download || !me.secure || !store.songs.size || Date.now() - tended < 5 * 60e3) return
  busy = true; const list = await store.tend(engine.calm, following() ? auto.room * 1e9 : 0); busy = false
  if (list) tended = Date.now()
  // 做到一半時音樂庫又變了，再對一次
  if (behind) { behind = false; tended = 0; tend() }
  if (!list?.length) return
  library.stale()
  engine.know(list); if (here) engine.show(true); reload()
}
let wait = 1000
function connect() {
  if (ws && ws.readyState < 2) return
  const mine = ws = new WebSocket(location.origin.replace('http', 'ws') + '/api/zone/ws')
  setTimeout(() => { if (mine.readyState === 0) mine.close() }, 15000)
  ws.onopen = async () => { wait = 1000; if (await meet()) engine.resume() }
  ws.onmessage = e => { const m = JSON.parse(e.data); if (m.type === 'zone') engine.adopt(m.zone); else if (m.type === 'can') meet(); else if (m.type === 'less') ACTS.less(m); else if (m.type === 'library') { engine.forget(); engine.renew(); tended = 0; relink().then(() => tend(true)); soon(3000); if (here) draw() } }
  ws.onclose = () => { if (mine !== ws) return; ws = null; if (reached) meet(); setTimeout(connect, wait); wait = Math.min(30000, wait * 2) }
}
addEventListener('rondo:lang', () => { if (why) told(reason(cause)); mark(); progress(); if (here) engine.show() })
let looked = 0
/** 回報送不出去：看看是不是斷線了，剛看過就不再看。 */
const cutOff = () => { if (Date.now() - looked < 8000) return; looked = Date.now(); meet() }
addEventListener('online', () => { connect(); meet() })
addEventListener('visibilitychange', () => { if (document.hidden) return; if (here) engine.back(); connect(); meet() })

$('nav').insertBefore(h('a', { href: '#/downloads', hidden: true, textContent: () => T`下載|頁面` }), $('scan'))
Object.assign(engine.prefs, read('phoneSound', {}))
engine.setup({ me: () => me, net, say: toast, tell: m => { mark(); if (here && built) feed(m) }, onAdopt: on => go(on), cutOff, own: b => library.ids(b) })
// 電腦上的狀態先到也沒關係，手機的準備好再畫一次
const loaded = Promise.all([store.load(), store.read('lists').then(l => { if (Array.isArray(l)) kept = l })]).catch(() => {}), ready = Promise.all([engine.restore(), loaded]).then(async () => {
  drawn = [...store.songs.values()].filter(s => s.state === 'done').length; mark()
  if (here) { await engine.rows(engine.q.ids.slice(Math.max(0, engine.q.index), engine.q.index + 1)).catch(() => {}); engine.show() }
})
ready.then(async () => {
  connect()
  if (!await meet() && store.songs.size) {
    // 連不到電腦：從下載的開始
    go(true); if (!location.hash.startsWith('#/downloads')) location.hash = '#/downloads'; else reload()
  }
})
if (isSecureContext && navigator.serviceWorker) navigator.serviceWorker.register('/phone-sw.js').then(() => navigator.serviceWorker.ready).then(r => r.active.postMessage('fresh')).catch(() => {})
