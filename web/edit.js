// 更正資料、合併人物、專輯版本、一次改很多、備份與還原。手機上沒有這些。
import { h, ibtn, main, dialog, get, post, send, toast, failure, once, act, queued, memo, DISC, discName, codes } from './ui.js'
import { clearPicks } from './playlist-pick.js'
import { addTo } from './playlist.js'
import { pick as system, clean, restoreBtn } from './welcome.js'

const NAME = T.words({ title: '名稱|標題', name: '名稱', artist: '演出', composer: '作曲', lyricist: '作詞', arranger: '編曲', album: '專輯|一張', year: '年份', genre: '類型|曲風', disc: DISC, track: '曲序', label: '廠牌', catalog: '品番', cover: '封面', note: '筆記', part: '片名', split: '拆成', merge: '合併到' })
const CAST = new Set(['artist', 'composer', 'lyricist', 'arranger']), NUM = new Set(['year', 'disc', 'track'])
const FIELDS = { track: ['title', 'artist', 'composer', 'lyricist', 'arranger', 'album', 'year', 'genre', 'disc', 'track'], album: ['title', 'artist', 'year', 'genre', 'label', 'catalog', 'cover'] }
/** 片名的欄位是 `part:` 加上第幾片。 */
const isPart = f => f.startsWith('part:'), nameOf = f => NAME[isPart(f) ? 'part' : f] || f
/** 改完之後重讀這一頁。 */
const reload = () => dispatchEvent(new Event('rondo:changed'))
/** 可以整批復原的，提示上就有「復原」。 */
const save = async (kind, ids, set, said = ids.length > 1 ? T`已更正 ${count(kind, ids.length)}` : T`已更正`) => { const r = await send('/api/edit', { kind, ids, set }); if (r) { reload(); offer(r, said) } return r }
const count = (kind, n) => { n = n.toLocaleString(T.lang); return { track: T`${n} 首`, album: T`${n} 張`, person: T`${n} 位` }[kind] }
export const offer = (r, said) => r.batch && toast(said, [T`復原`, () => takeBack(r.batch)])
async function takeBack(batch) {
  const r = await send('/api/edit/undo', { batch }); if (!r) return
  reload(); const [done, skipped] = [r.done, r.skipped].map(n => (n || 0).toLocaleString(T.lang))
  toast(!r.done ? T`之後又改過，沒有復原` : r.skipped ? T`已復原 ${done} 項，${skipped} 項之後又改過，沒有動` : T`已復原 ${done} 項`)
}

// ---------- 一欄的內容和文字互換：人名一行一個，角色寫成「角色 (CV. 聲優)」 ----------
// 年份 0 是沒有年份：清空再存就是這樣
const show = (f, v) => v == null || f === 'year' && !v ? '' : CAST.has(f) ? v.map(p => p.char ? `${p.char} (CV. ${p.name})` : p.name).join('\n') : f === 'split' ? v.join('\n') : f === 'merge' ? v.name : String(v)
const lines = s => s.split('\n').map(x => x.trim()).filter(Boolean)
const read = (f, s) => CAST.has(f) ? lines(s).map(x => { const m = /^(.+?)\s*[(（]\s*cv[.．:：]?\s*(.+?)\s*[)）]$/i.exec(x); return m ? { name: m[2], char: m[1] } : { name: x } }) : f === 'split' ? lines(s) : NUM.has(f) ? +s : s.trim()

function control(f, text) {
  if (f === 'cover') return h('input', { type: 'file', accept: 'image/*', 'aria-label': NAME[f] })
  if (NUM.has(f)) return h('input', { type: 'number', min: '0', max: '9999', 'aria-label': NAME[f], value: text })
  if (f === 'note') return h('textarea', { rows: '4', 'aria-label': NAME[f], maxlength: '2000', spellcheck: 'false' }, text)
  if (CAST.has(f) || f === 'split') return h('textarea', { rows: String(Math.min(6, Math.max(1, text.split('\n').length))), 'aria-label': NAME[f], lang: 'ja', spellcheck: 'false' }, text)
  return h('input', { type: 'text', 'aria-label': nameOf(f), lang: 'ja', spellcheck: 'false', value: text })
}
const base64 = file => new Promise((ok, no) => { const r = new FileReader(); r.onload = () => ok(r.result.split(',')[1] || ''); r.onerror = () => no(Error(T`讀不到這張圖`)); r.readAsDataURL(file) })

/** 每一欄一列；只送出有改的。`one` 是單獨一項目前的內容，一次改很多時沒有，空白的就不動。 */
function form(kind, ids, fields, one, done) {
  const had = new Map(), inputs = fields.map(x => { const t = show(x.field, x.value), e = control(x.field, t); had.set(e, t); return [x, e] })
  const go = h('button', { class: 'btn main' }, T`儲存`)
  return h('form', { class: 'fix', onsubmit: async e => {
    e.preventDefault(); go.disabled = true
    try {
      const set = {}
      for (const [x, i] of inputs) {
        if (x.field === 'cover') { if (i.files[0]) { const r = await send('/api/edit/cover', { data: await base64(i.files[0]) }); if (!r) return; set.cover = r.cover } }
        else if (i.value !== had.get(i) && (one || i.value.trim())) set[x.field] = (x.field === 'split' || x.field === 'note' || isPart(x.field)) && !i.value.trim() ? null : read(x.field, i.value)
      }
      if (!Object.keys(set).length || await save(kind, ids, set)) done()
    } catch (x) { toast(failure(x)) } finally { go.disabled = false }
  } }, inputs.map(([x, i]) => [h('b', { 'data-field': x.field }, nameOf(x.field)), i, x.edited ? ibtn('undo', x.original == null ? T`還原|更正` : T`還原成 ${show(x.field, x.original).replaceAll('\n', T`、`)}`, async () => { if (await save(kind, ids, { [x.field]: null }, T`已還原`)) done(true) }) : h('span')]), h('footer', {}, go))
}

// ---------- 線上寫的作詞、作曲、編曲 ----------
const adopt = (id, role, list) => save('track', [id], { [role]: list.map(p => ({ name: p.name })) })
const called = list => list.map(p => p.name).join(T`、`)
/** 標籤和網路寫的不同，或標籤沒有寫：放在那一欄下面，按一下就採用。 */
async function online(id, box, draw) {
  const v = await get('/api/ext/song/' + id).catch(() => null); if (!v || !box.isConnected) return
  for (const x of [...v.differ, ...v.fill]) {
    const list = x.theirs || x.people
    box.querySelector(`[data-field="${x.role}"] + * + *`)?.after(h('b'), h('button', { class: 'btn small web', type: 'button', lang: 'ja', 'aria-label': T`採用 ${called(list)}`, onclick: once(async () => { if (await adopt(id, x.role, list)) await draw() }) }, h('small', {}, 'MusicBrainz'), called(list)), h('span'))
  }
}
/** 一張專輯裡標籤和網路寫的不同的歌。 */
export function differs(title, list) {
  const box = h('div', { class: 'differ' }), d = dialog(title, box)
  let last
  box.append(...list.flatMap(x => {
    const go = h('button', { class: 'btn small', type: 'button', 'aria-label': T`採用 ${called(x.theirs)}`, onclick: async () => { go.disabled = true; if (await adopt(x.id, x.role, x.theirs)) go.textContent = '✓'; else go.disabled = false } }, T`採用`)
    const head = x.id !== last && h('h3', { lang: 'ja' }, x.title); last = x.id
    return [head, h('dl', {}, h('dt', {}, NAME[x.role]), h('dd', { lang: 'ja' }, called(x.mine)), h('dt', {}, 'MusicBrainz'), h('dd', { lang: 'ja' }, called(x.theirs))), go].filter(Boolean)
  }))
  return d
}

/** 更正一首歌、一張專輯或一個人。 */
export async function edit(kind, id, title) {
  const box = h('div'), d = dialog(title, box)
  const draw = async () => {
    const v = await get(`/api/edit/${kind}/${id}`)
    box.replaceChildren(form(kind, [id], v.fields, true, again => again ? draw().catch(e => toast(failure(e))) : d.close()), ...kind === 'person' ? ties(id, title, v, draw, d) : [])
    if (kind === 'track') online(id, box, draw)
  }
  await draw().catch(e => { d.close(); toast(failure(e)) })
}

/** 更正一片的名字，只存在 Rondo；清空就回到檔案寫的。 */
export function editPart(p) {
  const d = dialog(`${DISC} ${p.no}`, form('album', [p.id], [p], true, () => d.close()))
  d.querySelector('input').focus()
}

/** 專輯的筆記，只存在 Rondo；清空就拿掉。 */
export function jot(a) {
  const d = dialog(a.title, form('album', [a.id], [{ field: 'note', value: a.jot ?? null }], true, () => d.close()))
  d.querySelector('textarea').focus()
}

// ---------- 人物 ----------
function ties(id, title, v, draw, d) {
  const undo = (name, note, ids, set) => h('li', {}, h('span', { lang: 'ja' }, name), note && h('small', {}, note), ibtn('undo', T`還原 ${name}|更正`, async () => { if (await save('person', ids, set)) draw() }))
  return [
    v.merged.length + v.apart.length + (v.into ? 1 : 0) > 0 && h('ul', { class: 'undo' }, v.into && undo(v.into, T`合併到`, [id], { merge: null }), v.merged.map(p => undo(p.name, T`已合併`, [p.id], { merge: null })),
      v.apart.map(p => undo(p.name, T`已分開`, [id], { apart: { name: null, albums: p.albums } }))),
    h('footer', {}, h('button', { class: 'btn small', type: 'button', onclick: () => { d.close(); mergeInto(id, title) } }, T`合併到別人`), h('button', { class: 'btn small', type: 'button', onclick: () => { d.close(); apart(id, title) } }, T`分開同名的人`)),
  ].filter(Boolean)
}

/** 搜尋後選一個。 */
export function pick(title, words, find, choose) {
  const box = h('div', { class: 'picks', role: 'list' }), input = h('input', { type: 'search', 'aria-label': T`搜尋`, value: words, spellcheck: 'false' })
  let last = 0
  const run = async () => {
    const now = ++last
    try {
      const list = await find(input.value.trim())
      if (now !== last) return // 先找的晚回來，不蓋掉後找的
      box.replaceChildren(...list.length ? list.map(([o, name, note]) => h('div', { role: 'listitem', class: 'pick' }, h('button', { type: 'button', onclick: async () => { if (await choose(o)) d.close() } }, h('span', { lang: 'ja' }, name), h('small', { lang: 'ja' }, note)))) : [h('p', { class: 'empty' }, T`沒有結果`)])
    } catch (e) { if (now === last) toast(failure(e)) }
  }
  const d = dialog(title, h('form', { onsubmit: e => { e.preventDefault(); run() } }, input, h('button', { class: 'btn main' }, T`搜尋`)), box)
  d.classList.add('match'); input.select(); run()
}
const search = q => q ? get('/api/search?q=' + encodeURIComponent(q)) : { people: [], albums: [] }
const mergeInto = (id, name) => pick(T`${name}　合併到`, name, async q => (await search(q)).people.filter(p => p.id !== id).map(p => [p, p.name, `${p.n ?? ''}`]),
  async p => { if (!await post('/api/edit', { kind: 'person', ids: [id], set: { merge: p.id } })) return false; location.hash = '#/person/' + p.id; reload(); return true })

/** 同一個名字其實是兩個人：選出屬於另一個人的專輯，取新的名字。 */
async function apart(id, name) {
  const p = await get('/api/people/' + id).catch(e => toast(failure(e))); if (!p) return
  const on = new Set(), input = h('input', { type: 'text', 'aria-label': T`另一個人的名稱`, lang: 'ja', value: name + ' (2)', spellcheck: 'false' })
  const d = dialog(name, h('form', { onsubmit: once(async () => { if (await save('person', [id], { apart: { name: input.value, albums: [...on] } })) d.close() }) }, input, h('button', { class: 'btn main' }, T`分開`)),
    h('div', { class: 'picks' }, [...p.albums, ...p.appears].map(a => h('label', { class: 'tick' }, h('input', { type: 'checkbox', onchange: e => e.target.checked ? on.add(a.id) : on.delete(a.id) }), h('span', { lang: 'ja' }, a.title), h('small', { lang: 'ja' }, [a.artist, a.year].filter(Boolean).join('　'))))))
  d.classList.add('match')
}

// ---------- 專輯版本 ----------
/** `said` 是做好之後的提示，上面可以復原。 */
const regroup = async (what, ids, said) => { const r = await send('/api/editions', { do: what, ids }); if (r) { reload(); if (said) toast(said, [T`復原`, () => regroup('back', [r.back])]) } return r }
const khz = r => (r / 1000).toFixed(1).replace(/\.0$/, '')
export const quality = x => /^(ds[fd]|iso)/.test(x.ext || '') ? 'DSD' : [x.ext?.toUpperCase(), x.bits ? `${x.bits}/${khz(x.rate)}` : ''].filter(Boolean).join(' ')
/** 版本的名稱。名稱和主要版本一樣的分不出來，依序用特典、第幾片、品番、年份、音質來分，都沒有就編號。 */
function telling(list, by) {
  const same = list.filter(x => !x.label && x.same), bonus = same.filter(x => x.extra && !x.main), rest = same.filter(x => !bonus.includes(x))
  // 自動歸在一起的內容相同，不會是不同片
  const discs = by === 'user' && rest.length > 1 && rest.every(x => x.no) && new Set(rest.map(x => x.no)).size === rest.length
  const own = (x, f) => list.every(y => y === x || f(y) !== f(x)) && f(x)
  const name = x => x.label || (discs && rest.includes(x) ? discName(x.no) : x.main ? T`主要版本` : !x.same ? x.title : bonus.length === 1 && bonus[0] === x ? T`特典` : x.extra ? own(x, y => y.extra) || T`特典 ${bonus.indexOf(x) + 1}`
    : own(x, y => codes(y.catalog)) || own(x, y => y.code) || own(x, y => y.year) || own(x, quality) || T`版本 ${list.indexOf(x) + 1}`)
  const at = x => discs && rest.includes(x) ? x.no : Infinity
  // 每一片的音質都一樣時不用重複寫
  const plain = discs && new Set(list.map(quality)).size === 1
  return [...list].sort((a, b) => at(a) - at(b) || 0).map(x => { const n = String(name(x)), q = quality(x); return [x, n, !plain && q !== n && q] })
}
/** 專輯頁上的版本；只有一個版本時不顯示。 */
export const versions = (v, id) => v.list.length > 1 && telling(v.list, v.by).map(([x, name, q]) => h('a', { href: '#/album/' + x.id, title: x.title, 'aria-current': x.id === id ? 'true' : null, 'data-focus': '' }, name, q && h('small', {}, q)))
/** 專輯頁選單裡和版本有關的幾項。 */
export const versionMenu = (v, a) => {
  const many = v.list.length > 1, me = v.list.find(x => x.id === a.id)
  return [
    [T`合併版本`, () => pick(T`合併版本`, a.title, async q => (await search(q)).albums.filter(x => !v.list.some(y => y.id === x.id)).map(x => [x, x.title, [x.artist, x.year].filter(Boolean).join('　')]), x => regroup('merge', [a.id, x.id], T`已把「${x.title}」併入「${a.title}」`))],
    many && !me?.main && [T`設為主要版本`, () => regroup('main', [a.id], T`已設為主要版本`)],
    many && [T`拆開這個版本`, () => regroup('split', [a.id], T`已拆開`)],
    v.box ? [T`改成版本`, () => regroup('tabs', [a.id], T`已改成版本`)] : many && [T`改成多片`, () => regroup('box', [a.id], T`已改成多片`)],
    v.box ? [T`拆回各片`, () => regroup('apart', [a.id], T`已拆開`)] : v.joined && [T`拆回各片`, async () => { if (await post('/api/tidy', { do: 'part', ids: [a.id] })) reload() }],
    v.by === 'user' && [T`版本自動歸類`, () => regroup('auto', [a.id], T`已自動歸類`)],
  ]
}
/** 清單裡不列次要版本；主要版本不在同一份清單時還是要列。 */
export const mains = list => { const ids = new Set(list.map(a => a.id)); return list.filter(a => !a.main || !ids.has(a.main)) }

// ---------- 一次改很多 ----------
export function fixMany(kind, ids, done) {
  const d = dialog(count(kind, ids.length), form(kind, ids, FIELDS[kind].filter(f => f !== 'title' && f !== 'track').map(field => ({ field, value: null })), false, () => { d.close(); done() }))
}

// ---------- 選很多張專輯；曲目的在 playlist-pick.js ----------
let on = false, chosen = new Set(), last = null, bar = null
const idOf = e => +e.dataset.album
const items = () => [...main.querySelectorAll('[data-album]')]
export const isChosen = id => chosen.has(id)
export const isPicking = () => on
function paint() {
  document.body.classList.toggle('picking-albums', on)
  if (!on) { bar?.remove(); bar = null; return }
  items().forEach(e => e.classList.toggle('chosen', chosen.has(idOf(e))))
  const none = !chosen.size, b = (t, f, off) => h('button', { type: 'button', disabled: off, onclick: f }, t), list = [...chosen]
  const next = h('div', { id: 'picked', role: 'toolbar', 'aria-label': T`選取的專輯` }, h('b', { role: 'status' }, T`${chosen.size.toLocaleString(T.lang)} 張`),
    b(T`全選`, () => { [...items().map(idOf), ...[...main.querySelectorAll('[data-albums]')].flatMap(v => v.ids)].forEach(i => chosen.add(i)); paint() }),
    b(T`播放`, () => sure(T`播放`, async () => { if (await act('play', { albums: list })) stopPicking() }), none), b(T`加到佇列`, () => sure(T`加到佇列`, async () => { if (await queued({ albums: list })) stopPicking() }), none), b(T`加到清單`, () => sure(T`加到清單`, () => addTo({ albums: list }, stopPicking)), none),
    b(T`更正`, () => fixMany('album', list, stopPicking), none), b(T`合併版本`, async () => { if (await regroup('merge', list, T`已合併版本`)) stopPicking() }, chosen.size < 2), b(T`合成一張`, async () => { if (await post('/api/tidy', { do: 'join', ids: list })) { stopPicking(); reload() } }, chosen.size < 2), b(T`取消`, stopPicking))
  bar?.replaceWith(next); if (!bar) document.body.append(next)
  bar = next
}
/** 全選之後可能是幾千張：先問。 */
function sure(what, f) {
  const n = chosen.size; if (n <= 100) return f()
  const d = dialog(T`${what} ${n.toLocaleString(T.lang)} 張專輯`, h('footer', {}, h('button', { class: 'btn', type: 'button', onclick: () => d.close() }, T`取消`), h('button', { class: 'btn main', type: 'button', onclick: () => { d.close(); f() } }, what)))
}
export function pickAlbums(id) { clearPicks(); on = true; chosen = new Set([id]); last = null; paint(); bar.querySelector('button').focus() }
export function stopPicking() { on = false; chosen.clear(); document.querySelectorAll('.chosen').forEach(e => e.classList.remove('chosen')); paint() }
main.addEventListener('click', e => {
  if (!on) return
  const it = e.target.closest('[data-album]'); if (!it) return
  e.preventDefault(); e.stopPropagation()
  const all = items(), id = idOf(it), i = all.indexOf(it), j = all.findIndex(x => idOf(x) === last)
  // Shift 選一段
  if (e.shiftKey && j >= 0) all.slice(Math.min(i, j), Math.max(i, j) + 1).forEach(x => chosen.add(idOf(x)))
  else if (!chosen.delete(id)) chosen.add(id)
  last = id; paint()
}, true)

// ---------- 改過的資料 ----------
export const KIND = T.words({ track: '曲目|一首', album: '專輯|一張', person: '人物|一位' })
export async function editsPage() {
  const list = h('div', { class: 'edits' }), more = h('button', { class: 'btn', type: 'button', onclick: () => load().catch(e => toast(failure(e))) }, T`更多|再列一些`)
  let at = 0
  /** 合併與分開沒有「復原」，要用別的方式再做一次。 */
  const back = async x => { const said = T`已還原「${x.name}」`, r = await save(x.kind, [x.id], { [x.field]: null }, said); if (r && !r.batch) toast(said) }
  const load = async () => {
    const r = await get('/api/edit?limit=100&offset=' + at); at += r.length; more.hidden = r.length < 100
    list.append(...r.map(x => {
      const who = x.field.startsWith('who:'), href = x.kind === 'track' ? null : `#/${x.kind}/${x.id}`
      return h('div', {}, h('small', {}, KIND[x.kind]), href ? h('a', { href, lang: 'ja', 'data-focus': '' }, x.name) : h('span', { lang: 'ja' }, x.name), h('small', {}, who ? T`分開` : nameOf(x.field)),
        h('span', { lang: 'ja' }, who ? x.value : x.field === 'cover' ? h('img', { src: `/cover/${x.value}_s.jpg`, alt: '' }) : show(x.field, x.value).replaceAll('\n', T`、`) || '—'), ibtn('undo', T`還原 ${x.name}|更正`, () => back(x)))
    }))
  }
  const kept = memo.now, lately = h('div', { class: 'edits' }), older = h('button', { class: 'btn', type: 'button', onclick: () => { kept.older = true; draw() } }, T`更多|再列一些`)
  const [last] = await Promise.all([get('/api/edit/undo'), load()])
  const draw = () => {
    lately.replaceChildren(...(kept.older ? last : last.slice(0, 5)).map(x => { const name = x.name || count(x.kind, x.n)
      return h('div', {}, h('small', {}, KIND[x.kind]), h('span', { lang: 'ja' }, name), h('small', {}, new Date(x.at * 1000).toLocaleDateString(T.lang, { month: 'numeric', day: 'numeric' })),
        h('span', {}, Object.keys(NAME).filter(f => x.fields.some(y => y === f || f === 'part' && isPart(y))).map(f => NAME[f]).join(T`、`)), ibtn('undo', T`復原 ${name}`, once(() => takeBack(x.id)))) }))
    older.hidden = kept.older || last.length <= 5
  }
  draw()
  return [h('div', { class: 'head' }, h('h1', {}, T`更正過的資料`)), last.length > 0 && [h('h2', {}, T`最近的更正`), lately, older, at > 0 && h('h2', {}, T`全部`)], at ? [list, more] : !last.length && h('p', { class: 'empty' }, T`沒有更正過的資料`)]
}

// ---------- 備份 ----------
const size = n => n > 1e9 ? (n / 1e9).toFixed(1) + ' GB' : n > 1e6 ? (n / 1e6).toFixed(1) + ' MB' : Math.ceil(n / 1e3) + ' KB'
const WHEN = T.words({ auto: '每日', manual: '手動', before: '還原前', upgrade: '升級前', late: '更新後補做' })
export function restore(path) {
  const go = h('button', { class: 'btn main', type: 'button', disabled: true, onclick: async () => { go.disabled = true; if (await post('/api/backup/restore', { path })) { d.close(); location.hash = '#/settings' } else go.disabled = false } }, T`重新啟動並還原`)
  const box = h('dl', { class: 'staff' }, h('dt', {}, T`檢查中`)), d = dialog(T`還原備份`, box, h('footer', {}, go))
  send('/api/backup/check', { path }).then(r => {
    if (!r) return d.close()
    r = r.detail
    const n = x => x.toLocaleString(T.lang), rows = [[T`時間`, new Date(r.created * 1000).toLocaleString(T.lang)], [T`專輯`, n(r.albums)], [T`曲目`, n(r.tracks)], [T`最愛`, n(r.likes)], [T`播放紀錄`, n(r.plays)], r.app && ['Rondo', r.app], r.dropped?.length && [T`略過的資料夾`, r.dropped.join(T`、`)]].filter(Boolean)
    box.replaceChildren(...rows.flatMap(([a, b]) => [h('dt', {}, a), h('dd', {}, String(b))])); go.disabled = false; go.focus()
  })
}
/** `now`：選好資料夾就直接做，不必再按。 */
function place(label, button, value, run, window, now) {
  const input = h('input', { type: 'text', 'aria-label': label, value: value || '', spellcheck: 'false' }), go = h('button', { class: 'btn small' }, button)
  return h('form', { onsubmit: async e => { e.preventDefault(); go.disabled = true; await run(clean(input.value)); go.disabled = false } }, input, window && h('button', { class: 'btn small', type: 'button', 'aria-label': label + '　' + T`選擇資料夾`, onclick: () => system().then(p => { if (p) { input.value = p; if (now) return run(p) } }).catch(e => toast(failure(e))) }, T`選擇資料夾`), go)
}
export async function backupPage() {
  const [b, w] = await Promise.all([get('/api/backup'), get('/api/welcome')])
  // 兩個位置的同一份只列一次
  const file = x => x.path.split(/[\\/]/).at(-1), list = b.list.filter((x, i) => b.list.findIndex(y => file(y) === file(x)) === i), at = x => new Date(x.created * 1000).toLocaleString(T.lang)
  const said = (url, word) => async dir => { const r = await send(url, { dir }); if (r) { toast(T`${word}：${r.path}`); reload() } }
  return [h('div', { class: 'head' }, h('h1', {}, T`備份`)), h('div', { class: 'form' },
    b.trouble.some(Boolean) && [h('b', {}, T`沒有備份成功`), h('div', {}, b.trouble.filter(Boolean).map(t => h('div', { class: 'line bad' }, T.said(t))))],
    h('b', {}, T`每日備份也存到`), h('div', {}, place(T`每日備份也存到`, T`儲存`, b.second, async dir => { if (await post('/api/backup/second', { dir: dir || null })) { toast(T`已儲存`); reload() } }, w.pick, true)),
    h('b', {}, T`立即備份到`), h('div', {}, place(T`立即備份到`, T`備份|動作`, b.dir, said('/api/backup', T`已備份`), w.pick)),
    h('b', {}, T`匯出播放清單與紀錄`), h('div', {}, place(T`匯出播放清單與紀錄`, T`匯出`, b.dir, said('/api/export', T`已匯出`), w.pick)),
    h('b', {}, T`從檔案還原`), h('div', {}, w.pick ? restoreBtn('btn small') : place(T`備份檔`, T`還原`, '', async path => restore(path))),
    h('b', {}, T`現有的備份`), list.length ? h('ul', {}, list.map(x => h('li', {}, h('span', { title: x.path }, at(x)), h('small', {}, WHEN[x.kind]), h('small', {}, size(x.size)), h('button', { class: 'btn small', type: 'button', 'aria-label': T`還原 ${at(x)}`, onclick: () => restore(x.path) }, T`還原`)))) : h('div', { class: 'line' }, T`還沒有備份`))]
}
