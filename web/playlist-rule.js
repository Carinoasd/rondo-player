// 智慧清單的條件編輯。
import { h, ibtn, get, choose, panel, closePop, long, toast, failure, send, once } from './ui.js'
import { trackList, empty } from './items.js'
import { TEMPLATES } from './playlist-tools.js'

const IS = T.words([['is', '是'], ['not', '不是']]), HAS = T.words([['has', '包含'], ['hasnt', '不包含']]), NUM = T.words([['ge', '至少'], ['le', '最多'], ['eq', '等於']])
/** 欄位：名稱、比法、值的種類。 */
const FIELDS = T.words({
  person: ['人物|一位', [...IS, ...HAS], 'pick'], work: ['作品|一部', [...IS, ...HAS], 'pick'], album: ['專輯|一張', [...IS, ...HAS], 'pick'], title: ['曲名', HAS, 'text'], genre: ['曲風', [...IS, ...HAS], 'pick'], tag: ['標籤|一個', IS, 'tag'],
  liked: ['最愛|一首', [['is', '是']], 'yes'], plays: ['播放次數', NUM, 'number'], played: ['最後播放', [['in', '最近'], ['out', '超過']], 'days'], added: ['加入日期', [['in', '最近'], ['out', '超過'], ['ge', '晚於'], ['le', '早於']], 'days'],
  year: ['年份', [['ge', '從'], ['le', '到'], ['eq', '等於']], 'number'], dur: ['長度', NUM, 'minutes'], ext: ['格式', IS, 'ext'], quality: ['音質', IS, 'quality'], rate: ['取樣率', NUM, 'khz'], bits: ['位元數', NUM, 'bits'],
})
const ROLES = T.words([['any', '所有身分'], ['artist', '演出'], ['composer', '作曲'], ['lyricist', '作詞'], ['arranger', '編曲'], ['voice', '聲優|一位'], ['char', '角色']])
const SORTS = T.words([['album', '專輯|一張'], ['title', '曲名'], ['artist', '演出者'], ['year', '年份'], ['added', '加入日期'], ['played', '最後播放'], ['plays', '播放次數'], ['dur', '長度'], ['random', '隨機']])
const FIXED = T.words({ quality: [['3', 'DSD'], ['2', '高解析'], ['1', '無損'], ['0', '有損']], khz: [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000].map(r => [String(r), `${r / 1000} kHz`]), bits: [16, 24, 32].map(b => [String(b), `${b} bit`]), yes: [['true', '是|對'], ['false', '不是|不對']] })
const FIRST = { yes: true, number: 0, days: 30, minutes: 300, khz: 96000, bits: 24, quality: 2 }
const blank = f => ({ f, op: FIELDS[f][1][0][0], role: f === 'person' ? 'any' : undefined, v: f === 'year' ? 2000 : FIRST[FIELDS[f][2]] ?? null })
const day = s => { const d = new Date(s * 1000); return `${d.getFullYear()}/${d.getMonth() + 1}/${d.getDate()}` }
const secs = t => { const m = /^\s*(\d{4})(?:\D(\d{1,2}))?(?:\D(\d{1,2}))?\s*$/.exec(t), d = m && new Date(+m[1], (m[2] || 1) - 1, +(m[3] || 1)); return d && d.getTime() > 0 ? d.getTime() / 1000 : null }

/** 打字後從音樂庫裡挑；沒挑的話就用打的字。 */
function finder(c, changed) {
  let timer, asked = 0
  const pickOne = () => c.op === 'is' || c.op === 'not'
  const input = h('input', { type: 'text', 'aria-label': FIELDS[c.f][0], value: (pickOne() && c.name) || c.v || '', maxlength: '200', spellcheck: 'false', lang: 'ja', autocomplete: 'off',
    oninput: () => { c.v = input.value.trim() || null; delete c.name; changed(); if (pickOne()) { clearTimeout(timer); timer = setTimeout(find, 140) } },
    onfocus: () => { if (pickOne() && !c.v) find() }, onclick: e => e.stopPropagation(),
    onkeydown: e => { if (e.isComposing || e.keyCode === 229) return; if (e.key === 'ArrowDown' && pickOne()) { e.preventDefault(); const b = document.querySelector('#pop:not([hidden]) button'); if (b) b.focus(); else find() } else if (e.key === 'Escape' || e.key === 'Enter' || e.key === 'Tab') { asked++; closePop() } } })
  const find = async () => {
    const n = ++asked, l = await get(`/api/pl/options?f=${c.f}&q=` + encodeURIComponent(input.value.trim())).catch(() => [])
    if (n !== asked || !input.isConnected || document.activeElement !== input) return
    if (!l.length) return closePop()
    panel(input, false, ...l.map(o => h('button', { type: 'button', onclick: () => { asked++; c.v = o.v; c.name = o.name; input.value = o.name; closePop(); changed() } }, h('span', { lang: 'ja' }, o.name), o.n != null && h('small', {}, o.n.toLocaleString(T.lang)))))
  }
  return input
}

export async function rulePage(id) {
  const [fresh, kind] = id.split('/'), made = fresh === 'new' && Object.hasOwn(TEMPLATES, kind || '') ? TEMPLATES[kind] : null
  const old = fresh === 'new' ? null : await get('/api/pl/' + id), r = old?.rule || made?.[1]() || { all: true, rules: [blank('person')], sort: 'album', desc: false, limit: null }, [tags, exts] = await Promise.all([get('/api/tags'), get('/api/pl/options?f=ext')])
  const rules = r.rules, box = h('div', { class: 'conds' }), found = h('div'), count = h('span', { class: 'count', role: 'status' })
  const name = h('input', { type: 'text', 'aria-label': T`名稱`, placeholder: T`名稱`, value: old?.name || made?.[0] || '', maxlength: '200', spellcheck: 'false' })
  let timer, asked = 0
  const body = () => ({ all: r.all, sort: r.sort, desc: r.desc, limit: r.limit || null, rules: rules.filter(c => c.v !== null && c.v !== '').map(({ f, op, role, v }) => ({ f, op, role, v })) })
  const show = async () => {
    const n = ++asked
    try { const v = await send('/api/pl/preview', body()); if (n !== asked || !v) return
      count.textContent = T`${v.ids.length.toLocaleString(T.lang)} 首　${long(v.dur)}`; found.replaceChildren(v.ids.length ? trackList(v.ids, { ids: v.ids.slice(0, 2000) }) : empty(T`沒有符合的曲目`)) } catch (e) { toast(failure(e)) }
  }
  const changed = () => { clearTimeout(timer); timer = setTimeout(show, 220) }
  const pick = (label, opts, value, set) => { const e = choose(label, opts, value, () => { set(e.value); changed() }); return e }
  /** 值的輸入方式。 */
  const value = c => {
    const kind = FIELDS[c.f][2], label = FIELDS[c.f][0]
    if (kind === 'pick' || kind === 'text') return finder(c, changed)
    if (kind === 'tag' || kind === 'ext') {
      const opts = kind === 'tag' ? tags.map(t => [String(t.id), t.name]) : exts.map(x => [x.v, x.name])
      if (c.v === null && opts.length) c.v = kind === 'tag' ? +opts[0][0] : opts[0][0]
      if (c.v !== null && !opts.some(o => o[0] === String(c.v))) opts.push([String(c.v), c.name || String(c.v)])
      return pick(label, opts, String(c.v), v => { c.v = kind === 'tag' ? +v : v })
    }
    if (FIXED[kind]) { const o = FIXED[kind], all = o.some(x => x[0] === String(c.v)) ? o : [...o, [String(c.v), String(c.v)]]; return pick(label, all, String(c.v), v => { c.v = kind === 'yes' ? v === 'true' : +v }) }
    if (kind === 'days' && (c.op === 'ge' || c.op === 'le')) {
      const e = h('input', { type: 'text', 'aria-label': label, value: day(c.v), oninput: () => { const s = secs(e.value); e.setAttribute('aria-invalid', String(s === null)); if (s !== null) { c.v = s; changed() } } }); return e
    }
    const scale = kind === 'minutes' ? 60 : 1, unit = { days: T`天`, minutes: T`分鐘` }[kind]
    const e = h('input', { type: 'number', min: '0', step: kind === 'minutes' ? 'any' : '1', 'aria-label': label, value: String(+(c.v / scale).toFixed(2)), oninput: () => { const n = e.valueAsNumber; if (n >= 0) { c.v = kind === 'minutes' ? n * scale : Math.floor(n); changed() } } })
    return h('label', {}, e, unit)
  }
  const row = c => {
    const line = h('div', { class: 'cond' }), dates = op => op === 'ge' || op === 'le'
    const redo = () => line.replaceWith(row(c))
    line.append(...[choose(T`欄位`, Object.entries(FIELDS).map(([k, x]) => [k, x[0]]), c.f, () => { const f = line.firstChild.value; rules[rules.indexOf(c)] = c = blank(f); redo(); changed() }),
      c.f === 'person' && pick(T`身分`, ROLES, c.role || 'any', v => { c.role = v }),
      FIELDS[c.f][1].length > 1 && pick(T`比法`, FIELDS[c.f][1], c.op, v => {
        const was = c.op; c.op = v
        if (c.f === 'added' && dates(was) !== dates(v)) c.v = dates(v) ? secs(String(new Date().getFullYear())) : 30
        if (FIELDS[c.f][2] === 'pick' && /^(is|not)$/.test(was) !== /^(is|not)$/.test(v)) { c.v = c.name || c.v; delete c.name }
        redo()
      }), value(c), ibtn('x', T`移除條件`, () => { rules.splice(rules.indexOf(c), 1); line.remove(); more.disabled = false; changed() })].filter(Boolean))
    return line
  }
  const more = h('button', { class: 'btn small', type: 'button', disabled: rules.length >= 40, onclick: () => { const c = blank('person'); rules.push(c); box.append(row(c)); box.lastChild.querySelector('button').focus(); more.disabled = rules.length >= 40; changed() } }, T`加入條件`)
  const max = h('input', { type: 'number', min: '1', max: '1000000', step: '1', 'aria-label': T`數量上限`, placeholder: T`不限`, value: r.limit ? String(r.limit) : '', oninput: () => { const n = max.valueAsNumber; r.limit = n >= 1 ? Math.floor(n) : null; changed() } })
  const save = once(async () => {
    if (!name.value.trim()) return name.focus()
    // 還沒填的條件不能默默丟掉，不然會變成符合所有的歌
    const left = rules.findIndex(c => c.v === null || c.v === ''); if (left >= 0) return void (box.children[left].querySelector('input') || box.children[left].querySelector('button')).focus()
    if (old && name.value.trim() !== old.name && !await send('/api/pl/' + id, { name: name.value })) return
    const x = old ? await send('/api/pl/' + id, { rule: body() }) : await send('/api/pl', { name: name.value, rule: body() })
    if (x) location.replace('#/list/' + (old ? id : x.id))
  })
  box.append(...rules.map(row)); await show()
  return [h('form', { class: 'rule', onsubmit: save }, h('div', { class: 'head' }, h('h1', {}, T`智慧清單`), count, h('div', { class: 'tools' }, name, h('button', { class: 'btn small main' }, T`儲存`))),
    h('div', { class: 'set' }, pick(T`符合`, [['all', T`全部符合`], ['any', T`任一符合`]], r.all ? 'all' : 'any', v => { r.all = v === 'all' })), box, more,
    h('div', { class: 'set' }, h('label', {}, T`排序`, pick(T`排序`, SORTS, r.sort, v => { r.sort = v })), pick(T`順序`, [['asc', T`由小到大`], ['desc', T`由大到小`]], r.desc ? 'desc' : 'asc', v => { r.desc = v === 'desc' }), h('label', {}, T`數量`, max))), found]
}
