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

/** @param n 实际 Token 数量 @returns 紧凑的千、百万或十亿单位 */
export function compact(n: number | null) {
  if (n === null) return '—'
  const power = n >= 1e9 ? 3 : n >= 1e6 ? 2 : n >= 1e3 ? 1 : 0
  return Number((n / 1000 ** power).toFixed(power ? 2 : 0)) + ['', 'K', 'M', 'B'][power]
}

const dollars = new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' })

/** @param value 等价美元金额 @returns 保留美分，正数不足半美分时提示微量消耗 */
export function money(value: number | null) {
  if (value === null) return '—'
  if (value > 0 && value < 0.005) return '<$0.01'
  return dollars.format(value)
}
