// 歌曲接龍：從一首走到另一首，相鄰的兩首都有同一個人。走法在 core/src/chain.rs。手機上沒有這一頁。
import { h, icon, act, get, send, toast, queued } from './ui.js'
import { empty, plink, tabs, trackRow } from './items.js'
import { ask } from './playlist.js'
import { pick } from './edit.js'

/** 選要走到哪一首。 */
export const toWhere = t => pick(T`從「${t.title}」走到…`, '', async q => q ? (await get('/api/search?q=' + encodeURIComponent(q))).tracks.filter(x => x.id !== t.id).slice(0, 60).map(x => [x, x.title, [x.artist, x.album].filter(Boolean).join('　')]) : [],
  x => { location.hash = `#/chain/${t.id}/${x.id}`; return true })

export async function chainPage(way) {
  const [from, to] = way.split('/')
  let more = 0, seed = 1, turn = 0
  const box = h('div'), title = h('div', { class: 'head' }, h('h1', {}, T`歌曲接龍`))
  const draw = async () => {
    const me = ++turn, l = await get(`/api/chain?from=${+from}&to=${+to}&more=${more}&seed=${seed}`), ids = l.map(x => x.id), rows = ids.length ? await get('/api/rows?ids=' + ids.join(',')) : []
    if (me !== turn) return
    const at = new Map(rows.map(t => [t.id, t])), src = { ids }, btn = (text, onclick, i) => h('button', { class: i === 'play' ? 'btn main' : 'btn', type: 'button', onclick }, i && icon(i), text)
    if (!l.length) return box.replaceChildren(empty(T`這兩首接不起來：中間找不到共同的演出者或作者。`))
    const save = () => ask(T`存成播放清單`, `${at.get(ids[0])?.title} → ${at.get(ids.at(-1))?.title}`.slice(0, 100), async name => { const r = await send('/api/pl', { name, add: src }); if (!r) return false; toast(T`已新增「${name}」`); return true })
    box.replaceChildren(h('div', { class: 'acts' }, btn(T`播放`, () => act('play', src), 'play'), btn(T`加到佇列`, () => queued(src)), btn(T`存成播放清單`, save), btn(T`換一條`, () => { seed++; draw() })),
      h('div', { class: 'chain' }, l.map(x => [x.by && h('div', { class: 'via' }, plink(x.by.id, x.by.name)), at.has(x.id) && trackRow(at.get(x.id), src, true)])))
  }
  await draw()
  return [title, tabs([[0, T`最短的`], [1, T`多放一點`], [3, T`多放很多`]], 0, v => { more = v; draw() }), box]
}
