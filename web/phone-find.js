// 離線時的搜尋：和電腦的 search.rs、romaji.rs 同樣的寫法與排序，兩邊有同一份題目（core/tests/fixtures/spelling.json）。不碰畫面。

/** 舊字、異體字、繁體字與對應的日文新字，兩個一組。 */
const KANJI = '乘乗亂乱亙亘亞亜佛仏來来假仮傳伝僞偽價価儉倹兒児內内兩両剎刹剩剰劍剣劑剤勞労勳勲勵励勸勧勻匀區区卷巻卻却參参吳呉咒呪啞唖單単噓嘘嚙噛嚴厳囑嘱圈圏國国圍囲圓円圖図團団增増墮堕壓圧壘塁壞壊壤壌壯壮壹壱壽寿奧奥奬奨妝粧孃嬢學学寢寝實実寫写寬寛寶宝將将專専對対屆届屬属峯峰峽峡嶽岳巖巌巢巣帶帯廁厠廢廃廣広廳庁彈弾彌弥彎弯彥彦徑径從従徵徴德徳恆恒悅悦惠恵惡悪惱悩慘惨應応懷懐戀恋戰戦戲戯戶戸戾戻拂払拔抜拜拝挾挟插挿揭掲搔掻搖揺搜捜摑掴擇択擊撃擔担據拠擴拡攝摂攪撹收収效効敕勅敘叙數数斷断晉晋晚晩晝昼暨曁曆暦曉暁曾曽會会枡桝查査條条棧桟稜棱榆楡榮栄樂楽樓楼樞枢樣様橫横檢検櫻桜權権歐欧歡歓步歩歲歳歷歴歸帰殘残殼殻毆殴每毎氣気污汚沒没涉渉淚涙淨浄淺浅渴渇潑溌溪渓溫温溼湿滯滞滿満潛潜澀渋澤沢濟済濤涛濱浜濾沪瀧滝瀨瀬灣湾焰焔燈灯燒焼營営爐炉爭争爲為牀床犧犠狀状狹狭獨独獵猟獸獣獻献瓣弁產産畫画當当疊畳疎疏痹痺瘦痩癡痴發発皋皐盜盗盡尽碎砕祕秘祿禄禦御禪禅禮礼禱祷稅税稱称稻稲穎頴穗穂穩穏穰穣竈竃竊窃粹粋糉粽絕絶絲糸經経綠緑緖緒緣縁縣県縱縦總総繫繋繡繍繩縄繪絵繼継續続纔才纖繊缺欠罐缶羣群聯連聰聡聲声聽聴肅粛脣唇脫脱腦脳腳脚膽胆臟臓臺台與与舉挙舊旧舍舎荔茘莊荘莖茎菸煙萊莱萬万蔣蒋蔥葱薰薫藏蔵藝芸藥薬蘆芦處処虛虚號号螢蛍蟲虫蠟蝋蠶蚕蠻蛮裝装覺覚覽覧觀観觸触說説謠謡證証譯訳譽誉讀読變変讓譲豐豊豫予貓猫貳弐賣売賴頼贊賛贗贋踐践輕軽輛輌轉転辨弁辭辞辯弁遞逓遥遙遲遅邊辺鄉郷酢醋醉酔醱醗醫医醬醤釀醸釋釈鋪舗錄録錢銭鍊錬鐵鉄鑄鋳鑛鉱閱閲關関陷陥隨随險険隱隠雙双雜雑雞鶏霸覇靈霊靜静顏顔顯顕餘余騷騒驅駆驗験驛駅髓髄體体髮髪鬥闘鱉鼈鷗鴎鹼鹸鹽塩麥麦麪麺麴麹黃黄黑黒默黙點点黨党齊斎齋斎齒歯齡齢龍竜龜亀斉斎眞真姬姫啟啓﨑崎嵜崎髙高濵浜邉辺嶋島嶌島槇槙凜凛淸清靑青裡裏衆眾冨富桒桑萠萌翆翠着著綫線牆墻緜綿曻昇舩船鈎鉤鬪闘'
/** 假名與羅馬字，例如「かゕka」。 */
const KANA = 'あぁa いぃゐi うぅu えぇゑe おぉをo かゕka きki くku けke こko がga ぎgi ぐgu げge ごgo さsa しsi すsu せse そso ざza じぢzi ずづzu ぜze ぞzo たta ちti つtu てte とto だda でde どdo なna にni ぬnu ねne のno はha ひhi ふhu へhe ほho ばba びbi ぶゔbu べbe ぼbo ぱpa ぴpi ぷpu ぺpe ぽpo まma みmi むmu めme もmo やゃya ゆゅyu よょyo らra りri るru れre ろro わゎwa んn っ'
const NEW = new Map(), MORA = new Map(); { const c = [...KANJI]; for (let i = 0; i < c.length; i += 2) NEW.set(c[i], c[i + 1]) }
for (const x of KANA.split(' ')) { const [, k, r] = /^(\W+)(\w*)$/.exec(x); for (const c of k) MORA.set(c, r) }

export const norm = s => s.normalize('NFKC').replace(/[\s\x1c-\x1f\x85]+/g, '').toLowerCase().replace(/ß/g, 'ss').replace(/ς/g, 'σ')
const WORD = /[\p{Alphabetic}\p{N}]/u
/** 統一寫法：全半形、大小寫、重音、假名種類、新舊字；去掉空格、標點與長音。整個都是符號時保留符號。 */
export function fold(s) {
  if (/^[\x00-\x7f]*$/.test(s)) return s.replace(/[^A-Za-z0-9]/g, '').toLowerCase() || norm(s)
  const va = /[ヴゔｳ]/.test(s); let out = ''
  for (let c of norm(s).normalize('NFKD').replace(/(?![\u3099\u309a])\p{M}/gu, '').normalize('NFC')) {
    if (c >= 'ァ' && c <= 'ヶ') c = String.fromCharCode(c.charCodeAt(0) - 0x60)
    else if (c === '々') c = [...out].at(-1) || c
    else if (c === 'ー' || !WORD.test(c)) continue
    else c = NEW.get(c) || c
    const b = va && out.endsWith('ぶ') && { ぁ: 'ば', ぃ: 'び', ぇ: 'べ', ぉ: 'ぼ' }[c]
    out = b ? out.slice(0, -1) + b : out + (c === 'ゔ' ? 'ぶ' : c)
  }
  return out || norm(s)
}

/** 前一個假名接小字：きゃ、ふぁ、てぃ。 */
function joined(p, c) {
  const first = MORA.get(p), tail = MORA.get(c); if (!first || tail == null) return null
  const head = first.slice(0, -1), y = 'ゃゅょ'.includes(c)
  if (y && ((first.endsWith('i') && head) || 'てでふゔ'.includes(p))) return head + tail
  if (c === 'ぇ' && 'しちじぢ'.includes(p)) return head + 'ye'
  if ('ぁぃぇぉ'.includes(c) && 'ふゔつ'.includes(p)) return head + tail
  if ('ぁぃぇぉゎ'.includes(c) && 'くぐ'.includes(p)) return head + 'w' + tail.replace(/^w+/, '')
  if ('ぃぇぉ'.includes(c) && p === 'う') return 'w' + tail
  if ((c === 'ぃ' && 'てで'.includes(p)) || (c === 'ぅ' && 'とど'.includes(p))) return head + tail
  return c === 'ぇ' && p === 'い' ? 'ye' : null
}
/** 收成同一種寫法的羅馬字；含漢字或其他文字時是空的。 */
export function key(s) {
  let out = '', last = null
  for (let c of [...s].slice(0, 300).join('').normalize('NFKC')) {
    if ((c >= 'ァ' && c <= 'ヵ') || c === 'ヽ' || c === 'ヾ') c = String.fromCharCode(c.charCodeAt(0) - 0x60)
    if (last && c === 'ゝ') c = last; else if (last && c === 'ゞ') { const x = (last + '\u3099').normalize('NFC'); c = x.length === 1 ? x : last }
    if (MORA.has(c)) {
      const x = last && joined(last, c)
      out = x != null ? out.slice(0, out.length - MORA.get(last).length) + x : out + MORA.get(c); last = c; continue
    }
    if (c === 'ー') continue
    last = null
    for (const d of c.normalize('NFKD').toLowerCase()) if (/[a-z0-9]/.test(d)) out += d; else if (d === 'ø') out += 'o'; else if (WORD.test(d)) return ''
  }
  return latin(out)
}
/** 各種拼法收成一種：shi si、tsu tu、fu hu、ji zi、ou oo oh、連續的子音、b p m 前的 m。 */
function latin(b) {
  let out = ''
  for (let i = 0; i < b.length;) {
    const c = b[i], x = b[i + 1] || '', z = b[i + 2], end = out.at(-1)
    let put = c, n = 1
    if ((c === 't' || c === 'c') && x === 'c' && z === 'h') put = ''
    else if (c === 's' && x === 'h') [put, n] = [z === 'i' ? 's' : 'sy', 2]
    else if (c === 'c' && x === 'h') [put, n] = [z === 'i' ? 't' : 'ty', 2]
    else if (c === 't' && x === 's') n = 2
    else if (c === 'd' && (x === 'z' || x === 'j')) put = ''
    else if (c === 'd' && 'iuy'.includes(x || ' ')) put = 'z'
    else if (c === 'j') put = x === 'i' || x === 'y' ? 'z' : 'zy'
    else if (c === 'f') put = 'h'
    else if (c === 'v') put = 'b'
    else if (c === 'l') put = 'r'
    else if (c === 'w' && x === 'o') put = ''
    else if (c === 'm' && 'bpm'.includes(x || ' ')) put = 'n'
    else if (c === 'h' && (end === 'o' || end === 'u') && !'aiueoy'.includes(x || ' ')) put = ''
    for (const p of put) {
      const e = out.at(-1)
      if ((e === p && !/\d/.test(p)) || (p === 'u' && e === 'o')) continue
      if (p === 'm' && e === 'n') out = out.slice(0, -1)
      out += p
    }
    i += n
  }
  return out
}

/** 要找的一個詞；`slack` 是容許錯幾個字。 */
const word = s => ({ s: s.slice(0, 64), slack: s.length < 4 ? 0 : s.length < 8 ? 1 : 2 })
/** 在 `t` 裡找最像的一段，回傳差幾個字（漏字、多字、換字、相鄰對調各算一個）。 */
export function near(q, t) {
  let a = [], b = Array.from({ length: q.length + 1 }, (_, i) => i), best = q.length
  for (let j = 0; j < t.length; j++) {
    const c = [0]
    for (let i = 1; i <= q.length; i++) {
      c[i] = Math.min(b[i] + 1, c[i - 1] + 1, b[i - 1] + (q[i - 1] !== t[j]))
      if (i > 1 && j > 0 && q[i - 1] === t[j - 1] && q[i - 2] === t[j]) c[i] = Math.min(c[i], a[i - 2] + 1)
    }
    best = Math.min(best, c[q.length]); a = b; b = c
  }
  return best
}
/** 這個詞和一段名稱有多像，0 到 1；不像就是 0。 */
function score(w, t, fuzzy) {
  const n = w.s.length; if (!n || !t) return 0
  const d = !fuzzy ? t.includes(w.s) ? 0 : 9 : t.length + w.slack < n ? 9 : near(w.s, t)
  if (d > (fuzzy ? w.slack : 0)) return 0
  const cover = Math.min(n, t.length) / Math.max(n, t.length)
  return (d === 0 && n === t.length ? 1 : d === 0 && t.startsWith(w.s) ? .7 + .2 * cover : .6 + .2 * cover) * .7 ** d
}

/** 一筆名稱：`more` 是次要的（演出者），`above` 是所屬的專輯，`read` 是讀音。 */
export const entry = (of, name, more = '', above = '', plays = 0, read = [], names = []) => ({ of, name, f: fold(name), more: more && fold(more), above: above && fold(above), heard: Math.min(.5, .12 * Math.log1p(plays)), read: read.length ? read : /[ぁ-ヿｦ-ﾟ]/.test(name) ? [key(name)] : [], names: names.map(fold) })
/** 相符的，最像的在前；`lists` 是 [清單, 最多幾筆]。 */
export function find(q, lists) {
  const full = fold(q); if (!full) return lists.map(() => [])
  if (!WORD.test(full)) return lists.map(([l, n]) => l.filter(e => norm(e.name).includes(full)).sort((a, b) => a.name.length - b.name.length).slice(0, n).map(e => e.of))
  const whole = word(full), words = q.split(/\s+/).map(fold).filter(w => WORD.test(w)).slice(0, 8).map(word), raw = /[^\p{Alphabetic}\p{N}]/u.test(norm(q)) && norm(q), spoken = key(q)
  const rate = (e, fuzzy) => {
    let s = score(whole, e.f, fuzzy)
    if (words.length < 2) return Math.max(s, score(whole, e.more, fuzzy) * .6)
    // 每個詞都要出現：在名稱、演出者或專輯名稱裡
    let sum = 0, own = false
    for (const w of words) {
      const a = score(w, e.f, fuzzy), best = Math.max(a, score(w, e.more, fuzzy) * .9) || score(w, e.above, fuzzy) * .7
      if (!best) return s
      own ||= a > 0; sum += best
    }
    return Math.max(s, sum / words.length * (own ? .95 : .5))
  }
  /** 歌名加上作曲、作詞、編曲者。 */
  const credited = e => words.some((w, k) => e.names.some(n => score(w, n)) && words.every((x, i) => i === k || score(x, e.f) || score(x, e.more))) ? .5 : 0
  const pick = (l, n, f) => l.map(e => [f(e), e]).filter(x => x[0] > 0).sort((a, b) => b[0] + b[1].heard - a[0] - a[1].heard).slice(0, n).map(x => x[1])
  return lists.map(([l, n]) => {
    let out = pick(l, n, e => { const s = rate(e, false); return s && raw && norm(e.name).includes(raw) ? s + .3 : s })
    // 讀音相符的排在原文相符的後面；太短的字誤中太多
    if (spoken.length >= 3) out = [...new Set([...out, ...pick(l, n, e => e.read.includes(spoken) ? 2 : e.read.some(r => r.startsWith(spoken)) ? 1 : 0)])].slice(0, n)
    // 完全找不到的那一類才放寬
    if (!out.length) out = pick(l, n, e => rate(e, true))
    if (!out.length && words.length > 1) out = pick(l, n, credited)
    return out.map(e => e.of)
  })
}
