// 問題報告與播放體檢（`of` 是 play）：先看完整內容，按了儲存才寫成檔案。
import { h, get, dialog, toast, failure } from './ui.js'

const guard = f => () => f().catch(e => toast(failure(e)))

export const report = of => guard(async () => {
  const { id, text } = await get('/api/report' + (of ? '?of=' + of : ''))
  const save = h('button', { class: 'btn main', type: 'button', onclick: guard(async () => {
    save.disabled = true
    try {
      const r = await fetch('/api/report', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id }) }), v = await r.json()
      if (!r.ok) throw Error(v.error)
      if (v.saved) { d.close(); toast(T`已儲存`) }
    } finally { save.disabled = false }
  }) }, T`儲存`)
  const d = dialog(of ? T`播放體檢` : T`問題報告`, h('pre', { class: 'report', tabindex: '0', 'aria-label': T`內容` }, text), save)
})()
