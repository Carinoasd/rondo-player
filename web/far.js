// 播到網路播放機（LUMIN）時的畫面：現在怎麼了、下一步能按什麼，以及加入播放機。狀態的意思見 core/src/far.rs。
import { h, ibtn, act, send, post, get, toast, dialog, sure, failure, tick, once, MINI, REMOTE } from './ui.js'

let state = {}, since = 0, closed = '', drawn = ''
const strip = h('div', { id: 'far', role: 'status', hidden: true })
/** 佇列現在這首從頭或從停下的地方播；別人拿走的也會拿回來。 */
const again = () => state.playing ? act('goto', { index: state.index, id: state.track.id }) : act('toggle')
const home = () => act('output', { device: state.far.home })

/** 選一台播放機。編號與名字誰都能照抄，所以位址換了要先問；手機不能確認，只說要到電腦上。 */
async function pick(d, at) {
  if (REMOTE) return act('output', { device: d.name })
  try {
    const r = await fetch('/api/do/output', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ device: d.name, at }) }), b = await r.json().catch(() => ({}))
    if (r.ok) return true
    if (!b.moved) throw Error(b.error || T`操作失敗`)
    document.getElementById('toast').hidden = true; ask(d, b.moved)
  } catch (e) { toast(failure(e)) }
  return false
}
const ask = (d, m) => sure(d.description, T`${d.description} 的位址從 ${m.from} 變成 ${m.to}，要用嗎？`, T`用新的位址`, () => pick(d, m.to))

/** 防火牆擋住播放機時怎麼處理；規則是系統的，Rondo 自己不能改。 */
function wall() {
  const d = dialog(T`讓播放機拿得到檔案`, h('ol', { class: 'steps' }, (state.os === 'macos' ? [T`打開「系統設定」→「網路」→「防火牆」，按「選項」`, T`在清單裡把 Rondo 改成「允許傳入連線」；沒有的話按「＋」加入`, T`到「系統設定」→「隱私權與安全性」→「區域網路」，打開 Rondo`] : [T`在電腦按「開始」，輸入「允許應用程式通過 Windows 防火牆」並打開`, T`按「變更設定」，在清單裡找到 Rondo，把「私人」打勾，按「確定」`, T`清單裡沒有 Rondo：按「允許其他應用程式」，選 rondo.exe`, T`還是不行：Windows 的「設定」→「網路和網際網路」，把現在的網路改成「私人網路」`]).map(t => h('li', {}, t))),
    h('footer', {}, state.track && h('button', { class: 'btn main', type: 'button', onclick: () => { d.close(); again() } }, T`再試一次`)))
}

/** [哪一種, 說明, 按鈕, 可不可以收起來]；沒事是空的。 */
function now() {
  const f = state.far, name = f?.name, pc = [T`改用電腦播放`, home], play = t => state.track && [t, again]
  if (!f) return null
  if (f.link !== 'on') {
    const long = performance.now() - since > (f.link === 'lost' ? 20000 : 12000)
    if (long && f.moved) return ['moved', REMOTE ? T`${name} 的位址變了，請在電腦上確認` : T`${name} 的位址從 ${f.moved.from} 變成 ${f.moved.to}，要用嗎？`, [!REMOTE && [T`用新的位址`, () => pick({ name: f.id, description: name }, f.moved.to)], pc]]
    if (long && f.barred) return ['barred', T.said(f.barred), [pc]]
    return [f.link + long, f.link === 'looking' ? long ? T`找不到 ${name}，請看它有沒有開、網路線有沒有接好` : T`正在連線到 ${name}` : long ? T`連不到 ${name}，還在試` : T`${name} 斷線了，正在接回`, [pc]]
  }
  if (f.blocked) return ['blocked', T`${name} 連不到這台電腦拿檔案`, [[T`怎麼處理`, wall], pc]]
  if (f.guest) return ['guest' + f.guest.title, T`${name} 正在播別的 App 加的「${f.guest.title}」`, [state.track && [T`播我的佇列`, () => act('goto', { index: state.index, id: state.track.id })]], true]
  const why = { taken: () => [T`${name} 的播放清單被別的 App 換掉了`, [play(T`播我的佇列`)]], source: () => [T`${name} 切到別的來源了`, [play(T`播我的佇列`)]], standby: () => [T`${name} 待機中`, [play(T`叫醒並播放`)]], stopped: () => [T`有人在別的地方停止了 ${name}`, [play(T`繼續播放`)]],
    reboot: () => [T`${name} 重新開過機，停在這裡`, [play(T`繼續播放`)]], failed: () => [T`連續好幾首播不了，先停下來`, [play(T`再試一次`), pc]], folder: () => [T`連不到音樂資料夾，接回來會自己繼續`, [play(T`再試一次`)]] }[f.why]
  if (why) return [f.why, ...why(), true]
  return f.mute && state.playing ? ['mute', T`${name} 是靜音的`, [[T`解除靜音`, () => act('volume', { to: state.volume })]], true] : null
}
/** 狀態變了就叫一次；斷線時每秒自己看，久了換一種說法。 */
export function follow(s) {
  // 在別的地方（播放列、手機）換了輸出：設定頁說的「沒有作用」要跟著變
  if (s && state.device && s.device !== state.device && (s.far || state.far)) queueMicrotask(() => dispatchEvent(new Event('rondo:outputs')))
  if (s) { if (s.far?.link !== state.far?.link || s.far?.id !== state.far?.id) since = performance.now() - (s.far?.lost || 0) * 1000; state = s }
  if (MINI) return
  const x = now(); if (!x) closed = ''
  const hide = !x || closed === x[0], key = hide ? '' : JSON.stringify([x, T.lang]); if (key === drawn) return
  drawn = key; strip.hidden = hide; document.body.classList.toggle('told', !hide); if (hide) return
  if (!strip.isConnected) document.getElementById('toast').before(strip)
  // 剛選的時候提示說過同一句，不必兩個疊著
  if (document.getElementById('toast').textContent === x[1]) document.getElementById('toast').hidden = true
  const had = strip.contains(document.activeElement)
  strip.replaceChildren(h('span', {}, x[1]), ...x[2].filter(Boolean).map(([t, f]) => h('button', { type: 'button', onclick: f }, t)), ...(x[3] ? [ibtn('x', T`關閉`, () => { closed = x[0]; follow() }, { class: 'x' })] : []))
  document.body.style.setProperty('--told', strip.offsetHeight + 'px')
  if (had) strip.querySelector('button')?.focus({ preventScroll: true })
}
setInterval(() => { if (state.far && state.far.link !== 'on' && !document.hidden) follow() }, 1000)
addEventListener('rondo:lang', () => follow())

/** 音量能不能在這裡調：連不上、播放機設成固定輸出的都不行。 */
export const loud = s => !s.far || s.far.link === 'on' && s.far.adjustable
export const quiet = s => s.far ? s.far.link === 'on' ? T`${s.far.name} 的音量要在播放機上調` : T`連不到 ${s.far.name}` : ''

/** 自動找不到的播放機：打它的 IP。加好就選它。 */
export function add() {
  const at = h('input', { type: 'text', 'aria-label': T`播放機的 IP`, placeholder: '192.168.1.20', spellcheck: 'false', autocomplete: 'off', inputmode: 'decimal' }), btn = h('button', { class: 'btn main' }, T`加入`)
  const d = dialog(T`用 IP 加入播放機`, h('form', { class: 'ip', onsubmit: once(async () => {
    if (!at.value.trim()) return at.focus()
    btn.disabled = true; const r = await send('/api/outputs/at', { at: at.value.trim() }); btn.disabled = false
    if (r && await act('output', { device: r.name })) { d.close(); dispatchEvent(new Event('rondo:outputs')) }
  }) }, at, btn))
  at.focus()
}

/** 設定裡的那一列。 */
export function row({ o, reload }) {
  const known = o.devices.filter(d => d.far && !d.other)
  return h('div', {}, o.barred && h('div', { class: 'line bad' }, T.said(o.barred)), known.length > 0 && h('ul', {}, known.map(d => h('li', {}, h('span', {}, d.description), !d.on && d.name !== o.device && ibtn('x', T`不再列出 ${d.description}`, async () => { if (await post('/api/outputs/at', { forget: d.name })) reload() })))),
    h('button', { class: 'btn small', type: 'button', onclick: add }, T`用 IP 加入`),
    known.length > 0 && [h('label', {}, h('input', { type: 'checkbox', checked: o.rest, 'aria-label': T`睡眠定時到了，讓播放機待機`, onchange: tick(on => act('output', { rest: on })) }), T`睡眠定時到了，讓播放機待機`),
      h('label', {}, h('input', { type: 'checkbox', checked: o.more, 'aria-label': T`補上的作曲與動畫也送給播放機`, onchange: tick(on => act('output', { more: on })) }), T`補上的作曲與動畫也送給播放機`)])
}

// ---------- 輸出裝置的選單 ----------
let open = null
/** 選單開著時，背景找到或找不到了就重做一次，停在原本那一項。 */
export const listing = (from, redo) => { open = { first: document.getElementById('pop').firstChild, redo } }
export async function found() {
  dispatchEvent(new Event('rondo:outputs'))
  if (!open?.first?.isConnected || document.getElementById('pop').hidden) return
  const pop = document.getElementById('pop'), i = [...pop.children].indexOf(document.activeElement), t = pop.children[i]?.textContent
  await open.redo()
  if (i >= 0) ([...pop.children].find(b => b.textContent === t) || pop.children[i])?.focus({ preventScroll: true })
}
/** 播放機：認得但還沒有回應的淡一點，選了會再找一次。兩個位址都說自己是同一台時，兩台都列、寫出位址。 */
export const item = (d, r, text) => { const now = d.name === r.device && !d.other; return [(now ? '● ' : '') + text + (d.at ? '　' + d.at : ''), async () => {
  if (!d.far) return act('output', { device: d.name })
  if (now) return !REMOTE && state.far?.moved && ask(d, state.far.moved)
  toast(T`正在連線到 ${d.description}`)
  if (await pick(d, d.at)) document.getElementById('toast').hidden = true
}, d.far && !d.on && !now ? 'dim' : null] }
/** 找到了、還沒在電腦上選過的：手機不能選，說清楚要怎麼做。 */
export const first = r => (r?.first || []).map(name => [T`先在電腦上選一次 ${name}`, () => toast(T`在電腦的輸出選單選一次 ${name}，手機就能選了`), 'dim'])
export const more = REMOTE ? null : () => [T`用 IP 加入播放機`, add]
/** 還沒選、可以直接移過去的播放機。 */
export const others = async () => { const r = await get('/api/outputs').catch(() => null); return r ? r.devices.filter(d => d.far && !d.other && d.name !== r.device) : [] }
