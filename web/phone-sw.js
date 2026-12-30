// 離線也開得起來：先向電腦拿新的，連不上才用存下來的。資料與音檔不經過這裡。
const SHELL = 'rondo-shell'
/** 畫面用到的檔案，例如 /app.js；頁面引用了哪些由 `fresh` 自己找，不必登記。 */
const FILE = /^\/[\w-]+\.(js|css|svg|png|webmanifest)$/
const USES = /(?:href|src)="(\/[\w.-]+)"|(?:from|import)\s*\(?\s*['"]\.?(\/[\w.-]+)['"]/g
/** 存齊的那一套的首頁。首頁裡有全部檔案的記號，電腦給的和它一樣，就是一個檔案都沒變。 */
const WHOLE = '/whole'
let down = 0, same = false
/** 還沒配對時首頁是配對畫面，不能存起來。 */
const app = async r => r.ok && (await r.clone().text()).includes('/phone.js')
const whole = async (c, home) => { const r = await c.match(WHOLE), text = await home.clone().text(); return !!r && /name="files" content="\w+"/.test(text) && text === await r.text() }
async function fresh() {
  const c = await caches.open(SHELL), home = await fetch('/', { cache: 'no-cache' })
  if (!await app(home) || (same = await whole(c, home))) return
  const seen = new Set(['/']), files = [['/', home]]
  const follow = async text => { await Promise.all([...text.matchAll(USES)].map(async m => {
    const f = m[1] || m[2]; if (seen.has(f) || !FILE.test(f)) return
    seen.add(f); const r = await fetch(f, { cache: 'no-cache' }); if (r.status >= 500) throw Error(f)
    // 電腦才有的檔案（例如手機設定），手機拿不到
    if (!r.ok) return
    files.push([f, r]); if (f.endsWith('.js')) await follow(await r.clone().text())
  })) }
  await follow(await home.clone().text())
  // 全部到齊才換，新舊不會混在一起
  await c.delete(WHOLE); const all = home.clone()
  for (const [f, r] of files) await c.put(f, r)
  for (const r of await c.keys()) if (!seen.has(new URL(r.url).pathname)) await c.delete(r)
  await c.put(WHOLE, all); same = true
}
addEventListener('install', e => { skipWaiting(); e.waitUntil(fresh().catch(() => {})) })
addEventListener('activate', e => e.waitUntil(clients.claim()))
addEventListener('message', e => { if (e.data === 'fresh') e.waitUntil(fresh().catch(() => {})) })

async function shell(req, path) {
  const c = await caches.open(SHELL), old = () => c.match(path)
  // 剛試過連不上，或這一次開啟時問過、一個都沒變，就不再每個檔案都等一次
  if (Date.now() < down || (same && path !== '/')) { const r = await old(); if (r) return r }
  try {
    // 首頁問不到就先用存著的，人在外面、電腦睡著時不用看著空白等
    const long = path === '/' && await old() ? 2500 : 4000, r = await Promise.race([fetch(req), new Promise((_, no) => setTimeout(() => no(Error('太久')), long))])
    if (path === '/') { same = await app(r) && await whole(c, r); if (same) return r }
    if (path === '/' ? await app(r) : r.ok) { await c.delete(WHOLE); await c.put(path, r.clone()) }
    // 被撤銷了，但首頁是存著的：檔案給齊，畫面才能自己回到配對
    else if (r.status === 401) return await old() || r
    return r
  } catch (e) {
    down = Date.now() + 10000
    return await old() || Promise.reject(e)
  }
}
addEventListener('fetch', e => {
  const u = new URL(e.request.url)
  if (e.request.method !== 'GET' || u.origin !== location.origin) return
  if (e.request.mode === 'navigate' ? u.pathname === '/' : FILE.test(u.pathname)) e.respondWith(shell(e.request, u.pathname))
  else if (u.pathname.startsWith('/cover/')) e.respondWith(caches.open('rondo-cover').then(c => c.match(u.pathname)).then(r => r || fetch(e.request)))
})
