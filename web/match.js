// 外部資料：即時更新，以及改選正確的一筆。
import { h, dialog, get, since, post, date, time, icon, failure } from './ui.js'

// ---------- 即時更新 ----------
const seen = new Map(), watching = new Set()
export function onExt(m) {
  // 最近的排在後面，從最舊的清起；剛掃描完一秒好幾百則，不能每一則都看過全部
  seen.delete(m.tag); seen.set(m.tag, performance.now())
  for (const [k, t] of seen) { if (seen.size <= 300 || performance.now() - t <= 20000) break; seen.delete(k) }
  for (const w of watching) if (w.tags.includes(m.tag)) w.again()
}
/** 換頁時停止更新上一頁。 */
export function dropLive() { for (const w of watching) w.off(); watching.clear() }

/**
 * 讀外部資料並畫出來，有新結果就重畫。
 * 已經有的資料通常很快就回來，所以等一下再讓頁面出現，免得內容跳動。
 */
export async function live(url, draw) {
  let timer, asked = 0, dead = false, more = ''
  const w = { tags: [], again() { clearTimeout(timer); timer = setTimeout(load, 120) }, off() { dead = true; clearTimeout(timer) } }
  const load = async () => {
    const start = since(url + more), n = ++asked
    try {
      const v = await get(url + more)
      if (dead || n !== asked) return
      w.tags = [v.tag, ...(v.tags || []), ...(v.works || []).map(x => x.tag)].filter(Boolean)
      // 自己更新時只等已經在問的，不再多問
      if (v.tags) more = '?asked=' + v.tags
      draw(v)
      // 查詢途中就更新的，再讀一次；一直沒消息的，隔一陣子看看
      if (w.tags.some(t => seen.get(t) > start)) w.again()
      else if (v.busy) { clearTimeout(timer); timer = setTimeout(load, 20000) }
    } catch { /* 離線或已關閉時，頁面只顯示本機資料 */ }
  }
  watching.add(w)
  await Promise.race([load(), new Promise(r => setTimeout(r, 180))])
  return w
}

// ---------- 改選 ----------
const PAGE = { album: id => `https://musicbrainz.org/release/${id}`, person: id => `https://musicbrainz.org/artist/${id}` }
const facts = o => [o.artist, date(o.date), o.note, o.type && TYPE[o.type], o.area, o.country, o.catalog, o.tracks && T`${o.tracks} 首`, o.dur && time(o.dur), o.synced && T`同步`].filter(Boolean).join('　')
export const TYPE = T.words({ Person: '個人', Group: '團體', Character: '角色', Orchestra: '樂團', Choir: '合唱團' })

export async function match(kind, id, title, words) {
  const url = `/api/ext/${kind}/${id}/options`, box = h('div', { class: 'picks', role: 'list' })
  const input = h('input', { type: 'search', 'aria-label': T`搜尋`, value: words || title, spellcheck: 'false' })
  let now = {}
  const pick = async ref => { if (await post(url, { ref })) d.close() }
  const draw = r => {
    now = r
    box.replaceChildren(...r.list.map(o => h('div', { role: 'listitem', class: 'pick' + (o.ref === r.ref && r.state === 'ok' ? ' on' : '') },
      h('button', { type: 'button', onclick: () => pick(o.ref) }, h('span', { lang: 'ja' }, o.title), h('small', { lang: 'ja' }, facts(o))),
      PAGE[kind] && h('a', { href: PAGE[kind](o.ref), target: '_blank', rel: 'noreferrer', 'aria-label': T`在 MusicBrainz 開啟`, title: T`在 MusicBrainz 開啟` }, icon('open')))))
    none.setAttribute('aria-pressed', String(r.state === 'off')); auto.setAttribute('aria-pressed', String(r.by !== 'user'))
  }
  const find = async q => {
    box.classList.add('wait')
    try { draw({ ...now, ...await get(url + (q ? '?q=' + encodeURIComponent(q) : '')) }); if (q && !now.list.length) box.replaceChildren(h('p', { class: 'empty' }, T`沒有結果`)) }
    catch (e) { box.replaceChildren(h('p', { class: 'empty' }, failure(e))) }
    box.classList.remove('wait')
  }
  const none = h('button', { class: 'btn', type: 'button', onclick: () => pick('none') }, T`不要配對`), auto = h('button', { class: 'btn', type: 'button', onclick: () => pick('auto') }, T`自動配對`)
  const d = dialog(title, h('form', { onsubmit: e => { e.preventDefault(); find(input.value.trim()) } }, input, h('button', { class: 'btn main' }, T`搜尋`)), box, h('footer', {}, auto, none))
  d.classList.add('match'); input.select()
  await find('')
  if (!now.list?.length && now.on !== false) find(input.value.trim())
}
