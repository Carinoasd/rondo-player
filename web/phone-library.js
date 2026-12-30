// 連不到電腦時的音樂庫：用下載好的歌回答畫面要的清單，形狀和電腦的 API 一樣。不碰畫面。
import { songs } from './phone-store.js'
import { entry, find, fold } from './phone-find.js'

const collator = new Intl.Collator('ja'), abc = (a, b) => collator.compare(a, b)
const inAlbum = (a, b) => (a.disc || 0) - (b.disc || 0) || (a.no || 0) - (b.no || 0) || abc(a.title, b.title)
let made = null
export const stale = () => { made = null }

/** 編號只有同一個名稱的才算同一個：從電腦消失的歌記著舊編號，可能已經是別人的。 */
function naming() {
  const names = new Map(), other = new Map(); let low = 0
  return (id, name) => {
    if (id == null) return id
    if (!names.has(id)) names.set(id, name)
    if (names.get(id) === name) return id
    const k = id + '\n' + name; if (!other.has(k)) other.set(k, --low)
    return other.get(k)
  }
}
function build() {
  const list = [...songs.values()].filter(s => s.state === 'done').sort((a, b) => (a.id < 0) - (b.id < 0) || b.at - a.at)
  const disc = naming(), who = naming(), tracks = new Map(), albums = new Map(), people = new Map()
  const human = (id, name, t) => {
    if (!people.has(id)) people.set(id, { id, name, tracks: new Set(), roles: {}, read: new Set() })
    const p = people.get(id); p.tracks.add(t); return p
  }
  for (const s of list) {
    const old = s.track, read = s.read?.p || {}
    const t = { ...old, id: s.id, album_id: disc(old.album_id, old.album), credits: (old.credits || []).map(c => ({ ...c, id: who(c.id, c.name), char_id: who(c.char_id, c.char) })) }
    tracks.set(s.id, t)
    if (!albums.has(t.album_id)) albums.set(t.album_id, { id: t.album_id, title: t.album, artist: '', year: null, cover: t.cover, added: s.at, plays: 0, q: 0, genre: [], row: null, read: s.read?.a, tracks: [] })
    const a = albums.get(t.album_id); a.tracks.push(t); a.plays += t.plays || 0; a.cover ||= t.cover
    a.q = Math.max(a.q, t.ext === 'dsf' || t.ext === 'dff' || t.ext === 'iso' ? 3 : t.bits > 16 || (t.bits && t.rate > 48000) ? 2 : t.bits ? 1 : 0)
    if (!a.row && s.album?.title === t.album) a.row = s.album
    t.credits.forEach((c, i) => {
      const p = human(c.id, c.name, t); (p.roles[c.role] ??= new Set()).add(t)
      for (const r of read[old.credits[i].id] || []) p.read.add(r)
      if (c.char_id == null) return
      const x = human(c.char_id, c.char, t); x.char = true
      for (const r of read[old.credits[i].char_id] || []) x.read.add(r)
      for (const [a, b] of [[p, x], [x, p]]) (a.cast ??= new Map()).set(b, (a.cast.get(b) || new Set()).add(t))
    })
  }
  for (const a of albums.values()) {
    a.tracks.sort(inAlbum); a.n = a.tracks.length; a.dur = a.tracks.reduce((n, t) => n + (t.dur || 0), 0)
    // 還沒補到專輯資料的，每一首都有的演出者就是專輯的
    const all = a.tracks[0].credits.filter(c => c.role === 'artist' && a.tracks.every(t => t.credits.some(x => x.role === 'artist' && x.id === c.id && x.char_id === c.char_id)))
    a.who = a.row?.who?.map(c => ({ ...c, id: who(c.id, c.name), char_id: who(c.char_id, c.char) })) || all
    a.artist = a.row?.artist || (a.tracks.every(t => t.artist === a.tracks[0].artist) ? a.tracks[0].artist : all.map(c => c.name).join('、')) || ''; a.year = a.row?.year ?? null
  }
  for (const p of people.values()) {
    p.n = p.tracks.size; p.plays = [...p.tracks].reduce((n, t) => n + (t.plays || 0), 0); p.cover = [...(p.roles.artist || p.tracks)].find(t => t.cover)?.cover
  }
  const order = [...tracks.values()].sort((a, b) => abc(a.title, b.title)), reads = new Map(list.map(s => [s.id, s.read?.t || []]))
  return {
    tracks, albums, people, order,
    find: [[...people.values()].sort((a, b) => b.n - a.n).map(p => entry(p, p.name, '', '', p.n / 4 + p.plays, [...p.read])), [...albums.values()].map(a => entry(a, a.title, a.artist, '', a.plays, a.read)),
      order.map(t => entry(t, t.title, t.artist, t.album, t.plays, reads.get(t.id), t.credits.map(c => c.name)))],
  }
}
const all = () => made ??= build()
/** 先算好，第一次打字才不用等。 */
export const ready = () => { all() }

const card = a => ({ id: a.id, title: a.title, artist: a.artist, year: a.year, cover: a.cover, n: a.n, added: a.added, who: a.who, plays: a.plays, q: a.q, genre: [] })
const human = p => ({ id: p.id, name: p.name, n: p.n, plays: p.plays, photo: null, cover: p.cover, is_char: p.char ? 1 : 0 })
const most = m => [...m].map(([p, l]) => ({ id: p.id, name: p.name, n: l.size })).sort((a, b) => b.n - a.n || abc(a.name, b.name))
const byYear = (a, b) => (b.year || 0) - (a.year || 0) || abc(a.title, b.title)

export const has = (kind, id) => (kind === 'album' ? all().albums : all().people).has(id)
function person(id) {
  const p = all().people.get(id); if (!p) return null
  const own = [], more = [], mates = new Map()
  for (const a of all().albums.values()) {
    if (a.who.some(c => c.id === id || c.char_id === id)) own.push(card(a)); else { const hit = a.tracks.filter(t => p.tracks.has(t)).length; if (hit) more.push({ ...card(a), hit }) }
  }
  for (const t of p.tracks) for (const i of new Set(t.credits.map(c => c.id))) if (i !== id) { const x = all().people.get(i); mates.set(x, (mates.get(x) || new Set()).add(t)) }
  const cast = [...(p.cast || [])]
  return { ...human(p), roles: Object.fromEntries(Object.entries(p.roles).map(([r, l]) => [r, l.size])), characters: most(cast.filter(x => x[0].char)), voices: most(cast.filter(x => !x[0].char)), albums: own.sort(byYear), appears: more.sort(byYear), with: most(mates).slice(0, 24) }
}
function album(id) {
  const a = all().albums.get(id); if (!a) return null
  const by = new Map()
  for (const t of a.tracks) for (const c of t.credits) { const k = c.role + c.id, x = by.get(k) || { id: c.id, name: c.name, role: c.role, on: new Set() }; x.on.add(t); by.set(k, x) }
  return { ...card(a), dur: a.dur, artists: a.who, people: [...by.values()].map(({ on, ...x }) => ({ ...x, n: on.size })).sort((x, y) => y.n - x.n || abc(x.name, y.name)), tracks: a.tracks }
}
const SORT = {
  album: (a, b) => abc(a.album, b.album) || inAlbum(a, b), artist: (a, b) => abc(a.artist || '', b.artist || '') || abc(a.album, b.album) || inAlbum(a, b), title: (a, b) => abc(a.title, b.title), dur: (a, b) => (a.dur || 0) - (b.dur || 0), plays: (a, b) => (a.plays || 0) - (b.plays || 0),
  year: (a, b) => (all().albums.get(a.album_id).year || 0) - (all().albums.get(b.album_id).year || 0), added: (a, b) => all().albums.get(a.album_id).added - all().albums.get(b.album_id).added,
}
/** 要播的內容是哪幾首，參數和電腦的 `/api/ids` 一樣；答不出來時是 null。 */
export function ids(b) {
  const m = all(); let list
  if (b.ids) return b.ids
  if (b.album != null) list = m.albums.get(+b.album)?.tracks
  else if (b.person != null) {
    const p = m.people.get(+b.person), mate = b.with != null && m.people.get(+b.with), on = p && (b.role ? p.roles[b.role] : p.tracks)
    list = on && [...on].filter(t => !mate || mate.tracks.has(t)).sort((x, y) => byYear(m.albums.get(x.album_id), m.albums.get(y.album_id)) || inAlbum(x, y))
  } else if (b.kind === 'all' || b.kind === 'liked') list = m.order.filter(t => b.kind === 'all' || t.liked)
  if (!list) return null
  const words = (b.q || '').split(/\s+/).map(fold).filter(Boolean); if (words.length) list = list.filter(t => { const f = fold([t.title, t.artist, t.album, ...t.credits.flatMap(c => [c.name, c.char || ''])].join(' ')); return words.every(w => f.includes(w)) })
  if (SORT[b.sort]) { list = [...list].sort(SORT[b.sort]); if (b.desc) list.reverse() }
  return list.map(t => t.id)
}
/** 畫面要的網址；這裡沒有的是 undefined。 */
export function get(url) {
  const { pathname, searchParams } = new URL(url, 'http://x'), [, , what, id] = pathname.split('/'), q = Object.fromEntries(searchParams), m = all(), at = +id
  if (what === 'search') { const [p, a, t] = find(q.q || '', [[m.find[0], 24], [m.find[1], 24], [m.find[2], 60]]); return { people: p.map(human), albums: a.map(card), tracks: t, works: [] } }
  if (what === 'albums') return album(at)
  if (what === 'people') return person(at)
  if (what === 'editions') return { list: [] }
  if (what === 'ids') return ids(q)
  if (what === 'rows') return q.ids.split(',').map(i => m.tracks.get(+i)).filter(Boolean)
  if (what === 'tags') return []
  // 作品要電腦才認得出來
  if (what !== 'browse' || !['yomi', 'albums', 'people'].includes(id)) return undefined
  if (id === 'yomi') return { people: {}, albums: {} }
  if (id === 'albums') return [...m.albums.values()].map(card)
  return [...m.people.values()].filter(p => !q.role || (q.role === 'char' ? p.char : p.roles[q.role])).map(p => ({ ...human(p), n: q.role && q.role !== 'char' ? p.roles[q.role].size : p.n })).sort((a, b) => b.n - a.n || abc(a.name, b.name))
}
