// 播放清單與標籤：總覽、內容、加入與整理。條件編輯在 playlist-rule.js，匯入在 playlist-import.js。
import { h, icon, ibtn, act, queued, get, menu, dialog, toast, failure, virtual, listOf, time, long, main, send, once, memo, hook, REMOTE } from './ui.js'
import { playBtns, trackList, albumSet, card as albumCard, person, empty } from './items.js'
import { pickList, pickCards, pickable, picked, clearPicks, toggle } from './playlist-pick.js'
import { later, sortList, findDups, freeze, merge, removeLists, templates } from './playlist-tools.js'
import { overQueue } from './queue-drag.js'

const go = hash => { location.hash = hash }
const lit = (cover, view) => Object.assign(view, { air: cover })
const count = n => h('span', { class: 'count' }, n.toLocaleString(T.lang))
const btn = (t, onclick, cls = 'btn small') => h('button', { class: cls, type: 'button', onclick }, t)

// ---------- 對話框 ----------
/** 輸入一個名字。 */
export function ask(title, value, done, label = T`儲存`) {
  const input = h('input', { type: 'text', 'aria-label': T`名稱`, value, maxlength: '200', spellcheck: 'false' })
  const d = dialog(title, h('form', { class: 'ask', onsubmit: once(async () => { const v = input.value.trim(); if (v && await done(v)) d.close() }) }, input, h('button', { class: 'btn main' }, label)))
  input.select()
}

/** 選一個現有的，或打字新增一個；`list` 是 [編號, 名稱, 是否已加上]。沒有 `make` 就只能選。 */
function chooser(title, list, pick, make) {
  const box = h('div', { class: 'picks' }), input = h('input', { type: 'text', 'aria-label': T`名稱`, placeholder: T`名稱`, maxlength: '200', spellcheck: 'false', oninput: () => draw() })
  const draw = () => {
    const q = input.value.trim().toLowerCase(), hit = list.filter(x => x[1].toLowerCase().includes(q))
    box.replaceChildren(...hit.map(x => h('div', { class: 'pick' + (x[2] ? ' on' : '') }, h('button', { type: 'button', 'aria-pressed': x[2] == null ? null : String(x[2]), onclick: () => choose(x) }, h('span', {}, x[1])))))
    add.disabled = !q || list.some(x => x[1].toLowerCase() === q)
  }
  const choose = once(async x => { await pick(x); if (d.isConnected) draw() }), add = h('button', { class: 'btn main', hidden: !make }, T`新增`)
  const d = dialog(title, h('form', { onsubmit: once(async () => { if (add.disabled || !make) return; await make(input.value.trim()); if (d.isConnected) { input.value = ''; draw() } }) }, input, add), box)
  d.classList.add('match', 'chooser'); draw(); d.redraw = draw; if (make) input.focus(); else document.activeElement?.blur()
  return d
}

/** 把歌加進播放清單。`source` 和播放的來源寫法相同。 */
export async function addTo(source, done = () => {}) {
  const all = await get('/api/pl').catch(e => void toast(failure(e))); if (!all) return
  const d = chooser(T`加到播放清單`, all.lists.filter(l => !l.smart).map(l => [l.id, l.name]), async ([id, name]) => {
    const r = await send('/api/pl/' + id, { add: source }); if (!r) return
    d.close()
    if (r.dups) return repeated(id, name, source, r, done)
    toast(T`已加到「${name}」`); done()
  }, async name => { if (await send('/api/pl', { name, add: source })) { d.close(); toast(T`已加到「${name}」`); done() } })
}
function repeated(id, name, source, r, done) {
  const add = dup => once(async () => { const x = await send('/api/pl/' + id, { add: source, dup }); if (x) { d.close(); toast(T`已加到「${name}」`); done() } })
  const d = dialog(T`${r.dups.toLocaleString(T.lang)} 首已經在「${name}」`, h('div', { class: 'answers' }, r.dups < r.of && btn(T`略過重複`, add('skip'), 'btn main'), btn(T`全部加入`, add('all'), 'btn'), btn(T`取消`, () => d.close(), 'btn')))
}

/** 加上或拿掉標籤。只有一個對象時會標出已經有的。手機只能選現有的標籤，每按一次都可以復原。 */
export async function tagIt(kind, ids, done = () => {}) {
  const one = ids.length === 1, all = await get('/api/tags' + (one ? `?kind=${kind}&id=${ids[0]}` : '')).catch(e => void toast(failure(e))); if (!all) return
  if (REMOTE && !all.length) return toast(T`還沒有標籤`)
  const list = all.map(t => [t.id, t.name, !!t.on])
  const set = async (x, back) => {
    if (!await send('/api/tags/' + x[0], { kind, ids, on: !x[2] })) return
    x[2] = !x[2]; if (!REMOTE) return
    if (back === true) return d.isConnected ? d.redraw() : done()
    toast(x[2] ? T`已加上「${x[1]}」` : T`已拿掉「${x[1]}」`, [T`復原`, () => set(x, true)])
  }
  const d = chooser(T`標籤`, list, set, !REMOTE && (async name => { const r = await send('/api/tags', { name, kind, ids }); if (r) list.unshift([r.id, name, true]) }))
  d.addEventListener('close', () => { if (list.some(x => x[2]) || one) done() })
}
/** 專輯與人物頁上的標籤。 */
export function tagLine(kind, id) {
  const box = h('div', { class: 'chips' })
  box.fill = () => get(`/api/tags?kind=${kind}&id=${id}`).then(l => box.replaceChildren(...l.filter(t => t.on).map(t => chip(t)))).catch(() => {})
  box.fill()
  return box
}
const chip = (t, n) => h('a', { class: 'chip', href: '#/tag/' + t.id, 'data-focus': '' }, icon('tag'), t.name, n > 0 && h('small', {}, n.toLocaleString(T.lang)))

/** 能不能改清單：電腦上都可以，手機要在電腦上另外開。 */
export const mayAdd = () => !REMOTE || !!hook.lists?.()
/** 選單裡共用的幾項。 */
export const listItems = (source, kind, id, done) => !mayAdd() ? [] : [[T`稍後播放`, () => later(source)], [T`加到播放清單`, () => addTo(source)], [T`標籤`, () => tagIt(kind, [id], done)]]

// ---------- 總覽 ----------
const tile = l => h('div', { class: 'cover tile' + (l.covers?.length > 3 ? ' four' : '') }, l.covers?.length ? l.covers.slice(0, l.covers.length > 3 ? 4 : 1).map(c => h('img', { src: `/cover/${c}_s.jpg`, alt: '', loading: 'lazy', decoding: 'async' })) : icon(l.smart ? 'smart' : 'list'))
const card = (l, ctx, i) => pickable(h('article', { class: 'card', oncontextmenu: e => { if (!REMOTE) menu(e, [[T`選取`, () => toggle(ctx, i)], ...listMenu(l)]) } },
  h('div', { class: 'art' }, h('a', { href: '#/list/' + l.id, tabindex: '-1', 'aria-hidden': 'true' }, tile(l)), l.n !== 0 && ibtn('play', T`播放 ${l.name}`, () => act('play', { list: l.id }), { class: 'go', tabindex: '-1' })),
  h('a', { class: 'title', href: '#/list/' + l.id, title: l.name, 'data-focus': '' }, l.name), h('div', { class: 'by' }, l.smart ? T`智慧清單` : T`${l.n.toLocaleString(T.lang)} 首`)), REMOTE ? null : ctx, i)
const grid = (list, ctx) => virtual(list.length, w => { const phone = w < 560, m = phone ? 133 : 170, g = phone ? 14 : 20, cols = Math.max(phone ? 2 : 1, Math.floor((w + g) / (m + g))); return { cols, height: Math.round((w - g * (cols - 1)) / cols) + (phone ? 68 : 78) } }, i => card(list[i], ctx, i), 'grid').box

/** 改名；手機上另外給一次復原。 */
const rename = l => ask(T`改名`, l.name, async name => {
  const at = '/api/pl/' + l.id, r = await send(at, { name })
  if (r && REMOTE && name !== l.name) toast(T`已改名為「${name}」`, [T`復原`, () => send(at, { name: l.name })])
  return r
})
function listMenu(l) {
  const src = { list: l.id }
  return [[T`下一首播放`, () => act('add', { ...src, next: true })], [T`加到佇列`, () => queued(src)], ...(hook.more?.(src) || []), mayAdd() && [T`加到播放清單`, () => addTo(src)], mayAdd() && [T`改名`, () => rename(l)],
    ...(REMOTE ? [] : l.smart ? [[T`存成一般清單`, () => freeze(l)]] : [[T`排序`, () => sortList(l)], [T`找出重複`, () => findDups(l)]]),
    !REMOTE && [T`匯出 M3U8`, () => h('a', { href: `/api/pl/${l.id}/m3u8`, download: l.name.replace(/[\\/:*?"<>|]/g, '_') + '.m3u8' }).click()], !REMOTE && [T`刪除`, () => remove(l)]]
}
async function remove(l) {
  // 先離開這一頁：刪除的通知一到，畫面就會重讀
  if (location.hash === '#/list/' + l.id) go('#/lists')
  if (!await send('/api/pl/' + l.id, { delete: true })) return
  toast(T`已刪除「${l.name}」`, [T`復原`, () => send('/api/pl/' + l.id, { delete: false })])
}
/** 可以復原的東西，一列一個按鈕。 */
async function undoable(title, url, none, row) {
  const box = h('div', { class: 'undo' }), draw = async () => { const l = (await get(url)); const all = Array.isArray(l) ? l : l.batches; box.replaceChildren(...(all.length ? all.map(x => h('div', {}, h('span', {}, x.name), h('small', {}, [x.tag && T`標籤`, new Date((x.gone || x.at) * 1000).toLocaleDateString(T.lang)].filter(Boolean).join('　')), btn(T`復原`, async () => { await row(x); draw().catch(e => toast(failure(e))) }))) : [empty(none)])) }
  try { await draw(); dialog(title, box) } catch (e) { toast(failure(e)) }
}

async function lists() {
  const r = await get('/api/pl'), make = () => ask(T`新增播放清單`, '', async name => { const x = await send('/api/pl', { name }); if (x) go('#/list/' + x.id); return !!x }, T`新增`)
  const some = ids => r.lists.filter(l => ids.includes(l.id)), ctx = pickCards(r.lists.map(l => l.id), [[T`加到佇列`, async ids => { for (const id of ids) if (!await act('add', { list: id })) return; clearPicks() }], [T`合併`, ids => merge(some(ids), clearPicks)], [T`刪除`, ids => { const l = some(ids); clearPicks(); removeLists(l) }]])
  return [h('div', { class: 'head' }, h('h1', {}, T`播放清單`), count(r.lists.length), !REMOTE && h('div', { class: 'tools' }, btn(T`新增`, make), btn(T`智慧清單`, templates), h('a', { class: 'btn small', href: '#/import' }, T`匯入`),
    ibtn('more', T`更多`, e => menu(e, [[T`最近刪除`, () => undoable(T`最近刪除`, '/api/pl/trash', T`沒有刪除的清單或標籤`, x => send((x.tag ? '/api/tags/' : '/api/pl/') + x.id, { delete: false }))], [T`匯入紀錄`, () => undoable(T`匯入紀錄`, '/api/pl', T`沒有匯入紀錄`, x => send('/api/pl/batch/' + x.id, { undo: true }))]]), { class: 'btn small dots' }))),
    r.tags.length > 0 && h('div', { class: 'chips' }, r.tags.map(t => chip(t, t.tracks + t.albums + t.people))),
    r.lists.length ? grid(r.lists, ctx) : empty(T`還沒有播放清單`)]
}

// ---------- 內容 ----------
const kept = { key: '', known: new Map() }
/** 重新整理同一頁時沿用讀過的歌，畫面才不會閃。 */
const known = key => { if (kept.key !== key) { kept.key = key; kept.known = new Map() } return kept.known }
export const forget = () => kept.known.clear()
/** 重新掃描、改了條件之後會變的頁面。 */
let smart = null
export const isSmart = () => smart !== null && location.hash === '#/list/' + smart

/** 暫時找不到檔案的歌。 */
function lostRow(x, items, grip) {
  return h('div', { class: 'row cov lost', oncontextmenu: e => { if (items.length) menu(e, items) } }, h('button', { class: 'num', type: 'button', disabled: true, 'aria-label': T`找不到檔案` }, h('div', { class: 'cover nocover' }), icon('gone')),
    h('div', { class: 'what' }, h('div', { class: 't', lang: 'ja', title: x.title }, x.title || T`？`), h('div', { class: 'who', lang: 'ja' }, x.artist)), h('div', { class: 'who comp' }, T`找不到檔案`), grip || h('span'), h('span', { class: 'time' }, x.dur ? time(x.dur) : ''),
    items.length ? ibtn('more', T`更多`, e => menu(e, items), { class: 'more' }) : h('span'))
}

async function list(id) {
  const v = await get('/api/pl/' + id), src = { list: v.id }, own = v.items && !REMOTE, n = v.ids.length, at = '/api/pl/' + v.id
  smart = v.smart ? v.id : null
  const drop = async rows => {
    const items = rows.map(i => v.items[i])
    if (!await send(at, { remove: items })) return false
    toast(T`已移除 ${items.length.toLocaleString(T.lang)} 首`, [T`復原`, () => send(at, { restore: items })])
  }
  const move = (rows, to) => { // 放到第 to 列之前；to 是總數時放到最後
    const set = new Set(rows); while (to < n && set.has(to)) to++
    return send(at, { move: rows.map(i => v.items[i]), before: to < n ? v.items[to] : null })
  }
  // 手機：把第 i 項移到第 to 項之前；復原就是移回原本的下一項之前
  const hand = REMOTE && v.items && mayAdd(), carry = async (i, to) => { if (to !== i && to !== i + 1 && await move([i], to)) toast(T`已換順序`, [T`復原`, () => move([i], i + 1)]) }
  const sorting = hand && n > 1 && memo.now.sort, sort = on => { memo.now.sort = on; dispatchEvent(new Event('rondo:reload')) }, grip = sorting ? (i, name) => hook.row(name, i, { box, count: n, move: carry }) : null
  const ctx = pickList(v.ids, own && drop, own && { move, drop, count: n }), mine = i => own ? [i > 0 && [T`移到最前面`, () => move([i], 0)], i < n - 1 && [T`移到最後面`, () => move([i], n)], [T`選取`, () => toggle(ctx, i)], [T`從清單移除`, () => drop([i])]] : hand ? [i > 0 && [T`移到最前面`, () => carry(i, 0)], i < n - 1 && [T`移到最後面`, () => carry(i, n)], [T`從清單移除`, () => drop([i])]] : []
  const box = n ? trackList(v.ids, src, { ctx, known: known('list' + id), item: i => v.items?.[i], menu: mine, grip, lost: i => lostRow(v.lost?.[i] || {}, mine(i).filter(Boolean), grip?.(i, v.lost?.[i]?.title || '')) }) : empty(T`還沒有曲目`)
  if (own && n) { sortable(box, ctx, move); box.addEventListener('keydown', e => {
    const i = +e.target.closest('[data-i]')?.dataset.i; if (Number.isNaN(i)) return
    const step = e.altKey && { ArrowUp: -1, ArrowDown: 1 }[e.key]
    if (step && i + step >= 0 && i + step < n) { e.preventDefault(); e.stopPropagation(); after = i + step; move([i], step < 0 ? i - 1 : i + 2) }
    else if (e.key === 'Delete') { e.preventDefault(); after = Math.min(i, n - 2); drop(ctx.on.size ? picked(ctx) : [i]).then(clearPicks) }
  }) }
  const back = after; after = null
  if (back !== null) requestAnimationFrame(() => listOf(box)?.focus(back))
  return lit(v.covers[0], [h('div', { class: 'head' }, h('h1', {}, v.name), h('span', { class: 'count' }, T`${n.toLocaleString(T.lang)} 首　${long(v.dur)}`)),
    n > 0 || v.smart || mayAdd() ? playBtns(src, sorting && btn(T`完成`, () => sort(false), 'btn'), v.smart && !REMOTE && h('a', { class: 'btn', href: '#/rule/' + v.id }, T`條件`), ibtn('more', T`更多`, e => menu(e, [hand && n > 1 && !sorting && [T`換順序`, () => sort(true)], ...listMenu(v)]), { class: 'btn dots' })) : null, box])
}
/** 用鍵盤移動之後，重新畫好時要選在哪一列。 */
let after = null

/** 拖曳排序。用指標事件，不用網頁的拖放：外殼會攔走拖放事件。 */
function sortable(box, ctx, move) {
  const line = h('div', { class: 'here', hidden: true })
  let from = null, y0 = 0, to = 0, at = 0, timer, on = false
  box.append(line)
  const place = () => {
    const y = at - box.getBoundingClientRect().top, { height } = listOf(box)
    to = Math.max(0, Math.min(ctx.ids.length, Math.round(y / height))); line.style.transform = `translateY(${to * height - 1}px)`
  }
  const stop = () => { clearInterval(timer); removeEventListener('pointermove', go); removeEventListener('pointerup', up); removeEventListener('pointercancel', stop); removeEventListener('keydown', esc, true); line.hidden = true; document.body.classList.remove('sorting'); from = null; on = false }
  const esc = e => { if (e.key === 'Escape') { e.stopPropagation(); stop() } }
  const go = e => {
    at = e.clientY
    if (!on) {
      if (Math.abs(at - y0) < 6) return
      on = true; line.hidden = false; document.body.classList.add('sorting'); getSelection()?.removeAllRanges()
      // 拖到上下邊緣時自己捲動
      timer = setInterval(() => { const r = main.getBoundingClientRect(), up = at - r.top - 110, down = at - r.bottom + 160, d = up < 0 ? up : down > 0 ? down : 0; if (d) main.scrollTop += Math.max(-30, Math.min(30, d / 3)); place() }, 16)
    }
    place()
  }
  const up = e => {
    if (overQueue(e)) return stop()
    const rows = ctx.on.has(from) ? picked(ctx) : [from], ok = on, dest = to; stop()
    if (!ok) return
    // 放開時的那一下不算點擊
    const eat = e => { e.preventDefault(); e.stopPropagation() }; addEventListener('click', eat, true); setTimeout(() => removeEventListener('click', eat, true))
    if (rows.length === 1 && (dest === rows[0] || dest === rows[0] + 1)) return
    clearPicks(); move(rows, dest)
  }
  box.addEventListener('pointerdown', e => {
    const row = e.target.closest('[data-i]')
    if (e.button || e.pointerType === 'touch' || !row || e.target.closest('.more, .heart') || e.ctrlKey || e.metaKey || e.shiftKey) return
    from = +row.dataset.i; y0 = e.clientY
    addEventListener('pointermove', go); addEventListener('pointerup', up); addEventListener('pointercancel', stop); addEventListener('keydown', esc, true)
  })
  box.addEventListener('dragstart', e => e.preventDefault())
}

// ---------- 標籤 ----------
async function tag(id) {
  const v = await get('/api/tags/' + id), src = { tag: v.id }, at = '/api/tags/' + v.id, n = v.ids.length
  const off = async (kind, ids) => { if (!await send(at, { kind, ids, on: false })) return false; toast(T`已拿掉「${v.name}」`, [T`復原`, () => send(at, { kind, ids, on: true })]) }
  const ctx = pickList(v.ids, !REMOTE && (rows => off('track', rows.map(i => v.ids[i]).filter(Boolean))))
  const more = ibtn('more', T`更多`, e => menu(e, [[T`下一首播放`, () => act('add', { ...src, next: true })], [T`加到佇列`, () => queued(src)], ...(hook.more?.(src) || []), mayAdd() && [T`加到播放清單`, () => addTo(src)], !REMOTE && [T`改名`, () => ask(T`改名`, v.name, name => send(at, { name }))],
    !REMOTE && [T`刪除`, async () => { go('#/lists'); if (await send(at, { delete: true })) { toast(T`已刪除「${v.name}」`, [T`復原`, () => send(at, { delete: false })]) } }]]), { class: 'btn dots' })
  return lit(v.albums.find(a => a.cover)?.cover, [h('div', { class: 'head' }, h('h1', {}, v.name), h('span', { class: 'count' }, T`${v.n.toLocaleString(T.lang)} 首`)), playBtns(src, more),
    v.albums.length > 0 && albumSet(T`專輯`, v.albums, l => h('div', { class: 'strip' }, l.slice(0, 24).map(a => albumCard(a))), 24), v.people.length > 0 && h('section', {}, h('h2', {}, T`人物`), h('div', { class: 'strip people' }, v.people.map(p => person(p)))),
    v.gone.length > 0 && h('section', {}, h('h2', {}, T`找不到`), h('div', { class: 'names', lang: 'ja' }, v.gone.map(x => h('span', { class: 'past' }, x.name)))),
    n > 0 && [h('h2', {}, T`曲目`), trackList(v.ids, src, { ctx, known: known('tag' + id), menu: i => !mayAdd() ? [] : [!REMOTE && [T`選取`, () => toggle(ctx, i)], [T`拿掉標籤`, () => off('track', [v.ids[i]])]], lost: i => lostRow(v.lost[i] || {}, []) })],
    !n && !v.albums.length && !v.people.length && !v.gone.length && empty(T`還沒有加上這個標籤的內容`)])
}

export const listPages = { lists, list, tag }
