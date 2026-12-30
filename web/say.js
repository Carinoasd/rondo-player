// 打一句話就放歌：電腦看懂了什麼（core/src/say.rs），換成一列字與可以做的事。只有這裡知道怎麼說，指令面板與搜尋頁共用。
import { h, icon, act, get, queued, toast, long, send, menu, REMOTE } from './ui.js'
import { addTo, mayAdd } from './playlist.js'
import { later } from './playlist-tools.js'

const ROLE = T.words({ artist: '演出', composer: '作曲', lyricist: '作詞', arranger: '編曲', voice: '聲優|一位', char: '角色' }), USE = T.words({ op: '片頭曲', ed: '片尾曲', in: '插入歌' })
const FLAGS = T.words({ liked: '最愛', old: '很久沒聽', new: '最近加入', ost: '原聲帶', inst: '伴奏', live: '現場版', remix: '混音版', piano: '鋼琴版' }), ORDER = T.words({ random: '隨機', new: '新到舊', old: '舊到新', plays: '最常聽', long: '長到短', short: '短到長' })
const DOT = ' · '

const years = ([a, b]) => a == null ? T`${b} 年以前` : b == null ? T`${a} 年以後` : a === b ? T`${a} 年` : `${a}–${b}`
const mins = s => s % 60 ? `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}` : T`${s / 60} 分鐘`
/** 同一個人的好幾種身分寫在一起。 */
const people = who => { const by = new Map(); for (const [n, r] of who) by.set(n, [...(by.get(n) || []), r]); return [...by].map(([n, r]) => r[0] === 'any' ? n : T`${n}（${r.map(x => ROLE[x]).join(T`、`)}）`) }
function parts(a) {
  return [a.who && people(a.who).join(a.who_or ? T` 或 ` : T`、`), a.work && (a.work.length > 3 ? T`${a.work[0]} 等 ${a.work.length} 部` : a.work.join(T`、`)), a.theme && a.theme.map(u => USE[u]).join(T`、`), a.years && a.years.map(years).join(T`、`),
    a.heard === true && T`聽過`, a.heard === false && T`沒聽過`, ...Object.keys(FLAGS).map(k => a[k] && FLAGS[k]),
    a.each && (a.each[0] == null ? T`每首 ${mins(a.each[1])}以內` : a.each[1] == null ? T`每首 ${mins(a.each[0])}以上` : T`每首 ${mins(a.each[0])}到 ${mins(a.each[1])}`)].filter(Boolean)
}
/** 理解成什麼，一句話。 */
export function meaning(a) {
  const not = a.not && parts(a.not).join(T`、`)
  return [...parts(a), not && T`不要${not}`, a.total && T`共 ${mins(a.total)}以內`, a.order && ORDER[a.order]].filter(Boolean).join(DOT) || T`全部的歌`
}

const listName = a => typeof a.save === 'string' ? a.save : meaning({ ...a, order: null }).slice(0, 100)
async function keep(x) {
  const name = listName(x.ask), r = await send('/api/pl', { name, add: { ids: x.ids } })
  if (r) { toast(T`已存成「${name}」`); location.hash = '#/list/' + r.id }
}
const play = x => act('play', { ids: x.ids })
const count = x => T`${x.n.toLocaleString(T.lang)} 首` + DOT + long(x.dur)
/** 可以做的事，第一個是按 Enter 的。 */
export function deeds(x) {
  const src = { ids: x.ids }, save = [T`存成播放清單`, 'plus', () => keep(x)], go = [T`播放`, 'play', () => play(x)], may = !REMOTE || mayAdd()
  return [...(x.ask.save && may ? [save, go] : [go, may && save]), [T`隨機播放`, 'shuffle', () => act('play', { ...src, shuffle: true })], [T`下一首播放`, 'next', () => act('add', { ...src, next: true })], [T`加到佇列`, 'queue', () => queued(src)],
    may && [T`加到播放清單`, 'plus', () => addTo(src)], may && [T`稍後播放`, 'list', () => later(src)]].filter(Boolean)
}

/** 這句話的意思；只是平常的搜尋、或離線時是空的。 */
export const listen = q => get('/api/say?q=' + encodeURIComponent(q)).catch(() => null)
/** 要多出來的幾列：文字、小字、圖示、做什麼。沒有 `x` 的只是說明，按了沒有作用。 */
export function rows(r) {
  if (!r) return []
  const row = x => ({ text: meaning(x.ask), small: x.ask.save ? T`存成「${listName(x.ask)}」` + DOT + count(x) : count(x), icon: x.ask.save ? 'plus' : 'play', x })
  if (r.kind === 'play') return [row(r)]
  if (r.kind === 'pick') return [{ text: T`是哪一個？`, small: '', icon: 'find' }, ...r.list.map(x => { const o = row(x); return { ...o, text: x.is.map(([k, n]) => k === 'work' ? T`作品《${n}》` : T`人物「${n}」`).join(T`、`), small: [o.text, o.small].join(DOT) } })]
  if (r.kind === 'stuck') return [{ text: T`看不懂「${r.bad.join(T`、`)}」`, small: '', icon: 'find' }]
  return [{ text: T`找不到符合的歌`, small: meaning(r.ask), icon: 'find' }]
}

/** 搜尋頁最上面的一列。 */
export function banner(r) {
  const list = rows(r); if (!list.length) return null
  return h('div', { class: 'said' }, list.map(o => o.x ? h('div', {}, h('button', { type: 'button', class: 'go', 'data-focus': '', onclick: () => deeds(o.x)[0][2]() }, icon(o.icon), h('span', { lang: 'ja' }, o.text, h('small', {}, o.small))),
    h('button', { type: 'button', class: 'more', 'aria-label': T`更多`, onclick: e => menu(e, deeds(o.x).slice(1).map(d => [d[0], d[2]])) }, icon('more'))) : h('p', { role: 'status' }, icon(o.icon), h('span', { lang: 'ja' }, o.text, o.small && h('small', {}, o.small)))))
}
