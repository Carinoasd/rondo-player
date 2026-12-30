// 電腦端設定頁裡和手機播放有關的部分。手機拿不到這個檔案。
import { h, get, post, toast, failure } from './ui.js'

const tick = (label, on, change, text) => h('label', {}, h('input', { type: 'checkbox', checked: !!on, 'aria-label': label, onchange: async e => { if (!await change(e.target.checked)) e.target.checked = !e.target.checked } }), text)
const btn = (t, onclick) => h('button', { class: 'btn small', type: 'button', onclick }, t)
/** 一支手機能不能在自己身上播放、下載、整理播放清單；或是只顯示正在播，其他都不行。 */
export const allow = (p, done) => [...(p.screen ? [] : [['play', T`在手機播放`], ['download', T`下載到手機`], ['lists', T`整理播放清單、貼標籤`]]), ['screen', T`只顯示正在播`]].map(([k, t]) => tick(`${p.name} ${t}`, p[k], async on => { const ok = await post('/api/remote/allow', { id: p.id, [k]: on }); if (ok && k === 'screen') done(); return ok }, t))
/** 手機連進來的連接埠；原本的被占用時說得出來，讓出來之後可以再試。 */
export function port(r, done) {
  const input = h('input', { type: 'number', min: '1024', max: '65535', value: String(r.wanted), 'aria-label': T`手機連接埠`, required: true })
  const go = async n => { if (await post('/api/remote/port', { port: n })) done() }
  return h('div', { class: 'port' }, h('form', { class: 'host', onsubmit: e => { e.preventDefault(); go(+input.value) } }, h('label', {}, T`連接埠`, input), h('button', { class: 'btn small' }, T`儲存`)),
    r.port > 0 && r.port !== r.wanted && h('div', { class: 'line' }, T`${r.wanted} 已被使用，改用 ${r.port}`, btn(T`再試一次`, () => go(r.wanted))))
}
/** 在外面連回家：按一顆鈕，剩下的由電腦接著做，只在要使用者自己動手時說下一步。`pair` 打開配對畫面。 */
export function host(r, done, pair) {
  const input = h('input', { type: 'text', value: r.host || '', 'aria-label': T`Tailscale 主機名`, spellcheck: 'false', autocomplete: 'off' })
  const save = async name => { if (await post('/api/remote/host', { host: name })) done() }
  const copy = async text => { try { await navigator.clipboard.writeText(text); toast(T`已複製`) } catch { toast(T`無法複製`) } }
  const link = a => a?.open && h('a', { class: 'btn small', href: a.open, target: '_blank', rel: 'noreferrer' }, T`開啟網頁`)
  const todo = a => !a ? null : a.open ? link(a) : a.host ? btn(T`使用`, () => save(a.host)) : [h('code', {}, a.run), btn(T`複製`, () => copy(a.run))]
  const row = (s, act) => h('li', { class: s.ok ? 'ok' : s.ok === false ? 'no' : null }, h('b', {}, T.said(s.what)), h('span', {}, s.at ? new Date(s.at * 1000).toLocaleString(T.lang) : T.said(s.text)), act)
  const list = h('ol', { class: 'checks' }), next = h('ol', { class: 'checks', 'aria-live': 'polite' }), main = btn('', () => turn()), again = btn(T`重新檢查`, async () => { again.disabled = true; await check(); again.disabled = false })
  const box = h('div', { class: 'away' }, main, next, h('details', {}, h('summary', {}, T`進階`), h('form', { class: 'host', onsubmit: e => { e.preventDefault(); save(input.value.trim()) } }, input, h('button', { class: 'btn small' }, T`儲存`)), list, again))
  let now = {}, timer, seen = ''
  const draw = v => {
    const was = now.busy; now = v; clearTimeout(timer)
    main.textContent = v.busy ? T`取消` : v.on ? T`關閉外出聽歌` : T`開啟外出聽歌`
    // 沒有變就不重畫，正要按的連結才不會被換掉
    if (seen !== (seen = JSON.stringify(v))) {
      const last = v.steps.at(-1)
      next.replaceChildren(...[v.busy && row(last, link(last.act)), !v.busy && v.error && row({ ok: false, what: T`沒有完成`, text: v.error }), v.on && row(v.steps.find(s => s.what === '主機名'))].filter(Boolean))
      list.replaceChildren(...v.steps.map(s => row(s, todo(s.act))))
    }
    if (v.busy) timer = setTimeout(() => { if (box.isConnected) check() }, 1500)
    else if (was && v.on && box.isConnected) { done(); pair() }
  }
  // 比較晚問的才算數；定期查看時按鈕不能變灰，不然按不到取消
  let asked = 0
  const ask = async f => { const me = ++asked; clearTimeout(timer); try { const v = await f(); if (me === asked) draw(v) } catch (e) { if (me !== asked) return; toast(failure(e)); if (now.busy) timer = setTimeout(check, 3000) } }
  const check = () => ask(() => get('/api/remote/away'))
  const turn = async () => { main.disabled = true; await ask(async () => {
    const a = await fetch('/api/remote/away', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ on: !(now.busy || now.on) }) }), v = await a.json()
    if (!a.ok) throw Error(v.error)
    return v
  }); main.disabled = false }
  main.textContent = T`開啟外出聽歌`; check()
  return box
}
export const power = (p, k, name) => tick(name, p[k], on => post('/api/power', { [k]: on }))
