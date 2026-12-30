// 書架外觀：專輯排成書背，抽出來才看到封面；標題直排。只有外觀是「書架」時才會用到這裡的畫面。
import { h, ibtn, icon, act, get, main, menu, virtual, keep, REMOTE, SLIM } from './ui.js'
import { cover, albumMenu, tabs, by } from './items.js'
import { isChosen } from './edit.js'
import { onGround } from './air.js'

export const on = () => document.documentElement.dataset.look === 'shelf'

const plain = () => 'plain' in document.documentElement.dataset
const saved = look => { try { return localStorage.getItem('plain-' + look) === '1' } catch { return false } }
/** 只換樣式，不重讀也不碰播放。 */
function wear(look, flat) {
  window.rondoLook(look, flat); onGround()
  if (look === 'shelf') load()
  // 視窗下次開啟時，底色要和外觀一樣
  if (!REMOTE) fetch('/api/window', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ look, plain: flat }) }).catch(() => {})
}
const row = (name, box) => { box.setAttribute('role', 'group'); box.setAttribute('aria-label', name); return box }
/** 設定裡的兩列：風格，以及這個風格的背景。 */
export function lookPick() {
  const ground = h('div', {}), draw = () => ground.replaceChildren(row(T`背景`, tabs([['', on() ? T`淺灰藍` : T`封面色彩`], ['1', on() ? T`純白` : T`純黑`]], plain() ? '1' : '', v => { const look = on() ? 'shelf' : 'night'; keep('plain-' + look, v); wear(look, !!v) })))
  draw()
  return [['風格', row(T`風格`, tabs([['night', T`夜場`], ['shelf', T`書架`]], on() ? 'shelf' : 'night', v => { keep('look', v); wear(v, saved(v)); draw() }))], ['背景', ground]]
}

// ---------- 顏色 ----------
const rgb = s => [0, 2, 4].map(i => parseInt(s.slice(i, i + 2), 16))
const linear = v => (v /= 255) <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4
const light = c => .2126 * linear(c[0]) + .7152 * linear(c[1]) + .0722 * linear(c[2])
export const contrast = (a, b) => { const [x, y] = [light(a), light(b)].sort((p, q) => q - p); return (x + .05) / (y + .05) }
const mix = (a, b, t) => a.map((v, i) => Math.round(v + (b[i] - v) * t))
/** 往黑或白調，直到亮度落在範圍內。 */
const shade = (c, low, high) => { const to = light(c) > high ? [0, 0, 0] : [255, 255, 255]; for (let t = 0; t <= 1; t += .04) { const x = mix(c, to, t); if (light(x) >= low && light(x) <= high) return x } return mix(c, to, .5) }
/** 字的顏色：盡量保留原本的色調，不夠清楚就往黑或白靠。黑白之中必有一個在 4.5:1 以上。 */
export function legible(back, want) {
  const end = contrast(back, [255, 255, 255]) > contrast(back, [0, 0, 0]) ? [255, 255, 255] : [0, 0, 0]
  for (let t = 0; t < 1; t += .1) { const x = mix(want, end, t); if (contrast(back, x) >= 4.6) return x }
  return end
}
/** 沒有封面的專輯用素色布面。 */
const CLOTH = ['3d4f59', '7d3b34', '3f5a48', 'c8bda3', '8c7443', '55506f', 'a9b7b4', '6b4a5a'].map(rgb)
/** 一本書的底色與字色；`tone` 是封面的主色與第二色，`n` 讓同色的封面也有變化。 */
export function colours(tone, n) {
  if (!tone) { const back = CLOTH[n % CLOTH.length]; return [back, legible(back, light(back) > .3 ? [38, 40, 38] : [240, 234, 220])] }
  // 稍微褪色，像布面印刷，一整牆才不刺眼
  const a = mix(rgb(tone.slice(0, 6)), [128, 122, 112], .14), b = rgb(tone.slice(6))
  const back = n % 5 === 1 ? shade(a, .55, .8) : n % 5 === 3 ? shade(a, .02, .07) : a
  return [back, legible(back, light(back) > .2 ? shade(b, 0, .05) : shade(b, .7, 1))]
}

let tones = {}, asked = 0, first = null
/** 書背的顏色由伺服器算一次；還沒算完就先畫，好了再補上。 */
function load() {
  if (first && performance.now() - asked < 4000) return first
  asked = performance.now()
  const again = get('/api/tints').then(r => {
    tones = r.tints; document.querySelectorAll('.book, .case').forEach(e => e.dye?.())
    if (!r.done) setTimeout(() => { asked = 0; load() }, 700)
  }).catch(() => {})
  return first ??= again
}
if (on()) load()
const hash = s => { let n = 7; for (const c of String(s)) n = (n * 31 + c.codePointAt(0)) >>> 0; return n }
function dye(e, key, seed) {
  e.dye = () => { const [b, f] = colours(tones[key], hash(seed)); e.style.setProperty('--c', `rgb(${b})`); e.style.setProperty('--f', `rgb(${f})`) }
  if (key && !tones[key]) load()
  e.dye()
}

// ---------- 直排 ----------
/** 直排時轉正：單獨的字母、兩位以內的數字、驚嘆號與問號。其他英文照慣例橫躺。 */
const UP = /(?<![A-Za-z0-9.,!?])([0-9]{1,2}|[A-Za-z])(?![A-Za-z0-9.,])|(?<![!?])[!?]{1,2}(?![!?])/g
export function tate(text) {
  const out = []
  let at = 0
  for (const m of text.matchAll(UP)) { out.push(text.slice(at, m.index), h('span', { class: 'up' }, m[0])); at = m.index + m[0].length }
  return [...out, text.slice(at)].filter(Boolean)
}
/** 直排時大約佔幾個字高。 */
export const tall = t => [...t].reduce((n, c) => n + (c > '\u2e7f' ? 1 : /[A-Z]/.test(c) ? .7 : c === ' ' ? .3 : .58), 0)
/** 放不下時省略中間，留下結尾的集數，同系列的書才分得出來。 */
export function cut(t, room) {
  if (tall(t) <= room) return t
  const end = t.match(/(?:\s*Vol\.?|第)?\s*\d{1,5}[^\d\s]{0,2}$/i)?.[0].trim() ?? '', left = room - 1 - tall(end)
  let n = 0, out = ''
  for (const c of t) { n += tall(c); if (n > left) break; out += c }
  return out.trimEnd() + '…' + end
}

/** 書背多高；和畫面大小有關。 */
const size = () => SLIM.matches ? 214 : innerHeight < 700 ? 214 : innerWidth >= 2200 ? 316 : 264
const TITLE = 14, LINE = 18, BY = 12
/** 書背要多寬、標題放得下多少。曲數多的書比較厚，標題長的排成兩三行。 */
export function plan(a, high) {
  const inner = high - 26, by = Math.min(tall(a.artist || '') * BY * 1.05, inner * .36), room = inner - (by ? by + 10 : 0), need = tall(a.title) * TITLE * 1.05
  const cols = Math.max(1, Math.min(3, Math.ceil(need > room ? need * 1.08 / room : 1)))
  return { w: Math.round(Math.max(26 + Math.min(a.n || 0, 60) * .4, cols * LINE + 12, SLIM.matches ? 44 : 0)), title: cut(a.title, cols * room / TITLE / (cols > 1 ? 1.13 : 1.05)), by: cut(a.artist || '', inner * .36 / BY / 1.05), cols, room }
}

// ---------- 書 ----------
let opened = null
function shut(b) { if (!b) return; b.classList.remove('on'); b.firstChild.setAttribute('aria-expanded', 'false'); b.querySelector('.pull')?.remove(); if (opened === b) opened = null }
/** 抽出來：封面、完整的標題與播放。在書牆上蓋住旁邊的書，在一排書架上把旁邊的書推開。 */
export function pull(b) {
  if (b.classList.contains('on')) return
  const a = b.album, s0 = b.firstChild, s = b.start, row = b.closest('.board'), go = '#/album/' + a.id
  if (row) shut(opened); else b.closest('.strip')?.querySelectorAll('.book.on').forEach(shut)
  b.append(h('div', { class: 'pull' }, h('a', { href: go, tabindex: '-1', 'aria-hidden': 'true' }, cover(a, 'l')),
    h('div', { class: 'slip' }, h('a', { class: 'name', lang: 'ja', href: go, tabindex: '-1', 'aria-hidden': 'true' }, a.title), h('div', { class: 'by', lang: 'ja' }, by(a)), h('div', { class: 'by' }, [a.year, a.n && T`${a.n} 首`].filter(Boolean).join('　')), s && h('div', { class: 'by next', lang: 'ja' }, s.title),
      h('div', { class: 'acts' }, h('button', { class: 'btn main small', type: 'button', 'aria-label': T`播放 ${s?.title || a.title}`, onclick: () => act('play', { album: a.id, start: s?.id }) }, icon('play'), T`播放`), ibtn('more', T`更多`, e => menu(e, albumMenu(a)), { class: 'btn small dots' })))))
  b.classList.add('on'); s0.setAttribute('aria-expanded', 'true')
  if (row) {
    opened = b
    // 放得下就在右邊，不然在左邊；手機上佔滿整排
    const r = row.getBoundingClientRect(), x = b.getBoundingClientRect(), w = b.lastChild.offsetWidth
    b.style.setProperty('--x', Math.round(w >= r.width - 60 ? r.left - x.left : x.right + w <= r.right ? x.width : x.left - w >= r.left ? -w : r.right - x.left - w) + 'px')
  } else if (b.closest('.strip')?.isConnected) requestAnimationFrame(() => b.scrollIntoView({ block: 'nearest', inline: 'nearest' }))
}
addEventListener('click', e => { if (opened && !opened.contains(e.target) && !e.target.closest('#pop')) shut(opened) })

export function book(a, start, high = size()) {
  const p = plan(a, high)
  let wait
  const spine = h('a', { class: 'spine', href: '#/album/' + a.id, lang: 'ja', title: `${a.title}\n${a.artist}`, 'data-focus': '', 'aria-label': `${a.title}　${a.artist}`, 'aria-expanded': 'false',
    // 滑鼠與觸控：第一下抽出來，第二下打開。鍵盤與螢幕閱讀器：直接打開
    onclick: e => { if (e.detail && !e.ctrlKey && !e.metaKey && !b.classList.contains('on')) { e.preventDefault(); pull(b) } },
    onfocus: () => { if (spine.matches(':focus-visible')) wait = setTimeout(() => pull(b), 110) }, onblur: () => clearTimeout(wait) },
    h('b', {}, tate(p.title)), p.by && h('i', {}, tate(p.by)))
  const b = h('article', { class: 'book' + (isChosen(a.id) ? ' chosen' : ''), 'data-album': String(a.id), style: `--w:${p.w}px;--h:${high}px;--room:${Math.floor(p.room)}px`, oncontextmenu: e => menu(e, albumMenu(a)),
    onfocusout: e => { if (opened === b && e.relatedTarget && !b.contains(e.relatedTarget) && !e.relatedTarget.closest('#pop')) shut(b) },
    onkeydown: e => { if (e.key === 'Escape' && opened === b) { e.stopPropagation(); spine.focus({ preventScroll: true }); clearTimeout(wait); shut(b) } } }, spine)
  b.album = a; b.start = start; dye(b, a.cover, a.id)
  return b
}

/** 一排書，左右捲動。 */
export const rail = list => h('div', { class: 'strip' }, list.map(a => book(a)))
export const MANY = 60
/** 一排書，依年份分段。 */
export function years(list) {
  const by = new Map()
  for (const a of list.slice(0, MANY)) by.set(a.year || '', [...by.get(a.year || '') || [], a])
  return h('div', { class: 'strip years' }, [...by].map(([y, l]) => h('section', {}, h('div', { class: 'run' }, l.map(a => book(a))), h('h3', {}, String(y || '　')))))
}

// ---------- 書牆 ----------
const KANA = 'あかさたなはまやらわ'
const ROWS = ['ぁあぃいぅうぇえぉおゔ', 'かきくけこ', 'さしすせそ', 'たちっつてと', 'なにぬねの', 'はひふへほ', 'まみむめも', 'ゃやゅゆょよ', 'らりるれろ', 'ゎわゐゑをん']
/** 標題第一個字屬於哪一格：字母、五十音的行、漢字，其他是 #。 */
export function initial(text) {
  let c = [...text.normalize('NFKC').trim()][0] || ''
  if (/[a-z]/i.test(c)) return c.toUpperCase()
  c = c.normalize('NFD')[0] || ''
  if (c >= '\u30a1' && c <= '\u30f6') c = String.fromCharCode(c.charCodeAt(0) - 0x60)
  const r = ROWS.findIndex(x => x.includes(c))
  return r >= 0 && c ? KANA[r] : /\p{Script=Han}/u.test(c) ? '漢' : '#'
}
/** 每一段從第幾張開始，以及它的標籤。漢字太多時，每隔一段用當時的第一個字當標籤，像字典的頁首。 */
export function marks(list, sort) {
  const of = { title: a => initial(a.title), yomi: a => initial(a.yomi || a.title), artist: a => initial(a.artist || ''), year: a => String(a.year || '—'), old: a => String(a.year || '—') }[sort]
  if (!of || list.length < 60) return []
  const out = [], key = sort === 'artist' ? 'artist' : 'title'
  list.forEach((a, i) => { const k = of(a); if (k !== out.at(-1)?.k) out.push({ k, name: k, i }) })
  // 零星的符號不自成一格
  const runs = ['title', 'artist', 'yomi'].includes(sort) ? out.filter((m, i) => m.k !== '#' || i === 0) : out
  return runs.flatMap((m, n) => {
    if (m.k !== '漢') return m
    const end = runs[n + 1]?.i ?? list.length, step = Math.max(40, (end - m.i) / 14), all = []
    for (let i = m.i, last = ''; i < end; i++) { const c = [...list[i][key].normalize('NFKC').trim()][0]; if (c !== last && (!all.length || i - all.at(-1).i >= step)) all.push({ k: '漢', name: c, i }); last = c }
    return all
  }).filter((m, i, all) => all.findIndex(x => x.name === m.name) === i)
}

const GAP = 2, TAB = 34
/** 所有專輯：一層一層的書架，只放看得見的幾層。 */
export function wall(list, sort) {
  const starts = marks(list, sort), at = new Map(starts.map(m => [m.i, m.name]))
  let high = 0, wide = [], rows = [], row = [], mid = []
  const shape = w => {
    if (high !== size()) { high = size(); wide = list.map(a => plan(a, high).w) }
    rows = []; row = []; mid = []
    let from = 0, x = 0
    list.forEach((a, i) => {
      const need = wide[i] + GAP + (at.has(i) ? TAB + GAP : 0)
      if (x && x + need > w + GAP) { rows.push([from, i]); from = i; x = 0 }
      x += need; row[i] = rows.length; mid[i] = x - wide[i] / 2
    })
    if (list.length) rows.push([from, list.length])
    return { cols: 1, height: high + 38, count: rows.length, fresh: true }
  }
  const make = r => h('div', { class: 'board' + (r < rows.length - 1 ? ' full' : '') }, list.slice(...rows[r]).flatMap((a, k) => {
    const i = rows[r][0] + k, b = book(a, null, high)
    b.dataset.n = i
    return at.has(i) ? [h('h3', { class: 'tab' }, h('span', { lang: 'ja' }, at.get(i))), b] : [b]
  }))
  const v = virtual(list.length, shape, make, 'boards')
  const focus = i => { v.focus(row[i]); v.box.querySelector(`[data-n="${i}"] .spine`)?.focus({ preventScroll: true }); return true }
  v.walk = (key, from) => {
    const i = +from.closest('.book')?.dataset.n
    if (Number.isNaN(i)) return false
    if (key === 'ArrowLeft' || key === 'ArrowRight') { const to = i + (key === 'ArrowLeft' ? -1 : 1); return list[to] ? focus(to) : true }
    const next = rows[row[i] + (key === 'ArrowUp' ? -1 : 1)]
    if (!next) return false
    let best = next[0]
    for (let k = next[0]; k < next[1]; k++) if (Math.abs(mid[k] - mid[i]) < Math.abs(mid[best] - mid[i])) best = k
    return focus(best)
  }
  const box = h('div', { class: 'wall' }, v.box)
  box.refit = () => { if (high !== size()) v.fit(true) }
  if (starts.length > 1) box.prepend(index(starts, v, i => row[i], r => rows[Math.max(0, Math.min(r, rows.length - 1))]?.[0] ?? 0, () => high + 38))
  return box
}

// 視窗大小跨過斷點時，書的高度會變
addEventListener('resize', () => document.querySelectorAll('.wall').forEach(w => w.refit()))

/** 索引：按一下跳到那一段，捲動時標出目前的位置。 */
function index(starts, v, rowOf, first, step) {
  const top = () => v.box.getBoundingClientRect().top - main.getBoundingClientRect().top - bar.offsetHeight - 6
  const bar = h('nav', { class: 'index', 'aria-label': T`索引` }, starts.map((m, n) => h('button', { type: 'button', lang: 'ja', onclick: () => { main.scrollTop += top() + rowOf(m.i) * step(); asked = [n, main.scrollTop]; show() } }, m.name)))
  // 一層裡可能有好幾段：平常標這一層第一本的那段，剛按過的標按的那段
  let now = null, was = false, frame = 0, asked = null
  const show = () => {
    frame = 0
    if (!bar.isConnected) { if (was) main.removeEventListener('scroll', later); return }
    was = true
    const at = first(Math.round(-top() / step())), n = asked?.[1] === main.scrollTop ? asked[0] : Math.max(0, starts.findLastIndex(m => m.i <= at)), b = bar.children[n]
    if (b === now) return
    now?.removeAttribute('aria-current'); now = b; b.setAttribute('aria-current', 'true')
    if (bar.scrollWidth > bar.clientWidth) bar.scrollTo({ left: b.offsetLeft - bar.clientWidth / 2 })
  }
  const later = () => { frame ||= requestAnimationFrame(show) }
  // 資料晚到時索引會先做好才放到畫面上，放上去才量得到
  main.addEventListener('scroll', later, { passive: true }); new ResizeObserver((_, o) => { if (bar.isConnected) { o.disconnect(); later() } }).observe(bar)
  return bar
}

// ---------- 各頁的版面 ----------
/** 書腰：直排的標題，長的就縮小並多排幾行。 */
function obi(title, who) {
  const len = tall(title.textContent), lines = len <= 13 ? 1 : len <= 34 ? 2 : len <= 66 ? 3 : 4, band = h('div', { class: 'obi', lang: 'ja', style: `--size:${(96 * lines / (len * (lines > 1 ? 1.14 : 1.04))).toFixed(2)}` })
  band.lines = lines
  title.setAttribute('aria-label', title.textContent); title.replaceChildren(...tate(title.textContent)); title.removeAttribute('style'); band.append(title)
  if (who && tall(who.textContent) <= 15) { who.title = who.textContent; band.append(who) }
  return band
}
const fill = (fold, band, art) => { fold.style.setProperty('--lines', band.lines); fold.classList.toggle('long', band.lines > (innerWidth < 370 ? 1 : 2)); fold.append(band, art) }
const DRESS = {
  home(root) { const b = root.querySelector('.book'); if (b) pull(b) },
  album(root, key) {
    const box = root.querySelector('.album'), side = box?.querySelector('.side'), art = side?.querySelector('.art'), title = box?.querySelector('h1'), rows = box?.querySelector('.rows'), acts = side?.querySelector('.acts')
    if (!art || !title) return
    const fold = h('div', { class: 'case' })
    art.replaceWith(fold); fill(fold, obi(title, box.querySelector('.sub .who')), art); dye(fold, key, location.hash.split('/').pop())
    if (rows && acts) (rows.previousElementSibling || rows).before(acts)
  },
  person(root) {
    const head = root.querySelector('.person > header'), photo = root.querySelector('.portrait'), title = head?.querySelector('h1')
    if (!title || !photo) return
    const len = tall(title.textContent), rest = h('div', {}, [...head.children].slice(1))
    title.style.setProperty('--size', `${Math.min(84, 420 / len * (len > 12 ? 1.8 : 1) / 1.08).toFixed(1)}px`)
    title.setAttribute('aria-label', title.textContent); title.replaceChildren(...tate(title.textContent)); head.append(photo, rest)
  },
}
/** 頁面放上去之前，換成書架的版面。找不到要改的地方就照原樣。 */
export async function dress(name, view) {
  if (!on()) return
  await Promise.race([load(), new Promise(r => setTimeout(r, 400))])
  const root = h('div', {}, view.flat(9))
  root.querySelectorAll('.book').forEach(b => b.dye())
  if (Object.hasOwn(DRESS, name)) DRESS[name](root, view.air)
}
/** 播放畫面：封面加書腰。 */
export function stage(lead, t) {
  if (!on()) return
  const art = lead.querySelector('.cover'), title = lead.querySelector('h1'), fold = h('div', { class: 'case' })
  art.replaceWith(fold); fill(fold, obi(title, lead.querySelector('.about > .who')), h('div', { class: 'art' }, art)); dye(fold, t.cover, t.album_id)
}
/** 歌詞直排；大多是英文的歌詞維持橫排。 */
export function verse(box) {
  if (!on()) return
  // 橫直只看原文；翻譯與讀音（small）不算，直排時接在旁邊
  const own = b => b.firstChild?.nodeType === 3 ? b.firstChild.data : '', all = [...box.querySelectorAll('button')], text = all.length ? all.map(own).join('') : box.textContent, flat = (text.match(/[A-Za-z]/g) || []).length > text.length * .5
  box.classList.toggle('flat', flat); box.onwheel = null
  if (flat) return
  all.forEach(b => b.replaceChildren(...tate(own(b)), ...b.querySelectorAll('small')))
  box.onwheel = e => { if (on() && !e.shiftKey && !e.ctrlKey && Math.abs(e.deltaY) >= Math.abs(e.deltaX)) { e.preventDefault(); box.scrollLeft -= e.deltaY } }
}
/** 直排時把唱到的那一行捲到中間；橫排時回傳 false，由原本的程式處理。 */
export function follow(box, line, behavior) {
  if (!on() || box.classList.contains('flat')) return false
  const a = box.getBoundingClientRect(), b = line.getBoundingClientRect()
  box.scrollTo({ left: box.scrollLeft + b.left + b.width / 2 - a.left - a.width / 2, behavior })
  return true
}
