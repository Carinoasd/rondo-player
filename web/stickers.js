// CD 盒的貼紙：選好專輯，一次印一張紙，剪下來貼在盒子上，手機掃了就開那張。手機上沒有這一頁。
import { h, ibtn, send, toast } from './ui.js'
import { empty, tabs } from './items.js'

const KEY = 'stickers', MOST = 200
const read = () => { try { const l = JSON.parse(localStorage.getItem(KEY)); return Array.isArray(l) ? l.filter(Number.isInteger) : [] } catch { return [] } }
const save = l => { try { localStorage.setItem(KEY, JSON.stringify(l)) } catch { /* 無痕視窗 */ } }
/** 放進要印的；已經有的不重複。 */
export function add(id) { const l = read(); if (l.includes(id)) return; if (l.length >= MOST) return void toast(T`一次最多印 ${MOST} 張，先印完再加`); save([...l, id]) }

function code(q) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'), p = document.createElementNS(s.namespaceURI, 'path')
  s.setAttribute('viewBox', `-3 -3 ${q.size + 6} ${q.size + 6}`); s.setAttribute('role', 'img'); s.setAttribute('aria-label', 'QR code'); s.setAttribute('shape-rendering', 'crispEdges'); p.setAttribute('d', q.d); s.append(p)
  return s
}

export async function stickersPage() {
  const box = h('div'), count = h('span', { class: 'count' }), head = h('div', { class: 'head' }, h('h1', {}, T`盒子貼紙`), count)
  let base = null
  const draw = async () => {
    const ids = read(), r = ids.length ? await send('/api/stickers', { ids, base }) : { list: [], bases: [] }
    if (!r) return
    count.textContent = r.list.length ? r.list.length.toLocaleString(T.lang) : ''
    if (!r.list.length) return box.replaceChildren(empty(T`還沒有要印的。在專輯頁的「更多」選「加到盒子貼紙」。`))
    if (!r.bases.length) return box.replaceChildren(empty(T`要先讓手機連得到這台電腦，貼紙才有地方可以開。`, h('a', { href: '#/settings/phone' }, T`開啟手機遙控`)))
    base = r.base
    const now = r.bases.find(b => b.url === base)
    box.replaceChildren(...[r.bases.length > 1 && tabs(r.bases.map(b => [b.url, `${T.said(b.kind)} ${new URL(b.url).hostname}`]), base, u => { base = u; draw() }),
      h('p', { class: 'line' }, now.fixed ? T`手機掃了會開這個位址；手機要先配對過。` : T`手機和電腦在同一個網路才開得起來；電腦的位址變了，貼紙就要重印。`),
      h('div', { class: 'acts' }, h('button', { class: 'btn main', type: 'button', onclick: () => print() }, T`列印`), h('button', { class: 'btn', type: 'button', onclick: () => { save([]); draw() } }, T`清空`)),
      h('div', { class: 'sheet' }, r.list.map(a => h('div', { class: 'sticker' }, code(a.qr), h('div', { lang: 'ja' }, h('b', {}, a.title), h('span', {}, a.artist)), ibtn('x', T`移除 ${a.title}`, () => { save(read().filter(i => i !== a.id)); draw() }))))].filter(Boolean))
  }
  await draw()
  return [head, box]
}
