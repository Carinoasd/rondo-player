// 在曲目清單裡多選：Ctrl 點一首、Shift 點一段，選好之後在播放列上方操作。
import { h, ibtn, act, queued, redraw, REMOTE } from './ui.js'
import { addTo, tagIt } from './playlist.js'
import { fixMany, stopPicking } from './edit.js'
import { moreFor } from './playlist-tools.js'

let cur = null, bar = null
/** 一份可以選的曲目清單；`remove` 是「移除」按鈕要做的事，沒有就不放；`own` 是自己的清單才有的移動。 */
export const pickList = (ids, remove, own) => ({ ids, remove, own, songs: true, on: new Set(), last: -1 })
/** 一批可以選的清單；`tools` 是 [文字, 函式]，函式拿到選的那幾份。 */
export const pickCards = (ids, tools) => ({ ids, tools, on: new Set(), last: -1 })
export const picking = () => !!cur
export const picked = ctx => [...ctx.on].sort((a, b) => a - b)

export function clearPicks() {
  if (!cur) return
  cur.on.clear(); cur = null; bar?.remove(); bar = null; document.body.classList.remove('picking'); paint()
}
function paint() {
  document.querySelectorAll('.row.sel, .card.sel').forEach(r => { if (!cur || r.ctx !== cur || !cur.on.has(r.at)) mark(r, false) })
  if (cur) document.querySelectorAll('.row, .card').forEach(r => { if (r.ctx === cur && cur.on.has(r.at)) mark(r, true) })
}
const mark = (r, on) => { r.classList.toggle('sel', on); r.setAttribute('aria-selected', String(on)) }

function show() {
  if (!cur.on.size) return clearPicks()
  const list = cur, ids = () => picked(list).map(i => list.ids[i]).filter(Boolean), done = f => async () => { if (await f() !== false) clearPicks() }, b = (t, f) => h('button', { type: 'button', onclick: f }, t)
  document.body.classList.add('picking')
  const next = list.tools ? h('div', { id: 'picked', role: 'toolbar', 'aria-label': T`選取的清單` }, h('b', { role: 'status' }, T`${list.on.size.toLocaleString(T.lang)} 份`), list.tools.map(([t, f]) => b(t, () => f(ids()))), b(T`取消`, clearPicks))
    : h('div', { id: 'picked', role: 'toolbar', 'aria-label': T`選取的曲目` }, h('b', { role: 'status' }, T`${list.on.size.toLocaleString(T.lang)} 首`),
    b(T`播放`, done(() => act('play', { ids: ids() }))), b(T`加到佇列`, done(() => queued({ ids: ids() }))), b(T`加到清單`, () => addTo({ ids: ids() }, clearPicks)), b(T`標籤`, () => tagIt('track', ids(), clearPicks)), b(T`更正`, () => fixMany('track', [...new Set(ids())], clearPicks)), b(T`全選`, pickAll),
    list.remove && b(T`移除`, done(() => list.remove(picked(list)))), ibtn('more', T`更多`, e => moreFor(ids(), picked(list), list.own, clearPicks)(e)), b(T`取消`, clearPicks))
  bar?.replaceWith(next); if (!bar) document.body.append(next)
  bar = next; paint()
}
export function toggle(ctx, i, span) {
  stopPicking()
  if (cur !== ctx) { clearPicks(); cur = ctx }
  if (span && ctx.last >= 0) for (let k = Math.min(i, ctx.last); k <= Math.max(i, ctx.last); k++) ctx.on.add(k)
  else if (ctx.on.has(i)) ctx.on.delete(i); else ctx.on.add(i)
  ctx.last = i; show()
}
export function pickAll() { if (cur) { cur.ids.forEach((_, i) => cur.on.add(i)); show(); redraw() } }

/** 讓一列可以選。 */
export function pickable(row, ctx, i) {
  row.ctx = ctx; row.at = i
  if (REMOTE || !ctx) return row
  if (ctx.on.has(i)) mark(row, true)
  // 在按鈕與連結之前先看：按著 Ctrl 點歌名是選取，不是換頁
  row.addEventListener('click', e => {
    const mod = e.ctrlKey || e.metaKey || e.shiftKey
    if (!mod && (!cur || cur !== ctx || e.target.closest('.more, .heart'))) return
    e.preventDefault(); e.stopPropagation(); toggle(ctx, i, e.shiftKey)
  }, true)
  return row
}
