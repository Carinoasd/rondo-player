// 匯入 M3U 與 Roon 匯出的檔案：先預覽、選好不確定的，再一次匯入。
import { h, icon, choose, get, panel, closePop, virtual, settle, time, toast, failure, send } from './ui.js'
import { tabs, empty } from './items.js'

const base64 = f => new Promise((ok, no) => { const r = new FileReader(); r.onload = () => ok(String(r.result).split(',')[1] || ''); r.onerror = () => no(Error(T`讀不到檔案`)); r.readAsDataURL(f) })

/** 檔案沒有名稱時，電腦給的。 */
const UNNAMED = '匯入的清單'
function section(f) {
  const title = f.name === UNNAMED ? T`匯入的清單` : f.name, songs = new Map(), picks = {}, names = new Map(), keep = h('input', { type: 'checkbox', checked: true, 'aria-label': T`保留找不到的歌` }), use = h('input', { type: 'checkbox', checked: true, 'aria-label': T`匯入 ${title}` }), name = h('input', { type: 'text', value: title, 'aria-label': T`名稱`, maxlength: '200', spellcheck: 'false' })
  // `guess`：兩個檔案合起來時，同一張專輯裡同名的幾首先後不確定，先照曲序排，可以換
  const all = f.rows.map((_, i) => i), sure = all.filter(i => f.rows[i].id || f.rows[i].guess), maybe = all.filter(i => f.rows[i].options && !f.rows[i].guess), none = all.filter(i => !f.rows[i].id && !f.rows[i].options)
  const holder = h('div')
  const load = async ids => { const want = ids.filter(i => !songs.has(i)); if (want.length) (await get('/api/rows?ids=' + want.join(','))).forEach(t => songs.set(t.id, t)) }
  // 同一張專輯裡有兩首同名時，寫出是哪一首
  const spot = t => [t.disc && `Disc ${t.disc}`, t.no && T`第 ${t.no} 首`].filter(Boolean).join(' ')
  const which = (t, i) => f.rows[i].options.some(id => { const o = songs.get(id); return o && o.id !== t.id && o.title === t.title && o.album_id === t.album_id }) && spot(t)
  const say = (t, i) => [h('span', { lang: 'ja' }, t.title), h('small', { lang: 'ja' }, [t.artist, t.album, which(t, i), time(t.dur)].filter(Boolean).join('　'))]
  const chosen = i => { const r = f.rows[i], t = songs.get(picks[i]); return t ? r.guess && which(t, i) || [t.title, which(t, i)].filter(Boolean).join('　') : picks[i] === 0 ? T`都不是` : r.guess ? spot(r) || r.title : T`${r.options.length} 首可能` }
  const state = i => { const r = f.rows[i], name = h('span', { lang: 'ja' }, r.options && chosen(i)); names.set(i, name)
    return r.id ? h('span', { class: 'ok' }, icon('ok')) : !r.options ? h('span', { class: 'none' }, T`找不到`) : h('button', { type: 'button', class: 'choose', 'aria-label': T`選擇 ${r.title}`, 'aria-haspopup': 'true', 'aria-expanded': 'false', onclick: e => open(e, i) }, name, icon('down')) }
  const open = async (e, i) => {
    const b = e.currentTarget, now = i => picks[i] ?? f.rows[i].guess; e.stopPropagation()
    try { await load(f.rows[i].options) } catch (x) { return toast(failure(x)) }
    // 換成同名的另一首時，兩列對調，才不會一首出現兩次、另一首不見
    const set = v => { closePop(); const j = f.rows[i].guess ? all.find(j => j !== i && f.rows[j].guess && now(j) === v) : -1
      if (j >= 0) picks[j] = now(i); picks[i] = v; for (const k of [i, j]) if (names.has(k)) names.get(k).textContent = chosen(k) }
    panel(b, false, ...f.rows[i].options.map(id => songs.get(id)).filter(Boolean).map(t => h('button', { type: 'button', class: 'two', 'aria-pressed': String(now(i) === t.id), onclick: () => set(t.id) }, say(t, i))), ...f.rows[i].guess ? [] : [h('button', { type: 'button', onclick: () => set(0) }, T`都不是`)])
    document.querySelector('#pop button')?.focus({ preventScroll: true })
  }
  const draw = rows => { holder.replaceChildren(rows.length ? virtual(rows.length, () => ({ cols: 1, height: 60 }), n => { const r = f.rows[rows[n]]; return h('div', { class: 'row got' }, h('span', { class: 'num' }, String(rows[n] + 1)), h('div', { class: 'what' }, h('div', { class: 't', lang: 'ja', title: r.title }, r.title), h('div', { class: 'who', lang: 'ja' }, [r.artist, r.album].filter(Boolean).join('　'))), state(rows[n])) }, 'rows').box : empty(T`沒有曲目`)); settle() }
  const start = maybe.length ? 'maybe' : 'all', sets = { all, sure, maybe, none }
  // 長清單要接上頁面之後才能畫
  const twins = sure.some(i => f.rows[i].guess) ? T`同一張專輯裡有同名的歌，先後可能不對，可以在右邊改。` : ''
  const stay = none.length + maybe.length > 0 && h('label', {}, keep, T`保留找不到的歌`), note = h('p', { class: 'line', hidden: !twins }, twins)
  const to = choose(T`匯入成`, [['list', T`播放清單|一份`], ['likes', T`最愛`], ['plays', T`播放次數`], ['tag', T`標籤|一個`]], 'list', () => {
    name.hidden = !['list', 'tag'].includes(to.value); name.setAttribute('aria-label', to.value === 'tag' ? T`標籤名稱` : T`名稱`); if (stay) stay.hidden = to.value !== 'list'
    note.textContent = { list: twins, likes: T`加到最愛。已經是最愛的不變。`, plays: T`一首歌在檔案裡出現幾次，就算聽過幾次。以前匯入過的取較大的，不會加兩次。分成幾個檔案匯出的，請一次選齊。`, tag: T`貼上這個標籤。` }[to.value]; note.hidden = !note.textContent })
  return { use, show: () => draw(sets[start]), value: () => ({ plan: f.plan, to: to.value, name: name.value.trim() || title, picks, keep: keep.checked }),
    box: h('section', { class: 'bring-in' }, h('div', { class: 'set' }, h('label', {}, use), to, name, stay), note,
      tabs([['all', T`全部`, all.length], ['sure', T`確定`, sure.length], ['maybe', T`不確定`, maybe.length], ['none', T`找不到`, none.length]].filter(x => x[0] === 'all' || x[2]), start, k => draw(sets[k])), holder) }
}

export function importPage() {
  const out = h('div'), file = h('input', { type: 'file', multiple: true, hidden: true, accept: '.m3u,.m3u8,.csv,.xlsx,.xls,.xml', 'aria-label': T`檔案` }), ok = h('button', { class: 'btn small main', type: 'button', disabled: true }, T`匯入`)
  let job = 0, parts = [], turn = 0
  file.onchange = async () => {
    const list = [...file.files], n = ++turn; file.value = ''; if (!list.length) return
    ok.disabled = true; parts = []; out.replaceChildren(empty(T`讀取中`))
    let r = null
    if (list.reduce((s, f) => s + f.size, 0) > 32 << 20) toast(T`檔案太大`)
    else try { r = await send('/api/pl/import', { files: await Promise.all(list.map(async f => ({ name: f.name, data: await base64(f) }))) }) } catch (e) { toast(failure(e)) }
    if (n !== turn) return
    if (!r) return out.replaceChildren()
    job = r.job; out.replaceChildren()
    for (const f of r.files) { if (f.error) out.prepend(h('div', { class: 'line bad' }, `${f.file}　${T.said(f.error)}`)); else { const p = section(f); parts.push(p); if (!list.some(x => x.name === f.file)) out.append(h('p', { class: 'line' }, T`${f.file}　內容相同，合成一份`)); out.append(p.box); p.show() } }
    ok.disabled = !parts.length
  }
  ok.onclick = async () => {
    const files = parts.filter(p => p.use.checked).map(p => p.value()); if (!files.length) return
    ok.disabled = true
    const r = await send('/api/pl/import/' + job, { files })
    if (!r) return void out.replaceChildren()
    const n = x => x.toLocaleString(T.lang), said = [r.lists.length && T`${n(r.lists.length)} 份清單`, r.likes && T`${n(r.likes)} 首最愛`, r.plays && T`${n(r.plays)} 首的播放次數`, r.tagged && T`${n(r.tagged)} 首貼上標籤`].filter(Boolean).join(T`、`)
    location.replace('#/lists'); toast(!r.missing ? said ? T`已匯入 ${said}` : T`沒有新的內容` : said ? T`已匯入 ${said}，${n(r.missing)} 首找不到` : T`沒有新的內容，${n(r.missing)} 首找不到`, [T`復原`, () => send('/api/pl/batch/' + r.batch, { undo: true })])
  }
  return [h('div', { class: 'head' }, h('h1', {}, T`匯入播放清單`), h('div', { class: 'tools' }, file, h('button', { class: 'btn small', type: 'button', onclick: () => file.click() }, T`選擇檔案`), ok)), out]
}
