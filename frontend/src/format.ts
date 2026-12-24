const date = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
})

/** @param time 宿主毫秒时间戳 @returns 上海月日与时间 */
export function stamp(time: number | null) {
  return time === null ? '—' : date.format(time)
}

/** @param n 等效 Token 数量 @returns 紧凑的千、百万或十亿单位 */
export function compact(n: number | null) {
  if (n === null) return '—'
  const power = n >= 1e9 ? 3 : n >= 1e6 ? 2 : n >= 1e3 ? 1 : 0
  return Number((n / 1000 ** power).toFixed(power ? 2 : 0)) + ['', 'K', 'M', 'B'][power]
}
