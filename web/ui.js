// 共用的小工具與元件：建立元素、連線、選單、對話框、長清單。
export const $ = id => document.getElementById(id)
export const main = $('main')
/** 手機遙控：同一套畫面，拿掉會改設定的部分。 */
export const REMOTE = document.documentElement.classList.contains('remote')
/** 直的手機；其他大小（橫放、平板、別台電腦的瀏覽器）用寬的排法。條件和 style.css 一樣。 */
export const SLIM = matchMedia('(max-width: 700px) and (min-height: 480px)')
export const MAC = /^Mac/.test(navigator.platform) && !navigator.maxTouchPoints
const pop = $('pop')

/** 一直留在畫面上的（播放列等）不會重畫，字寫成函式，換語言時自己換：'aria-label': () => T`音量`。 */
const lasting = []
addEventListener('rondo:lang', () => lasting.forEach(f => f()))
export function h(tag, props, ...kids) {
  const e = document.createElement(tag)
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue
    if (k.startsWith('on')) e.addEventListener(k.slice(2), v)
    else if (typeof v === 'function') { const say = () => k in e ? e[k] = v() : e.setAttribute(k, v()); say(); lasting.push(say) }
    else if (k in e && k !== 'list' && typeof v !== 'string') e[k] = v
    else e.setAttribute(k, v === true ? '' : v)
  }
  e.append(...kids.flat(9).filter(x => x != null && x !== false))
  return e
}

const ICON = {
  list: 'M3 5h18v2H3zM3 11h18v2H3zM3 17h12v2H3z', smart: 'M10 3l2 6 6 2-6 2-2 6-2-6-6-2 6-2zM18.500 14l1 2.500 2.500 1-2.500 1-1 2.500-1-2.500-2.500-1 2.500-1z', plus: 'M11 5h2v6h6v2h-6v6h-2v-6H5v-2h6z', ok: 'M9.500 18L4 12.500 5.500 11l4 4L18.500 6 20 7.500z',
  tag: 'M3 3h8.500L21 12.500 12.500 21 3 11.500zM7.500 5.800a1.700 1.700 0 1 0 0 3.400 1.700 1.700 0 0 0 0-3.400z', gone: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM11 7v7h2V7zM11 15.500v2h2v-2z',
  who: 'M12 4a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM4 20c0-4 3.500-6 8-6s8 2 8 6z', disc: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 9.500a2.500 2.500 0 1 0 0 5 2.500 2.500 0 0 0 0-5z',
  left: 'M15.5 4.5 17 6l-6 6 6 6-1.5 1.5L8 12z', right: 'M8.5 4.5 7 6l6 6-6 6 1.5 1.5L16 12z',
  play: 'M7 4.5v15l12-7.5z', pause: 'M6 5h4v14H6zM14 5h4v14h-4z', next: 'M5 5v14l9-7zM16 5h3v14h-3z', prev: 'M19 5v14l-9-7zM5 5h3v14H5z',
  heart: 'M12 20S4 15 4 9.2A4.2 4.2 0 0 1 12 7.400a4.200 4.200 0 0 1 8 1.800C20 15 12 20 12 20z',
  more: 'M5 10.300a1.700 1.700 0 1 1 0 3.400 1.700 1.700 0 0 1 0-3.400zM12 10.300a1.700 1.700 0 1 1 0 3.400 1.700 1.700 0 0 1 0-3.400zM19 10.300a1.700 1.700 0 1 1 0 3.400 1.700 1.700 0 0 1 0-3.400z',
  shuffle: 'M17 4l4 3.500L17 11V8.500h-2L7.500 17H3v-2h3.600L14 6.500h3zM3 6.500h4.500l2.600 3-1.400 1.500L6.600 8.500H3zM12.500 13.700l1.400-1.500 1.200 1.300H17V11l4 3.500-4 3.500v-2.500h-3z',
  repeat: 'M7 6h10v3l4-4-4-4v3H5v7h2zM17 18H7v-3l-4 4 4 4v-3h12v-7h-2z', queue: 'M3 6h13v2H3zM3 11h13v2H3zM3 16h8v2H3zM17 12v8l5-4z',
  x: 'M6.400 5L12 10.600 17.600 5 19 6.400 13.400 12l5.600 5.600-1.400 1.400L12 13.400 6.400 19 5 17.600 10.600 12 5 6.400z',
  vol: 'M4 9v6h4l5 4V5L8 9zM15.500 8.500a5 5 0 0 1 0 7z', down: 'M5 8.500l1.500-1.500L12 12.500 17.500 7 19 8.500l-7 7z',
  full: 'M4 4h6v2H6v4H4zM14 4h6v6h-2V6h-4zM4 14h2v4h4v2H4zM18 14h2v6h-6v-2h4z', open: 'M6 6h5v2H8v8h8v-3h2v5H6zM13 5h6v6h-2V8.400l-6 6L9.600 13l6-6H13z',
  radio: 'M12 9.500a2.500 2.500 0 1 1 0 5 2.500 2.500 0 0 1 0-5zM7.400 7.400l1.500 1.500a4.400 4.400 0 0 0 0 6.200l-1.500 1.500a6.500 6.500 0 0 1 0-9.200zM16.600 7.400a6.500 6.500 0 0 1 0 9.200l-1.500-1.500a4.400 4.400 0 0 0 0-6.200zM4.600 4.600L6.100 6.100a8.400 8.400 0 0 0 0 11.800l-1.500 1.500a10.500 10.500 0 0 1 0-14.800zM19.400 4.600a10.500 10.500 0 0 1 0 14.800l-1.500-1.500a8.400 8.400 0 0 0 0-11.800z',
  out: 'M6 3h12v18H6zM8 5v14h8V5zM12 6.500a1.500 1.500 0 1 1 0 3 1.500 1.500 0 0 1 0-3zM12 11a3.200 3.200 0 1 1 0 6.400 3.200 3.200 0 0 1 0-6.400z',
  find: 'M10.500 3.500a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM10.500 5.500a5 5 0 1 0 0 10 5 5 0 0 0 0-10zM16.600 15.200l4.300 4.300-1.400 1.400-4.300-4.300z',
  set: 'M4 6h7v2H4zM17 6h3v2h-3zM12.500 4H15.500V10H12.500zM4 16h3v2H4zM13 16h7v2h-7zM8.500 14H11.500V20H8.500z',
  undo: 'M9 4v4h6.500a5.500 5.500 0 0 1 0 11H7v-2h8.500a3.500 3.500 0 0 0 0-7H9v4L3.500 9z',
  grip: 'M4 6.500h16v2H4zM4 11h16v2H4zM4 15.500h16v2H4z',
  moon: 'M20 14.500A8.500 8.500 0 1 1 9.500 4a7 7 0 0 0 10.500 10.500zM7.600 7.600a6.500 6.500 0 1 0 8.800 8.800A9 9 0 0 1 7.600 7.600z',
  pen: 'M15.800 3.800l4.400 4.400L8.900 19.500 3.500 20.500l1-5.400zM15.800 6.600L6.400 16l-.4 2 2-.4 9.400-9.400z',
  words: 'M4 5h16v2H4zM4 9.700h11v2H4zM4 14.300h16v2H4zM4 19h8v2H4z',
}
/** 迷你播放器：同一套介面，只留播放列。 */
export const MINI = new URLSearchParams(location.search).has('mini')
export const resize = mini => post('/api/window', { mini })
export function icon(n) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'), p = document.createElementNS(s.namespaceURI, 'path')
  s.setAttribute('viewBox', '0 0 24 24'); s.setAttribute('class', 'i'); s.setAttribute('aria-hidden', 'true'); p.setAttribute('d', ICON[n]); s.append(p)
  return s
}
export const ibtn = (n, label, onclick, props) => h('button', { type: 'button', 'aria-label': label, title: label, onclick, ...props }, icon(n))
export const time = s => { s = Math.floor(s || 0); const m = Math.floor(s / 60), r = String(s % 60).padStart(2, '0'); return m > 59 ? `${Math.floor(m / 60)}:${String(m % 60).padStart(2, '0')}:${r}` : `${m}:${r}` }
export const long = s => { const m = Math.round((s || 0) / 60); return m > 59 ? T`${Math.floor(m / 60)} 小時 ${m % 60} 分` : T`${m} 分鐘` }
/** 多片裝的第幾片，後面接那一片自己的名字。這個字只寫在這裡，要換改這兩行。 */
export const DISC = 'Disc'
export const discName = (no, name) => [`${DISC} ${no}`, name].filter(Boolean).join('　')
/** 連號的品番寫成一段：LACA-39500～39511。不全是品番的照原樣。 */
export function codes(text) {
  const all = (text || '').normalize('NFKC').split(/[\s,、;\/]+/).filter(Boolean).map(x => /^([A-Z][A-Z\d]*-)(\d+)$/i.exec(x)), out = []
  if (all.length < 2 || !all.every(Boolean)) return text
  for (const [, front, n] of all) { const l = out.at(-1), on = l?.front === front && l.to.length === n.length; if (on && +n === +l.to + 1) l.to = n; else if (!on || n !== l.to) out.push({ front, from: n, to: n }) }
  return out.map(x => x.front + x.from + (x.to === x.from ? '' : '～' + x.to)).join(', ')
}
/** 資料來源的日期可能只有年或年月。 */
export const date = d => {
  const [y, m, n] = (d || '').split('-').map(Number).filter(Boolean)
  return T.lang && m && y > 99 ? new Date(y, m - 1, n || 1).toLocaleDateString(T.lang, { year: 'numeric', month: 'short', day: n && 'numeric' }) : [y, m, n].filter(Boolean).join('/')
}

// ---------- 連線 ----------
const gone = () => REMOTE ? T`連不到電腦` : T`Rondo 已關閉，請重新開啟`
/** 在這支手機上播放時，由 phone.js 接手其中幾項；電腦端全部是空的。 */
export const hook = {}
let toastTimer, later = ''
/** `undo` 是 [文字, 函式]，放在訊息後面的按鈕。 */
export function toast(msg, undo) {
  const t = $('toast'); t.replaceChildren(msg, ...(undo ? [h('button', { type: 'button', onclick: () => { t.hidden = true; undo[1]() } }, undo[0])] : [])); t.hidden = false
  // 對話框會蓋住整個畫面，這時要放進對話框裡才看得到、按得到
  const top = [...document.querySelectorAll('dialog:modal')].at(-1) || document.body; if (t.parentNode !== top) top.append(t)
  clearTimeout(toastTimer); toastTimer = setTimeout(() => { t.hidden = true; const m = later; later = ''; if (m) toast(m) }, undo ? 10000 : 4000)
}
/** 自己跳出來的通知：「復原」還在時等它收起來，不然就按不到了。 */
export const notice = msg => { const t = $('toast'); if (!t.hidden && t.querySelector('button')) later = msg; else toast(msg) }
export const failure = e => e instanceof TypeError || e.name === 'TimeoutError' ? hook.why?.() || gone() : T.said(e.message)
/** 等一下就要的先問，`get` 拿走現成的。只用一次；回來超過一秒的不算，才不會看到舊的。 */
const early = new Map(), spent = e => performance.now() - e.at > 1000
const soon = (u, r) => { const e = { r, from: performance.now(), at: Infinity }, done = () => { e.at = performance.now() }; r.then(done, done); early.set(u, e) }
export function ahead(...urls) {
  for (const [u, e] of early) if (spent(e)) early.delete(u)
  if (!hook.why?.()) for (const u of urls) soon(u, load(u))
}
/** 資料變了，先問的那些就不算數。 */
export const unasked = () => early.clear()
/** 這個網址是什麼時候問的；還沒問就是現在。 */
export const since = u => early.get(u)?.from ?? performance.now()
const ready = u => { const e = early.get(u); early.delete(u); return e && !spent(e) && e.r }
export const get = async url => await hook.get?.(url) || ready(url) || load(url)
export async function load(url, sent) { const r = await (sent || fetch(url, REMOTE ? { signal: AbortSignal.timeout(30000) } : {})); if (REMOTE && r.status === 401) location.reload(); const d = await r.json(); if (!r.ok) throw Error(d.error || T`讀取失敗`); return d }
// 首頁要的，first.js 在模組載入之前就問了
for (const [u, r] of window.rondoFirst || []) soon(u, load(u, r))
/** 送出並取得回覆；失敗時顯示原因並回傳 null。 */
export async function send(url, body = {}) {
  try {
    const r = await fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), ...(REMOTE && { signal: AbortSignal.timeout(30000) }) })
    if (!r.ok) throw Error((await r.json().catch(() => ({}))).error || T`操作失敗`)
    return await r.json().catch(() => ({}))
  } catch (e) { toast(failure(e)); return null }
}
export const post = async (url, body) => !!await send(url, body)
export const act = (name, body = {}) => hook.act?.(name, body) ?? post('/api/do/' + name, body)

/** 加到佇列，並說加了幾首；按復原就全部拿掉。 */
export async function queued(src) {
  const r = await (hook.act?.('add', src) ?? send('/api/do/add', src)); if (!r) return r
  toast(r.added ? T`已加入 ${r.added.toLocaleString(T.lang)} 首` : T`已加到佇列`, !REMOTE && [T`復原`, () => act('undo')])
  return r
}

/** 文字變了才叫 `f`；注音、日文輸入法還在選字時不算，選好了算一次。 */
export function typed(input, f) {
  input.addEventListener('input', e => e.isComposing || f()); input.addEventListener('compositionend', () => f())
  return input
}

/** 還在做的時候再按一次不算：連按 Enter 才不會存兩份。 */
export const once = f => { let busy = false; return async (...a) => { a[0]?.preventDefault?.(); if (busy) return; busy = true; try { return await f(...a) } finally { busy = false } } }
/** 這一頁展開、選過什麼；換頁時由 app.js 換掉，返回時還原。 */
export const memo = { now: {} }

/** 記在這個瀏覽器裡的偏好。 */
export const pref = (k, d) => { try { return localStorage.getItem(k) ?? d } catch { return d } }
/** 開關：沒有存成就變回來。 */
export const tick = save => async ({ target: e }) => { const on = e.checked; if (!await save(on)) e.checked = !on }
export const keep = (k, v) => { try { localStorage.setItem(k, v) } catch { /* 無痕視窗 */ } }

// ---------- 選單與對話框 ----------
let popFrom = null
/** 一項是 [文字, 函式, 樣式]；最後一項也可以是還在問電腦的 Promise，有答案才放進來，不會推動別的項目。 */
export function menu(ev, items) {
  ev.preventDefault(); ev.stopPropagation()
  // 按鈕的選單開在按鈕旁邊，不蓋住它：連按兩下才不會按到第一項；再按一次就收起來
  const from = ev.type !== 'contextmenu' && ev.target.closest('button'), again = from && ev.eventPhase && popFrom === from && popOpen()
  closePop(); if (again) return
  popFrom = from || document.activeElement; pop.setAttribute('role', 'menu'); pop.style.minWidth = ''
  const one = ([t, f, cls]) => h('button', { type: 'button', role: 'menuitem', class: cls, onclick: () => { closePop(); f() } }, t), at = performance.now()
  const r = (from || ev.target).getBoundingClientRect(), put = () => from ? beside(r) : place(ev.clientX || r.left, ev.clientY || r.bottom)
  pop.replaceChildren(...items.filter(Boolean).map(x => {
    if (!x.then) return one(x)
    const hold = h('span', { hidden: true })
    x.then(v => {
      if (!v || !hold.isConnected || !popOpen()) return
      const b = one(v); hold.replaceWith(b)
      // 剛開的可以重新擺；開了一陣子的不能動，放不下就算了
      if (performance.now() - at < 250) put(); else if (pop.getBoundingClientRect().bottom > innerHeight - 4) b.remove()
    })
    return hold
  }))
  put()
  pop.querySelector('button')?.focus({ preventScroll: true })
}
/** 選單要等電腦回應才開的按鈕：按下時已經開著，就只收起來。 */
export const shut = b => popFrom === b && popOpen() && (closePop(), true)
export function panel(from, up, ...kids) {
  closePop(); pop.setAttribute('role', 'group'); pop.style.minWidth = ''
  pop.replaceChildren(...kids); popFrom = from; pop.hidden = false
  if (up) above(from); else { const r = from.getBoundingClientRect(); place(r.left, r.bottom + 8) }
  from.setAttribute('aria-expanded', 'true')
}
/** 開在按鈕上面；內容變長之後再叫一次。 */
export const above = b => { const r = b.getBoundingClientRect(); place(r.left, r.top - pop.offsetHeight - 14) }
/** 開在按鈕下面；放不下、上面又夠就開在上面。 */
export const under = b => { const r = b.getBoundingClientRect(); place(r.left, r.bottom + 8 + pop.offsetHeight > innerHeight - 8 && r.top > pop.offsetHeight + 16 ? r.top - pop.offsetHeight - 8 : r.bottom + 8) }
/** 開在下面；放不下就開在上面，再放不下就開在旁邊。 */
function beside(r) {
  pop.hidden = false
  const high = pop.offsetHeight, wide = pop.offsetWidth, below = r.bottom + 4
  if (below + high <= innerHeight - 8) return place(r.left, below)
  if (r.top - 4 - high >= 8) return place(r.left, r.top - 4 - high)
  place(r.left - 4 - wide >= 8 ? r.left - 4 - wide : r.right + 4, r.top)
}
function place(x, y) {
  pop.hidden = false
  const s = getComputedStyle(pop), safe = k => 8 + (parseFloat(s['scrollPadding' + k]) || 0) // 避開瀏海與下方的橫條
  pop.style.left = Math.max(safe('Left'), Math.min(x, innerWidth - pop.offsetWidth - safe('Right'))) + 'px'
  pop.style.top = Math.max(8, Math.min(y, innerHeight - pop.offsetHeight - safe('Bottom'))) + 'px'
}
export const popOpen = () => !pop.hidden
export function closePop() {
  const back = pop.contains(document.activeElement)
  // 留在上次的右邊會被擠窄，下次就量不準
  pop.hidden = true; pop.style.left = '0'; pop.removeAttribute('aria-label')
  if (popFrom?.hasAttribute('aria-expanded')) popFrom.setAttribute('aria-expanded', 'false')
  if (back) popFrom?.focus({ preventScroll: true })
}
addEventListener('click', e => { if (!pop.hidden && !pop.contains(e.target)) closePop() })
pop.addEventListener('keydown', e => {
  const all = [...pop.querySelectorAll('button')], i = all.indexOf(document.activeElement), n = all.length
  if (e.key === 'Tab') return closePop()
  if (!n) return
  let to = { ArrowDown: (i + 1) % n, ArrowUp: (i - 1 + n) % n, Home: 0, End: n - 1 }[e.key]
  // 打字跳到開頭相符的項目
  if (to == null && e.key.length === 1 && e.key !== ' ' && !e.ctrlKey && !e.metaKey && !e.altKey) to = [...all.keys()].map(k => (i + 1 + k) % n).find(k => all[k].textContent.toLowerCase().startsWith(e.key.toLowerCase())) ?? i
  if (to == null || to < 0) return
  e.preventDefault(); e.stopPropagation(); all[to].focus()
})

/** 下拉選單，用法和 <select> 一樣讀寫 `value`；`opts` 是 [值, 文字]。 */
export function choose(label, opts, value, change) {
  const text = h('span')
  let now = value
  const show = () => { text.textContent = opts.find(o => o[0] === now)?.[1] ?? '' }
  const open = e => {
    e.preventDefault(); e.stopPropagation()
    if (popFrom === b && popOpen()) return closePop()
    panel(b, false, ...opts.map(([v, t]) => h('button', { type: 'button', role: 'option', 'aria-selected': String(v === now), onclick: () => { closePop(); if (v !== now) { now = v; show(); change?.() } } }, t)))
    pop.setAttribute('role', 'listbox'); pop.setAttribute('aria-label', label); pop.style.minWidth = b.offsetWidth + 'px'
    under(b)
    const on = pop.querySelector('[aria-selected=true]') || pop.querySelector('button'); on?.focus({ preventScroll: true }); on?.scrollIntoView({ block: 'nearest' })
  }
  const b = h('button', { type: 'button', class: 'choose', role: 'combobox', 'aria-label': label, 'aria-haspopup': 'listbox', 'aria-expanded': 'false', onclick: open, onkeydown: e => { if (e.key === 'ArrowDown' || e.key === 'ArrowUp') open(e) } }, text, icon('down'))
  Object.defineProperty(b, 'value', { get: () => now, set: v => { now = v; show() } })
  show()
  return b
}

export function dialog(title, ...kids) {
  const d = h('dialog', { 'aria-label': title, onclose: () => { const t = $('toast'); if (d.contains(t)) document.body.append(t); d.remove() }, onclick: e => { if (e.target === d) d.close() } },
    h('header', {}, h('h2', {}, title), ibtn('x', T`關閉`, () => d.close())), h('div', { class: 'body' }, kids))
  document.body.append(d); d.showModal()
  return d
}

/** 會拿掉東西之前先問一次。 */
export function sure(title, text, word, go) {
  const d = dialog(title, h('p', { class: 'line' }, text), h('footer', {}, h('button', { class: 'btn main', type: 'button', onclick: () => { d.close(); go() } }, word)))
}

// ---------- 長清單 ----------
let lists = []
const drop = gone => { lists = lists.filter(l => !gone(l) || l.off()) }
/** 換頁之後：放掉不在畫面上的清單，並立刻排好新的，才捲得回原位。 */
export function settle() { drop(l => !l.box.isConnected); lists.forEach(l => l.fit()) }
export const listOf = el => { const box = el?.closest?.('.virtual'); return lists.find(l => l.box === box) }
/** 最愛改了：畫面外、已經讀過的那幾列也要跟著變。 */
export const loved = (id, on) => lists.forEach(l => l.box.loved?.(id, on))
export const redraw = () => lists.forEach(l => l.draw(true))
main.addEventListener('scroll', () => lists.forEach(l => l.draw()), { passive: true })
const sizes = new ResizeObserver(es => es.forEach(e => lists.find(l => l.box === e.target)?.fit()))

/** 補多少才落在整數的點上：開頭差半點的話，裡面的字與封面會各往不同的方向靠。瀏覽器以 1/64 點為單位，多一點才不會被捨去。 */
const snap = v => { v *= devicePixelRatio; const n = Math.round((Math.round(v) - v) * 64); return (n + Math.sign(n) * .1) / 64 / devicePixelRatio + 'px' }

/**
 * 只產生看得見的項目，五萬筆也只有幾十個元素。
 * `ids` 是 [種類, 全部編號]，全選時用。
 * `shape(寬)` 回傳 { cols, height }；高度含間距，每一列都一樣高。
 * 每一列的內容也隨寬度改變時，另外回傳 count（新的數量）與 fresh: true（全部重畫）。
 */
export function virtual(count, shape, make, cls, ids) {
  const inner = h('div', { class: cls }), box = Object.assign(h('div', { class: 'virtual' }, inner), { ids }), live = new Map()
  let cols = 1, height = 60, from = -1, to = -1, width = 0
  const me = {
    box, get count() { return count }, get cols() { return cols }, get height() { return height },
    fit(again) {
      if (box.clientWidth === width && !again || !box.clientWidth) return
      width = box.clientWidth; me.was = true
      inner.style.marginInline = 0; const x = snap(inner.getBoundingClientRect().left); inner.style.marginInline = `${x} calc(-1 * ${x})`
      const s = shape(width); ({ cols, height, count = count } = s)
      box.style.height = Math.ceil(count / cols) * height + 'px'
      inner.style.setProperty('--cols', cols); inner.style.setProperty('--row', height + 'px')
      if (s.fresh && inner.contains(document.activeElement)) main.focus({ preventScroll: true })
      from = to = -1; me.draw(s.fresh)
    },
    draw(force) {
      if (!width) return
      const top = main.getBoundingClientRect().top - box.getBoundingClientRect().top, view = main.clientHeight, rows = Math.ceil(count / cols)
      let a = Math.max(0, Math.min(rows, Math.floor((top - view / 2) / height))), b = Math.max(a, Math.min(rows, Math.ceil((top + view * 1.5) / height)))
      a *= cols; b = Math.min(count, b * cols)
      if (a === from && b === to && !force) return
      from = a; to = b
      if (force) live.clear()
      for (const [i, e] of live) if (i < a || i >= b) { if (e.contains(document.activeElement)) main.focus({ preventScroll: true }); e.remove(); live.delete(i) }
      let after = null
      for (let i = b - 1; i >= a; i--) {
        let e = live.get(i)
        if (!e) { e = make(i); e.dataset.i = i; live.set(i, e); inner.insertBefore(e, after) }
        after = e
      }
      if (force) inner.replaceChildren(...[...live].sort((x, y) => x[0] - y[0]).map(x => x[1]))
      // 只移動位置，不另成一層：留著的項目在畫布上沒有動，瀏覽器才不必每過一列就整片重畫
      inner.style.top = a / cols * height + 'px'; inner.style.marginTop = snap(main.scrollTop - top)
    },
    /** 換掉一個已經畫出來的項目。 */
    swap(i, e) { const old = live.get(i); if (!old) return; e.dataset.i = i; const on = old.contains(document.activeElement); old.replaceWith(e); live.set(i, e); if (on) me.focus(i) },
    shown: () => [from, to],
    focus(i) {
      i = Math.max(0, Math.min(count - 1, i))
      // 上下各有一塊被選單與播放列蓋住
      const pad = getComputedStyle(main), top = parseFloat(pad.scrollPaddingTop) || 0, view = main.clientHeight - (parseFloat(pad.scrollPaddingBottom) || 0)
      const y = box.getBoundingClientRect().top - main.getBoundingClientRect().top + Math.floor(i / cols) * height
      if (y < top) main.scrollTop += y - top; else if (y + height > view) main.scrollTop += y + height - view
      me.draw()
      live.get(i)?.querySelector('[data-focus]')?.focus({ preventScroll: true })
    },
    off() { sizes.unobserve(box) },
  }
  drop(l => l.was && !l.box.isConnected)
  lists.push(me); sizes.observe(box)
  return me
}
