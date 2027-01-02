// 每一頁的內容。外部資料一律用文字節點放進畫面，不會當成 HTML。
import * as say from './say.js'
import { h, main, ibtn, act, queued, get, ahead, unasked, post, menu, pref, keep, long, date, toast, failure, dialog, choose, icon, memo, tick, typed, settle, sure, REMOTE, MAC, hook, DISC, discName, codes, panel, under, shut, closePop } from './ui.js'
import { ROLE, WORK, workCard, workGrid, workMenu, cover, face, people, card, tile, albumGrid, peopleGrid, trackRow, songCard, trackList, names, maybe, found, plink, tabs, pickOne, playBtns, where, muteMenu, empty, wide, mosaic, albumSet } from './items.js'
import { live, match } from './match.js'
import { eqPage } from './eq.js'
import { listPages, listItems, tagLine, forget } from './playlist.js'
import { rulePage } from './playlist-rule.js'
import { importPage } from './playlist-import.js'
import { pickList } from './playlist-pick.js'
import { updateRow } from './update.js'
import { welcome, gift, devices, pickBtn, clean, none as noMusic } from './welcome.js'
import { report } from './report.js'
import { edit, editPart, jot, differs, versions, versionMenu, mains, editsPage, backupPage } from './edit.js'
import { statsPage } from './stats.js'
import { moveFolder } from './moved.js'
import * as air from './air.js'
import { state, whenPaired, whenLoud } from './player.js'
import * as shelf from './shelf.js'
import { speakers } from './sofa.js'
import { settings, inside, INSIDE } from './settings.js'
import { row as players } from './far.js'
import { missingIn, missingPage, missingLink } from './missing.js'

const collator = new Intl.Collator('ja')
const byName = k => (a, b) => collator.compare(a[k], b[k])
/** 照讀音排；沒有讀音的放在後面，照名稱排。 */
const byYomi = k => (a, b) => !a.yomi - !b.yomi || (a.yomi ? collator.compare(a.yomi, b.yomi) : 0) || collator.compare(a[k], b[k])
const readings = async (all, kind) => { const r = (await once('/api/browse/yomi'))[kind]; for (const x of all) x.yomi = r[x.id] }

// 整份清單留在記憶體，切頁不必重讀；音樂庫、播放紀錄或封面變了才重來
const kept = new Map()
/** 只是換歌的話，先問的還能用：剛開啟時首頁就是先問的。 */
export function stale(asked = true) { kept.clear(); forget(); if (asked) unasked() }
const once = url => { if (!kept.has(url)) { const p = get(url); kept.set(url, p); p.catch(() => kept.delete(url)) } return kept.get(url) }

// 按下滑鼠就先問，放開時多半已經回來了
if (!REMOTE) addEventListener('pointerdown', e => {
  const [, page, id] = !e.button && /^#\/(\w+)(?:\/(\d+))?$/.exec(e.target.closest?.('a')?.getAttribute('href')) || []
  if (id) { if (page === 'album') ahead('/api/albums/' + id, '/api/editions/' + id); else if (page === 'person') ahead('/api/people/' + id) }
  else if (page === 'albums' || (page === 'people' && pref('peopleRole', 'all') === 'all')) once('/api/browse/' + page).catch(() => {})
  else if (page === 'tracks' && !session.get('trallQ') && !pref('trallSort', '')) once('/api/ids?kind=all').catch(() => {})
}, { capture: true, passive: true })

/** 會記住的下拉選單；選項的值一律是字串。 */
function choice(key, label, opts, change, memory) {
  const old = memory.get(key), e = choose(label, opts, opts.some(o => o[0] === old) ? old : opts[0][0], () => { memory.set(key, e.value); change() })
  return e
}
const session = { get: k => { try { return sessionStorage.getItem(k) } catch { return null } }, set: (k, v) => { try { sessionStorage.setItem(k, v) } catch { /* 無痕視窗 */ } } }
const lasting = { get: k => pref(k, null), set: keep }
const fold = s => s.normalize('NFKC').toLowerCase().replace(/\s+/g, '').replace(/[\u30a1-\u30f6]/g, c => String.fromCharCode(c.charCodeAt(0) - 0x60))
function filterBox(key, change) {
  let t
  const e = h('input', { type: 'search', placeholder: T`篩選`, 'aria-label': T`篩選`, spellcheck: 'false', value: session.get(key) || '' })
  return typed(e, () => { clearTimeout(t); t = setTimeout(() => { session.set(key, e.value); change() }, 120) })
}

const LANGS = T.words({ ja: '日文', en: '英文' })
const REL = T.words({ 'founder': '創辦', 'teacher': '師生', 'collaboration': '合作|關係', 'is person': '本人', 'subgroup': '子團體', 'supporting musician': '支援樂手', 'vocal supporting musician': '支援歌手', 'instrumental supporting musician': '支援樂手',
  'conductor position': '指揮', 'artistic director': '藝術總監', 'tribute': '致敬', 'named after artist': '名稱由來', 'composer-in-residence': '駐團作曲', 'artist rename': '改名|關係' })
const STAFF = T.words({ producer: '製作人', 'executive producer': '執行製作', mix: '混音', mixer: '混音', recording: '錄音', mastering: '母帶', engineer: '工程', audio: '音訊工程', sound: '音效', 'audio director': '音響監督', programming: '編程', editor: '剪輯', orchestrator: '配器', conductor: '指揮',
  'performing orchestra': '樂團', 'chorus master': '合唱指導', composer: '作曲', lyricist: '作詞', writer: '詞曲', arranger: '編曲', 'vocal arranger': '人聲編曲', 'instrument arranger': '樂器編曲', performer: '演出|演奏', vocal: '人聲', 'lead vocals': '主唱', 'background vocals': '和聲', 'choir vocals': '合唱',
  'design/illustration': '設計、插畫', illustration: '插畫', design: '設計', 'graphic design': '平面設計', 'art direction': '美術指導', photography: '攝影', 'creative direction': '創意指導', 'liner notes': '解說', 'misc': '其他', 'instrument technician': '樂器技師', 'phonographic copyright': '錄音著作權', copyright: '著作權',
  piano: '鋼琴', keyboard: '鍵盤', synthesizer: '合成器', guitar: '吉他', 'electric guitar': '電吉他', 'acoustic guitar': '木吉他', 'bass guitar': '貝斯', bass: '貝斯', 'electric bass guitar': '電貝斯', 'double bass': '低音提琴', drums: '鼓', 'drums (drum set)': '鼓', 'membranophone': '鼓', percussion: '打擊', violin: '小提琴',
  viola: '中提琴', cello: '大提琴', flute: '長笛', oboe: '雙簧管', clarinet: '單簧管', bassoon: '低音管', saxophone: '薩克斯風', 'alto saxophone': '中音薩克斯風', 'tenor saxophone': '次中音薩克斯風', trumpet: '小號', trombone: '長號', horn: '法國號', tuba: '低音號', harp: '豎琴', strings: '弦樂', harmonica: '口琴', accordion: '手風琴', koto: '箏', shakuhachi: '尺八', shamisen: '三味線' })
const KIND = T.words({ Album: '專輯|一張', Single: '單曲', EP: 'EP', Soundtrack: '原聲帶', Compilation: '合輯', Live: '現場', Remix: '混音|另一版', 'Audio drama': '廣播劇', 'DJ-mix': 'DJ 混音', Demo: '試聽帶', Broadcast: '廣播', Other: '其他', Spokenword: '朗讀', Interview: '訪談' })
const SERIES = T.words({ PREQUEL: '前作', SEQUEL: '續作', PARENT: '本篇', SIDE_STORY: '外傳', SPIN_OFF: '衍生', ALTERNATIVE: '另一版本', SUMMARY: '總集篇', COMPILATION: '總集篇' })
const label = (map, x) => map[x] || x
/** 介紹：先顯示幾行，按「全文」展開。展開的那一段記著，別的資料回來重畫時才不會收起來；換頁就忘掉。 */
let unfolded
addEventListener('hashchange', () => { unfolded = null })
function prose(box, x) {
  if (box.now === x?.text) return
  box.now = x?.text
  const text = x?.text && h('p', { lang: x.lang }, x.text), more = h('button', { type: 'button', onclick: () => { unfolded = unfolded === x.text ? null : x.text; fold() } })
  const fold = () => { const on = unfolded === x.text; box.classList.toggle('all', on); more.setAttribute('aria-expanded', String(on)); more.textContent = on ? T`收合` : T`全文` }
  fillIn(box, text && [text, more])
  box.classList.remove('short', 'all')
  if (!text) return
  fold()
  // 放到畫面上才量得到夠不夠長；內容常常比頁面早好。展開的一定夠長
  if (unfolded !== x.text) new ResizeObserver((_, o) => { if (!text.clientHeight) return; o.disconnect(); if (text.scrollHeight <= text.clientHeight + 2) box.classList.add('short') }).observe(text)
}
const workLink = w => w.key ? h('a', { href: '#/work/' + encodeURIComponent(w.key), lang: 'ja' }, w.title) : h('span', { lang: 'ja' }, w.title)
const section = (title, ...kids) => [h('h2', {}, title), kids]
const strip = (title, href, kids) => h('section', {}, h('h2', {}, h('a', { href }, title)), h('div', { class: 'strip' }, kids))
/** 配過的角色：有歌的列出在哪些專輯，太多時後面的只寫名稱；沒有歌的寫是哪部作品，只列前面的。 */
const acted = roles => {
  const sung = roles.filter(r => r.n), rest = roles.filter(r => !r.n), named = l => names(l.map(r => ({ ...r.char, n: r.from ? `${r.n}　${r.from}` : r.n }))), over = (l, n) => l.length > n && h('small', {}, `+${l.length - n}`)
  return roles.length > 0 && section(T`飾演`, sung.length > 0 && h('dl', { class: 'staff cast roles' }, sung.slice(0, 24).map(r => [h('dt', {}, named([r])), h('dd', { class: 'names' }, r.albums.slice(0, 6).map(a => h('span', {}, h('a', { href: '#/album/' + a.id, lang: 'ja' }, a.title), a.year && h('small', {}, String(a.year)))), over(r.albums, 6))])),
    sung.length > 24 && h('div', { class: 'works' }, named(sung.slice(24))), rest.length > 0 && h('div', { class: 'works' }, rest.slice(0, 24).map(r => h('span', {}, maybe(r.char), r.works.map(w => h('small', {}, workLink(w), w.from && `　${w.from}`)))), over(rest, 24)))
}
const busts = all => all.map(p => h('a', { class: 'bust', href: '#/person/' + p.id, 'data-focus': '', title: p.name }, face(p), h('span', { lang: 'ja' }, p.name)))
/** 這一頁背景要用的封面。 */
const lit = (cover, view) => Object.assign(view, { air: cover })
/** 搜尋只列最像的；其餘的到那一頁用同樣的字篩選。 */
const allOf = (href, key, q) => h('p', { class: 'line' }, h('a', { class: 'btn small', href, onclick: () => session.set(key, q) }, T`看全部符合的`))
/** 線上製作人員的專輯，卡片上寫他的職務。 */
const jobs = all => mains(all).map(a => { const l = [...new Set(a.roles.map(r => label(STAFF, r)))]; return { ...a, jobs: l, note: l.join(T`、`) } })
/** 內容可能稍後才到的位置。 */
const slot = cls => h('div', { class: cls })
const fillIn = (box, ...kids) => box.replaceChildren(...kids.flat(9).filter(x => x != null && x !== false))

/** 專輯與人物頁的標籤篩選；沒有這一類的標籤就不放。 */
async function tagPick(kind, key, draw) {
  const all = (await get('/api/tags').catch(() => [])).filter(t => t[kind]); if (!all.length) return null
  let ids = null
  const e = choice(key + 'T', T`標籤`, [['', T`所有標籤`], ...all.map(t => [String(t.id), t.name])], async () => { await read(); draw() }, session)
  const read = async () => { ids = e.value ? new Set((await get('/api/tags/' + e.value).catch(() => ({ [kind]: [] })))[kind].map(x => x.id)) : null }
  await read()
  return { e, has: x => !ids || ids.has(x.id) }
}
/** 專輯頁上方的切換。 */
const shelfTabs = now => tabs([['albums', T`專輯`], ['works', T`作品`]], now, to => { location.hash = '#/' + to })
async function albumsPage(all, key, title, first, more, under) {
  const holder = slot(), count = h('span', { class: 'count' })
  const q = filterBox(key + 'Q', () => draw()), genres = new Map(), years = new Set()
  for (const a of all) { a.genre?.forEach(g => genres.set(g, (genres.get(g) || 0) + 1)); if (a.year) years.add(Math.floor(a.year / 10) * 10) }
  const pick = (k, t, first, opts) => choice(key + k, t, [['', first], ...opts], () => draw(), session)
  const genre = genres.size > 1 && pick('G', T`曲風`, T`所有曲風`, [...genres].sort((a, b) => b[1] - a[1]).slice(0, 80).map(([g]) => [g, g]))
  // 只差大小寫、全形半形的算同一家，寫法用最多張的那個
  const firms = new Map(); for (const a of all) if (a.label) { const k = a.firm = fold(a.label), f = firms.get(k) || firms.set(k, { n: 0, by: new Map() }).get(k); f.n++; f.by.set(a.label, (f.by.get(a.label) || 0) + 1) }
  const firm = firms.size > 1 && pick('L', T`廠牌`, T`所有廠牌`, [...firms].sort((a, b) => b[1].n - a[1].n).slice(0, 120).map(([k, f]) => [k, [...f.by].sort((a, b) => b[1] - a[1])[0][0]]))
  const quality = pick('F', T`音質`, T`所有音質`, [['3', 'DSD'], ['2', T`高解析`], ['1', T`無損`], ['0', T`有損`]])
  const decade = years.size > 1 && pick('Y', T`年代`, T`所有年代`, [...years].sort((a, b) => b - a).map(y => [String(y), T`${y} 年代`]))
  const sort = choice('albumSort', T`排序`, [['added', T`最近加入`], ['plays', T`常聽`], ['title', T`名稱|標題`], ['yomi', T`讀音`], ['artist', T`演出者`], ['year', T`年份，新到舊`], ['old', T`年份，舊到新`]], () => redraw(), first ? { get: k => memo.now[k] ?? first, set: (k, v) => { memo.now[k] = v } } : lasting)
  const redraw = async () => { try { if (sort.value === 'yomi') await readings(all, 'albums'); draw() } catch (e) { toast(failure(e)) } }
  const sorts = { title: byName('title'), yomi: byYomi('title'), artist: (a, b) => byName('artist')(a, b) || (a.year || 0) - (b.year || 0), year: (a, b) => (b.year || 0) - (a.year || 0), old: (a, b) => (a.year || 9999) - (b.year || 9999), plays: (a, b) => b.plays - a.plays }
  // 自己播的與從別處匯入的次數都算；多片看整套、各版本看全部（見 `browse::albums`）
  const fresh = h('button', { class: 'btn small', type: 'button', 'aria-pressed': String(session.get(key + 'N') === '1'), onclick: () => { const on = fresh.ariaPressed !== 'true'; fresh.ariaPressed = String(on); session.set(key + 'N', on ? '1' : ''); draw() } }, T`沒聽過`)
  const tag = await tagPick('albums', key, () => draw())
  const draw = () => {
    const words = q.value.split(/\s+/).map(fold).filter(Boolean)
    let list = all.filter(a => (!tag || tag.has(a)) && (fresh.ariaPressed !== 'true' || !a.plays) && (!genre?.value || a.genre?.includes(genre.value)) && (!firm?.value || a.firm === firm.value) && (!quality.value || String(a.q) === quality.value) && (!decade?.value || Math.floor(a.year / 10) * 10 === +decade.value)
      && words.every(w => (a.fold ??= fold(`${a.title} ${a.artist} ${a.year || ''}`)).includes(w)))
    if (sorts[sort.value]) list = [...list].sort(sorts[sort.value])
    count.textContent = list.length.toLocaleString(T.lang); fillIn(holder, list.length ? albumGrid(list, sort.value) : empty(T`沒有符合的專輯`))
  }
  await redraw()
  return [h('div', { class: 'head' }, h('h1', {}, title), count, h('div', { class: 'tools' }, q, genre, firm, quality, decade, tag?.e, fresh, sort, more)), under, holder]
}

/** 每一片的標題列：名字、幾首、多久，只播這一片，改名字。 */
function discHead(x) {
  return h('div', { class: 'dh' }, x.cover && h('div', { class: 'mini', 'aria-hidden': 'true' }, cover(x)), x.code && h('div', { class: 'code' }, x.code), h('div', { class: 'disc', lang: 'ja' }, x.name), h('small', {}, x.long),
    ibtn('play', T`播放 ${x.name}`, () => act('play', { ids: x.ids })), !REMOTE && x.part && ibtn('pen', T`更正 ${`${DISC} ${x.no}`} 的片名`, () => editPart(x.part)))
}
/** 多片裝上方的一排數字，按了跳到那一片；捲動時標出目前的那片。旁邊的「所有光碟」列出完整的名字。 */
function jumps(discs) {
  const heads = discs.map(x => x.head), low = () => box.getBoundingClientRect().bottom + 8
  // 片數多到一行放不下時，滑鼠滾輪是左右捲；捲到底才捲整頁
  const turn = e => { const x = bar.scrollLeft; if (!e.ctrlKey && Math.abs(e.deltaY) > Math.abs(e.deltaX)) { bar.scrollLeft += e.deltaY; if (bar.scrollLeft !== x) e.preventDefault() } }
  const jump = n => {
    // 這排數字黏在上面之後位置會變，所以對兩次
    for (let i = 0; i < 2; i++) main.scrollTop += heads[n].getBoundingClientRect().top - low()
    asked = [n, main.scrollTop]; show()
  }
  const bar = h('nav', { class: 'discs', 'aria-label': DISC, onwheel: turn }, discs.map((x, n) => h('button', { type: 'button', title: x.name, 'aria-label': x.name, onclick: () => jump(n) }, String(x.no))))
  const all = h('button', { type: 'button', 'aria-haspopup': 'menu', 'aria-expanded': 'false', onclick: e => {
    e.stopPropagation(); if (shut(all)) return
    const at = [...bar.children].indexOf(now), r = all.getBoundingClientRect()
    const list = h('div', { class: 'dlist', role: 'menu', 'aria-label': T`所有光碟`, style: `max-height:${Math.max(innerHeight - r.bottom, r.top) - 40}px` }, discs.map((x, n) => h('button', { type: 'button', role: 'menuitem', 'aria-current': n === at ? 'true' : null, onclick: () => { closePop(); jump(n) } },
      h('span', {}, String(x.no)), h('span', { lang: 'ja' }, x.own || x.name, x.code && h('i', { class: 'code' }, x.code)), h('small', {}, x.long))))
    panel(all, false, list); under(all)
    list.children[at].focus({ preventScroll: true }); list.children[at].scrollIntoView({ block: 'nearest' })
  } }, icon('list'), T`所有光碟`), box = h('div', { class: 'jump' }, bar, all)
  let now = bar.firstChild, frame = 0, asked = null
  const made = performance.now(), show = () => {
    frame = 0
    // 剛做好的先等它放上去，重畫時才標得到原本的那片；換頁之後就不用再看
    if (!bar.isConnected) { if (performance.now() - made < 3000) later(); else main.removeEventListener('scroll', later); return }
    // 最後幾片可能捲不到最上面：剛按過的標按的那片
    const y = low() + 4, b = bar.children[asked?.[1] === main.scrollTop ? asked[0] : Math.max(0, heads.findLastIndex(e => e.getBoundingClientRect().top <= y))]
    if (b === now) return
    now.removeAttribute('aria-current'); now = b; b.setAttribute('aria-current', 'true')
    if (bar.scrollWidth > bar.clientWidth) bar.scrollTo({ left: b.offsetLeft - bar.clientWidth / 2 })
  }
  const later = () => { frame ||= requestAnimationFrame(show) }
  now.setAttribute('aria-current', 'true'); main.addEventListener('scroll', later, { passive: true }); later()
  return box
}

export const pages = {
  ...(!REMOTE && { welcome, tidy: async () => (await import('./tidy.js')).tidyPage(), folders: async p => (await import('./tidy.js')).folderPage(p), quiz: async () => (await import('./quiz.js')).quizPage(), stickers: async () => (await import('./stickers.js')).stickersPage(), season: async at => (await import('./season.js')).seasonPage(at), chain: async way => (await import('./chain.js')).chainPage(way || '') }),
  /** 掃了 CD 盒的貼紙：找到就換到那張專輯，網址不留代號，返回時才不會又跳過來。 */
  async cd(code) {
    const r = await get('/api/sticker/' + encodeURIComponent(code || '')).catch(() => null)
    if (!r) return [empty(T`找不到這張貼紙的專輯。它可能還沒掃描進來，或那顆硬碟沒接上。`)]
    location.replace('#/album/' + r.id); return []
  },
  async home() {
    const daily = get('/api/daily').catch(() => null), r = await get('/api/home')
    if (!r.added.length) return [noMusic()]
    const top = r.resume[0] || r.added.find(a => a.cover) || r.added[0], src = { album: top.id, start: top.at || undefined }, books = shelf.on(), rest = r.resume.slice(books ? 0 : 1), added = r.added.filter(a => books || a !== top), today = slot('today'), present = slot('present')
    if (!REMOTE) get('/api/gift').then(g => g && fillIn(present, gift(g, () => present.replaceChildren()))).catch(() => {})
    const songs = (title, list) => list.length > 0 && h('section', {}, h('h2', {}, title), h('div', { class: 'strip' }, list.map(t => songCard(t, list.map(x => x.id)))))
    const picks = daily.then(d => d && fillIn(today, songs(T`每日推薦`, d.new), songs(T`很久沒聽`, d.old)))
    await Promise.race([picks, new Promise(r => setTimeout(r, 300))]) // 剛開啟時還在算，先畫其他的
    return lit(top.cover, [books && h('h1', { class: 'sr' }, T`首頁`), h('div', { class: 'home' },
      !books && h('section', { class: 'hero' }, h('a', { href: '#/album/' + top.id, 'aria-label': top.title }, cover(top, 'l')), h('div', {}, h('h1', { lang: 'ja', style: wide(top.title) }, h('a', { href: '#/album/' + top.id }, top.title)), h('p', { lang: 'ja' }, top.artist),
        h('div', { class: 'acts' }, h('button', { class: 'btn main', type: 'button', 'data-focus': '', title: top.next || null, onclick: () => act('play', src) }, icon('play'), T`播放`), h('button', { class: 'btn', type: 'button', onclick: () => act('play', { album: top.id, shuffle: true }) }, icon('shuffle'), T`隨機播放`)))),
      present,
      rest.length > 0 && strip(T`繼續聽`, '#/recent', rest.map(a => tile(a, a.at && { id: a.at, title: a.next }))),
      today,
      added.length > 0 && h('section', {}, h('h2', {}, h('a', { href: '#/albums/added' }, T`最近加入`)), mosaic(added)),
      r.people.length + r.most.length > 0 && strip(T`人物`, '#/people', busts([...r.people, ...r.most].slice(0, 24))),
      r.random.length > 0 && strip(T`隨機`, '#/albums', r.random.map(a => tile(a))))])
  },

  /** 從「最近加入」進來的照加入時間排，不動使用者平常選的。 */
  async albums(first) {
    ahead('/api/tags')
    const all = await once('/api/browse/albums')
    return all.length ? albumsPage(all, 'al', T`專輯`, first === 'added' && first, !REMOTE && h('a', { class: 'btn small', href: '#/folders' }, T`資料夾`), shelfTabs('albums')) : [h('div', { class: 'head' }, h('h1', {}, T`專輯`)), noMusic()]
  },

  async works() {
    const all = await once('/api/browse/works'), holder = slot(), count = h('span', { class: 'count' }), kinds = Object.entries(WORK).filter(([k]) => all.some(w => w.kind === k))
    const q = filterBox('woQ', () => draw()), kind = kinds.length > 1 && choice('woK', T`種類`, [['', T`所有種類`], ...kinds], () => draw(), session)
    const sort = choice('workSort', T`排序`, [['added', T`最近加入`], ['title', T`名稱|標題`], ['year', T`年份，新到舊`], ['old', T`年份，舊到新`]], () => draw(), lasting)
    const sorts = { title: byName('title'), year: (a, b) => (b.year || 0) - (a.year || 0), old: (a, b) => (a.year || 9999) - (b.year || 9999) }
    const draw = () => {
      const words = q.value.split(/\s+/).map(fold).filter(Boolean)
      let list = all.filter(w => (!kind || !kind.value || w.kind === kind.value) && words.every(x => (w.fold ??= fold(`${w.title} ${w.year || ''}`)).includes(x)))
      if (sorts[sort.value]) list = [...list].sort(sorts[sort.value])
      count.textContent = list.length.toLocaleString(T.lang); fillIn(holder, list.length ? workGrid(list) : empty(all.length ? T`沒有符合的作品` : T`這裡還沒有作品`))
    }
    draw()
    return [h('div', { class: 'head' }, h('h1', {}, T`專輯`), count, all.length > 0 && h('div', { class: 'tools' }, missingLink(), !REMOTE && [h('a', { class: 'btn small', href: '#/season' }, T`那一季的歌`), h('a', { class: 'btn small', href: '#/quiz' }, T`前奏猜謎`)], q, kind, sort)), shelfTabs('works'), holder]
  },

  missing: () => missingPage(filterBox, choice, session),

  async album(id) {
    ahead('/api/ext/album/' + id)
    const [a, eds] = await Promise.all([get('/api/albums/' + id), get('/api/editions/' + id)]), src = { album: a.id }, many = new Set(a.tracks.map(t => t.disc)).size > 1, named = new Map(eds.discs?.map(d => [d.no, d.name])), parts = new Map(eds.parts?.map(p => [p.no, { ...p, value: named.get(p.no) }])), discs = new Map()
    const ctx = pickList(a.tracks.map(t => t.id)), marks = tagLine('album', a.id)
    let songs = [], taken = []
    // 歌手和專輯的一樣，書架外觀的列裡就不用再寫
    const who = l => l.map(c => c.id + ':' + (c.char_id || '')).sort().join(), head = who(a.artists), same = t => { const l = t.credits.filter(c => c.role === 'artist'); return !l.length || who(l) === head }, each = new Map(eds.each?.map(d => [d.no, d]))
    const themes = [], rows = a.tracks.flatMap((t, i) => { const r = trackRow(t, src, false, { ctx, i, links: !REMOTE, theme: () => ({ list: songs.filter(x => x.id === t.id), link: true, taken: taken.filter(x => x.id === t.id) }) }); themes.push(r); if (same(t)) r.classList.add('same'); if (!many || discs.has(t.disc)) return [r]
      const list = a.tracks.filter(x => x.disc === t.disc), own = named.get(t.disc), x = { no: t.disc, own, name: discName(t.disc, own), ids: list.map(x => x.id), long: T`${list.length} 首・${long(list.reduce((n, x) => n + (x.dur || 0), 0))}`, part: parts.get(t.disc), code: codes(each.get(t.disc)?.catalog), cover: each.get(t.disc)?.cover }
      x.head = discHead(x); discs.set(t.disc, x); return [x.head, r] })
    const lines = h('div', { class: 'rows' }, rows)
    const staff = Object.entries(ROLE).map(([r, n]) => [n, a.people.filter(p => p.role === r)]).filter(x => x[1].length)
    const art = slot('art'), works = slot('works'), facts = slot('issue'), apart = slot('apart'), leaves = slot('booklet'), extra = h('dl', { class: 'staff' }), crew = h('h2', {}, T`製作人員`)
    // 線上的接在標籤寫的後面，同一個職務寫在一起；演奏的人和標籤寫的演出者在中文剛好同字，不是同一種
    const makers = more => {
      const all = staff.map(([n, l]) => [n, [...l]])
      for (const g of more) { const n = label(STAFF, g.role), same = g.role !== 'performer' && all.find(x => x[0] === n); if (same) same[1].push(...g.people); else all.push([n, g.people]) }
      fillIn(extra, all.map(([n, l]) => [h('dt', {}, n), h('dd', {}, names(l))])); crew.hidden = !all.length
    }
    makers([])
    fillIn(art, cover(a, 'l'))
    let had = !!a.cover
    await live('/api/ext/album/' + a.id, v => {
      const r = v.release || {}
      ;[songs, taken] = [v.songs || [], v.taken || []]; themes.forEach(r => r.tell?.())
      fillIn(works, v.works.map(w => h('span', {}, workLink(w), (w.kind || w.year) && h('small', {}, [label(WORK, w.kind), w.year].filter(Boolean).join('　')))))
      const list = [[T`首次發行`, date(r.first)], [T`這個版本`, r.date !== r.first && date(r.date)], [T`種類`, r.types?.map(x => label(KIND, x)).join(T`、`)], [T`廠牌`, !a.label && r.label], [T`品番`, !a.catalog && r.catalog],
        [T`媒體`, r.formats?.map(([f, n]) => n > 1 ? `${n} × ${f}` : f).join(T`、`)], [T`國家`, r.country], [T`條碼`, r.barcode]].filter(x => x[1])
      fillIn(facts, list.length > 0 && section(T`發行`, h('dl', { class: 'staff' }, list.map(([k, x]) => [h('dt', {}, k), h('dd', {}, x)]))))
      makers(v.staff)
      // 標籤沒有寫作曲的，用線上補的；清掉之後要變回空的
      a.tracks.forEach(t => { if (t.credits.some(c => c.role === 'composer')) return; const l = v.made?.[t.id]?.composer, e = lines.querySelector(`[data-track="${t.id}"] .comp`); if (e) fillIn(e, l && found(l)) }); themes.forEach(r => r.linked?.())
      fillIn(apart, !REMOTE && v.differ.length > 0 && h('button', { class: 'btn small', type: 'button', onclick: () => differs(T`和網路寫的不同`, v.differ) }, T`和網路寫的不同　${v.differ.length.toLocaleString(T.lang)}`))
      // 補到封面時換上
      if (!had && !v.busy) get('/api/albums/' + a.id).then(n => { if (n.cover) { had = true; stale(); if (art.isConnected) air.ofPage(n.cover); fillIn(art, cover(n, 'l')) } }).catch(() => {})
    })
    // 有掃圖才出現；硬碟可能在睡，不等它
    get('/api/scans/' + a.id).then(({ n }) => n > 0 && fillIn(leaves, h('button', { class: 'btn small', type: 'button', onclick: async () => (await import('./scans.js')).leaf(a, n) }, T`翻掃圖　${n} 頁`))).catch(() => {})
    return lit(a.cover, [h('div', { class: 'album' },
      h('div', { class: 'side' }, art, playBtns(src, ibtn('more', T`更多`, e => menu(e, [
        [T`下一首播放`, () => act('add', { ...src, next: true })],
        [T`加到佇列`, () => queued(src)],
        ...(hook.more?.(src) || []),
        ...listItems(src, 'album', a.id, marks.fill),
        muteMenu('album', a.id, a.title),
        where({ album: a.id }),
        ...REMOTE ? [] : [[a.jot ? T`改筆記` : T`寫筆記`, () => jot(a)], [T`加到盒子貼紙`, async () => { (await import('./stickers.js')).add(a.id); location.hash = '#/stickers' }], [T`更正專輯`, () => edit('album', a.id, a.title)], [T`更正線上資料`, () => match('album', a.id, a.title, `${a.title} ${a.artist}`)], ...versionMenu(eds, a)]]), { class: 'btn dots' }))),
      h('div', {},
        h('h1', { lang: 'ja', style: wide(a.title) }, a.title),
        h('div', { class: 'sub' }, h('span', { class: 'who', lang: 'ja' }, a.artists.length ? people(a.artists) : a.artist), [a.year, a.label, codes(a.catalog), T`${a.n} 首`, long(a.dur)].filter(Boolean).map(x => h('span', { lang: 'ja' }, String(x)))), h('div', { class: 'versions' }, versions(eds, a.id)), marks, a.jot && h('div', { class: 'jot' }, h('small', {}, T`筆記`), h('p', {}, a.jot)), works,
        h('div', {}, many && jumps([...discs.values()]), lines), crew, extra, leaves, apart, facts))])
  },

  async people() {
    ahead('/api/tags')
    const holder = slot(), count = h('span', { class: 'count' }), q = filterBox('peQ', () => draw())
    const sort = choice('peopleSort', T`排序`, [['n', T`曲數`], ['plays', T`常聽`], ['name', T`名稱`], ['yomi', T`讀音`]], () => redraw(), lasting)
    let role = pref('peopleRole', 'all'), all = []
    const tag = await tagPick('people', 'pe', () => draw())
    const load = async r => { role = r; keep('peopleRole', r); all = await once('/api/browse/people' + (r === 'all' ? '' : '?role=' + r)); if (role === r) await redraw() }
    const redraw = async () => { try { if (sort.value === 'yomi') await readings(all, 'people'); draw() } catch (e) { toast(failure(e)) } }
    const draw = () => {
      const words = q.value.split(/\s+/).map(fold).filter(Boolean)
      let list = words.length ? all.filter(p => words.every(w => (p.fold ??= fold(p.name)).includes(w))) : all
      if (tag) list = list.filter(tag.has)
      if (sort.value !== 'n') list = [...list].sort(sort.value === 'name' ? byName('name') : sort.value === 'yomi' ? byYomi('name') : (a, b) => b.plays - a.plays)
      count.textContent = list.length.toLocaleString(T.lang); fillIn(holder, list.length ? peopleGrid(list) : empty(T`這裡還沒有人`))
    }
    await load(role)
    return [h('div', { class: 'head' }, h('h1', {}, T`人物`), count, h('div', { class: 'tools' }, q, tag?.e, sort)), tabs([['all', T`全部`], ...Object.entries(ROLE), ['char', T`角色`]], role, r => load(r).catch(e => toast(failure(e)))), holder]
  },

  async person(id) {
    ahead('/api/ext/person/' + id)
    const p = await get('/api/people/' + id).then(p => ({ ...p, albums: mains(p.albums), appears: mains(p.appears) })), marks = tagLine('person', id), holder = slot(), roles = Object.entries(ROLE).filter(([r]) => p.roles[r])
    const kept = memo.now
    let role = roles.some(r => r[0] === kept.role) ? kept.role : 'all', asked = 0
    const mate = p.with.length > 0 && choose(T`合作`, [['', T`所有人`], ...p.with.map(x => [String(x.id), `${x.name}　${x.n}`])], p.with.some(x => String(x.id) === kept.mate) ? kept.mate : '', () => draw(role).catch(e => toast(failure(e))))
    const draw = async r => { role = kept.role = r; kept.mate = mate?.value; const n = ++asked, src = { person: p.id, role: role === 'all' ? null : role, with: +mate?.value || undefined }, ids = await get(`/api/ids?person=${p.id}` + (src.role ? '&role=' + role : '') + (src.with ? '&with=' + src.with : '')); if (n === asked) fillIn(holder, trackList(ids, src)) }
    const photo = slot('portrait'), also = slot(), bio = slot('bio'), cast = slot(), ties = slot(), made = slot(), wrote = slot(), played = slot(), born = slot('sub'), best = [...p.albums, ...p.appears].find(a => a.cover)
    // 沒有照片就用代表專輯的封面
    const portrait = x => { const c = x || best?.cover; if (photo.dataset.c !== c) { photo.dataset.c = c || ''; fillIn(photo, c && h('img', { src: `/cover/${c}_l.jpg`, alt: x ? p.name : '', onerror: e => e.target.remove() })) } }
    portrait()
    // 內容沒有變就不重畫，才不會捲到一半跳掉
    let had = ''
    const drawWrote = ids => { if (had === String(ids)) return; had = String(ids); fillIn(wrote, ids.length > 0 && section(T`線上資料寫的曲目`, trackList(ids, { ids }))) }
    fillIn(played, p.characters.length > 0 && section(T`飾演`, names(p.characters)))
    await Promise.all([draw(role), live('/api/ext/person/' + id, v => {
      portrait(v.photo)
      const life = [date(v.begin), date(v.end)]
      fillIn(also, v.aliases?.length > 0 && section(T`別名`, h('div', { lang: 'ja', class: 'names' }, v.aliases.map(a => h('span', {}, a)))))
      fillIn(born, [life[0] && (life[1] ? life.join(T`－`) : life[0]), v.area].filter(Boolean).map(x => h('span', {}, x)))
      prose(bio, v.bio)
      if (v.roles) fillIn(played, acted(v.roles))
      const known = new Set([...p.voices, ...p.characters].map(x => x.id)), fresh = l => (l || []).filter(x => !known.has(x.id))
      const lines = [[T`所屬`, v.groups], [T`成員`, v.members], [T`相關`, v.others]].filter(x => x[1]?.length)
      fillIn(ties, lines.length > 0 && section(T`關係`, h('dl', { class: 'staff' }, lines.map(([n, l]) => [h('dt', {}, n), h('dd', {}, h('div', { class: 'names' }, l.map(x => h('span', { class: x.ended ? 'past' : null }, maybe(x), x.rel && h('small', {}, label(REL, x.rel))))))]))))
      const crew = jobs(v.crew)
      fillIn(made, crew.length > 0 && albumSet(T`製作人員`, crew, l => h('div', { class: 'strip' }, l.slice(0, 24).map(a => card(a))), 24))
      drawWrote(v.songs)
      const parts = fresh(v.voices).filter(x => !v.roles?.some(r => r.char.name === x.name)), actors = fresh(v.cast)
      fillIn(cast, v.works?.length > 0 && section(T`登場作品`, h('div', { class: 'works' }, v.works.map(w => h('span', {}, workLink(w), w.year && h('small', {}, String(w.year)))))),
        actors.length > 0 && section(T`聲優`, names(actors.map(x => x.from ? { ...x, n: x.from } : x))), parts.length > 0 && section(T`其他角色`, names(parts)))
    })])
    const own = () => [...(hook.more?.({ person: p.id }) || []), ...listItems({ person: p.id }, 'person', p.id, marks.fill)]
    return lit(best?.cover, [h('div', { class: 'person' }, photo, h('header', {}, h('h1', { lang: 'ja', style: wide(p.name) }, p.name), born, marks, bio,
      playBtns({ person: p.id }, (!REMOTE || own().length > 0) && ibtn('more', T`更多`, e => menu(e, [...own(), muteMenu('person', p.id, p.name), !REMOTE && [T`更正人物`, () => edit('person', p.id, p.name)], !REMOTE && [T`更正線上資料`, () => match('person', p.id, p.name)]]), { class: 'btn dots' }))),
      p.albums.length > 0 && albumSet(T`專輯`, p.albums),
      p.with.length > 0 && section(T`合作`, h('div', { class: 'bubbles' }, p.with.map(x => h('a', { href: '#/person/' + x.id, 'data-focus': '', 'data-n': String(x.n), title: `${x.name}　${x.n}`, style: `--n:${Math.round(Math.min(190, 78 + Math.sqrt(x.n) * 11))}px` }, h('span', { lang: 'ja' }, x.name))))),
      p.appears.length > 0 && albumSet(T`參與`, p.appears, l => h('div', { class: 'strip' }, l.slice(0, 24).map(a => card(a))), 24), made,
      p.voices.length > 0 && section(T`聲優`, names(p.voices)), played,
      ties, also, cast,
      h('div', { class: 'head tracks' }, h('h2', {}, T`曲目`), roles.length > 1 && tabs([['all', T`全部`, p.n], ...roles.map(([r, n]) => [r, n, p.roles[r]])], role, r => draw(r).catch(e => toast(failure(e)))), mate), holder, wrote)])
  },

  /** 音樂庫裡沒有的製作人員，用來源的編號找。 */
  async crew(id) {
    const p = await get('/api/ext/crew/' + id), all = jobs(p.albums), kept = memo.now, holder = slot(), count = new Map()
    // 音樂庫裡有這個人了，就到他的人物頁
    if (p.person) { location.replace('#/person/' + p.person); return new Promise(() => {}) }
    if (!all.length) return [empty(T`找不到`)]
    all.forEach(a => a.jobs.forEach(j => count.set(j, (count.get(j) || 0) + 1)))
    const draw = j => { kept.job = j; fillIn(holder, albumGrid(j ? all.filter(a => a.jobs.includes(j)) : all, 'year')) }
    draw(count.has(kept.job) ? kept.job : '')
    return lit(all.find(a => a.cover)?.cover, [h('div', { class: 'head' }, h('h1', { lang: 'ja' }, p.name), h('span', { class: 'count' }, all.length.toLocaleString(T.lang))),
      count.size > 1 && tabs([['', T`全部`, all.length], ...[...count].sort((a, b) => b[1] - a[1]).map(([j, n]) => [j, j, n])], kept.job, draw), holder, p.songs.length > 0 && section(T`曲目`, trackList(p.songs, { ids: p.songs }))])
  },

  async work(key) {
    key = decodeURIComponent(key)
    const holder = slot(), intro = slot('bio'), cast = slot(), title = h('h1', { lang: 'ja' }), facts = slot('sub'), src = { work: key }, songs = get('/api/ids?work=' + encodeURIComponent(key)), gaps = missingIn(key)
    let n = -1, w0, themes = new Map()
    const w = await live('/api/ext/work/' + encodeURIComponent(key), v => {
      themes = new Map(v.songs?.map(x => [x.id, x]))
      gaps.kind(v.kind); title.textContent = v.title; facts.textContent = [label(WORK, v.kind || ''), v.year].filter(Boolean).join('　'); prose(intro, v.intro)
      if (n !== v.albums.length) { n = v.albums.length; w0 = v.albums.find(a => a.cover); fillIn(holder, n > 0 && albumGrid(mains(v.albums), 'old')) }
      fillIn(cast, v.series.length > 0 && section(T`系列`, h('div', { class: 'works' }, v.series.map(w => h('span', {}, workLink(w), h('small', {}, [label(SERIES, w.rel), w.year].filter(Boolean).join('　')))))),
        v.cast.length > 0 && section(T`角色與聲優`, h('dl', { class: 'staff cast' }, v.cast.map(c => [h('dt', {}, maybe(c.char)), h('dd', {}, names(c.cv))]))))
    })
    if (n < 0) { await new Promise(r => setTimeout(r, 800)); if (n < 0 && !w.tags.length) return [empty(T`找不到`)] }
    const ids = await songs
    return lit(w0?.cover, [h('div', { class: 'work' }, title, facts, intro, ids.length > 0 && playBtns(src, ibtn('more', T`更多`, e => menu(e, workMenu(src).slice(2).filter(x => x && x[0] !== T`開始電台`)), { class: 'btn dots' })), holder, gaps, cast, ids.length > 0 && section(T`曲目`, trackList(ids, src, { theme: id => ({ list: themes.has(id) ? [themes.get(id)] : [] }) })))])
  },

  tracks: () => list(T`曲目`, 'all', noMusic), liked: () => list(T`最愛`, 'liked', () => empty(T`還沒有最愛的曲目`)), recent: () => list(T`最近播放`, 'recent', () => empty(T`還沒有播放紀錄`), h('div', { class: 'tools' }, h('a', { class: 'btn small', href: '#/stats' }, T`聽歌統計`))),

  async search(q) {
    q = decodeURIComponent(q || '')
    const [r, heard] = await Promise.all([get('/api/search?q=' + encodeURIComponent(q)), say.listen(q)]), said = say.banner(heard), ids = r.tracks.map(t => t.id), ctx = pickList(ids)
    const full = r.albums.length >= 24; r.albums = mains(r.albums)
    const more = r.crew || []
    if (!r.people.length && !more.length && !r.albums.length && !r.tracks.length && !r.works.length) return [said || empty(T`找不到「${q}」`)]
    return [h('h1', { class: 'sr' }, T`搜尋「${q}」`), h('div', { class: 'found' }, heard?.first !== false && said, r.people.length + more.length > 0 && section(T`人物`, h('div', { class: 'strip' }, busts(r.people), more.map(p => h('a', { class: 'bust', href: '#/crew/' + p.ref, 'data-focus': '', title: `${p.name}　MusicBrainz` }, face(p), h('span', { lang: 'ja' }, p.name))))), r.works.length > 0 && section(T`作品`, h('div', { class: 'strip' }, r.works.map(workCard))),
      r.albums.length > 0 && section(T`專輯`, h('div', { class: 'strip' }, r.albums.map(a => tile(a))), full && allOf('#/albums', 'alQ', q)),
      r.tracks.length > 0 && section(T`曲目`, h('div', { class: 'rows' }, r.tracks.map((t, i) => trackRow(t, { ids }, true, { ctx, i }))), r.tracks.length >= 60 && allOf('#/tracks', 'trallQ', q)), heard?.first === false && said)]
  },

  async settings(at) {
    if (REMOTE) return [h('div', { class: 'head' }, h('h1', {}, T`設定`)), h('div', { class: 'form' }, [...shelf.lookPick(), density(), ['語言', language()]].map(([name, box]) => [h('b', {}, T(name)), box]))]
    return settings(at, async () => {
      const [phones, alarm, gone] = await Promise.all([import('./phone-settings.js'), import('./alarm.js').then(m => m.row()), get('/api/likes/lost')]), [s, x, r, l, k, p, w, b, q, o] = await Promise.all([get('/api/settings'), get('/api/ext'), get('/api/remote'), get('/api/loudness'), get('/api/desk'), get('/api/power'), get('/api/welcome'), get('/api/library'), get('/api/eq'), get('/api/outputs')]), on = { s, x, r, l, k, p, w, b, q, o, phones, alarm, gone, reload: () => dispatchEvent(new Event('rondo:reload')) }
      const rows = SETTINGS.flatMap(x => typeof x === 'function' ? x() : [[x[0], x[1](on)]]).filter(row => row[1])
      return Object.assign(rows, { far: o.devices.find(d => d.far && d.name === o.device)?.description })
    })
  },

  eq: eqPage, ...listPages, rule: rulePage, import: importPage, stats: statsPage, edits: editsPage, backup: backupPage, muted: async () => (await import('./tidy.js')).mutedPage(),

  async sources() {
    const out = (href, ...t) => href ? h('a', { href, target: '_blank', rel: 'noreferrer' }, t) : h('span', {}, t), body = h('tbody')
    const SITES = [['MusicBrainz', 'https://musicbrainz.org/', T`人物、專輯、作詞、作曲、編曲`, 'CC0 1.0', 'https://creativecommons.org/publicdomain/zero/1.0/'], ['Cover Art Archive', 'https://coverartarchive.org/', T`封面`, T`各圖著作權人`, null], ['Wikidata', 'https://www.wikidata.org/', T`人物、作品`, 'CC0 1.0', 'https://creativecommons.org/publicdomain/zero/1.0/'],
      ['Wikipedia', 'https://www.wikipedia.org/', T`簡介`, 'CC BY-SA 4.0', 'https://creativecommons.org/licenses/by-sa/4.0/'], ['Wikimedia Commons', 'https://commons.wikimedia.org/', T`照片`, T`各圖授權`, null], ['LRCLIB', 'https://lrclib.net/', T`歌詞`, T`各歌詞著作權人`, null], ['AniList', 'https://anilist.co/', T`動畫、角色`, 'AniList', null],
      ['Bangumi', 'https://bgm.tv/', T`作品與人物的介紹（簡體轉成繁體）`, 'CC BY-SA 3.0', 'https://creativecommons.org/licenses/by-sa/3.0/'], ['Bangumi', 'https://bgm.tv/', T`封面`, T`各圖著作權人`, null], ['Bangumi Archive', 'https://github.com/bangumi/Archive', T`角色、聲優與主題歌（下載過才用）`, 'CC BY-SA 3.0', 'https://creativecommons.org/licenses/by-sa/3.0/']]
    let at = 0
    const more = h('button', { class: 'btn', type: 'button', onclick: () => load() }, T`更多|再列一些`)
    const load = async () => {
      const r = await get('/api/ext/sources?limit=100&offset=' + at); at += r.length; more.hidden = r.length < 100
      const from = b => b.site === 'Bangumi' ? ['Bangumi', '3.0'] : [`Wikipedia ${LANGS[b.lang] || T`中文`}`, '4.0']
      body.append(...r.map(x => h('tr', {}, h('td', { class: 'who' }, x.work ? workLink({ key: x.work, title: x.name }) : plink(x.id, x.name)),
        h('td', {}, x.bio && [out(x.bio.url, x.bio.title), h('small', {}, from(x.bio)[0]), out(`https://creativecommons.org/licenses/by-sa/${from(x.bio)[1]}/`, 'CC BY-SA ' + from(x.bio)[1])]),
        h('td', {}, x.photo && [out(x.photo.url, x.photo.file), h('small', {}, x.photo.author || ''), out(x.photo.license_url, x.photo.license)]))))
    }
    await load()
    return [h('div', { class: 'head' }, h('h1', {}, T`資料來源與授權`)), h('table', { class: 'credits' }, h('tbody', {}, SITES.map(([n, u, what, l, lu]) => h('tr', {}, h('td', {}, out(u, n)), h('td', {}, what), h('td', {}, out(lu, l)))))),
      at > 0 && [h('table', { class: 'credits' }, h('thead', {}, h('tr', {}, h('th', {}, T`人物、作品`), h('th', {}, T`簡介`), h('th', {}, T`照片`))), body), more]]
  },
}
for (const k in INSIDE) pages[k] = inside(k, pages[k])

const bar = (t, a, b) => h('div', { class: 'meter' }, h('span', {}, t), h('meter', { min: 0, max: b || 1, value: a, 'aria-label': t }), h('span', {}, `${a.toLocaleString(T.lang)} / ${b.toLocaleString(T.lang)}`))
/** 下載過的角色、聲優與主題歌：原聲、重製版、AniList 只列前 25 個以外的角色。 */
function castRow(c) {
  const box = h('div', { class: 'one' }), at = d => new Date(d + 'T00:00').toLocaleDateString(T.lang)
  const go = async (what, now) => { if (await post('/api/ext', { cast: what })) draw({ ...c, error: null, ...now }) }
  const draw = v => {
    c = v
    const mb = n => `${Math.round(n / 1e6).toLocaleString(T.lang)} MB`
    fillIn(box, h('span', {}, T`離線的角色與主題歌`), v.on ? [h('span', {}, v.total && v.done >= v.total ? T`整理中` : v.total ? T`下載中 ${mb(v.done)} / ${mb(v.total)}` : T`下載中`), h('button', { class: 'btn small', type: 'button', onclick: () => go('stop') }, T`取消`)]
      : [v.works != null && h('span', {}, T`${v.works.toLocaleString(T.lang)} 部動畫，${v.at ? at(v.at) : ''} 的資料`),
        h('button', { class: 'btn small', type: 'button', onclick: () => sure(T`下載角色與主題歌`, T`從 Bangumi 官方每週的匯出下載，約 500 MB，整理後約 25 MB。只補沒有的，不改你改過的。`, T`下載`, () => go('get', { on: true, done: 0, total: 0 })) }, v.works == null ? T`下載` : v.songs == null ? T`補上主題歌` : T`更新`),
        (v.works ?? v.songs) != null && h('button', { class: 'btn small', type: 'button', onclick: () => sure(T`清掉離線的角色與主題歌`, T`從它補上的角色、聲優與主題歌不再顯示，可以再下載。`, T`清掉`, () => go('clear', { works: null, songs: null })) }, T`清掉`),
        v.error && h('div', { class: 'line bad' }, T`無法下載：${T.said(v.error)}`)])
    if (v.on) setTimeout(async () => { if (box.isConnected) try { draw((await get('/api/ext')).cast) } catch { draw(c) } }, 1000)
  }
  draw(c); return box
}
/** 曲目與佇列的疏密。 */
function density() {
  const html = document.documentElement, box = tabs([['', T`標準`], ['tight', T`緊湊`]], html.dataset.rows || '', v => { keep('rows', v); if (v) html.dataset.rows = v; else delete html.dataset.rows })
  box.setAttribute('role', 'group'); box.setAttribute('aria-label', T`清單間距`)
  return ['清單間距', box]
}
/** 各用自己的寫法，看不懂現在的介面也找得到。 */
const LANGUAGES = [['zh-Hant', '繁體中文'], ['zh-Hans', '简体中文'], ['ja', '日本語'], ['en', 'English']]
/** 介面的語言。選了馬上換，不重新載入，手機上正在播的不會斷。 */
function language() {
  const box = pickOne(T`語言`, LANGUAGES, document.documentElement.lang, async to => {
    try { await T.use(to) } catch (e) { toast(failure(e)); return false }
    return REMOTE || post('/api/window', { lang: document.documentElement.lang }) // 很快換兩次時，留最後選的
  })
  // 整頁重畫後，焦點靠這個名稱找回來
  box.querySelectorAll('button').forEach((b, i) => { b.lang = LANGUAGES[i][0]; b.setAttribute('aria-label', b.textContent) })
  return box
}
/** 設定的每一列：[名稱, 產生右邊的控制項]。`s` 設定、`x` 線上資料、`r` 手機遙控、`l` 音量平衡、`k` 系統匣的狀態，`q` 等化器的狀態，`p` 睡眠與開機啟動，`w` 能不能用系統的資料夾視窗，`b` 音樂庫有沒有跟上硬碟與備份，`o` 輸出裝置與網路播放機，`phones` 手機播放的控制項，`reload` 重畫這一頁。
 *  新功能在這裡加一項；沒有控制項時不顯示那一列。 */
const SETTINGS = [
  ['不見的檔案', ({ b }) => b.held > 0 && h('div', { class: 'one bad' }, h('span', {}, T`${b.held.toLocaleString(T.lang)} 首`), h('button', { class: 'btn small', type: 'button', onclick: () => sure(T`從音樂庫移除`, T`${b.held.toLocaleString(T.lang)} 首`, T`移除`, () => post('/api/scan', { remove: true })) }, T`從音樂庫移除`))],
  ['音樂資料夾', ({ s, w, b, reload }) => {
    const add = h('button', { class: 'btn small', disabled: true }, T`加入`), input = h('input', { type: 'text', 'aria-label': T`資料夾路徑`, spellcheck: 'false', oninput: () => { add.disabled = !clean(input.value) } })
    const save = async folders => { if (await post('/api/folders', { folders })) reload() }
    return h('div', {}, h('ul', {}, s.folders.map(f => h('li', {}, h('span', {}, f), b.away.includes(f) && [h('small', { class: 'bad' }, T`連不到這個資料夾`), h('button', { class: 'btn small', type: 'button', 'aria-label': T`更改位置 ${f}`, onclick: () => moveFolder(f, w.pick, reload) }, T`更改位置`)], ibtn('x', T`移除 ${f}`, () => sure(T`移除音樂資料夾`, f, T`移除`, () => save(s.folders.filter(x => x !== f))))))),
      h('form', { onsubmit: e => { e.preventDefault(); const v = clean(input.value); if (v) save([...s.folders, v]) } }, input, w.pick && pickBtn(p => save([...s.folders, p])), add))
  }],
  ['收錄的音樂', ({ s }) => h('div', { class: 'one' }, h('span', {}, T`${s.albums.toLocaleString(T.lang)} 張專輯　${s.tracks.toLocaleString(T.lang)} 首　${s.people.toLocaleString(T.lang)} 人`), h('button', { class: 'btn small', type: 'button', onclick: () => post('/api/scan') }, T`重新掃描`), h('a', { class: 'btn small', href: '#/tidy' }, T`整理`))],
  ['更正過的資料', () => h('div', {}, h('a', { class: 'btn small', href: '#/edits', 'aria-label': T`查看更正過的資料` }, T`查看`))],
  ['輸出裝置', ({ s, o, reload }) => {
    const list = [...devices(s.devices), ...o.devices.filter(d => d.far).map(d => [d.name, d.description])]
    if (!list.some(d => d[0] === s.device)) list.unshift([s.device, s.device === 'auto' ? T`系統預設` : T`找不到選擇的裝置`])
    const dev = choose(T`輸出裝置`, list, s.device, async () => { await act('output', { device: dev.value }); reload() })
    return dev
  }],
  ['網路播放機', players],
  ['輸出模式', ({ s, reload }) => pickOne(T`輸出模式`, [[false, T`共用`], [true, T`獨占`]], !!s.exclusive, async on => { const r = await act('output', { exclusive: on }); if (MAC && r) reload(); return r })],
  // Mac 共用時由系統換算，選了也沒有作用
  ['重新取樣', ({ s }) => (!MAC || s.exclusive) && pickOne(T`重新取樣`, [[false, T`標準`], [true, T`精細`]], !!s.fine, on => act('output', { fine: on }))],
  ['記住音量', ({ s }) => h('label', {}, h('input', { type: 'checkbox', checked: s.each, 'aria-label': T`各輸出裝置記住自己的音量`, onchange: tick(on => act('output', { each: on })) }), T`各輸出裝置記住自己的音量`)],
  ['固定音量', ({ s, reload }) => {
    const box = h('input', { type: 'checkbox', checked: s.fixed, 'aria-label': T`這個裝置固定在 100%`, onchange: async () => {
      if (!box.checked) { await act('output', { fixed: false }); return reload() }
      box.checked = false
      const d = dialog(T`固定在 100%`, h('p', {}, T`音量會馬上變成 100%。請先把擴大機或耳機的旋鈕轉小。`), h('footer', {}, h('button', { class: 'btn main', type: 'button', onclick: async () => { d.close(); await act('output', { fixed: true }); reload() } }, T`固定在 100%`)))
    } })
    return h('label', {}, box, T`這個裝置固定在 100%，由擴大機調音量`)
  }],
  ['音量平衡', ({ l }) => leveling(l)],
  ['等化器', ({ q }) => {
    const m = q.devices[q.device] || {}, set = q.sets.find(x => x.id === m.set)
    return h('div', { class: 'one' }, set ? [h('label', {}, h('input', { type: 'checkbox', checked: !!m.on, 'aria-label': T`等化器`, onchange: tick(on => post('/api/eq', { use: set.id, on })) })), h('span', {}, set.name)] : h('span', {}, T`關閉|不用`), h('a', { class: 'btn small', href: '#/eq', 'aria-label': T`調整等化器` }, T`調整`))
  }],
  ['耳機模擬喇叭', ({ q, reload }) => speakers(q, reload)],
  ['佇列播完後自動接電台', () => h('label', {}, h('input', { type: 'checkbox', checked: !!state.auto, 'aria-label': T`佇列播完後自動接電台`, onchange: tick(on => act('auto', { on })) }))],
  ['電台不播的', () => h('div', {}, h('a', { class: 'btn small', href: '#/muted', 'aria-label': T`查看電台不播的` }, T`查看`))],
  ['找不到檔案的最愛', ({ gone }) => gone.length > 0 && h('div', { class: 'one' }, h('span', {}, T`${gone.length.toLocaleString(T.lang)} 首`), h('button', { class: 'btn small', type: 'button', 'aria-label': T`查看找不到檔案的最愛`, onclick: () => dialog(T`找不到檔案的最愛`, h('p', { class: 'line' }, T`檔案放回原來的位置，重新掃描後就會回來。`), h('div', { class: 'picks' }, gone.slice(0, 1000).map(x => h('div', { class: 'gone' }, h('b', { lang: 'ja' }, x.title), h('small', { lang: 'ja' }, [x.artist, x.path].filter(Boolean).join('　')))))) }, T`查看`))],
  ['早上自動放歌', ({ alarm }) => alarm],
  ['讓手機連線', ({ r, reload }) => h('div', {}, h('label', {}, h('input', { type: 'checkbox', checked: r.on, 'aria-label': T`讓手機連線`, onchange: async e => { await post('/api/remote', { on: e.target.checked }); reload() } })), r.error && h('div', { class: 'line bad' }, T`無法開啟：${T.said(r.error)}`))],
  ['已配對的手機', ({ r, phones, reload }) => (r.on || r.phones.length > 0) && h('div', {}, r.phones.length > 0 && h('ul', { class: 'phones' }, r.phones.map(p => h('li', {}, h('span', {}, p.name, h('small', {}, T`上次連線 ${new Date(p.seen * 1000).toLocaleDateString(T.lang)}`)),
    ibtn('x', T`解除配對 ${p.name}`, () => sure(T`解除配對`, p.name, T`解除配對`, async () => { await post('/api/remote/revoke', { id: p.id }); reload() })), r.on && h('div', { class: 'one' }, phones.allow(p, reload))))),
    r.port > 0 && h('div', { class: 'one' }, h('button', { class: 'btn small', type: 'button', onclick: () => pairing(reload) }, T`配對手機`), h('button', { class: 'btn small', type: 'button', onclick: () => pairing(reload, true) }, T`配對螢幕`)), r.on && phones.port(r, reload))],
  ['點歌', ({ r, reload }) => r.port > 0 && h('div', {}, h('div', { class: 'one' }, h('button', { class: 'btn small', type: 'button', onclick: () => pairing(reload, 'party') }, r.party ? T`顯示點歌的 QR code` : T`開始點歌`),
    r.party && h('button', { class: 'btn small', type: 'button', onclick: async () => { if (await post('/api/remote/party', { on: false })) { toast(T`已全部收回`); reload() } } }, T`全部收回`)),
    h('div', { class: 'line' }, r.party ? T`開放中，${r.guests} 人加入` : T`朋友掃 QR code 就能加歌，不能刪歌、換歌、調音量`))],
  ['在外面聽（Tailscale）', ({ r, phones, reload }) => r.on && phones.host(r, reload, () => pairing(reload))],
  ['不讓電腦自動睡眠', ({ p, phones }) => phones.power(p, 'awake', T`不讓電腦自動睡眠`)],
  ['開機後在背景啟動', ({ p, phones }) => p.startup != null && phones.power(p, 'startup', T`開機後在背景啟動`)],
  ['線上資料', ({ x, reload }) => h('div', {}, h('label', {}, h('input', { type: 'checkbox', checked: x.on, 'aria-label': T`線上資料`, onchange: async e => { await post('/api/ext', { on: e.target.checked }); reload() } })),
        x.on && [bar(T`專輯`, x.albums_done, x.albums), bar(T`人物`, x.people_done, x.people), h('label', {}, h('input', { type: 'checkbox', checked: x.bangumi, 'aria-label': T`用 Bangumi 補上介紹與封面`, onchange: async e => {
          const use = async on => { await post('/api/ext', { bangumi: on }); stale(); reload() }
          if (e.target.checked) return use(true)
          e.target.checked = true; sure(T`不用 Bangumi`, T`從它來的介紹與封面會一次清掉`, T`清掉`, () => use(false))
        } }), T`用 Bangumi 補上介紹與封面`), x.bangumi && castRow(x.cast), h('label', {}, h('input', { type: 'checkbox', checked: x.credits, 'aria-label': T`用 MusicBrainz 補上作詞、作曲、編曲`, onchange: async e => {
          const use = async on => { await post('/api/ext', { credits: on }); stale(); reload() }
          if (e.target.checked) return use(true)
          e.target.checked = true; sure(T`不補作詞、作曲、編曲`, T`從 MusicBrainz 補上的會一次清掉`, T`清掉`, () => use(false))
        } }), T`用 MusicBrainz 補上作詞、作曲、編曲`)], h('a', { class: 'btn small', href: '#/sources' }, T`資料來源與授權`))],
  ['更新', updateRow],
  shelf.lookPick, // 風格與背景兩列
  () => [density()],
  ['語言', language],
  ['關閉視窗後繼續播放', ({ k }) => MAC && k.available && h('label', {}, h('input', { type: 'checkbox', checked: k.tray, 'aria-label': T`關閉視窗後繼續播放`, onchange: tick(on => post('/api/desk', { tray: on })) }))],
  ['關閉視窗後留在系統匣', ({ k }) => !MAC && k.available && h('label', {}, h('input', { type: 'checkbox', checked: k.tray, 'aria-label': T`關閉視窗後留在系統匣`, onchange: tick(on => post('/api/desk', { tray: on })) }))],
  ['鍵盤快速鍵', ({ k, reload }) => h('div', {}, h('button', { class: 'btn small', type: 'button', 'aria-label': T`查看鍵盤快速鍵`, onclick: () => dispatchEvent(new Event('rondo:keys')) }, T`查看`),
    k.hot && [h('label', {}, h('input', { type: 'checkbox', checked: k.keys, 'aria-label': T`在其他程式中也能用`, onchange: async e => { await post('/api/desk', { keys: e.target.checked }); reload() } }), T`在其他程式中也能用`), k.taken.map(t => h('div', { class: 'line bad' }, T`${T.said(t)} 已被其他程式使用`))])],
  ['問題報告', () => h('div', { class: 'one' }, h('button', { class: 'btn small', type: 'button', 'aria-label': T`查看問題報告`, onclick: () => report() }, T`查看`), h('button', { class: 'btn small', type: 'button', onclick: () => report('play') }, T`播放體檢`))],
]

const LEVELS = T.words([['off', '關閉|不用'], ['auto', '自動'], ['track', '每首一樣大聲'], ['album', '每張專輯一樣大聲']])
/** 音量平衡的模式與背景分析的進度；分析時由伺服器推送。 */
function leveling(first) {
  let paused = first.paused
  const mode = pickOne(T`音量平衡`, LEVELS, first.mode, m => post('/api/loudness', { mode: m }))
  const pause = h('button', { class: 'btn small', type: 'button', onclick: () => post('/api/loudness', { paused: !paused }) }), box = h('div')
  const draw = m => {
    paused = m.paused; mode.value = m.mode; pause.textContent = paused ? T`繼續分析` : T`暫停分析`
    if (m.mode === 'off' || !m.total) return box.replaceChildren()
    const rest = [bar(T`分析`, m.done, m.total), m.failed > 0 && h('div', { class: 'line' }, T`${m.failed.toLocaleString(T.lang)} 首無法分析`)].filter(Boolean)
    // 按鈕留在原地，更新進度時不會失去焦點
    if (!pause.parentNode) box.replaceChildren(h('div'), pause)
    box.firstChild.replaceChildren(...rest); pause.hidden = m.done >= m.total
  }
  draw(first); whenLoud(draw)
  return h('div', {}, mode, box)
}

/** 配對畫面：每個位址一個 QR code，配對成功或關掉就作廢。`screen` 是只顯示正在播的，從一開始就不能操作；'party' 是點歌的，很多人都能掃，關掉畫面也還能用，按「全部收回」才作廢。 */
async function pairing(done, screen = false) {
  const party = screen === 'party', box = h('div', { class: 'invite' }), d = dialog(party ? T`點歌` : screen ? T`配對螢幕` : T`配對手機`, box)
  let which = 0, timer
  const load = async () => {
    const r = await fetch(party ? '/api/remote/party' : '/api/remote/invite', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(party ? { on: true } : { screen }) }), v = await r.json()
    if (!r.ok) return void toast(T.said(v.error))
    if (!d.isConnected) return
    if (!v.links.length) return box.replaceChildren(empty(T`沒有可用的網路`))
    const draw = () => {
      const l = v.links[Math.min(which, v.links.length - 1)], s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'), p = document.createElementNS(s.namespaceURI, 'path')
      s.setAttribute('viewBox', `-3 -3 ${l.qr.size + 6} ${l.qr.size + 6}`); s.setAttribute('role', 'img'); s.setAttribute('aria-label', 'QR code'); s.setAttribute('shape-rendering', 'crispEdges'); p.setAttribute('d', l.qr.d); s.append(p)
      box.replaceChildren(...[v.links.length > 1 && tabs(v.links.map((x, i) => [i, `${T.said(x.kind)} ${new URL(x.url).hostname}`]), which, i => { which = i; draw() }), s, h('div', { class: 'url' }, l.url), h('div', { class: 'code' }, v.code.replace(/(.{4})/, '$1 '))].filter(Boolean))
    }
    draw(); if (!party) timer = setTimeout(() => load().catch(e => toast(failure(e))), (v.seconds - 3) * 1000)
  }
  if (party) d.addEventListener('close', done)
  else {
    whenPaired(() => { d.close(); done() })
    d.addEventListener('close', () => { clearTimeout(timer); whenPaired(() => {}); post('/api/remote/cancel') })
  }
  await load().catch(e => toast(failure(e)))
}

async function list(title, kind, none, tools) {
  const holder = slot(), acts = slot(), count = h('span', { class: 'count' }), q = filterBox('tr' + kind + 'Q', () => draw().catch(e => toast(failure(e)))); let turn = 0
  const opts = [['', { all: T`名稱|標題`, liked: T`最近加入最愛`, recent: T`最近播放` }[kind]], ['album', T`專輯|一張`], ['artist', T`演出者`], kind !== 'all' && ['title', T`名稱|標題`], ['added-', T`最近加入音樂庫`], ['plays-', T`常聽`], ['year-', T`年份，新到舊`], ['dur', T`長度`]].filter(Boolean)
  const sort = choice('tr' + kind + 'Sort', T`排序`, opts, () => draw().catch(e => toast(failure(e))), lasting)
  // 播放時把同樣的條件交給伺服器，順序就和畫面一樣
  const draw = async () => {
    const n = ++turn, src = { kind }, v = sort.value, words = q.value.trim()
    if (words) src.q = words
    if (v) src.sort = v.replace('-', '')
    if (v.endsWith('-')) src.desc = '1'
    const url = '/api/ids?' + new URLSearchParams(src), ids = await (kind === 'all' && !words ? once(url) : get(url)); if (n !== turn) return
    count.textContent = ids.length.toLocaleString(T.lang); fillIn(acts, ids.length > 0 && playBtns(src)); fillIn(holder, ids.length ? trackList(ids, src) : words ? empty(T`沒有符合的曲目`) : none()); if (holder.isConnected) settle()
    return ids.length
  }
  if (!await draw() && !q.value.trim()) return [h('div', { class: 'head' }, h('h1', {}, title)), none()]
  return [h('div', { class: 'head' }, h('h1', {}, title), count, h('div', { class: 'tools' }, q, sort, tools)), acts, holder]
}
