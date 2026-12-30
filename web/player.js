// 播放狀態、播放列、佇列、全螢幕播放畫面。
import { $, h, icon, ibtn, act, get, post, pref, keep, time, toast, menu, panel, above, popOpen, closePop, shut, REMOTE, SLIM, MINI, resize, failure, hook } from './ui.js'
import { cover, people, found, whole, heart, hearts, loving, plink, ROLE, why, tasteMenu, muteMenu, where } from './items.js'
import { live, match, onExt } from './match.js'
import { others } from './versions.js'
import * as air from './air.js'
import * as wave from './wave.js'
import { addTo, listItems } from './playlist.js'
import * as shelf from './shelf.js'
import { switcher } from './playlist-tools.js'
import { dragging as sorting } from './queue-drag.js'
import { SOUND, toRow } from './settings.js'
import * as far from './far.js'

export let state = {}
let desk = {}
const queueEl = $('queue'), nowEl = $('now'), el = {}
let volAt, level, settle, dragging = false, onScan = () => {}, onTrack = () => {}, onLists = () => {}, onUpdate = () => {}, onLibrary = () => {}, onPlayed = () => {}, lost = false

// ---------- 播放列 ----------
const fill = (r, on = r) => on.style.setProperty('--p', (r.value - r.min) / (r.max - r.min) * 100 + '%')
/** 連按時從上一次要去的地方接著算，不等電腦回報；還在送的時候只留最後一次。 */
function steer(read, send, place = () => 0) {
  let to, at, until = 0, busy = false, again = false
  const go = async () => { if (busy) { again = true; return } busy = true; try { do { again = false; until = performance.now() + 600; await send(to, at); until = performance.now() + 250 } while (again) } finally { busy = false } }
  return f => { to = f(at === place() && (busy || performance.now() < until) ? to : read()); at = place(); return go() }
}
let seekOf
const seek = steer(() => state.pos, to => act('seek', { to })), volume = steer(() => state.volume, (to, on) => act('volume', { to, on }), () => state.device), repeat = steer(() => state.repeat, mode => act('repeat', { mode }))
export function seekBy(d) { if (state.track && state.dur) { const same = seekOf === state.track.id; seekOf = state.track.id; seek(p => Math.max(0, Math.min(state.dur - 1, (same ? p : state.pos) + d))) } }
let nudge = 0, nudging = false
export async function volumeBy(d) {
  if (!state.far) return volume(v => Math.max(0, Math.min(100, v + d)))
  // 播放機的音量別人也會調，這裡知道的可能是舊的：只說加減多少，由它現在的音量算起
  nudge += d
  if (nudging) return
  nudging = true
  try { while (nudge) { const by = nudge; nudge = 0; await act('volume', { by, on: state.device }) } } finally { nudging = false }
}
/** 正在播與佇列裡的一首：廣播劇常是電台接到才發現，所以整張也能在這裡說。 */
const songMenu = t => [...tasteMenu(t), muteMenu('album', t.album_id, t.album), where({ track: t.id })]
export const likeNow = () => $('bar').querySelector('.heart')?.click()

export function start(hooks) {
  ({ onScan, onTrack, onLists, onUpdate, onLibrary, onPlayed } = hooks)
  el.now = h('div', { class: 'now', oncontextmenu: e => REMOTE || !state.track || menu(e, songMenu(state.track)) })
  el.shuffle = ibtn('shuffle', () => T`打亂接下來的歌`, () => act('shuffle')); el.repeat = ibtn('repeat', T`重複`, () => repeat(m => ({ off: 'all', all: 'one', one: 'off' })[m]))
  el.pp = ibtn('play', T`播放`, () => act('toggle'), { class: 'pp' })
  el.a = h('span', {}, '0:00'); el.b = h('span', {}, '0:00')
  el.seek = h('input', { type: 'range', min: '0', max: '1000', step: '1', value: '0', 'aria-label': () => T`播放位置|第幾秒` })
  el.seek.oninput = () => { dragging = true; const t = el.seek.value / 1000 * state.dur; el.a.textContent = time(t); fill(el.seek, el.track) }
  el.seek.onchange = async () => { await act('seek', { to: el.seek.value / 1000 * state.dur }); dragging = false }
  // 有的手機點滑桿不會跳過去，只能拖；已經跳了的，差距很小，不會再送一次
  el.seek.onclick = e => { const b = el.track.getBoundingClientRect(), v = Math.round(Math.max(0, Math.min(1, (e.clientX - b.left) / b.width)) * 1000); if (e.detail && Math.abs(v - el.seek.value) > 20) { el.seek.value = v; el.seek.oninput(); el.seek.onchange() } }
  el.track = wave.seat(el.seek)
  el.vol = h('input', { type: 'range', min: '0', max: '100', 'aria-label': () => T`音量` })
  // 拖到一半換了播放機，這個位置是給原本那台的：放開重來，不然另一台可能突然很大聲
  let vt, held = false, last = -9e9; el.vol.onpointerdown = () => { held = true; volAt = state.device }; for (const x of ['pointerup', 'pointercancel']) addEventListener(x, () => { held = false })
  el.vol.oninput = () => {
    if (held && volAt !== state.device) el.vol.value = state.volume
    else { const on = volAt = state.device; clearTimeout(vt); vt = setTimeout(() => act('volume', { to: +el.vol.value, on }), 40) }
    last = performance.now(); fill(el.vol)
  }
  // 正在調的時候不搶；放開之後，在播放機或它的 App 上調的才跟得上。換到別台又換回來，也不能留著別台的位置
  level = () => {
    if (volAt !== state.device) volAt = null
    const wait = last + 1000 - performance.now(), mine = volAt !== null && !state.fixed && (held || wait > 0)
    if (mine) { clearTimeout(settle); settle = setTimeout(level, Math.max(wait, 200)) } else { el.vol.value = state.volume; fill(el.vol) }
  }
  el.sig = h('button', { id: 'sig', class: 'sig', type: 'button', 'aria-expanded': 'false', title: () => T`訊號路徑`, onclick: signal })
  el.nap = h('button', { class: 'sig nap', type: 'button', title: () => T`睡眠定時`, hidden: true, onclick: nap })
  el.out = !REMOTE && !MINI && ibtn('out', () => T`輸出裝置`, outputs, { class: 'out', 'aria-haspopup': 'menu' })
  el.q = ibtn('queue', () => T`播放佇列`, toggleQueue, { 'aria-expanded': 'false' })
  $('bar').append(...[el.now, h('div', { class: 'ctl' }, h('div', { class: 'btns' }, el.shuffle, ibtn('prev', () => T`上一首`, () => act('prev')), el.pp, ibtn('next', () => T`下一首`, () => act('next')), el.repeat),
    h('div', { class: 'seek' }, el.a, el.track, el.b)), h('div', { class: 'right' }, !REMOTE && el.nap, el.sig, h('div', { class: 'vol' }, icon('vol'), el.vol), hook.right?.(), el.out, el.q), REMOTE && h('div', { class: 'loud' }, icon('vol'))].filter(Boolean))
  // 直的手機上音量在播放畫面的下面，其他大小在右邊
  const seat = () => $('bar').querySelector(REMOTE && SLIM.matches ? '.loud' : '.vol').append(el.vol)
  seat(); SLIM.addEventListener('change', seat)
  connect()
  addEventListener('rondo:lang', () => { shown = undefined; paint(); drawQueue() })
  if (!REMOTE && !MINI) get('/api/desk').then(d => { desk = d; const lang = pref('lang') && T.lang; if (lang && lang !== (d.lang || 'zh-Hant')) post('/api/window', { lang }) }).catch(() => {})
  addEventListener('visibilitychange', () => { if (!document.hidden && ws?.readyState > 1) connect() })
}

const khz = r => (r / 1000).toFixed(1).replace(/\.0$/, '')
const isDsd = t => t.ext === 'dsf' || t.ext === 'dff' || t.ext === 'iso'
const fmt = t => isDsd(t) ? `DSD${Math.round(t.rate / 44100)}` : `${t.ext.toUpperCase()} ${t.bits ? t.bits + '/' : ''}${khz(t.rate)}`
const db = v => `${v > 0 ? '+' : ''}${v.toFixed(1)} dB`
const put = (...x) => x.filter(Boolean).join('　')
const DEPTH = T.words({ u8: '8 bit', s16: '16 bit', s24: '24 bit', s32: '32 bit', float: '32 bit 浮點', double: '64 bit 浮點' })
const depth = f => f && (DEPTH[f.replace(/p$/, '')] || f)
const hz = r => r && khz(r) + ' kHz'
const CODEC = { wavpack: 'WavPack', vorbis: 'Vorbis', opus: 'Opus', musepack: 'Musepack', truehd: 'TrueHD', 'wma lossless': 'WMA Lossless', 'wma pro': 'WMA Pro', 'wma voice': 'WMA Voice' }
const codec = c => CODEC[c] || (c.startsWith('pcm_') ? 'PCM' : c.toUpperCase())
const SPEAKERS = T.words({ mono: '單聲道', stereo: '立體聲' })
const CHANGED = T.words({ dsd: 'DSD 轉換', lossy: '有損檔案', level: '音量平衡', eq: '等化器', compare: '音量對齊', cross: '耳機模擬喇叭', volume: '音量', resample: '重新取樣', channels: '聲道', bits: '取樣格式', shared: 'Windows 混音器', mac: 'Mac 混音器' })
const MISSING = T.words({ broken: '音效處理的狀態', volume: '音量', output: '輸出的格式', bits: '檔案的位元數', format: '裝置的取樣格式', depth: '裝置實際用了幾位元', mode: '是獨占還是共用' })
/** 訊號路徑每一段的名稱、內容、白話說明。內容都是後端整理的 mpv 實際回報，這裡只換成文字，沒有的不補；本來就看得懂的不加說明。 */
const STEP = {
  file: s => [T`檔案`, put(s.dsd ? 'DSD' + s.dsd : codec(s.codec), !s.dsd && s.bits && s.bits + ' bit', s.dsd ? s.rate && (s.rate / 1e6).toFixed(1) + ' MHz' : hz(s.rate), s.channels && T`${s.channels} 聲道`), why => why.includes('lossy') && T`檔案存的時候已經捨去一些聲音`],
  decode: s => [T`解碼`, put(depth(s.format), hz(s.rate))],
  dsd: s => [T`DSD 轉換`, put(depth(s.format), hz(s.rate)), T`DSD 換成一般的格式再播放`],
  broken: () => [T`音效處理`, T`無法使用`, T`音量平衡與等化器可能沒有作用`],
  level: s => [T`音量平衡`, s.db == null ? T`響度未知` : put(db(s.db), s.by === 'album' ? T`專輯|一張` : T`歌曲`, s.capped && T`防止削波`), T`調整大小聲，讓每首歌差不多響`],
  eq: s => [T`等化器`, s.off ? put(T`比較原音`, db(s.db)) : put(s.name, s.preamp != null && T`前級 ${db(s.preamp)}`), s.off ? T`等化器暫時沒有作用，只調成一樣大聲` : T`照你的設定調整高低音`],
  cross: s => [T`耳機模擬喇叭`, put(s.name || [T`弱`, T`中`, T`強`][s.strength - 1], db(s.db)), T`把左右聲道混在一起一些，像用喇叭聽`],
  volume: s => [T`音量`, Math.round(s.percent) + '%', T`Rondo 的音量不是 100%，聲音的數值會跟著改`],
  mute: () => [T`音量`, T`靜音`],
  resample: s => [T`重新取樣`, `${khz(s.from)} → ${hz(s.to)}`, T`裝置用的取樣率和檔案不同，所以換算過`],
  channels: s => [T`聲道`, `${SPEAKERS[s.from] || s.from} → ${SPEAKERS[s.to] || s.to}`, T`裝置的聲道和檔案不同，所以重新分配過`],
  mode: s => [T`輸出模式`, ...s.ao !== 'wasapi' && s.exclusive != null ? s.exclusive ? [T`獨占`, T`直接送到裝置，不經過 Mac 混音器`] : [T`共用`, T`聲音會經過 Mac 混音器；取樣率和裝置不同時由系統換算`] : [s.exclusive == null ? s.ao : s.exclusive ? T`WASAPI 獨占` : T`WASAPI 共用`, s.exclusive == null ? '' : s.exclusive ? T`直接送到裝置，不經過 Windows 混音器` : T`聲音會經過 Windows 混音器，可能被改動`]],
  convert: s => [T`轉換`, s.to, { cue: T`這首是整軌裡的一段，只送這一段`, dsd: T`這種 DSD 播放機不能直接播`, inside: T`檔案裡的存法播放機不一定認得`, long: T`太長，換成 WAV 放不下` }[s.why] || T`播放機不一定認得原本的格式`],
  send: s => [T`送出`, put(s.dsd ? 'DSD' + s.dsd : codec(s.codec), !s.dsd && s.bits && s.bits + ' bit', s.dsd ? s.rate && (s.rate / 1e6).toFixed(1) + ' MHz' : hz(s.rate), s.channels && T`${s.channels} 聲道`)],
  got: s => [T`播放機收到`, put(s.codec && codec(s.codec), s.bits && s.bits + ' bit', s.rate > 1e6 ? (s.rate / 1e6).toFixed(1) + ' MHz' : hz(s.rate), s.kbps && s.kbps + ' kbps'), s.differs.length > 0 && T`和送出的不同`],
  device: s => [T`裝置`, put(s.name === 'Autoselect device' ? T`系統預設` : s.name, depth(s.format), hz(s.rate)), why => why.includes('bits') && T`裝置的位元數裝不下檔案的內容`],
}
let path, drawn, held = false
const rows = s => s.steps.filter(x => STEP[x.kind]).map(x => { const [name, text, note] = STEP[x.kind](x); return [x.kind, name, text, typeof note === 'function' ? note(s.why || []) : note] })
function steps() {
  const s = state.signal, words = (l, w) => l.map(x => w[x] || x).join(T`、`)
  if (!s) return [['output', T`輸出`, T`未開啟`]]
  if (s.sent) return [['end', T`結果`, (s.sent === 'raw' ? T`原檔直送` : s.sent === 'same' ? T`換成 ${s.to}，每個取樣都相同` : T`換成 ${s.to}，和原檔不同`) + (s.differs.length ? T`，但播放機說收到的不一樣` : ''), T`送到 ${s.name} 為止。它自己做的升頻與音量，Rondo 看不到`], ...rows(s)]
  return [['end', T`結果`, s.exact === true ? T`原樣輸出` : s.exact === false ? T`有調整：${words(s.why || [], CHANGED)}` : T`不確定：不知道${words(s.missing || [], MISSING)}`],
    ...rows(s)]
}
/** 開著時跟著播放更新：一列一列對過去，只換有變的字，有焦點或正要按的那一列還是同一個。 */
function trace() {
  if (held) return
  drawn = JSON.stringify(state.signal)
  const all = steps(), old = new Map([...path.children].map(e => [e.dataset.kind, e])), focus = path.contains(document.activeElement), say = (e, t) => { if (e.textContent !== t) e.textContent = t }
  for (const [k, e] of old) if (!all.some(x => x[0] === k)) { e.remove(); old.delete(k) }
  let at = path.firstElementChild
  for (const [kind, name, text, note] of all) {
    let e = old.get(kind)
    if (!e) {
      const to = !REMOTE && !MINI && SOUND[kind], kids = [h('span'), h('span', {}, h('b'), h('small')), to && icon('right')]
      e = h('li', { 'data-kind': kind, class: kind === 'end' ? 'end' : null }, to ? h('button', { type: 'button', class: 'step', title: T`到設定`, onclick: () => { closePop(); if (nowOpen()) toggleNow(); toRow(to) } }, kids) : h('div', { class: 'step' }, kids))
    }
    old.delete(kind); if (e === at) at = at.nextElementSibling; else path.insertBefore(e, at)
    const [a, b] = e.firstChild.children; say(a, name); say(b.firstChild, text); say(b.lastChild, note || ''); b.lastChild.hidden = !note
  }
  if (path.isConnected) above(el.sig)
  // 有焦點的那一列沒有了，交給下一個能按的，鍵盤才接得下去
  if (focus && !path.contains(document.activeElement)) (path.querySelector('button') || el.sig).focus({ preventScroll: true })
}
function signal(e) {
  e.stopPropagation()
  if (popOpen()) return closePop()
  if (!state.track) return
  // 按下到放開之間不加減列，才不會按到別的
  held = false; path = h('ol', { class: 'path', 'aria-label': T`訊號路徑`, onpointerdown: () => { held = true; for (const t of ['pointerup', 'pointercancel']) addEventListener(t, () => setTimeout(() => { if (held) { held = false; if (path.isConnected) trace() } }), { once: true }) } })
  trace(); panel(el.sig, true, path); path.querySelector('button')?.focus({ preventScroll: true })
}

// ---------- 睡眠定時 ----------
let until = 0
const napLeft = () => { const s = state.sleep; return !s ? null : s.mode === 'time' ? Math.max(0, (until - performance.now()) / 1000) : Math.max(0, (state.dur || 0) - state.pos) + (s.tail || 0) }
function napping() {
  const left = napLeft(), t = left == null ? '' : time(Math.ceil(left)), b = nowEl.querySelector('.sleep')
  if (el.nap.textContent !== t) { el.nap.textContent = t; el.nap.hidden = !t; el.nap.setAttribute('aria-label', T`睡眠定時，剩下 ${t}`) }
  const x = b?.querySelector('span'); if (x && x.textContent !== t) { x.textContent = t; b.classList.toggle('on', !!t) }
}
setInterval(() => { if (state.sleep && !document.hidden) napping() }, 1000)
const nap = e => {
  const s = state.sleep, set = (t, mode, minutes) => [(s && s.mode === mode && mode !== 'time' ? '● ' : '') + t, () => act('sleep', { mode, minutes })], b = e.currentTarget
  menu({ preventDefault: () => e.preventDefault(), stopPropagation: () => e.stopPropagation(), target: b }, [s && [T`取消定時`, () => act('sleep', { mode: 'off' })], ...[15, 30, 45, 60, 90].map(m => set(T`${m} 分鐘`, 'time', m)), set(T`播完這首`, 'track'), set(T`播完這張`, 'album'), !REMOTE && state.far && [(state.far.rest ? '● ' : '') + T`到時讓 ${state.far.name} 待機`, () => act('output', { rest: !state.far.rest })]])
}

let shown
function paint() {
  const t = state.track, id = t?.id
  far.follow(state)
  if (id !== shown) {
    shown = id
    el.now.replaceChildren(...(t ? [h('button', { type: 'button', class: 'open', 'aria-label': T`播放畫面`, title: T`播放畫面`, onclick: MINI ? () => resize(false) : toggleNow }, cover(t)), h('div', {}, h('a', { class: 't', lang: 'ja', href: '#/album/' + t.album_id }, t.title), whole(h('span', { class: 'who' }, people(t.credits, 'artist')))), heart(t)] : []))
    document.title = t ? `${t.title} - Rondo` : 'Rondo'
    document.querySelectorAll('.row.on').forEach(x => { x.classList.remove('on'); x.querySelector('.num')?.removeAttribute('aria-current') })
    document.querySelectorAll(`.row[data-track="${id}"]`).forEach(x => { x.classList.add('on'); x.querySelector('.num')?.setAttribute('aria-current', 'true') })
    air.ofTrack(t?.cover); wave.of(id)
    if (!nowEl.hidden) drawNow()
    onTrack()
  }
  // 別台裝置改了正在播的這首；自己按的還在送時，收到的可能是舊的
  const love = t && !loving() && $('bar').querySelector('.heart')?.getAttribute('aria-pressed'); if (love && love !== String(!!t.liked)) hearts(id, !!t.liked)
  const label = state.playing ? T`暫停` : T`播放`
  if (el.pp.title !== label || !el.pp.dataset.set) { el.pp.dataset.set = 1; el.pp.replaceChildren(icon(state.playing ? 'pause' : 'play')); el.pp.setAttribute('aria-label', label); el.pp.title = label }
  el.repeat.setAttribute('aria-pressed', String(state.repeat !== 'off')); const rl = { off: T`重複`, all: T`重複全部`, one: T`重複這首` }[state.repeat]; el.repeat.title = rl; el.repeat.setAttribute('aria-label', rl); el.repeat.classList.toggle('one', state.repeat === 'one')
  el.sig.textContent = t ? fmt(t) : ''; el.sig.classList.toggle('pure', state.signal?.exact === true)
  // 開著的時候換歌或換設定，內容跟著變
  if (path?.isConnected && !$('pop').hidden && drawn !== JSON.stringify(state.signal)) trace()
  el.vol.disabled = !!state.fixed || !far.loud(state); el.vol.title = state.fixed ? T`這個裝置固定在 100%` : far.loud(state) ? '' : far.quiet(state)
  level()
  napping(); position()
  if (!beating) beat()
}
function position() {
  // 畫面上真的有差才更新；一直重畫會讓播放中的閒置 CPU 變高
  const say = (e, t) => { if (e.textContent !== t) e.textContent = t }
  say(el.b, time(state.dur || state.track?.dur))
  if (dragging) return
  say(el.a, time(state.pos))
  const v = String(state.dur ? Math.round(state.pos / state.dur * 1000) : 0)
  if (el.seek.value !== v || !el.track.style.length) { el.seek.value = v; fill(el.seek, el.track) }
}
// 伺服器一秒回報一次，中間自己補上，進度條和歌詞才平順
let tick = performance.now(), beats = 0, beating = false
/** 看得到歌詞時才走得細；沒在播就停下，`paint` 會再叫醒。 */
function beat() {
  const n = performance.now(), d = (n - tick) / 1000, fine = words && !nowEl.hidden; tick = n
  if (!(beating = !!state.playing)) return
  setTimeout(beat, fine ? 80 : 480)
  if (document.hidden) return
  state.pos = Math.min(state.pos + d, state.dur || Infinity)
  if (!fine || ++beats % 6 === 0) position()
  sing()
}

// ---------- 佇列 ----------
export function toggleQueue() { queueEl.hidden = !queueEl.hidden; document.body.classList.toggle('queued', !queueEl.hidden); el.q.setAttribute('aria-expanded', String(!queueEl.hidden)); if (!queueEl.hidden) drawQueue(true) }
export async function clearQueue() { if (await act('clear')) toast(T`已清空佇列`, [T`復原`, () => act('undo')]) }
let back = null, late = false
/** 連著的手機；有才顯示移轉的按鈕。 */
let phones = []
const places = async e => {
  const at = anchor(e), more = phones.some(p => p.count > 0) ? await far.others() : []
  menu(at, phones.flatMap(p => [state.count > 0 && [T`移到 ${p.name}`, () => send('computer', p.id)], ...(p.count > 0 ? [[T`從 ${p.name} 移來`, () => send(p.id, 'computer')], ...more.map(d => [T`從 ${p.name} 移到 ${d.description}`, () => send(p.id, 'computer', d.name)])] : [])]))
}
const send = (from, to, output) => post('/api/zones/move', { from, to, output })
async function drawQueue(jump) {
  if (queueEl.hidden) return
  // 正在拖曳時先不重畫，放開之後再說
  if (sorting() || hook.moving?.()) { if (!late) { late = true; addEventListener('pointerup', () => setTimeout(() => { late = false; drawQueue() }, 60), { once: true }) } return }
  const [q, zones] = await Promise.all([get('/api/queue').catch(() => null), REMOTE ? [] : get('/api/zones').catch(() => [])]); if (!q) return
  phones = zones.filter(z => z.kind === 'phone' && z.online && z.play)
  const top = queueEl.scrollTop
  queueEl.replaceChildren(h('header', {}, h('h2', {}, T`佇列`), h('span', {}, T`${state.count} 首`), state.count > 0 && h('button', { type: 'button', onclick: clearQueue }, T`清空`), state.undo && ibtn('undo', T`復原`, () => act('undo')), !REMOTE && ibtn('more', T`更多`, e => menu(e, [state.count > 0 && [T`加到播放清單`, () => addTo({ queue: true })], [T`切換佇列`, () => switcher(e)]])), hook.queue?.(), phones.some(p => p.count > 0 || state.count > 0) && ibtn('out', T`播放位置`, places, { class: 'auto' }), REMOTE ? ibtn('down', T`關閉`, toggleQueue) : ibtn('radio', T`佇列播完後自動接電台`, () => act('auto', { on: !state.auto }), { 'aria-pressed': String(!!state.auto), class: 'auto' })),
    ...(state.radio ? [h('div', { class: 'tuned' }, icon('radio'), h('span', { lang: 'ja' }, state.radio.title), ibtn('x', T`停止電台`, () => act('radio_off')))] : []),
    ...q.tracks.map((t, n) => { const i = q.start + n
      return h('div', { class: 'qi' + (i < state.index ? ' past' : i === state.index ? ' on' : ''), 'data-n': String(i), 'data-id': String(t.id), onkeydown: REMOTE ? null : e => keyMove(e, i, t.id), oncontextmenu: e => REMOTE || menu(e, songMenu(t)) }, cover(t), h('button', { class: 'body', type: 'button', 'aria-current': i === state.index ? 'true' : null, onclick: () => act('goto', { index: i, id: t.id }) }, h('div', { class: 't', lang: 'ja' }, t.title)), hook.grip?.(t, i), ibtn('x', T`移除`, () => act('remove', { index: i, id: t.id }), { class: 'x' }), whole(h('div', { class: 'by', lang: 'ja' }, t.credits?.some(c => c.role === 'artist') ? people(t.credits, 'artist') : t.artist)), why(t.why)) }))
  queueEl.scrollTop = top; if (back !== null) { queueEl.querySelector(`[data-n="${Math.min(back, state.count - 1)}"] .body`)?.focus(); back = null }
  if (jump) queueEl.querySelector('.on')?.scrollIntoView({ block: 'center' })
}

/** Alt 加上下鍵移動，Delete 移除。 */
function keyMove(e, i, id) {
  const d = e.altKey && { ArrowUp: -1, ArrowDown: 1 }[e.key]
  if (d && i + d >= 0 && i + d < state.count) { back = i + d; act('move', { index: i, id, to: d < 0 ? i - 1 : i + 2 }) } else if (e.key === 'Delete') { back = i; act('remove', { index: i, id }) } else return
  e.preventDefault(); e.stopPropagation()
}

// ---------- 全螢幕播放畫面 ----------
let words = null, watch = null, credit = null, line = -1, touched = -Infinity, shift = 0
const both = () => nowEl.classList.toggle('one', pref('lyricsBoth', '1') === '0')
/** 重新標示並捲到唱到的那一行。 */
const again = () => { nowEl.querySelector('.words .on')?.classList.remove('on'); line = -2; touched = -Infinity; sing() }
/** 歌詞比歌聲早或晚時微調，每首歌記住。 */
function tune(from, id) {
  const show = h('output', { 'aria-live': 'polite' }), say = () => { show.textContent = T`${shift > 0 ? '+' : shift < 0 ? '−' : ''}${Math.abs(shift).toFixed(1)} 秒` }
  let t; const by = d => { shift = Math.max(-60, Math.min(60, Math.round((shift + d) * 10) / 10)); say(); again(); clearTimeout(t); t = setTimeout(() => post(`/api/lyrics/${id}/shift`, { to: shift }), 300) }
  const b = (d, name) => h('button', { type: 'button', class: 'btn small', 'aria-label': name, onclick: () => by(d) }, d > 0 ? '+' + d : '−' + -d)
  say(); panel(from, false, h('div', { class: 'nudge' }, b(-.5, T`提早 0.5 秒`), b(-.1, T`提早 0.1 秒`), show, b(.1, T`延後 0.1 秒`), b(.5, T`延後 0.5 秒`)))
}
export const nowOpen = () => !nowEl.hidden
export async function toggleNow() {
  if (nowEl.hidden) { if (!state.track) return; nowEl.hidden = false; document.body.classList.add('playing'); nowEl.classList.add('silent'); air.ofStage(true); drawNow(); nowEl.focus() }
  else { nowEl.hidden = true; document.body.classList.remove('playing'); air.ofStage(false); watch?.off(); credit?.off(); watch = credit = words = null; if (full) toggleFull() }
}
let full = false
export async function toggleFull() {
  full = !full
  if (REMOTE) { try { await (full ? document.documentElement.requestFullscreen() : document.exitFullscreen()) } catch { full = false } return }
  // 在自己的視窗裡由外殼放大；一般瀏覽器用網頁的全螢幕
  const r = await fetch('/api/window', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ full }) }).catch(() => null)
  if (r?.ok) return
  try { await (full ? document.documentElement.requestFullscreen() : document.exitFullscreen()) } catch { full = false }
}
document.addEventListener('fullscreenchange', () => { full = !!document.fullscreenElement })
// 全螢幕看歌詞時，滑鼠停著不動就藏起指標
let still
addEventListener('mousemove', () => { document.body.classList.remove('still'); clearTimeout(still); if (full && !nowEl.hidden) still = setTimeout(() => document.body.classList.toggle('still', full && !nowEl.hidden), 3000) }, { passive: true })

function drawNow() {
  const t = state.track
  watch?.off(); credit?.off(); words = null; line = -1
  if (!t) return void toggleNow()
  const text = h('div', { class: 'words', lang: 'ja' }), staff = h('dl', { class: 'staff' })
  /** 作者：標籤沒有寫的用線上補的。 */
  const makers = more => {
    staff.replaceChildren(...['composer', 'lyricist', 'arranger'].flatMap(r => {
      const own = t.credits.filter(c => c.role === r), add = own.length ? null : more.find(x => x.role === r)
      return own.length || add ? [h('dt', {}, ROLE[r]), h('dd', { class: 'who' }, add ? found(add.people) : own.map((p, i) => [i ? T`、` : '', plink(p.id, p.name)]))] : []
    }))
    staff.hidden = !staff.children.length
  }
  makers([])
  text.addEventListener('wheel', () => touched = performance.now(), { passive: true }); text.addEventListener('touchmove', () => touched = performance.now(), { passive: true })
  const lead = h('div', { class: 'lead' }, cover(t, 'l'), h('div', { class: 'about' }, h('h1', { lang: 'ja' }, t.title), h('div', { class: 'who' }, people(t.credits, 'artist')), h('a', { class: 'from', lang: 'ja', href: '#/album/' + t.album_id }, t.album),
    staff))
  shelf.stage(lead, t)
  // 歌詞通常馬上就到：等一下再出現，封面才不會先在中間、再跳到旁邊
  nowEl.classList.add('wait')
  const flip = ibtn('words', T`歌詞`, () => { nowEl.classList.toggle('sing'); again() }, { class: 'flip' })
  const more = ibtn('more', T`更多`, e => menu(e, [[T`開始電台`, () => act('radio', { track: t.id })], ...(hook.more?.({ ids: [t.id] }) || []), ...listItems({ ids: [t.id] }, 'track', t.id), desk.mini && [T`迷你播放器`, () => resize(true)], text.querySelector('small') && [pref('lyricsBoth', '1') === '0' ? T`顯示對照` : T`隱藏對照`, () => { keep('lyricsBoth', pref('lyricsBoth', '1') === '0' ? '1' : '0'); both(); again() }], !REMOTE && words && [T`歌詞時間`, () => setTimeout(() => tune(more, t.id))], !REMOTE && [T`更正歌詞`, () => match('lyrics', t.id, t.title, `${t.title} ${t.artist}`)], where({ track: t.id }), others(t)]))
  nowEl.replaceChildren(h('div', { class: 'top' }, ibtn('down', T`關閉播放畫面`, toggleNow), hook.badge?.() || h('span'), ibtn('out', T`輸出裝置`, outputs), ibtn('moon', T`睡眠定時`, nap, { class: 'sleep' }), flip, more, (!REMOTE || document.fullscreenEnabled) && ibtn('full', T`全螢幕`, toggleFull, { class: 'fs' })),
    h('div', { class: 'stage' }, lead, text))
  nowEl.querySelector('.sleep').append(h('span')); napping()
  live('/api/ext/song/' + t.id, v => makers(v.fill)).then(w => { if (state.track?.id === t.id && !nowEl.hidden) { credit?.off(); credit = w } else w.off() })
  live(`/api/ext/lyrics/${t.id}`, v => {
    words = v.lines || null; line = -1; shift = v.shift || 0; both()
    nowEl.classList.toggle('silent', !v.lines && !v.plain); text.classList.toggle('synced', !!v.lines)
    text.replaceChildren(...(v.lines ? v.lines.map(([at, x, ...subs]) => h('button', { type: 'button', onclick: () => { touched = -Infinity; act('seek', { to: Math.max(0, at + shift) }) } }, x || '♪', subs.map(m => h('small', {}, m)))) : v.plain ? [h('p', {}, v.plain)] : []))
    shelf.verse(text); text.scrollTop = 0; sing()
  }).then(w => { if (state.track?.id === t.id) nowEl.classList.remove('wait'); if (state.track?.id === t.id && !nowEl.hidden) watch = w; else w.off() })
}
/** 標出唱到的那一行；使用者自己捲動後，先不搶回來。 */
function sing() {
  if (!words || nowEl.hidden) return
  let i = -1
  while (i + 1 < words.length && words[i + 1][0] + shift <= state.pos + .15) i++
  if (i === line) return
  const far = Math.max(0, i)
  const box = nowEl.querySelector('.words'); if (!box) return
  const last = box.children[line]; last?.classList.remove('on'); last?.removeAttribute('aria-current'); line = i
  // 離目前這行越遠越淡
  ;[...box.children].forEach((x, k) => { const d = String(Math.min(6, Math.abs(k - far))); if (x.dataset.d !== d) { x.dataset.d = d; x.style.setProperty('--d', d) } })
  const e = box.children[far]; if (i >= 0) { e.classList.add('on'); e.setAttribute('aria-current', 'true') }
  const behavior = matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'
  if (performance.now() - touched > 4000 && !shelf.follow(box, e, behavior)) box.scrollTo({ top: e.offsetTop - box.clientHeight * .42, behavior })
}

// ---------- 即時連線 ----------
/** 等電腦回應之後才開選單：先記住是哪個按鈕。 */
const anchor = e => ({ preventDefault() {}, stopPropagation: () => e.stopPropagation(), target: e.currentTarget, clientX: e.clientX, clientY: e.clientY })
async function outputs(e) {
  const at = anchor(e)
  e.stopPropagation()
  if (shut(e.currentTarget)) return
  if (hook.outputs) return hook.outputs(at)
  const list = async () => { const r = await get('/api/outputs'); menu(at, [...r.devices.map(d => far.item(d, r, d.name === 'auto' ? T`系統預設` : d.description)), far.more?.()]); far.listing(at.target, list) }
  try { await list() } catch (x) { toast(failure(x)) }
}

/** 手機每幾秒回報一次，連著的有變才重畫。 */
async function near() {
  if (queueEl.hidden || near.busy) return
  near.busy = true
  const z = (await get('/api/zones').catch(() => [])).filter(z => z.kind === 'phone' && z.online && z.play), key = l => l.map(p => [p.id, p.name, p.count > 0]).join()
  near.busy = false; if (key(z) !== key(phones)) drawQueue()
}
let slow = false, lastErr, radio, ws, onRemote = () => {}
export const whenPaired = f => { onRemote = f }
let onLoud = () => {}
export const whenLoud = f => { onLoud = f }
/** 處理一則狀態更新；手機自己播放時也從這裡進來。 */
export function feed(m) {
  if (m.type === 'state') { state = m.state; tick = performance.now(); if (state.sleep) until = tick + state.sleep.left * 1000; paint(); sing(); const tuned = `${state.auto}|${state.radio?.title}`; if (m.queue || tuned !== radio) drawQueue(); radio = tuned; if (state.error && state.error !== lastErr && !state.far?.blocked && state.far?.why !== 'folder') toast(T`無法播放：${T.said(state.error)}`); lastErr = state.error; if (state.slow && !slow && !state.far?.blocked && state.far?.why !== 'folder') toast(state.far ? T`${state.far.name} 還沒開始播，正在等它` : T`這首還讀不到。硬碟或網路磁碟可能正在醒來，讀到了就會開始播`); slow = state.slow }
  else if (m.type === 'pos') { state.pos = m.pos; state.dur = m.dur; tick = performance.now(); position(); sing() }
  else if (m.type === 'scan') onScan(m)
  else if (m.type === 'ext') onExt(m)
  else if (m.type === 'loudness') onLoud(m)
  else if (m.type === 'wave') wave.ready(m.id)
  else if (m.type === 'pl') onLists()
  else if (m.type === 'played') onPlayed()
  else if (m.type === 'library') { onLibrary(); dispatchEvent(new Event('rondo:library')) }
  else if (m.type === 'update') onUpdate(m)
  else if (m.type === 'notice') dispatchEvent(new Event('rondo:notice'))
  else if (m.type === 'outputs') far.found().catch(() => {})
  else if (m.type === 'remote') onRemote()
  else if (m.type === 'zones' && !REMOTE) near()
}
function connect() {
  const me = ws = new WebSocket(`${location.origin.replace('http', 'ws')}/ws`)
  ws.onmessage = e => { const m = JSON.parse(e.data); if (!hook.hear?.(m)) feed(m) }
  // 斷線期間可能有變動，也可能是還原備份後重新啟動
  ws.onopen = () => { if (lost) onLibrary(); lost = false; dispatchEvent(new Event('rondo:back')) }
  ws.onclose = () => {
    if (me !== ws) return
    lost = true
    if (!hook.gone?.()) { state.playing = false; paint() }
    setTimeout(() => { if (me === ws) connect() }, 1500)
    // 被撤銷時會回到配對畫面
    if (REMOTE) get('/api/outputs').catch(() => {})
  }
}
