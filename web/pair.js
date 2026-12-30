// 還沒配對的手機唯一看得到的畫面。
const $ = id => document.getElementById(id)
async function pair(code) {
  $('wrong').textContent = ''
  try {
    const r = await fetch('/pair', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ code, pad: navigator.maxTouchPoints > 1 }) })
    if (r.ok) return location.replace('/')
    $('wrong').textContent = T.said((await r.json().catch(() => ({}))).error) || T`配對失敗`
  } catch { $('wrong').textContent = T`連不上 Rondo` }
}
$('pair').addEventListener('submit', e => { e.preventDefault(); pair($('code').value) })
// QR code 帶來的配對碼在 # 後面，不會送出去，也不留在瀏覽紀錄
const code = location.hash.slice(1)
if (code) history.replaceState(null, '', '/')
// 用到一半被解除配對時，# 後面是原本那一頁（#/album/5），不是配對碼
if (code && !code.startsWith('/')) { $('code').value = code; pair(code) }
