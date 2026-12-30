// 指令面板：打幾個字，找到歌、專輯、人物、清單或動作，按 Enter 執行。
import { h, icon, typed, act, queued, get, toast, failure, REMOTE, send } from './ui.js'
import * as player from './player.js'
import { addTo, ask } from './playlist.js'
import { later, queues, queueName } from './playlist-tools.js'
import { deeds, listen, rows } from './say.js'

const go = hash => () => { location.hash = hash }
const PAGES = T.words([['首頁', 'home'], ['專輯', 'albums'], ['作品', 'works'], ['資料夾', 'folders'], ['人物', 'people'], ['曲目', 'tracks'], ['最愛', 'liked'], ['最近播放', 'recent'], ['聽歌統計', 'stats'], ['播放清單', 'lists'], ['整理音樂庫', 'tidy'], ['設定', 'settings'], ['等化器', 'eq']])
const plain = s => s.normalize('NFKC').toLowerCase()

/** 每一項：文字、圖示、做什麼、小字、另外可以打的字、→ 展開的動作。 */
function commands(outs, kept) {
  const s = player.state, t = s.track, c = (text, i, run, small = '', words = '') => ({ text, icon: i, run, small, words })
  return [
    (t || s.count > 0) && c(s.playing ? T`暫停` : T`播放`, s.playing ? 'pause' : 'play', () => act('toggle'), '', 'play pause'),
    s.count > 0 && c(T`下一首`, 'next', () => act('next'), '', 'next'), s.count > 0 && c(T`上一首`, 'prev', () => act('prev'), '', 'previous'),
    t && c(t.liked ? T`從最愛移除這首` : T`把這首加到最愛`, 'heart', player.likeNow, t.title, 'like favorite'),
    t && c(T`把這首加到播放清單`, 'plus', () => addTo({ ids: [t.id] }), t.title, 'playlist add'), t && c(T`這首稍後播放`, 'list', () => later({ ids: [t.id] }), t.title, 'later'),
    t && c(T`用這首開始電台`, 'radio', () => act('radio', { track: t.id }), t.title, 'radio'),
    s.undo && c(T`復原佇列`, 'queue', () => act('undo'), '', 'undo'), s.count > 0 && c(T`打亂接下來的歌`, 'shuffle', () => act('shuffle'), '', 'shuffle'),
    ...[['off', T`不重複`], ['all', T`重複全部`], ['one', T`重複這首`]].filter(r => r[0] !== s.repeat).map(([m, n]) => c(n, 'repeat', () => act('repeat', { mode: m }), '', 'repeat')),
    s.count > 0 && c(T`清空佇列`, 'x', player.clearQueue, '', 'clear queue'), s.count > 0 && c(T`把佇列存成播放清單`, 'plus', () => addTo({ queue: true }), '', 'save queue playlist'), c(T`顯示或隱藏佇列`, 'queue', player.toggleQueue, '', 'queue'),
    c(T`新增播放清單`, 'list', () => ask(T`新增播放清單`, '', async name => { const x = await send('/api/pl', { name }); if (x) location.hash = '#/list/' + x.id; return !!x }, T`新增`), '', 'new playlist'),
    ...kept.map(q => c(T`切換到佇列「${queueName(q)}」`, 'queue', () => act('switch', { id: q.id }), T`${q.n.toLocaleString(T.lang)} 首`, 'switch queue')),
    ...outs.filter(d => d.name !== s.device).map(d => c(T`輸出到 ${d.name === 'auto' ? T`系統預設` : d.description}`, 'out', () => act('output', { device: d.name }), '', 'output device 輸出裝置')),
    ...PAGES.map(([n, p]) => c(T`前往${n}`, 'right', go('#/' + p), '', 'go ' + p)),
  ].filter(Boolean)
}
/** 歌、專輯、人物、作品、清單可以做的事；第一個是按 Enter 的動作。 */
function actions(kind, x, all) {
  const src = kind === 'track' ? { ids: [x.id] } : { [kind]: kind === 'work' ? x.key : x.id }, open = { track: '#/album/' + x.album_id, album: '#/album/' + x.id, person: '#/person/' + x.id, list: '#/list/' + x.id, work: '#/work/' + encodeURIComponent(x.key) }[kind]
  const show = [kind === 'track' ? T`前往專輯` : T`打開`, 'right', go(open)], play = [T`播放`, 'play', () => act('play', kind === 'track' ? { ids: all, start: x.id } : src)]
  return [...(kind === 'track' ? [play] : [show, play]), [T`下一首播放`, 'next', () => act('add', { ...src, next: true })], [T`加到佇列`, 'queue', () => queued(src)], [T`加到播放清單`, 'plus', () => addTo(src)], [T`稍後播放`, 'list', () => later(src)],
    [T`開始電台`, 'radio', () => act('radio', kind === 'track' ? { track: x.id } : src)], kind === 'track' && show].filter(Boolean).map(([text, i, run]) => ({ text, icon: i, run, small: '', words: '' }))
}

let open = null
export async function palette() {
  if (REMOTE || open) return open?.close()
  let items = [], at = 0, asked = 0, timer, base = null, outs = [], kept = [], lists = [], dirty = false
  const list = h('div', { class: 'found', role: 'listbox', id: 'found', 'aria-label': T`結果|清單` })
  const input = h('input', { type: 'text', role: 'combobox', 'aria-label': T`搜尋或執行`, 'aria-expanded': 'true', 'aria-controls': 'found', 'aria-autocomplete': 'list', autocomplete: 'off', spellcheck: 'false', maxlength: '200' })
  const d = open = h('dialog', { class: 'cmd', 'aria-label': T`指令`, onclose: () => { d.remove(); open = null; asked++ }, onclick: e => { if (e.target === d) d.close() } }, h('div', { class: 'say' }, icon('find'), input), list)
  const mark = n => {
    at = Math.max(0, Math.min(items.length - 1, n))
    ;[...list.children].forEach((e, i) => e.setAttribute('aria-selected', String(i === at)))
    const e = list.children[at]; e?.scrollIntoView({ block: 'nearest' }); e ? input.setAttribute('aria-activedescendant', e.id) : input.removeAttribute('aria-activedescendant')
  }
  const run = i => { const x = items[i]; if (!x?.run) return; d.close(); x.run() }
  const deeper = i => { const x = items[i]; if (!x?.more || base) return; base = { items, at: i, text: input.value }; input.value = ''; draw(x.more()) }
  const back = () => { const b = base; base = null; input.value = b.text; draw(b.items); mark(b.at) }
  const draw = l => {
    items = l; dirty = false
    list.replaceChildren(...l.map((x, i) => h('div', { role: 'option', id: 'found' + i, onclick: e => e.target.closest('button') ? deeper(i) : run(i), oncontextmenu: e => { e.preventDefault(); deeper(i) } }, icon(x.icon), h('span', { lang: x.more ? 'ja' : null }, x.text, x.small && h('small', {}, x.small)),
      x.more && h('button', { type: 'button', tabindex: '-1', 'aria-label': T`更多` }, icon('more')))))
    mark(0)
  }
  const find = async () => {
    const q = plain(input.value.trim()), words = q.split(/\s+/).filter(Boolean), n = ++asked, hit = x => { const t = plain(`${x.text} ${x.words}`); return words.every(w => t.includes(w)) }
    if (base) return draw(base.items[base.at].more().filter(hit))
    const cmds = commands(outs, kept).filter(hit)
    if (!q) return draw(cmds)
    const mine = lists.filter(l => plain(l.name).includes(q)).slice(0, 6).map(l => ({ text: l.name, icon: l.smart ? 'smart' : 'list', small: T`播放清單|一份`, words: '', more: () => actions('list', l) }))
    const text = input.value.trim(), [r, heard] = await Promise.all([get('/api/search?q=' + encodeURIComponent(text)).catch(e => { toast(failure(e)); return null }), listen(text)])
    if (n !== asked || !d.isConnected) return
    const ids = r?.tracks.map(t => t.id) || []
    const got = r ? [...r.people.slice(0, 4).map(p => ({ text: p.name, icon: 'who', small: T`人物|一位`, more: () => actions('person', p) })), ...r.works.slice(0, 3).map(w => ({ text: w.title, icon: 'disc', small: T`作品|一部`, more: () => actions('work', w) })), ...r.albums.slice(0, 5).map(a => ({ text: a.title, icon: 'disc', small: a.artist || T`專輯|一張`, more: () => actions('album', a) })),
      ...r.tracks.slice(0, 12).map(t => ({ text: t.title, icon: 'play', small: t.artist, more: () => actions('track', t, ids) }))] : []
    // 名字完全一樣的排最前面，同名時歌優先：打完歌名按 Enter 就播
    const same = x => plain(x.text) === q ? (x.icon === 'play' ? 2 : 1) : 0, hits = [...mine, ...got].sort((a, b) => same(b) - same(a)), first = hits.filter(same).length
    // 打的是一句話時多出來的；只有一個詞的排在原本的結果後面
    const said = rows(heard).map(({ x, ...o }) => ({ ...o, words: '', more: x && (() => deeds(x).map(([text, i, run]) => ({ text, icon: i, run, small: '', words: '' }))) })), top = heard?.first !== false
    draw([...(top ? said : []), ...hits.slice(0, first), ...cmds.slice(0, 5), ...hits.slice(first), ...(top ? [] : said)].map(x => x.more ? { ...x, words: '', run: () => x.more()[0].run() } : x))
  }
  typed(input, () => { dirty = true; clearTimeout(timer); timer = setTimeout(find, base || !input.value ? 0 : 100) })
  d.addEventListener('keydown', e => {
    // 舊的 WebKit 確認選字的 Return 不算在選字裡，只有 229 看得出來
    if (e.isComposing || e.keyCode === 229) return
    const end = input.selectionStart === input.value.length, step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[e.key]
    if (step) mark(Math.abs(step) === 1 ? (at + step + items.length) % (items.length || 1) : at + step)
    // 還在等搜尋結果時，先等到再執行，不會按到上一次的項目
    else if (e.key === 'Enter') { clearTimeout(timer); dirty ? find().then(() => { if (!dirty) run(at) }) : run(at) }
    else if (e.key === 'ArrowRight' && end && items[at]?.more) deeper(at)
    else if (base && (e.key === 'Escape' || (e.key === 'ArrowLeft' && !input.selectionStart) || (e.key === 'Backspace' && !input.value))) back()
    else return
    e.preventDefault(); e.stopPropagation()
  })
  document.body.append(d); d.showModal(); input.focus(); draw(commands([], []))
  const [o, k, l] = await Promise.all([get('/api/outputs').catch(() => null), queues(), get('/api/pl').catch(() => null)])
  if (!d.isConnected) return
  outs = o?.devices || []; kept = k; lists = l?.lists || []
  if (!base) { const was = at; await find(); mark(was) }
}
