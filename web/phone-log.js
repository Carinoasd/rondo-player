// 鎖定畫面播放出問題時查得到的紀錄：只有時間、事件與代號，沒有歌名。最近 500 筆，連得上電腦時送過去，放進問題報告。
const KEY = 'phoneLog', MOST = 500, AGAIN = new Set(['net', 'again', 'waiting', 'frozen'])
const load = () => { try { const l = JSON.parse(localStorage.getItem(KEY)); return Array.isArray(l) ? l : [] } catch { return [] } }
let list = load(), late = 0, busy = false
const save = () => { late = 0; try { localStorage.setItem(KEY, JSON.stringify(list)) } catch { /* 無痕視窗 */ } }
export function note(what, more = '') {
  more = String(more).replace(/[^\w .:-]/g, '').slice(0, 40)
  // 斷線很久時一直重複的，只留第一次和最後一次，不把前面的擠掉
  if (AGAIN.has(what)) {
    const one = x => x[1] + x[2].replace(/\d+$/, ''), same = list.slice(-10).filter(x => one(x) === one([0, what, more]))
    if (same.length > 1) list = list.filter(x => x !== same.at(-1))
  }
  list.push([Date.now(), what, more]); if (list.length > MOST) list = list.slice(-MOST)
  // 在背景隨時可能被系統停掉，馬上存
  if (document.hidden) save(); else late ||= setTimeout(save, 200)
}
export async function flush() {
  if (busy || !list.length) return
  busy = true
  const some = list.slice()
  try {
    const r = await fetch('/api/phone/log', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ list: some }), signal: AbortSignal.timeout(8000) })
    if (r.ok) { const had = new Set(some); list = list.filter(x => !had.has(x)); save() }
  } catch { /* 下次連上再送 */ }
  busy = false
}
addEventListener('pagehide', save)
const os = /(?:iPhone )?OS (\d+[_\d]*)/.exec(navigator.userAgent) || /Android (\d+)/.exec(navigator.userAgent)
note('open', os ? os[0].replace(/_/g, '.') : 'other')
addEventListener('visibilitychange', () => note(document.hidden ? 'hidden' : 'visible'))
for (const x of ['online', 'offline']) addEventListener(x, () => note(x))
