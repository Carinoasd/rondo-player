// 進度條的波形：畫在原本的滑桿後面。拖曳、點擊、鍵盤與報讀都還是滑桿自己的；沒有波形時就是原本的細線。
import { get } from './ui.js'

/** 一根加上間隔最少幾點寬。 */
const PITCH = 3
const svg = () => { const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); s.append(document.createElementNS(s.namespaceURI, 'path')); return s }
/** 後面是整首，前面是播過的那一段：播放時只移動它的邊界，不重畫。 */
const all = svg(), past = svg()
let box, id = null, bars = null, drawn = ''

/** 把滑桿包起來，`--p` 是播到哪裡。 */
export function seat(input) {
  const back = document.createElement('div'); back.className = 'wave'; back.setAttribute('aria-hidden', 'true'); back.append(all, past)
  box = document.createElement('div'); box.className = 'track'; box.append(back, input)
  new ResizeObserver(draw).observe(box); addEventListener('resize', draw)
  for (const t of ['rondo:back', 'rondo:library']) addEventListener(t, load)
  return box
}
/** 換歌：先收掉上一首的，才去拿這一首的。 */
export function of(track) {
  if (id === track) return
  id = track; bars = null; draw(); load()
}
/** 電腦說這首算好了。 */
export const ready = track => { if (track === id) load() }
async function load() {
  const mine = id; if (mine == null || bars) return
  const r = await get('/api/wave/' + mine).catch(() => null)
  if (mine !== id || !r?.wave) return
  bars = Uint8Array.from(atob(r.wave), c => c.charCodeAt(0)); draw()
}

function draw() {
  box.classList.toggle('has', !!bars)
  const w = bars ? box.clientWidth : 0, high = box.clientHeight, dot = devicePixelRatio || 1, key = bars ? [id, w, high, dot].join() : ''
  if (key === drawn) return
  drawn = key; let d = ''
  if (w) {
    // 都對齊螢幕的點，放大與高解析度時邊緣才清楚
    const snap = v => Math.round(v * dot) / dot, n = Math.max(1, Math.min(bars.length, Math.floor(w / PITCH))), wide = w / n, mid = snap(high / 2), least = Math.max(1, Math.round(dot)) / dot
    const tall = Array.from({ length: n }, (_, i) => { const part = bars.subarray(Math.floor(i * bars.length / n), Math.floor((i + 1) * bars.length / n)); return part.reduce((a, b) => a + b) / part.length }), top = Math.max(1, ...tall)
    for (let i = 0; i < n; i++) {
      const half = Math.max(least, Math.floor(tall[i] / top * mid * dot) / dot), x = snap(i * wide), to = Math.max(x + 1 / dot, snap(i * wide + wide * 2 / 3))
      d += `M${x} ${mid - half}H${to}V${mid + half}H${x}z`
    }
  }
  for (const s of [all, past]) s.firstChild.setAttribute('d', d)
}
