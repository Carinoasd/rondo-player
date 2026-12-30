// 大螢幕「正在播」：放在音響旁邊的 iPad、舊手機、電視，只顯示電腦正在播的。能不能操作由 remote.rs 決定，這裡沒有任何操作。
// 自己一個檔案，不接其他畫面：舊的 iPad（iPadOS 15）要能跑，又要連開好幾天。
import * as air from './air.js'

const html = document.documentElement, stage = document.getElementById('stage'), set = document.getElementById('set')
const h = (tag, cls, ...kids) => { const e = document.createElement(tag); if (cls) e.className = cls; e.append(...kids.filter(k => k != null && k !== false)); return e }
const time = s => { s = Math.max(0, Math.floor(s || 0)); const m = Math.floor(s / 60), p = n => String(n).padStart(2, '0'); return m > 59 ? `${Math.floor(m / 60)}:${p(m % 60)}:${p(s % 60)}` : `${m}:${p(s % 60)}` }
const wait = ms => new Promise(r => setTimeout(r, ms)), get = async url => { const r = await fetch(url); if (!r.ok) throw Error(r.status); return r.json() }
const ROLE = T.words({ composer: '作曲', lyricist: '作詞', arranger: '編曲' }), USE = T.words({ 0: '片頭曲', 1: '片尾曲', 2: '插入歌' })
/** 暫停、連不上電腦多久之後改成顯示時間（毫秒）。 */
const REST = 600000, GONE = 20000

let state = {}, at = 0, song = '', more = {}, el = null, turn = 0, line = -1, idle = null
let quiet = performance.now(), lost = performance.now()
const pos = () => { const p = (state.pos || 0) + (state.playing ? (performance.now() - at) / 1000 : 0); return state.dur ? Math.min(p, state.dur) : p }

// ---------- 換畫面 ----------
/** 新的疊上去淡入，舊的淡出後拿掉；畫面上最多只留一小段時間的兩層。 */
function show(e) {
  const old = [...stage.children]
  stage.append(e); e.getBoundingClientRect(); e.classList.add('in')
  for (const o of old) { o.classList.remove('in'); setTimeout(() => o.remove(), 1000) }
}
/** 封面先抓好再換，不會先看到空的；太慢就不等。 */
function picture(name) {
  const e = h('img', 'cover'); e.alt = ''
  const ready = new Promise(ok => { e.onload = () => ok(true); e.onerror = () => ok(false) }); e.src = `/cover/${name}_l.jpg`
  return [e, ready]
}
async function load(t) {
  const part = async (k, url) => { try { more[k] = await get(url) } catch { /* 查不到就不顯示；一分鐘後會再問 */ } }, mine = more
  await Promise.all([part('words', '/api/ext/lyrics/' + t.id), part('song', '/api/ext/song/' + t.id), part('album', '/api/ext/album/' + t.album_id)].map(p => p.then(() => mine === more && drawn(mine))))
}
/** 晚到或改過的：文字直接換，歌詞變了才整個重畫。 */
function drawn(m) { if (!el || el.more !== m) return; if (el.words !== key(m.words)) scene(state.track, el.art); else { el.shift = m.words?.shift || 0; line = -2; about() } }
const key = w => JSON.stringify([w?.lines, w?.plain])
async function change(t) {
  const n = ++turn
  el = null; more = {}; line = -1
  if (!t) return rest()
  const [art, ready] = t.cover ? picture(t.cover) : [null, false], loading = load(t)
  const [good] = await Promise.all([Promise.race([ready, wait(2500).then(() => true)]), Promise.race([loading, wait(700)])])
  if (n === turn) { idle = null; scene(t, good ? art : null) }
}

// ---------- 一首歌 ----------
/** 歌詞裡的空格是換氣的地方：放不下時先從那裡換行，不把一個詞切成兩半。 */
const phrases = s => s.split(/[ \u3000]+/).flatMap((x, i) => i ? [' ', h('span', '', x)] : [h('span', '', x)])
function scene(t, art) {
  const w = more.words || {}, roll = h('div', 'roll'), e = { t, art, more, words: key(w), shift: w.shift || 0, roll, lines: w.lines || null }
  e.title = h('h1', t.title.length > 34 ? 'long' : t.title.length > 16 ? 'mid' : '', t.title); e.title.lang = 'ja'
  e.sub = h('div', 'sub'); e.a = h('span'); e.b = h('span'); e.bar = h('i')
  if (e.lines) roll.append(...e.lines.map(([, x, ...subs]) => h('p', '', ...phrases(x || '♪'), ...subs.map(s => h('small', '', s)))))
  else if (w.plain) roll.append(h('p', 'plain', w.plain))
  roll.lang = 'ja'; e.box = h('div', 'words', roll)
  const none = h('div', 'cover none', '♪'), wash = t.cover && h('img', 'wash'); if (wash) { wash.alt = ''; wash.src = `/cover/${t.cover}_s.jpg` }
  // 同一張封面在淡出的那一層也還在用，所以另外放一張；檔案已經有了，不會再抓
  const pic = art ? (art.parentNode ? art.cloneNode() : art) : none
  if (art) pic.onerror = () => pic.replaceWith(none)
  e.root = h('section', 'scene' + (roll.childNodes.length ? '' : ' silent'), wash, h('div', 'art', pic), h('div', 'about', e.title, e.sub, h('div', 'at', e.a, h('div', 'bar', e.bar), e.b)), e.box)
  el = e; line = -1; about(); show(e.root); tick()
}
/** 演出者、專輯、作品、作者。標籤沒有寫的作者用線上補的，和播放畫面一樣。 */
function about() {
  const t = el.t, credits = t.credits || [], of = r => credits.filter(c => c.role === r).map(c => c.name)
  const themes = (more.album?.songs || []).filter(x => x.id === t.id), works = themes.length ? themes.map(x => [x.title, x.uses.map(u => USE[u]).join(T`、`)]) : (more.album?.works || []).map(x => [x.title])
  const staff = ['composer', 'lyricist', 'arranger'].map(r => [r, of(r).length ? of(r) : (more.song?.fill || []).filter(x => x.role === r).flatMap(x => x.people.map(p => p.name))]).filter(x => x[1].length)
  const ja = e => { e.lang = 'ja'; return e }
  const kids = [ja(h('div', 'who', of('artist').join(T`、`) || t.artist || '')), ja(h('div', 'album', t.album || '')),
    works.length > 0 && h('div', 'works', ...works.slice(0, 2).map(([name, use]) => h('div', '', ja(h('span', '', name)), use && h('small', '', use)))),
    staff.length > 0 && h('dl', '', ...staff.map(([r, l]) => h('div', '', h('dt', '', ROLE[r]), ja(h('dd', '', l.join(T`、`))))))].filter(Boolean)
  const next = h('div', '', ...kids)
  if (next.innerHTML !== el.sub.innerHTML) el.sub.replaceChildren(...kids)
}
const say = (e, t) => { if (e.textContent !== t) e.textContent = t }
/** 每秒四次；只改真的有變的。 */
function tick() {
  if (!el) return
  const now = pos(), dur = state.dur || el.t.dur || 0
  say(el.a, time(now)); say(el.b, time(dur))
  const wide = (dur ? now / dur * 100 : 0).toFixed(1); if (el.wide !== wide) { el.wide = wide; el.bar.style.transform = `translateX(${wide - 100}%)` }
  if (!el.lines) {
    // 沒有時間的歌詞照進度慢慢往上
    const far = el.roll.offsetHeight - el.box.clientHeight
    if (el.words !== key() && far > 0 && line !== Math.round(now)) { line = Math.round(now); el.roll.style.transform = `translate3d(0,${-Math.round(far * (dur ? now / dur : 0))}px,0)` }
    return
  }
  let i = -1; while (i + 1 < el.lines.length && el.lines[i + 1][0] + el.shift <= now + .15) i++
  if (i === line) return
  el.roll.querySelector('.on')?.classList.remove('on'); line = i
  const p = el.roll.children[Math.max(0, i)]; if (i >= 0) p.classList.add('on')
  el.roll.style.transform = `translate3d(0,${Math.round(el.box.clientHeight * .42 - p.offsetTop - p.offsetHeight / 2)}px,0)`
}

// ---------- 沒有在播 ----------
/** 只有時間，每分鐘換一個位置。 */
function rest() {
  el = null
  const d = new Date(), now = d.toLocaleTimeString(T.lang, { hour: '2-digit', minute: '2-digit', hour12: false })
  if (!idle) { idle = h('section', 'scene idle', h('div', 'clock', h('b'), h('span'))); show(idle) }
  const c = idle.firstChild; if (c.firstChild.textContent === now) return
  c.firstChild.textContent = now; c.lastChild.textContent = d.toLocaleDateString(T.lang, { month: 'long', day: 'numeric', weekday: 'long' })
  c.style.left = 8 + Math.random() * 84 + '%'; c.style.top = 8 + Math.random() * 84 + '%'
  c.style.transform = `translate(-${c.style.left}, -${c.style.top})`
}
/** 現在該顯示歌還是時間。 */
function which() {
  const n = performance.now(), off = !state.track || (lost && n - lost > GONE) || (!state.playing && n - quiet > REST)
  html.classList.toggle('paused', !state.playing)
  const want = off ? '' : JSON.stringify([state.track.id, state.track.title, state.track.album, state.track.cover, state.track.credits])
  if (want === song) return
  song = want; air.ofTrack(off ? null : state.track.cover); change(off ? null : state.track)
}

// ---------- 連線 ----------
let ws, heard = 0, tries = 0
function connect() {
  const me = ws, next = ws = new WebSocket(`${location.origin.replace('http', 'ws')}/ws`)
  heard = performance.now(); if (me) me.close()
  next.onmessage = e => {
    if (next !== ws) return
    const m = JSON.parse(e.data); heard = performance.now()
    if (m.type === 'state') { if (m.state.playing || state.playing) quiet = heard; state = m.state; at = heard; lost = 0; tries = 0; which(); tick() }
    else if (m.type === 'pos') { state.pos = m.pos; state.dur = m.dur; at = heard; tick() }
    else if (m.type === 'ext' && [more.words, more.song, more.album].some(x => x?.tag === m.tag)) { clearTimeout(again); again = setTimeout(() => el && load(el.t), 400) }
  }
  next.onclose = () => { if (next !== ws) return; lost = lost || performance.now(); same(); setTimeout(() => { if (next === ws) connect() }, Math.min(15000, 1000 * 2 ** tries++)) }
}
let again
/** 被撤銷、改回手機，或 Rondo 更新過：首頁已經不是這一頁了，重新載入。連不上就留在原地等。 */
async function same() {
  try { const r = await fetch('/', { cache: 'no-store' }); if (r.ok && !(await r.text()).includes(`data-screen="${html.dataset.screen}"`)) location.reload() } catch { /* 電腦沒開 */ }
}

// ---------- 不讓螢幕睡著 ----------
// 要 HTTPS，iPad 還要 16.4 以上；沒有的只能把 iPad 的「自動鎖定」設成永不。放影片騙它的方法要先按一下，斷線重開後又沒了，不用。
let lock = null
async function awake() { if (!document.hidden && navigator.wakeLock && (!lock || lock.released)) try { lock = await navigator.wakeLock.request('screen') } catch { /* 低耗電模式 */ } }

// ---------- 這台螢幕自己的外觀 ----------
/** 點一下畫面出現，過幾秒收起來。只改這台螢幕，和音樂無關。 */
const pick = (name, all, now, change) => { const s = h('select', '', ...all.map(([v, t]) => { const o = h('option', '', t); o.value = v; o.selected = v === now; return o })); s.setAttribute('aria-label', name); s.onchange = () => change(s.value); return s }
let hide
function settings() {
  const kept = k => { try { return localStorage.getItem(k) || '' } catch { return '' } }, keep = (k, v) => { try { localStorage.setItem(k, v) } catch { /* 無痕視窗 */ } }
  const look = html.dataset.look === 'shelf' ? 'shelf' : 'night', wear = (l, p) => { window.rondoLook(l, p === '1'); air.onGround(); settings() }
  const full = html.requestFullscreen || html.webkitRequestFullscreen, button = full && h('button', '', T`全螢幕`)
  if (button) button.onclick = () => { document.fullscreenElement || document.webkitFullscreenElement ? (document.exitFullscreen || document.webkitExitFullscreen).call(document) : full.call(html) }
  set.replaceChildren(...[pick(T`風格`, [['night', T`夜場`], ['shelf', T`書架`]], look, v => { keep('look', v); wear(v, kept('plain-' + v)) }),
    pick(T`背景`, [['', look === 'shelf' ? T`淺灰藍` : T`封面色彩`], ['1', look === 'shelf' ? T`純白` : T`純黑`]], kept('plain-' + look), v => { keep('plain-' + look, v); wear(look, v) }),
    pick(T`語言`, [['zh-Hant', '繁體中文'], ['zh-Hans', '简体中文'], ['ja', '日本語'], ['en', 'English']], html.lang, v => T.use(v).catch(() => {})), button].filter(Boolean))
  clearTimeout(hide); hide = setTimeout(() => set.classList.remove('on'), 8000)
}
stage.onclick = () => { if (set.classList.toggle('on')) settings() }

// ---------- 開始 ----------
/** 視窗高度的百分之一；舊的 Safari 的 vh 把網址列也算進去。 */
const fit = () => { html.style.setProperty('--h', innerHeight / 100 + 'px'); line = -2; tick() }
addEventListener('resize', fit); fit()
addEventListener('rondo:lang', () => { if (el) about(); if (idle) { idle.firstChild.firstChild.textContent = ''; rest() } settings() })
addEventListener('online', connect)
document.addEventListener('visibilitychange', () => { if (!document.hidden) { awake(); connect() } })
// 以前是手機的話，存在這台裡的手機畫面不能再跑出來
navigator.serviceWorker?.getRegistrations().then(l => l.forEach(r => r.unregister())).catch(() => {})
setInterval(() => { if (state.playing && !document.hidden) tick() }, 250)
setInterval(() => {
  which(); if (idle && !el) rest()
  // Wi-Fi 換過、電腦睡過之後，連線看起來還在卻不會再有消息
  if (performance.now() - heard > (state.playing || lost ? 20000 : 70000)) connect()
}, 5000)
// 歌詞的時間、作者在電腦上改過的，一分鐘內跟上；整個畫面也挪一點點，不會一直亮在同一點
setInterval(() => { awake(); if (el && state.playing && !lost) load(el.t); stage.style.transform = `translate(${Math.round(Math.random() * 12 - 6)}px,${Math.round(Math.random() * 12 - 6)}px)` }, 60000)
awake(); rest(); connect()
