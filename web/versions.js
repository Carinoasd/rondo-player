// 這首歌的其他版本：歌曲選單裡的一項，打開後依種類分組。判斷在 core/src/versions.rs。
import { h, ibtn, act, get, time, dialog } from './ui.js'
import { state } from './player.js'
import { cover } from './items.js'

const IS = T.words({ full: '完整版', plain: '原版', short: '短版', inst: '伴奏', live: '現場', other: '另一版本', remix: '重混', remaster: '重製', cover: '不同演出者' })
let asked = {}
for (const e of ['rondo:changed', 'rondo:library']) addEventListener(e, () => { asked = {} })
/** 有其他版本時才有這一項。同一首半分鐘內只問一次；連不上電腦時沒有。 */
export function others(t) {
  if (asked.id !== t.id || Date.now() - asked.at > 30000) asked = { id: t.id, at: Date.now(), list: get('/api/versions/' + t.id).catch(() => { asked = {}; return [] }) }
  return asked.list.then(list => list.length > 0 && [T`其他版本`, () => show(t, list)])
}
function show(t, list) {
  const ids = list.map(x => x.id), go = f => () => { d.close(); f() }
  const row = x => h('div', { class: 'pick', role: 'listitem' },
    h('button', { type: 'button', 'aria-current': state.track?.id === x.id ? 'true' : null, onclick: go(() => act('play', { ids, start: x.id })) },
      cover(x), h('span', { lang: 'ja' }, x.title), h('small', { lang: 'ja' }, [x.artist, x.album].filter(Boolean).join('　')), h('small', {}, [...x.is.slice(1).map(k => IS[k]), time(x.dur)].join('　'))),
    ibtn('queue', T`下一首播放`, go(() => act('add', { ids: [x.id], next: true }))))
  // 伺服器已經照種類排好
  const kinds = [...new Set(list.map(x => x.is[0]))]
  const d = dialog(t.title, h('div', { class: 'picks others' }, kinds.map(k => h('section', { 'aria-label': IS[k] }, h('h3', {}, IS[k]), h('div', { role: 'list' }, list.filter(x => x.is[0] === k).map(row))))))
  d.querySelector('.pick button').focus()
}
