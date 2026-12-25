export const HOUR = 3_600_000
const DAY = 24 * HOUR
const WEEK = 7 * DAY

export interface WindowData {
  used: number | null
  reset: number | null
  capacity: number | null
  samples: number
  confirmed?: boolean
}
export interface Account {
  id: string
  name: string
  groups: { id: string; name: string }[]
  planType: string | null
  shortExpected?: boolean
  weekExpected?: boolean
  asOf?: number
  cacheError?: string
  enabled: boolean
  observed: number | null
  short: WindowData | null
  week: WindowData | null
  hours: [number, string, number | null][]
  error?: string
}

interface Bucket {
  left: number
  capacity: number
  reset: number
  period: number
}
interface Wallet {
  windows: Bucket[]
  week: Bucket | null
  weight: number
}
export interface Point {
  time: number
  available: number
  weekly: number
  demand: number
  gap: number
  resets: number
}

/** @param time UTC 毫秒 @returns 上海本地的星期序号，周一为零 */
function weekday(time: number) {
  // 上海现代时区固定 UTC+8，Unix 纪元为周四，结果与浏览器、服务器时区无关。
  return (Math.floor((time + 8 * HOUR) / DAY) + 3) % 7
}

/** @param accounts 当前需求范围 @param model 实际模型名，空值表示全部 @returns 按完成小时合计的用量及缺失标记 */
function aggregate(accounts: Account[], model: string) {
  const totals = new Map<number, number | null>()
  for (const account of accounts) {
    for (const [hour, name, tokens] of account.hours) {
      if (model && model !== name) continue
      const previous = totals.get(hour)
      totals.set(hour, previous === null || tokens === null ? null : (previous ?? 0) + tokens)
    }
  }
  return totals
}

/** @param totals 小时用量 @param cutoff 训练终点（不含） @param days 参考天数，零为全部
 * @returns 可重复使用的上海时区小时需求函数；不足一天或无有效样本时返回空值
 */
export function train(totals: Map<number, number | null>, cutoff: number, days: number) {
  const end = Math.floor(cutoff / HOUR) * HOUR
  let start = end
  for (const [t, value] of totals) if (value !== null && t < start) start = t
  if (days) start = Math.max(start, end - days * DAY)
  const span = (end - start) / DAY
  if (span < 1) return null
  const bins = new Map<number, { sum: number; weight: number }>()
  const key = (time: number) => {
    const day = weekday(time)
    const category = span >= 14 ? day : span >= 7 ? Number(day >= 5) : 0
    return category * 24 + ((time / HOUR + 8) % 24)
  }
  for (let t = start; t < end; t += HOUR) {
    const tokens = totals.get(t)
    if (tokens === null) continue
    // 完整覆盖期内无请求的小时计零，已知计量缺失的小时跳过。四周权重依次为 4、3、2、1。
    const weight = Math.ceil(span / 7) - Math.floor((end - HOUR - t) / WEEK)
    const slot = key(t)
    const bin = bins.get(slot) ?? { sum: 0, weight: 0 }
    bin.sum += (tokens ?? 0) * weight
    bin.weight += weight
    bins.set(slot, bin)
  }
  return (time: number) => {
    const bin = bins.get(key(time))
    return bin ? bin.sum / bin.weight : null
  }
}

/** @param window 当前窗口观测 @param now 同步时间 @param period 周期毫秒数 @returns 可模拟余额，已过期观测等待宿主确认 */
function bucket(window: WindowData | null, now: number, period: number): Bucket | null {
  if (!window?.capacity || window.used === null || !window.reset || window.reset <= now) return null
  return {
    left: (window.capacity * Math.max(0, 100 - window.used)) / 100,
    capacity: window.capacity,
    reset: window.reset,
    period,
  }
}

/** @param window 单个额度观测 @param now 预测起点 @returns 该窗口剩余额度，缺失或过期时返回空值 */
export function remainingTokens(window: WindowData | null, now: number) {
  return bucket(window, now, 0)?.left ?? null
}

/** @param account 账号观测 @param now 预测起点 @returns 每个实际窗口独立扣减，已知缺失窗口会阻止整户参与模拟 */
function wallet(account: Account, now: number): Wallet | null {
  const short = bucket(account.short, now, 5 * HOUR)
  const week = bucket(account.week, now, WEEK)
  if (
    (!short && (account.short || account.shortExpected)) ||
    (!week && (account.week || account.weekExpected))
  )
    return null
  const windows = [short, week].filter((w): w is Bucket => w !== null)
  if (!windows.length || (windows.length === 1 && !(account.short ?? account.week)?.confirmed)) return null
  return { windows, week, weight: 0 }
}

const balance = (w: Wallet) => Math.min(...w.windows.map((b) => b.left))

/** @param wallets 可用账号池 @param demand 当前时间片需求 @returns 未满足的 Token 数量 */
function spend(wallets: Wallet[], demand: number) {
  let active = wallets.filter((w) => balance(w) > 0)
  while (demand > 0 && active.length) {
    const total = active.reduce((sum, w) => sum + w.weight, 0)
    let overflow = 0
    for (const w of active) {
      const share = demand * (total ? w.weight / total : 1 / active.length)
      const used = Math.min(share, balance(w))
      for (const window of w.windows) window.left -= used
      overflow += share - used
    }
    // 只有触顶账号才产生溢出，将它剔除后把剩余负载交给仍可用的账号。
    demand = overflow
    active = active.filter((w) => balance(w) > 0)
  }
  return demand
}

/** @param wallets 每个账号独立的模拟余额 @param now 预测起点 @param predict 上海整点小时需求
 * @returns 168 个小时末快照，缺少必要小时样本时返回空序列
 */
function simulate(wallets: Wallet[], now: number, predict: (time: number) => number | null) {
  const points: Point[] = []
  const windows = wallets.flatMap((w) => w.windows)
  let time = now
  for (let i = 1; i <= 168; i++) {
    const end = now + i * HOUR
    let demand = 0,
      gap = 0,
      resets = 0
    while (time < end) {
      const hour = Math.floor(time / HOUR) * HOUR
      const rate = predict(hour)
      if (rate === null) return []
      // 先结算到整点或真实重置时刻，后续未知重置按各自窗口时长递推。
      const next = windows.reduce((t, w) => Math.min(t, w.reset), Math.min(end, hour + HOUR))
      const amount = (rate * (next - time)) / HOUR
      demand += amount
      gap += spend(wallets, amount)
      time = next
      for (const w of windows) {
        if (w.reset === time) {
          w.left = w.capacity
          w.reset += w.period
          resets++
        }
      }
    }
    points.push({
      time,
      demand,
      gap,
      resets,
      available: wallets.reduce((s, w) => s + balance(w), 0),
      weekly: wallets.reduce((s, w) => s + (w.week?.left ?? 0), 0),
    })
  }
  return points
}

/** @param totals 需求历史 @param now 当前时间 @param days 训练天数 @returns 留出最近七天完整小时的 WAPE */
function backtest(totals: Map<number, number | null>, now: number, days: number) {
  const end = Math.floor(now / HOUR) * HOUR
  const predict = train(totals, end - WEEK, days)
  if (!predict) return null
  let actual = 0,
    error = 0
  for (let t = end - WEEK; t < end; t += HOUR) {
    const value = totals.get(t)
    const estimate = predict(t)
    if (estimate === null || value === null) return null
    actual += value ?? 0
    error += Math.abs(estimate - (value ?? 0))
  }
  return actual ? (100 * error) / actual : null
}

/** @param accounts 全部账号的用量 @param selectedIds 筛选后参与供给的账号 @param now 当前时间戳 @param days 历史天数 @param model 仅筛选需求模型
 * @returns 可估算账号合计、预测序列与滚动回测误差
 */
export function forecast(
  accounts: Account[],
  selectedIds: ReadonlySet<string>,
  now: number,
  days: number,
  model: string,
) {
  const wallets: Wallet[] = []
  const totals = aggregate(accounts, model)
  const predict = train(totals, now, days)
  for (const a of accounts) {
    if (!selectedIds.has(a.id)) continue
    const entry = wallet(a, now)
    if (!entry) continue
    entry.weight = a.hours.reduce((sum, [time, name, tokens]) => {
      if ((days && time < now - days * DAY) || (model && model !== name)) return sum
      return sum + (tokens ?? 0)
    }, 0)
    wallets.push(entry)
  }
  const sum = (f: (w: Wallet) => number) => wallets.reduce((s, w) => s + f(w), 0)
  const current = sum(balance)
  const weekly = sum((w) => w.week?.left ?? 0)
  const capacity = sum((w) => Math.min(...w.windows.map((b) => b.capacity)))
  const weeklyCapacity = sum((w) => w.week?.capacity ?? 0)
  // 需求可单独预测。没有容量证据时保留需求总量，隐藏余额和缺口。
  const timeline = predict ? simulate(wallets, now, predict) : []
  const demand = timeline.length ? timeline.reduce((sum, p) => sum + p.demand, 0) : null
  const points = wallets.length ? timeline : []
  return {
    current,
    weekly,
    capacity,
    weeklyCapacity,
    count: wallets.length,
    points,
    demand,
    wape: backtest(totals, now, days),
  }
}
