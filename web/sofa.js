// 耳機模擬喇叭：交叉饋送的強弱，或使用者自己加入的 SOFA 檔。
import { h, ibtn, post, choose, toast, failure, sure } from './ui.js'
import { pickOne } from './items.js'

const base64 = f => new Promise((ok, no) => { const r = new FileReader(); r.onload = () => ok(String(r.result).split(',')[1] || ''); r.onerror = () => no(Error(T`讀不到檔案`)); r.readAsDataURL(f) })

export function speakers(q, reload) {
  const using = q.sofas.find(s => s.id === q.sofa), levels = [[0, T`關閉|不用`], [1, T`弱`], [2, T`中`], [3, T`強`]]
  // 檔名長短不一定，有檔案時改用下拉
  const pick = q.sofas.length
    ? choose(T`耳機模擬喇叭`, [...levels, ...q.sofas.map(s => ['s' + s.id, s.name])], using ? 's' + q.sofa : q.cross, async () => { await post('/api/eq', pick.value[0] === 's' ? { sofa: +pick.value.slice(1) } : { cross: +pick.value }); reload() })
    : pickOne(T`耳機模擬喇叭`, levels, q.cross, to => post('/api/eq', { cross: to }))
  const file = h('input', { type: 'file', accept: '.sofa', hidden: true, 'aria-label': T`選擇 SOFA 檔`, onchange: async () => {
    const f = file.files[0]
    if (!f) return
    if (f.size > q.sofa_size) { file.value = ''; return toast(T`這個檔案太大了`) }
    add.disabled = true; add.textContent = T`讀取中`
    try {
      const r = await fetch('/api/sofa', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name: f.name.replace(/\.sofa$/i, ''), data: await base64(f) }) })
      if (!r.ok) throw Error((await r.json().catch(() => ({}))).error || T`沒有加入，請再試一次`)
      reload()
    } catch (x) { toast(failure(x)); add.disabled = false; add.textContent = T`加入 SOFA 檔`; file.value = '' }
  } })
  const add = h('button', { class: 'btn small', type: 'button', onclick: () => file.click() }, T`加入 SOFA 檔`)
  return h('div', { class: 'one' }, pick, add, file, using && ibtn('x', T`移除 ${using.name}`, () => sure(T`移除 SOFA 檔`, using.name, T`移除`, async () => { await post('/api/eq', { drop_sofa: using.id }); reload() })))
}
