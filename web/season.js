// 那一季的歌：選一季，列出那一季開播的動畫與音樂庫裡有的主題歌。手機上沒有這一頁。
import { h, icon, act, get, send, toast, queued, choose } from './ui.js'
import { empty, tabs, trackRow } from './items.js'
import { ask } from './playlist.js'

const NAME = T.words({ 1: '冬|季節', 2: '春|季節', 3: '夏|季節', 4: '秋|季節' }), USE = T.words({ 0: '片頭曲', 1: '片尾曲', 2: '插入歌' })
export async function seasonPage(at) {
  const { ready, list } = await get('/api/seasons'), head = more => h('div', { class: 'head' }, h('h1', {}, T`那一季的歌`), more)
  if (!ready) return [head(), empty(T`要有動畫的開播日期才分得出來。到設定的「離線的角色與主題歌」按「下載」或「更新」，約 500 MB。`, h('a', { href: '#/settings/library' }, T`開啟設定`))]
  if (!list.length) return [head(), empty(T`還沒有認得出是哪一季的歌`)]
  const x = list.find(s => `${s.year}-${s.q}` === at) || list[0], go = s => { location.hash = `#/season/${s.year}-${s.q}` }, same = list.filter(s => s.year === x.year)
  const year = choose(T`年份`, [...new Set(list.map(s => s.year))].map(y => [String(y), T`${y} 年`]), String(x.year), () => go(list.filter(s => s.year === +year.value).at(-1)))
  const ids = [...new Set(x.works.flatMap(w => w.songs.map(s => s[0])))], rows = []
  for (let i = 0; i < ids.length; i += 200) rows.push(...await get('/api/rows?ids=' + ids.slice(i, i + 200).join(',')))
  const known = new Map(rows.map(t => [t.id, t])), src = { ids }, title = T`${x.year} 年${NAME[x.q]}`, btn = (text, onclick, i) => h('button', { class: i === 'play' ? 'btn main' : 'btn', type: 'button', onclick }, i && icon(i), text)
  const save = () => ask(T`存成播放清單`, title, async name => { const r = await send('/api/pl', { name, add: src }); if (!r) return false; toast(T`已新增「${name}」`); return true })
  return [head(h('div', { class: 'tools' }, year)), tabs(same.toReversed().map(s => [s.q, NAME[s.q]]), x.q, q => go(same.find(s => s.q === q))),
    h('p', { class: 'line' }, T`${x.works.length} 部動畫，${ids.length} 首`), h('div', { class: 'acts' }, btn(T`播放`, () => act('play', src), 'play'), btn(T`隨機播放`, () => act('play', { ...src, shuffle: true }), 'shuffle'), btn(T`加到佇列`, () => queued(src)), btn(T`存成播放清單`, save)),
    h('div', { class: 'season' }, x.works.map(w => h('section', {}, h('h2', {}, h('a', { href: '#/work/' + encodeURIComponent(w.key), lang: 'ja', 'data-focus': '' }, w.title)), w.songs.filter(s => known.has(s[0])).map(([id, u]) => trackRow(known.get(id), src, true, { note: USE[u] })))))]
}
