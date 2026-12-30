// 介面測試用的模擬播放機：`cargo build -p rondo-lumin --features fake --bin fake-lumin`，放在 rondo-tool 旁邊，或用 LUMIN 指定。
// 沒有編好就回傳 null，那幾項說一聲之後略過。Rondo 自己用找的或用網址加，發行版沒有為了測試多開什麼。
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'

/** 名稱後面加上程序編號：同一個網路上同時跑好幾個測試時，才分得出是哪一台。
 *  `say` 送一行指令（`refuse 5` 斷線五秒、`clear` 別人清掉清單、`now` 看現在……，見 `lumin/src/bin/fake-lumin.rs`）。 */
export async function lumin(tool, room, ...more) {
  const name = `${room} ${process.pid}`
  const exe = process.env.LUMIN || join(dirname(resolve(tool)), process.platform === 'win32' ? 'fake-lumin.exe' : 'fake-lumin')
  if (!existsSync(exe)) { console.log('略過：沒有 ' + exe); return null }
  const p = spawn(exe, ['--name', name, '--remote', '0', ...more], { stdio: ['pipe', 'pipe', 'inherit'] }); let text = ''
  process.on('exit', () => p.kill()); p.unref(); for (const io of [p.stdin, p.stdout]) io.unref() // 測試中途失敗時不會被它卡著
  p.stdout.on('data', d => text += d)
  for (let i = 0; !text.includes('\n'); i++) { if (i > 100 || p.exitCode !== null) throw Error('模擬的播放機沒有開好'); await new Promise(r => setTimeout(r, 50)) }
  const url = text.split('\n')[0].trim()
  /** 現在這首拿檔的網址、第幾秒、有沒有在播。 */
  const now = async () => { text = ''; p.stdin.write('now\n'); for (let i = 0; !/\n\}\s*$/.test(text); i++) { if (i > 100) throw Error('模擬的播放機沒有回答'); await new Promise(r => setTimeout(r, 20)) } const get = k => RegExp(`^    ${k}: (.*),$`, 'm').exec(text)?.[1]; return { playing: get('transport') === 'Playing', seconds: +get('seconds'), volume: +get('volume'), uri: JSON.parse(get('uri') || '""'), text } }
  return { url, name, now, say: t => p.stdin.write(t + '\n'), stop: () => p.kill() }
}
