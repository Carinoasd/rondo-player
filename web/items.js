// 專輯卡、人物、曲目列。
import { h, icon, ibtn, act, queued, get, menu, time, virtual, settle, toast, failure, loved, memo, send, dialog, REMOTE, hook, post } from './ui.js'
import { state } from './player.js'
import { match } from './match.js'
import { listItems } from './playlist.js'
import { pickList, pickable, toggle } from './playlist-pick.js'
import * as shelf from './shelf.js'
import { edit, pickAlbums, isChosen } from './edit.js'
import { others } from './versions.js'

export const ROLE = T.words({ artist: '演出', composer: '作曲', lyricist: '作詞', arranger: '編曲' })

export function cover(o, size = 's', cls = 'cover') {
  const none = () => h('div', { class: cls + ' nocover', lang: 'ja' }, h('span', {}, o.title || ''))
  if (!o.cover) return none()
  // 大封面照原比例放，還沒讀到時先佔好位置（data-wait），文字才不會跳
  const big = size === 'l', e = h('img', { class: cls, src: `/cover/${o.cover}_${size}.jpg`, alt: '', loading: big ? 'eager' : 'lazy', decoding: 'async', 'data-wait': big, onload: () => e.removeAttribute('data-wait'), onerror: () => e.replaceWith(none()) })
  return e
}
/** 圓形照片；沒有照片時用這個人的專輯封面，再沒有才用名字的第一個字。 */
export function face(p, size = 's') {
  const none = () => h('div', { class: 'face', 'aria-hidden': 'true', lang: 'ja' }, [...p.name][0])
  if (!p.photo && !p.cover) return none()
  const e = h('img', { class: 'face', src: `/cover/${p.photo || p.cover}_${size}.jpg`, alt: '', loading: 'lazy', decoding: 'async', onerror: () => e.replaceWith(none()) })
  return e
}
export const plink = (id, name) => h('a', { href: '#/person/' + id, lang: 'ja' }, name)
/** 外部資料裡的人：音樂庫有的連到人物頁，其他有編號的連到他參與的專輯。 */
export const maybe = p => p.id ? plink(p.id, p.name) : p.ref ? h('a', { href: '#/crew/' + p.ref, lang: 'ja' }, p.name) : h('span', { lang: 'ja' }, p.name)

/** 從線上補的作者：連結和 `maybe` 相同，滑鼠移上去看得到來源。 */
export const found = list => h('span', { class: 'found-by', title: `${list.map(p => p.name).join(T`、`)}　MusicBrainz` }, list.map((p, i) => [i ? T`、` : '', maybe(p)]))

/** 人名連結；同一角色的多位聲優合併成「角色 (CV. 甲、乙)」。 */
export function people(credits, role) {
  const list = role ? credits.filter(c => c.role === role) : credits, out = [], groups = new Map()
  for (const c of list) {
    const k = c.char_id ? 'c' + c.char_id : 'p' + c.id
    if (!groups.has(k)) groups.set(k, []); groups.get(k).push(c)
  }
  for (const g of groups.values()) {
    if (out.length) out.push(T`、`)
    if (g[0].char_id) out.push(plink(g[0].char_id, g[0].char), ' (', g.map((c, i) => [i ? T`、` : '', plink(c.id, c.name)]), ')')
    else out.push(plink(g[0].id, g[0].name))
  }
  return out
}

/** 放不下的名字，滑鼠移上去看得到全部。 */
export const whole = e => { if (e.textContent) e.title = e.textContent; return e }

/** 專輯的演出者，點得進去；只有名稱時照原本的寫。`note` 是這一頁要寫的別的內容。 */
export const by = a => a.note ? h('span', { lang: document.documentElement.lang }, a.note) : a.who?.length ? people(a.who) : a.artist

let shell = false
/** 這台電腦上的 Rondo 能做什麼、是不是第一次用；開啟時只問一次。 */
export const hello = REMOTE ? null : get('/api/welcome').catch(() => ({}))
hello?.then(w => { shell = w.pick })
/** 開啟檔案位置，`src` 是 { track } 或 { album }。只有電腦上的 Rondo 視窗有。專輯分在好幾處時讓人選。 */
export const where = src => shell && [T`開啟檔案位置`, async () => {
  const r = await send('/api/reveal', src); if (!r) return
  if (r.short) toast(T`路徑太長，開到這一層為止`)
  if (r.choose) { const d = dialog(T`開啟檔案位置`, h('div', { class: 'picks' }, r.choose.map(x => h('div', { class: 'pick' }, h('button', { type: 'button', onclick: () => { d.close(); where({ track: x.track })[1]() } }, x.folder))))) }
}]

// 選單一行一項，新功能在這裡加一行
export const albumMenu = a => [
  [T`播放`, () => act('play', { album: a.id })],
  [T`隨機播放`, () => act('play', { album: a.id, shuffle: true })],
  [T`下一首播放`, () => act('add', { album: a.id, next: true })],
  [T`加到佇列`, () => queued({ album: a.id })],
  [T`開始電台`, () => act('radio', { album: a.id })],
  ...(hook.more?.({ album: a.id }) || []),
  ...listItems({ album: a.id }, 'album', a.id),
  where({ album: a.id }),
  !REMOTE && [T`更正專輯`, () => edit('album', a.id, a.title)],
  !REMOTE && [T`更正線上資料`, () => match('album', a.id, a.title, `${a.title} ${a.artist}`)],
  !REMOTE && [T`選取`, () => pickAlbums(a.id)],
]

/** 標題依長短決定字級，見 style.css 的 --len。 */
export const wide = t => `--len:${Math.max(1, [...t].reduce((n, c) => n + (c.codePointAt(0) < 0x2e80 ? .58 : 1), 0)).toFixed(1)}`

export function card(a, start, big) {
  return h('article', { class: 'card' + (big ? ' xl' : '') + (isChosen(a.id) ? ' chosen' : ''), 'data-album': String(a.id), oncontextmenu: e => menu(e, albumMenu(a)) },
    h('div', { class: 'art' }, h('a', { href: '#/album/' + a.id, tabindex: '-1', 'aria-hidden': 'true' }, cover(a, big ? 'l' : 's')),
      ibtn('play', T`播放 ${start?.title || a.title}`, () => act('play', { album: a.id, start: start?.id }), { class: 'go', tabindex: '-1' })),
    h('a', { class: 'title', href: '#/album/' + a.id, lang: 'ja', title: a.title, 'data-focus': '' }, a.title),
    whole(h('div', { class: 'by', lang: 'ja' }, start ? start.title : by(a))))
}
/** 專輯在一排裡的樣子，依外觀而定。 */
export const tile = (a, start) => shelf.on() ? shelf.book(a, start) : card(a, start)
export const person = p => h('a', { class: 'human', href: '#/person/' + p.id, 'data-focus': '', title: p.name }, face(p), h('span', { class: 'name', lang: 'ja' }, p.name), p.n != null && h('small', {}, String(p.n)))

/** 作品裡的歌，順序和作品頁相同。 */
export const workMenu = w => { const src = { work: w.key || w.work }; return [[T`播放`, () => act('play', src)], [T`隨機播放`, () => act('play', { ...src, shuffle: true })], [T`下一首播放`, () => act('add', { ...src, next: true })], [T`加到佇列`, () => queued(src)], [T`開始電台`, () => act('radio', src)], ...(hook.more?.(src) || []), ...listItems(src).slice(0, 2)] }
export const WORK = T.words({ anime: '動畫', game: '遊戲', film: '電影', tv: '影集' })
export function workCard(w) {
  const to = '#/work/' + encodeURIComponent(w.key)
  return h('article', { class: 'card', oncontextmenu: e => menu(e, workMenu(w)) },
    h('div', { class: 'art' }, h('a', { href: to, tabindex: '-1', 'aria-hidden': 'true' }, cover(w)), ibtn('play', T`播放 ${w.title}`, () => act('play', { work: w.key }), { class: 'go', tabindex: '-1' })),
    h('a', { class: 'title', href: to, lang: 'ja', title: w.title, 'data-focus': '' }, w.title),
    h('div', { class: 'by' }, [WORK[w.kind], w.year].filter(Boolean).join('　')))
}

const cells = (min, gap, extra) => w => { const phone = w < 560, m = phone ? min * .78 : min, g = phone ? 14 : gap, cols = Math.max(phone ? 2 : 1, Math.floor((w + g) / (m + g))); return { cols, height: extra((w - g * (cols - 1)) / cols, phone) } }
/** `sort` 是目前的排序，書架用它分段。 */
export const albumGrid = (list, sort) => {
  const box = shelf.on() ? shelf.wall(list, sort) : virtual(list.length, cells(170, 20, (w, phone) => Math.round(w) + (phone ? 68 : 78)), i => card(list[i]), 'grid').box
  box.dataset.albums = ''; box.ids = list.map(a => a.id) // 全選時用
  return box
}
export const workGrid = list => virtual(list.length, cells(170, 20, (w, phone) => Math.round(w) + (phone ? 68 : 78)), i => workCard(list[i]), 'grid').box
export const peopleGrid = list => virtual(list.length, cells(132, 24, (w, phone) => Math.round(w) + (phone ? 82 : 90)), i => person(list[i]), 'humans').box

/** 一大多小：第一張佔兩欄兩列，其餘排成兩列。欄數由 style.css 的 --mosaic 決定；縮放視窗、打開佇列時會變，張數跟著補齊。 */
const mosaicSize = () => { const c = +getComputedStyle(document.body).getPropertyValue('--mosaic'); return c < 4 ? 9 : 1 + 2 * (c - 2) }
const mosaics = new ResizeObserver(es => requestAnimationFrame(() => es.forEach(({ target: e }) => e.isConnected ? e.refit() : mosaics.unobserve(e))))
export function mosaic(list) {
  if (shelf.on()) return shelf.rail(list)
  let n = 0
  const box = h('div', { class: 'mosaic' })
  box.refit = () => {
    const to = Math.min(list.length, mosaicSize()); if (to === n) return
    while (n > to) { box.lastChild.remove(); n-- }
    for (; n < to; n++) box.append(card(list[n], null, n === 0))
    box.sized?.()
  }
  box.refit(); mosaics.observe(box)
  return box
}
/** 先看一部分，按下數字換成整份清單。 */
export function albumSet(title, list, first = mosaic, n) {
  if (shelf.on()) [first, n] = [shelf.years, shelf.MANY]
  const kept = memo.now, key = 'all ' + title, box = h('div'), more = h('button', { class: 'all', type: 'button', 'aria-label': T`全部 ${list.length} 張`, onclick: () => { kept[key] = !kept[key]; draw(); settle() } }, T`全部`, h('small', {}, String(list.length)))
  const sized = () => { more.hidden = !kept[key] && list.length <= (n ?? mosaicSize()) }
  const draw = () => { more.setAttribute('aria-expanded', String(!!kept[key])); const e = kept[key] ? albumGrid(list) : first(list); e.sized = sized; box.replaceChildren(e); sized() }
  draw()
  return h('section', {}, h('div', { class: 'cap' }, h('h2', {}, title), more), box)
}

export function hearts(id, on) { loved(id, on); hook.loved?.(id, on); if (state.track?.id === id) state.track.liked = on; document.querySelectorAll(`.heart[data-id="${id}"]`).forEach(x => x.setAttribute('aria-pressed', String(on))) }
let liking = Promise.resolve(), sending = 0
export const loving = () => sending > 0
export function heart(t) {
  // 同一首歌會同時出現在播放列、清單與播放畫面：以按下時看到的為準，每一個都跟著變
  return ibtn('heart', T`最愛|一首`, async e => {
    const on = e.currentTarget.getAttribute('aria-pressed') !== 'true'; hearts(t.id, on)
    // 連按時一個送完再送下一個，才不會後按的先到
    sending++; const sent = liking = liking.then(() => act('like', { id: t.id, on })); const ok = await sent; sending--; if (!ok) hearts(t.id, !on)
  }, { class: 'heart', 'aria-pressed': String(!!t.liked), 'data-id': String(t.id) })
}
/** 說過多播的歌，與電台不播的歌、專輯、人物的編號。再按一次就取消。 */
let more = new Set(), muted = { track: new Set(), album: new Set(), person: new Set() }
const learn = () => Promise.all([get('/api/taste'), get('/api/mute')]).then(([l, m]) => {
  more = new Set(l.filter(x => x[1] > 0).map(x => x[0]))
  muted = { track: new Set(m.songs.map(x => x.id)), album: new Set(m.albums.flatMap(x => x.ids)), person: new Set(m.people.map(x => x.id)) }
}).catch(() => {})
// 重新掃描、合併或分開之後，編號可能不同
if (!REMOTE) { learn(); for (const t of ['rondo:library', 'rondo:changed']) addEventListener(t, learn) }
/** `kind` 是 track、album、person。復原只改回設定：佇列這時可能已經換過，不去動它。`liked` 是原本說過多播這類。 */
export async function mute(kind, id, name, on, liked) {
  const was = kind === 'track' && more.has(id)
  if (!await send('/api/do/mute', { kind, id, on })) return
  if (liked) await act('taste', { id, v: 1 })
  await learn(); dispatchEvent(new Event('rondo:muted'))
  toast(on ? T`電台不再播「${name}」` : T`電台可以播「${name}」了`, [T`復原`, () => mute(kind, id, name, !on, was)])
}
const MUTE = T.words({ track: '電台別播這首', album: '電台別播這張', person: '電台別播這個人' }), UNMUTE = T.words({ track: '電台可以播這首', album: '電台可以播這張', person: '電台可以播這個人' })
export const muteMenu = (kind, id, name) => { const on = muted[kind].has(id); return !REMOTE && [(on ? UNMUTE : MUTE)[kind], () => mute(kind, id, name, !on)] }
export function tasteMenu(t) {
  const on = more.has(t.id)
  return REMOTE ? [] : [[on ? T`取消多播這類` : T`多播這類`, async () => { if (await act('taste', { id: t.id, v: on ? 0 : 1 })) learn() }], muteMenu('track', t.id, t.title)]
}
const songMenu = (t, start, withCover, at = {}) => [
  [T`播放`, start],
  [T`下一首播放`, () => act('add', { ids: [t.id], next: true })],
  [T`加到佇列`, () => queued({ ids: [t.id] })],
  [T`開始電台`, () => act('radio', { track: t.id })],
  ...tasteMenu(t),
  ...listItems({ ids: [t.id] }, 'track', t.id),
  ...(at.menu || (at.ctx && !REMOTE ? [[T`選取`, () => toggle(at.ctx, at.i)]] : [])),
  !REMOTE && [T`接龍到另一首`, async () => (await import('./chain.js')).toWhere(t)],
  withCover && [T`前往專輯`, () => location.hash = '#/album/' + t.album_id],
  ...(hook.more?.({ ids: [t.id] }) || []),
  where({ track: t.id }),
  ...themeMenu(t.id, at.theme?.()),
  !REMOTE && [T`更正曲目`, () => edit('track', t.id, t.title)],
  !REMOTE && [T`更正歌詞`, () => match('lyrics', t.id, t.title, `${t.title} ${t.artist}`)],
  others(t),
]
const USE = T.words({ 0: '片頭曲', 1: '片尾曲', 2: '插入歌' })
/** 這首在動畫裡是什麼歌；`link` 要不要寫是哪一部。 */
const themed = (list, link) => list?.length > 0 && h('small', { class: 'use' }, list.map(x => h('span', {}, link && [h('a', { href: '#/work/' + encodeURIComponent(x.key), lang: 'ja' }, x.title), ' '], h('span', { class: 'as' }, x.uses.map(u => USE[u]).join(T`、`)), x.year && h('span', { class: 'on-air' }, ' ' + x.year))), h('span', { class: 'src' }, 'Bangumi'))
/** 對錯的拿掉，之後可以放回來。`taken` 是已經拿掉的。 */
function themeMenu(id, { list, taken } = {}) {
  if (REMOTE) return []
  const set = async (x, on) => { if (await post(`/api/ext/song/${id}/options`, { work: x.key, on })) { dispatchEvent(new Event('rondo:changed')); toast(on ? T`已放回「${x.title}」` : T`已從「${x.title}」拿掉`, [T`復原`, () => set(x, !on)]) } }
  return [...(list || []).map(x => [T`不是「${x.title}」的歌`, () => set(x, false)]), ...(taken || []).map(x => [T`放回「${x.title}」`, () => set(x, true)])]
}
/** `at` 是這一列在清單裡的位置：{ ctx, i, nth, item, menu, grip }，見 `trackList`；`note` 代替長度，`theme()` 是在動畫裡是什麼歌：{ list, link, taken }。 */
export function trackRow(t, source, withCover, at = {}) {
  const start = () => act('play', { ...source, start: t.id, item: at.item, nth: at.nth?.() }), items = () => songMenu(t, start, withCover, at), mark = at.theme && h(withCover ? 'span' : 'div', { class: 'uses' })
  // 專輯頁的資料晚一點才到，到了再叫一次
  const tell = () => { const x = at.theme(); mark.replaceChildren(...[themed(x?.list, x?.link)].filter(Boolean)); row?.linked?.() }
  let row
  if (mark) tell()
  row = pickable(h('div', { class: 'row' + (withCover ? ' cov' : '') + (state.track?.id === t.id ? ' on' : ''), 'data-track': String(t.id), ondblclick: start, oncontextmenu: e => menu(e, items()) },
    h('button', { class: 'num', type: 'button', 'aria-label': T`播放 ${t.title}`, 'aria-current': state.track?.id === t.id ? 'true' : null, onclick: start, 'data-focus': '' }, withCover ? cover(t) : h('span', {}, String(t.no ?? '')), icon('play')),
    h('div', { class: 'what' }, h('div', { class: 't', lang: 'ja', title: t.title }, t.title), whole(h('div', { class: 'who' }, withCover && mark, people(t.credits, 'artist'))), !withCover && mark),
    whole(h('div', { class: 'who comp' }, people(t.credits, 'composer'))),
    at.grip?.(t.title) || heart(t), h('span', { class: 'time' }, at.note || time(t.dur)), ibtn('more', T`更多`, e => menu(e, items()), { class: 'more' })), at.ctx, at.i)
  if (mark) row.tell = tell
  if (at.links) linked(row, t, at)
  return row
}
let made = 0
/** 專輯頁：點歌名（或旁邊的箭頭）在下面打開歌手、作曲與動畫，名字都點得進去。只有電腦的書架外觀看得到，其他外觀由樣式藏起來。 */
function linked(row, t, at) {
  const name = row.querySelector('.t'), id = 'links' + ++made
  let box = null
  const show = on => {
    row.classList.toggle('open', on); button.setAttribute('aria-expanded', String(on))
    if (!on) { box?.remove(); box = null; return }
    box = h('div', { class: 'links', id, role: 'group', 'aria-label': t.title }); fill(); row.after(box)
  }
  const fill = () => {
    const own = people(t.credits, 'composer'), more = row.querySelector('.comp .found-by')?.cloneNode(true), list = at.theme?.()?.list || [], line = (k, v) => [h('dt', {}, k), h('dd', {}, v)]
    box.replaceChildren(h('dl', {}, [people(t.credits, 'artist')].filter(x => x.length).map(x => line(T`歌手`, x)), own.length ? line(T`作曲`, own) : more && line(T`作曲`, more),
      list.length > 0 && line(T`動畫`, list.map(x => h('div', {}, h('a', { href: '#/work/' + encodeURIComponent(x.key), lang: 'ja' }, x.title), h('small', {}, x.uses.map(u => USE[u]).join(T`、`)))))))
  }
  const button = h('button', { class: 'fold-out', type: 'button', 'aria-expanded': 'false', 'aria-controls': id, 'aria-label': T`${t.title} 的歌手、作曲與動畫`, onclick: e => { e.stopPropagation(); show(!box) }, ondblclick: e => e.stopPropagation() }, icon('down'))
  // 點兩下還是播放：第二下剛好把第一下打開的收起來
  name.replaceChildren(h('span', { onclick: () => { if (getComputedStyle(button).display !== 'none') show(!box) } }, t.title), button)
  row.linked = () => { if (box) fill() }
}

/** 推薦的歌：封面、歌名與理由，從這首開始放整批。 */
export function songCard(t, ids) {
  const start = () => act('play', { ids, start: t.id })
  return h('article', { class: 'card', oncontextmenu: e => menu(e, songMenu(t, start, true)) },
    h('div', { class: 'art' }, h('a', { href: '#/album/' + t.album_id, tabindex: '-1', 'aria-hidden': 'true' }, cover(t)), ibtn('play', T`播放 ${t.title}`, start, { class: 'go', tabindex: '-1' })),
    h('a', { class: 'title', href: '#/album/' + t.album_id, lang: 'ja', title: t.title, 'data-focus': '' }, t.title), why(t.why))
}

/** 曲目清單的疏密，高度和 style.css 的 data-rows 一致。 */
const rowsTight = () => document.documentElement.dataset.rows === 'tight'
const PAGE = 100
/**
 * 整份清單只先拿編號，捲到哪裡才讀哪裡的內容。
 * 播放清單另外給：`ctx` 選取的範圍、`known` 已經讀過的歌、`item(i)` 項目編號、`menu(i)` 多的選項、`grip(i, 名稱)` 換順序的把手、`lost(i)` 找不到的那一列（編號是 0）、`theme(編號)` 這首在動畫裡是什麼歌。
 */
export function trackList(ids, source, { ctx = pickList(ids), known = new Map(), item, menu, grip, lost, theme } = {}) {
  const pages = new Set(), blank = () => h('div', { class: 'row cov wait' })
  const load = p => {
    if (pages.has(p)) return
    pages.add(p)
    const want = [...new Set(ids.slice(p * PAGE, (p + 1) * PAGE))].filter(i => i && !known.has(i))
    if (want.length) get('/api/rows?ids=' + want.join(',')).then(list => {
      list.forEach(t => known.set(t.id, t))
      const [a, b] = v.shown()
      for (let i = Math.max(a, p * PAGE); i < Math.min(b, (p + 1) * PAGE); i++) v.swap(i, make(i))
    }).catch(e => { pages.delete(p); toast(failure(e)) })
  }
  const make = i => { if (!ids[i]) return lost(i); load(Math.floor(i / PAGE)); const t = known.get(ids[i]); return t ? trackRow(t, source, true, { ctx, i, theme: theme && (() => theme(t.id)), nth: () => ids.slice(0, i).filter(x => x === ids[i]).length, item: item?.(i), menu: menu?.(i), grip: grip && (name => grip(i, name)) }) : blank() }
  const v = virtual(ids.length, w => ({ cols: 1, height: rowsTight() ? w < 560 ? 52 : 46 : 60 }), make, 'rows')
  v.box.loved = (id, on) => { const t = known.get(id); if (t) t.liked = on }
  return v.box
}

const WHY = T.words({ artist: '演出', char: '角色', composer: '作曲', lyricist: '作詞', arranger: '編曲', work: '作品|一部', genre: '曲風', year: '年代', rel: '相關', with: '合作', near: '同作品' })
/** 電台選這首歌的理由：共同點的種類與名稱。 */
export const why = w => w && h('div', { class: 'why who' }, h('small', {}, WHY[w.k] || ''), w.key ? h('a', { href: '#/work/' + encodeURIComponent(w.key), lang: 'ja' }, w.name) : w.id ? plink(w.id, w.name) : h('span', {}, w.name))
export const names = list => h('div', { class: 'names' }, list.map(p => h('span', {}, maybe(p), p.n != null && h('small', {}, String(p.n)))))
export const tabs = (opts, cur, pick) => {
  const box = h('div', { class: 'tabs' }, opts.map(([v, t, n]) => h('button', { type: 'button', 'aria-pressed': String(v === cur), onclick: e => {
    box.querySelectorAll('button').forEach(b => b.setAttribute('aria-pressed', String(b === e.currentTarget))); pick(v)
  } }, t, n != null && h('small', {}, String(n)))))
  return box
}
/** 幾個選項選一個，全部看得到。沒有存成就變回來。 */
export function pickOne(label, opts, value, save) {
  const mark = () => box.querySelectorAll('button').forEach((b, i) => b.setAttribute('aria-pressed', String(opts[i][0] === value)))
  const box = tabs(opts, value, async v => { if (v === value) return; const was = value; value = v; if (!await save(v) && value === v) { value = was; mark() } })
  box.setAttribute('role', 'group'); box.setAttribute('aria-label', label)
  Object.defineProperty(box, 'value', { get: () => value, set: v => { value = v; mark() } })
  return box
}
export const playBtns = (src, ...more) => h('div', { class: 'acts' },
  h('button', { class: 'btn main', type: 'button', onclick: () => act('play', src) }, icon('play'), T`播放`),
  h('button', { class: 'btn', type: 'button', onclick: () => act('play', { ...src, shuffle: true }) }, icon('shuffle'), T`隨機播放`),
  (src.album || src.person || src.list || src.tag || src.work) && h('button', { class: 'btn', type: 'button', onclick: () => act('radio', src) }, icon('radio'), T`電台`), more)
export const empty = (...x) => h('p', { class: 'empty' }, ...x)
