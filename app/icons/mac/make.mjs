// 由 web/icon.svg 產生 Mac 的圖示：icon.png、icon.icns、選單列用的 tray.png。
// 用法：node app/icons/mac/make.mjs（要有 playwright，找不到就設 NODE_PATH）
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const { chromium } = createRequire(import.meta.url)('playwright');
const at = f => fileURLToPath(new URL(f, import.meta.url));
const paths = readFileSync(at('../../../web/icon.svg'), 'utf8').match(/<path.*?\/>/gs).join('');

// Apple 的格線：1024 的畫布，底板 824 見方、四邊各留 100、圓角 185.4，底下淡淡的影子
const app = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">
<defs><linearGradient id="b" x2="0" y2="1"><stop stop-color="#23262d"/><stop offset="1" stop-color="#0d0e11"/></linearGradient>
<filter id="s" x="-10%" y="-10%" width="120%" height="125%"><feDropShadow dx="0" dy="10" stdDeviation="10" flood-opacity=".3"/></filter></defs>
<rect x="100" y="100" width="824" height="824" rx="185.4" fill="url(#b)" filter="url(#s)"/>
<g transform="translate(512 512) scale(20) translate(-16 -16)" fill="none" stroke-width="3" stroke-linecap="round">${paths}</g></svg>`;
// 樣板圖：只看透明度，顏色由系統決定
const tray = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none" stroke-width="3" stroke-linecap="round">${paths.replace(/stroke="#\w+"/g, 'stroke="#000"')}</svg>`;

const browser = await chromium.launch();
const page = await browser.newPage();
async function draw(svg, size) {
  await page.setViewportSize({ width: size, height: size });
  await page.setContent(`<style>body{margin:0}svg{display:block;width:${size}px;height:${size}px}</style>${svg}`);
  return page.screenshot({ omitBackground: true });
}
const part = (type, body) => {
  const head = Buffer.alloc(8);
  head.write(type, 'latin1');
  head.writeUInt32BE(body.length + 8, 4);
  return Buffer.concat([head, body]);
};
const sizes = { ic11: 32, ic12: 64, ic07: 128, ic13: 256, ic08: 256, ic14: 512, ic09: 512, ic10: 1024 };
const parts = [];
for (const [type, size] of Object.entries(sizes)) parts.push(part(type, await draw(app, size)));
writeFileSync(at('icon.icns'), part('icns', Buffer.concat(parts)));
writeFileSync(at('icon.png'), await draw(app, 512));
writeFileSync(at('tray.png'), await draw(tray, 36));
await browser.close();
