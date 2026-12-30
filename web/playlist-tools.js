// 整理清單與佇列：找出重複、排序、合併、稍後播放、切換佇列、智慧清單範本。
import { h, act, get, menu, dialog, choose, toast, failure, time, send } from './ui.js'
import { addTo, ask } from './playlist.js'

const unit = n => n.toLocaleString(T.lang)
export async function later(source) {
  const r = await send('/api/pl/later', source)
  if (r) toast(r.added ? T`已加到稍後播放，${unit(r.added)} 首` : T`已經在稍後播放裡`)
}

// ---------- 清單 ----------
const SORTS = T.words([['title', '曲名'], ['artist', '演出者'], ['album', '專輯|一張'], ['year', '年份'], ['added', '加入日期'], ['played', '最後播放'], ['plays', '播放次數'], ['dur', '長度']])
/** 排一次就固定下來，之後加的歌照樣放最後。 */
export function sortList(l) {
  const by = choose(T`排序`, SORTS, 'title'), way = choose(T`順序`, [['asc', T`由小到大`], ['desc', T`由大到小`]], 'asc'), at = '/api/pl/' + l.id
  const go = async () => {
    const r = await send(at, { sort: by.value, desc: way.value === 'desc' }); if (!r) return
    d.close(); toast(T`已排序「${l.name}」`, [T`復原`, () => send(at, { order: r.old })])
  }
  const d = dialog(T`排序`, h('div', { class: 'answers' }, by, way, h('button', { class: 'btn main', type: 'button', onclick: go }, T`排序`)))
}

export async function findDups(l) {
  const groups = await get(`/api/pl/${l.id}/dups`).catch(e => void toast(failure(e))); if (!groups) return
  if (!groups.length) return toast(T`沒有重複的歌`)
  const at = '/api/pl/' + l.id, off = new Set(groups.flatMap(g => g.items.filter(i => i.same).map(i => i.item)))
  const go = h('button', { class: 'btn main', type: 'button', onclick: async () => {
    const items = [...off]; if (!await send(at, { remove: items })) return
    d.close(); toast(T`已移除 ${unit(items.length)} 首`, [T`復原`, () => send(at, { restore: items })])
  } })
  const count = () => { go.textContent = T`移除 ${unit(off.size)} 首`; go.disabled = !off.size }
  const row = i => h('button', { type: 'button', class: 'twin', 'aria-pressed': String(off.has(i.item)), onclick: e => { off.has(i.item) ? off.delete(i.item) : off.add(i.item); e.currentTarget.setAttribute('aria-pressed', String(off.has(i.item))); count() } },
    h('span', {}, T`第 ${unit(i.no)} 首`), h('span', { lang: 'ja' }, i.album), h('span', {}, i.dur ? time(i.dur) : ''))
  const d = dialog(T`重複 ${unit(groups.length)} 組`, h('div', { class: 'twins' }, groups.map(g => h('section', {}, h('h3', { lang: 'ja' }, g.title, h('small', {}, g.artist)), g.items.map(row)))), h('footer', {}, go))
  d.classList.add('match'); count()
}

/** 智慧清單的內容會一直變；存成一般清單就固定下來。 */
export const freeze = l => ask(T`存成一般清單`, l.name, async name => { const r = await send('/api/pl', { name, add: { list: l.id } }); if (r) toast(T`已新增「${name}」`); return !!r })

export async function merge(lists, done) {
  ask(T`合併成新清單`, lists[0].name, async name => {
    const r = await send('/api/pl', { name, add: { list: lists[0].id } }); if (!r) return false
    for (const l of lists.slice(1)) if (!await send('/api/pl/' + r.id, { add: { list: l.id }, dup: 'skip' })) return false
    done(); toast(T`已新增「${name}」`); return true
  })
}
export async function removeLists(lists) {
  const gone = []
  for (const l of lists) { if (!await send('/api/pl/' + l.id, { delete: true })) break; gone.push(l) }
  if (gone.length) toast(T`已刪除 ${unit(gone.length)} 份清單`, [T`復原`, async () => { for (const l of gone) await send('/api/pl/' + l.id, { delete: false }) }])
}

/** 曲目多選之後的其他動作。`own` 是自己的清單：{ move, drop, count }。 */
export const moreFor = (ids, rows, own, done) => e => menu(e, [[T`下一首播放`, async () => { if (await act('add', { ids, next: true })) done() }], [T`稍後播放`, async () => { await later({ ids }); done() }],
  ...(own ? [[T`移到最前面`, () => { done(); own.move(rows, 0) }], [T`移到最後面`, () => { done(); own.move(rows, own.count) }], [T`移到其他清單`, () => addTo({ ids }, () => { done(); own.drop(rows) })]] : [])])

// ---------- 佇列 ----------
export const queues = () => get('/api/queues').catch(() => [])
/** 從整份曲目、最愛、最近播放開始的，名稱是電腦給的；其他的是清單或專輯自己的名稱，不翻。 */
const WHOLE = T.words({ 曲目: '曲目', 最愛: '最愛', 最近播放: '最近播放' })
export const queueName = q => (Object.hasOwn(WHOLE, q.name) ? WHOLE[q.name] : q.name) || q.title || T`佇列`
export async function switcher(e) {
  const at = { preventDefault() {}, stopPropagation() {}, target: e.target, clientX: e.clientX, clientY: e.clientY }, l = await queues()
  if (!l.length) return toast(T`沒有其他佇列`)
  menu(at, l.map(q => [T`${queueName(q)}　${unit(q.n)} 首`, () => act('switch', { id: q.id })]))
}

// ---------- 範本 ----------
const rule = (rules, sort, desc, limit = null, all = true) => ({ all, rules, sort, desc, limit })
const c = (f, op, v, role) => ({ f, op, v, role })
export const TEMPLATES = T.words({
  most: ['最常聽', () => rule([c('plays', 'ge', 3)], 'plays', true, 100)],
  miss: ['很久沒聽', () => rule([c('plays', 'ge', 3), c('played', 'out', 180)], 'played', false)],
  fresh: ['最近加入', () => rule([c('added', 'in', 30)], 'added', true)],
  never: ['還沒聽過', () => rule([c('plays', 'eq', 0)], 'random', false, 100)],
  loved: ['最愛，好一陣子沒聽', () => rule([c('liked', 'is', true), c('played', 'out', 90)], 'played', false)],
  hires: ['高解析與 DSD', () => rule([c('quality', 'is', 2), c('quality', 'is', 3)], 'album', false, null, false)],
  who: ['某個人，還沒聽過', () => rule([c('person', 'is', null, 'any'), c('plays', 'eq', 0)], 'album', false)],
})
export const templates = e => menu(e, [[T`空白`, () => location.hash = '#/rule/new'], ...Object.entries(TEMPLATES).map(([k, [name]]) => [name, () => location.hash = '#/rule/new/' + k])])
