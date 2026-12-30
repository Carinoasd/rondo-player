// 佇列的拖曳：在佇列裡換位置，或把畫面上的歌拖進打開的佇列。用指標事件，外殼會攔走網頁的拖放。
import { $, h, act, REMOTE } from './ui.js'
import { picked, clearPicks } from './playlist-pick.js'

const box = $('queue'), line = h('div', { class: 'here' })
let from = null, x0 = 0, y0 = 0, x = 0, y = 0, on = false, to = null, timer
/** 指標是不是在打開的佇列上；清單自己的排序要讓給它。 */
export const overQueue = e => { const r = box.getBoundingClientRect(); return !box.hidden && e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom }
export const dragging = () => on

function place() {
  to = null
  if (!overQueue({ clientX: x, clientY: y })) return line.remove()
  const all = [...box.querySelectorAll('.qi')], next = all.find(q => { const r = q.getBoundingClientRect(); return y < r.top + r.height / 2 })
  if (!all.length) { to = 0; return }
  to = next ? +next.dataset.n : +all.at(-1).dataset.n + 1
  if (next) next.before(line); else all.at(-1).after(line)
}
function go(e) {
  x = e.clientX; y = e.clientY
  if (!on) {
    if (Math.hypot(x - x0, y - y0) < 6) return
    on = true; document.body.classList.add('sorting'); getSelection()?.removeAllRanges()
    timer = setInterval(() => { if (!overQueue({ clientX: x, clientY: y })) return; const r = box.getBoundingClientRect(), up = y - r.top - 60, down = y - r.bottom + 60, d = up < 0 ? up : down > 0 ? down : 0; if (d) { box.scrollTop += Math.max(-24, Math.min(24, d / 3)); place() } }, 16)
  }
  place()
}
function stop() {
  clearInterval(timer); line.remove(); on = false; from = null; document.body.classList.remove('sorting')
  removeEventListener('pointermove', go); removeEventListener('pointerup', up); removeEventListener('pointercancel', stop); removeEventListener('keydown', esc, true)
}
const esc = e => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); stop() } }
function up() {
  const f = from, at = to, ok = on; stop()
  if (!ok) return
  // 放開時的那一下不算點擊
  const eat = e => { e.preventDefault(); e.stopPropagation() }; addEventListener('click', eat, true); setTimeout(() => removeEventListener('click', eat, true))
  if (at === null) return
  if (f.ctx) {
    const ids = (f.ctx.on.has(f.at) ? picked(f.ctx) : [f.at]).map(i => f.ctx.ids[i]).filter(Boolean)
    if (ids.length) { clearPicks(); act('add', { ids, at }) }
  } else if (at !== f.n && at !== f.n + 1) act('move', { index: f.n, id: f.id, to: at })
}
if (!REMOTE) {
  addEventListener('pointerdown', e => {
    if (e.button || e.pointerType === 'touch' || e.ctrlKey || e.metaKey || e.shiftKey || box.hidden || !e.target.closest) return
    const q = e.target.closest('.qi'), row = e.target.closest('#main .row')
    if (e.target.closest('.more, .heart, .x')) return
    if (q) from = { n: +q.dataset.n, id: +q.dataset.id }; else if (row?.ctx?.songs) from = { ctx: row.ctx, at: row.at }; else return
    x0 = e.clientX; y0 = e.clientY
    addEventListener('pointermove', go); addEventListener('pointerup', up); addEventListener('pointercancel', stop); addEventListener('keydown', esc, true)
  })
  addEventListener('dragstart', e => { if (from) e.preventDefault() })
}
