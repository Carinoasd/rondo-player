// 設定裡的「早上自動放歌」。什麼時候響、放什麼在 core/src/alarm.rs。手機拿不到這個檔案。
import { h, get, send, toast, choose } from './ui.js'

const pad = n => String(n).padStart(2, '0')
/** 一週從星期一開始排；伺服器的第 0 天是星期日。2024-01-01 是星期一。 */
const DAYS = [1, 2, 3, 4, 5, 6, 0]
const day = (d, style) => new Date(2024, 0, d || 7).toLocaleDateString(T.lang || 'zh-Hant', { weekday: style })

export async function row() {
  const [first, { lists }] = await Promise.all([get('/api/alarm'), get('/api/pl')]); let v = first
  const box = h('div', { class: 'alarm' })
  const set = async b => { const r = await send('/api/alarm', b); if (r) v = r; draw(); return !!r }
  const time = h('input', { type: 'time', 'aria-label': T`幾點開始放`, required: true, onchange: e => { const [a, b] = e.target.value.split(':'); if (b != null) set({ at: +a * 60 + +b }) } })
  const loud = h('input', { type: 'range', min: '1', max: String(first.loudest), step: '1', 'aria-label': T`音量`, oninput: () => { num.textContent = loud.value }, onchange: () => set({ volume: +loud.value }) }), num = h('span', { class: 'count' })
  const list = choose(T`放什麼`, [['', T`每日推薦`], ...lists.map(l => [String(l.id), l.name])], '', () => set({ list: list.value ? +list.value : null }))
  const long = choose(T`放多久`, [30, 60, 120, 180].map(m => [String(m), T`放 ${m} 分鐘`]), '60', () => set({ minutes: +long.value }))
  const days = h('div', { class: 'tabs days', role: 'group', 'aria-label': T`哪幾天` }, DAYS.map(d => h('button', { type: 'button', 'aria-label': day(d, 'long'), onclick: () => set({ days: v.days.map((on, i) => i === d ? !on : on) }) }, day(d, 'narrow'))))
  const go = h('button', { class: 'btn small', type: 'button', onclick: async () => { go.disabled = true; const ok = await send('/api/alarm', { try: true }); go.disabled = false; if (ok) toast(T`已開始放，${v.minutes} 分鐘後停`) } }, T`現在試一次`)
  const on = h('input', { type: 'checkbox', 'aria-label': T`早上自動放歌`, onchange: () => set({ on: on.checked }) })
  const rest = [h('div', { class: 'one' }, time, days), h('div', { class: 'one' }, list, long), h('div', { class: 'one' }, h('label', { class: 'loud' }, T`音量`, loud, num), go), h('div', { class: 'line' }, T`電腦要開著、不能睡著，Rondo 也要開著。那時正在播就不打斷。音量最高 ${first.loudest}；固定音量的裝置由擴大機決定大小聲。`)]
  const draw = () => {
    on.checked = v.on; time.value = `${pad(Math.floor(v.at / 60))}:${pad(v.at % 60)}`; loud.value = v.volume; num.textContent = String(Math.round(v.volume)); long.value = String(v.minutes); list.value = lists.some(l => l.id === v.list) ? String(v.list) : ''
    days.querySelectorAll('button').forEach((b, i) => b.setAttribute('aria-pressed', String(v.days[DAYS[i]])))
    if (box.childElementCount !== (v.on ? 5 : 1)) box.replaceChildren(h('label', {}, on, time.value), ...v.on ? rest : [])
    box.firstChild.lastChild.textContent = time.value
  }
  draw()
  return box
}
