// 等化器：曲線、頻段、匯入。設定跟著目前的輸出裝置。
import { h, ibtn, get, toast, failure, dialog, choose, once } from './ui.js'
import { state } from './player.js'

const KINDS = T.words([['peak', '峰值'], ['low', '低頻'], ['high', '高頻']]), RATE = 44100, W = 900, H = 260, TOP = 18
const svg = (tag, attrs, ...kids) => { const e = document.createElementNS('http://www.w3.org/2000/svg', tag); for (const k in attrs) e.setAttribute(k, attrs[k]); e.append(...kids); return e }

/** 一個頻段在某個頻率的增益；公式和播放時的濾鏡相同（RBJ）。 */
function gain(b, at, rate = RATE) {
  const a = 10 ** (b.g / 40), w = 2 * Math.PI * b.f / rate, c = Math.cos(w), al = Math.sin(w) / (2 * b.q), s = 2 * Math.sqrt(a) * al, p = a + 1, m = a - 1
  const [n, d] = b.kind === 'peak' ? [[1 + al * a, -2 * c, 1 - al * a], [1 + al / a, -2 * c, 1 - al / a]]
    : b.kind === 'low' ? [[a * (p - m * c + s), 2 * a * (m - p * c), a * (p - m * c - s)], [p + m * c + s, -2 * (m + p * c), p + m * c - s]]
      : [[a * (p + m * c + s), -2 * a * (m + p * c), a * (p + m * c - s)], [p - m * c + s, 2 * (m - p * c), p - m * c - s]]
  const x = 2 * Math.PI * at / rate, power = k => (k[0] + k[1] * Math.cos(x) + k[2] * Math.cos(2 * x)) ** 2 + (k[1] * Math.sin(x) + k[2] * Math.sin(2 * x)) ** 2
  return 10 * Math.log10(power(n) / power(d))
}
const sum = (s, at, rate) => s.bands.reduce((t, b) => t + (b.on ? gain(b, at, rate) : 0), 0)
const auto = s => { let top = 0; for (const rate of [44100, 192000]) { const end = rate / 2 - 1; for (let i = 0; i <= 960; i++) top = Math.max(top, sum(s, 10 * (end / 10) ** (i / 960), rate)); for (const b of s.bands) top = Math.max(top, sum(s, b.f, rate)) } return top ? -Math.ceil(top * 10) / 10 : 0 }
const px = f => Math.log10(f / 20) / 3 * W, py = g => H / 2 - g / TOP * (H / 2)

function curve(s) {
  const pre = s.preamp ?? auto(s), pts = []
  let top = -99
  for (let i = 0; i <= 300; i++) { const f = 20 * 1000 ** (i / 300), g = sum(s, f) + pre; top = Math.max(top, g); pts.push(`${(i / 300 * W).toFixed(1)} ${py(Math.max(-TOP, Math.min(TOP, g))).toFixed(1)}`) }
  const line = (x1, y1, x2, y2, cls) => svg('line', { x1, y1, x2, y2, class: cls }), text = (x, y, t) => svg('text', { x, y }, t)
  return svg('svg', { viewBox: `0 0 ${W} ${H}`, class: 'curve' + (top > .05 ? ' hot' : ''), role: 'img', 'aria-label': T`頻率響應` },
    ...[50, 100, 200, 500, 1000, 2000, 5000, 10000].flatMap(f => [line(px(f), 0, px(f), H, 'g'), text(px(f) + 5, H - 7, f < 1000 ? f : f / 1000 + 'k')]),
    ...[-12, -6, 0, 6, 12].flatMap(g => [line(0, py(g), W, py(g), g ? 'g' : 'zero'), text(5, py(g) - 5, (g > 0 ? '+' : '') + g)]), svg('polyline', { points: pts.join(' ') }))
}

async function send(body) {
  const r = await fetch('/api/eq', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }), d = await r.json()
  if (!r.ok) throw Error(d.error || T`操作失敗`)
  return d.id
}

export async function eqPage() {
  const root = h('div', { class: 'eq' }), out = (await get('/api/outputs')).devices
  let v, timer, unsaved = null
  const guard = f => async (...a) => { try { await f(...a) } catch (e) { toast(failure(e)) } }
  const load = async () => { v = await get('/api/eq'); draw() }
  const flush = async () => { clearTimeout(timer); const s = unsaved; unsaved = null; if (s) await send({ save: s }) }
  const run = guard(async body => { await flush(); await send(body); await load() })
  const mine = () => v.devices[v.device] || {}
  const add = once(guard(async body => { await flush(); const id = await send(body); await send({ use: id, on: true }); await load() }))
  /** 刪掉之後可以復原：整組再存一次，原本用它、現在還空著的裝置再選它。 */
  const remove = once(guard(async s => {
    await flush()
    const used = Object.entries(v.devices).filter(([, d]) => d.set === s.id)
    await send({ delete: s.id }); await load(); root.querySelector('.head button')?.focus()
    toast(T`已刪除「${s.name}」`, [T`復原`, guard(async () => {
      const id = await send({ save: { name: s.name, preamp: s.preamp, bands: s.bands } }), now = (await get('/api/eq')).devices
      for (const [device, d] of used) if (!now[device]) await send({ use: id, on: !!d.on, device })
      await load()
    })])
  }))
  const bring = () => {
    const name = h('input', { type: 'text', 'aria-label': T`名稱`, placeholder: T`名稱` }), text = h('textarea', { 'aria-label': T`等化器內容`, placeholder: 'Preamp: -6.2 dB\nFilter 1: ON PK Fc 105 Hz Gain 5.5 dB Q 0.70', rows: '10', spellcheck: 'false' }), wrong = h('p', { role: 'alert' })
    const file = h('input', { type: 'file', accept: '.txt,text/plain', 'aria-label': T`選擇檔案`, onchange: async () => { const f = file.files[0]; if (!f) return; text.value = await f.text(); name.value ||= f.name.replace(/\.txt$/i, '').replace(/\s*(Parametric|Graphic|FixedBand)EQ$/i, '') } })
    const d = dialog(T`匯入等化器`, h('form', { class: 'bring', onsubmit: once(async () => {
      try { const id = await send({ import: { name: name.value, text: text.value } }); await send({ use: id, on: true }); d.close(); await load() } catch (x) { wrong.textContent = failure(x) }
    }) }, file, name, text, wrong, h('button', { class: 'btn main' }, T`匯入`)))
  }
  const draw = () => {
    const m = mine(), s = v.sets.find(x => x.id === m.set), tools = h('div', { class: 'tools' }, h('button', { class: 'btn small', type: 'button', onclick: bring }, T`匯入`), h('button', { class: 'btn small', type: 'button', onclick: () => add({ save: { name: `EQ ${v.sets.length + 1}`, preamp: null, bands: [{ on: true, kind: 'peak', f: 1000, g: 0, q: 1 }] } }) }, T`新增`))
    const head = h('div', { class: 'head' }, h('h1', {}, T`等化器`), h('span', { class: 'count' }, state.far ? T`播到 ${state.far.name} 時沒有作用` : T`輸出到 ${v.device === 'auto' ? T`系統預設` : out.find(d => d.name === v.device)?.description || v.device}`), tools)
    const sets = v.sets.length > 0 && h('div', { class: 'tabs' }, v.sets.map(x => h('button', { type: 'button', 'aria-pressed': String(x.id === m.set), onclick: () => run({ use: x.id, on: m.set ? m.on : true }) }, x.name)))
    if (!s) return root.replaceChildren(head, sets || h('p', { class: 'empty' }, T`沒有等化器設定`))
    const box = h('div', { class: 'plot' }), pre = h('input', { type: 'number', step: '0.1', min: '-40', max: '20', 'aria-label': T`前級增益` }), auto1 = h('input', { type: 'checkbox', checked: s.preamp == null, 'aria-label': T`自動前級` })
    const show = () => { box.replaceChildren(curve(s)); pre.disabled = s.preamp == null; if (document.activeElement !== pre) pre.value = (s.preamp ?? auto(s)).toFixed(1) }
    const changed = () => { show(); unsaved = s; clearTimeout(timer); timer = setTimeout(guard(flush), 250) }
    const num = (b, k, min, max, step, label) => h('input', { type: 'number', min: String(min), max: String(max), step, value: String(+b[k].toFixed(3)), 'aria-label': label, oninput: e => { const n = e.target.valueAsNumber; if (n >= min && n <= max) { b[k] = n; if (k === 'g') e.target.closest('tr').querySelector('[type=range]').value = n; changed() } } })
    const row = b => { const slide = h('input', { type: 'range', min: '-15', max: '15', step: '0.1', value: String(b.g), 'aria-label': T`增益`, oninput: e => { b.g = +e.target.value; e.target.closest('tr').querySelector('.gain').value = b.g; changed() } }), g = num(b, 'g', -30, 30, '0.1', T`增益 dB`); g.className = 'gain'
      const k = choose(T`類型`, KINDS, b.kind, () => { b.kind = k.value; changed() })
      return h('tr', {}, h('td', {}, h('input', { type: 'checkbox', checked: b.on, 'aria-label': T`使用這個頻段`, onchange: e => { b.on = e.target.checked; changed() } })), h('td', {}, k), h('td', {}, num(b, 'f', 10, 20000, 'any', T`頻率 Hz`)), h('td', { class: 'slide' }, slide), h('td', {}, g), h('td', {}, num(b, 'q', .05, 30, 'any', 'Q')),
        h('td', {}, ibtn('x', T`移除頻段`, () => { s.bands.splice(s.bands.indexOf(b), 1); body.replaceChildren(...s.bands.map(row)); more.disabled = false; changed() }))) }
    const body = h('tbody', {}, s.bands.map(row)), name = h('input', { type: 'text', value: s.name, 'aria-label': T`名稱`, onchange: () => { s.name = name.value.trim() || s.name; run({ save: s }) } })
    const more = h('button', { class: 'btn small', type: 'button', disabled: s.bands.length >= 40, onclick: () => { s.bands.push({ on: true, kind: 'peak', f: 1000, g: 0, q: 1 }); body.append(row(s.bands.at(-1))); more.disabled = s.bands.length >= 40; changed() } }, T`加入頻段`)
    pre.oninput = () => { const n = pre.valueAsNumber; if (n >= -40 && n <= 20) { s.preamp = n; changed() } }
    auto1.onchange = () => { s.preamp = auto1.checked ? null : auto(s); changed() }
    root.replaceChildren(head, sets, h('div', { class: 'set' }, h('label', {}, h('input', { type: 'checkbox', checked: !!m.on, 'aria-label': T`開啟等化器`, onchange: e => run({ use: s.id, on: e.target.checked }) }), T`開啟|啟用`), m.on && h('button', { class: 'btn small', type: 'button', 'aria-pressed': String(v.compare), onclick: () => run({ compare: !v.compare }) }, T`比較原音`), name, h('button', { class: 'btn small', type: 'button', onclick: () => remove(s) }, T`刪除`)),
      box, h('div', { class: 'pre' }, h('span', {}, T`前級`), pre, h('span', {}, 'dB'), h('label', {}, auto1, T`自動`)),
      h('table', { class: 'bands' }, h('thead', {}, h('tr', {}, ['', T`類型`, T`頻率 Hz`, '', T`增益 dB`, 'Q', ''].map(t => h('th', {}, t)))), body),
      more)
    show()
  }
  // 比較只在這一頁有效，離開就恢復
  const closing = () => { if (v?.compare) fetch('/api/eq', { method: 'POST', keepalive: true, headers: { 'Content-Type': 'application/json' }, body: '{"compare":false}' }) }
  addEventListener('pagehide', closing)
  addEventListener('hashchange', () => { removeEventListener('pagehide', closing); if (v?.compare) send({ compare: false }).catch(() => {}) }, { once: true })
  await load()
  return [root]
}
