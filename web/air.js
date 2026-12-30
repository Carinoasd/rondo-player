// 背景：把封面縮成 32×32、模糊、壓暗，再放大鋪滿。只算一次，之後是一張靜止的圖，不耗 CPU。

/** 背景亮度上限。壓在這以下，白字與次要文字放在任何封面上都有 4.5:1 以上；`tests/test_night.py` 會驗證。 */
export const CAP = 0.045
const SIZE = 32
const linear = v => (v /= 255) <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4
const encode = v => 255 * (v <= .0031308 ? v * 12.92 : 1.055 * v ** (1 / 2.4) - .055)
export const luminance = (r, g, b) => .2126 * linear(r) + .7152 * linear(g) + .0722 * linear(b)

/** `px` 是 size×size 的 RGBA；回傳模糊、加彩、壓暗後的 RGB，保留小數。 */
export function tone(px, size = SIZE) {
  const n = size * size, a = new Float32Array(n * 3), b = new Float32Array(n * 3), R = 3
  for (let i = 0; i < n; i++) for (let c = 0; c < 3; c++) a[i * 3 + c] = px[i * 4 + c]
  // 橫、直各三次的平均，接近高斯模糊
  const pass = (from, to, step, jump) => {
    for (let u = 0; u < size; u++) for (let v = 0; v < size; v++) for (let c = 0; c < 3; c++) {
      let s = 0
      for (let k = -R; k <= R; k++) s += from[(u * jump + Math.max(0, Math.min(size - 1, v + k)) * step) * 3 + c]
      to[(u * jump + v * step) * 3 + c] = s / (2 * R + 1)
    }
  }
  for (let k = 0; k < 3; k++) { pass(a, b, 1, size); pass(b, a, size, 1) }
  for (let i = 0; i < n; i++) {
    let [r, g, d] = a.subarray(i * 3, i * 3 + 3)
    const gray = .2126 * r + .7152 * g + .0722 * d, rich = v => Math.max(0, Math.min(255, (gray + (v - gray) * 1.8) * .46))
    r = rich(r); g = rich(g); d = rich(d)
    const y = luminance(r, g, d), k = y > CAP ? CAP / y : 1
    a[i * 3] = encode(linear(r) * k); a[i * 3 + 1] = encode(linear(g) * k); a[i * 3 + 2] = encode(linear(d) * k)
  }
  return a
}

/** 放大到 w×h，小數用隨機進位抹平，暗部的漸層才不會出現一格一格的色塊。 */
export function spread(rgb, w, h, out = new Uint8ClampedArray(w * h * 4), size = SIZE) {
  // 先算好這一列的 32 格，每一點只要再橫著內插一次；隨機的用簡單的算法，品質夠抹平就好
  const row = new Float64Array(size * 3); let n = 0x2545f491
  for (let y = 0; y < h; y++) {
    const v = y / (h - 1) * (size - 1), y0 = Math.min(size - 2, Math.floor(v)), fy = v - y0
    for (let i = 0, p = y0 * size * 3; i < row.length; i++, p++) row[i] = rgb[p] * (1 - fy) + rgb[p + size * 3] * fy
    for (let x = 0, o = y * w * 4; x < w; x++, o += 4) {
      const u = x / (w - 1) * (size - 1), x0 = Math.min(size - 2, Math.floor(u)), fx = u - x0, p = x0 * 3
      for (let c = 0; c < 3; c++) { n ^= n << 13; n ^= n >>> 17; n ^= n << 5; out[o + c] = Math.floor(row[p + c] * (1 - fx) + row[p + 3 + c] * fx + (n >>> 0) / 0x100000000) }
      out[o + 3] = 255
    }
  }
  return out
}

let page = null, playing = null, open = false, shown = null, turn = 0
async function paint() {
  // 純黑與書架都看不到這一層，不用算
  const want = 'plain' in document.documentElement.dataset || document.documentElement.dataset.look ? '' : (open ? playing : page || playing) || ''
  if (want === shown) return
  shown = want
  const now = ++turn, box = document.getElementById('air'), next = document.createElement('canvas')
  if (want) {
    const img = new Image()
    img.src = `/cover/${want}_s.jpg`
    try { await img.decode() } catch { return }
    // 算這張圖要幾十毫秒，先讓內容出現
    await new Promise(r => requestAnimationFrame(() => setTimeout(r)))
    if (now !== turn) return
    const small = Object.assign(document.createElement('canvas'), { width: SIZE, height: SIZE }).getContext('2d', { willReadFrequently: true })
    small.drawImage(img, 0, 0, SIZE, SIZE)
    next.width = 480; next.height = 300
    const g = next.getContext('2d'), d = g.createImageData(480, 300)
    spread(tone(small.getImageData(0, 0, SIZE, SIZE).data), 480, 300, d.data); g.putImageData(d, 0, 0)
  }
  const old = [...box.children]
  if (want) box.append(next)
  if (matchMedia('(prefers-reduced-motion: reduce)').matches || !box.animate) return old.forEach(e => e.remove())
  if (want) next.animate({ opacity: [0, 1] }, 700).finished.then(() => old.forEach(e => e.remove()), () => {})
  else old.forEach(e => e.animate({ opacity: 0 }, 700).finished.then(() => e.remove(), () => e.remove()))
}
/** 這一頁的主角；沒有就用正在播的歌。 */
export function ofPage(cover) { page = cover || null; paint() }
export function ofTrack(cover) { playing = cover || null; paint() }
export function ofStage(on) { open = on; paint() }
/** 換了外觀或背景。 */
export function onGround() { paint() }
