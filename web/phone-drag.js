// 手機上換順序：按住把手拖曳，點一下把手開選單。清單與佇列共用。
import { $, h, act, ibtn, menu, closePop, listOf, main } from './ui.js'
import { state } from './player.js'

const line = h('div', { class: 'here' }), queue = $('queue')
let now = null
/** 手指還按著把手：畫面先不重畫，不然會拖到別首。 */
export const moving = () => !!now

/** `o`：`box` 放項目的、`pane` 會捲動的、`spot(y)` 換算成移到第幾項之前並放好線、`drop(to)`。只有把手擋住捲動，其他地方照常。 */
function grip(name, items, o) {
  const b = ibtn('grip', T`移動 ${name}`, e => menu(e, items()), { class: 'grip' })
  b.addEventListener('contextmenu', e => { e.preventDefault(); e.stopPropagation() })
  b.addEventListener('pointerdown', e => { if (e.isPrimary && !e.button) hold(e, b.parentNode, o()) })
  return b
}

function hold(e, row, { box, pane, spot, drop }) {
  const id = e.pointerId, x0 = e.clientX, y0 = e.clientY, quit = new AbortController(), on = (t, f) => addEventListener(t, f, { signal: quit.signal, capture: true })
  let y = y0, to = null, timer, ghost
  now = quit
  const stop = () => { quit.abort(); clearInterval(timer); line.remove(); ghost?.remove(); document.body.classList.remove('sorting'); now = null }
  const place = () => { if (!box.isConnected) return stop(); to = spot(y); ghost.style.top = y - ghost.offsetHeight / 2 + 'px' }
  const lift = () => {
    closePop(); document.body.classList.add('sorting'); getSelection()?.removeAllRanges()
    const r = row.getBoundingClientRect(); ghost = h('div', { class: 'ghost', 'aria-hidden': 'true', style: `left:${r.left}px;width:${r.width}px` }, row.cloneNode(true)); document.body.append(ghost)
    // 長清單只留看得見的幾列，按住的那一列捲出去就沒了，改由外框接著收
    try { box.setPointerCapture(id) } catch { /* 手指剛好放開 */ }
    // 拖到上下邊緣時自己捲動；清單上下各有一塊被選單與播放列蓋住
    const s = getComputedStyle(pane), pad = k => parseFloat(s['scrollPadding' + k]) || 0
    timer = setInterval(() => {
      const r = pane.getBoundingClientRect(), up = y - r.top - pad('Top') - 44, down = y - r.bottom + pad('Bottom') + 44, d = up < 0 ? up : down > 0 ? down : 0
      if (d) { pane.scrollTop += Math.max(-24, Math.min(24, d / 3)); place() } else if (!box.isConnected) stop()
    }, 16)
  }
  on('pointermove', e => { if (e.pointerId !== id) return; y = e.clientY; if (!ghost) { if (Math.hypot(y - y0, e.clientX - x0) < 6) return; lift() } place() })
  on('pointerup', e => {
    if (e.pointerId !== id) return
    const at = to; stop(); if (at === null) return
    // 放開時的那一下不算點擊
    const eat = e => { e.preventDefault(); e.stopPropagation() }; addEventListener('click', eat, true); setTimeout(() => removeEventListener('click', eat, true), 60)
    drop(at)
  })
  on('pointercancel', e => { if (e.pointerId === id) stop() })
  // 沒收到放開（按住的那一列剛好被換掉）：下一次按下時收掉
  on('pointerdown', e => { if (e.isPrimary) stop() })
  on('keydown', e => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); stop() } })
  document.addEventListener('visibilitychange', stop, { signal: quit.signal })
}

/** 四種移法，`move(to)` 是移到第 `to` 項之前。 */
const steps = (i, n, move) => [i > 0 && [T`上移`, () => move(i - 1)], i < n - 1 && [T`下移`, () => move(i + 2)], i > 0 && [T`移到最前面`, () => move(0)], i < n - 1 && [T`移到最後面`, () => move(n)]]

/** 播放清單的一列；`own` 是 { box, count, move(i, to) }。 */
export const rowGrip = (name, i, own) => grip(name, () => steps(i, own.count, to => own.move(i, to)), () => ({
  box: own.box, pane: main, drop: to => own.move(i, to),
  spot(y) {
    const { height } = listOf(own.box), to = Math.max(0, Math.min(own.count, Math.round((y - own.box.getBoundingClientRect().top) / height)))
    if (line.parentNode !== own.box) own.box.append(line)
    line.style.transform = `translateY(${to * height - 1}px)`
    return to
  },
}))

/** 佇列的一列。佇列只記歌，所以連目標那首的編號一起送，位置過時了也認得出來。 */
export function queueGrip(t, i) {
  const move = to => {
    if (to === i || to === i + 1) return
    const next = queue.querySelector(`.qi[data-n="${to}"]`)
    act('move', { index: i, id: t.id, to, before: to >= state.count ? null : next ? +next.dataset.id : undefined })
  }
  // 正在播的在前面，移到最前面等於已經播過，所以改成下一首
  return grip(t.title, () => steps(i, state.count, move).map(x => x?.[0] !== T`移到最前面` ? x : i !== state.index && i !== state.index + 1 && [T`下一首播放`, () => move(state.index + 1)]), () => ({
    box: queue, pane: queue, drop: move,
    spot(y) {
      const all = [...queue.querySelectorAll('.qi')], next = all.find(q => { const r = q.getBoundingClientRect(); return y < r.top + r.height / 2 })
      if (!all.length) return i
      line.style.transform = ''; if (next) next.before(line); else all.at(-1).after(line)
      return next ? +next.dataset.n : +all.at(-1).dataset.n + 1
    },
  }))
}
