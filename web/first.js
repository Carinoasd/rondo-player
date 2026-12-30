// 開啟的是首頁時，資料和程式同時去拿，不必等程式都載入完才問；ui.js 會來拿走。別的頁面不問，才不會留著舊的。放在樣式前面，才不用等樣式載入。
if (!location.search && /^(#\/(home)?)?$/.test(location.hash)) {
  const { ask, wait } = document.currentScript.dataset
  // 電腦接得到卻不回話時，手機不能一直等下去；和 ui.js 的 `load` 一樣久
  window.rondoFirst = ask.split(' ').map(u => [u, fetch(u, wait ? { signal: AbortSignal.timeout(+wait) } : {})])
  for (const [, r] of window.rondoFirst) r.catch(() => {})
}
