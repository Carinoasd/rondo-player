// 前奏猜謎：放一小段，猜是哪部作品的歌。聲音從電腦出來，不進播放清單、不算播放次數。手機上沒有這一頁。
import { h, icon, act, send, toast } from './ui.js'
import { empty } from './items.js'

const N = 10, stop = () => { fetch('/api/quiz/play', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"id":null}' }).catch(() => {}) }

export async function quizPage() {
  const box = h('div', { class: 'quiz' }), btn = (text, onclick, cls = 'btn') => h('button', { class: cls, type: 'button', onclick }, text)
  let list = [], at = 0, score = 0, on = false
  // 換到別頁就停
  addEventListener('hashchange', () => { if (on) stop(); on = false }, { once: true })
  const hear = () => { on = true; return send('/api/quiz/play', { id: list[at].id }) }
  const end = () => {
    on = false; stop()
    box.replaceChildren(h('p', { class: 'score' }, T`答對 ${score} 題，共 ${list.length} 題`), h('div', { class: 'acts' }, btn(T`再玩一次`, start, 'btn main'))); box.querySelector('button').focus()
  }
  const ask = () => {
    const q = list[at], after = h('div', { class: 'after', role: 'status' })
    const all = q.choices.map(c => btn(c.title, () => pick(c), 'btn'))
    const pick = c => {
      if (c.right) score++
      all.forEach((b, i) => { b.disabled = true; if (q.choices[i].right) b.classList.add('yes'); else if (q.choices[i] === c) b.classList.add('no') })
      const next = btn(at + 1 < list.length ? T`下一題` : T`看成績`, () => { at++; if (at < list.length) ask(); else end() }, 'btn main')
      after.replaceChildren(h('p', {}, c.right ? T`答對了` : T`答錯了`, '　', h('b', { lang: 'ja' }, q.title), '　', h('span', { lang: 'ja' }, q.artist)), h('div', { class: 'acts' }, next, btn(T`播整首`, () => { on = false; stop(); act('play', { ids: [q.id] }) }))); next.focus()
    }
    all.forEach(b => { b.lang = 'ja' })
    box.replaceChildren(h('p', { class: 'line' }, T`第 ${at + 1} 題，共 ${list.length} 題`), h('div', { class: 'acts' }, h('button', { class: 'btn', type: 'button', onclick: hear }, icon('play'), T`再聽一次`)), h('div', { class: 'choices', role: 'group', 'aria-label': T`這是哪部作品的歌？` }, all), after)
    all[0].focus(); hear()
  }
  const start = async () => {
    const r = await send('/api/quiz', { n: N }); if (!r) return
    if (!r.list.length) return void toast(T`認得出來的主題歌還不夠出題`)
    list = r.list; at = score = 0; ask()
  }
  box.replaceChildren(empty(T`放一小段動畫歌，猜是哪部作品。會先暫停正在播的，不算進播放次數。`), h('div', { class: 'acts' }, btn(T`開始`, start, 'btn main')))
  return [h('div', { class: 'head' }, h('h1', {}, T`前奏猜謎`)), box]
}
