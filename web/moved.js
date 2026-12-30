// 音樂資料夾換了位置：最愛、播放紀錄、配對跟著過去。
import { h, dialog, toast, failure } from './ui.js'
import { pick, clean } from './welcome.js'

const send = async body => {
  const r = await fetch('/api/folders/move', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }), v = await r.json()
  if (!r.ok) throw Error(v.error)
  return v
}

export async function moveFolder(from, window, done) {
  const box = h('div', { class: 'move' }), fail = e => toast(failure(e))
  let d
  const ask = async to => {
    const { all, here } = await send({ from, to })
    const go = h('button', { class: 'btn main', type: 'button', onclick: async () => {
      go.disabled = true
      try { await send({ from, to, do: true }); d.close(); done() } catch (e) { fail(e); go.disabled = false }
    } }, T`更改`)
    box.replaceChildren(h('p', {}, to), h('p', {}, T`找到 ${here.toLocaleString(T.lang)} / ${all.toLocaleString(T.lang)} 首`), go)
    d ||= dialog(T`更改位置`, box)
    go.focus()
  }
  try {
    if (window) { const p = await pick(); return p && await ask(p) }
    const input = h('input', { type: 'text', 'aria-label': T`新的位置`, spellcheck: 'false', value: from })
    box.append(h('form', { onsubmit: e => { e.preventDefault(); ask(clean(input.value)).catch(fail) } }, input, h('button', { class: 'btn main' }, T`下一步`)))
    d = dialog(T`更改位置`, box); input.focus()
  } catch (e) { fail(e) }
}
