// 第一次使用的引導，以及第一次掃描途中把已經能播的歌放上畫面。
import { h, ibtn, act, get, post, main, toast, failure, popOpen, REMOTE } from './ui.js'
import { empty, hello, face } from './items.js'
import { restore } from './edit.js'

/** 用視窗的對話框選資料夾，`backup` 是選備份檔；取消是 null。 */
export async function pick(backup = false) {
  const r = await fetch('/api/folder/pick', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ backup }) }), v = await r.json()
  if (!r.ok) throw Error(v.error)
  return v.path
}
export const pickBtn = (add, cls = 'btn small') => h('button', { class: cls, type: 'button', onclick: () => pick().then(p => p && add(p)).catch(e => toast(failure(e))) }, T`選擇資料夾`)
/** 選一個備份檔來還原。 */
export const restoreBtn = cls => h('button', { class: cls, type: 'button', onclick: () => pick(true).then(p => p && restore(p)).catch(e => toast(failure(e))) }, T`選擇備份檔`)
export const clean = path => path.trim().replace(/^"|"$/g, '')
export const devices = list => list.filter(d => d.name === 'auto' || /^(wasapi|coreaudio)\//.test(d.name)).map(d => [d.name, d.name === 'auto' ? T`系統預設` : d.description])

/** 程式開啟時要不要先到引導。 */
export async function begin() {
  if (REMOTE) return
  if ((await hello).first) history.replaceState(null, '', '#/welcome')
}

export async function welcome() {
  const [s, w] = await Promise.all([get('/api/settings'), get('/api/welcome')]), box = h('div', { class: 'welcome' })
  let folders = s.folders, device = s.device, busy = false
  const home = () => location.replace('#/home'), leave = async () => { if (await post('/api/welcome', { done: true })) home() }
  const btn = (text, onclick, cls = 'btn') => h('button', { class: cls, type: 'button', onclick }, text)
  const add = p => { if (p && !folders.includes(p)) folders = [...folders, p]; show(0) }
  const steps = [
    () => {
      const input = h('input', { type: 'text', 'aria-label': T`資料夾路徑`, spellcheck: 'false' })
      return [T`選擇音樂資料夾`, [h('ul', {}, folders.map(f => h('li', {}, h('span', {}, f), ibtn('x', T`移除 ${f}`, () => { folders = folders.filter(x => x !== f); show(0) })))),
        w.pick ? pickBtn(add, folders.length ? 'btn' : 'btn main') : h('form', { onsubmit: e => { e.preventDefault(); add(clean(input.value)) } }, input, h('button', { class: 'btn' }, T`加入`))]]
    },
    () => {
      const list = devices(s.devices.length ? s.devices : [{ name: 'auto' }])
      const all = list.map(([v, t]) => h('button', { type: 'button', 'data-focus': '', 'aria-pressed': String(v === device), onclick: async () => {
        if (await act('output', { device: v })) { device = v; all.forEach((b, i) => b.setAttribute('aria-pressed', String(list[i][0] === v))) }
      } }, t))
      return [T`選擇輸出裝置`, h('div', { class: 'devices' }, all)]
    },
    () => [folders.length ? T`開始掃描` : T`完成`, h('ul', {}, folders.map(f => h('li', {}, h('span', {}, f))))],
  ]
  const finish = async () => {
    if (busy) return
    busy = true
    if (!folders.length) await leave()
    else if (await post('/api/folders', { folders })) home()
    else show(0) // 資料夾有問題，回到第一步改
    busy = false
  }
  function show(n) {
    const [title, body] = steps[n](), last = n === steps.length - 1, ready = n || folders.length
    const next = btn(last ? folders.length ? T`開始掃描` : T`完成` : T`下一步`, last ? finish : () => show(n + 1), ready ? 'btn main' : 'btn')
    box.replaceChildren(h('ol', { class: 'dots', role: 'img', 'aria-label': T`第 ${n + 1} 步，共 ${steps.length} 步` }, steps.map((_, i) => h('li', { class: i === n ? 'on' : null }))), h('h1', {}, title), h('div', { class: 'body' }, body),
      h('div', { class: 'acts' }, n > 0 && btn(T`上一步`, () => show(n - 1)), next, n === 0 && !folders.length && h('a', { class: 'btn', href: '#/backup' }, T`還原備份`), !last && btn(T`略過`, leave, 'btn skip')))
    if (box.isConnected) (ready ? next : box.querySelector('.body button, .body input')).focus()
  }
  show(0)
  return [box]
}

/** 第一次掃描完的見面禮：說整理出多少東西，收起來之後不再出現。`gone` 是把它從畫面拿掉。 */
export function gift(g, gone) {
  const n = x => x.toLocaleString(T.lang), who = g.voice || g.singer, found = [g.anime > 0 && T`${n(g.anime)} 部動畫`, g.game > 0 && T`${n(g.game)} 款遊戲`].filter(Boolean)
  return h('section', { class: 'gift' }, who && h('a', { href: '#/person/' + who.id, title: who.name, 'aria-label': who.name }, face(who)), h('div', {},
    h('h2', {}, T`你有 ${n(g.songs)} 首歌、${n(g.albums)} 張專輯`), h('p', {}, T`全部聽一遍要 ${n(Math.max(1, g.hours))} 小時。`, found.length > 0 && [' ', T`認出 ${found.join(T`、`)}。`]),
    g.voice && h('p', {}, T`唱最多角色歌的聲優`, '　', h('a', { href: '#/person/' + who.id, lang: 'ja' }, who.name), h('small', {}, '　', T`${n(who.parts)} 個角色、${n(who.n)} 首`)),
    g.singer && h('p', {}, T`歌最多的演出者`, '　', h('a', { href: '#/person/' + who.id, lang: 'ja' }, who.name), h('small', {}, '　', T`${n(who.n)} 首`))),
  ibtn('x', T`收起來`, async () => { if (await post('/api/gift', { done: true })) gone() }))
}

// ---------- 掃描途中 ----------
let running = false, ready = 0, waiting = false, touched = 0
for (const e of ['pointermove', 'pointerdown', 'wheel', 'keydown']) addEventListener(e, () => { touched = performance.now() }, { capture: true, passive: true })

export const none = () => running ? empty(T`掃描中`) : empty(T`音樂庫是空的。`, !REMOTE && h('a', { href: '#/settings' }, T`加入音樂資料夾`))

const listing = () => /^#\/(home|albums|people|tracks)?$/.test(location.hash || '#/')
/** 畫面上什麼都沒有，或使用者沒在操作時才換內容。 */
function calm() {
  if (popOpen() || document.querySelector('dialog[open]') || document.body.classList.contains('playing')) return false
  if (main.querySelector(':scope > .empty')) return true
  return performance.now() - touched > 5000 && main.scrollTop === 0 && (document.activeElement === main || !main.contains(document.activeElement))
}
/** 每次掃描的訊息都會叫到；又有一批歌可以播時重讀清單。 */
export function whileScanning(s, stale, reload) {
  const now = s.running ? s.ready || 0 : 0, more = now > ready
  if (s.running && !running && listing()) main.querySelector(':scope > .empty')?.replaceWith(empty(T`掃描中`))
  running = s.running; ready = now
  if (!running) waiting = false
  if (!more) return
  stale()
  if (waiting) return
  waiting = true
  const look = () => {
    if (!waiting) return
    if (!calm()) return void setTimeout(look, 500)
    waiting = false
    if (listing()) reload()
  }
  look()
}
