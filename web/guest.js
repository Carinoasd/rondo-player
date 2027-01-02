// 點歌：掃了電腦上的 QR code 的客人，只能搜尋、看接下來放什麼、把歌加到最後面。能做什麼由 remote.rs 決定。自己一個檔案，不接其他畫面。
const h = (tag, props, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids.filter(Boolean)); return e }
const main = document.querySelector('main'), wait = ms => new Promise(r => setTimeout(r, ms))
const picture = name => name ? h('img', { src: `/cover/${name}_s.jpg`, alt: '', loading: 'lazy' }) : h('i')
const row = (t, act, cls = '') => h('div', { className: 'song ' + cls }, picture(t.cover), h('div', {}, h('b', { lang: 'ja', textContent: t.title }), h('span', { lang: 'ja', textContent: [t.artist, t.album].filter(Boolean).join('　') })), act)
const get = async url => { const r = await fetch(url); if (r.status === 401) location.reload(); if (!r.ok) throw Error(r.status); return r.json() }

const now = h('section'), next = h('section'), found = h('section', { ariaLive: 'polite' }), said = h('p', { hidden: true, role: 'alert' })
const input = h('input', { type: 'search', spellcheck: false, enterKeyHint: 'search' })
input.setAttribute('autocomplete', 'off')
const name = () => { input.placeholder = T`搜尋想聽的歌或歌手`; input.setAttribute('aria-label', input.placeholder) }
let state = {}, waiting = new Set(), hits = [], asked = 0, key = ''
const tell = (text, bad) => { said.textContent = text; said.className = bad ? 'bad' : ''; said.hidden = !text }

function results() {
  const q = input.value.trim()
  if (!q) return found.replaceChildren()
  found.replaceChildren(...hits.length ? hits.map(t => { const on = waiting.has(t.id); return row(t, h('button', { type: 'button', disabled: on, textContent: on ? T`排隊中` : T`點這首`, onclick: e => add(t, e.currentTarget) })) }) : [h('p', { textContent: T`沒有結果` })])
}
async function add(t, b) {
  b.disabled = true; tell('')
  try {
    const r = await fetch('/api/guest/add', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: t.id }) })
    if (r.status === 401) return location.reload()
    if (!r.ok) { tell(T.said((await r.json().catch(() => ({}))).error) || T`操作失敗`, true); b.disabled = false; return }
    waiting.add(t.id); tell(T`已點「${t.title}」`); results()
  } catch { tell(T`連不上 Rondo`, true); b.disabled = false }
}
async function search() {
  const q = input.value.trim(), me = ++asked
  if (!q) { hits = []; return results() }
  try { const r = await get('/api/search?q=' + encodeURIComponent(q)); if (me !== asked) return; hits = r.tracks.slice(0, 50); results() } catch { if (me === asked) tell(T`連不上 Rondo`, true) }
}
let timer
input.oninput = () => { clearTimeout(timer); tell(''); timer = setTimeout(search, 250) }

async function draw() {
  now.replaceChildren(h('h2', { textContent: T`正在播放` }), state.track ? row(state.track, null, 'now') : h('p', { textContent: T`沒有在播放` }))
  try {
    const q = await get('/api/queue'), at = (state.index ?? -1) + 1 - q.start, list = q.tracks.slice(Math.max(0, at))
    waiting = new Set(list.map(t => t.id))
    next.replaceChildren(...list.length ? [h('h2', { textContent: T`接下來` }), ...list.slice(0, 20).map(t => row(t))] : []); results()
  } catch { /* 下一則狀態再試 */ }
}

let ws, tries = 0
function connect() {
  const me = ws = new WebSocket(`${location.origin.replace('http', 'ws')}/ws`)
  me.onmessage = e => {
    const m = JSON.parse(e.data); if (me !== ws || m.type !== 'state') return
    tries = 0; state = m.state
    const k = JSON.stringify([state.track?.id, state.index, state.count, state.rev]); if (k !== key) { key = k; draw() }
  }
  me.onclose = async () => {
    if (me !== ws) return
    await wait(Math.min(15000, 1000 * 2 ** tries++))
    // 收回之後首頁就不是這一頁了
    try { const r = await fetch('/', { cache: 'no-store' }); if (r.ok && !(await r.text()).includes('/guest.js')) return location.reload() } catch { /* 電腦沒開 */ }
    if (me === ws) connect()
  }
}
document.addEventListener('visibilitychange', () => { if (!document.hidden && ws.readyState > 1) { tries = 0; connect() } })
addEventListener('rondo:lang', () => { name(); draw() })
name(); main.append(now, input, said, found, next); connect()
