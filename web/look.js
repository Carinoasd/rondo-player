// 外觀：在 <head> 裡、畫面出現之前就套用，開啟時才不會先閃一下另一種。每個瀏覽器各記各的。
// 預設的「夜場」不做任何標記；「書架」是 <html data-look="shelf">（shelf.css、shelf.js）。
// 清單選「緊湊」是 data-rows="tight"（style.css）。
// 背景選純黑或純白時再加上 data-plain（plain.css）；兩種外觀的背景分開記。
window.rondoLook = (look, plain) => {
  const html = document.documentElement, shelf = look === 'shelf'
  if (shelf) html.dataset.look = 'shelf'
  else delete html.dataset.look
  if (plain) html.dataset.plain = ''
  else delete html.dataset.plain
  document.querySelector('meta[name=theme-color]')?.setAttribute('content', shelf ? (plain ? '#ffffff' : '#dfe5e6') : plain ? '#000000' : '#0d0e11')
}
try {
  const look = localStorage.getItem('look') === 'shelf' ? 'shelf' : 'night', plain = localStorage.getItem('plain-' + look) === '1'
  if (look === 'shelf' || plain) window.rondoLook(look, plain)
  if (localStorage.getItem('rows') === 'tight') document.documentElement.dataset.rows = 'tight'
} catch { /* 無痕視窗 */ }

// 語言：介面的字寫成 T`已加入 ${n} 首`，鍵就是原文（變數是 {0}、{1}），沒翻到的照原文。繁體中文什麼都不載入；其他語言各一個檔案，加上共用的 lang.css，在畫面出現之前載入。
// 同一個詞有兩種意思時，在後面用 | 註明，不會顯示：T`關閉|不用`。寫法與詞彙表在 docs/I18N.md。
{
  const html = document.documentElement, han = /[\u3001-\u30ff\u3400-\u9fff\uff01-\uff5e]/, tables = {}
  const LOAD = { 'zh-Hans': () => import('./lang-zh-Hans.js'), ja: () => import('./lang-ja.js'), en: () => import('./lang-en.js') } // 這樣寫 phone-sw.js 才找得到，離線時也在
  const SHEET = '<link rel="stylesheet" href="/lang.css">' // 其他語言的字型與版面
  let table = null, heard = null, shapes = null, fixed = null, turn = 0
  /** 填入變數。{0|song|songs}：是 1 用前面的，其他用後面的。 */
  const fill = (text, v) => text.replace(/\{(\d)(?:\|(.*?)\|(.*?))?\}/g, (_, i, one, many) => many == null ? v[i] : String(v[i]) === '1' ? one : many)
  const T = window.T = (s, ...v) => { const key = s.raw ? s.reduce((a, x, i) => `${a}{${i - 1}}${x}`) : s; return fill(table?.get(key) ?? key.split('|')[0], v) }
  /** 數字與日期的寫法：toLocaleString(T.lang)。繁體中文是空的，照瀏覽器原本的。 */
  T.lang = undefined
  /** 檔案開頭的對照表：拿出來用的時候才換，切換語言後不必重做。 */
  T.words = o => { for (const k of Object.keys(o)) { const v = Object.getOwnPropertyDescriptor(o, k).value; if (typeof v === 'object' && v) T.words(v); else if (han.test(v) && typeof v === 'string') Object.defineProperty(o, k, { get: () => T(v), enumerable: true }) } return o }
  /** 後端說的（錯誤、通知、檢查結果）一律是繁體中文，要顯示時才換：先找整句，再找帶變數的；變數裡可能又是一句。 */
  T.said = s => {
    if (!heard || typeof s !== 'string' || !han.test(s)) return s
    if (heard.has(s)) return heard.get(s)
    shapes ??= [...heard.keys()].filter(k => k.includes('{')).map(k => [k, k.replace(/\{\d\}/g, '').length]).sort((a, b) => b[1] - a[1]).map(([k]) => [k, RegExp('^' + k.replace(/[.*+?^$()|[\]\\]/g, '\\$&').replace(/\{\d\}/g, '(.+?)') + '$', 's')])
    for (const [k, r] of shapes) { const m = r.exec(s); if (m) return fill(heard.get(k), m.slice(1).map(T.said)) }
    return s
  }
  /** lang-ja.js 等檔案用這個交出內容：網頁裡的字、後端說的。 */
  T.table = (lang, ...all) => { tables[lang] = all.map(o => new Map(Object.entries(o))) }
  const wear = lang => { [table, heard] = tables[lang] ?? [null, null]; shapes = null; T.lang = table ? lang : undefined; html.lang = table ? lang : 'zh-Hant' }
  /** 網頁檔裡寫好的字，標了 data-t 的；它的值是 | 後面的註明。 */
  const page = () => {
    fixed ??= [...document.querySelectorAll('[data-t]')].flatMap(e => [e, ...['title', 'placeholder', 'aria-label'].map(k => e.getAttributeNode(k))].filter(o => o && !o.childElementCount && han.test(o.textContent)).map(o => [o, o.textContent + (e.dataset.t && '|' + e.dataset.t)]))
    for (const [o, s] of fixed) o.textContent = T(s)
  }
  let dress = null
  /** 樣式只載入一次；之前沒有載到的，換一個新的再試。 */
  const sheet = () => {
    const old = document.querySelector('[href="/lang.css"]'); try { if (old.sheet.cssRules.length) return null } catch { /* 還沒有，或沒有載到 */ }
    return dress ??= new Promise((ok, no) => { old?.remove(); document.head.insertAdjacentHTML('beforeend', SHEET); const e = document.head.lastElementChild; e.onload = ok; e.onerror = () => { dress = null; no(TypeError()) } })
  }
  /** 換語言，馬上生效；畫面聽到 rondo:lang 就重畫。載入失敗時維持原來的。 */
  T.use = async lang => {
    const mine = ++turn
    if (LOAD[lang]) await Promise.all([tables[lang] || LOAD[lang](), sheet()])
    if (mine !== turn) return // 又選了別的
    wear(lang); page()
    try { localStorage.setItem('lang', html.lang) } catch { /* 無痕視窗 */ }
    dispatchEvent(new Event('rondo:lang'))
  }
  try {
    const lang = localStorage.getItem('lang')
    if (Object.hasOwn(LOAD, lang)) { html.lang = lang; document.write(`${SHEET}<script src="/lang-${lang}.js"></script>`); document.addEventListener('readystatechange', () => { wear(lang); page() }, { once: true }) }
  } catch { /* 無痕視窗 */ }
}
