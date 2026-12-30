// 整理音樂庫、依資料夾瀏覽、電台不播的。手機上沒有這些，用到才載入。
import { h, icon, ibtn, act, get, send, virtual, toast, failure, discName } from './ui.js'
import { cover, where, empty, tabs, trackList, mute } from './items.js'
import { edit, fixMany, offer, quality, KIND } from './edit.js'
import { match } from './match.js'

const KINDS = T.words([['split', '分開的專輯'], ['double', '重複的專輯'], ['twice', '重複的歌曲'], ['cover', '缺封面'], ['names', '缺人名、曲名'], ['gaps', '曲號不連續']])
let kind = null, skipped = false
const reload = () => dispatchEvent(new Event('rondo:changed'))
const put = async body => { const r = await send('/api/tidy', body); if (r) { reload(); offer(r, T`已更正`) } }
const small = (text, onclick) => h('button', { class: 'btn small', type: 'button', onclick }, text)
const show = id => small(T`檔案位置`, () => where({ track: id })?.[1]())
const last = p => (p || '').split(/[\\/]/).pop()
const songs = n => T`${n.toLocaleString(T.lang)} 首`

/** 為什麼沒有封面：檔案裡有沒有內嵌圖，停在哪一步。 */
function coverless(why) {
  const [at, kind] = (why || '').split(':')
  if (!kind) return { none: T`沒有圖`, tag: T`標籤壞了`, lost: T`檔案讀不到` }[at]
  const type = kind.toUpperCase()
  return (at === 'in' ? { bad: T`內嵌圖壞了`, big: T`內嵌圖太大`, link: T`內嵌圖只有網址` }[kind] || T`內嵌圖讀不懂 ${type}` : { bad: T`資料夾的圖壞了`, big: T`資料夾的圖太大`, link: T`資料夾的圖只有網址` }[kind] || T`資料夾的圖讀不懂 ${type}`)
}

/** 一組拆成好幾列：[封面, 名稱, 第二行, 說明, 按鈕]；按鈕只放在第一列。 */
const ROWS = {
  split: g => g.albums.map((a, i) => [a, a.title, last(a.folder), songs(a.n), i ? [] : [small(T`合成一張`, () => put({ do: 'join', ids: g.albums.map(x => x.id) }))]]),
  double: (g, r) => g.albums.map(a => [a, a.title, a.folder || a.artist, quality(a), r.reveal ? [show(a.first)] : []]),
  twice: (g, r) => g.songs.flatMap(s => s.map(t => [g.album, t.title, t.file, g.album.title, r.reveal ? [show(t.id)] : []])),
  cover: g => [[g.album, g.album.title, g.album.artist, [songs(g.album.n), coverless(g.why)].filter(Boolean).join('　'), [small(T`換封面`, () => edit('album', g.album.id, g.album.title)), small(T`線上資料`, () => match('album', g.album.id, g.album.title, `${g.album.title} ${g.album.artist}`))]]],
  names: g => [[g.album, g.album.title, g.album.artist, [g.artist.length && T`演出 ${songs(g.artist.length)}`, g.title.length && T`曲名 ${songs(g.title.length)}`].filter(Boolean).join('　'),
    [g.artist.length > 0 && small(T`補演出`, () => fixMany('track', g.artist, reload)), g.title.length > 0 && small(T`補曲名`, () => g.title.length === 1 ? edit('track', g.title[0], g.album.title) : location.hash = '#/album/' + g.album.id)]]],
  gaps: g => [[g.album, g.album.title, g.album.artist, g.discs.map(d => [(g.set || g.discs.length > 1) && discName(d.disc), d.missing.length > 0 && T`缺 ${d.missing.join(T`、`) + (d.more ? '…' : '')}`, d.twice.length > 0 && T`重複 ${d.twice.join(T`、`)}`, d.none > 0 && T`${songs(d.none)}沒有曲號`].filter(Boolean).join(' ')).join('　'),
    [g.fix > 0 && small(T`依檔名編號`, () => put({ do: 'number', ids: [g.album.id] }))]]],
}

function table(r, k) {
  const list = r[k].flatMap(g => ROWS[k](g, r).map((x, i, all) => ({ x, g, first: !i, end: i === all.length - 1 })))
  if (!list.length) return empty(T`沒有要整理的`)
  return virtual(list.length, () => ({ cols: 1, height: innerWidth <= 700 ? 134 : 64 }), i => {
    const { x: [a, title, sub, note, btns], g, first, end } = list[i]
    return h('div', { class: 'todo' + (end ? ' end' : '') }, h('a', { href: '#/album/' + a.id, tabindex: '-1', 'aria-hidden': 'true' }, cover(a)),
      h('div', { class: 'what' }, h('a', { class: 't', href: '#/album/' + a.id, lang: 'ja', title, 'data-focus': '' }, title), h('div', { class: 'who', lang: 'ja', title: sub }, sub)), h('div', { class: 'note who', lang: 'ja', title: note }, note),
      h('div', { class: 'do' }, btns, first && small(skipped ? T`放回` : T`忽略`, () => put({ do: 'skip', kind: k, key: g.key, on: !skipped }))))
  }, 'rows').box
}

export async function tidyPage() {
  const r = await get('/api/tidy' + (skipped ? '?skipped=1' : ''))
  r.split = r.split.filter(g => !g.one) // 已經排成一張的
  if (!kind || !skipped && !r[kind].length) kind = KINDS.find(([k]) => r[k].length)?.[0] || 'split'
  const box = h('div'), draw = () => box.replaceChildren(table(r, kind))
  draw()
  const old = (skipped || r.skipped > 0) && h('button', { class: 'btn small', type: 'button', 'aria-pressed': String(skipped), onclick: () => { skipped = !skipped; dispatchEvent(new Event('rondo:reload')) } }, skipped ? T`回到整理` : T`忽略的 ${r.skipped.toLocaleString(T.lang)}`)
  return [h('div', { class: 'head' }, h('h1', {}, T`整理`), h('div', { class: 'tools' }, old)), tabs(KINDS.map(([k, t]) => [k, t, r[k].length.toLocaleString(T.lang)]), kind, k => { kind = k; draw() }), box]
}

// ---------- 電台不播的 ----------
export async function mutedPage() {
  const list = h('div', { class: 'edits' })
  const draw = async () => {
    const r = await get('/api/mute'), rows = [...r.albums.map(x => ['album', x, '#/album/' + x.id]), ...r.people.map(x => ['person', x, '#/person/' + x.id]), ...r.songs.map(x => ['track', x, '#/album/' + x.album])]
    list.replaceChildren(...rows.length ? rows.map(([kind, x, href]) => h('div', {}, h('small', {}, KIND[kind]), h('a', { href, lang: 'ja', 'data-focus': '' }, x.name), h('span'), h('span', { lang: 'ja' }, x.by), ibtn('x', T`讓電台播 ${x.name}`, () => mute(kind, x.id, x.name, false)))) : [empty(T`沒有電台不播的`)])
  }
  // 在這一頁取消或復原，焦點留在同一個位置
  const again = () => { if (!list.isConnected) return removeEventListener('rondo:muted', again); const i = [...list.children].findIndex(e => e.contains(document.activeElement)); draw().then(() => i >= 0 && list.children[Math.min(i, list.children.length - 1)].querySelector('button')?.focus()).catch(e => toast(failure(e))) }
  await draw(); addEventListener('rondo:muted', again)
  return [h('div', { class: 'head' }, h('h1', {}, T`電台不播的`)), list]
}

// ---------- 資料夾 ----------
const link = p => '#/folders/' + encodeURIComponent(p)
/** 整個資料夾，包含裡面的；要播的時候才讀編號。 */
const run = (path, name, more) => get('/api/folder/ids?path=' + encodeURIComponent(path)).then(ids => ids.length && act(name, { ids, ...more })).catch(e => toast(failure(e)))

export async function folderPage(arg) {
  let path = null
  try { path = decodeURIComponent(arg || '') || null } catch { /* 網址被改壞時從最上層開始 */ }
  let v = await get('/api/folder' + (path ? '?path=' + encodeURIComponent(path) : ''))
  // 只有一個音樂資料夾時，直接看裡面
  const only = !path && v.folders.length === 1
  if (only) v = await get('/api/folder?path=' + encodeURIComponent(v.folders[0].path))
  const up = path && v.up != null && link(v.up), dirs = v.folders, btn = (n, t, f, main) => h('button', { class: 'btn' + (main ? ' main' : ''), type: 'button', onclick: f }, n && icon(n), t)
  const list = dirs.length > 0 && virtual(dirs.length, () => ({ cols: 1, height: 60 }), i => {
    const d = dirs[i]
    return h('div', { class: 'row fold' }, h('a', { href: link(d.path), tabindex: '-1', 'aria-hidden': 'true' }, cover({ cover: d.cover, title: d.name })), h('a', { class: 't', href: link(d.path), lang: 'ja', title: d.name, 'data-focus': '' }, d.name),
      h('span', { class: 'time' }, d.n.toLocaleString(T.lang)), ibtn('play', T`播放 ${d.name}`, () => run(d.path, 'play'), { class: 'more' }))
  }, 'rows').box
  return [h('div', { class: 'head' }, up && h('a', { class: 'btn small', href: up, 'data-focus': '' }, T`上一層`), h('h1', { lang: 'ja' }, only || !v.path ? T`資料夾` : last(v.name) || v.name)),
    v.path && dirs.length + v.tracks.length > 0 && h('div', { class: 'acts' }, btn('play', T`播放`, () => run(v.path, 'play'), true), btn('shuffle', T`隨機播放`, () => run(v.path, 'play', { shuffle: true })), btn(null, T`加到佇列`, () => run(v.path, 'add')), v.reveal && v.tracks.length > 0 && btn(null, T`檔案位置`, () => where({ track: v.tracks[0] })?.[1]())),
    list, v.tracks.length > 0 && trackList(v.tracks, { ids: v.tracks }), !dirs.length && !v.tracks.length && empty(T`這裡沒有音樂`)]
}
