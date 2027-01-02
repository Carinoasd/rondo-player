// 線上更新：新版通知與設定。只有電腦上的介面有。
import { $, h, get, post, tick, dialog, toast, notice } from './ui.js'
import { pickOne } from './items.js'

let now = {}, told = '', paint = () => {}
const send = body => post('/api/update', body)

const word = s => ({ found: `Rondo ${s.version}`, downloading: T`下載中 ${s.total ? Math.floor(s.done / s.total * 100) : 0}%`, ready: T`重新啟動並更新`, installing: T`更新中` })[s.phase]
addEventListener('rondo:lang', () => { if (now.phase) $('update').textContent = word(now) || '' }) // 手機上沒有這顆按鈕
/** 伺服器送來的狀態；設定頁開著時一起更新。 */
export function onUpdate(s) {
  now = s
  const b = $('update'), key = s.phase + s.version
  const text = word(s)
  b.hidden = !text; b.textContent = text || ''; b.disabled = s.phase === 'downloading' || s.phase === 'installing'
  if (s.phase === 'found' && key !== told && !s.error) notice(T`有新版本 ${s.version}`)
  told = key
  if (s.error && s.phase === 'found') notice(T`更新失敗：${T.said(s.error)}`)
  if (s.last) {
    notice(s.last.ok ? T`已更新到 ${s.last.to}` : s.last.back ? T`${s.last.to} 無法啟動，已換回 ${s.last.from}` : T`更新失敗：${T.said(s.last.error)}`)
    send({ do: 'seen' })
  }
  paint()
}

function open() {
  if (now.phase === 'ready') return send({ do: 'go' })
  const d = dialog(`Rondo ${now.version}`, now.notes && h('div', { class: 'notes', lang: T.lang && 'zh-Hant' }, now.notes), h('div', { class: 'acts' }, h('button', { class: 'btn main', type: 'button', onclick: () => { d.close(); send({ do: 'get' }) } }, T`更新|動作`), h('button', { class: 'btn', type: 'button', onclick: () => d.close() }, T`稍後`)))
}

/** 建一次，之後只改有變的地方，按到一半的焦點不會不見。 */
function row() {
  const check = async () => { if (await send({ do: 'check' }) && (await get('/api/update')).phase === 'idle') toast(T`已經是最新版本`) }
  const idle = () => now.phase === 'idle' || now.phase === 'checking', ver = h('span'), go = h('button', { class: 'btn small', type: 'button', onclick: async () => { if (go.getAttribute('aria-disabled') === 'true') return; if (!idle()) return open(); busy = true; paint(); await check().catch(() => {}); busy = false; paint() } })
  const auto = h('input', { type: 'checkbox', 'aria-label': T`自動檢查更新`, onchange: tick(on => send({ auto: on })) }), channel = pickOne(T`更新頻道`, [['stable', T`正式版`], ['beta', T`測試版`]], now.channel, v => send({ channel: v }))
  let busy = false
  paint = () => {
    ver.textContent = now.now; auto.checked = now.auto; if (channel.value !== now.channel) channel.value = now.channel
    go.textContent = idle() ? T`檢查更新` : now.phase === 'found' ? T`更新到 ${now.version}` : $('update').textContent
    go.setAttribute('aria-disabled', String(busy || now.phase === 'checking' || $('update').disabled))
  }
  paint()
  return h('div', {}, h('div', { class: 'one' }, ver, go), h('label', {}, auto, T`自動檢查`), channel)
}

/** 設定頁的一列；沒有更新功能的版本不顯示。 */
export const updateRow = () => now.on && row()

export async function startUpdate() {
  $('update').addEventListener('click', open)
  onUpdate(await get('/api/update'))
}
