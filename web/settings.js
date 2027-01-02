// 設定的分類：左邊選一類，右邊只顯示那一類。每一列的內容在 pages.js 的 SETTINGS。
import { h, get, main, REMOTE } from './ui.js'

/** 網址、名稱、裡面的列。沒有登記的列會出現在最後一類，不會不見。 */
export const GROUPS = [
  ['library', '音樂庫', ['不見的檔案', '找不到檔案的最愛', '音樂資料夾', '收錄的音樂', '更正過的資料', '線上資料']],
  ['play', '播放|分類', ['輸出裝置', '網路播放機', '輸出模式', '重新取樣', '記住音量', '固定音量', '音量平衡', '等化器', '耳機模擬喇叭', '佇列播完後自動接電台', '電台不播的', '早上自動放歌']],
  ['look', '外觀', ['風格', '背景', '清單間距', '語言']],
  ['phone', '手機', ['讓手機連線', '已配對的手機', '點歌', '在外面聽（Tailscale）']],
  ['backup', '備份', []],
  ['system', '系統', ['開機後在背景啟動', '關閉視窗後留在系統匣', '關閉視窗後繼續播放', '不讓電腦自動睡眠', '鍵盤快速鍵', '更新', '問題報告']],
]
/** 自己有一頁的，屬於哪一類。 */
export const INSIDE = { eq: 'play', muted: 'play', edits: 'library', sources: 'library', backup: 'backup' }

const listed = new Set(GROUPS.flatMap(g => g[2])), known = id => GROUPS.some(g => g[0] === id) ? id : GROUPS[0][0]
/** 這一類的列，照登記的順序。 */
export function rowsOf(id, rows) {
  const mine = GROUPS.find(g => g[0] === id)[2]
  return [...mine.flatMap(t => rows.filter(r => r[0] === t)), ...(id === GROUPS.at(-1)[0] ? rows.filter(r => !listed.has(r[0])) : [])]
}

/** 訊號路徑的每一段在設定的哪一列；手機與迷你播放器沒有這些列。 */
export const SOUND = { level: '音量平衡', eq: '等化器', cross: '耳機模擬喇叭', volume: '固定音量', resample: '重新取樣', mode: '輸出模式', device: '輸出裝置' }
/** 只管電腦自己出聲的列：播到網路播放機時沒有作用，設定留著，切回來照舊。 */
const LOCAL = ['輸出模式', '重新取樣', '記住音量', '固定音量', '音量平衡', '等化器', '耳機模擬喇叭']
/** 列前面先說一句，再把那幾列變成不能按的。 */
function idle(rows, name) {
  if (!name) return rows
  const i = rows.findIndex(r => LOCAL.includes(r[0]))
  return rows.flatMap((r, k) => { const off = LOCAL.includes(r[0]); if (off) { r[1].inert = true; r[1].classList.add('off') } return k === i ? [[null, h('p', { class: 'idle' }, T`播到 ${name} 時，下面這幾項沒有作用`)], r] : [r] })
}
let want = null
/** 從別處直接到某一列：換到那一類，讓它看得到、有焦點。 */
export function toRow(name) {
  const to = '#/settings/' + GROUPS.find(g => g[2].includes(name))[0]; want = name
  if (location.hash === to) dispatchEvent(new Event('rondo:reload')); else location.hash = to
}
/** 這一頁放上去、焦點也處理完之後才找得到位置。 */
function land(b, e, tries = 60) {
  if (!b.isConnected) return tries && setTimeout(() => land(b, e, tries - 1), 50)
  const all = [e, ...e.querySelectorAll('*')].filter(x => x.matches('button, input, a') && !x.disabled), on = all.find(x => x.matches('[aria-pressed=true]')) || all[0]
  b.classList.add('here'); b.scrollIntoView({ block: 'center' }); on?.focus({ preventScroll: true })
  on?.addEventListener('blur', () => b.classList.remove('here'), { once: true })
}

/** 換了類別後，焦點留在左邊，才能接著選下一類。 */
const stay = () => main.addEventListener('focus', () => main.querySelector('.kinds [aria-current]')?.focus({ preventScroll: true }), { once: true })
async function frame(id, kids) {
  document.querySelector('#top .set')?.setAttribute('aria-current', 'page')
  const [b, r, body] = await Promise.all([get('/api/library'), get('/api/remote'), kids]), wrong = { library: b.away.length > 0 || b.held > 0, phone: !!r.error, backup: b.trouble }
  return [h('div', { class: 'head' }, h('h1', {}, T`設定`)), h('div', { class: 'prefs' },
    h('nav', { class: 'kinds', 'aria-label': T`設定` }, GROUPS.map(([k, name]) => h('a', { href: k === 'backup' ? '#/backup' : '#/settings/' + k, 'aria-current': k === id ? 'page' : null, 'data-focus': '', onclick: stay }, T(name), wrong[k] && h('span', { class: 'dot', role: 'img', 'aria-label': T`有問題` })))),
    h('div', { class: 'kind' }, body))]
}
/** 列名；第一個控制項是單獨的開關時，按名稱也能切換。 */
function title(name, e, id) {
  const box = (e.matches('label') ? e : e.querySelector(':scope > label:first-child'))?.querySelector('input:only-child')
  if (!box) return h('b', {}, T(name))
  box.id = id; return h('b', {}, h('label', { for: id }, T(name)))
}
export const settings = (at, load) => { const id = known(at); return frame(id, load().then(rows => h('div', { class: 'form' }, idle(rowsOf(id, rows), rows.far).map(([name, e], i) => { if (!name) return e; const b = title(name, e, 'set' + i); if (name === want) { want = null; setTimeout(() => land(b, e)) } return [b, e] })))) }
/** 把原本自己一頁的放進設定裡；整類就是那一頁的，標題左邊已經有了。 */
export const inside = (name, page) => REMOTE ? page : (...a) => frame(INSIDE[name], Promise.resolve(page(...a)).then(v => name === INSIDE[name] ? v.slice(1) : v))
