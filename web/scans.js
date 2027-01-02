// 翻內頁：一頁一頁看專輯資料夾裡的掃圖。左右滑、方向鍵、按兩邊的鈕都能翻，點一下圖放大。只載入正在看的前後各一頁。
import { h, ibtn, dialog } from './ui.js'

export function leaf(album, n) {
  const strip = h('div', { class: 'leaves', tabindex: '0', 'aria-label': T`掃圖` }), num = h('span', { class: 'count', 'aria-live': 'polite' }), d = dialog(album.title, strip), all = []
  for (let i = 0; i < n; i++) {
    const img = h('img', { alt: T`第 ${i + 1} 頁`, draggable: 'false', onclick: () => { all[i].classList.toggle('big') } }); img.onerror = () => { if (img.getAttribute('src')) all[i].classList.add('bad') }
    all.push(h('figure', {}, img))
  }
  strip.append(...all); d.classList.add('scans')
  let at = 0
  const show = i => {
    at = i; num.textContent = `${i + 1} / ${n}`; back.disabled = i === 0; next.disabled = i === n - 1
    // 按到底時按鈕變灰會失去焦點，方向鍵就沒反應了
    if (!d.contains(document.activeElement) || document.activeElement.disabled) strip.focus()
    all.forEach((f, k) => {
      const img = f.firstChild, near = Math.abs(k - i) <= 1
      if (near && !img.getAttribute('src')) img.src = `/api/scans/${album.id}/${k}`
      // 看過很多頁時不留著，一頁解開就是幾十 MB
      if (Math.abs(k - i) > 3 && img.getAttribute('src')) img.removeAttribute('src')
      if (k !== i) f.classList.remove('big')
    })
  }
  const go = i => { if (i >= 0 && i < n) { strip.scrollTo({ left: i * strip.clientWidth, behavior: 'instant' }); show(i) } }
  const back = ibtn('left', T`上一頁`, () => go(at - 1)), next = ibtn('right', T`下一頁`, () => go(at + 1))
  d.querySelector('header').insertBefore(h('div', { class: 'turn' }, back, num, next), d.querySelector('header').lastChild)
  strip.addEventListener('scroll', () => { const i = Math.round(strip.scrollLeft / strip.clientWidth); if (i !== at && i >= 0 && i < n) show(i) }, { passive: true })
  d.addEventListener('keydown', e => { const to = { ArrowRight: at + 1, ArrowLeft: at - 1, PageDown: at + 1, PageUp: at - 1, Home: 0, End: n - 1 }[e.key]; if (to != null) { e.preventDefault(); e.stopPropagation(); go(to) } })
  const fit = new ResizeObserver(() => { strip.scrollTo({ left: at * strip.clientWidth, behavior: 'instant' }) }); fit.observe(strip); d.addEventListener('close', () => fit.disconnect())
  show(0); strip.focus()
}
