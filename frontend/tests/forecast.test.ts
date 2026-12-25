import test from 'node:test'
import assert from 'node:assert/strict'
import { HOUR, forecast, remainingTokens, train, type Account } from '../src/forecast.ts'

const now = Date.parse('2026-12-21T00:00:00+08:00')
const day = HOUR * 24

/** @param short 5 小时初始额度 @param week 周初始额度 @param load 每小时需求 @returns 四周稳定需求的模拟账号 */
function account(short: number, week: number, load: number): Account {
  return {
    id: 'a',
    name: '账号',
    groups: [],
    enabled: true,
    planType: 'plus',
    observed: now,
    short: { used: 0, reset: now + 5 * HOUR, capacity: short, samples: 3 },
    week: { used: 0, reset: now + 168 * HOUR, capacity: week, samples: 3 },
    hours: Array.from({ length: 672 }, (_, i) => [now - (i + 1) * HOUR, 'm', load]),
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

test('单周账号按周独立重置，历史双窗账号缺窗时单列仍然可读', () => {
  const a = account(10, 100, 1)
  a.short = null
  a.week!.confirmed = true
  a.week!.used = 40
  a.week!.reset = now + HOUR
  const result = forecast([a], new Set(['a']), now, 28, '')
  assert.equal(result.current, 60)
  assert.equal(result.points[0].available, 100)
  assert.equal(result.points[4].available, 96)
  a.shortExpected = true
  assert.equal(forecast([a], new Set(['a']), now, 28, '').count, 0)
  assert.equal(remainingTokens(a.week, now), 60)
  assert.equal(remainingTokens(a.short, now), null)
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
