// 還缺哪些主題歌：作品頁的一小塊，與總覽「還缺的歌」。資料是電腦上已經下載的 Bangumi 匯出，不另外連網。
import { h, get, memo, failure, REMOTE } from './ui.js'
import { tabs, empty } from './items.js'

const fillIn = (box, ...kids) => box.replaceChildren(...kids.flat(9).filter(Boolean))
const collator = new Intl.Collator('ja')
const USE = T.words({ 0: '片頭曲', 1: '片尾曲', 2: '插入歌' })
const STATE = T.words({ have: '有|有沒有', maybe: '不確定', none: '缺|有沒有' })
const kinds = s => s.uses.map(u => USE[u]).join(T`、`)
const near = s => s.near && h('a', { href: '#/album/' + s.near.album, lang: 'ja' }, s.near.title)

/** 一首：歌名、什麼歌、誰唱的、收在哪一張、有沒有。不確定的寫出音樂庫裡像的那一首。 */
const line = s => h('li', { class: s.state },
  h('span', { class: 'say' }, STATE[s.state]),
  h('span', { class: 'song' }, h('b', { lang: 'ja' }, s.state === 'have' && s.near ? h('a', { href: '#/album/' + s.near.album }, s.title) : s.title), h('small', {}, kinds(s))),
  h('span', { class: 'by', lang: 'ja' }, [s.artist, s.disc, s.year].filter(Boolean).join('　')),
  s.state === 'maybe' && near(s) && h('span', { class: 'near' }, T`音樂庫的`, ' ', near(s)))
const songs = l => h('ul', { class: 'gaps' }, l.map(line))
const n = (w, state) => w.songs.filter(s => s.state === state).length

/** 電腦還在算時先給上次的，隔一會再問。一種畫面只留一圈：畫面重畫、換頁了舊的就停。 */
const turns = {}
async function ask(kind, url, show) {
  const at = location.hash, turn = turns[kind] = (turns[kind] || 0) + 1, here = () => turns[kind] === turn && location.hash === at
  for (;;) {
    const v = await get(url)
    if (!here()) return
    if (v.done || v.works.length) show(v)
    if (v.done) return
    await new Promise(r => setTimeout(r, 1000))
    if (!here()) return
  }
}
/** 0.10 整理的資料只有比對用的簡寫，也沒有歌手：更新一次就會完整。 */
const fuller = v => v.short && !REMOTE && h('a', { class: 'btn small', href: '#/settings/library' }, T`補上歌名與歌手`)

const MANY = 12
/** 作品頁的一小塊。沒有資料、讀不到就什麼都不放。`kind()` 說這一頁認出來的種類，晚一點才知道：不是動畫的，寫明說的是哪一部動畫。 */
export function missingIn(key) {
  const box = h('div', { class: 'gapbox' })
  let old, last, kind, whole = false
  // 很多首時先列還沒有的幾首，不把曲目擠到很下面
  const part = w => {
    if (w.songs.length <= MANY) return songs(w.songs)
    const first = [...w.songs.filter(s => s.state === 'none'), ...w.songs.filter(s => s.state === 'maybe'), ...w.songs.filter(s => s.state === 'have')].slice(0, MANY)
    const list = h('div', {}, songs(whole ? w.songs : first)), more = h('button', { class: 'btn small', type: 'button', 'aria-expanded': String(whole), onclick: () => { whole = !whole; list.replaceChildren(songs(whole ? w.songs : first)); more.setAttribute('aria-expanded', String(whole)); more.textContent = name() } })
    const name = () => whole ? T`收合` : T`全部 ${w.songs.length} 首`
    more.textContent = name()
    return [list, more]
  }
  const draw = v => {
    last = v
    // 沒有變就不重畫，焦點才不會跑掉
    const all = v.works, other = kind && kind !== 'anime', now = JSON.stringify([all, other]); if (now === old) return
    old = now
    fillIn(box, all.length > 0 && [h('h2', {}, T`片頭、片尾與插入歌`), all.map(w => [
      (all.length > 1 || other) && h('h3', { lang: 'ja' }, w.title, h('small', {}, [other && T`動畫`, w.year].filter(Boolean).join('　'))), part(w)]), h('small', { class: 'from' }, 'Bangumi'), fuller(v)])
  }
  box.kind = k => { kind = k; if (last) draw(last) }
  ask('work', '/api/missing?work=' + encodeURIComponent(key), draw).catch(() => {})
  return box
}

/** 總覽的入口：有資料才出現。 */
export function missingLink() {
  const a = h('a', { class: 'btn small', href: '#/missing', hidden: true }, T`還缺的歌`)
  get('/api/missing?peek=1').then(v => { a.hidden = !v.on }).catch(() => {})
  return a
}

/** 還缺的歌：差得少的在前。電腦還沒算好時先說正在比對，算好再放上去。 */
export async function missingPage(filterBox, choice, session) {
  const kept = memo.now, page = h('div'), head = kids => h('div', { class: 'head' }, h('h1', {}, T`還缺的歌`), kids)
  fillIn(page, head(), h('div', { role: 'status' }, empty(T`正在比對…`)))
  let ready
  const first = new Promise(r => { ready = r })
  ask('all', '/api/missing', v => { if (v.done) { fillIn(page, filled(v)); ready() } }).catch(e => { fillIn(page, head(), empty(failure(e))) }).finally(ready)
  // 平常馬上就有答案：等一下再放，返回時才回得到原來的位置
  await Promise.race([first, new Promise(r => setTimeout(r, 400))])
  return [page]

  function filled(v) {
    const all = v.works.map(w => ({ ...w, lack: n(w, 'none'), have: n(w, 'have'), maybe: n(w, 'maybe') }))
    // 一首都還沒確定有的，不算快齊了
    const list = { 1: all.filter(w => w.lack === 1 && w.have), 2: all.filter(w => w.lack === 2 && w.have), more: all.filter(w => w.lack > 2 && w.have || w.lack && !w.have && w.maybe), maybe: all.filter(w => !w.lack && w.maybe), none: all.filter(w => w.lack && !w.have && !w.maybe), all: all.filter(w => !w.lack && !w.maybe) }
    const names = { 1: T`差 1 首`, 2: T`差 2 首`, more: T`差更多`, maybe: T`不確定`, none: T`一首都沒有`, all: T`都有` }, holder = h('div'), count = h('span', { class: 'count' })
    const opts = Object.keys(names).filter(k => list[k].length), old = session.get('gapT')
    let now = opts.includes(old) ? old : opts[0]
    // 返回時先放到上次的數量，才回得到原來的位置
    let many = kept.gaps || 40
    const q = filterBox('gapQ', () => draw()), sort = choice('gapS', T`排序`, [['close', T`最接近`], ['new', T`年份，新到舊`], ['old', T`年份，舊到新`], ['title', T`名稱|標題`]], () => draw(), session)
    const by = { close: (a, b) => a.maybe - b.maybe || b.have - a.have || (b.year || 0) - (a.year || 0), new: (a, b) => (b.year || 0) - (a.year || 0), old: (a, b) => (a.year || 9999) - (b.year || 9999), title: (a, b) => collator.compare(a.title, b.title) }
    const plain = s => s.normalize('NFKC').toLowerCase()
    // 一部一塊；很多部時分批放上去
    const card = w => h('section', { class: 'gap' }, h('h2', {}, h('a', { href: '#/work/' + encodeURIComponent(w.key), lang: 'ja', 'data-focus': '' }, w.title), h('small', {}, [w.year, `${w.have}/${w.songs.length}`].filter(Boolean).join('　'))),
      songs(now === 'all' ? w.songs : w.songs.filter(s => s.state !== 'have')))
    function draw() {
      const words = plain(q.value).split(/\s+/).filter(Boolean), l = (list[now] || []).filter(w => words.every(x => (w.text ??= plain([w.title, w.year, ...w.songs.flatMap(s => [s.title, s.artist])].join(' '))).includes(x))).sort(by[sort.value])
      count.textContent = l.length.toLocaleString(T.lang)
      let at = 0 // 放到第幾部
      const end = h('div', { class: 'end' }), more = (some = 40) => { end.before(...l.slice(at, at += some).map(card)); kept.gaps = Math.max(at, 40); if (at >= l.length) { eye.disconnect(); end.remove() } }, eye = new IntersectionObserver(e => e.some(x => x.isIntersecting) && more(), { rootMargin: '900px' })
      fillIn(holder, l.length ? h('div', { class: 'gaplist' }, end) : empty(T`沒有符合的作品`))
      if (l.length) { more(many); many = 40; if (at < l.length) eye.observe(end) }
    }
    if (!opts.length) return [head(), empty(T`還沒有可以比對的主題歌`)]
    draw()
    return [head([count, h('div', { class: 'tools' }, fuller(v), q, sort)]), tabs(opts.map(k => [k, names[k], list[k].length]), now, to => { now = to; session.set('gapT', to); draw() }), holder]
  }
}
