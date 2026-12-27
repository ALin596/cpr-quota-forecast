import test from 'node:test'
import assert from 'node:assert/strict'
import { HOUR, forecast, train, type Account } from '../src/forecast.ts'

const now = Date.parse('2026-12-21T00:00:00+08:00')
const day = HOUR * 24

/** @param short 5 小时初始额度 @param week 周初始额度 @param load 每小时需求 @returns 四周稳定需求的模拟账号 */
function account(short: number, week: number, load: number): Account {
  const window = (capacityUsd: number, hours: number) => ({
    used: 0, reset: now + hours * HOUR, capacityUsd, remainingUsd: capacityUsd,
    source: 'current' as const, usedUsd: 0, sampledPercent: 15, lowSample: false, reason: null,
    cycleCost: { total: 3, missing: 0 }, sampleCost: { total: 3, missing: 0 }, confirmed: false,
  })
  return {
    id: 'a',
    name: '账号',
    groups: [],
    enabled: true,
    status: 'normal',
    planType: 'plus',
    observed: now,
    short: window(short, 5),
    week: window(week, 168),
    hours: Array.from({ length: 672 }, (_, i) => [now - (i + 1) * HOUR, 'm', 1000, load]),
  }
}

test('四周相同星期和小时的权重为 4、3、2、1', () => {
  const data = new Map([1, 2, 3, 4].map((n) => [now - n * 7 * day, n * 10]))
  assert.equal(train(data, now, 28)?.(now), 20)
})
test('上海周一零点使用工作日样本，UTC 此时仍是周日', () => {
  const data = new Map(Array.from({ length: 7 }, (_, i) => [now - (7 - i) * day, i < 5 ? 10 : 80]))
  assert.equal(train(data, now, 7)?.(now), 10)
  assert.equal(train(data, now, 7)?.(now + 5 * day), 80)
})
test('按账号取双窗最小值，耗尽后重新分配，回测不使用未来数据', () => {
  const accounts = [account(5, 1, 2), account(1, 5, 0)]
  const result = forecast(accounts, new Set(['a']), now, 28, '')
  assert.equal(result.current, 2)
  assert.equal(result.points.length, 168)
  assert.equal(result.points[0].gap, 0)
  assert.equal(result.points[1].gap, 2)
  assert.equal(result.wape, 0)
})
test('小时内先扣减再重置，周余额延续，最终两窗各自恢复', () => {
  const a = account(10, 20, 4)
  a.short!.reset = now + HOUR / 2
  a.short!.used = 90
  a.short!.remainingUsd = 1
  const { points } = forecast([a], new Set(['a']), now, 28, '')
  assert.equal(points[0].gap, 1)
  assert.equal(points[0].available, 8)
  assert.equal(points[0].weekly, 17)
  assert.equal(points[167].weekly, 20)
})
test('过期读数和未知容量不按满额推算', () => {
  const a = account(10, 20, 4)
  a.week!.reset = now
  assert.equal(forecast([a], new Set(['a']), now, 28, '').count, 0)
  a.week = null
  assert.equal(forecast([a], new Set(['a']), now, 28, '').count, 0)
  assert.equal(forecast([a], new Set(['a']), now, 28, '').demand, 672)
})

test('筛选仅改变供给，全账号含停用账号的历史决定需求', () => {
  const a = account(100, 200, 2)
  const b = { ...account(50, 80, 3), id: 'b', enabled: false }
  for (const ids of [[], ['a'], ['b'], ['a', 'b']]) {
    const result = forecast([a, b], new Set(ids), now, 28, '')
    assert.equal(result.demand, 840)
    assert.equal(result.count, ids.length)
  }
})

test('凭据错误时保留历史需求，凭据恢复后重新计入供给', () => {
  const a = account(10, 141.27, 2)
  const ids = new Set([a.id])
  a.status = 'error'
  a.short!.reset = now
  const expired = forecast([a], ids, now, 28, '')
  assert.equal(expired.weekly, 0)
  assert.equal(expired.weeklyCapacity, 0)
  assert.equal(expired.weekCount, 0)
  assert.equal(expired.demand, 336)

  a.short!.reset = now + HOUR
  const fresh = forecast([a], ids, now, 28, '')
  assert.equal(fresh.current, 0)
  assert.equal(fresh.count, 0)
  assert.equal(fresh.points.length, 0)

  a.status = 'normal'
  const restored = forecast([a], ids, now, 28, '')
  assert.equal(restored.weekly, 141.27)
  assert.equal(restored.current, 10)
})

test('单周账号按周独立重置，历史双窗账号缺窗时单列仍然可读', () => {
  const a = account(10, 100, 1)
  a.short = null
  a.week!.confirmed = true
  a.week!.used = 40
  a.week!.remainingUsd = 60
  a.week!.reset = now + HOUR
  const result = forecast([a], new Set(['a']), now, 28, '')
  assert.equal(result.current, 60)
  assert.equal(result.points[0].available, 100)
  assert.equal(result.points[4].available, 96)
  a.shortExpected = true
  assert.equal(forecast([a], new Set(['a']), now, 28, '').count, 0)
  const partial = forecast([a], new Set(['a']), now, 28, '')
  assert.equal(partial.weekly, 60)
  assert.equal(partial.weekCount, 1)
  assert.equal(partial.simulatedWeeklyCapacity, 0)
})

test('仅短窗每五小时恢复，周容量为空', () => {
  const a = account(10, 100, 3)
  a.week = null
  a.short!.confirmed = true
  const result = forecast([a], new Set(['a']), now, 28, '')
  assert.equal(result.weeklyCapacity, 0)
  assert.equal(result.points[4].available, 10)
  assert.equal(result.points[4].gap, 3)
})

test('模型仅筛选费用需求与实际 Token，账号余额独立于模型价格', () => {
  const a = account(10, 50, 0)
  a.short!.remainingUsd = 1
  a.hours = []
  for (let i = 0; i <= 672; i++) {
    a.hours.push([now - i * HOUR, '低价', 500, 2], [now - i * HOUR, '高价', 100, 4])
  }
  for (const [model, hourly, tokens] of [['低价', 2, 500], ['高价', 4, 100], ['', 6, 600]] as const) {
    const result = forecast([a], new Set(['a']), now, 28, model)
    assert.equal(result.current, 1)
    assert.equal(result.weekly, 50)
    assert.equal(result.points[0].gap, hourly - 1)
    assert.equal(result.demand, hourly * 168)
    assert.equal(result.todayTokens, tokens)
  }
})

test('缺少费用时保留供给和真实 Token，零费用可训练，部分缺失跳过对应小时', () => {
  const a = account(10, 100, 0)
  const ids = new Set(['a'])
  assert.equal(forecast([a], ids, now, 28, '').demand, 0)
  a.hours.push([now - 7 * day, 'm', 5000, null])
  const partial = forecast([a], ids, now, 28, '')
  assert.equal(partial.missingHours, 1)
  assert.equal(partial.wape, null)
  for (const row of a.hours) row[3] = null
  a.hours.push([now, 'm', 123, null])
  const result = forecast([a], ids, now, 28, '')
  assert.equal(result.demand, null)
  assert.equal(result.todayTokens, 123)
  assert.equal(result.current, 10)
  assert.equal(result.points.length, 0)
})

test('上游耗尽但满额未知时可显示零余额，过期后失效，未知满额不参与重置模拟', () => {
  const a = account(10, 100, 2)
  Object.assign(a.week!, { used: 100, remainingUsd: 0, capacityUsd: null })
  const ids = new Set(['a'])
  const result = forecast([a], ids, now, 28, '')
  assert.equal(result.exhausted, 1)
  assert.equal(result.weekCount, 1)
  assert.equal(result.current, 0)
  assert.equal(result.points.length, 0)
  a.week!.reset = now
  const expired = forecast([a], ids, now, 28, '')
  assert.equal(expired.exhausted, 0)
  assert.equal(expired.weekCount, 0)
})

test('历史满额和校准结果参与双窗口模拟，参考历史的账号只统计一次', () => {
  const a = account(100, 150, 1)
  a.short!.source = 'history'
  Object.assign(a.week!, { source: 'blended', used: 7, remainingUsd: 139.5 })
  const b = account(10, 15, 0)
  b.id = 'b'
  const result = forecast([a, b], new Set(['a', 'b']), now, 28, '')
  assert.equal(result.count, 2)
  assert.equal(result.historyCount, 1)
  assert.equal(result.current, 110)
  assert.equal(result.weekly, 154.5)
  assert.equal(result.points[4].available, 110)
  assert.equal(result.points[4].weekly, 149.5)
  assert.equal(forecast([a, b], new Set(['b']), now, 28, '').historyCount, 0)
  a.short!.reset = now
  const expired = forecast([a, b], new Set(['a', 'b']), now, 28, '')
  assert.equal(expired.historyCount, 0)
  assert.equal(expired.weekly, 154.5)
})
