// 聽歌統計。一週從星期一開始；起訖時間用這台電腦的時區算，跨年、日光節約時間都交給 Date。
import { h, ibtn, get, menu, pref, keep, long, toast, REMOTE, send } from './ui.js'
import { card, workCard, face, tabs, trackRow, playBtns, empty } from './items.js'
import { pickList } from './playlist-pick.js'
import { addTo, ask } from './playlist.js'

const KINDS = T.words([['week', '每週'], ['month', '每月'], ['year', '每年'], ['all', '全部|時間']])
const day = (d, n = 0) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n)
/** 這一天所在的那一段：[開始, 下一段的開始]。 */
export function span(kind, d) {
  if (kind === 'week') { const a = day(d, -((d.getDay() + 6) % 7)); return [a, day(a, 7)] }
  if (kind === 'month') return [new Date(d.getFullYear(), d.getMonth(), 1), new Date(d.getFullYear(), d.getMonth() + 1, 1)]
  return [new Date(d.getFullYear(), 0, 1), new Date(d.getFullYear() + 1, 0, 1)]
}
/** 只在不是今年，或一段橫跨兩年時寫出年份。 */
export function label(kind, [a, b], now = new Date()) {
  if (T.lang) return spell(kind, a, day(b, -1), now)
  if (kind === 'year') return `${a.getFullYear()}年`
  if (kind === 'month') return `${a.getFullYear()}年${a.getMonth() + 1}月`
  const z = day(b, -1), two = a.getFullYear() !== z.getFullYear(), md = d => `${d.getMonth() + 1}月${d.getDate()}日`
  return (two || a.getFullYear() !== now.getFullYear() ? `${a.getFullYear()}年` : '') + md(a) + '－' + (two ? `${z.getFullYear()}年` : '') + (!two && a.getMonth() === z.getMonth() ? `${z.getDate()}日` : md(z))
}
/** 其他語言照各自的寫法，年份的規則相同。 */
function spell(kind, a, z, now) {
  const as = o => new Intl.DateTimeFormat(T.lang, o), year = 'numeric'
  if (kind !== 'week') return as(kind === 'year' ? { year } : { year, month: 'long' }).format(a)
  return as({ month: 'short', day: 'numeric', ...((a.getFullYear() !== z.getFullYear() || a.getFullYear() !== now.getFullYear()) && { year }) }).formatRange(a, z)
}
const pad = n => String(n).padStart(2, '0'), iso = d => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
const parse = s => { const m = /^(\d{4})-(\d\d)-(\d\d)$/.exec(s || ''); return m && new Date(+m[1], m[2] - 1, +m[3]) }
/** 拿來比的前一段；還沒過完的只比到同樣的進度。 */
export function past(kind, [a, b], now = new Date()) {
  const p = span(kind, day(a, -1))
  return [p[0], now < b ? new Date(Math.min(+p[1], +p[0] + Math.max(0, now - a))) : p[1]]
}
const url = (r, p) => '/api/stats' + (r ? `?from=${r[0] / 1000}&to=${r[1] / 1000}&since=${p[0] / 1000}&until=${p[1] / 1000}` : '')
const PAST = T.words({ week: ['前一週', '前一週同期'], month: ['前一個月', '前一個月同期'], year: ['前一年', '前一年同期'] })

const strip = (title, kids) => kids.length > 0 && h('section', {}, h('h2', {}, title), h('div', { class: 'strip' }, kids))
const times = n => T`${n.toLocaleString(T.lang)} 次`
const bust = p => h('a', { class: 'bust', href: '#/person/' + p.id, 'data-focus': '', title: p.name }, face(p), h('span', { lang: 'ja' }, p.name), h('small', {}, times(p.hits)))

export async function statsPage(arg) {
  let [kind, at] = (arg || '').split('/')
  if (!KINDS.some(k => k[0] === kind)) kind = pref('stats', 'month')
  if (!KINDS.some(k => k[0] === kind)) kind = 'month'
  keep('stats', kind)
  // 比到這一分鐘就好，同一分鐘再開時電腦不必重算
  const now = new Date(), asked = parse(at)
  let range = kind === 'all' ? null : span(kind, asked || now), soon = new Date(Math.floor(now / 6e4) * 6e4), load = () => get(url(range, range && past(kind, range, soon))), r = await load()
  // 這一段還沒聽歌時，先看最近有紀錄的那一段
  if (range && !asked && !r.n && r.last) { range = span(kind, new Date(r.last * 1000)); r = await load() }
  const go = d => { location.hash = `#/stats/${kind}/${iso(d)}` }
  const pick = k => { location.hash = `#/stats/${k}` + (range && asked && k !== 'all' ? '/' + iso(range[0]) : '') }
  const name = range ? label(kind, range, now) : T`全部|時間`, ids = r.tracks.map(t => t.id), ctx = pickList(ids)
  const save = () => ask(T`存成播放清單`, range ? T`${name}常聽` : T`常聽`, async v => { if (!await send('/api/pl', { name: v, add: { ids } })) return false; toast(T`已新增「${v}」`); return true })
  return Object.assign([
    h('div', { class: 'head' }, h('h1', {}, T`聽歌統計`), h('div', { class: 'tools' }, tabs(KINDS, kind, pick))),
    range && h('div', { class: 'span' }, ibtn('left', T`前一段`, () => go(day(range[0], -1)), { disabled: !r.first || r.first * 1000 >= +range[0] }), h('b', {}, name), ibtn('right', T`後一段`, () => go(range[1]), { disabled: range[1] > now })),
    r.n ? [h('div', { class: 'sub' }, [times(r.n), T`${r.songs.toLocaleString(T.lang)} 首`, long(r.dur), r.before != null && `${PAST[kind][+(now < range[1])]} ${times(r.before)}`].filter(Boolean).map(x => h('span', {}, x))),
      playBtns({ ids }, !REMOTE && ibtn('more', T`更多`, e => menu(e, [[T`存成播放清單`, save], [T`加到播放清單`, () => addTo({ ids })]]), { class: 'btn dots' })),
      h('div', { class: 'stats' },
        strip(T`人物`, r.people.map(bust)), strip(T`第一次聽到`, (r.fresh || []).map(bust)), strip(T`專輯`, r.albums.map(a => { const c = card(a); c.append(h('div', { class: 'by' }, times(a.hits))); return c })), strip(T`作品`, (r.works || []).map(w => { const c = workCard(w); c.append(h('div', { class: 'by' }, times(w.hits))); return c })), strip(T`作曲|多位`, r.composers.map(bust)),
        h('section', {}, h('h2', {}, T`曲目`), h('div', { class: 'rows' }, r.tracks.map((t, i) => trackRow(t, { ids }, true, { ctx, i, note: times(t.hits) })))))]
      : empty(r.first ? T`這段時間沒有播放紀錄` : T`還沒有播放紀錄`)], { air: r.albums.find(a => a.cover)?.cover })
}
