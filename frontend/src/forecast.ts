import { ref, shallowRef, watch, type Ref } from 'vue'
import type { Settings } from './api/modules/quota'

export interface Coverage {
  total: number
  missing: number
}

export interface WindowData {
  used: number | null
  reset: number | null
  usedUsd: number | null
  remainingUsd: number | null
  capacityUsd: number | null
  source: 'history' | 'blended' | 'current' | null
  sampledPercent: number
  lowSample: boolean
  cycleCost: Coverage
  sampleCost: Coverage
  reason: string | null
  confirmed: boolean
}
export interface Account {
  id: string
  name: string
  groups: { id: string; name: string }[]
  planType: string | null
  shortExpected?: boolean
  weekExpected?: boolean
  enabled: boolean
  status: string
  observed: number | null
  short: WindowData | null
  week: WindowData | null
  hours: [hour: number, model: string, tokens: number | null, usd: number | null][]
}

export interface Point {
  time: number
  available: number
  weekly: number
  demand: number
  gap: number
  resets: number
}

export interface Prediction {
  now: number
  selectedIds: string[]
  current: number
  weekly: number
  capacity: number
  weeklyCapacity: number
  simulatedWeeklyCapacity: number
  count: number
  weekCount: number
  exhausted: number
  exhaustedWeeks: number
  historyCount: number
  todayTokens: number | null
  missingHours: number
  points: Point[]
  demand: number | null
  wape: number | null
}

/**
 * @param now 页面当前完整快照的毫秒时间
 * @param settings 本次预览条件，含已校正的历史天数
 * @param query 从插件获取同一轮的预测，快照已切换时返回 null
 * @param refresh 跨轮时补读最新版账号目录
 * @returns 当前筛选的预测、查询失败提示与手动重试入口
 */
export function usePrediction(
  now: Ref<number>,
  settings: Ref<Settings>,
  query: (time: number, filter: Settings) => Promise<Prediction | null>,
  refresh: () => void,
) {
  const result = shallowRef<Prediction>()
  const failure = ref('')
  const attempts = ref(0)
  const retry = () => attempts.value++
  // 打开已有快照时立即计算。宿主桥无法撤回已发出的请求，切换快照、筛选或卸载后丢弃旧响应
  watch([now, settings, attempts], async ([time, filter], _, onCleanup) => {
    result.value = undefined
    failure.value = ''
    if (!time) return
    let stale = false
    onCleanup(() => { stale = true })
    try {
      const prediction = await query(time, filter)
      if (stale) return
      if (prediction) result.value = prediction
      else refresh()
    } catch (error) {
      if (!stale) failure.value = String(error)
    }
  }, { immediate: true })
  return { result, failure, retry }
}
