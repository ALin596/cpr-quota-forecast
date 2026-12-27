import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope, nextTick, ref } from 'vue'
import { usePrediction, type Prediction } from '../src/forecast.ts'

const settings = { groups: [], ids: [], plans: [], status: 'enabled', model: '', days: 28, interval: 5 }

test('快速切换范围时只展示最后一次筛选，卸载后忽略迟到结果', async () => {
  const scope = effectScope()
  const now = ref(0)
  const filter = ref(settings)
  const calls: Array<(value: Prediction) => void> = []
  const state = scope.run(() => usePrediction(now, filter, () => new Promise(resolve => calls.push(resolve)), () => assert.fail()))!
  assert.equal(calls.length, 0)
  now.value = 100
  await nextTick()
  filter.value = { ...settings, model: 'new' }
  await nextTick()
  calls[1]({ current: 20 } as Prediction)
  await nextTick()
  calls[0]({ current: 10 } as Prediction)
  await nextTick()
  assert.equal(state.result.value?.current, 20)
  now.value = 200
  await nextTick()
  scope.stop()
  calls[2]({ current: 99 } as Prediction)
  await nextTick()
  assert.equal(state.result.value, undefined)
})

test('旧快照触发补读，查询失败可重试且保留筛选', async () => {
  const scope = effectScope()
  const now = ref(100)
  const filter = ref(settings)
  let count = 0
  const state = scope.run(() => usePrediction(now, filter, async (time, input) => {
    count++
    if (time === 100) return null
    if (count === 2) throw new Error('预测失败')
    assert.deepEqual(input, settings)
    return { now: time } as Prediction
  }, () => { now.value = 200 }))!
  await nextTick()
  await nextTick()
  await nextTick()
  assert.match(state.failure.value, /预测失败/)
  state.retry()
  await nextTick()
  await nextTick()
  assert.equal(state.failure.value, '')
  assert.equal(state.result.value?.now, 200)
  scope.stop()
})
