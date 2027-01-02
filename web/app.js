// 換頁、搜尋、鍵盤。
import { $, h, icon, main, REMOTE, toast, notice, failure, popOpen, closePop, dialog, settle, listOf, act, get, post, typed, ibtn, memo, MAC, MINI, resize, hook } from './ui.js'
import { empty } from './items.js'
import { dropLive } from './match.js'
import * as air from './air.js'
import * as shelf from './shelf.js'
import * as player from './player.js'
import { pages, stale } from './pages.js'
import { isSmart } from './playlist.js'
import { picking, clearPicks, pickAll } from './playlist-pick.js'
import { onUpdate, startUpdate } from './update.js'
import { begin, whileScanning } from './welcome.js'
import { isPicking, stopPicking } from './edit.js'
import { palette } from './palette.js'

// ---------- 換頁 ----------
const HOME = '#/home', visits = new Map()
let here = '', at = 0, last = 0, turn = 0, popped = false, failed = false, heavy = 0
/** 每一次造訪都有自己的號碼，記在瀏覽紀錄裡：同一頁新開的從頭開始，返回的才還原。 */
function visit() {
  const n = history.state?.n; if (n) { last = Math.max(last, n); return n }
  history.replaceState({ n: ++last }, ''); return last
}
/** 記住焦點在哪裡，返回或重新整理這一頁時放回去。 */
function mark() {
  const e = document.activeElement
  return main.contains(e) && e !== main ? { row: e.closest('[data-track]')?.dataset.track, href: e.getAttribute('href'), label: e.getAttribute('aria-label') } : null
}
function aim(m) {
  const box = m?.row ? main.querySelector(`[data-track="${m.row}"]`) : main, by = (k, v) => v && box?.querySelector(`[${k}="${CSS.escape(v)}"]:not([aria-hidden=true])`)
  return m && (by('href', m.href) || by('aria-label', m.label))
}
async function route() {
  const now = ++turn, hash = location.hash.length > 2 ? location.hash : HOME, [name, arg] = hash.slice(2).split(/\/(.*)/s), n = visit()
  if (at && at !== n) Object.assign(visits.get(at), { top: main.scrollTop, at: mark() })
  if (!visits.has(n)) visits.set(n, { memo: {} })
  memo.now = visits.get(n).memo
  document.querySelectorAll('#nav a, #top a').forEach(a => a.getAttribute('href') === '#/' + (['list', 'tag', 'rule', 'import'].includes(name) ? 'lists' : name === 'stats' ? 'recent' : ['folders', 'works', 'missing'].includes(name) ? 'albums' : name) ? a.setAttribute('aria-current', 'page') : a.removeAttribute('aria-current'))
  if (name !== 'search' && document.activeElement !== $('search')) $('search').value = ''
  if (player.nowOpen() && here && here !== hash) player.toggleNow()
  dropLive()
  closePop(); clearPicks()
  if (here && here !== hash) stopPicking()
  // 讀得慢時才出現，平常看不到
  const slow = setTimeout(() => { if (now === turn) main.setAttribute('aria-busy', 'true') }, 350)
  let view, bad = false
  try { view = await (Object.hasOwn(pages, name) ? pages[name] : pages.home)(arg) } catch (e) { bad = true; view = [h('div', { class: 'empty' }, h('p', { role: 'alert' }, failure(e)), h('button', { class: 'btn', type: 'button', onclick: go }, T`重試`))] }
  await shelf.dress(name, view)
  clearTimeout(slow)
  if (now !== turn) return
  main.removeAttribute('aria-busy')
  const same = at === n, first = !here, old = same ? { top: main.scrollTop, at: mark() } : popped ? visits.get(n) : null
  here = hash; at = n; popped = false; failed = bad
  const up = document.querySelector('.tail .back'); if (up) up.disabled = n < 2
  const from = performance.now()
  main.replaceChildren(...view.flat(9).filter(Boolean))
  air.ofPage(view.air)
  settle()
  main.scrollTop = old?.top || 0; heavy = performance.now() - from
  main.setAttribute('aria-label', main.querySelector('h1')?.textContent || document.querySelector('#nav [aria-current]')?.textContent || T`內容`)
  // 原本的焦點跟著舊畫面不見了：放回原處，或交給新的一頁，鍵盤與螢幕閱讀器才接得上
  const lost = () => document.activeElement === document.body || document.activeElement === main
  if (first || !lost()) return
  const back = aim(old?.at); (back || main).focus({ preventScroll: true })
  // 曲目的內容晚一點才到
  if (old?.at && !back) setTimeout(() => { if (now === turn && lost()) aim(old.at)?.focus({ preventScroll: true }) }, 400)
}
const go = () => route().catch(e => toast(failure(e)))
// 點連結、用選單前往都是新的一次；返回與前進的才有號碼
addEventListener('popstate', e => { popped = !!e.state?.n })
addEventListener('click', e => {
  const a = e.target.closest?.('a[href^="#"]'); if (!a) return
  if (MINI) { e.preventDefault(); resize(false); return }
  // 播放畫面底下就是這一頁時，網址不會變，直接關掉播放畫面
  if (player.nowOpen() && (a.getAttribute('href') === location.hash || (!location.hash && a.getAttribute('href') === HOME))) player.toggleNow()
}, true)
if (!MINI) addEventListener('hashchange', go)
for (const t of ['rondo:reload', 'rondo:lang']) addEventListener(t, go)
addEventListener('rondo:changed', () => { stale(); go() })
// 找到新的播放機、加了一台：設定裡的清單跟著變
addEventListener('rondo:outputs', () => { if (here === '#/settings/play' && !popOpen() && !document.querySelector('dialog[open]') && !document.activeElement?.matches('input[type=text]')) go() })
/** 音樂庫自己更新了：重讀這一頁，留在原位。正在輸入、開著選單或對話框時先等一等。 */
let waiting
function onLibrary() {
  stale(); clearTimeout(waiting)
  const at = document.activeElement
  if (!/^#\/(home|albums|album|people|person|crew|works|work|missing|tracks|search|settings|backup|edits|lists|list|tag|liked|recent|tidy|folders|muted)\b/.test(here)) return
  if (isPicking() || picking() || popOpen() || hook.moving?.() || document.querySelector('dialog[open]') || at?.matches('input, textarea')) { waiting = setTimeout(onLibrary, 2000); return }
  const href = main.contains(at) && at.getAttribute('href')
  route().then(() => href && [...main.querySelectorAll('[data-focus]')].find(e => e.getAttribute('href') === href)?.focus({ preventScroll: true })).catch(() => {})
}
// 重新連上時，把沒讀到的那一頁讀回來
addEventListener('rondo:back', () => { if (failed) go() })
addEventListener('rondo:keys', () => keys())

// 排一頁要很久的電腦等久一點，打得快時才不會每個字都排一次、跟不上手
let typing
typed($('search'), () => {
  clearTimeout(typing); const q = $('search').value.trim()
  typing = setTimeout(() => { if (!q) { if (here.startsWith('#/search')) location.hash = HOME; return }
    const u = '#/search/' + encodeURIComponent(q)
    if (here.startsWith('#/search')) { history.replaceState(history.state, '', u); go() } else location.hash = u }, REMOTE ? 180 : heavy > 25 ? 80 : 40)
})

// ---------- 掃描 ----------
const STAGE = T.words({ list: '尋找音樂檔', tags: '讀取標籤', index: '建立索引', covers: '整理封面' })
let wasScanning = false
function scanned({ error, result: r }) {
  if (error) return T`掃描失敗：${T.said(error)}`
  if (!r?.total && !r?.lost && !r?.removed) return T`資料夾裡沒有找到音樂`
  return [T`掃描完成，新增或更新 ${r.added} 首`, r.removed && T`移除 ${r.removed} 首|掃描`, r.errors && T`${r.errors} 個檔案讀不到`, r.lost && T`${r.lost} 個資料夾讀不到，裡面的歌先保留`].filter(Boolean).join(T`，`)
}
let scan = {}
const progress = () => { const s = scan; if (s.running) $('scan').replaceChildren(STAGE[s.stage] || '', s.total ? ` ${s.done} / ${s.total}` : '', h('i', { style: `--p:${s.total ? s.done / s.total * 100 : 0}%` })) }
addEventListener('rondo:lang', progress)
function onScan(s) {
  scan = s; $('scan').hidden = !s.running; progress()
  whileScanning(s, stale, go)
  if (wasScanning && !s.running) {
    notice(scanned(s))
    stale()
    if (/^#\/((home|albums|people|tracks|settings)?$|(lists|list|tag)\b)/.test(here)) go()
  }
  wasScanning = s.running
}

// ---------- 鍵盤 ----------
// Mac 的 ⌘← 是上一頁、Ctrl ← 是切換桌面，都不能搶，改用 Shift
const K = MAC ? 'Shift' : 'Ctrl'
const KEYS = T.words([['空白鍵', '播放、暫停'], [`${K} ←　${K} →`, '上一首、下一首'], ['←　→', '倒退、快轉 5 秒'], [`${K} ↑　${K} ↓`, '音量'], ['L', '最愛|一首'], ['F', '播放畫面'], ...(MAC ? [] : [['F11', '全螢幕']]), ['Q', '佇列'],
  ...(REMOTE ? [] : [[MAC ? '⌘ K' : 'Ctrl K', '搜尋並執行']]), ...(MAC ? [] : [['Ctrl Z', '復原佇列']]), ...(REMOTE ? [] : [[MAC ? '⌥ ↑　⌥ ↓' : 'Alt ↑　Alt ↓', '移動清單或佇列裡的歌']]), ['/', '搜尋'],
  ['↑ ↓ ← →', '在清單裡移動'], ['Enter', '開啟、播放'], [MAC ? '⌘ ←' : 'Alt ←', '上一頁'], ['Esc', '關閉'], ['?', '鍵盤快速鍵']])
async function keys() {
  const d = REMOTE ? {} : await get('/api/desk').catch(() => ({})), all = d.hot && d.keys ? [[T`Ctrl Alt 空白鍵`, T`播放、暫停（在其他程式中）`], ['Ctrl Alt ←　→', T`上一首、下一首（在其他程式中）`], ['Ctrl Alt ↑　↓', T`音量（在其他程式中）`]] : []
  dialog(T`鍵盤快速鍵`, h('dl', { class: 'keys' }, [...KEYS, ...all].map(([k, t]) => [h('dt', {}, k), h('dd', {}, t)])))
}

/** 左右鍵在同一組裡移動，上下鍵跳到下一組。 */
const GROUP = '.strip, .mosaic, .bubbles, .boards'
/** 方向鍵在清單的項目之間移動；不在清單裡時回傳 false。 */
function walk(key, from) {
  const v = listOf(from)
  if (v?.walk) { if (v.walk(key, from)) return true }
  else if (v) {
    const step = { ArrowLeft: v.cols > 1 && -1, ArrowRight: v.cols > 1 && 1, ArrowUp: -v.cols, ArrowDown: v.cols }[key], i = +from.closest('[data-i]')?.dataset.i
    if (!step || Number.isNaN(i)) return false
    const to = i + step
    if (to >= 0 && to < v.count) { v.focus(to); return true }
    if (Math.abs(step) === 1 && v.cols > 1) return true
  }
  // 清單之外：往上下移到下一個可以選的項目
  if (key !== 'ArrowUp' && key !== 'ArrowDown' && !from.closest(GROUP)) return false
  const all = [...main.querySelectorAll('[data-focus]')], i = all.indexOf(from), d = key === 'ArrowUp' || key === 'ArrowLeft' ? -1 : 1
  let next = i < 0 ? all.find(e => e.getBoundingClientRect().top >= main.getBoundingClientRect().top + (parseFloat(getComputedStyle(main).scrollPaddingTop) || 0)) : all[i + d]
  const strip = i >= 0 && from.closest(GROUP)
  if (strip && (key === 'ArrowUp' || key === 'ArrowDown')) { let j = i; while (all[j] && all[j].closest(GROUP) === strip) j += d; next = all[j] }
  if (!next) return false
  next.focus({ preventScroll: true }); (next.closest('.card, .row, .human, li') || next).scrollIntoView({ block: 'nearest', inline: 'nearest' })
  return true
}
addEventListener('keydown', e => {
  if (document.querySelector('dialog[open]')) return
  const t = e.target, typingIn = t.matches('input:not([type=range]):not([type=checkbox]), select, textarea')
  if (e.key === 'Escape') { if (popOpen()) closePop(); else if (picking()) clearPicks(); else if (isPicking()) stopPicking(); else if (t === $('search')) t.blur(); else if (player.nowOpen()) player.toggleNow(); return }
  if (e.key === 'F11' && !MINI) { e.preventDefault(); player.toggleFull(); return }
  if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k' && !REMOTE && !MINI) { e.preventDefault(); palette(); return }
  if (typingIn) { if (e.key === 'ArrowDown' && t === $('search')) { e.preventDefault(); walk('ArrowDown', main) } return }
  const arrow = e.key.startsWith('Arrow'), ctrl = MAC ? e.shiftKey && arrow : e.ctrlKey || e.metaKey, done = f => { e.preventDefault(); f() }
  if (MAC && e.metaKey && !e.ctrlKey && !e.altKey && e.key === 'a' && picking()) return done(pickAll)
  if (e.altKey || (MAC && (e.metaKey || e.ctrlKey))) return
  if (ctrl) {
    if (e.key === 'a' && picking()) return done(pickAll)
    if (e.key === 'z' && player.state.undo) return done(() => act('undo'))
    const f = { ArrowLeft: () => act('prev'), ArrowRight: () => act('next'), ArrowUp: () => player.volumeBy(5), ArrowDown: () => player.volumeBy(-5) }[e.key]
    if (f) done(f)
    return
  }
  if (arrow) {
    if (t.matches('input[type=range]') || t.closest('.kind') && !t.closest('[data-focus]')) return
    if (!player.nowOpen() && walk(e.key, t)) e.preventDefault()
    else if (e.key === 'ArrowLeft') done(() => player.seekBy(-5))
    else if (e.key === 'ArrowRight') done(() => player.seekBy(5))
    return
  }
  if (MINI && e.key !== ' ' && e.key.toLowerCase() !== 'l') return
  if (e.key === '/') done(() => { $('search').focus(); $('search').select() })
  else if (e.key === '?') done(keys)
  else if (e.key === ' ') { if (!t.closest('button, a, input:not([type=range]), dialog')) done(() => act('toggle')) }
  else if (!e.repeat) { const f = { l: player.likeNow, f: player.toggleNow, q: player.toggleQueue }[e.key.toLowerCase()]; if (f) done(f) }
})

document.querySelector('.find').prepend(icon('find')); document.querySelector('.set')?.append(icon('set'))
// 桌面視窗沒有瀏覽器的返回鈕；手機與瀏覽器自己有
const back = !REMOTE && !MINI && ibtn('left', () => T`返回`, () => history.back(), { class: 'back' })
if (back) document.querySelector('.tail').prepend(back)
// 清單或標籤變了；智慧清單在換歌時也會變。正在選取或開著選單時先不動
const onLists = () => { if (/^#\/(lists|list|tag)\b/.test(here)) { if (picking() || popOpen() || hook.moving?.() || document.querySelector('dialog[open]')) onLibrary(); else go() } }
document.body.classList.toggle('mini', MINI)
await begin()
player.start({ onScan, onLists, onUpdate, onLibrary, onPlayed: stale, onTrack: () => { stale(false); if (isSmart() && !picking() && !popOpen()) go() } })
// 還原失敗、備份失敗、背景工作出錯：視窗沒開著時發生的，打開後也要看得到
let faults = null
async function notices() {
  const r = await get('/api/notices')
  if (faults !== null && r.faults > faults) notice(T`Rondo 有一件背景工作出錯，已經接著做其他的。詳細在問題報告裡`)
  faults = r.faults
  if (!r.list.length || document.querySelector('dialog[open]')) return
  const back = r.lost && h('button', { class: 'btn main', type: 'button', onclick: async () => { back.disabled = true; if (await post('/api/backup/restore', { path: r.lost })) { d.close(); location.hash = '#/settings' } else back.disabled = false } }, T`重新啟動並還原`)
  const d = dialog(T`請留意`, ...r.list.map(t => h('p', {}, T.said(t))), h('footer', {}, back, h('button', { class: back ? 'btn' : 'btn main', type: 'button', onclick: () => { post('/api/notices', {}); d.close() } }, T`知道了`)))
}
if (!REMOTE && !MINI) for (const t of ['rondo:back', 'rondo:notice']) addEventListener(t, () => notices().catch(() => {}))
if (!REMOTE && !MINI) startUpdate().catch(e => toast(failure(e)))
if (!MINI) go()
